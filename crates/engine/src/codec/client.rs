//! The renderer's side of its decoder process (docs/design/video.md, "The
//! relay"): the streams of every video of its pages, through the browser.
//! It keeps to the limits by waiting: what cannot be sent now is asked
//! again at the next wake.
//!
//! One process has all the renderer's videos, so all of them stop when it
//! ends, and each starts again from its last keyframe. The process cannot
//! be believed about whose fault it was. So the videos it owed an answer
//! are tried one after another, each alone, until it is past what it had
//! out: one that ends the process again has failed, and the others play on.

use std::collections::{BTreeMap, VecDeque};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use super::relay::HANG_CAP;
use super::streams::{Breach, MAX_PACKET_BYTES, MAX_SETUP_BYTES, MAX_STREAMS, Streams, Verdict};
use super::wire::{Codec, CodecEnd, FromCodec, ToCodec};
use crate::ipc::Bytes;

/// How long a video is tried alone, while the others wait: the first answer
/// after that lets it pass. While it is owed one, no time does: its decoder
/// may hang, and the browser says so by ending it.
const TRIAL: Duration = Duration::from_secs(10);
/// How long if the browser says neither.
const TRIAL_CAP: Duration = Duration::from_secs(2 * HANG_CAP.as_secs());
/// How long after its last answer one that is owed nothing has passed:
/// paused, or waiting for its data, it may never come to where it was.
const TRIAL_REST: Duration = Duration::from_secs(1);
/// How long for one that has not begun, with no stream open: it may wait
/// for its data before it asks for one.
const TRIAL_OPEN: Duration = Duration::from_secs(5);

/// Why a video plays no further.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Failed {
    /// Its bytes are not what they say, or it ended the decoder twice.
    Decode,
    /// The browser gives its page no decoder.
    Refused,
}

/// What a stream has to say next.
#[derive(Debug, Clone, PartialEq)]
pub enum Next {
    /// A picture or a block of sound, its message as it came.
    Output(FromCodec),
    /// All of it is out, up to the end that was asked for.
    Drained,
    /// The process is gone, and the stream with it: open another, from a
    /// keyframe.
    Lost,
    /// Its bytes could not be decoded.
    Failed,
}

struct Kept {
    video: u64,
    codec: Codec,
    said: VecDeque<Next>,
    /// The times of the packets in flight, the oldest first.
    out: VecDeque<i64>,
    /// The latest of all it sent since its last flush.
    latest: i64,
    over: Option<Next>,
}

struct Playing {
    wake: Arc<dyn Fn() + Send + Sync>,
    failed: Option<Failed>,
}

/// A video tried alone.
struct Trial {
    video: u64,
    since: Instant,
    /// When it last had an answer.
    heard: Instant,
    /// What each of its tracks has to get past.
    left: Vec<(Codec, i64)>,
}

#[derive(Default)]
struct State {
    on: bool,
    rules: Streams,
    /// The last stream's number, and the last video's.
    stream: u32,
    video: u64,
    streams: BTreeMap<u32, Kept>,
    videos: BTreeMap<u64, Playing>,
    /// Those to be tried after the one that is.
    suspects: VecDeque<(u64, Vec<(Codec, i64)>)>,
    trial: Option<Trial>,
}

/// A renderer's client of its decoder process.
pub struct Client {
    say: Box<dyn Fn(ToCodec) + Send + Sync>,
    state: Mutex<State>,
}

