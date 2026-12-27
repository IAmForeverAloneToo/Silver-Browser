//! A media element's resource (M40 step 5, `docs/design/audio-video.md`,
//! "Fetching media"): fetched on a thread of its own, by ranges where the
//! server answers them, into a buffer of byte ranges in memory that the
//! element's pipeline reads as a file ([`MediaReader`], `media`'s
//! `ByteSource`), a read waiting for its bytes. A read far from what is
//! coming starts a ranged request there; a response that ends before the
//! resource does is taken up again from where it stopped. The buffer
//! keeps at most [`MAX_MEDIA_BUFFER`], the ranges farthest behind the
//! reader let go first; past it, the fetch waits for the reader.

use std::collections::BTreeMap;
use std::io::{self, Read, Seek, SeekFrom};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError, Weak};
use std::time::{Duration, Instant};

use net::{AbortHandle, Delivery, Mode, NetworkError, Request, Response, ResponseType};

use super::Fetcher;

/// The most bytes an element's resource keeps in memory.
pub(crate) const MAX_MEDIA_BUFFER: usize = 64 << 20;

/// The most bytes one ranged request asks for: within what one response
/// may carry. The next range follows as one ends.
pub(crate) const MEDIA_RANGE: u64 = 16 << 20;

/// How far past what has come a read waits for the fetch under way
/// rather than starting a ranged request where it is.
const NEAR: u64 = 1 << 20;

/// What is kept behind the reader, for a short way back; and how much it
/// reads before a place it left is no longer one it comes back to.
const BEHIND: u64 = 16 << 20;

/// The least that goes of what is behind, once some does: its range is
/// copied. And the least a fetch gives before one for another of the
/// reader's places ends it.
const LEAST: u64 = 1 << 20;

/// The most places one reader reads at in turn.
const MAX_PLACES: usize = 8;

/// How long a fetch may give nothing and still keep the reader from starting
/// one for another of its places.
const SILENT: Duration = Duration::from_secs(1);

/// No file has bytes after this; what is added to a place stays a number.
const LAST_PLACE: u64 = u64::MAX / 2;

/// How long a read waits between looks at whether its resource is gone.
const LOOK: Duration = Duration::from_millis(100);

/// The most times in a row a ranged fetch is taken up again after it
/// ended early without a byte.
const MAX_RESUMES: u32 = 3;

/// What became of a resource's fetching.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum MediaError {
    /// The network failed it, or the server answered with an error.
    Network(String),
    /// The resource was let go.
    Closed,
}

#[derive(Default)]
struct State {
    /// The bytes come, by their first byte's position; never touching.
    ranges: BTreeMap<u64, Vec<u8>>,
    held: usize,
    /// The resource's length, once a response says it.
    length: Option<u64>,
    /// Whether the server answers ranges (a 206 with `Content-Range`).
    by_ranges: bool,
    /// The first response's head: its URL, type and fields.
    head: Option<Response>,
    /// The fetch under way: where it started, where its next byte goes,
    /// and its number; a fetch whose number is not the latest stops.
    flight: Option<(u64, u64, u64)>,
    abort: Option<AbortHandle>,
    generation: u64,
    /// Whether a whole (not ranged) response came to its end.
    whole: bool,
    failed: Option<MediaError>,
    /// Where the reader is, the last of them, and where it left off before:
    /// an MP4's tracks may lie far apart, each read in turn.
    places: Vec<Place>,
    read: u64,
    /// Whether the reader waits for bytes. One reads at a time: a second
    /// would take this and the last of `places` for its own, and could wait
    /// for what no fetch brings.
    waits: bool,
    /// When the fetch under way began, or last gave bytes.
    gave: Option<Instant>,
    resumes: u32,
}

struct Shared {
    state: Mutex<State>,
    changed: Condvar,
    fetcher: Arc<dyn Fetcher>,
    request: Request,
}

#[derive(Clone, Copy)]
struct Place {
    at: u64,
    /// Where it began to read on to here.
    from: u64,
    /// How much was read when the reader was there last.
    then: u64,
    /// Whether it left it and came back.
    again: bool,
}

