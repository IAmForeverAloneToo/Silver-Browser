//! The network service (M34.1, D31, docs/design/processes.md): the
//! browser's client, with the cookie jar, the cache, the HSTS hosts and
//! the Local Network Access gate, serving every renderer. It takes no
//! renderer's word for what decides security: a request must come from a
//! frame the renderer was given, its origins must be of the renderer's
//! site or opaque, its partition and cookies' context are the browser's,
//! a referrer of another site is dropped, and `file:` is served only to
//! the `file:` renderer. What goes back never carries `Set-Cookie`, and
//! the body of an opaque response only when Opaque Response Blocking
//! lets it through.

use std::collections::{HashMap, VecDeque};
use std::hash::{BuildHasher, RandomState};
use std::sync::{Arc, Condvar, LazyLock, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::{Duration, SystemTime};

use net::cookies::{Api, Context, Jar};
use net::{
    AbortHandle, Client, Delivery, NetworkError, Origin, Partition, Referrer, Request, Response,
    ResponseType, Url,
};

use super::handover::{HandoverNotice, Handovers};
use super::orb;
use crate::ipc::{Answer, Bytes, MAX_CHUNK, Sender, ToBrowser, ToRenderer};

/// The most fetches one renderer has in flight; one past it is answered
/// with an error.
pub const MAX_RENDERER_FETCHES: usize = 256;

/// The most of them that are event streams, which last: one past it
/// fails for good, and leaves the rest to the renderer's other fetches.
pub const MAX_RENDERER_STREAMS: usize = 100;

/// A renderer's fetch in flight: the frame it is for, whether it is an
/// event stream, how much of that the renderer has yet to take, and what
/// stops it.
struct Running {
    frame: u32,
    lasting: bool,
    untaken: Arc<Untaken>,
    abort: AbortHandle,
}

/// The most of an event stream sent to a renderer that has not taken it:
/// past it the browser reads no more of the stream, and so its server
/// waits.
pub(crate) const MOST_UNTAKEN_OF_STREAM: usize = 4 << 20;

/// How often a wait for a renderer looks whether its fetch was stopped.
const ABORT_CHECK: Duration = Duration::from_millis(50);

/// How many bytes of a stream were sent and not taken.
#[derive(Default)]
struct Untaken {
    bytes: Mutex<usize>,
    changed: Condvar,
}

impl Untaken {
    /// Counts `more` bytes, once no more wait than may; false when the
    /// fetch was stopped meanwhile.
    fn send(&self, more: usize, abort: &AbortHandle) -> bool {
        let mut bytes = self.bytes.lock().unwrap_or_else(PoisonError::into_inner);
        while *bytes > MOST_UNTAKEN_OF_STREAM {
            if abort.is_aborted() {
                return false;
            }
            (bytes, _) = self
                .changed
                .wait_timeout(bytes, ABORT_CHECK)
                .unwrap_or_else(PoisonError::into_inner);
        }
        *bytes += more;
        true
    }

    /// The renderer says it took `taken`: never more than it was sent.
    fn take(&self, taken: u64) {
        let mut bytes = self.bytes.lock().unwrap_or_else(PoisonError::into_inner);
        *bytes = bytes.saturating_sub(usize::try_from(taken).unwrap_or(usize::MAX));
        self.changed.notify_all();
    }
}

/// The most answers to a renderer's initial media requests, admitted by
/// Opaque Response Blocking, that are kept for their later ranges (M40);
/// past it, the oldest go.
pub const MAX_ADMITTED_MEDIA: usize = 256;

/// The most WebSockets one renderer has open or opening (G74); past it
/// a handshake fails, as the reference browser's past its own limit.
pub const MAX_RENDERER_SOCKETS: usize = 255;

/// A renderer's WebSocket the browser holds: its connection once open,
/// whether its page dropped it while it opened, and the message being
/// sent in pieces.
#[derive(Default)]
struct HeldSocket {
    socket: Option<net::websocket::Socket>,
    dropped: bool,
    partial: Vec<u8>,
}

/// The WebSockets held, by renderer and the renderer's number for them.
type Sockets = Arc<Mutex<HashMap<(u32, u64), HeldSocket>>>;

/// An answer to an initial media request that was admitted: whose frame
/// asked, for which URL, and the origin and path that answered, after
/// redirects.
#[derive(Debug, Clone, PartialEq, Eq)]
struct AdmittedMedia {
    frame: u32,
    url: Url,
    from: net::Origin,
    path: String,
}

/// The media admitted, by renderer.
type Admitted = Arc<Mutex<HashMap<u32, VecDeque<AdmittedMedia>>>>;

/// What a renderer is locked to, once it shows a document (M34.1).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Lock {
    /// The documents of a site: a scheme and a registrable domain, or a
    /// host that has none.
    Site { scheme: String, host: String },
    /// `file:` documents.
    File,
    /// Documents of opaque origins alone.
    Opaque,
    /// The DevTools panel's page alone (M36): no network, no storage.
    DevTools,
    /// The browser's own pages alone (M37): no network, no storage.
    Internal,
}

impl std::fmt::Display for Lock {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Lock::Site { scheme, host } => write!(f, "{scheme}://{host}"),
            Lock::File => write!(f, "file:"),
            Lock::Opaque => write!(f, "opaque"),
            Lock::DevTools => write!(f, "devtools:"),
            Lock::Internal => write!(f, "internal"),
        }
    }
}

impl Lock {
    /// The lock of a renderer showing `url`'s document.
    pub fn of(url: &Url) -> Lock {
        if url.scheme() == "file" {
            return Lock::File;
        }
        if url.scheme() == "devtools" {
            return Lock::DevTools;
        }
        if crate::internal::is_internal(url) {
            return Lock::Internal;
        }
        match url.origin().site() {
            net::Site::Schemeful { scheme, host } => Lock::Site { scheme, host },
            net::Site::Opaque(_) => Lock::Opaque,
        }
    }

    /// Whether a renderer of this lock may speak for `origin`: one of its
    /// site, or an opaque one.
    pub fn admits(&self, origin: &Origin) -> bool {
        match (self, origin.site()) {
            (_, net::Site::Opaque(_)) => true,
            (Lock::Site { scheme, host }, net::Site::Schemeful { scheme: s, host: h }) => {
                *scheme == s && *host == h
            }
            _ => false,
        }
    }

    /// Whether `url` is of this lock's site.
    pub fn admits_url(&self, url: &Url) -> bool {
        match self {
            Lock::File => url.scheme() == "file",
            _ => Lock::of(url) == *self,
        }
    }
}

/// What the browser knows of a frame a renderer shows: the origin of the
/// tab's top-level document, and whether the frame or one of its
/// ancestors is of another site than it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FrameGrant {
    pub top: Origin,
    pub cross_site: bool,
}

/// What the browser lets a renderer do: its lock and the frames it
/// shows, by the numbers the browser gave them.
#[derive(Debug, Clone, Default)]
pub struct Grant {
    pub lock: Option<Lock>,
    pub frames: HashMap<u32, FrameGrant>,
    /// The frames whose view is going or gone (G286).
    going: HashMap<u32, Standing>,
    /// The top-level frames of tabs a page opened, not fetched yet: the
    /// address the browser sent the frame to, the origin of the document
    /// that asked for it, and whether the frame asked for another first.
    opened: HashMap<u32, (Url, Origin, bool)>,
    /// The navigations frames of other renderers asked of a frame, in the
    /// name of an origin the lock does not admit, that the browser passed
    /// on and the renderer has not fetched yet: each by its [`mark`].
    asked: HashMap<u32, Asked>,
}

/// What other renderers' frames asked of a frame: the navigations' marks,
/// the oldest first, and whether one was forgotten for a newer.
#[derive(Debug, Clone, Default)]
struct Asked {
    marks: VecDeque<u64>,
    forgotten: bool,
}