impl Client {
    /// A client that says what it asks through `say`: off, until the
    /// browser says that the codecs are on.
    pub fn new(say: Box<dyn Fn(ToCodec) + Send + Sync>) -> Arc<Client> {
        Arc::new(Client {
            say,
            state: Mutex::default(),
        })
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The browser says that H.264 and AAC may be asked for.
    pub fn turn_on(&self) {
        self.state().on = true;
    }

    /// Whether they may: what `canPlayType()` answers by.
    pub fn on(&self) -> bool {
        self.state().on
    }

    /// A video or a sound that is to play; `wake` is called whenever one
    /// of its streams has something to say, or may take more.
    pub fn video(self: &Arc<Self>, wake: Arc<dyn Fn() + Send + Sync>) -> Video {
        let mut state = self.state();
        state.video += 1;
        let number = state.video;
        let playing = Playing { wake, failed: None };
        state.videos.insert(number, playing);
        drop(state);
        Video {
            client: self.clone(),
            number,
        }
    }

    /// Sends `message`, which the caller saw to be allowed.
    fn send(&self, state: &mut State, message: ToCodec) {
        if state.rules.sent(&message) == Ok(Verdict::Good) {
            (self.say)(message);
        }
    }

    /// What the decoder process said, by way of the browser. One that
    /// breaks a rule has its videos fail: the page lives.
    pub fn deliver(&self, message: FromCodec) {
        let mut state = self.state();
        match state.rules.received(&message) {
            Ok(Verdict::Good) => {}
            Ok(Verdict::Late) => return,
            Err(Breach(rule)) => {
                eprintln!("a decoder process: {rule}");
                state.on = false;
                let all = state.stream;
                self.lose(&mut state, all, CodecEnd::Off);
                return;
            }
        }
        let Some(number) = message.stream() else {
            return;
        };
        let now = Instant::now();
        let state = &mut *state;
        let Some(kept) = state.streams.get_mut(&number) else {
            return;
        };
        if let Some(trial) = &mut state.trial
            && trial.video == kept.video
        {
            trial.heard = now;
        }
        match message {
            FromCodec::Taken { .. } => {
                let time = kept.out.pop_front();
                if let Some(trial) = &mut state.trial
                    && trial.video == kept.video
                {
                    let past = |(codec, until): &(Codec, i64)| {
                        *codec == kept.codec && time.is_some_and(|time| time >= *until)
                    };
                    trial.left.retain(|left| !past(left));
                }
            }
            FromCodec::Picture { .. } | FromCodec::Sound { .. } => {
                kept.said.push_back(Next::Output(message));
            }
            FromCodec::Drained { .. } => kept.said.push_back(Next::Drained),
            FromCodec::Failed { .. } => kept.over = Some(Next::Failed),
            FromCodec::Ready { .. } | FromCodec::Opened { .. } | FromCodec::Flushed { .. } => {}
        }
        state.settle(now);
        state.wake_all();
    }

    /// The decoder process is gone, with the streams up to `last`.
    pub fn ended(&self, last: u32, why: CodecEnd) {
        self.lose(&mut self.state(), last, why);
    }

    fn lose(&self, state: &mut State, last: u32, why: CodecEnd) {
        let owing: Vec<u32> = state.rules.owing().filter(|n| *n <= last).collect();
        state.rules.end(last);
        // What each video the process owed an answer had out.
        let mut suspects: BTreeMap<u64, Vec<(Codec, i64)>> = BTreeMap::new();
        for number in &owing {
            if let Some(kept) = state.streams.get(number) {
                let had = suspects.entry(kept.video).or_default();
                had.push((kept.codec, kept.latest));
            }
        }
        let mut lost: Vec<u64> = Vec::new();
        for (_, kept) in state.streams.range_mut(..=last) {
            if kept.over.is_none() {
                kept.over = Some(Next::Lost);
                kept.said.clear();
                lost.push(kept.video);
            }
        }
        match why {
            CodecEnd::Idle => {}
            CodecEnd::Off | CodecEnd::Refused => {
                state.on &= why == CodecEnd::Refused;
                (state.trial, state.suspects) = (None, VecDeque::new());
                for video in lost {
                    state.fail(video, Failed::Refused);
                }
            }
            CodecEnd::Died => {
                // Tried alone, and it ended the process again.
                let trial = state.trial.take();
                if let Some(trial) = &trial
                    && lost.contains(&trial.video)
                {
                    state.fail(trial.video, Failed::Decode);
                } else {
                    // One on trial that had nothing open yet still is.
                    if let Some(trial) = trial {
                        state.suspects.push_front((trial.video, trial.left));
                    }
                    for (video, had) in suspects {
                        if state.suspects.iter().all(|(known, _)| *known != video) {
                            state.suspects.push_back((video, had));
                        }
                    }
                }
                state.try_next(Instant::now());
                if state.trial.is_some() {
                    self.clear_for_trial(state);
                }
            }
        }
        state.wake_all();
    }

    /// Closes what others than the video on trial opened since the process
    /// ended: they open it again after.
    fn clear_for_trial(&self, state: &mut State) {
        let tried = state.trial.as_ref().map(|trial| trial.video);
        let others: Vec<u32> = state
            .streams
            .iter()
            .filter(|(_, kept)| Some(kept.video) != tried && kept.over.is_none())
            .map(|(number, _)| *number)
            .collect();
        for stream in others {
            self.send(state, ToCodec::Close { stream });
            if let Some(kept) = state.streams.get_mut(&stream) {
                kept.over = Some(Next::Lost);
                kept.said.clear();
            }
        }
    }
}

impl State {
    fn fail(&mut self, video: u64, why: Failed) {
        if let Some(playing) = self.videos.get_mut(&video) {
            playing.failed.get_or_insert(why);
        }
    }

