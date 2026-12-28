//! What the browser's relay to the decoder processes decides
//! (docs/design/video.md, "The relay"): which renderer has a process and
//! which waits, what is passed on, who is ended, and why. It takes a
//! message or a time and gives back what is to be done ([`Act`]), in
//! order; `service::media` does it. It has no thread and no clock, so
//! that tests and the fuzz target drive the whole of it.
//!
//! It trusts neither side. A renderer that breaks a rule is a [`Breach`],
//! for which it is ended; a decoder process that does is killed, which to
//! its renderer is one that died.

use std::collections::{BTreeMap, VecDeque};
use std::time::Duration;

use super::streams::{Breach, Streams, Verdict};
use super::wire::{CodecEnd, FromCodec, ToCodec};

/// The decoder processes there are at once: one a container.
pub const MAX_DECODERS: usize = 8;
/// Those of one tab, which leaves some to the others.
pub const MAX_TAB_DECODERS: usize = 4;
/// How often a site's decoders, or a tab's, may end in [`ENDS_WINDOW`]:
/// then neither gets another until some of them are that long ago.
pub const MAX_ENDS: usize = 10;
pub const ENDS_WINDOW: Duration = Duration::from_secs(5 * 60);
/// The sites and the tabs whose ends are kept, each: past it the one that
/// ended longest ago is forgotten.
pub const MAX_ENDED: usize = 512;
/// How long a stream may be owed an answer, the machine awake, by a
/// process that uses no processor time.
pub const HANG: Duration = Duration::from_secs(5);
/// How long in any case.
pub const HANG_CAP: Duration = Duration::from_secs(15);
/// How long a process may take to be ready.
pub const READY_IN: Duration = Duration::from_secs(10);
/// How long it is kept without a stream.
pub const IDLE: Duration = Duration::from_secs(10);
/// The CPU time in a look's interval that says a process works.
pub const WORKING: Duration = Duration::from_millis(10);

/// Something to do, in the order given.
#[derive(Debug, Clone, PartialEq)]
pub enum Act {
    /// Start decoder process `process`, and say how it went
    /// ([`Relay::started`]).
    Start { process: u32 },
    /// Send it `message`.
    Send { process: u32, message: ToCodec },
    /// Kill it; [`Relay::ended`] follows, as for one that ends by itself.
    Kill { process: u32 },
    /// Send renderer `renderer` what its decoder said.
    Tell { renderer: u32, message: FromCodec },
    /// Tell it that its decoder is gone, with its streams up to `last`.
    Ended {
        renderer: u32,
        last: u32,
        why: CodecEnd,
    },
}

/// Why a process did not start.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NoStart {
    /// No container is free: other browsers have them, or one of ours is
    /// yet to go.
    Busy,
    /// None can be made: the codecs are off from now.
    Never,
}

/// What a look at a process sees.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Seen {
    /// The CPU time it has used, where the system says.
    pub cpu: Option<Duration>,
    /// Whether what it says is left unread, its renderer having too much
    /// to read: then it may wait to say it, and hangs in nothing.
    pub held: bool,
}

/// Where a renderer's decoder is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum At {
    /// It has none, and no stream.
    Nowhere,
    /// It waits for one, in turn.
    Waiting,
    Has(u32),
}

/// A renderer that asked.
#[derive(Debug)]
struct Client {
    site: String,
    tab: u64,
    rules: Streams,
    at: At,
    /// What its process hears once it is ready: no packets, which come
    /// after `Opened`, so no more than a few for each stream.
    held: Vec<ToCodec>,
}

/// A decoder process, from its start's asking to its end.
#[derive(Debug)]
struct Process {
    tab: u64,
    /// Whose it is; none for one that was killed.
    renderer: Option<u32>,
    started: bool,
    /// The waking time since it started, until it is ready.
    readying: Duration,
    /// The waking time since it last answered each stream owed an answer.
    waited: BTreeMap<u32, Duration>,
    /// The waking time without a stream.
    idle: Duration,
    cpu: Option<Duration>,
}

/// When decoders ended, by whose they were, the latest last.
type Ends<K> = BTreeMap<K, VecDeque<Duration>>;

/// The relay's state. Times are since any one moment, the same for all.
#[derive(Debug, Default)]
pub struct Relay {
    clients: BTreeMap<u32, Client>,
    /// The renderers that wait for a process, the first in turn first.
    waiting: VecDeque<u32>,
    processes: BTreeMap<u32, Process>,
    next: u32,
    /// None can be started any more.
    off: bool,
    /// No container was free: none is asked for before the next look.
    busy: bool,
    sites: Ends<String>,
    tabs: Ends<u64>,
    /// Why decoders ended, a line each, for the log.
    ends: Vec<String>,
}

