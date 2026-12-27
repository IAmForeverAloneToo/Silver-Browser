//! A media element's pipeline (M40 step 6, D37): a thread that reads the
//! element's resource as its fetch lets it, demuxes it, and decodes its
//! first sound and picture tracks ahead of the playback position into
//! bounded queues: the sound, at the output's rate and channels, to the
//! process's mixer, whose frames played are the media clock; the
//! pictures, the latest at or before the clock shown. Without sound the
//! clock is the system's. It tells the element what it learns and when
//! (`Report`), and does what the element asks (play, pause, a seek, a
//! rate).

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use media::{Demuxer, Hint, Picture, PictureDecoder, SoundDecoder};

use audio::nodes::external::PRIME;

use super::ahead::{Ahead, MAX_PACKETS_AHEAD};
use crate::audio_output::{OUTPUT_CHANNELS, OUTPUT_RATE};
use crate::loader::media::{Ends, MediaError, MediaResource};
use crate::webaudio::mixer;

/// The most pictures decoded ahead of the one shown.
pub(crate) const MAX_DECODED_PICTURES: usize = 8;
/// The most sound decoded ahead, in output frames: a second.
pub(crate) const MAX_DECODED_SOUND: usize = OUTPUT_RATE as usize;
/// The sound decoded before the element is told it can play: a quarter
/// of a second.
const READY_SOUND: usize = OUTPUT_RATE as usize / 4;
/// How often a playing element's time is told.
const TIME_UPDATE: Duration = Duration::from_millis(250);
/// How long the thread waits between looks when it has nothing to do.
const LOOK: Duration = Duration::from_millis(5);
/// How much of a resource still coming the pipeline waits for before it
/// reads its head.
const HEAD: u64 = 1 << 20;

/// What a pipeline knows of its resource once its head is read.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Meta {
    /// Its duration in seconds; infinite for a stream of no end.
    pub(crate) duration: f64,
    /// Its picture's size, for a video.
    pub(crate) size: Option<(u32, u32)>,
    pub(crate) sound: bool,
}

/// Why a pipeline failed: the media error's code and message.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Failure {
    pub(crate) code: u16,
    pub(crate) message: String,
}

/// What a pipeline tells its element.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Report {
    /// The fetch stopped for now: all came, or enough for a while.
    Fetched,
    /// The head of a resource of sound alone is read.
    Meta(Meta),
    /// The first picture, or sound, is decoded (and, for a video, the
    /// head read with it).
    Ready(Meta),
    /// Seek `id` is done, at that time: 0 for one of the pipeline's own,
    /// as at a new speed.
    Seeked(u64, f64),
    /// The time, while playing.
    Time(f64),
    /// Playback reached the end, at that time.
    Ended(f64),
    Failed(Failure),
}

fn format_error() -> Failure {
    Failure {
        code: 4,
        message: "MEDIA_ELEMENT_ERROR: Format error".to_owned(),
    }
}

/// An element's sound as the mixer takes it: frames interleaved in
/// stereo, queued; whether it plays; its gain (volume, muted); and the
/// frames taken since the clock was last set.
///
/// A `MediaElementAudioSourceNode` takes it into its graph (`feed`)
/// rather than the output; a resource of another origin without CORS
/// (not `readable`) gives it silence there. The queue is at the output's rate,
/// or at that graph's once the pipeline decodes for it, so that a sound
/// at the graph's own rate reaches it as it was.
#[derive(Default)]
pub(crate) struct ElementSound {
    pub(crate) queue: Mutex<VecDeque<f32>>,
    pub(crate) playing: AtomicBool,
    pub(crate) gain: AtomicU32,
    pub(crate) taken: AtomicU64,
    feed: Mutex<Option<audio::nodes::external::External>>,
    /// Whether a graph may hear it: not until its source's first answer
    /// said so.
    pub(crate) readable: AtomicBool,
    /// What takes the sound from the output's rate to that of a graph
    /// that took it, and that rate.
    to_graph: Mutex<Option<(f32, media::Resampler)>>,
    /// The queue's rate (`f32` bits; 0 for the output's), kept with it.
    queue_rate: AtomicU32,
    /// A graph took the sound since the pipeline last decoded.
    retarget: AtomicBool,
    /// The part of a frame owed to the graph by the takes so far (`f64`
    /// bits).
    owed: AtomicU64,
    /// Whether the graph was given its lead since the queue restarted.
    led: AtomicBool,
}

impl ElementSound {
    pub(crate) fn set_gain(&self, gain: f32) {
        self.gain.store(gain.to_bits(), Ordering::Relaxed);
    }

    pub(crate) fn gain(&self) -> f32 {
        f32::from_bits(self.gain.load(Ordering::Relaxed))
    }

    /// The next source's, of the same element as `last`: its gain and the
    /// graph that took it, and nothing that came of this one, whose thread
    /// may still add to it.
    pub(crate) fn of_next_source(last: &Arc<ElementSound>) -> Arc<ElementSound> {
        let next = ElementSound {
            feed: Mutex::new(last.feed()),
            ..ElementSound::default()
        };
        next.set_gain(last.gain());
        Arc::new(next)
    }