    fn wake_all(&self) {
        for playing in self.videos.values() {
            (playing.wake)();
        }
    }

    /// The next of the suspects that still plays is tried.
    fn try_next(&mut self, now: Instant) {
        self.trial = None;
        while let Some((video, left)) = self.suspects.pop_front() {
            if self.videos.get(&video).is_some_and(|v| v.failed.is_none()) {
                self.trial = Some(Trial {
                    video,
                    since: now,
                    heard: now,
                    left,
                });
                return;
            }
        }
    }

    /// Ends the trial if its video has passed; true if it did.
    fn settle(&mut self, now: Instant) -> bool {
        let Some(trial) = &self.trial else {
            return false;
        };
        let of = |number: &u32| self.streams.get(number).map(|kept| kept.video);
        let owed = self.rules.owing().any(|n| of(&n) == Some(trial.video));
        let begun = self
            .streams
            .values()
            .any(|kept| kept.video == trial.video && kept.over.is_none());
        let since = now.saturating_duration_since(trial.since);
        let rests = now.saturating_duration_since(trial.heard);
        let answered = trial.heard.saturating_duration_since(trial.since);
        let passed = trial.left.is_empty()
            || answered >= TRIAL
            || begun && !owed && rests >= TRIAL_REST
            || !begun && since >= TRIAL_OPEN
            || since >= TRIAL_CAP
            || !self.videos.contains_key(&trial.video);
        if passed {
            self.try_next(now);
        }
        passed
    }
}

/// A video's part of the client: gone when dropped, after its streams.
pub struct Video {
    client: Arc<Client>,
    number: u64,
}

impl Video {
    /// Why it plays no further, if it does not.
    pub fn failed(&self) -> Option<Failed> {
        self.client.state().videos.get(&self.number)?.failed
    }