impl Relay {
    pub fn new() -> Relay {
        Relay::default()
    }

    /// Whether the codecs went off.
    pub fn off(&self) -> bool {
        self.off
    }

    /// Whether nothing is left to look at.
    pub fn quiet(&self) -> bool {
        self.processes.is_empty() && self.waiting.is_empty()
    }

    /// How many processes there are, those on their way in or out counted.
    pub fn processes(&self) -> usize {
        self.processes.len()
    }

    /// How many sites and how many tabs have ends kept.
    pub fn kept(&self) -> (usize, usize) {
        (self.sites.len(), self.tabs.len())
    }

    /// Whose process `process` is; no one's once it is to end.
    pub fn renderer_of(&self, process: u32) -> Option<u32> {
        self.processes.get(&process)?.renderer
    }

    /// Renderer `renderer` of tab `tab`, whose documents are `site`'s,
    /// asks `message`.
    pub fn asked(
        &mut self,
        now: Duration,
        (renderer, tab, site): (u32, u64, &str),
        message: ToCodec,
    ) -> Result<Vec<Act>, Breach> {
        let client = self.clients.entry(renderer).or_insert_with(|| Client {
            site: site.to_owned(),
            tab,
            rules: Streams::new(),
            at: At::Nowhere,
            held: Vec::new(),
        });
        // A renderer's site is given once; what it was blamed for stays.
        if client.site != site {
            site.clone_into(&mut client.site);
        }
        if client.rules.sent(&message)? == Verdict::Late {
            return Ok(Vec::new());
        }
        let mut acts = Vec::new();
        match client.at {
            At::Has(process) if client.rules.ready() => {
                acts.push(Act::Send { process, message });
            }
            At::Has(_) | At::Waiting => {
                client.hold(message);
                if client.at == At::Waiting && client.rules.is_empty() {
                    client.at = At::Nowhere;
                    self.waiting.retain(|waiting| *waiting != renderer);
                }
            }
            At::Nowhere => {
                client.hold(message);
                if !client.rules.is_empty() {
                    client.at = At::Waiting;
                    self.waiting.push_back(renderer);
                    self.place(now, &mut acts);
                }
            }
        }
        Ok(acts)
    }

    /// Renderer `renderer` is gone, and its process goes with it.
    pub fn gone(&mut self, now: Duration, renderer: u32) -> Vec<Act> {
        let mut acts = Vec::new();
        self.waiting.retain(|waiting| *waiting != renderer);
        if let Some(client) = self.clients.remove(&renderer)
            && let At::Has(process) = client.at
        {
            self.drop_process(process, &mut acts);
        }
        self.place(now, &mut acts);
        acts
    }

    /// Process `process` was started, or was not.
    pub fn started(&mut self, now: Duration, process: u32, how: Result<(), NoStart>) -> Vec<Act> {
        let mut acts = Vec::new();
        let Some(started) = self.processes.get_mut(&process) else {
            return acts;
        };
        let renderer = started.renderer;
        match how {
            Ok(()) => {
                started.started = true;
                // Its renderer went while it started.
                if renderer.is_none() {
                    acts.push(Act::Kill { process });
                }
            }
            Err(why) => {
                self.processes.remove(&process);
                match why {
                    NoStart::Busy => self.busy = true,
                    NoStart::Never => self.off = true,
                }
                if let Some((renderer, client)) =
                    renderer.and_then(|r| Some((r, self.clients.get_mut(&r)?)))
                {
                    if client.rules.is_empty() {
                        client.at = At::Nowhere;
                    } else {
                        // Its turn is still the first.
                        client.at = At::Waiting;
                        self.waiting.push_front(renderer);
                    }
                }
                self.place(now, &mut acts);
            }
        }
        acts
    }

