//! The browser's relay between the renderers and their decoder processes
//! (docs/design/video.md, "The relay"): it does what
//! [`crate::codec::relay`] decides. A process is started on a thread of
//! its own, another reads it, and one looks at them all once a second
//! while there are any: a renderer's reader never waits here.

use std::collections::HashMap;
use std::io;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use super::awake::{LOOK_EVERY, Looks, SLEPT_AFTER};
use super::network::Grants;
use super::process::{Launcher, RendererProcess, Serve};
use crate::codec::relay::{Act, NoStart, Relay, Seen};
use crate::codec::wire::{FromCodec, ToCodec};
use crate::ipc::{self, Sender, ToBrowser, ToRenderer};

/// The bytes a decoder process may leave unread before it is ended: twice
/// what its renderer may have in flight.
const MOST_UNREAD: usize = 64 << 20;
/// The bytes a renderer may leave unread before its decoder is read no
/// further: about ten pictures of 1080p. Half of what ends a renderer.
pub(super) const MOST_WAITING: usize = 32 << 20;
/// How often a reader that waits for its renderer looks.
const WAIT: Duration = Duration::from_millis(2);

/// How often the relay looks at its processes, and its clock: a test's
/// own.
#[derive(Clone)]
pub struct MediaWatch {
    pub tick: Duration,
    /// A look this long after the last says the machine slept.
    pub slept: Duration,
    /// The time now, since any one moment.
    pub clock: Arc<dyn Fn() -> Duration + Send + Sync>,
}

impl Default for MediaWatch {
    fn default() -> MediaWatch {
        let began = Instant::now();
        MediaWatch {
            tick: LOOK_EVERY,
            slept: SLEPT_AFTER,
            clock: Arc::new(move || began.elapsed()),
        }
    }
}

/// A decoder process that runs.
struct Running {
    sender: Sender<ToCodec>,
    process: Arc<Mutex<Box<dyn RendererProcess>>>,
    /// Whether its reader waits for its renderer to read.
    held: Arc<AtomicBool>,
    /// Whether it was killed: its reader waits for no one.
    over: Arc<AtomicBool>,
}

#[derive(Default)]
struct State {
    relay: Relay,
    /// Where each renderer that asked hears its answers.
    renderers: HashMap<u32, Sender<ToRenderer>>,
    running: HashMap<u32, Running>,
    looking: bool,
}

/// The relay of all the browser's tabs.
pub struct MediaRelay {
    launcher: Arc<dyn Launcher>,
    watch: MediaWatch,
    state: Mutex<State>,
}

impl MediaRelay {
    pub fn new(launcher: Arc<dyn Launcher>) -> Arc<MediaRelay> {
        MediaRelay::watched(launcher, MediaWatch::default())
    }