    /// The graph that took the sound, if one did.
    pub(crate) fn feed(&self) -> Option<audio::nodes::external::External> {
        self.feed
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// Gives the sound to `external`'s graph, for good; false when one
    /// had it already. The pipeline decodes again for its rate.
    pub(crate) fn take_by(&self, external: audio::nodes::external::External) -> bool {
        let mut feed = self.feed.lock().unwrap_or_else(PoisonError::into_inner);
        if feed.is_some() {
            return false;
        }
        *feed = Some(external);
        self.retarget.store(true, Ordering::Relaxed);
        true
    }

    /// The rate the queue is to be at: the graph's that took the sound,
    /// else the output's.
    fn wanted_rate(&self) -> f32 {
        self.feed()
            .map(|external| external.rate)
            .filter(|rate| *rate > 0.0)
            .unwrap_or(OUTPUT_RATE as f32)
    }

    /// The queue's rate.
    fn queue_rate(&self) -> f32 {
        match f32::from_bits(self.queue_rate.load(Ordering::Relaxed)) {
            0.0 => OUTPUT_RATE as f32,
            rate => rate,
        }
    }

    /// Empties the queue, which is at the wanted rate from now.
    fn restart_queue(&self) {
        let mut queue = self.queue.lock().unwrap_or_else(PoisonError::into_inner);
        queue.clear();
        self.queue_rate
            .store(self.wanted_rate().to_bits(), Ordering::Relaxed);
        self.owed.store(0, Ordering::Relaxed);
        self.led.store(false, Ordering::Relaxed);
    }

    /// `samples`, interleaved at the output's rate, at `rate`: a graph's
    /// of another rate hears the sound at its pitch (0 is the output's).
    fn at_rate(&self, samples: Vec<f32>, rate: f32) -> Vec<f32> {
        if rate <= 0.0 || rate == OUTPUT_RATE as f32 {
            return samples;
        }
        let mut to_graph = self.to_graph.lock().unwrap_or_else(PoisonError::into_inner);
        if to_graph.as_ref().is_none_or(|(at, _)| *at != rate) {
            let resampler =
                media::Resampler::new(f64::from(OUTPUT_RATE), f64::from(rate), OUTPUT_CHANNELS);
            *to_graph = Some((rate, resampler));
        }
        match to_graph.as_mut() {
            Some((_, resampler)) => resampler.process(&samples),
            None => samples,
        }
    }

    /// Takes up to `into.len()` samples, adding them at its gain to
    /// `into`, or giving them to the graph that took the sound (as many
    /// frames as the graph's rate makes of that time, with a queue at
    /// it); the frames it took. A graph is first given a lead of
    /// [`PRIME`] frames more, which it keeps while it renders each wake's
    /// frames: a wake that renders a quantum past what it was given then
    /// finds it, rather than a gap.
    pub(crate) fn take_into(&self, into: &mut [f32]) -> usize {
        let gain = self.gain();
        let mut queue = self.queue.lock().unwrap_or_else(PoisonError::into_inner);
        let feed = self.feed();
        let lead = if feed.is_some() && !self.led.swap(true, Ordering::Relaxed) {
            PRIME
        } else {
            0
        };
        let mut n = queue.len().min(into.len() + lead * OUTPUT_CHANNELS) / OUTPUT_CHANNELS
            * OUTPUT_CHANNELS;
        let rate = self.queue_rate();
        match feed {
            Some(external) if rate == external.rate && rate != OUTPUT_RATE as f32 => {
                let silent = !self.readable.load(Ordering::Relaxed);
                let owed = f64::from_bits(self.owed.load(Ordering::Relaxed));
                let want = owed
                    + lead as f64
                    + (into.len() / OUTPUT_CHANNELS) as f64 * f64::from(rate)
                        / f64::from(OUTPUT_RATE);
                let whole = want.floor();
                let frames = (whole as usize).min(queue.len() / OUTPUT_CHANNELS);
                let owed = if frames == whole as usize {
                    want - whole
                } else {
                    0.0
                };
                self.owed.store(owed.to_bits(), Ordering::Relaxed);
                n = frames * OUTPUT_CHANNELS;
                let samples: Vec<f32> = queue
                    .drain(..n)
                    .map(|s| if silent { 0.0 } else { s * gain })
                    .collect();
                external
                    .feed
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .push(&samples, OUTPUT_CHANNELS);
            }
            Some(external) => {
                let silent = !self.readable.load(Ordering::Relaxed);
                let samples: Vec<f32> = queue
                    .drain(..n)
                    .map(|s| if silent { 0.0 } else { s * gain })
                    .collect();
                let samples = self.at_rate(samples, external.rate);
                external
                    .feed
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .push(&samples, OUTPUT_CHANNELS);
            }
            None => {
                n = n.min(into.len());
                for (o, s) in into.iter_mut().zip(queue.drain(..n)) {
                    *o += s * gain;
                }
            }
        }
        let frames = n / OUTPUT_CHANNELS;
        self.taken.fetch_add(frames as u64, Ordering::Relaxed);
        frames
    }
}

/// What the element asks and the pipeline keeps, under one lock.
struct State {
    playing: bool,
    rate: f64,
    seek: Option<(u64, f64)>,
    stopped: bool,
    /// Whether the page may read what comes of the resource: not until its
    /// first answer said so.
    readable: bool,
    meta: Option<Meta>,
    /// The pictures decoded, the first the one shown.
    pictures: VecDeque<Picture>,
    /// The clock: the media time it was last set at, and when (without
    /// sound, the system's time then).
    base: f64,
    since: Option<Instant>,
    /// Whether all there is, is decoded.
    drained: bool,
    ended: bool,
    /// The sound ran out before the pictures: the clock is the system's,
    /// to the end or until there is sound again.
    dry: bool,
    /// Whether it was ready to play: until then, nothing plays and the
    /// clock stands, whether asked to play or not.
    ready: bool,
    /// Whether all that is wanted is decoded, or the thread has ended.
    rests: bool,
    /// How much longer a test has each packet of sound take.
    #[cfg(test)]
    slow: Duration,
    /// Whether it waits so now, a packet of sound in hand.
    #[cfg(test)]
    slows: bool,
}

struct Shared {
    state: Mutex<State>,
    changed: Condvar,
    sound: Arc<ElementSound>,
    /// The most bytes of packets read ahead of their decoder.
    most_ahead: usize,
}

fn lock(shared: &Shared) -> MutexGuard<'_, State> {
    shared.state.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Shared {
    /// A pipeline's state before its resource is read: paused at 0.
    fn new(sound: Arc<ElementSound>, most_ahead: usize) -> Arc<Shared> {
        Arc::new(Shared {
            state: Mutex::new(State {
                playing: false,
                rate: 1.0,
                seek: None,
                stopped: false,
                readable: false,
                meta: None,
                pictures: VecDeque::new(),
                base: 0.0,
                since: None,
                drained: false,
                ended: false,
                dry: false,
                ready: false,
                rests: false,
                #[cfg(test)]
                slow: Duration::ZERO,
                #[cfg(test)]
                slows: false,
            }),
            changed: Condvar::new(),
            sound,
            most_ahead,
        })
    }

    /// The playback position the clock says.
    fn position(&self, state: &State) -> f64 {
        let has_sound = state.meta.as_ref().is_some_and(|m| m.sound) && !state.dry;
        let at = if has_sound {
            let taken = self.sound.taken.load(Ordering::Relaxed);
            state.base + taken as f64 / f64::from(self.sound.queue_rate()) * state.rate
        } else {
            match state.since {
                Some(since) if state.playing && state.ready => {
                    state.base + since.elapsed().as_secs_f64() * state.rate
                }
                _ => state.base,
            }
        };
        match &state.meta {
            Some(meta) if meta.duration.is_finite() => at.min(meta.duration),
            _ => at,
        }
    }

    /// Sets the clock at `time`, and when.
    fn set_clock(&self, state: &mut State, time: f64) {
        state.base = time;
        state.since = Some(Instant::now());
        self.sound.taken.store(0, Ordering::Relaxed);
    }
}

/// An element's pipeline; it stops when dropped.
pub(crate) struct Pipeline {
    shared: Arc<Shared>,
    /// The picture last given to paint, by its time.
    pub(crate) shown: Option<(u64, Arc<images::Image>)>,
    _mixing: mixer::Running,
    _ends: Ends,
}

impl Pipeline {
    /// Starts reading `resource`, which `hint` says what it may be,
    /// telling `tell` what it learns.
    pub(crate) fn start(
        resource: MediaResource,
        hint: Hint,
        tell: Box<dyn Fn(Report) + Send>,
        sound: Arc<ElementSound>,
    ) -> Pipeline {
        Pipeline::start_within(resource, hint, tell, sound, MAX_PACKETS_AHEAD)
    }