/// The most navigations noted for a frame, of which only the last to be
/// asked is shown.
const MOST_ASKED: usize = 16;

/// What a renderer's navigation in a name not its own is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum InAnothersName {
    /// One the browser passed on to it.
    Asked,
    /// One it may have passed on, and noted no longer: it isn't made.
    Forgotten,
    /// The renderer's lie.
    Never,
}

/// A navigation's address, origin, method and body as one number, which
/// only this process can make: by it the browser knows a navigation it
/// passed on again, and keeps no form's body for it.
fn mark(url: &Url, origin: &Origin, method: &str, kind: &[u8], body: &[u8]) -> u64 {
    static KEY: LazyLock<RandomState> = LazyLock::new(RandomState::new);
    KEY.hash_one((url.as_str(), origin.serialization(), method, kind, body))
}

/// What a frame may do, by where its view stands (G286). What was never
/// its right is a lie whatever that is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Standing {
    /// All its grant gives it.
    Whole,
    /// Its view was told to go: what its `unload` may do for its own site,
    /// cookies, storage and requests, and messages to the frames that
    /// stay; nothing else the user would see or hear or that reaches past
    /// its site. That is dropped, and no lie:
    /// it may have been said before the renderer heard.
    Leaving,
    /// Its view has gone, or its time to go is up: all is dropped, for a
    /// thread that heard late.
    Over,
}

/// Every renderer's grant, by its number.
#[derive(Default)]
pub struct Grants(Mutex<HashMap<u32, Grant>>);

impl Grants {
    pub fn new() -> Arc<Grants> {
        Arc::default()
    }

    fn lock(&self) -> MutexGuard<'_, HashMap<u32, Grant>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Locks renderer `renderer` to `lock`; false if it is locked to
    /// another already, which it stays.
    pub fn set_lock(&self, renderer: u32, lock: Lock) -> bool {
        let mut grants = self.lock();
        let grant = grants.entry(renderer).or_default();
        match &grant.lock {
            Some(held) => *held == lock,
            None => {
                grant.lock = Some(lock);
                true
            }
        }
    }

    /// Gives renderer `renderer` frame `frame`.
    pub fn grant_frame(&self, renderer: u32, frame: u32, grant: FrameGrant) {
        let mut grants = self.lock();
        let held = grants.entry(renderer).or_default();
        held.frames.insert(frame, grant);
        // A new view of a frame that was here before.
        held.going.remove(&frame);
        held.opened.remove(&frame);
        held.asked.remove(&frame);
    }

    /// The browser sends renderer `renderer`'s frame `frame` to `url` for
    /// a document of `origin`, which opened its tab.
    pub(crate) fn opened(&self, renderer: u32, frame: u32, url: Url, origin: Origin) {
        if let Some(grant) = self.lock().get_mut(&renderer) {
            grant.opened.insert(frame, (url, origin, false));
        }
    }

    /// The origin of the document that had the browser send this frame to
    /// `url`, if one did: said once, for the frame's first request. One
    /// for another address is the user's, who went elsewhere meanwhile;
    /// what the tab was opened with stays the page's, should it still come.
    pub(super) fn take_opener(&self, renderer: u32, frame: u32, url: &Url) -> Option<Origin> {
        let mut grants = self.lock();
        let opened = &mut grants.get_mut(&renderer)?.opened;
        let (sent, _, passed) = opened.get_mut(&frame)?;
        if sent != url {
            // Said, since an address changed on its way would look so too,
            // and the page's request then pass for the user's.
            if !std::mem::replace(passed, true) {
                eprintln!(
                    "silver-browser: renderer {renderer}'s frame {frame}, of a tab a page \
                     opened, asked first for another address than the page gave"
                );
            }
            return None;
        }
        opened.remove(&frame).map(|(_, origin, _)| origin)
    }

    /// The browser passes on to renderer `renderer`'s frame `frame` the
    /// navigation to `url` a document of `origin` asked of it. One of an
    /// origin the renderer may not speak for is noted, so that its request
    /// is let through.
    pub(crate) fn asked(
        &self,
        renderer: u32,
        frame: u32,
        (url, origin): (&Url, &Origin),
        post: Option<(&[u8], &str)>,
    ) {
        if let Some(grant) = self.lock().get_mut(&renderer)
            && !(grant.lock.as_ref()).is_some_and(|lock| lock.admits(origin))
        {
            let mark = match post {
                Some((body, kind)) => mark(url, origin, "POST", kind.as_bytes(), body),
                None => mark(url, origin, "GET", b"", b""),
            };
            let asked = grant.asked.entry(frame).or_default();
            if asked.marks.len() == MOST_ASKED {
                asked.marks.pop_front();
                asked.forgotten = true;
            }
            asked.marks.push_back(mark);
        }
    }

    /// Whether `request`, in another's name, is a navigation the browser
    /// passed on to renderer `renderer`'s frame `frame`. It is that once,
    /// and those asked before it are not any more: the renderer makes them
    /// in the order they were asked. No other navigation of the frame, nor
    /// a document it shows, ends what is noted: a page asked for just after
    /// another may still be on its way to the renderer as that one comes.
    fn take_asked(&self, renderer: u32, frame: u32, request: &Request) -> InAnothersName {
        let Some(origin) = request.origin.as_ref().filter(|_| is_navigation(request)) else {
            return InAnothersName::Never;
        };
        let kind = request.headers.get(b"Content-Type").unwrap_or_default();
        let body = request.body.as_deref().unwrap_or_default();
        let mark = mark(&request.url, origin, request.method.as_str(), &kind, body);
        let mut grants = self.lock();
        let Some(asked) = grants
            .get_mut(&renderer)
            .and_then(|grant| grant.asked.get_mut(&frame))
        else {
            return InAnothersName::Never;
        };
        match asked.marks.iter().position(|noted| *noted == mark) {
            Some(at) => {
                asked.marks.drain(..=at);
                InAnothersName::Asked
            }
            None if asked.forgotten => InAnothersName::Forgotten,
            None => InAnothersName::Never,
        }
    }

    /// The view of renderer `renderer`'s frames `frames` stands so from
    /// now on: never better than it did.
    pub(crate) fn stand(&self, renderer: u32, frames: &[u32], standing: Standing) {
        if let Some(grant) = self.lock().get_mut(&renderer) {
            for frame in frames {
                let now = grant.going.entry(*frame).or_insert(standing);
                if *now != Standing::Over {
                    *now = standing;
                }
            }
        }
    }

    /// How renderer `renderer`'s frame `frame` stands.
    pub(crate) fn standing(&self, renderer: u32, frame: u32) -> Standing {
        self.lock()
            .get(&renderer)
            .and_then(|grant| grant.going.get(&frame).copied())
            .unwrap_or(Standing::Whole)
    }

    /// Whether renderer `renderer` was given anything and has not gone.
    pub(crate) fn knows(&self, renderer: u32) -> bool {
        self.lock().contains_key(&renderer)
    }

    /// Whether every frame renderer `renderer` was given is going or gone:
    /// what it says for none in particular is said for one of those.
    pub(crate) fn all_going(&self, renderer: u32) -> bool {
        self.lock().get(&renderer).is_some_and(|grant| {
            !grant.frames.is_empty()
                && grant
                    .frames
                    .keys()
                    .all(|frame| grant.going.contains_key(frame))
        })
    }

    /// Takes frame `frame` from renderer `renderer`.
    pub fn revoke_frame(&self, renderer: u32, frame: u32) {
        if let Some(grant) = self.lock().get_mut(&renderer) {
            grant.frames.remove(&frame);
            grant.opened.remove(&frame);
            grant.asked.remove(&frame);
        }
    }