    /// [`MediaRelay::new`], its processes watched by `watch`.
    pub fn watched(launcher: Arc<dyn Launcher>, watch: MediaWatch) -> Arc<MediaRelay> {
        Arc::new(MediaRelay {
            launcher,
            watch,
            state: Mutex::default(),
        })
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn now(&self) -> Duration {
        (self.watch.clock)()
    }

    /// How many decoder processes there are.
    pub fn processes(&self) -> usize {
        self.state().relay.processes()
    }

    /// How many renderers it knows, and holds.
    #[cfg(test)]
    pub(super) fn knows(&self) -> usize {
        self.state().renderers.len()
    }

    /// Has whoever asks wait while `then` runs.
    #[cfg(test)]
    pub(super) fn standing_still(&self, then: impl FnOnce()) {
        let _held = self.state();
        then();
    }

    /// Renderer `renderer`, of tab `tab`, whose documents are `site`'s,
    /// asks `message`. Err for one that breaks a rule.
    pub fn asked(
        self: &Arc<Self>,
        (renderer, tab, site): (u32, u64, &str),
        message: ToCodec,
        reply: &Sender<ToRenderer>,
    ) -> Result<(), String> {
        let mut state = self.state();
        state
            .renderers
            .entry(renderer)
            .or_insert_with(|| reply.clone());
        let acts = state
            .relay
            .asked(self.now(), (renderer, tab, site), message)
            .map_err(|breach| format!("to its decoder: {breach}"))?;
        self.act(&mut state, acts);
        Ok(())
    }

    /// Renderer `renderer` is gone: its decoder goes with it.
    pub fn renderer_gone(self: &Arc<Self>, renderer: u32) {
        let mut state = self.state();
        if state.renderers.remove(&renderer).is_none() {
            return;
        }
        let acts = state.relay.gone(self.now(), renderer);
        self.act(&mut state, acts);
    }

    /// Does `acts` in turn: nothing here waits, so the lock is held.
    fn act(self: &Arc<Self>, state: &mut State, acts: Vec<Act>) {
        for why in state.relay.take_ends() {
            eprintln!("silver-browser: {why}");
        }
        let mut acts = std::collections::VecDeque::from(acts);
        while let Some(act) = acts.pop_front() {
            match act {
                Act::Start { process } => {
                    self.look(state);
                    let relay = self.clone();
                    let started = thread::Builder::new()
                        .name(format!("codec-{process}-start"))
                        .spawn(move || relay.start(process));
                    if started.is_err() {
                        acts.extend(state.relay.started(self.now(), process, Err(NoStart::Busy)));
                    }
                }
                Act::Send { process, message } => {
                    if let Some(running) = state.running.get(&process) {
                        let _ = running.sender.send(&message);
                    }
                }
                // Its reader says when it has ended.
                Act::Kill { process } => {
                    if let Some(running) = state.running.remove(&process) {
                        running.over.store(true, Ordering::Relaxed);
                        lock(&running.process).kill();
                    }
                }
                Act::Tell { renderer, message } => {
                    if let Some(sender) = state.renderers.get(&renderer) {
                        let _ = sender.send(&ToRenderer::Codec { message });
                    }
                }
                Act::Ended {
                    renderer,
                    last,
                    why,
                } => {
                    if let Some(sender) = state.renderers.get(&renderer) {
                        let _ = sender.send(&ToRenderer::CodecEnded { last, why });
                    }
                }
            }
        }
    }

    /// Starts process `process`, on a thread of its own.
    fn start(self: &Arc<Self>, process: u32) {
        let how = self.launch(process);
        if let Err(error) = how {
            let why = if error.kind() == io::ErrorKind::ResourceBusy {
                NoStart::Busy
            } else {
                eprintln!("silver-browser: no decoder process, so no H.264 or AAC: {error}");
                NoStart::Never
            };
            let mut state = self.state();
            let acts = state.relay.started(self.now(), process, Err(why));
            self.act(&mut state, acts);
        }
    }

    fn launch(self: &Arc<Self>, number: u32) -> io::Result<()> {
        let launched = self.launcher.launch_codec()?;
        let process = Arc::new(Mutex::new(launched.process));
        let unread = process.clone();
        let sender = Sender::queued(
            &format!("codec-{number}-writer"),
            launched.to_renderer,
            MOST_UNREAD,
            move || lock(&unread).kill(),
        )
        .inspect_err(|_| lock(&process).kill())?;
        if let Some(log) = launched.log {
            super::process::log_lines(&format!("decoder {number}"), log)
                .inspect_err(|_| lock(&process).kill())?;
        }
        let (held, over) = (Arc::new(AtomicBool::new(false)), Arc::default());
        let running = Running {
            sender,
            process: process.clone(),
            held: held.clone(),
            over: Arc::clone(&over),
        };
        let mut state = self.state();
        state.running.insert(number, running);
        let acts = state.relay.started(self.now(), number, Ok(()));
        self.act(&mut state, acts);
        // Its reader's first message waits for the lock.
        let (hearing, ending) = (self.clone(), self.clone());
        let read = ipc::spawn_reader::<FromCodec, _>(
            &format!("codec-{number}-reader"),
            launched.from_renderer,
            move |message| hearing.said(number, message, &held, &over),
            move |_| ending.ended(number),
        );
        if read.is_err() {
            lock(&process).kill();
            drop(state);
            self.ended(number);
        }
        Ok(())
    }

    /// Process `process` said `message`: passed on once its renderer has
    /// read enough of what it was sent before.
    fn said(
        self: &Arc<Self>,
        process: u32,
        message: FromCodec,
        held: &AtomicBool,
        over: &AtomicBool,
    ) {
        while !over.load(Ordering::Relaxed) {
            let state = self.state();
            let renderer = state.relay.renderer_of(process);
            let waiting = renderer
                .and_then(|renderer| state.renderers.get(&renderer))
                .map_or(0, Sender::queued_bytes);
            drop(state);
            if waiting <= MOST_WAITING {
                break;
            }
            held.store(true, Ordering::Relaxed);
            thread::sleep(WAIT);
        }
        held.store(false, Ordering::Relaxed);
        let mut state = self.state();
        let acts = state.relay.said(self.now(), process, message);
        self.act(&mut state, acts);
    }

    /// Process `process` ended, or said what is no message.
    fn ended(self: &Arc<Self>, process: u32) {
        let mut state = self.state();
        if let Some(running) = state.running.remove(&process) {
            lock(&running.process).kill();
        }
        let acts = state.relay.ended(self.now(), process);
        self.act(&mut state, acts);
    }

    /// Has a thread look at the processes until there are none.
    fn look(self: &Arc<Self>, state: &mut State) {
        if state.looking {
            return;
        }
        let relay = self.clone();
        let looking = thread::Builder::new()
            .name("codec-watch".to_owned())
            .spawn(move || relay.watch_over());
        state.looking = looking.is_ok();
    }

    fn watch_over(self: &Arc<Self>) {
        let mut looks = Looks::new(self.watch.slept);
        looks.look(self.now());
        loop {
            thread::sleep(self.watch.tick);
            let now = self.now();
            let awake = looks.look(now);
            let mut state = self.state();
            if state.relay.quiet() {
                state.looking = false;
                return;
            }
            let state = &mut *state;
            let running = &state.running;
            let acts = state.relay.look(now, awake, |process| {
                running
                    .get(&process)
                    .map_or_else(Seen::default, |running| Seen {
                        cpu: lock(&running.process).cpu_time(),
                        held: running.held.load(Ordering::Relaxed),
                    })
            });
            self.act(state, acts);
        }
    }
}

fn lock<T>(what: &Mutex<T>) -> MutexGuard<'_, T> {
    what.lock().unwrap_or_else(PoisonError::into_inner)
}