    /// [`Pipeline::start`] with so many bytes of packets read ahead.
    fn start_within(
        resource: MediaResource,
        hint: Hint,
        tell: Box<dyn Fn(Report) + Send>,
        sound: Arc<ElementSound>,
        most_ahead: usize,
    ) -> Pipeline {
        sound.restart_queue();
        let shared = Shared::new(sound.clone(), most_ahead);
        let mixing = mixer::add_element(&sound);
        let running = shared.clone();
        let ends = resource.ends();
        let _ = std::thread::Builder::new()
            .name("media pipeline".to_owned())
            .spawn(move || {
                run(&running, &resource, &hint, &*tell);
                lock(&running).rests = true;
            });
        Pipeline {
            shared,
            shown: None,
            _mixing: mixing,
            _ends: ends,
        }
    }

    /// Plays or pauses.
    pub(crate) fn set_playing(&self, playing: bool) {
        let mut state = lock(&self.shared);
        if state.playing == playing {
            return;
        }
        let now = self.shared.position(&state);
        state.playing = playing;
        self.shared.set_clock(&mut state, now);
        if playing {
            state.ended = false;
        }
        self.shared
            .sound
            .playing
            .store(playing && state.ready, Ordering::Relaxed);
        drop(state);
        self.shared.changed.notify_all();
    }

    /// Seeks to `time`; seek `id` is told done.
    pub(crate) fn seek(&self, id: u64, time: f64) {
        lock(&self.shared).seek = Some((id, time));
        self.shared.changed.notify_all();
    }

    /// The playback rate from now: a seek to where it is, unheard, but
    /// that a seek still to be done is kept, its sound decoded at this
    /// rate and told done.
    pub(crate) fn set_rate(&self, rate: f64) {
        let mut state = lock(&self.shared);
        if state.rate == rate {
            return;
        }
        let now = self.shared.position(&state);
        state.rate = rate;
        if state.seek.is_none() {
            state.seek = Some((0, now));
        }
        drop(state);
        self.shared.changed.notify_all();
    }

    /// The gain its sound is mixed at: its volume, or none muted.
    pub(crate) fn set_gain(&self, gain: f32) {
        self.shared.sound.set_gain(gain);
    }

    /// The current playback position.
    pub(crate) fn position(&self) -> f64 {
        let state = lock(&self.shared);
        self.shared.position(&state)
    }

    /// What it waits on, for a runner's log: its position and clock, a
    /// seek still to be done, and what is decoded.
    pub(crate) fn waits(&self) -> String {
        let state = lock(&self.shared);
        let clock = match state.meta.as_ref() {
            None => "no head read",
            Some(meta) if meta.sound && !state.dry => "the sound's clock",
            Some(_) => "the system's clock",
        };
        let seek = match state.seek {
            Some((_, to)) => format!("a seek to {to:.3} to do"),
            None => "no seek to do".to_owned(),
        };
        let queued = self
            .shared
            .sound
            .queue
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .len()
            / OUTPUT_CHANNELS;
        format!(
            "at {:.3} by {clock}, rate {}, {seek}, {queued} frames of sound and {} pictures \
             decoded{}{}{}",
            self.shared.position(&state),
            state.rate,
            state.pictures.len(),
            if state.ready { "" } else { ", not ready" },
            if state.drained { ", all read" } else { "" },
            if state.playing { "" } else { ", told to pause" },
        )
    }

    /// Whether it reads or decodes, or is asked to: not one whose queues
    /// are full, or whose resource is at its end.
    pub(crate) fn decoding(&self) -> bool {
        let state = lock(&self.shared);
        !state.rests || state.seek.is_some()
    }

    /// Whether a picture is decoded to show.
    pub(crate) fn has_picture(&self) -> bool {
        !lock(&self.shared).pictures.is_empty()
    }

    /// The picture shown at the current position, if one is decoded.
    pub(crate) fn picture(&self) -> Option<Picture> {
        let mut state = lock(&self.shared);
        let now = self.shared.position(&state);
        while state.pictures.len() > 1 && state.pictures[1].time <= now + 1e-6 {
            state.pictures.pop_front();
        }
        let picture = state.pictures.front().cloned();
        drop(state);
        self.shared.changed.notify_all();
        picture
    }

