//! The tab's frames as the browser knows them (M34.1, D33,
//! docs/design/processes.md, "Frames across processes"): the browser
//! numbers every frame of the tab, knows which renderer's engine has it
//! and which renderer shows its documents when another does, and carries
//! what one frame posts to a frame of another renderer, the sender's
//! frame and origin checked against the renderer that sent it.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use net::{Origin, Url};

use super::network::{Grants, Lock, Standing};
use crate::ipc::{Answer, Sender, ToBrowser, ToRenderer, WireTask};

/// What the browser knows of a frame it numbered.
#[derive(Debug, Clone)]
pub(crate) struct FrameInfo {
    /// The renderer whose engine has the frame: its parent's, or, for a
    /// tab's top-level frame, its own.
    pub(crate) renderer: u32,
    pub(crate) parent: Option<u32>,
    /// Its document's origin and URL, as the browser last saw one commit.
    pub(crate) origin: Option<Origin>,
    pub(crate) url: Option<Url>,
    /// The sandboxing flags its parent says its next document is made
    /// with.
    pub(crate) sandbox: u32,
    /// The renderer and view showing its documents, when another
    /// renderer's do.
    pub(crate) root: Option<(u32, u32)>,
}

/// What the frames' service tells the browser's tab.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum FrameEvent {
    /// Frame `key`, shown by another renderer, left its parent's page.
    /// Whether its page took it out, or it navigated.
    Dropped(u32, bool),
    /// The page frame `key` is in was left and kept (`true`), or is shown
    /// again.
    Away(u32, bool),
    /// Frame `key`'s renderer has the document of this URL to show next:
    /// these frames of other renderers were in the one it goes in place of.
    Committed(u32, Box<Url>, Vec<u32>),
    /// A frame was asked to go where no other may send it: why it stays.
    Refused(String),
}

/// The frames' service's events that the tab has not taken, in the order
/// they came: one of a kind for a frame, however often its page says it
/// while the browser's window is held. A later word takes an earlier's
/// place; that a frame left is said once.
#[derive(Default)]
pub(crate) struct FrameEvents(Mutex<VecDeque<FrameEvent>>);

impl FrameEvents {
    fn events(&self) -> MutexGuard<'_, VecDeque<FrameEvent>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(crate) fn push(&self, event: FrameEvent) {
        let mut events = self.events();
        let earlier = events.iter().position(|earlier| match (earlier, &event) {
            (FrameEvent::Dropped(a, _), FrameEvent::Dropped(b, _))
            | (FrameEvent::Away(a, _), FrameEvent::Away(b, _))
            | (FrameEvent::Committed(a, ..), FrameEvent::Committed(b, ..)) => a == b,
            (FrameEvent::Refused(_), FrameEvent::Refused(_)) => true,
            _ => false,
        });
        if let Some(earlier) = earlier {
            if matches!(event, FrameEvent::Dropped(..)) {
                return;
            }
            events.remove(earlier);
        }
        events.push_back(event);
    }

    pub(crate) fn next(&self) -> Option<FrameEvent> {
        self.events().pop_front()
    }

    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.events().len()
    }
}

/// The tab's frames, by the browser's numbers, and where to send what is
/// posted to each.
#[derive(Default)]
pub(crate) struct Registry {
    pub(crate) frames: HashMap<u32, FrameInfo>,
    next: u32,
    senders: HashMap<u32, Sender<ToRenderer>>,
    /// The frames dropped, by their pages' renderers, which may yet say
    /// what they said of them before they heard so: no lie.
    dropped: HashSet<(u32, u32)>,
}

impl Registry {
    /// A new frame's number.
    pub(crate) fn number(&mut self) -> u32 {
        self.next += 1;
        self.next
    }

    /// Renderer `renderer` is reached through `sender` from now on.
    pub(crate) fn reach(&mut self, renderer: u32, sender: Sender<ToRenderer>) {
        self.senders.insert(renderer, sender);
    }