    /// Frame `frame` of renderer `renderer` commits `url`'s document: a
    /// top-level frame's origin is the top's from now on, and a renderer
    /// not yet locked is locked to its site. A lock never changes: a
    /// document of another site is handed over before it commits.
    pub(crate) fn commit(&self, renderer: u32, frame: u32, url: &Url) {
        let mut grants = self.lock();
        let Some(grant) = grants.get_mut(&renderer) else {
            return;
        };
        let Some(framed) = grant.frames.get_mut(&frame) else {
            return;
        };
        if !framed.cross_site {
            framed.top = url.origin();
            if grant.lock.is_none() {
                grant.lock = Some(Lock::of(url));
            }
        }
    }

    /// Renderer `renderer`'s lock, if it has one.
    pub fn lock_of(&self, renderer: u32) -> Option<Lock> {
        self.lock()
            .get(&renderer)
            .and_then(|grant| grant.lock.clone())
    }

    /// Forgets renderer `renderer`.
    pub fn forget(&self, renderer: u32) {
        self.lock().remove(&renderer);
    }

    /// Renderer `renderer`'s lock and its grant for `frame`.
    pub(crate) fn frame(&self, renderer: u32, frame: u32) -> Result<(Lock, FrameGrant), String> {
        let grants = self.lock();
        let grant = grants
            .get(&renderer)
            .ok_or_else(|| format!("renderer {renderer} was given nothing"))?;
        let lock = grant
            .lock
            .clone()
            .ok_or_else(|| format!("renderer {renderer} is not locked"))?;
        let frame_grant = grant
            .frames
            .get(&frame)
            .cloned()
            .ok_or_else(|| format!("frame {frame} is not renderer {renderer}'s"))?;
        Ok((lock, frame_grant))
    }
}

/// The browser's network, for every renderer.
pub struct NetworkService {
    client: Mutex<Arc<Client>>,
    jar: Arc<Mutex<Jar>>,
    grants: Arc<Grants>,
    /// The fetches in flight, by renderer and the renderer's number for
    /// them, with what aborts each.
    fetches: Arc<Mutex<HashMap<(u32, u64), Running>>>,
    /// Where a top-level document's response of another site than its
    /// renderer's waits, and who is told of it (M34.1); none hands nothing
    /// over.
    handovers: Mutex<Option<Arc<Handovers>>>,
    notify: Mutex<Option<Notify>>,
    /// The tab's word on frames (M34): whether one is shown by another
    /// renderer, whose documents then go there whatever their site; and
    /// who hears of each document committed.
    remote: Mutex<Option<Remote>>,
    committed: Mutex<Option<Committed>>,
    /// Where a navigation's response that makes no document is saved
    /// (M37), and whether a frame's sandbox lets it start one.
    downloads: Mutex<Option<(crate::downloads::Downloads, Allowed)>>,
    /// The service workers its renderers' clients' requests go to first
    /// (M39).
    service_workers: Mutex<Option<crate::service_worker::WeakServiceWorkers>>,
    /// The media URLs of other origins each renderer's initial request
    /// had admitted (M40), whose later ranges it may then have.
    admitted: Admitted,
    sockets: Sockets,
    /// What a test has fetch in the client's place.
    #[cfg(test)]
    pub(super) stand_in: Mutex<Option<Arc<dyn crate::loader::Fetcher>>>,
}

/// What fetches a renderer's `request` (M39 steps 5, 6): through its
/// service workers first, when there are, a navigation by its URL and a
/// subresource by its client, which must be one of a site of `lock`'s
/// or is dropped from the request; else `client`.
fn fetcher_for(
    workers: Option<&crate::service_worker::WeakServiceWorkers>,
    client: &Arc<Client>,
    request: &mut Request,
    lock: &Lock,
) -> Arc<dyn crate::loader::Fetcher> {
    let Some(workers) = workers else {
        return client.clone();
    };
    if let Some(id) = request.client.clone() {
        let admitted = workers
            .upgrade()
            .and_then(|driver| driver.client(&id))
            .is_some_and(|entry| lock.admits(&entry.url.origin()));
        if !admitted {
            request.client = None;
        }
    }
    Arc::new(crate::service_worker::fetch::Intercepting {
        inner: client.clone(),
        workers: workers.clone(),
    })
}

/// Whether the frame the browser numbers so may start a download.
type Allowed = Arc<dyn Fn(u32) -> bool + Send + Sync>;

/// Whether the frame the browser numbers so is shown by another renderer.
type Remote = Arc<dyn Fn(u32) -> bool + Send + Sync>;

/// Who hears that a frame of a renderer commits a document of a URL, and
/// whether the frame is a top-level one.
type Committed = Arc<dyn Fn(u32, u32, &Url, bool) + Send + Sync>;

/// What the browser's tab is told a response waits for it by.
type Notify = Arc<dyn Fn(HandoverNotice) + Send + Sync>;

impl NetworkService {
    /// The service of `client`, whose jar, cache, HSTS hosts and gate are
    /// the browser's, checking renderers against `grants`.
    pub fn new(client: Client, grants: Arc<Grants>) -> Arc<NetworkService> {
        Arc::new(NetworkService {
            jar: client.cookies().clone(),
            client: Mutex::new(Arc::new(client)),
            grants,
            fetches: Arc::default(),
            handovers: Mutex::new(None),
            notify: Mutex::new(None),
            remote: Mutex::new(None),
            committed: Mutex::new(None),
            downloads: Mutex::new(None),
            service_workers: Mutex::new(None),
            admitted: Arc::default(),
            sockets: Arc::default(),
            #[cfg(test)]
            stand_in: Mutex::new(None),
        })
    }

    /// Gives its renderers' clients' requests to `workers` first (M39).
    pub(crate) fn intercept_with(&self, workers: crate::service_worker::WeakServiceWorkers) {
        *self
            .service_workers
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Some(workers);
    }

    /// Saves the downloads of navigations into `downloads` from now on
    /// (M37), of the frames `allowed` lets start them.
    pub(crate) fn save_downloads(&self, downloads: crate::downloads::Downloads, allowed: Allowed) {
        *self
            .downloads
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Some((downloads, allowed));
    }

    /// The client's cookie jar.
    pub fn jar(&self) -> &Arc<Mutex<Jar>> {
        &self.jar
    }

    /// Fetches from now on with `client`, which keeps the same jar:
    /// another user agent (D12). Fetches in flight end with the old.
    pub fn replace_client(&self, client: Client) {
        *self.client.lock().unwrap_or_else(PoisonError::into_inner) = Arc::new(client);
    }

    /// Hands top-level documents of another site than their renderer's
    /// over through `handovers` from now on.
    pub fn hand_over_with(&self, handovers: Arc<Handovers>) {
        *self
            .handovers
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Some(handovers);
    }

    /// Asks `remote` whether a frame is shown by another renderer, and
    /// tells `committed` of each document committed (M34).
    pub(crate) fn watch_frames(&self, remote: Remote, committed: Committed) {
        *self.remote.lock().unwrap_or_else(PoisonError::into_inner) = Some(remote);
        *self
            .committed
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Some(committed);
    }

    /// Tells `notify` of each response handed over.
    pub fn on_handover(&self, notify: Notify) {
        *self.notify.lock().unwrap_or_else(PoisonError::into_inner) = Some(notify);
    }

    /// How many fetches renderer `renderer` has in flight.
    pub fn in_flight(&self, renderer: u32) -> usize {
        self.fetches()
            .keys()
            .filter(|(of, _)| *of == renderer)
            .count()
    }

    /// How many fetches are in flight for whichever renderer.
    #[cfg(test)]
    pub(crate) fn all_in_flight(&self) -> usize {
        self.fetches().len()
    }