impl State {
    /// The reader is at `at`: on from the place it left near there, if any.
    fn reads_at(&mut self, at: u64) {
        let then = self.read;
        let near = |place: &Place| place.at.abs_diff(at) <= NEAR && then - place.then <= BEHIND;
        let last = self.places.len();
        let known = self.places.iter().rposition(near);
        let again = known.is_some_and(|n| n + 1 < last || self.places[n].again);
        let from = known.map_or(at, |n| self.places[n].from.min(at));
        (self.places).retain(|place| place.at.abs_diff(at) > NEAR && then - place.then <= BEHIND);
        if self.places.len() == MAX_PLACES {
            self.places.remove(0);
        }
        self.places.push(Place {
            at,
            from,
            then,
            again,
        });
    }

    /// Whether the fetch come to `next` is soon at `at`, so that none is begun
    /// there. A whole response comes to every place past what it gave.
    fn comes(&self, next: u64, at: u64) -> bool {
        let near = if self.by_ranges { NEAR } else { u64::MAX };
        next <= at && at <= next.saturating_add(near)
    }

    /// Whether the reader waits for what the fetch come to `next` brings: it
    /// comes to its place, or is just past it, what it gave there not read
    /// yet; or it is to give its least before one for the reader begins. If
    /// not, the reader is about to end it, and more would come for nothing.
    fn waits_for(&self, next: u64) -> bool {
        let Some(place) = self.places.last().filter(|_| self.waits) else {
            return false;
        };
        let little = (self.flight).is_some_and(|(from, _, _)| next - from < LEAST);
        let gave = place.at < next && next - place.at <= NEAR;
        little || gave || self.comes(next, place.at)
    }

    /// Whether a fetch come to `next` brought enough ahead of the place it is
    /// for, while the reader reads at others too: its share of the buffer, as
    /// more would push out what was fetched for those; or all up to what was
    /// read at another it comes back to, where this track may well end.
    fn has_enough(&self, next: u64) -> bool {
        let places = self.places.len() as u64;
        let of = self.places.iter().map(|place| place.at);
        let Some(place) = of.filter(|at| *at <= next).max().filter(|_| places > 1) else {
            return false;
        };
        let share = (MAX_MEDIA_BUFFER as u64 - BEHIND) / places;
        let read = |place: &Place| place.again && place.from <= next && next < place.at;
        next - place > share || self.places.iter().any(read)
    }

    /// Whether `response` is of another file than the first was: by its
    /// length, or by its date and tag together, as each server behind a name
    /// may give one of its own. The reference asks for the same length alone
    /// (`HasCompatibleLengths`, in its `resource_multi_buffer_data_provider.cc`)
    /// and plays on over any other change.
    fn other_file(&self, response: &Response, length: Option<u64>) -> bool {
        let Some(first) = &self.head else {
            return false;
        };
        let differs = |name: &[u8]| {
            let both = first.headers.get(name).zip(response.headers.get(name));
            both.is_some_and(|(a, b)| a != b)
        };
        self.length.zip(length).is_some_and(|(a, b)| a != b)
            || differs(b"Last-Modified") && differs(b"ETag")
    }
}

fn lock(shared: &Shared) -> MutexGuard<'_, State> {
    shared.state.lock().unwrap_or_else(PoisonError::into_inner)
}

/// An element's resource; its fetching stops when it is dropped.
pub(crate) struct MediaResource {
    shared: Arc<Shared>,
}

impl MediaResource {
    /// Starts fetching `request` (a media request, its page's policies
    /// on it) with `fetcher`, from the start.
    pub(crate) fn start(fetcher: Arc<dyn Fetcher>, request: Request) -> MediaResource {
        let shared = Arc::new(Shared {
            state: Mutex::default(),
            changed: Condvar::new(),
            fetcher,
            request,
        });
        {
            let mut state = lock(&shared);
            begin(&shared, &mut state, 0);
        }
        MediaResource { shared }
    }

    /// A reader of the resource, at its start.
    pub(crate) fn reader(&self) -> MediaReader {
        MediaReader {
            shared: self.shared.clone(),
            at: 0,
        }
    }