    /// Whether the page may read its pictures.
    pub(crate) fn readable(&self) -> bool {
        lock(&self.shared).readable
    }
}

impl Drop for Pipeline {
    fn drop(&mut self) {
        lock(&self.shared).stopped = true;
        self.shared.sound.playing.store(false, Ordering::Relaxed);
        self.shared.changed.notify_all();
    }
}

/// The decoders of a resource's first sound and picture tracks, and the
/// sound's way to the output's rate.
struct Decoders {
    sound: Option<(u32, SoundDecoder)>,
    picture: Option<(u32, PictureDecoder)>,
    resampler: Option<media::Resampler>,
    /// The sound's frames before `from` are dropped: a seek's.
    from: f64,
    /// The packets in a row that gave nothing.
    barren: usize,
    /// Whether there was sound since the last seek.
    sounded: bool,
    /// Whether the last picture was decoded.
    pictures_over: bool,
    /// The file's time at the clock's zero: its first packet's, which a
    /// stream joined late has far from it; or none, before that packet. A
    /// seek's time is the clock's.
    start: Option<f64>,
    /// Where in the file the sound decoded ends, or as late as can be
    /// where the last packet gave none.
    heard: f64,
}

/// A sound's packet this much later than the end of the sound before it, in
/// seconds, comes after a silence: it waits for its time.
const GAP: f64 = 0.1;

impl Decoders {
    fn reset(&mut self, from: f64) {
        if let Some((_, decoder)) = &mut self.sound {
            decoder.reset();
        }
        if let Some((_, decoder)) = &mut self.picture {
            let _ = decoder.reset();
        }
        self.resampler = None;
        self.from = from;
        self.barren = 0;
        self.sounded = false;
        self.pictures_over = false;
        self.start = Some(0.0);
        self.heard = from;
    }

    /// Whether the next sound comes after a silence.
    fn silence(&self, ahead: &Ahead) -> bool {
        let next = ahead.sound.first();
        next.is_some_and(|packet| packet.time > self.heard + GAP)
    }

    /// Whether there is sound still to decode, as far as is known.
    fn sound_to_come(&self, ahead: &Ahead) -> bool {
        self.sound.is_some() && !(ahead.ended && ahead.sound.first().is_none())
    }