    /// Process `process` said `message`.
    pub fn said(&mut self, now: Duration, process: u32, message: FromCodec) -> Vec<Act> {
        let mut acts = Vec::new();
        let Some(speaker) = self.processes.get_mut(&process) else {
            return acts;
        };
        // A killed one's last words.
        let Some(renderer) = speaker.renderer else {
            return acts;
        };
        let Some(client) = self.clients.get_mut(&renderer) else {
            return acts;
        };
        match client.rules.received(&message) {
            Ok(Verdict::Good) => {}
            Ok(Verdict::Late) => return acts,
            Err(breach) => {
                self.die(
                    now,
                    process,
                    &format!("it broke a rule, {breach}"),
                    &mut acts,
                );
                return acts;
            }
        }
        if let Some(stream) = message.stream() {
            speaker.waited.remove(&stream);
        }
        let ready = matches!(message, FromCodec::Ready { .. });
        acts.push(Act::Tell { renderer, message });
        if ready {
            for message in client.held.drain(..) {
                acts.push(Act::Send { process, message });
            }
        }
        acts
    }

    /// Why decoders ended since this was last asked.
    pub fn take_ends(&mut self) -> Vec<String> {
        std::mem::take(&mut self.ends)
    }

    /// Process `process` ended, killed or by itself, or said what is no
    /// message.
    pub fn ended(&mut self, now: Duration, process: u32) -> Vec<Act> {
        let mut acts = Vec::new();
        if let Some(gone) = self.processes.get_mut(&process) {
            // Nothing is left to kill.
            gone.started = false;
        }
        self.die(now, process, "it ended by itself", &mut acts);
        self.processes.remove(&process);
        self.place(now, &mut acts);
        acts
    }

    /// A look, `awake` after the last: none where the machine slept since,
    /// so that nothing was waited. `seen` says what a process does.
    pub fn look(
        &mut self,
        now: Duration,
        awake: Option<Duration>,
        seen: impl Fn(u32) -> Seen,
    ) -> Vec<Act> {
        let mut acts = Vec::new();
        self.busy = false;
        let numbers: Vec<u32> = self.processes.keys().copied().collect();
        for number in numbers {
            let Some(process) = self.processes.get_mut(&number) else {
                continue;
            };
            let Some(client) = process.renderer.and_then(|r| self.clients.get(&r)) else {
                continue;
            };
            if !process.started {
                continue;
            }
            let seen = seen(number);
            let worked = matches!(
                (process.cpu, seen.cpu),
                (Some(before), Some(now)) if now.saturating_sub(before) >= WORKING
            );
            process.cpu = seen.cpu;
            let Some(awake) = awake else {
                process.readying = Duration::ZERO;
                process.idle = Duration::ZERO;
                process.waited.clear();
                continue;
            };
            if !client.rules.ready() {
                process.readying += awake;
                if process.readying >= READY_IN {
                    let why = format!("not ready in {} s", process.readying.as_secs());
                    self.die(now, number, &why, &mut acts);
                }
                continue;
            }
            if client.rules.is_empty() {
                process.idle += awake;
                if process.idle >= IDLE {
                    self.rest(number, &mut acts);
                }
                continue;
            }
            process.idle = Duration::ZERO;
            if seen.held {
                continue;
            }
            let mut longest = Duration::ZERO;
            let before = std::mem::take(&mut process.waited);
            for stream in client.rules.owing() {
                // The first look at a stream says nothing of how long.
                let waited = before.get(&stream).map_or(Duration::ZERO, |w| *w + awake);
                longest = longest.max(waited);
                process.waited.insert(stream, waited);
            }
            if longest >= HANG_CAP || longest >= HANG && !worked {
                let why = overdue(process, &client.rules, worked);
                self.die(now, number, &why, &mut acts);
            }
        }
        self.place(now, &mut acts);
        acts
    }

    /// Gives those who wait a process each, in turn, while there are any;
    /// one that is to have none is told.
    fn place(&mut self, now: Duration, acts: &mut Vec<Act>) {
        let mut later = VecDeque::new();
        while let Some(renderer) = self.waiting.pop_front() {
            let Some(client) = self.clients.get(&renderer) else {
                continue;
            };
            let (tab, site) = (client.tab, client.site.clone());
            if self.off {
                self.lose(renderer, CodecEnd::Off, acts);
                continue;
            }
            if ended_too_often(&mut self.sites, &site, now)
                || ended_too_often(&mut self.tabs, &tab, now)
            {
                self.lose(renderer, CodecEnd::Refused, acts);
                continue;
            }
            let of_tab = self.processes.values().filter(|p| p.tab == tab).count();
            if self.busy || self.processes.len() >= MAX_DECODERS || of_tab >= MAX_TAB_DECODERS {
                later.push_back(renderer);
                continue;
            }
            self.next += 1;
            let process = self.next;
            self.processes.insert(
                process,
                Process {
                    tab,
                    renderer: Some(renderer),
                    started: false,
                    readying: Duration::ZERO,
                    waited: BTreeMap::new(),
                    idle: Duration::ZERO,
                    cpu: None,
                },
            );
            if let Some(client) = self.clients.get_mut(&renderer) {
                client.at = At::Has(process);
            }
            acts.push(Act::Start { process });
        }
        self.waiting = later;
    }