    /// A reader for what opens the resource as a container. An MP4 whose
    /// tables come after its samples, from a server that answers no range,
    /// is waited for whole, if the buffer can hold it.
    pub(crate) fn opener(&self) -> MediaReader {
        let last = self.tables_last().unwrap_or(false);
        let mut state = lock(&self.shared);
        while last
            && !state.by_ranges
            && !state.whole
            && state.failed.is_none()
            && state.held.max(state.length.unwrap_or(0) as usize) <= MAX_MEDIA_BUFFER
        {
            state = self
                .shared
                .changed
                .wait_timeout(state, LOOK)
                .unwrap_or_else(PoisonError::into_inner)
                .0;
        }
        drop(state);
        self.reader()
    }

    /// Whether it is an MP4 whose samples come before its tables, by the
    /// boxes it starts with.
    fn tables_last(&self) -> io::Result<bool> {
        let mut reader = self.reader();
        let mut at = 0;
        while at < NEAR {
            reader.seek(SeekFrom::Start(at))?;
            let mut head = [0; 8];
            reader.read_exact(&mut head)?;
            let size = u32::from_be_bytes([head[0], head[1], head[2], head[3]]);
            match &head[4..] {
                b"mdat" => return Ok(true),
                b"ftyp" | b"free" | b"skip" | b"wide" | b"uuid" if size >= 8 => {
                    at += u64::from(size);
                }
                _ => break,
            }
        }
        Ok(false)
    }

    /// What ends its fetch, and any read that waits for it, once dropped.
    pub(crate) fn ends(&self) -> Ends {
        Ends(Arc::downgrade(&self.shared))
    }

    /// The first response's head, once it came.
    pub(crate) fn head(&self) -> Option<Response> {
        lock(&self.shared).head.clone()
    }

    /// Why fetching failed, if it did.
    pub(crate) fn failed(&self) -> Option<MediaError> {
        lock(&self.shared).failed.clone()
    }

    /// The byte ranges held, as (start, end) pairs: what has come and is
    /// kept.
    #[cfg(test)]
    pub(crate) fn held(&self) -> Vec<(u64, u64)> {
        lock(&self.shared)
            .ranges
            .iter()
            .map(|(start, bytes)| (*start, start + bytes.len() as u64))
            .collect()
    }

    /// The bytes held, asked while a pipeline has the resource.
    #[cfg(test)]
    pub(crate) fn holds(&self) -> impl Fn() -> usize + use<> {
        let shared = Arc::downgrade(&self.shared);
        move || shared.upgrade().map_or(0, |shared| lock(&shared).held)
    }

    /// Whether no fetch is under way: all came, or it failed, or it
    /// waits for a read to want more.
    pub(crate) fn idle(&self) -> bool {
        let state = lock(&self.shared);
        state.flight.is_none() || state.failed.is_some()
    }

    /// The bytes kept in memory.
    pub(crate) fn bytes_held(&self) -> usize {
        lock(&self.shared).held
    }
}

impl Drop for MediaResource {
    fn drop(&mut self) {
        close(&self.shared);
    }
}

/// Ends a [`MediaResource`] that a thread still reads, once dropped.
#[derive(Default)]
pub(crate) struct Ends(Weak<Shared>);

impl Drop for Ends {
    fn drop(&mut self) {
        if let Some(shared) = self.0.upgrade() {
            close(&shared);
        }
    }
}

fn close(shared: &Shared) {
    let mut state = lock(shared);
    state.failed = Some(MediaError::Closed);
    state.generation += 1;
    state.flight = None;
    if let Some(abort) = state.abort.take() {
        abort.abort();
    }
    drop(state);
    shared.changed.notify_all();
}