/// A tab's way to the relay: each renderer's messages with the tab and
/// the site its grants lock it to.
pub struct TabMedia {
    /// None where the codecs are off: then no renderer asks.
    relay: Option<Arc<MediaRelay>>,
    grants: Arc<Grants>,
    tab: u64,
}

impl TabMedia {
    pub fn new(relay: Option<Arc<MediaRelay>>, grants: Arc<Grants>, tab: u64) -> Arc<TabMedia> {
        Arc::new(TabMedia { relay, grants, tab })
    }
}

impl Serve for TabMedia {
    fn serve(
        &self,
        renderer: u32,
        message: ToBrowser,
        reply: &Sender<ToRenderer>,
    ) -> Result<Option<ToBrowser>, String> {
        let ToBrowser::Codec { message } = message else {
            return Ok(Some(message));
        };
        let Some(relay) = &self.relay else {
            return Err("a decoder asked for, the codecs being off".to_owned());
        };
        // One that is gone has no site any more, and gets no decoder.
        let Some(site) = self.grants.lock_of(renderer) else {
            return Err("a decoder asked for, with no document".to_owned());
        };
        let from = (renderer, self.tab, &*site.to_string());
        let asked = relay.asked(from, message, reply);
        // It went as it asked, which its end did not see: nothing would
        // end its decoder, nor let go of its sender where it broke a rule.
        if self.grants.lock_of(renderer).is_none() {
            relay.renderer_gone(renderer);
        }
        asked.map(|()| None)
    }
}