    /// How many bytes of renderer `renderer`'s event streams it was sent
    /// and has not taken.
    #[cfg(test)]
    pub(crate) fn untaken(&self, renderer: u32) -> usize {
        let fetches = self.fetches();
        let theirs = fetches.iter().filter(|((of, _), _)| *of == renderer);
        let untaken = theirs.map(|(_, running)| {
            let bytes = running.untaken.bytes.lock();
            *bytes.unwrap_or_else(PoisonError::into_inner)
        });
        untaken.sum()
    }

    fn fetches(&self) -> MutexGuard<'_, HashMap<(u32, u64), Running>> {
        self.fetches.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Serves `message` of renderer `renderer`, answering through `reply`
    /// if it is the network's; gives it back otherwise. Err for what the
    /// protocol does not allow, for which the renderer is killed.
    pub fn serve(
        &self,
        renderer: u32,
        message: ToBrowser,
        reply: &Sender<ToRenderer>,
    ) -> Result<Option<ToBrowser>, String> {
        match message {
            ToBrowser::Fetch {
                id,
                frame,
                streamed,
                request,
            } => {
                let (lock, grant) = self.grants.frame(renderer, frame)?;
                // One that a frame of another site had this one make goes in
                // that frame's name, which the renderer may not speak in
                // otherwise.
                let foreign = (request.origin.as_ref()).is_some_and(|origin| !lock.admits(origin));
                let asked = match foreign {
                    true => self.grants.take_asked(renderer, frame, &request),
                    false => InAnothersName::Never,
                };
                if asked == InAnothersName::Forgotten {
                    send_done(reply, id, Err(NetworkError::Aborted), Vec::new());
                    return Ok(None);
                }
                let asked = asked == InAnothersName::Asked;
                let mut request = checked(*request, streamed, &lock, &grant, asked)?;
                if asked {
                    request.user_activated = false;
                }
                // A new tab's first request is the page's that opened it:
                // the browser says so itself, since the tab's renderer is
                // the new site's and may not speak for that page.
                if request.origin.is_none()
                    && let Some(origin) = self.grants.take_opener(renderer, frame, &request.url)
                {
                    request.origin = Some(origin);
                    request.user_activated = true;
                }
                // A frame going fetches no document and no sound.
                let dropped = match self.grants.standing(renderer, frame) {
                    Standing::Whole => false,
                    Standing::Leaving => streamed,
                    Standing::Over => true,
                };
                if dropped {
                    send_done(reply, id, Err(NetworkError::Aborted), Vec::new());
                    return Ok(None);
                }
                self.start((renderer, frame), id, streamed, request, &lock, reply)?;
                Ok(None)
            }
            ToBrowser::FetchHandedOver {
                id,
                frame,
                handover,
                request,
            } => {
                self.grants.frame(renderer, frame)?;
                let handovers = self
                    .handovers
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .clone()
                    .ok_or("a handover, where none are")?;
                handovers.take(handover, (renderer, frame), id, &request.url, reply)?;
                Ok(None)
            }
            ToBrowser::SocketOpen {
                call,
                id,
                frame,
                request,
                protocols,
            } => {
                let (lock, grant) = self.grants.frame(renderer, frame)?;
                let request = checked(*request, false, &lock, &grant, false)?;
                if !matches!(request.url.scheme(), "http" | "https") {
                    return Err(format!("a WebSocket of {}", request.url.scheme()));
                }
                if self.grants.standing(renderer, frame) != Standing::Whole {
                    let _ = reply.send(&ToRenderer::Answer {
                        call,
                        answer: Answer::SocketOpened {
                            failure: Some("its document went".to_owned()),
                            protocol: String::new(),
                            extensions: String::new(),
                        },
                    });
                    return Ok(None);
                }
                self.open_socket(renderer, call, id, request, protocols, &lock, reply)?;
                Ok(None)
            }
            ToBrowser::SocketSend {
                id,
                binary,
                bytes,
                last,
            } => {
                let mut sockets = self.sockets.lock().unwrap_or_else(PoisonError::into_inner);
                let Some(held) = sockets.get_mut(&(renderer, id)) else {
                    // A socket that ended already, its page not yet told.
                    return Ok(None);
                };
                if held.partial.len() + bytes.0.len() > net::websocket::MAX_MESSAGE {
                    return Err("a WebSocket message past the bound".into());
                }
                held.partial.extend_from_slice(&bytes.0);
                if last {
                    let whole = std::mem::take(&mut held.partial);
                    let Some(socket) = &held.socket else {
                        return Err("a send on a WebSocket not open".into());
                    };
                    match binary {
                        true => socket.send_binary(&whole),
                        false => socket.send_text(
                            std::str::from_utf8(&whole)
                                .map_err(|_| "a WebSocket text message not UTF-8")?,
                        ),
                    }
                }
                Ok(None)
            }
            ToBrowser::SocketClose { id, code, reason } => {
                let code = match code {
                    0 => None,
                    1000 | 3000..=4999 => Some(code as u16),
                    _ => return Err(format!("a WebSocket closed with {code}")),
                };
                if reason.len() > 123 {
                    return Err("a WebSocket close reason past 123 bytes".into());
                }
                let sockets = self.sockets.lock().unwrap_or_else(PoisonError::into_inner);
                if let Some(HeldSocket {
                    socket: Some(socket),
                    ..
                }) = sockets.get(&(renderer, id))
                {
                    socket.close(code, &reason);
                }
                Ok(None)
            }
            ToBrowser::SocketDrop { id } => {
                let mut sockets = self.sockets.lock().unwrap_or_else(PoisonError::into_inner);
                match sockets.get_mut(&(renderer, id)) {
                    // Still opening: it goes once open.
                    Some(held) if held.socket.is_none() => held.dropped = true,
                    // Dropped, the connection closes with 1001.
                    Some(_) => {
                        sockets.remove(&(renderer, id));
                    }
                    None => {}
                }
                Ok(None)
            }
            // Of a fetch that ended meanwhile, nothing.
            ToBrowser::FetchTaken { id, bytes } => {
                if let Some(running) = self.fetches().get(&(renderer, id)) {
                    running.untaken.take(bytes);
                }
                Ok(None)
            }
            ToBrowser::CancelFetch { id } => {
                if let Some(running) = self.fetches().remove(&(renderer, id)) {
                    running.abort.abort();
                }
                Ok(None)
            }
            // A link's `download` attribute (M37): a URL of the renderer's
            // own site, or `data:`, saved by the browser as the frame's
            // sandbox lets it; another site's is the renderer's lie.
            ToBrowser::Download { frame, url, name } => {
                let (lock, grant) = self.grants.frame(renderer, frame)?;
                if url.scheme() != "data" && !lock.admits_url(&url) {
                    return Err(format!("a download of {url}, not the renderer's"));
                }
                if self.grants.standing(renderer, frame) != Standing::Whole {
                    return Ok(None);
                }
                let downloads = self
                    .downloads
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .clone();
                if let Some((downloads, allowed)) = downloads
                    && allowed(frame)
                {
                    let client = self
                        .client
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .clone();
                    let mut request = Request::get(url.clone(), net::Destination::Document)
                        .from_document(url.origin(), true);
                    request.partition = partition(None, &grant)?;
                    crate::downloads::fetch(downloads, client, request, name);
                }
                Ok(None)
            }
            ToBrowser::Cookies {
                call,
                frame,
                url,
                context,
            } => {
                let context = self.cookie_context(renderer, frame, &url, context)?;
                if self.grants.standing(renderer, frame) == Standing::Over {
                    let _ = reply.send(&ToRenderer::Answer {
                        call,
                        answer: Answer::Cookies { cookies: None },
                    });
                    return Ok(None);
                }
                let cookies = self
                    .jar()
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .header(&url, Api::Script, context, SystemTime::now());
                let _ = reply.send(&ToRenderer::Answer {
                    call,
                    answer: Answer::Cookies {
                        cookies: cookies.map(Bytes),
                    },
                });
                Ok(None)
            }
            ToBrowser::SetCookie {
                frame,
                url,
                value,
                context,
            } => {
                let context = self.cookie_context(renderer, frame, &url, context)?;
                if self.grants.standing(renderer, frame) == Standing::Over {
                    return Ok(None);
                }
                self.jar()
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .store(&value.0, &url, Api::Script, context, SystemTime::now());
                Ok(None)
            }
            other => Ok(Some(other)),
        }
    }