    /// Forgets renderer `renderer`'s way in.
    pub(crate) fn unreach(&mut self, renderer: u32) {
        self.senders.remove(&renderer);
        self.dropped.retain(|(of, _)| *of != renderer);
    }

    /// Frame `key` is no more.
    pub(crate) fn remove(&mut self, key: u32) {
        if let Some(info) = self.frames.remove(&key) {
            self.dropped.insert((info.renderer, key));
        }
    }

    /// The frames of other renderers in the page of frame `key` that the
    /// page's own renderer has.
    pub(crate) fn framed_by(&self, key: u32) -> Vec<u32> {
        let Some(renderer) = self.host(key) else {
            return Vec::new();
        };
        self.subtree(key)
            .into_iter()
            .filter(|child| *child != key)
            .filter(|child| {
                self.frames
                    .get(child)
                    .is_some_and(|info| info.renderer == renderer && info.root.is_some())
            })
            .collect()
    }

    /// Frame `key` and the frames in it that its own renderer shows.
    pub(crate) fn shown_with(&self, key: u32) -> Vec<u32> {
        let mut out = vec![key];
        let mut at = 0;
        while at < out.len() {
            let parent = out[at];
            out.extend(
                self.frames
                    .iter()
                    .filter(|(_, info)| info.parent == Some(parent) && info.root.is_none())
                    .map(|(child, _)| *child),
            );
            at += 1;
        }
        out
    }

    /// The outermost frame `key` is in or is: one of the tab's page's own
    /// renderer.
    pub(crate) fn outermost(&self, key: u32) -> u32 {
        let mut at = key;
        while let Some(parent) = self.frames.get(&at).and_then(|info| info.parent) {
            if self
                .frames
                .get(&parent)
                .is_none_or(|info| info.parent.is_none())
            {
                break;
            }
            at = parent;
        }
        at
    }

    /// The renderer showing frame `key`'s documents.
    pub(crate) fn host(&self, key: u32) -> Option<u32> {
        let info = self.frames.get(&key)?;
        Some(info.root.map_or(info.renderer, |(renderer, _)| renderer))
    }

    /// Frame `key`'s ancestors, its parent first: the browser's number,
    /// origin and URL of each.
    pub(crate) fn ancestors(&self, key: u32) -> Vec<(u32, Origin, Option<Url>)> {
        let mut out = Vec::new();
        let mut at = self.frames.get(&key).and_then(|info| info.parent);
        while let Some(ancestor) = at {
            let info = self.frames.get(&ancestor);
            out.push((
                ancestor,
                info.and_then(|info| info.origin.clone())
                    .unwrap_or_else(Origin::new_opaque),
                info.and_then(|info| info.url.clone()),
            ));
            at = info.and_then(|info| info.parent);
            if out.len() > crate::MAX_FRAME_DEPTH + 1 {
                break;
            }
        }
        out
    }

    /// Frame `key` and the frames under it.
    pub(crate) fn subtree(&self, key: u32) -> Vec<u32> {
        let mut out = vec![key];
        let mut at = 0;
        while at < out.len() {
            let parent = out[at];
            out.extend(
                self.frames
                    .iter()
                    .filter(|(_, info)| info.parent == Some(parent))
                    .map(|(child, _)| *child),
            );
            at += 1;
        }
        out
    }
}

pub(crate) type SharedRegistry = Arc<Mutex<Registry>>;

pub(crate) fn lock(registry: &SharedRegistry) -> MutexGuard<'_, Registry> {
    registry.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The frames' service: numbers for new frames, posts between renderers,
/// the frames dropped and their parents' word on their sandboxing.
pub(crate) struct FramesService {
    registry: SharedRegistry,
    grants: Arc<Grants>,
    events: Arc<FrameEvents>,
    wake: crate::loader::Waker,
}

impl FramesService {
    pub(crate) fn new(
        registry: SharedRegistry,
        grants: Arc<Grants>,
        events: Arc<FrameEvents>,
        wake: crate::loader::Waker,
    ) -> Arc<FramesService> {
        Arc::new(FramesService {
            registry,
            grants,
            events,
            wake,
        })
    }