    /// Opens a stream; none now, where another video is tried alone or
    /// the page has as many as it may.
    pub fn open(&self, codec: Codec, setup: &[u8]) -> Result<Option<Stream>, Failed> {
        if let Some(why) = self.failed() {
            return Err(why);
        }
        if setup.is_empty() || setup.len() > MAX_SETUP_BYTES {
            return Err(Failed::Decode);
        }
        let mut state = self.client.state();
        if !state.on {
            return Err(Failed::Refused);
        }
        if state.settle(Instant::now()) {
            state.wake_all();
        }
        let waits = state.trial.as_ref().is_some_and(|t| t.video != self.number);
        if waits || state.rules.len() >= MAX_STREAMS {
            return Ok(None);
        }
        state.stream += 1;
        let number = state.stream;
        state.streams.insert(
            number,
            Kept {
                video: self.number,
                codec,
                said: VecDeque::new(),
                out: VecDeque::new(),
                latest: i64::MIN,
                over: None,
            },
        );
        let open = ToCodec::Open {
            stream: number,
            codec,
            setup: Bytes(setup.to_vec()),
        };
        self.client.send(&mut state, open);
        Ok(Some(Stream {
            client: self.client.clone(),
            number,
        }))
    }
}

impl Drop for Video {
    fn drop(&mut self) {
        let mut state = self.client.state();
        state.videos.remove(&self.number);
        if state.settle(Instant::now()) {
            state.wake_all();
        }
    }
}

/// A stream of a video's; closed when dropped.
pub struct Stream {
    client: Arc<Client>,
    number: u32,
}

impl Stream {
    /// Sends the coded frame `data`, at `time` in units of 100 ns, taking
    /// it; false, and left there, where it has to wait. Err for one no
    /// decoder takes.
    pub fn put(&self, time: i64, key: bool, data: &mut Vec<u8>) -> Result<bool, Failed> {
        if data.len() > MAX_PACKET_BYTES {
            return Err(Failed::Decode);
        }
        // Nothing to decode.
        if data.is_empty() {
            return Ok(true);
        }
        let mut state = self.client.state();
        if !state.rules.takes_packet(self.number, data.len()) {
            return Ok(false);
        }
        if let Some(kept) = state.streams.get_mut(&self.number) {
            kept.out.push_back(time);
            kept.latest = kept.latest.max(time);
        }
        let packet = ToCodec::Packet {
            stream: self.number,
            time,
            key,
            data: Bytes(std::mem::take(data)),
        };
        self.client.send(&mut state, packet);
        Ok(true)
    }

    /// Whether [`Stream::put`] would send `bytes` now.
    pub fn takes(&self, bytes: usize) -> bool {
        self.client.state().rules.takes_packet(self.number, bytes)
    }

    /// Whether it went with its process.
    pub fn gone(&self) -> bool {
        let state = self.client.state();
        let kept = state.streams.get(&self.number);
        kept.is_none_or(|kept| kept.over == Some(Next::Lost))
    }

    /// Whether [`Stream::drain`] would ask now.
    pub fn takes_end(&self) -> bool {
        self.client.state().rules.takes_end(self.number)
    }

    /// Whether it has something to say.
    pub fn has_next(&self) -> bool {
        let state = self.client.state();
        let kept = state.streams.get(&self.number);
        kept.is_none_or(|kept| !kept.said.is_empty() || kept.over.is_some())
    }

    /// What it says next; the decoder may give another output for one
    /// taken here.
    pub fn next(&self) -> Option<Next> {
        let mut state = self.client.state();
        let Some(kept) = state.streams.get_mut(&self.number) else {
            return Some(Next::Lost);
        };
        let Some(next) = kept.said.pop_front() else {
            return kept.over.clone();
        };
        if matches!(next, Next::Output(_)) {
            let used = ToCodec::Used {
                stream: self.number,
            };
            self.client.send(&mut state, used);
        }
        Some(next)
    }

    /// Whether the decoder owes it an answer, or it has one to give.
    pub fn busy(&self) -> bool {
        let state = self.client.state();
        state.rules.owing().any(|number| number == self.number)
            || state
                .streams
                .get(&self.number)
                .is_some_and(|kept| !kept.said.is_empty())
    }

    /// Asks for what the decoder still holds, up to [`Next::Drained`];
    /// false where it has to wait.
    pub fn drain(&self) -> bool {
        let mut state = self.client.state();
        // As for a packet of nothing: neither in a flush nor in a drain.
        if !state.rules.takes_end(self.number) {
            return false;
        }
        let drain = ToCodec::Drain {
            stream: self.number,
        };
        self.client.send(&mut state, drain);
        true
    }

    /// Forgets all it was sent and has said: a seek.
    pub fn flush(&self) {
        let mut state = self.client.state();
        if let Some(kept) = state.streams.get_mut(&self.number) {
            kept.said.clear();
            kept.out.clear();
            kept.latest = i64::MIN;
        }
        // One under way does for both.
        if state.rules.takes_flush(self.number) {
            let flush = ToCodec::Flush {
                stream: self.number,
            };
            self.client.send(&mut state, flush);
        }
    }
}

impl Drop for Stream {
    fn drop(&mut self) {
        let mut state = self.client.state();
        state.streams.remove(&self.number);
        let close = ToCodec::Close {
            stream: self.number,
        };
        self.client.send(&mut state, close);
        // It may have been what kept another from opening one.
        state.wake_all();
    }
}

#[cfg(test)]
mod tests {
    use super::super::client_tests::World;
    use super::*;