    /// The context `document.cookie` of `frame` reads and writes `url`'s
    /// cookies in: the browser's, never laxer for the renderer's word.
    fn cookie_context(
        &self,
        renderer: u32,
        frame: u32,
        url: &Url,
        claimed: Context,
    ) -> Result<Context, String> {
        let (lock, grant) = self.grants.frame(renderer, frame)?;
        if !matches!(url.scheme(), "http" | "https") || !lock.admits_url(url) {
            return Err(format!("the cookies of {url}, not of its site"));
        }
        Ok(Context {
            same_site: claimed.same_site && !grant.cross_site,
            top_level: claimed.top_level && !grant.cross_site,
            safe_method: claimed.safe_method,
            partition: Some(grant.top.site().serialization()),
        })
    }

    /// For how many renderers media was admitted: for the tests.
    #[cfg(test)]
    pub(crate) fn admitted_for(&self) -> usize {
        self.admitted
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .len()
    }

    /// Ends the event streams of renderer `renderer`'s frames `frames`,
    /// which are going: a stream may last for good, and is quiet when it
    /// has nothing to say, so none may outlive its document.
    pub(crate) fn end_streams(&self, renderer: u32, frames: &[u32]) {
        self.end_streams_of(renderer, |frame| frames.contains(&frame));
    }

    fn end_streams_of(&self, renderer: u32, of: impl Fn(u32) -> bool) {
        for ((theirs, _), running) in self.fetches().iter() {
            if *theirs == renderer && running.lasting && of(running.frame) {
                running.abort.abort();
            }
        }
    }