    fn tell(&self, event: FrameEvent) {
        self.events.push(event);
        (self.wake)();
    }

    /// Whether frame `key` is one renderer `renderer`'s engines have, or
    /// had until it was dropped.
    fn has(&self, renderer: u32, key: u32) -> bool {
        let registry = lock(&self.registry);
        registry.dropped.contains(&(renderer, key))
            || registry
                .frames
                .get(&key)
                .is_some_and(|info| info.renderer == renderer)
    }
}

impl super::Serve for FramesService {
    fn serve(
        &self,
        renderer: u32,
        message: ToBrowser,
        reply: &Sender<ToRenderer>,
    ) -> Result<Option<ToBrowser>, String> {
        match message {
            ToBrowser::NewFrame { call, parent } => {
                let (_, grant) = self.grants.frame(renderer, parent)?;
                if self.grants.standing(renderer, parent) != Standing::Whole {
                    let _ = reply.send(&ToRenderer::Answer {
                        call,
                        answer: Answer::Frame { key: None },
                    });
                    return Ok(None);
                }
                let key = {
                    let mut registry = lock(&self.registry);
                    let key = registry.number();
                    registry.frames.insert(
                        key,
                        FrameInfo {
                            renderer,
                            parent: Some(parent),
                            origin: None,
                            url: None,
                            sandbox: 0,
                            root: None,
                        },
                    );
                    key
                };
                // A frame of its parent's renderer is of its parent's site:
                // its place in the tab is its parent's.
                self.grants.grant_frame(renderer, key, grant);
                // Its parent was told to go meanwhile.
                let stands = self.grants.standing(renderer, parent);
                if stands != Standing::Whole {
                    self.grants.stand(renderer, &[key], stands);
                }
                let _ = reply.send(&ToRenderer::Answer {
                    call,
                    answer: Answer::Frame { key: Some(key) },
                });
                Ok(None)
            }
            ToBrowser::PostFrame { from, to, task } => {
                if let Some(from) = from {
                    self.grants.frame(renderer, from)?;
                }
                let lock_held = self.grants.lock_of(renderer);
                let admitted =
                    |origin: &Origin| lock_held.as_ref().is_some_and(|held| held.admits(origin));
                match &task {
                    WireTask::Message { origin, .. } => {
                        let own = origin == "null"
                            || Url::parse(origin).is_ok_and(|url| {
                                admitted(&url.origin()) && url.origin().serialization() == *origin
                            });
                        if !own {
                            return Err(format!("a message from {origin}"));
                        }
                    }
                    WireTask::Navigate {
                        origin, from_file, ..
                    } => {
                        if !admitted(origin) {
                            return Err(format!("a navigation by {}", origin.serialization()));
                        }
                        if *from_file && lock_held != Some(Lock::File) {
                            return Err("a navigation by a file, which it has none of".to_owned());
                        }
                    }
                }
                let registry = lock(&self.registry);
                let Some(host) = registry.host(to) else {
                    return Ok(None);
                };
                // One going navigates no other frame. Its messages are
                // heard, but by a frame that goes too: a widget's last word
                // is not lost to its page's taking it out. Its window is
                // none to answer by then.
                let standing = match from {
                    Some(from) => self.grants.standing(renderer, from),
                    None if self.grants.all_going(renderer) => Standing::Leaving,
                    None => Standing::Whole,
                };
                let heard = match standing {
                    Standing::Whole => true,
                    Standing::Leaving => {
                        matches!(task, WireTask::Message { .. })
                            && self.grants.standing(host, to) == Standing::Whole
                    }
                    Standing::Over => false,
                };
                if !heard {
                    return Ok(None);
                }
                // Where a page may send another frame is the browser's to
                // say, not its renderer's.
                if let WireTask::Navigate { url, from_file, .. } = &task {
                    let framed = (registry.frames.get(&to)).is_some_and(|to| to.parent.is_some());
                    let why = crate::frames::refused_by_another(url, *from_file, framed);
                    if let Some(why) = why {
                        drop(registry);
                        if !why.is_empty() {
                            self.tell(FrameEvent::Refused(why));
                        }
                        return Ok(None);
                    }
                }
                if let WireTask::Navigate {
                    url, post, origin, ..
                } = &task
                {
                    let post = post
                        .as_ref()
                        .map(|(body, kind)| (&body.0[..], kind.as_str()));
                    self.grants.asked(host, to, (url, origin), post);
                }
                let from = from.filter(|_| standing == Standing::Whole);
                if let Some(sender) = registry.senders.get(&host) {
                    let _ = sender.send(&ToRenderer::FrameTask { from, to, task });
                }
                Ok(None)
            }
            ToBrowser::FrameDropped { key, removed } => {
                if !self.has(renderer, key) {
                    return Err(format!("frame {key}, not of the renderer's pages"));
                }
                self.tell(FrameEvent::Dropped(key, removed));
                Ok(None)
            }
            ToBrowser::FrameAway { key, away } => {
                if !self.has(renderer, key) {
                    return Err(format!("frame {key}, not of the renderer's pages"));
                }
                self.tell(FrameEvent::Away(key, away));
                Ok(None)
            }
            ToBrowser::FramePolicy { key, sandbox } => {
                if !self.has(renderer, key) {
                    return Err(format!("frame {key}, not of the renderer's pages"));
                }
                if let Some(info) = lock(&self.registry).frames.get_mut(&key) {
                    info.sandbox = sandbox;
                }
                Ok(None)
            }
            other => Ok(Some(other)),
        }
    }
}