/// Starts a fetch from `start`, ending the one under way.
fn begin(shared: &Arc<Shared>, state: &mut State, start: u64) {
    if state.failed.is_some() {
        return;
    }
    if let Some(abort) = state.abort.take() {
        abort.abort();
    }
    state.generation += 1;
    let generation = state.generation;
    let abort = AbortHandle::new();
    state.abort = Some(abort.clone());
    state.flight = Some((start, start, generation));
    state.gave = Some(Instant::now());
    // Up to what is held.
    let end = (state.ranges.range(start + 1..).next())
        .map_or(u64::MAX, |(held, _)| *held)
        .min(start.saturating_add(MEDIA_RANGE));
    let mut request = shared.request.clone();
    request.abort = abort;
    request.headers.delete(b"Range");
    request
        .headers
        .append(b"Range", format!("bytes={start}-{}", end - 1).as_bytes());
    let shared = shared.clone();
    let spawned = std::thread::Builder::new()
        .name("media fetch".to_owned())
        .spawn(move || fetch(&shared, &request, start, generation));
    if spawned.is_err() {
        state.failed = Some(MediaError::Network("no thread".to_owned()));
    }
}

/// The first byte's position and the whole length a `Content-Range`
/// says: `bytes a-b/n`, `n` perhaps `*`.
fn content_range(response: &Response) -> Option<(u64, Option<u64>)> {
    let value = response.headers.get(b"Content-Range")?;
    let value = std::str::from_utf8(&value).ok()?.trim();
    let rest = value.strip_prefix("bytes")?.trim_start();
    let (span, length) = rest.split_once('/')?;
    let (first, _) = span.split_once('-')?;
    let first = first.trim().parse().ok()?;
    let length = match length.trim() {
        "*" => None,
        n => Some(n.parse().ok()?),
    };
    Some((first, length))
}

/// Whether `later` may be joined to what came with `first`, by which it was
/// decided what the page may read: both are what it may read or both are
/// not, and without CORS both end at one origin after their redirects. The
/// reference asks the same of every answer (`UrlData::CanAcceptDataFrom` in
/// its `url_index.cc`). HTML asks the origin of a 206 alone ("verify a media
/// response") and nothing of a whole 200; this is stricter on purpose, as
/// the bytes of one would be joined to the others all the same.
fn may_follow(mode: Mode, first: &Response, later: &Response) -> bool {
    let opaque = |response: &Response| response.response_type == ResponseType::Opaque;
    let (one, other) = (first.url_list.last(), later.url_list.last());
    opaque(first) == opaque(later)
        && (mode != Mode::NoCors
            || one == other
            || one.map(net::Url::origin) == other.map(net::Url::origin))
}