    /// Process `process` ended while it was some renderer's: counted
    /// against its site and its tab. `why` names no page: it is logged.
    fn die(&mut self, now: Duration, process: u32, why: &str, acts: &mut Vec<Act>) {
        let renderer = self.processes.get(&process).and_then(|p| p.renderer);
        let Some(renderer) = renderer else {
            return;
        };
        self.ends.push(format!("decoder {process} is gone: {why}"));
        self.drop_process(process, acts);
        if let Some(client) = self.clients.get(&renderer) {
            let (tab, site) = (client.tab, client.site.clone());
            ended(&mut self.sites, site, now);
            ended(&mut self.tabs, tab, now);
        }
        self.lose(renderer, CodecEnd::Died, acts);
    }

    /// Process `process` had no stream for long enough.
    fn rest(&mut self, process: u32, acts: &mut Vec<Act>) {
        let renderer = self.processes.get(&process).and_then(|p| p.renderer);
        self.drop_process(process, acts);
        if let Some(renderer) = renderer {
            self.lose(renderer, CodecEnd::Idle, acts);
        }
    }

    /// Process `process` is no one's: killed, at once or as it starts.
    fn drop_process(&mut self, process: u32, acts: &mut Vec<Act>) {
        if let Some(dropped) = self.processes.get_mut(&process) {
            dropped.renderer = None;
            if dropped.started {
                acts.push(Act::Kill { process });
            }
        }
    }

    /// Renderer `renderer` has no process now, and is told why. What it
    /// asks of the streams it had is late from here on.
    fn lose(&mut self, renderer: u32, why: CodecEnd, acts: &mut Vec<Act>) {
        let Some(client) = self.clients.get_mut(&renderer) else {
            return;
        };
        client.at = At::Nowhere;
        client.held.clear();
        if let Some(last) = client.rules.last() {
            client.rules.end(last);
            acts.push(Act::Ended {
                renderer,
                last,
                why,
            });
        }
    }
}

impl Client {
    /// Keeps `message` for its process; a stream closed before that never
    /// reaches it.
    fn hold(&mut self, message: ToCodec) {
        if let ToCodec::Close { stream } = message {
            self.held.retain(|held| held.stream() != stream);
        } else {
            self.held.push(message);
        }
    }
}

/// What a process that hangs was owed when, and whether it was at work.
fn overdue(process: &Process, rules: &Streams, worked: bool) -> String {
    let mut why = String::from(if worked {
        "at work without an answer"
    } else {
        "no answer and no work"
    });
    if let Some(cpu) = process.cpu {
        why.push_str(&format!(
            ", {:.1} s of processor time in all",
            cpu.as_secs_f64()
        ));
    }
    for (number, waited) in &process.waited {
        if let Some(owed) = rules.owed_to(*number) {
            why.push_str(&format!("; {owed}, for {:.1} s", waited.as_secs_f64()));
        }
    }
    why
}

/// Whether `whose` decoders ended [`MAX_ENDS`] times in the window up to
/// `now`; the ends before it are forgotten.
fn ended_too_often<K: Ord + Clone>(ends: &mut Ends<K>, whose: &K, now: Duration) -> bool {
    ends.retain(|_, times| {
        while times
            .front()
            .is_some_and(|end| now.saturating_sub(*end) >= ENDS_WINDOW)
        {
            times.pop_front();
        }
        !times.is_empty()
    });
    ends.get(whose).is_some_and(|times| times.len() >= MAX_ENDS)
}

/// A decoder of `whose` ended `now`.
fn ended<K: Ord + Clone>(ends: &mut Ends<K>, whose: K, now: Duration) {
    if ends.len() >= MAX_ENDED && !ends.contains_key(&whose) {
        let oldest = ends.iter().min_by_key(|(_, times)| times.back().copied());
        if let Some(oldest) = oldest.map(|(whose, _)| whose.clone()) {
            ends.remove(&oldest);
        }
    }
    let times = ends.entry(whose).or_default();
    times.push_back(now);
    // More say no more.
    if times.len() > MAX_ENDS {
        times.pop_front();
    }
}