    fn picture_to_come(&self) -> bool {
        self.picture.is_some() && !self.pictures_over
    }
}

/// The sound's samples as the queue's: stereo (the first two channels,
/// or one on both), at its rate scaled by `rate`, resampled to `to`.
fn to_output(
    sound: &media::Sound,
    from: f64,
    (rate, to): (f64, f64),
    resampler: &mut Option<media::Resampler>,
) -> Vec<f32> {
    let channels = usize::from(sound.channels.max(1));
    let frames = sound.samples.len() / channels;
    let skip = (((from - sound.time) * f64::from(sound.rate))
        .ceil()
        .max(0.0) as usize)
        .min(frames);
    let mut stereo = Vec::with_capacity((frames - skip) * OUTPUT_CHANNELS);
    for frame in sound.samples.chunks_exact(channels).skip(skip) {
        let left = frame[0];
        let right = if channels > 1 { frame[1] } else { frame[0] };
        stereo.push(left);
        stereo.push(right);
    }
    // At the queue's rate already: as it is.
    if f64::from(sound.rate) * rate == to {
        return stereo;
    }
    let resampler = resampler.get_or_insert_with(|| {
        media::Resampler::new(f64::from(sound.rate) * rate, to, OUTPUT_CHANNELS)
    });
    resampler.process(&stereo)
}

fn run(shared: &Shared, resource: &MediaResource, hint: &Hint, tell: &dyn Fn(Report)) {
    // The head first: the fetch at rest, or enough of it.
    loop {
        if lock(shared).stopped {
            return;
        }
        if let Some(MediaError::Network(_)) = resource.failed() {
            tell(Report::Failed(format_error()));
            return;
        }
        if resource.idle() || resource.bytes_held() as u64 >= HEAD {
            break;
        }
        std::thread::sleep(LOOK);
    }
    // Another origin's, without CORS: a graph hears silence of it, and a
    // canvas that draws it is not read.
    let readable = resource
        .head()
        .is_some_and(|head| head.response_type != net::ResponseType::Opaque);
    shared.sound.readable.store(readable, Ordering::Relaxed);
    lock(shared).readable = readable;
    tell(Report::Fetched);
    let mut demuxer = match Demuxer::open(Box::new(resource.opener()), hint) {
        Ok(demuxer) => demuxer,
        Err(_) => {
            tell(Report::Failed(format_error()));
            return;
        }
    };
    let sound = demuxer
        .tracks()
        .iter()
        .find(|t| t.is_sound() && t.decodable())
        .and_then(|t| SoundDecoder::new(t).ok().map(|d| (t.id, d)));
    let picture = demuxer
        .tracks()
        .iter()
        .find(|t| t.is_picture() && t.decodable())
        .and_then(|t| PictureDecoder::new(t).ok().map(|d| (t.id, d)));
    if sound.is_none() && picture.is_none() {
        tell(Report::Failed(format_error()));
        return;
    }
    let size = demuxer.tracks().iter().find_map(|t| match t.kind {
        media::TrackKind::Picture { width, height, .. }
            if picture.as_ref().is_some_and(|(id, _)| *id == t.id) =>
        {
            Some((width, height))
        }
        _ => None,
    });
    let duration = demuxer.duration().unwrap_or(f64::INFINITY);
    let mut decoders = Decoders {
        sound,
        picture,
        resampler: None,
        from: 0.0,
        barren: 0,
        sounded: false,
        pictures_over: false,
        start: None,
        heard: 0.0,
    };
    let meta = Meta {
        duration,
        size,
        sound: decoders.sound.is_some(),
    };
    lock(shared).meta = Some(meta.clone());
    // A resource of sound alone tells its head before its first sound.
    if decoders.picture.is_none() {
        tell(Report::Meta(meta.clone()));
    }
    let mut ahead = Ahead::new(shared.most_ahead);
    // The first picture, or sound, before the element hears of it.
    let mut told_ready = false;
    let mut last_time = Instant::now();
    loop {
        let mut state = lock(shared);
        if state.stopped {
            return;
        }
        // A graph took the sound: decoded again for its rate from where
        // it is, unheard.
        if shared.sound.retarget.swap(false, Ordering::Relaxed) && state.seek.is_none() {
            state.seek = Some((0, shared.position(&state)));
        }
        // A seek: the demuxer to its packet, the queues emptied, the
        // decoders made again, and decoding forward to its time.
        if let Some((id, time)) = state.seek.take() {
            state.rests = false;
            state.pictures.clear();
            state.drained = false;
            state.ended = false;
            state.dry = false;
            shared.sound.restart_queue();
            shared.set_clock(&mut state, time);
            drop(state);
            let track = decoders
                .picture
                .as_ref()
                .map(|(id, _)| *id)
                .or(decoders.sound.as_ref().map(|(id, _)| *id))
                .unwrap_or(0);
            let _ = demuxer.seek(time, track);
            decoders.reset(time);
            ahead = Ahead::new(shared.most_ahead);
            forward(shared, &mut demuxer, &mut decoders, &mut ahead, time);
            // One nobody asked for is told too: a page drawn since the
            // pictures were emptied draws the one there is now.
            tell(Report::Seeked(id, time));
            continue;
        }
        let playing = state.playing;
        // The pictures the clock passed go, the one shown kept.
        let now = shared.position(&state);
        while state.pictures.len() > 1 && state.pictures[1].time <= now + 1e-6 {
            state.pictures.pop_front();
        }
        let queued = shared
            .sound
            .queue
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .len()
            / OUTPUT_CHANNELS;
        // A sound that is silent for a while, whose next packet is past all
        // that is read ahead, or that has none: the system's clock on. It
        // is the sound's again when the next is due, and stands until that
        // is decoded: a decoder that is slow would never catch up with it.
        let mut silence = decoders.silence(&ahead);
        if meta.sound && playing && state.ready {
            let next = ahead.sound.first().map(|packet| packet.time);
            let at = now + decoders.start.unwrap_or(0.0);
            if !state.dry && queued == 0 && (silence || next.is_none() && !ahead.reads()) {
                state.dry = true;
                shared.set_clock(&mut state, now);
            } else if state.dry && next.is_some_and(|time| time <= at) {
                state.dry = false;
                shared.set_clock(&mut state, now);
                decoders.from = at;
                decoders.heard = at;
                silence = false;
            }
        }
        let wants = Wants {
            sound: !state.dry
                && !silence
                && queued < MAX_DECODED_SOUND
                && decoders.sound_to_come(&ahead),
            picture: state.pictures.len() < MAX_DECODED_PICTURES && decoders.picture_to_come(),
        };
        state.drained = !decoders.sound_to_come(&ahead) && !decoders.picture_to_come();
        let drained = state.drained;
        // Ready: the first picture, and enough sound to play on with, or all
        // there is of them for now.
        let can = wants.can(&ahead);
        if !told_ready {
            let stuck = !can && (wants.sound || wants.picture);
            let pictured = !decoders.picture_to_come() || !state.pictures.is_empty();
            let sounded = !decoders.sound_to_come(&ahead) || silence || queued >= READY_SOUND;
            if (pictured && sounded) || stuck {
                // Playback, if asked for, starts now, its clock with it.
                state.ready = true;
                shared.set_clock(&mut state, now);
                shared.sound.playing.store(state.playing, Ordering::Relaxed);
                drop(state);
                told_ready = true;
                tell(Report::Ready(meta.clone()));
                continue;
            }
        }
        // The end: decoded all, and the clock past the last of it.
        if playing && drained && !state.ended {
            let sound_left = queued > 0;
            let now = shared.position(&state);
            let at_end = if meta.duration.is_finite() {
                now >= meta.duration - 1e-3
                    || (!sound_left && meta.sound && decoders.picture.is_none())
            } else {
                !sound_left
            };
            if at_end {
                let end = if meta.duration.is_finite() {
                    meta.duration
                } else {
                    now
                };
                state.ended = true;
                state.playing = false;
                shared.sound.playing.store(false, Ordering::Relaxed);
                shared.set_clock(&mut state, end);
                drop(state);
                tell(Report::Ended(end));
                continue;
            }
        }
        if playing && last_time.elapsed() >= TIME_UPDATE {
            last_time = Instant::now();
            let now = shared.position(&state);
            drop(state);
            tell(Report::Time(now));
            continue;
        }
        if !playing {
            last_time = Instant::now();
        }
        state.rests = !can;
        if state.rests {
            let _ = shared
                .changed
                .wait_timeout(state, LOOK)
                .unwrap_or_else(PoisonError::into_inner);
            continue;
        }
        drop(state);
        step(shared, &mut demuxer, &mut decoders, &mut ahead, wants, None);
    }
}

/// What there is to decode for: the sound, the picture.
#[derive(Clone, Copy)]
struct Wants {
    sound: bool,
    picture: bool,
}

impl Wants {
    /// Whether there is any of it to do now: not where what is wanted is
    /// past all that may be read ahead.
    fn can(self, ahead: &Ahead) -> bool {
        (self.sound && ahead.sound.first().is_some())
            || (self.picture && (ahead.picture.first().is_some() || ahead.ended))
            || ((self.sound || self.picture) && ahead.reads())
    }
}

/// Decodes forward after a seek to `to`, until the picture and the sound
/// there are; or until the element is gone, whatever the file says is still
/// to come.
fn forward(
    shared: &Shared,
    demuxer: &mut Demuxer,
    decoders: &mut Decoders,
    ahead: &mut Ahead,
    to: f64,
) {
    loop {
        let state = lock(shared);
        if state.stopped {
            return;
        }
        let there = state.pictures.back().is_some_and(|p| p.time + 1e-6 >= to);
        drop(state);
        let wants = Wants {
            sound: !decoders.sounded && decoders.sound_to_come(ahead) && !decoders.silence(ahead),
            picture: !there && decoders.picture_to_come(),
        };
        if !wants.can(ahead) {
            return;
        }
        step(shared, demuxer, decoders, ahead, wants, Some(to));
    }
}

/// Decodes a packet of what `wants` says that waits, or reads one. After a
/// seek to `to`, the pictures before it but the last are passed.
fn step(
    shared: &Shared,
    demuxer: &mut Demuxer,
    decoders: &mut Decoders,
    ahead: &mut Ahead,
    wants: Wants,
    to: Option<f64>,
) {
    let waited = |ahead: &mut Ahead, sound| Some((sound, ahead.take(sound)?));
    let mut next = None;
    if wants.sound {
        next = waited(ahead, true);
    }
    if wants.picture && next.is_none() {
        next = waited(ahead, false);
    }
    let (sound, packet) = match next {
        Some(next) => next,
        // The last pictures, which the decoder kept.
        None if ahead.ended => {
            if let Some((_, decoder)) = &mut decoders.picture
                && let Ok(pictures) = decoder.drain()
            {
                lock(shared).pictures.extend(pictures);
            }
            decoders.pictures_over = true;
            return;
        }
        None => {
            let packet = match demuxer.next_packet() {
                Ok(Some(packet)) if decoders.barren < media::MAX_BARREN_PACKETS => packet,
                _ => {
                    ahead.ended = true;
                    return;
                }
            };
            let of = |id: Option<u32>| id == Some(packet.track);
            let sound = of(decoders.sound.as_ref().map(|(id, _)| *id));
            if !sound && !of(decoders.picture.as_ref().map(|(id, _)| *id)) {
                decoders.barren += 1;
                return;
            }
            if decoders.start.is_none() {
                decoders.start = Some(packet.time);
                decoders.heard = packet.time;
            }
            ahead.put(sound, packet);
            return;
        }
    };
    decoders.barren += 1;
    if sound {
        let Some((_, decoder)) = &mut decoders.sound else {
            return;
        };
        #[cfg(test)]
        {
            let slow = lock(shared).slow;
            lock(shared).slows = !slow.is_zero();
            std::thread::sleep(slow);
            lock(shared).slows = false;
        }
        // As late as can be, until there is sound of it.
        decoders.heard = f64::INFINITY;
        let Ok(sound) = decoder.decode(&packet) else {
            return;
        };
        if !sound.samples.is_empty() {
            decoders.barren = 0;
            let frames = sound.samples.len() / usize::from(sound.channels.max(1));
            decoders.heard = sound.time + frames as f64 / f64::from(sound.rate);
        }
        let rate = lock(shared).rate;
        let to = f64::from(shared.sound.queue_rate());
        let samples = to_output(&sound, decoders.from, (rate, to), &mut decoders.resampler);
        decoders.sounded |= !samples.is_empty();
        shared
            .sound
            .queue
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .extend(samples);
    } else if let Some((_, decoder)) = &mut decoders.picture
        && let Ok(pictures) = decoder.decode(&packet)
    {
        if !pictures.is_empty() {
            decoders.barren = 0;
        }
        let mut state = lock(shared);
        for picture in pictures {
            if to.is_some_and(|to| picture.time < to - 1e-6) {
                state.pictures.clear();
            }
            state.pictures.push_back(picture);
        }
    }
}

impl Report {
    /// The report as it crosses to the document's task.
    pub(crate) fn to_json(&self) -> devtools::Json {
        use devtools::Json;
        let meta = |meta: &Meta| {
            Json::object([
                (
                    "duration",
                    Json::from(if meta.duration.is_finite() {
                        meta.duration
                    } else {
                        -1.0
                    }),
                ),
                ("width", Json::from(u64::from(meta.size.map_or(0, |s| s.0)))),
                (
                    "height",
                    Json::from(u64::from(meta.size.map_or(0, |s| s.1))),
                ),
                ("video", Json::Bool(meta.size.is_some())),
                ("sound", Json::Bool(meta.sound)),
            ])
        };
        let kind = |kind: &str| ("kind", Json::from(kind));
        match self {
            Report::Fetched => Json::object([kind("fetched")]),
            Report::Meta(m) => Json::object([kind("meta"), ("meta", meta(m))]),
            Report::Ready(m) => Json::object([kind("ready"), ("meta", meta(m))]),
            Report::Seeked(id, time) => Json::object([
                kind("seeked"),
                ("id", Json::from(*id)),
                ("time", Json::from(*time)),
            ]),
            Report::Time(time) => Json::object([kind("time"), ("time", Json::from(*time))]),
            Report::Ended(time) => Json::object([kind("ended"), ("time", Json::from(*time))]),
            Report::Failed(failure) => Json::object([
                kind("failed"),
                ("code", Json::from(u64::from(failure.code))),
                ("message", Json::from(failure.message.as_str())),
            ]),
        }
    }