fn fetch(shared: &Arc<Shared>, request: &Request, start: u64, generation: u64) {
    let current = |state: &State| state.generation == generation;
    let result = shared.fetcher.fetch_streaming(request, &mut |delivery| {
        let mut state = lock(shared);
        if !current(&state) {
            return;
        }
        match delivery {
            // Before anything of it is taken.
            Delivery::Head(head)
                if (state.head.as_ref())
                    .is_some_and(|first| !may_follow(request.mode, first, head)) =>
            {
                state.failed = Some(MediaError::Network("another resource's".to_owned()));
                if let Some(abort) = state.abort.take() {
                    abort.abort();
                }
            }
            Delivery::Head(head) => {
                let changed = MediaError::Network("the file changed".to_owned());
                let at = match head.status {
                    206 => match content_range(head) {
                        Some((_, length)) if state.other_file(head, length) => {
                            state.failed = Some(changed);
                            0
                        }
                        Some((first, length)) if first == start => {
                            state.by_ranges = true;
                            state.length = length.or(state.length);
                            start
                        }
                        _ => {
                            state.failed = Some(MediaError::Network(
                                "a range not the one asked for".to_owned(),
                            ));
                            0
                        }
                    },
                    200 => {
                        // The server ignored the range: the whole, from
                        // its start.
                        let length = head
                            .headers
                            .get(b"Content-Length")
                            .and_then(|v| std::str::from_utf8(&v).ok()?.trim().parse().ok());
                        if state.other_file(head, length) {
                            state.failed = Some(changed);
                        }
                        state.by_ranges = false;
                        state.length = length.or(state.length);
                        0
                    }
                    status => {
                        state.failed = Some(MediaError::Network(format!("status {status}")));
                        0
                    }
                };
                // Nothing of a failed one is wanted.
                if state.failed.is_some()
                    && let Some(abort) = state.abort.take()
                {
                    abort.abort();
                }
                if state.head.is_none() {
                    state.head = Some(head.clone());
                }
                state.flight = Some((at, at, generation));
            }
            Delivery::Body(bytes) => {
                if state.failed.is_some() {
                    return;
                }
                let Some((from, at, _)) = state.flight else {
                    return;
                };
                state.resumes = 0;
                state.gave = Some(Instant::now());
                keep(&mut state, at, bytes);
                state.flight = Some((from, at + bytes.len() as u64, generation));
                // Told now: the reader may wait for this while the fetch does.
                shared.changed.notify_all();
                // Past the bound, some goes; or the fetch waits for the
                // reader, as it does with enough fetched ahead.
                let next = at + bytes.len() as u64;
                while current(&state) {
                    let full = state.held > MAX_MEDIA_BUFFER;
                    if !full && (state.waits_for(next) || !state.has_enough(next)) {
                        break;
                    }
                    if !full || !evict(&mut state, next) {
                        state = shared
                            .changed
                            .wait_timeout(state, LOOK)
                            .unwrap_or_else(PoisonError::into_inner)
                            .0;
                    }
                }
            }
        }
        drop(state);
        shared.changed.notify_all();
    });
    let mut state = lock(shared);
    if !current(&state) {
        return;
    }
    let (_, at, _) = state.flight.unwrap_or((start, start, generation));
    state.flight = None;
    state.abort = None;
    match result {
        Ok(_) if state.failed.is_some() => {}
        Ok(_) if !state.by_ranges => {
            // A whole response's end is the resource's.
            state.whole = true;
            state.length = Some(state.length.unwrap_or(at).min(at));
        }
        // A range ended short of the resource's end: the next, past what
        // is held.
        Ok(_) if at > start => {
            let next = held_to(&state, at);
            if state.length.is_none_or(|length| next < length) {
                begin(shared, &mut state, next);
            }
        }
        Ok(_) => {}
        Err(_) if state.failed.is_some() => {}
        Err(NetworkError::Aborted) => {}
        Err(error) => {
            // A ranged response that stopped short is taken up again
            // where it stopped, a few times without progress at most.
            let short = state.by_ranges && state.length.is_none_or(|length| at < length);
            if short && state.resumes < MAX_RESUMES {
                state.resumes += 1;
                begin(shared, &mut state, at);
            } else {
                state.failed = Some(MediaError::Network(error.to_string()));
            }
        }
    }
    drop(state);
    shared.changed.notify_all();
}

/// Keeps `bytes` at `at`, merged with the ranges they touch; what was
/// already there stays.
fn keep(state: &mut State, at: u64, bytes: &[u8]) {
    if bytes.is_empty() {
        return;
    }
    let end = at + bytes.len() as u64;
    if held_to(state, at) >= end {
        return;
    }
    // Most often the bytes follow a range and touch no other: added to it.
    let follows = state
        .ranges
        .range(..at)
        .next_back()
        .filter(|(start, kept)| **start + kept.len() as u64 == at)
        .map(|(start, _)| *start);
    let clear = state.ranges.range(at..=end).next().is_none();
    if let (Some(start), true) = (follows, clear)
        && let Some(kept) = state.ranges.get_mut(&start)
    {
        kept.extend_from_slice(bytes);
        state.held += bytes.len();
        return;
    }
    // The ranges that overlap or touch [at, end), taken out and merged.
    let touching: Vec<u64> = state
        .ranges
        .range(..=end)
        .filter(|(start, kept)| **start + kept.len() as u64 >= at)
        .map(|(start, _)| *start)
        .collect();
    let mut first = at;
    let mut last = end;
    let mut pieces = Vec::new();
    for start in touching {
        let kept = state.ranges.remove(&start).unwrap_or_default();
        state.held -= kept.len();
        first = first.min(start);
        last = last.max(start + kept.len() as u64);
        pieces.push((start, kept));
    }
    let mut merged = vec![0u8; (last - first) as usize];
    let place = |merged: &mut Vec<u8>, start: u64, data: &[u8]| {
        let offset = (start - first) as usize;
        merged[offset..offset + data.len()].copy_from_slice(data);
    };
    place(&mut merged, at, bytes);
    // What was there before wins over the same bytes come again.
    for (start, kept) in &pieces {
        place(&mut merged, *start, kept);
    }
    state.held += merged.len();
    state.ranges.insert(first, merged);
}