    /// Renderer `renderer`, forgotten by the grants, is gone: its WebSockets
    /// close with 1001, and its event streams end.
    pub fn renderer_gone(&self, renderer: u32) {
        self.end_streams_of(renderer, |_| true);
        self.sockets
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .retain(|(of, _), _| *of != renderer);
        self.admitted
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&renderer);
    }

    /// Opens renderer `renderer`'s WebSocket `id` for `request` (G74) on
    /// a thread of its own, answering call `call` when its handshake is
    /// done; its events go to the renderer as they come.
    #[allow(clippy::too_many_arguments)]
    fn open_socket(
        &self,
        renderer: u32,
        call: u64,
        id: u64,
        request: Request,
        protocols: Vec<String>,
        lock: &Lock,
        reply: &Sender<ToRenderer>,
    ) -> Result<(), String> {
        let refuse = |why: &str| {
            let _ = reply.send(&ToRenderer::Answer {
                call,
                answer: Answer::SocketOpened {
                    failure: Some(why.to_owned()),
                    protocol: String::new(),
                    extensions: String::new(),
                },
            });
        };
        if matches!(lock, Lock::DevTools | Lock::Internal | Lock::File) {
            refuse("Error in connection establishment: not from this page");
            return Ok(());
        }
        {
            let mut sockets = self.sockets.lock().unwrap_or_else(PoisonError::into_inner);
            if sockets.contains_key(&(renderer, id)) {
                return Err(format!("WebSocket {id} again"));
            }
            let theirs = sockets.keys().filter(|(r, _)| *r == renderer).count();
            if theirs >= MAX_RENDERER_SOCKETS {
                drop(sockets);
                refuse("Error in connection establishment: too many WebSockets");
                return Ok(());
            }
            sockets.insert((renderer, id), HeldSocket::default());
        }
        let client = self
            .client
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        let sockets = self.sockets.clone();
        let reply = reply.clone();
        let events_reply = reply.clone();
        let events: crate::loader::SocketEvents = Box::new(move |event| {
            send_socket_event(&events_reply, id, event);
        });
        let opened = thread::Builder::new()
            .name("websocket handshake".to_owned())
            .spawn(move || {
                let result = client.open_websocket(&request, &protocols, events);
                let answer = match result {
                    Ok((agreed, socket)) => {
                        let mut held = sockets.lock().unwrap_or_else(PoisonError::into_inner);
                        match held.get_mut(&(renderer, id)) {
                            Some(entry) if !entry.dropped => entry.socket = Some(socket),
                            // Its page or renderer went while it opened.
                            _ => {
                                held.remove(&(renderer, id));
                            }
                        }
                        Answer::SocketOpened {
                            failure: None,
                            protocol: agreed.protocol,
                            extensions: agreed.extensions,
                        }
                    }
                    Err(failure) => {
                        sockets
                            .lock()
                            .unwrap_or_else(PoisonError::into_inner)
                            .remove(&(renderer, id));
                        Answer::SocketOpened {
                            failure: Some(failure),
                            protocol: String::new(),
                            extensions: String::new(),
                        }
                    }
                };
                let _ = reply.send(&ToRenderer::Answer { call, answer });
            });
        if opened.is_err() {
            self.sockets
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .remove(&(renderer, id));
            refuse("Error in connection establishment: no thread");
        }
        Ok(())
    }

    /// Starts fetching `request`, renderer `renderer`'s fetch `id`, on a
    /// thread of its own, which answers through `reply`.
    fn start(
        &self,
        (renderer, frame): (u32, u32),
        id: u64,
        streamed: bool,
        mut request: Request,
        lock: &Lock,
        reply: &Sender<ToRenderer>,
    ) -> Result<(), String> {
        let untaken = Arc::<Untaken>::default();
        {
            let mut fetches = self.fetches();
            if fetches.contains_key(&(renderer, id)) {
                return Err(format!("fetch {id} again"));
            }
            let theirs = fetches.keys().filter(|(r, _)| *r == renderer).count();
            let streams = fetches
                .iter()
                .filter(|((r, _), running)| *r == renderer && running.lasting)
                .count();
            if theirs >= MAX_RENDERER_FETCHES
                || (request.lasting && streams >= MAX_RENDERER_STREAMS)
            {
                drop(fetches);
                send_done(
                    reply,
                    id,
                    Err(NetworkError::Refused("too many fetches".into())),
                    Vec::new(),
                );
                return Ok(());
            }
            fetches.insert(
                (renderer, id),
                Running {
                    frame,
                    lasting: request.lasting,
                    untaken: untaken.clone(),
                    abort: request.abort.clone(),
                },
            );
        }
        // The frame may have gone since it asked, before the stream was
        // there to be ended with it.
        if request.lasting
            && (self.grants.frame(renderer, frame).is_err()
                || self.grants.standing(renderer, frame) != Standing::Whole)
        {
            request.abort.abort();
        }
        // A `file:` URL is a file renderer's alone; the DevTools panel's
        // renderer fetches nothing (M36).
        let refused = match lock {
            Lock::DevTools => Some("devtools"),
            Lock::Internal => Some("internal"),
            Lock::File => None,
            _ => (request.url.scheme() == "file").then_some("file"),
        };
        if let Some(why) = refused {
            self.fetches().remove(&(renderer, id));
            send_done(
                reply,
                id,
                Err(NetworkError::Refused(why.into())),
                Vec::new(),
            );
            return Ok(());
        }
        // The violations of the request's policies are collected here and
        // go back with its end.
        request.csp = request.csp.map(net::csp::Csp::with_sink);
        let client = self
            .client
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        let fetches = self.fetches.clone();
        let grants = self.grants.clone();
        // A top-level document's response decides, before the renderer
        // has it, what its frame's requests are from then on, or that it
        // goes to the renderer of its site (M34.1).
        let top_level = request.destination == net::Destination::Document;
        let navigation = is_navigation(&request);
        let shown_elsewhere = self
            .remote
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
            .is_some_and(|remote| !top_level && remote(frame));
        let committed = self
            .committed
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        let handovers = self
            .handovers
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        let notify = self
            .notify
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        let downloads = self
            .downloads
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        let lock = lock.clone();
        let answer = reply.clone();
        // A media element's stream goes through Opaque Response Blocking
        // as it comes (M40).
        let media = matches!(
            request.destination,
            net::Destination::Audio | net::Destination::Video
        );
        let mut gate = MediaGate::new(
            media.then(|| ((renderer, frame), &request, self.admitted.clone())),
            self.grants.clone(),
        );
        let service_workers = self
            .service_workers
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        #[cfg(test)]
        let stand_in = self.stand_in.lock().expect("no panic").clone();
        let spawned = thread::Builder::new()
            .name(format!("renderer-{renderer}-fetch"))
            .spawn(move || {
                let reply = answer;
                // A client's request goes to its service worker first.
                let mut request = request;
                let fetcher = fetcher_for(service_workers.as_ref(), &client, &mut request, &lock);
                #[cfg(test)]
                let fetcher = stand_in.unwrap_or(fetcher);
                let abort = request.abort.clone();
                let mut moved: Option<u64> = None;
                // The body of another site's response that makes no
                // document (a download), which no renderer has (M34.7); a
                // download's body is the browser's to save (M37).
                let mut withheld = false;
                let mut refused = false;
                let mut sink: Option<crate::downloads::Sink> = None;
                let result = match streamed {
                    true => fetcher
                        .fetch_streaming(&request, &mut |delivery| match delivery {
                            Delivery::Head(head) if !answers(&request, head) => {
                                refused = true;
                                abort.abort();
                            }
                            Delivery::Body(_) if refused => {}
                            Delivery::Head(head) => {
                                withheld = navigation
                                    && !commits(head)
                                    && head.url_list.last().is_some_and(|url| {
                                        super::frames::elsewhere(&Lock::of(url), &lock)
                                    });
                                if navigation
                                    && let crate::loader::Outcome::Download(essence) =
                                        crate::loader::outcome(head)
                                {
                                    withheld = true;
                                    sink = downloads.as_ref().and_then(|(downloads, allowed)| {
                                        (allowed(frame)
                                            && grants.standing(renderer, frame) == Standing::Whole)
                                            .then(|| {
                                                crate::downloads::start_response(
                                                    downloads, head, &essence, None,
                                                )
                                            })
                                            .flatten()
                                    });
                                    // The browser's from now on: pages take
                                    // the hidden frame of a download out
                                    // once it has begun.
                                    if sink.is_some() {
                                        fetches
                                            .lock()
                                            .unwrap_or_else(PoisonError::into_inner)
                                            .remove(&(renderer, id));
                                    }
                                }
                                if navigation
                                    && commits(head)
                                    && let Some(url) = head.url_list.last()
                                {
                                    let target = Lock::of(url);
                                    // A frame shown by another renderer
                                    // stays so for its parent (M34).
                                    if (shown_elsewhere || super::frames::elsewhere(&target, &lock))
                                        && let (Some(handovers), Some(notify)) =
                                            (&handovers, &notify)
                                    {
                                        let held = handovers.hold(url.clone(), renderer_head(head));
                                        moved = Some(held);
                                        // The renderer that asked is done with it.
                                        fetches
                                            .lock()
                                            .unwrap_or_else(PoisonError::into_inner)
                                            .remove(&(renderer, id));
                                        send_done(&reply, id, Err(NetworkError::Moved), Vec::new());
                                        notify(HandoverNotice {
                                            handover: held,
                                            renderer,
                                            frame,
                                            url: url.clone(),
                                            lock: target,
                                        });
                                        return;
                                    }
                                    if top_level {
                                        grants.commit(renderer, frame, url);
                                    }
                                    if let Some(committed) = &committed {
                                        committed(renderer, frame, url, top_level);
                                    }
                                }
                                if gate.head(head, &reply, id, &abort) {
                                    return;
                                }
                                let _ = reply.send(&ToRenderer::FetchHead {
                                    id,
                                    response: renderer_head(head),
                                });
                            }
                            Delivery::Body(bytes) if gate.body(bytes, &reply, id, &abort) => {}
                            Delivery::Body(bytes) => match (moved, &handovers) {
                                (Some(held), Some(handovers)) => {
                                    if !handovers.body(held, bytes) {
                                        abort.abort();
                                    }
                                }
                                _ if withheld => {
                                    if let Some(saving) = &mut sink
                                        && !saving.write(bytes)
                                    {
                                        sink = None;
                                        abort.abort();
                                    }
                                }
                                _ if request.lasting && !untaken.send(bytes.len(), &abort) => {}
                                _ => send_body(&reply, id, bytes),
                            },
                        })
                        .map(|response| gate.end(&response, &reply, id))
                        // The fetch a blocked response ended, ended as
                        // what the renderer was told.
                        .or_else(|error| gate.blocked().ok_or(error)),
                    false => fetcher.fetch(&request).map(|response| {
                        let response = filtered(response);
                        if answers(&request, &response) {
                            let _ = reply.send(&ToRenderer::FetchHead {
                                id,
                                response: renderer_head(&response),
                            });
                            send_body(&reply, id, &response.body);
                        } else {
                            refused = true;
                        }
                        renderer_head(&response)
                    }),
                };
                // A redirect not followed has no head but its end's.
                refused |= matches!(&result, Ok(head) if !answers(&request, head));
                let result = match refused {
                    true => Err(NetworkError::Refused(
                        "a response the request may not have".into(),
                    )),
                    false => result,
                };
                if let Some(saving) = sink.take() {
                    match &result {
                        Ok(_) => saving.finish(),
                        Err(error) => saving.fail(error.to_string()),
                    }
                }
                let violations = request
                    .csp
                    .as_ref()
                    .map(net::csp::Csp::take_violations)
                    .unwrap_or_default();
                fetches
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .remove(&(renderer, id));
                match (moved, &handovers) {
                    (Some(held), Some(handovers)) => handovers.end(held, result, violations),
                    _ => send_done(&reply, id, result, violations),
                }
            });
        if spawned.is_err() {
            self.fetches().remove(&(renderer, id));
            send_done(
                reply,
                id,
                Err(NetworkError::Io("no thread".into())),
                Vec::new(),
            );
        }
        Ok(())
    }
}

impl super::Serve for NetworkService {
    fn serve(
        &self,
        renderer: u32,
        message: ToBrowser,
        reply: &Sender<ToRenderer>,
    ) -> Result<Option<ToBrowser>, String> {
        NetworkService::serve(self, renderer, message, reply)
    }
}

/// Whether `request` is a navigation: a document's or a frame's, in a
/// navigation's mode.
fn is_navigation(request: &Request) -> bool {
    matches!(
        request.destination,
        net::Destination::Document | net::Destination::Iframe
    ) && request.mode == net::Mode::Navigate
}

/// Why a renderer is ended that streams what is not to be, or the reverse.
pub(crate) const NO_STREAM: &str =
    "a stream that is no navigation's, media element's or event stream's, or the reverse";