    pub(crate) fn from_json(json: &devtools::Json) -> Option<Report> {
        use devtools::Json;
        let number = |name: &str| json.get(name).and_then(Json::as_f64);
        let meta = || {
            let meta = json.get("meta")?;
            let get = |name: &str| meta.get(name).and_then(Json::as_f64);
            let duration = get("duration")?;
            let video = meta.get("video").and_then(Json::as_bool)?;
            Some(Meta {
                duration: if duration < 0.0 {
                    f64::INFINITY
                } else {
                    duration
                },
                size: video.then(|| {
                    (
                        get("width").unwrap_or(0.0) as u32,
                        get("height").unwrap_or(0.0) as u32,
                    )
                }),
                sound: meta.get("sound").and_then(Json::as_bool)?,
            })
        };
        Some(match json.get("kind").and_then(Json::as_str)? {
            "fetched" => Report::Fetched,
            "meta" => Report::Meta(meta()?),
            "ready" => Report::Ready(meta()?),
            "seeked" => Report::Seeked(number("id")? as u64, number("time")?),
            "time" => Report::Time(number("time")?),
            "ended" => Report::Ended(number("time")?),
            "failed" => Report::Failed(Failure {
                code: number("code")? as u16,
                message: json.get("message").and_then(Json::as_str)?.to_owned(),
            }),
            _ => return None,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use net::test_server::{Reply, TestServer};
    use net::{Client, Destination, Request};

    #[test]
    fn a_rate_set_before_a_seek_is_done_keeps_the_seek() {
        // WPT's preserves-pitch: a seek to 0, then `playbackRate`, before
        // the pipeline's thread took the seek. The seek is still told
        // done, else the element waits on it for ever; a rate set with no
        // seek waiting seeks to where it is, unheard.
        let sound = Arc::new(ElementSound::default());
        let pipeline = Pipeline {
            shown: None,
            shared: Shared::new(sound.clone(), MAX_PACKETS_AHEAD),
            _mixing: mixer::add_element(&sound),
            _ends: Ends::default(),
        };
        pipeline.seek(7, 0.0);
        pipeline.set_rate(2.0);
        let state = lock(&pipeline.shared);
        assert_eq!((state.seek, state.rate), (Some((7, 0.0)), 2.0));
        drop(state);
        lock(&pipeline.shared).seek = None;
        pipeline.set_rate(0.5);
        assert_eq!(lock(&pipeline.shared).seek, Some((0, 0.0)));
    }

    #[test]
    fn a_graph_at_the_sounds_rate_takes_it_as_it_was() {
        // WPT's mediaElementAudioSourceToScriptProcessorTest: a sound at
        // 44.1 kHz reaches a graph at 44.1 kHz unresampled, every frame
        // of it in order, as many a second as the graph's rate.
        let sound = ElementSound::default();
        sound.readable.store(true, Ordering::Relaxed);
        let external = audio::nodes::external::External {
            rate: 44_100.0,
            ..Default::default()
        };
        assert!(sound.take_by(external.clone()));
        assert!(!sound.take_by(external.clone()));
        sound.restart_queue();
        let decoded = media::Sound {
            time: 0.0,
            rate: 44_100,
            channels: 1,
            samples: (0..44_100).map(|i| i as f32 / 44_100.0).collect(),
        };
        let to = f64::from(sound.queue_rate());
        let samples = to_output(&decoded, 0.0, (1.0, to), &mut None);
        assert_eq!(samples.len(), 2 * 44_100);
        sound.queue.lock().unwrap().extend(samples);
        sound.set_gain(1.0);
        // A second of the output's, 480 frames a wake.
        let mut taken = 0;
        for _ in 0..100 {
            taken += sound.take_into(&mut [0.0; 960]);
        }
        assert_eq!(taken, 44_100);
        let feed = external.feed.lock().unwrap();
        let left: Vec<f32> = feed.channels[0].iter().copied().collect();
        assert_eq!(left, decoded.samples);
    }

    /// Decodes forward in eight million packets of `byte` until sound from
    /// `from` on is there, on a thread; it says when it is done.
    fn forward(byte: u8, from: f64) -> (Arc<Shared>, std::sync::mpsc::Receiver<()>) {
        let mut file = include_bytes!("../../../media/fixtures/shared-chunks.mp4").to_vec();
        file[24..24 + 4_200].fill(byte);
        let shared = Shared::new(Arc::default(), MAX_PACKETS_AHEAD);
        let (say, done) = std::sync::mpsc::channel();
        let state = shared.clone();
        std::thread::spawn(move || {
            let source = Box::new(media::Bytes::new(file));
            let mut demuxer = Demuxer::open(source, &Hint::default()).expect("a file");
            let track = demuxer.first_sound().expect("a sound").clone();
            let mut decoders = Decoders {
                sound: Some((track.id, SoundDecoder::new(&track).expect("a decoder"))),
                picture: None,
                resampler: None,
                from,
                barren: 0,
                sounded: false,
                pictures_over: false,
                start: None,
                heard: 0.0,
            };
            let mut ahead = Ahead::new(MAX_PACKETS_AHEAD);
            super::forward(&state, &mut demuxer, &mut decoders, &mut ahead, from);
            lock(&state).drained = ahead.ended;
            let _ = say.send(());
        });
        (shared, done)
    }

    #[test]
    fn what_decodes_forward_ends_with_its_element() {
        // Sound of every packet, all of it before the time sought.
        let (shared, done) = forward(8, 1e9);
        assert!(done.recv_timeout(Duration::from_millis(200)).is_err());
        lock(&shared).stopped = true;
        done.recv_timeout(Duration::from_secs(20)).expect("ended");
        assert!(!lock(&shared).drained);
    }

    #[test]
    fn packets_that_give_nothing_end_the_file() {
        let (shared, done) = forward(0xFF, 0.0);
        done.recv_timeout(Duration::from_secs(20)).expect("ended");
        assert!(lock(&shared).drained);
    }

    #[test]
    fn a_source_let_go_adds_no_sound_to_the_next_ones() {
        let server = TestServer::plain(|_| Reply::ok("video/mp4", SOUND_LONGER));
        let clip = Request::get(server.url("/clip"), Destination::Video);
        let resource = MediaResource::start(Arc::new(Client::default()), clip);
        let (say, told) = std::sync::mpsc::channel();
        let tell = Box::new(move |report| drop(say.send(report)));
        let external = audio::nodes::external::External {
            rate: 48_000.0,
            ..Default::default()
        };
        let old = Arc::new(ElementSound::default());
        old.set_gain(0.5);
        assert!(old.take_by(external));
        let pipeline = Pipeline::start(resource, Hint::default(), tell, old.clone());
        while !matches!(
            told.recv_timeout(Duration::from_secs(20)).expect("told"),
            Report::Ready(_)
        ) {}
        assert!(old.readable.load(Ordering::Relaxed));
        // Let go as it holds a packet of sound, a while before it is decoded:
        // there is room for more, as if what it had queued were played.
        lock(&pipeline.shared).slow = Duration::from_secs(1);
        old.queue.lock().unwrap().clear();
        pipeline.shared.changed.notify_all();
        let deadline = Instant::now() + Duration::from_secs(20);
        let shared = pipeline.shared.clone();
        while !lock(&shared).slows {
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(1));
        }
        let had = old.queue.lock().unwrap().len();
        drop(pipeline);
        let next = ElementSound::of_next_source(&old);
        assert!((next.gain() - 0.5).abs() < 1e-6 && next.feed().is_some());
        while !lock(&shared).rests {
            assert!(Instant::now() < deadline);
            std::thread::sleep(LOOK);
        }
        assert!(old.queue.lock().unwrap().len() > had);
        assert!(next.queue.lock().unwrap().is_empty());
    }

    #[test]
    fn what_one_source_is_found_to_be_the_next_is_not() {
        for readable in [true, false] {
            let old = Arc::new(ElementSound::default());
            let next = ElementSound::of_next_source(&old);
            next.readable.store(!readable, Ordering::Relaxed);
            // Late: its thread was held between its answer and this.
            old.readable.store(readable, Ordering::Relaxed);
            assert_eq!(next.readable.load(Ordering::Relaxed), !readable);
            let next = ElementSound::of_next_source(&old);
            assert!(!next.readable.load(Ordering::Relaxed), "not yet known");
        }
    }

    /// Just before the sound past [`PICTURE_LONGER`]'s silence is due.
    const LATE: f64 = 5.9;

    /// What a test saw as a file played: where, how much sound was queued,
    /// and whether the clock was the sound's.
    struct Seen {
        at: f64,
        queued: usize,
        by_sound: bool,
    }

    impl Seen {
        fn within(&self, from: f64, to: f64) -> bool {
            self.at > from && self.at < to
        }
    }

    /// Plays `file` to `to` with no more of either track decoded than the
    /// queues are for: at four times the speed after a seek to `from`, or
    /// as it is from its start. Where each packet of sound takes `slow`
    /// longer, at its own speed, and the pipeline's thread stands still
    /// for four tenths of a second from [`LATE`] on.
    fn plays(
        file: &'static [u8],
        most: usize,
        from: Option<f64>,
        to: f64,
        slow: Duration,
    ) -> Vec<Seen> {
        let server = TestServer::plain(move |_| Reply::ok("video/mp4", file));
        let clip = Request::get(server.url("/clip"), Destination::Video);
        let resource = MediaResource::start(Arc::new(Client::default()), clip);
        let (say, told) = std::sync::mpsc::channel();
        let tell = Box::new(move |report| drop(say.send(report)));
        let sound = Arc::new(ElementSound::default());
        let pipeline = Pipeline::start_within(resource, Hint::default(), tell, sound.clone(), most);
        let hears = |what: fn(&Report) -> bool| {
            while !what(&told.recv_timeout(Duration::from_secs(20)).expect("told")) {}
        };
        hears(|report| matches!(report, Report::Ready(_)));
        lock(&pipeline.shared).slow = slow;
        if let Some(from) = from {
            if slow.is_zero() {
                pipeline.set_rate(4.0);
            }
            pipeline.seek(1, from);
            hears(|report| matches!(report, Report::Seeked(1, _)));
        }
        let deadline = Instant::now() + Duration::from_secs(60);
        // Paused, it rests once the queues are full, whatever the machine.
        loop {
            assert!(Instant::now() < deadline, "{}", pipeline.waits());
            let rests = lock(&pipeline.shared).rests;
            let queued = sound.queue.lock().unwrap().len() / OUTPUT_CHANNELS;
            assert!(queued <= MAX_DECODED_SOUND * 5 / 4, "{queued}");
            if rests {
                break;
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        pipeline.set_playing(true);
        let mut late = slow.is_zero();
        let mut seen: Vec<Seen> = Vec::new();
        while seen.last().is_none_or(|last| last.at < to) {
            assert!(Instant::now() < deadline, "{}", pipeline.waits());
            let state = lock(&pipeline.shared);
            // A packet's worth past them.
            let pictures = state.pictures.len();
            assert!(pictures <= MAX_DECODED_PICTURES + 1, "{pictures}");
            let queued = sound.queue.lock().unwrap().len();
            assert!(
                queued <= 2 * OUTPUT_CHANNELS * MAX_DECODED_SOUND,
                "{queued}"
            );
            seen.push(Seen {
                at: pipeline.shared.position(&state),
                queued,
                by_sound: !state.dry,
            });
            if !late && seen.last().is_some_and(|last| last.at >= LATE) {
                late = true;
                std::thread::sleep(Duration::from_millis(400));
            }
            drop(state);
            std::thread::sleep(Duration::from_millis(2));
        }
        seen
    }

    const SOUND_LONGER: &[u8] = include_bytes!("../../../media/fixtures/sound-longer.mp4");
    const PICTURE_LONGER: &[u8] = include_bytes!("../../../media/fixtures/picture-longer.mp4");
    const LATE_SOUND: &[u8] = include_bytes!("../../../media/fixtures/late-sound.webm");

    #[test]
    fn a_track_that_ends_first_has_no_more_decoded_of_the_other() {
        let _turn = crate::testing::audio_turn();
        for most in [MAX_PACKETS_AHEAD, 4_000] {
            // From before its end on, and from past it.
            plays(SOUND_LONGER, most, Some(1.0), 8.0, Duration::ZERO);
            plays(SOUND_LONGER, most, Some(10.0), 14.0, Duration::ZERO);
            plays(PICTURE_LONGER, most, Some(20.0), 24.0, Duration::ZERO);
        }
    }

    /// The clock goes on through a silence, and the sound past it waits for
    /// its time.
    #[test]
    fn sound_after_a_silence_is_heard_at_its_time() {
        let _turn = crate::testing::audio_turn();
        for most in [MAX_PACKETS_AHEAD, 4_000] {
            // Two seconds of sound, and again from the sixth to the eighth:
            // from before the silence, and from within it. Then a file
            // whose sound begins a second after its pictures.
            for (file, from, silent, to) in [
                (PICTURE_LONGER, Some(1.0), (3.0, 5.9), 12.0),
                (PICTURE_LONGER, Some(4.0), (4.0, 5.9), 12.0),
                (LATE_SOUND, None, (0.0, 0.9), 2.0),
            ] {
                let seen = plays(file, most, from, to, Duration::ZERO);
                let early = seen
                    .iter()
                    .any(|s| s.within(silent.0, silent.1) && s.queued > 0);
                let end = silent.1 + 2.0;
                let heard = seen.iter().any(|s| s.within(silent.1, end) && s.queued > 0);
                assert!(!early && heard, "{from:?}: {early}, {heard}");
            }
        }
    }

    /// A decoder too slow for the speed, and a thread that is late, as on a
    /// loaded machine: the sound past a silence is skipped up to where the
    /// clock is, and what follows is heard, the clock with it.
    #[test]
    fn sound_after_a_silence_is_heard_from_a_slow_decoder() {
        let _turn = crate::testing::audio_turn();
        // Twenty milliseconds of sound a packet.
        let slow = Duration::from_millis(32);
        let seen = plays(PICTURE_LONGER, MAX_PACKETS_AHEAD, Some(5.0), 9.0, slow);
        // Whoever has the clock, and from when: the system's through the
        // silence, then the sound's from wherever the thread came to it,
        // up to near its end at 8.
        let mut turns: Vec<(f64, bool)> = Vec::new();
        for s in seen.iter().filter(|s| s.within(LATE, 7.8)) {
            if turns.last().is_none_or(|last| last.1 != s.by_sound) {
                turns.push((s.at, s.by_sound));
            }
        }
        let by = turns.iter().map(|turn| turn.1).collect::<Vec<_>>();
        assert!(by == [false, true] || by == [true], "{turns:.2?}");
    }
}