/// The first place from `at` on that is not held.
fn held_to(state: &State, at: u64) -> u64 {
    (state.ranges.range(..=at).next_back())
        .map_or(at, |(start, kept)| at.max(start + kept.len() as u64))
}

/// Lets go of what is held from `from` to `to`.
fn let_go(state: &mut State, from: u64, to: u64) {
    let within: Vec<u64> = (state.ranges.range(..to))
        .filter(|(start, kept)| *start + kept.len() as u64 > from)
        .map(|(start, _)| *start)
        .collect();
    for start in within {
        let mut kept = state.ranges.remove(&start).unwrap_or_default();
        state.held -= kept.len();
        let end = start + kept.len() as u64;
        if end > to {
            let after = kept.split_off((to - start) as usize);
            state.held += after.len();
            state.ranges.insert(to, after);
        }
        if start < from {
            kept.truncate((from - start) as usize);
            state.held += kept.len();
            state.ranges.insert(start, kept);
        }
    }
}

/// Lets go of some of what is held over the bound, a fetch's next byte being
/// `next`; whether any went. What is well behind the reader goes first; then,
/// of the place it reads at with the most held from there on, the farthest
/// bytes. What this fetch brought waits for the reader; but if that waits
/// itself, others' go, and at last what is before it.
fn evict(state: &mut State, next: u64) -> bool {
    let mut places: Vec<u64> = state.places.iter().map(|place| place.at).collect();
    places.sort_unstable();
    let lowest = (state.ranges.iter().next()).map(|(start, kept)| (*start, kept.len() as u64));
    let behind = places
        .first()
        .map_or(0, |first| first.saturating_sub(BEHIND));
    if let Some((start, len)) = lowest
        && (start + len <= behind || start + LEAST <= behind)
    {
        let_go(state, start, behind);
        return true;
    }
    // Each place's, up to the next's: how much, and which of its last may go.
    let of = |n: usize| {
        let from = if n == 0 { 0 } else { places[n] };
        let to = places.get(n + 1).copied().unwrap_or(u64::MAX);
        let mut within = (state.ranges.range(..to))
            .map(|(start, kept)| (from.max(*start), to.min(start + kept.len() as u64)))
            .filter(|(start, end)| start < end);
        let held: u64 = within.clone().map(|(start, end)| end - start).sum();
        let (start, end) = within.next_back().unwrap_or_default();
        let start = if next <= end { start.max(next) } else { start };
        (held, start, end)
    };
    let of: Vec<(u64, u64, u64)> = (0..places.len()).map(of).collect();
    let most = of.iter().max().filter(|(_, start, end)| start < end);
    let most = most.or_else(|| {
        let any = of.iter().filter(|(_, start, end)| start < end);
        any.max().filter(|_| state.waits_for(next))
    });
    let over = (state.held - MAX_MEDIA_BUFFER) as u64;
    if let Some(&(_, start, end)) = most {
        let_go(state, start.max(end.saturating_sub(over)), end);
        return true;
    }
    let reader = state.places.last().map_or(0, |place| place.at);
    match lowest {
        Some((start, _)) if state.waits_for(next) && start < reader => {
            let_go(state, start, reader.min(start + LEAST));
            true
        }
        _ => false,
    }
}

/// The resource read as a file, a read waiting for its bytes.
pub(crate) struct MediaReader {
    shared: Arc<Shared>,
    at: u64,
}