/// `request` as the browser makes it for a frame of `grant` in a renderer
/// locked to `lock`; Err for one the renderer may not ask for. In the name
/// of an origin the lock does not admit it asks only for what another's
/// document `asked` of the frame.
fn checked(
    mut request: Request,
    streamed: bool,
    lock: &Lock,
    grant: &FrameGrant,
    asked: bool,
) -> Result<Request, String> {
    // The fetch goes by a request's origin and mode: none, or a
    // navigation's, is the user's own load, whose response no tainting
    // filters. A renderer has that of a navigation alone (M34.7).
    if request.mode == net::Mode::Navigate && !is_navigation(&request) {
        return Err("a fetch in a navigation's mode".into());
    }
    if request.origin.is_none() && !is_navigation(&request) {
        return Err("a request of no origin".into());
    }
    // An event stream reaches the renderer as it comes, past what filters
    // a whole response: so it is `EventSource`'s request alone, whose
    // mode lets no response of another site through but by CORS.
    if request.lasting {
        if request.mode != net::Mode::Cors
            || request.destination != net::Destination::Empty
            || request.method != net::Method::GET
            || request.body.is_some()
        {
            return Err("a lasting fetch that is no event stream's".into());
        }
        // Its `Last-Event-ID` goes without a preflight, and nothing else.
        if let Some((name, _)) = request.headers.iter().find(|(name, value)| {
            !name.eq_ignore_ascii_case(b"Last-Event-ID")
                && !(name.eq_ignore_ascii_case(b"Accept") && *value == b"text/event-stream")
        }) {
            return Err(format!(
                "the field {} on an event stream",
                String::from_utf8_lossy(name)
            ));
        }
    }
    // A navigation's response is streamed, to be handed over at its head
    // when of another site, a media element's (M40) and an event
    // stream's; nothing else is.
    let media = matches!(
        request.destination,
        net::Destination::Audio | net::Destination::Video
    );
    if streamed != (is_navigation(&request) || media || request.lasting) {
        return Err(NO_STREAM.into());
    }
    // What the fetch sets itself, and what servers trust it to have set
    // (cookies, the origin, the fetch's metadata), no renderer sets; nor
    // a method no document may use.
    if request.method.is_forbidden() {
        return Err(format!("the method {}", request.method.as_str()));
    }
    if let Some((name, _)) = request
        .headers
        .iter()
        .find(|(name, value)| net::headers::is_forbidden_request_header(name, value))
    {
        return Err(format!("the field {}", String::from_utf8_lossy(name)));
    }
    if let Some(origin) = &request.origin
        && !asked
        && !lock.admits(origin)
    {
        return Err(format!("a request of {}", origin.serialization()));
    }
    if let Some(initiator) = &request.initiator {
        if !lock.admits(&initiator.origin) {
            return Err(format!(
                "a request initiated by {}",
                initiator.origin.serialization()
            ));
        }
        if !initiator.origin.is_opaque() && initiator.url.origin() != initiator.origin {
            return Err("an initiator whose URL is not of its origin".into());
        }
    }
    // A frame asks in the name of the tab's top-level origin (M33.4).
    if let Some(access) = &request.local_network
        && !lock.admits(&access.origin)
        && access.origin != grant.top
    {
        return Err(format!(
            "local network access for {}",
            access.origin.serialization()
        ));
    }
    if let Referrer::Url(referrer) = &request.referrer
        && !referrer.origin().is_opaque()
        && !lock.admits(&referrer.origin())
    {
        request.referrer = Referrer::None;
    }
    request.partition = partition(request.partition.take(), grant)?;
    Ok(request)
}

/// Whether the browser would take `request` of a renderer that shows the
/// document it is for, or why it would end the renderer: what an engine
/// in one process, a test's, holds its own requests to. The renderer's
/// lock and its frame's grant are what the document's origin and
/// partition make them.
pub(crate) fn would_take(request: &Request, streamed: bool) -> Result<(), String> {
    let lock = match &request.origin {
        Some(origin) => match origin.site() {
            net::Site::Schemeful { scheme, host } => Lock::Site { scheme, host },
            net::Site::Opaque(_) => Lock::Opaque,
        },
        None => Lock::of(&request.url),
    };
    let grant = match &request.partition {
        Some(partition) => FrameGrant {
            top: partition.top.clone(),
            cross_site: partition.cross_site,
        },
        None => FrameGrant {
            top: request
                .origin
                .clone()
                .unwrap_or_else(|| request.url.origin()),
            cross_site: false,
        },
    };
    // A frame's navigation names its container as its initiator. In the
    // browser a frame of another site than its container's is shown by a
    // renderer of its own, which is told of no container.
    let mut request = request.clone();
    if is_navigation(&request)
        && let Some(container) = &request.initiator
        && !lock.admits(&container.origin)
    {
        request.initiator = None;
    }
    checked(request, streamed, &lock, &grant, false).map(drop)
}

/// Tells a renderer of its WebSocket `id`'s `event`, a message in pieces
/// the link carries.
fn send_socket_event(reply: &Sender<ToRenderer>, id: u64, event: net::websocket::SocketEvent) {
    use net::websocket::SocketEvent;
    let message = |binary: bool, bytes: &[u8]| {
        let mut pieces = bytes.chunks(MAX_CHUNK).peekable();
        if pieces.peek().is_none() {
            let _ = reply.send(&ToRenderer::SocketMessage {
                id,
                binary,
                bytes: Bytes(Vec::new()),
                last: true,
            });
        }
        while let Some(piece) = pieces.next() {
            let _ = reply.send(&ToRenderer::SocketMessage {
                id,
                binary,
                bytes: Bytes(piece.to_vec()),
                last: pieces.peek().is_none(),
            });
        }
    };
    match event {
        SocketEvent::Text(text) => message(false, text.as_bytes()),
        SocketEvent::Binary(bytes) => message(true, &bytes),
        SocketEvent::Sent(bytes) => {
            let _ = reply.send(&ToRenderer::SocketSent {
                id,
                bytes: bytes as u64,
            });
        }
        SocketEvent::Closing => {
            let _ = reply.send(&ToRenderer::SocketClosing { id });
        }
        SocketEvent::Closed {
            clean,
            code,
            reason,
            failed,
        } => {
            let _ = reply.send(&ToRenderer::SocketClosed {
                id,
                clean,
                code: u32::from(code),
                reason,
                failed,
            });
        }
    }
}

/// The partition a frame of `grant` is in, the renderer having `claimed`
/// one: its top-level origin the browser's, cross-site if either says
/// so; Err for a claim of another top.
pub(crate) fn partition(
    claimed: Option<Partition>,
    grant: &FrameGrant,
) -> Result<Option<Partition>, String> {
    Ok(match claimed {
        Some(partition) if partition.top != grant.top => {
            return Err(format!(
                "a request in the partition of {}",
                partition.top.serialization()
            ));
        }
        Some(partition) => Some(Partition {
            top: partition.top,
            cross_site: partition.cross_site || grant.cross_site,
        }),
        None if grant.cross_site => Some(Partition {
            top: grant.top.clone(),
            cross_site: true,
        }),
        None => None,
    })
}

/// `response` as a renderer may have it: an opaque one that Opaque
/// Response Blocking stops loses its body and every field but its type.
fn filtered(mut response: Response) -> Response {
    if response.response_type == ResponseType::Opaque && !orb::allowed(&response) {
        response = filtered_head(response);
    }
    response
}

/// Opaque Response Blocking of a renderer's `no-cors` media request of
/// another origin, streamed (M40): the *initial* request's (none, or a
/// range from the first byte) response held until its first bytes show
/// it is audio or video, which admits its URL for the renderer; a later
/// range's let through only for an admitted URL. A response blocked
/// reaches the renderer as `filtered` leaves one: its type alone, no
/// body.
struct MediaGate {
    /// Of a media request: its renderer and frame, its URL, whether it is
    /// initial, and what was admitted.
    of: Option<((u32, u32), Url, bool, Admitted)>,
    grants: Arc<Grants>,
    state: Gate,
}