    #[test]
    fn one_on_trial_that_is_slow_to_begin_has_not_passed_by_resting() {
        let mut world = World::new();
        world.deadly = |data| data[0] == 9;
        let videos = [(); 2].map(|()| world.client.video(Arc::new(|| {})));
        let open = |video: &Video| video.open(Codec::H264, &[1]).unwrap();
        let streams = videos.each_ref().map(|video| open(video).unwrap());
        world.settles();
        for stream in &streams {
            assert!(stream.put(5, true, &mut vec![9]).unwrap());
        }
        world.settles();
        assert_eq!(world.ends, 1);
        // The first is tried, and has opened no stream yet.
        let mut state = world.client.state();
        let began = state.trial.as_ref().unwrap().since;
        assert!(!state.settle(began + TRIAL_REST));
        drop(state);
        let alone = open(&videos[0]).expect("its turn");
        world.settles();
        // Its stream was opened only just now.
        let mut state = world.client.state();
        let late = began + 2 * TRIAL_REST;
        state.trial.as_mut().unwrap().heard = late;
        assert!(!state.settle(late + TRIAL_REST / 2));
        drop(state);
        assert!(alone.put(5, true, &mut vec![9]).unwrap());
        world.settles();
        assert_eq!((world.ends, videos[0].failed()), (2, Some(Failed::Decode)));
        // The second, which never opens one, holds up no other for long.
        let mut state = world.client.state();
        let trial = state.trial.as_ref().unwrap();
        assert_eq!(trial.video, videos[1].number);
        let began = trial.since;
        assert!(!state.settle(began + TRIAL_OPEN - TRIAL_REST));
        assert!(state.settle(began + TRIAL_OPEN));
        assert!(state.trial.is_none());
    }

    #[test]
    fn one_on_trial_that_is_owed_an_answer_waits_for_the_browser_to_end_a_hang() {
        let mut world = World::new();
        world.deadly = |data| data[0] == 9;
        let videos = [(); 2].map(|()| world.client.video(Arc::new(|| {})));
        let open = |video: &Video| video.open(Codec::H264, &[1]).unwrap();
        let streams = videos.each_ref().map(|video| open(video).unwrap());
        world.settles();
        for stream in &streams {
            assert!(stream.put(5, true, &mut vec![9]).unwrap());
        }
        world.settles();
        assert_eq!(world.ends, 1);
        // The first is tried, and its decoder says no more.
        let alone = open(&videos[0]).expect("its turn");
        world.settles();
        assert!(alone.put(0, true, &mut vec![1]).unwrap());
        let mut state = world.client.state();
        let began = state.trial.as_ref().unwrap().since;
        assert!(!state.settle(began + TRIAL));
        assert!(!state.settle(began + TRIAL + HANG_CAP));
        // Its last answer came just before, and then none.
        state.trial.as_mut().unwrap().heard = began + TRIAL - TRIAL_REST / 2;
        assert!(!state.settle(began + TRIAL));
        // One that gets answers has passed, though not where it was.
        state.trial.as_mut().unwrap().heard = began + TRIAL;
        assert!(state.settle(began + TRIAL));
        drop(state);
        // And the second in the end, though it is owed an answer and has
        // none.
        let last = open(&videos[1]).expect("its turn");
        world.settles();
        assert!(last.put(0, true, &mut vec![1]).unwrap());
        let mut state = world.client.state();
        let began = state.trial.as_ref().unwrap().since;
        assert_eq!(state.trial.as_ref().unwrap().video, videos[1].number);
        assert!(!state.settle(began + TRIAL_CAP - TRIAL_REST));
        assert!(state.settle(began + TRIAL_CAP));
        assert!(state.trial.is_none());
    }
}