impl Read for MediaReader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        let mut state = lock(&self.shared);
        state.reads_at(self.at);
        loop {
            // Bytes there: as many as are.
            if let Some((start, kept)) = state.ranges.range(..=self.at).next_back() {
                let end = start + kept.len() as u64;
                if self.at < end {
                    let from = (self.at - start) as usize;
                    let n = buf.len().min(kept.len() - from);
                    buf[..n].copy_from_slice(&kept[from..from + n]);
                    self.at += n as u64;
                    state.read += n as u64;
                    state.waits = false;
                    drop(state);
                    self.shared.changed.notify_all();
                    return Ok(n);
                }
            }
            // A failure first: a failed response's end is no resource's.
            match &state.failed {
                Some(MediaError::Closed) => {
                    return Err(io::Error::new(
                        io::ErrorKind::Interrupted,
                        "the resource went",
                    ));
                }
                Some(MediaError::Network(why)) => return Err(io::Error::other(why.clone())),
                None => {}
            }
            if state.length.is_some_and(|length| self.at >= length) {
                return Ok(0);
            }
            if self.at > LAST_PLACE {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "a place no file has",
                ));
            }
            // What the fetch gave already was let go.
            let coming = (state.flight).is_some_and(|(_, next, _)| state.comes(next, self.at));
            // Come back to one of two places, it lets the fetch for the other
            // give some first, while it does: each would end the other's at
            // once.
            let begun = state.places.last().is_some_and(|place| place.again)
                && state.held <= MAX_MEDIA_BUFFER
                && state.gave.is_some_and(|gave| gave.elapsed() < SILENT)
                && (state.flight).is_some_and(|(from, next, _)| next - from < LEAST);
            if !coming && !begun {
                // Not coming: by a range from here, or (bytes of a whole
                // response let go) the whole again.
                let start = if state.by_ranges { self.at } else { 0 };
                begin(&self.shared, &mut state, start);
            }
            if !state.waits {
                state.waits = true;
                self.shared.changed.notify_all();
            }
            state = self
                .shared
                .changed
                .wait_timeout(state, LOOK)
                .unwrap_or_else(PoisonError::into_inner)
                .0;
        }
    }
}

impl Seek for MediaReader {
    fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        let length = lock(&self.shared).length;
        let at = match to {
            SeekFrom::Start(n) => i128::from(n),
            SeekFrom::Current(n) => i128::from(self.at) + i128::from(n),
            SeekFrom::End(n) => match length {
                Some(length) => i128::from(length) + i128::from(n),
                None => {
                    return Err(io::Error::new(
                        io::ErrorKind::Unsupported,
                        "a seek from an end not known",
                    ));
                }
            },
        };
        if at < 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "a seek before the start",
            ));
        }
        self.at = u64::try_from(at).unwrap_or(u64::MAX);
        Ok(self.at)
    }
}

impl media::ByteSource for MediaReader {
    fn length(&self) -> Option<u64> {
        lock(&self.shared).length
    }

    fn seekable(&self) -> bool {
        let state = lock(&self.shared);
        // By ranges, or all of it held.
        state.by_ranges
            || state.whole
            || state.length.is_some_and(|length| {
                state
                    .ranges
                    .get(&0)
                    .is_some_and(|all| all.len() as u64 >= length)
            })
    }
}

#[cfg(test)]
mod tests {
    use net::test_server::{Reply, TestServer};
    use net::{Client, Destination};

    use super::*;

    #[test]
    fn a_fetch_stops_at_what_another_track_read_but_not_after_a_jump_back() {
        const M: u64 = 1 << 20;
        let enough = |again: bool, next: u64| {
            let place = |from: u64, at: u64| Place {
                at: at * M,
                from: from * M,
                then: 0,
                again,
            };
            let state = State {
                places: vec![place(100, 110), place(80, 90)],
                ..State::default()
            };
            state.has_enough(next * M)
        };
        // Up to its share, half of 48 MiB, the bytes the other read or not.
        assert_eq!([99, 100, 109].map(|n| enough(true, n)), [false, true, true]);
        assert_eq!([99, 100, 109].map(|n| enough(false, n)), [false; 3]);
        assert_eq!(
            [110, 134, 135].map(|n| enough(true, n)),
            [false, false, true]
        );
    }