enum Gate {
    /// Not ORB's: a response of the same origin, or under CORS.
    Through,
    /// The head and the first bytes, waiting for enough to sniff.
    Waiting(Box<Response>, Vec<u8>),
    Open,
    Blocked(Box<Response>),
}

/// `head` as an answer to frame `frame`'s request for `url`.
fn answered(frame: u32, url: &Url, head: &Response) -> Option<AdmittedMedia> {
    let last = head.url_list.last()?;
    Some(AdmittedMedia {
        frame,
        url: url.clone(),
        from: last.origin(),
        path: last.path_str(),
    })
}

impl MediaGate {
    fn new(of: Option<((u32, u32), &Request, Admitted)>, grants: Arc<Grants>) -> MediaGate {
        MediaGate {
            of: of.map(|(asked, request, admitted)| {
                let initial = request.headers.get(b"Range").is_none_or(|range| {
                    let range = String::from_utf8_lossy(&range).replace(' ', "");
                    range.starts_with("bytes=0-")
                });
                (asked, request.url.clone(), initial, admitted)
            }),
            grants,
            state: Gate::Through,
        }
    }

    /// Takes the response's head; whether the gate sent it, or holds it.
    fn head(
        &mut self,
        head: &Response,
        reply: &Sender<ToRenderer>,
        id: u64,
        abort: &AbortHandle,
    ) -> bool {
        let Some(((renderer, frame), url, initial, admitted)) = &self.of else {
            return false;
        };
        if head.response_type != ResponseType::Opaque {
            return false;
        }
        // What is not a later range starts with what can be sniffed, whatever
        // was asked.
        if *initial || !orb::from_later(head) {
            self.state = Gate::Waiting(Box::new(renderer_head(head)), Vec::new());
            return true;
        }
        // By what was seen here alone: where its first answer came from, not
        // only its URL, which may send each request elsewhere.
        let allowed = answered(*frame, url, head).is_some_and(|answer| {
            let admitted = admitted.lock().unwrap_or_else(PoisonError::into_inner);
            admitted.get(renderer).into_iter().flatten().any(|first| {
                (first.frame, &first.url, &first.from) == (answer.frame, &answer.url, &answer.from)
                    && orb::later_allowed(head, first.path == answer.path)
            })
        });
        if allowed {
            self.state = Gate::Open;
            return false;
        }
        self.block(renderer_head(head), reply, id, abort);
        true
    }

    /// Takes a piece of the body; whether the gate took it.
    fn body(
        &mut self,
        bytes: &[u8],
        reply: &Sender<ToRenderer>,
        id: u64,
        abort: &AbortHandle,
    ) -> bool {
        match &mut self.state {
            Gate::Through | Gate::Open => false,
            Gate::Blocked(_) => true,
            Gate::Waiting(_, held) => {
                held.extend_from_slice(bytes);
                if held.len() >= orb::MEDIA_SNIFFED {
                    self.decide(reply, id, abort);
                }
                true
            }
        }
    }

    /// The response's end: what the renderer is told it was.
    fn end(&mut self, response: &Response, reply: &Sender<ToRenderer>, id: u64) -> Response {
        if matches!(self.state, Gate::Waiting(..)) {
            self.decide(reply, id, &AbortHandle::new());
        }
        match &self.state {
            Gate::Blocked(head) => (**head).clone(),
            _ => renderer_head(response),
        }
    }

    /// The head a blocked response was given the renderer as.
    fn blocked(&self) -> Option<Response> {
        match &self.state {
            Gate::Blocked(head) => Some((**head).clone()),
            _ => None,
        }
    }

    fn decide(&mut self, reply: &Sender<ToRenderer>, id: u64, abort: &AbortHandle) {
        let Gate::Waiting(head, held) = std::mem::replace(&mut self.state, Gate::Open) else {
            return;
        };
        if !orb::media_allowed(&head, &held) {
            self.block(*head, reply, id, abort);
            return;
        }
        if let Some(((renderer, frame), url, _, admitted)) = &self.of
            && let Some(answer) = answered(*frame, url, &head)
        {
            let mut admitted = admitted.lock().unwrap_or_else(PoisonError::into_inner);
            // Nothing is kept for a renderer that went meanwhile: it is
            // forgotten before what was admitted for it is.
            if self.grants.knows(*renderer) {
                let known = admitted.entry(*renderer).or_default();
                if !known.contains(&answer) {
                    if known.len() >= MAX_ADMITTED_MEDIA {
                        known.pop_front();
                    }
                    known.push_back(answer);
                }
            }
        }
        let _ = reply.send(&ToRenderer::FetchHead {
            id,
            response: *head,
        });
        send_body(reply, id, &held);
    }

    fn block(&mut self, head: Response, reply: &Sender<ToRenderer>, id: u64, abort: &AbortHandle) {
        let blocked = filtered_head(head);
        let _ = reply.send(&ToRenderer::FetchHead {
            id,
            response: blocked.clone(),
        });
        abort.abort();
        self.state = Gate::Blocked(Box::new(blocked));
    }
}

/// An opaque response's head as Opaque Response Blocking leaves one
/// blocked: its type alone, no body.
fn filtered_head(mut response: Response) -> Response {
    let mut headers = net::HeaderList::new();
    if let Some(content_type) = response.headers.get(b"Content-Type") {
        headers.append(b"Content-Type", &content_type);
    }
    response.headers = headers;
    response.body.clear();
    response
}

/// Whether a response of `head`'s type may answer `request` (Fetch's
/// main fetch and HTTP fetch): an opaque one a no-cors request alone, and
/// a redirect not followed one that asked for it, which an event stream's
/// never does. The fetch and a service worker's answer are held to this
/// where they are made; here it is what leaves for a renderer.
fn answers(request: &Request, head: &Response) -> bool {
    match head.response_type {
        ResponseType::Basic | ResponseType::Cors => true,
        ResponseType::Opaque => request.mode == net::Mode::NoCors,
        ResponseType::OpaqueRedirect => {
            request.redirect == net::Redirect::Manual && !request.lasting
        }
    }
}

/// Whether a navigation's response `head` makes a document: not a
/// download, nor a 204 or 205 (the engine's `outcome`).
fn commits(head: &Response) -> bool {
    !matches!(
        crate::loader::outcome(head),
        crate::loader::Outcome::Download(_) | crate::loader::Outcome::Nothing
    )
}

/// `response`'s head as a renderer may have it: no `Set-Cookie`, which is
/// the jar's alone, and no body, which goes in pieces.
fn renderer_head(response: &Response) -> Response {
    let mut head = Response {
        url_list: response.url_list.clone(),
        status: response.status,
        status_message: response.status_message.clone(),
        headers: response.headers.clone(),
        body: Vec::new(),
        mime_type: response.mime_type.clone(),
        address_space: response.address_space,
        response_type: response.response_type,
        cors_exposed: response.cors_exposed.clone(),
        protocol: response.protocol,
    };
    head.headers.delete(b"Set-Cookie");
    head.headers.delete(b"Set-Cookie2");
    head
}

fn send_body(reply: &Sender<ToRenderer>, id: u64, bytes: &[u8]) {
    for piece in bytes.chunks(MAX_CHUNK) {
        let _ = reply.send(&ToRenderer::FetchBody {
            id,
            bytes: Bytes(piece.to_vec()),
        });
    }
}

fn send_done(
    reply: &Sender<ToRenderer>,
    id: u64,
    result: Result<Response, NetworkError>,
    violations: Vec<net::csp::Violation>,
) {
    let _ = reply.send(&ToRenderer::FetchDone {
        id,
        result,
        violations,
    });
}