/// Whether renderer `renderer` shows frame `info`'s documents: its
/// root's, or else its parent's.
pub(crate) fn lock_matches(info: &FrameInfo, renderer: u32) -> bool {
    info.root.map_or(info.renderer, |(root, _)| root) == renderer
}

/// Whether a document of `lock`'s site goes to another renderer than
/// `held`'s: one of a site, not its renderer's.
pub(crate) fn elsewhere(lock: &Lock, held: &Lock) -> bool {
    *lock != Lock::Opaque && lock != held
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_frame_has_one_event_of_a_kind_waiting() {
        let events = FrameEvents::default();
        let url = |of: &str| Box::new(Url::parse(of).expect("a URL"));
        for n in 0..1000 {
            events.push(FrameEvent::Away(1, n % 2 == 0));
            events.push(FrameEvent::Away(2, true));
            events.push(FrameEvent::Committed(7, url("http://a.test/"), vec![1]));
            events.push(FrameEvent::Dropped(2, n == 0));
        }
        // What came last stands last: a page left is heard of after the
        // document that goes in its place.
        events.push(FrameEvent::Committed(7, url("http://b.test/"), vec![1, 2]));
        events.push(FrameEvent::Away(1, true));
        let left: Vec<FrameEvent> = std::iter::from_fn(|| events.next()).collect();
        let expected = [
            FrameEvent::Dropped(2, true),
            FrameEvent::Away(2, true),
            FrameEvent::Committed(7, url("http://b.test/"), vec![1, 2]),
            FrameEvent::Away(1, true),
        ];
        assert_eq!(left, expected);
        events.push(FrameEvent::Dropped(2, false));
        assert_eq!(events.next(), Some(FrameEvent::Dropped(2, false)));
        assert_eq!(events.next(), None);
    }

    #[test]
    fn a_renderer_sends_another_frame_only_where_a_link_of_a_page_goes() {
        use super::super::Serve;
        use super::super::network::FrameGrant;
        let url = |of: &str| Url::parse(of).expect("a URL");
        let web = "http://a.test/";
        // Frame 7 of renderer 1, which asks; frame 9 at the top and frame
        // 10 in it, of renderer 2.
        for (page, from_file) in [(web, false), ("file:///a/page.html", true)] {
            let grants = Grants::new();
            assert!(grants.set_lock(1, Lock::of(&url(page))));
            let registry = SharedRegistry::default();
            for (renderer, key, parent) in [(1, 7, Some(9)), (2, 9, None), (2, 10, Some(9))] {
                let grant = FrameGrant {
                    top: url(web).origin(),
                    cross_site: true,
                };
                grants.grant_frame(renderer, key, grant);
                let info = FrameInfo {
                    renderer,
                    parent,
                    origin: None,
                    url: None,
                    sandbox: 0,
                    root: None,
                };
                lock(&registry).frames.insert(key, info);
            }
            let ((mut told, _), (_, telling)) = crate::ipc::duplex();
            lock(&registry).reach(2, Sender::new(telling));
            let events = Arc::new(FrameEvents::default());
            let service =
                FramesService::new(registry.clone(), grants, events.clone(), Arc::new(|| {}));
            let ((_heard, _), (_, replies)) = crate::ipc::duplex();
            let reply = Sender::<ToRenderer>::new(replies);
            let mut went = Vec::new();
            for (to, top, framed) in [
                ("http://b.test/", true, true),
                ("https://b.test/", true, true),
                ("about:blank", true, true),
                ("data:text/html,x", false, true),
                ("file:///a/other.html", from_file, from_file),
                ("about:settings", false, false),
                ("about:silver", false, false),
                ("about:nothing", false, false),
                ("blob:null/none", false, false),
                ("mailto:a@b.test", false, false),
                ("javascript:1", false, false),
            ] {
                for (key, goes) in [(9, top), (10, framed)] {
                    let task = WireTask::Navigate {
                        url: Box::new(url(to)),
                        replace: false,
                        post: None,
                        origin: url(page).origin(),
                        from_file,
                    };
                    let message = ToBrowser::PostFrame {
                        from: Some(7),
                        to: key,
                        task,
                    };
                    let served = service.serve(1, message, &reply);
                    assert!(matches!(served, Ok(None)), "{to}: {served:?}");
                    if goes {
                        went.push((key, url(to)));
                    }
                    // The person hears why, but of a script's address.
                    let said = events.next();
                    let silent = goes || to.starts_with("javascript:");
                    assert_eq!(said.is_none(), silent, "{page}, {to}, {key}: {said:?}");
                }
            }
            // The pipe ends with the way in.
            lock(&registry).unreach(2);
            let mut reached = Vec::new();
            while let Ok(Some(message)) = crate::ipc::read_message::<ToRenderer>(&mut told) {
                match message {
                    ToRenderer::FrameTask {
                        to,
                        task: WireTask::Navigate { url, .. },
                        ..
                    } => reached.push((to, *url)),
                    other => panic!("{other:?}"),
                }
            }
            assert_eq!(reached, went, "{page}");
        }
    }

    /// A request a renderer may make in another site's name: the one the
    /// browser passed on for a frame of that site, as it was, and once.
    #[test]
    fn a_navigation_asked_by_another_site_is_requested_once_and_as_asked() {
        use super::super::network::{FrameGrant, NetworkService};
        use super::super::process::{Serve, Services};
        use net::test_server::{Reply, TestServer};
        let server = TestServer::plain(|_| Reply::ok("text/html", b"x"));
        let site = server.url("/").origin();
        let other = Url::parse("http://other.test/").expect("a URL").origin();
        let form = |body: &str| Some((crate::ipc::Bytes(body.into()), "text/plain".to_owned()));
        for post in [None, form("a=1")] {
            let grants = Grants::new();
            assert!(grants.set_lock(1, Lock::of(&server.url("/"))));
            assert!(grants.set_lock(
                2,
                Lock::of(&Url::parse("http://other.test/").expect("a URL"))
            ));
            let registry = SharedRegistry::default();
            for (renderer, key, parent) in [(1, 7, None), (1, 8, Some(7)), (2, 9, Some(7))] {
                let grant = FrameGrant {
                    top: site.clone(),
                    cross_site: renderer == 2,
                };
                grants.grant_frame(renderer, key, grant);
                let info = FrameInfo {
                    renderer,
                    parent,
                    origin: None,
                    url: None,
                    sandbox: 0,
                    root: None,
                };
                lock(&registry).frames.insert(key, info);
            }
            let services = Services(vec![
                NetworkService::new(net::Client::default(), grants.clone()),
                FramesService::new(registry, grants.clone(), Arc::default(), Arc::new(|| {})),
            ]);
            let ((_heard, _), (_, replies)) = crate::ipc::duplex();
            let reply = Sender::<ToRenderer>::new(replies);
            let ask_for = |by: u32, origin: &Origin, path: &str| {
                let task = WireTask::Navigate {
                    url: Box::new(server.url(path)),
                    replace: false,
                    post: post.clone(),
                    origin: origin.clone(),
                    from_file: false,
                };
                let message = ToBrowser::PostFrame {
                    from: None,
                    to: 7,
                    task,
                };
                services.serve(by, message, &reply).map(drop)
            };
            let ask = |by: u32, origin: &Origin| ask_for(by, origin, "/asked");
            let whole = FrameGrant {
                top: site.clone(),
                cross_site: false,
            };
            let fetches = std::cell::Cell::new(0);
            let fetch = |frame: u32, path: &str, body: Option<&str>, origin: &Origin| {
                let destination = net::Destination::Document;
                let mut request = match body {
                    Some(body) => {
                        net::Request::post(server.url(path), destination, body.into(), "text/plain")
                    }
                    None => net::Request::get(server.url(path), destination),
                };
                request.origin = Some(origin.clone());
                fetches.set(fetches.get() + 1);
                let message = ToBrowser::Fetch {
                    id: fetches.get(),
                    frame,
                    streamed: true,
                    request: Box::new(request),
                };
                services.serve(1, message, &reply).map(drop)
            };
            let body = post.is_some().then_some("a=1");
            let refused = |served: Result<(), String>, what: &str| {
                let why = served.expect_err(what);
                assert!(
                    why.contains("a request of http://other.test"),
                    "{what}: {why}"
                );
            };
            refused(fetch(7, "/asked", body, &other), "asked by no one");
            // Renderer 1 can't ask it of itself in the other's name.
            assert!(ask(1, &other).is_err());
            refused(fetch(7, "/asked", body, &other), "asked by itself");
            ask(2, &other).expect("no lie");
            refused(fetch(7, "/else", body, &other), "another address");
            refused(fetch(8, "/asked", body, &other), "another frame");
            refused(fetch(7, "/asked", Some("a=2"), &other), "another body");
            let third = Url::parse("http://third.test/").expect("a URL").origin();
            assert!(fetch(7, "/asked", body, &third).is_err(), "another origin");
            fetch(7, "/asked", body, &other).expect("as it was asked");
            refused(fetch(7, "/asked", body, &other), "a second time");
            // Those asked before it are not made any more; one of so many
            // that it was forgotten isn't made, and is no lie.
            for path in ["/one", "/two"] {
                ask_for(2, &other, path).expect("no lie");
            }
            fetch(7, "/two", body, &other).expect("the later");
            refused(fetch(7, "/one", body, &other), "the earlier");
            for n in 0..20 {
                ask_for(2, &other, &format!("/many{n}")).expect("no lie");
            }
            for n in 0..20 {
                fetch(7, &format!("/many{n}"), body, &other).expect("no lie");
            }
            let went = |path: &str| server.requests().iter().any(|r| r.target == path);
            let began = std::time::Instant::now();
            while !went("/many19") {
                assert!(began.elapsed() < std::time::Duration::from_secs(30));
                std::thread::sleep(std::time::Duration::from_millis(2));
            }
            assert!((0..4).all(|n| !went(&format!("/many{n}"))));
            // The frame gone, nothing is noted for it.
            ask_for(2, &other, "/last").expect("no lie");
            grants.grant_frame(1, 7, whole.clone());
            refused(fetch(7, "/last", body, &other), "of a view that went");
        }
    }
}