    #[test]
    fn a_fetch_goes_on_for_a_waiting_reader_only_if_it_waits_for_that() {
        const M: u64 = 1 << 20;
        let place = |at: u64| Place {
            at: at * M,
            from: at * M,
            then: 0,
            again: true,
        };
        let waits = |by_ranges: bool, from: u64, next: u64| {
            let mut state = State {
                places: vec![place(200), place(100)],
                flight: Some((from, next, 0)),
                waits: true,
                by_ranges,
                ..State::default()
            };
            let waits = state.waits_for(next);
            state.waits = false;
            assert!(!state.waits_for(next));
            waits
        };
        assert!(waits(true, 90 * M, 99 * M), "it comes to the place");
        assert!(!waits(true, 90 * M, 99 * M - 1), "it is far from it");
        assert!(waits(false, 90 * M, 92 * M), "a whole one comes to all");
        assert!(waits(true, 90 * M, 101 * M), "it was there just now");
        assert!(!waits(true, 90 * M, 101 * M + 1));
        assert!(!waits(false, 90 * M, 101 * M + 1));
        assert!(waits(true, 200 * M, 201 * M - 1), "its least, first");
        assert!(!waits(true, 200 * M, 201 * M));
    }

    #[test]
    fn a_reader_just_past_a_fetch_gets_its_bytes_from_that_though_the_buffer_is_full() {
        const M: u64 = 1 << 20;
        const PIECE: u64 = 64 << 10;
        let server = TestServer::plain(|request| {
            let head = "HTTP/1.1 206 Partial\r\nContent-Range: bytes 102760448-119537663/314572800\r\nContent-Length: 16777216\r\n\r\n";
            assert_eq!(request.header("Range"), Some("bytes=102760448-119537663"));
            let mut pieces = vec![(Duration::ZERO, head.as_bytes().to_vec())];
            pieces.resize(257, (Duration::from_millis(2), vec![7; PIECE as usize]));
            Reply::Pieces(pieces)
        });
        // Most is held of what is before the fetch, which it may not let go,
        // the rest of a second place.
        let mut state = State {
            places: [0, 200]
                .map(|at| Place {
                    at: at * M,
                    from: at * M,
                    then: 0,
                    again: true,
                })
                .to_vec(),
            ..State::default()
        };
        for (start, len) in [(0, 40), (200, 25)] {
            (state.ranges).insert(start * M, vec![0; (len * M) as usize]);
            state.held += (len * M) as usize;
        }
        let shared = Arc::new(Shared {
            state: Mutex::new(state),
            changed: Condvar::new(),
            fetcher: Arc::new(Client::default()),
            request: Request::get(server.url("/film.mp4"), Destination::Video),
        });
        begin(&shared, &mut lock(&shared), 98 * M);
        let resource = MediaResource { shared };
        let mut reader = resource.reader();
        let (say, told) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            // More than the least it gives in any case, then half of `NEAR`
            // past what it brought.
            for (at, len) in [(98 * M, M + PIECE), (99 * M + PIECE + NEAR / 2, PIECE)] {
                let mut read = vec![0; len as usize];
                reader.seek(SeekFrom::Start(at)).expect("a place");
                let came = reader.read_exact(&mut read).is_ok();
                let _ = say.send(came && read.iter().all(|byte| *byte == 7));
            }
        });
        for part in ["on from the fetch", "past it"] {
            let came = told.recv_timeout(Duration::from_secs(20));
            assert_eq!(came, Ok(true), "{part}");
        }
        assert_eq!(server.requests().len(), 1);
    }

    #[test]
    fn for_a_waiting_reader_the_bytes_read_last_go_and_not_those_read_next() {
        const M: u64 = 1 << 20;
        let place = |at: u64| Place {
            at: at * M,
            from: at * M,
            then: 0,
            again: true,
        };
        let mut state = State {
            places: vec![place(0), place(200), place(100)],
            by_ranges: true,
            ..State::default()
        };
        // Most is held of the first place; the reader waits at the third,
        // which the fetch, begun at 98 MiB, comes to.
        for (start, len) in [(0, 40), (98, 1), (200, 25)] {
            (state.ranges).insert(start * M, vec![0; (len * M) as usize]);
            state.held += (len * M) as usize;
        }
        let next = 99 * M;
        assert!(!evict(&mut state, next), "it does not wait yet");
        state.waits = true;
        assert!(evict(&mut state, next));
        let held: Vec<_> = (state.ranges.iter())
            .map(|(start, kept)| (start / M, kept.len() as u64 / M))
            .collect();
        assert_eq!(held, [(0, 40), (98, 1), (200, 23)]);
        assert_eq!(state.held, MAX_MEDIA_BUFFER);
    }
}
