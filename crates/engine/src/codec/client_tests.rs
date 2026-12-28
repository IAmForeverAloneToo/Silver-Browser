use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use super::client::*;
use super::relay::{Act, MAX_ENDS, NoStart, Relay};
use super::streams::{MAX_PACKET_BYTES, MAX_PICTURES, MAX_SOUNDS, MAX_UNTAKEN};
use super::wire::*;
use crate::ipc::Bytes;

/// A decoder that gives a picture or a block of sound for each packet,
/// and ends at one that is `deadly`.
struct Decoder {
    asked: VecDeque<ToCodec>,
    streams: BTreeMap<u32, Decoding>,
    deadly: fn(&[u8]) -> bool,
    keeps: usize,
    keeps_sound: usize,
}

struct Decoding {
    codec: Codec,
    /// What it has out.
    out: usize,
    /// The times of what it holds back.
    kept: BTreeSet<i64>,
}

const DEADLY: u8 = 0xDD;

/// The rate and the frames of a block of sound.
const RATE: u32 = 48_000;
pub(crate) const FRAMES: usize = 1_024;

fn sound(stream: u32, time: i64) -> FromCodec {
    let sample = 0.25f32.to_le_bytes();
    FromCodec::Sound {
        stream,
        time,
        rate: RATE,
        channels: 2,
        data: Bytes(sample.repeat(FRAMES * 2)),
    }
}

fn picture(stream: u32, time: i64) -> FromCodec {
    FromCodec::Picture {
        stream,
        time,
        width: 48,
        height: 48,
        matrix: Matrix::Bt709,
        full_range: false,
        data: Bytes(vec![0; 48 * 48 * 3 / 2]),
    }
}

impl Decoding {
    /// Gives the oldest of what it holds past `keeps`.
    fn gives(&mut self, stream: u32, keeps: usize, said: &mut Vec<FromCodec>) {
        while self.kept.len() > keeps {
            let time = self.kept.pop_first().expect("some");
            self.out += 1;
            said.push(match self.codec {
                Codec::H264 => picture(stream, time),
                Codec::Aac => sound(stream, time),
            });
        }
    }

    /// Whether all it holds, and one more, may be given.
    fn room(&self) -> bool {
        let most = match self.codec {
            Codec::H264 => MAX_PICTURES,
            Codec::Aac => MAX_SOUNDS,
        };
        self.out + self.kept.len() < most
    }
}

impl Decoder {
    /// What it says to the next it can do; Err where it ends.
    fn turn(&mut self) -> Result<Option<Vec<FromCodec>>, ()> {
        // A stream with its output all out rests, its end waiting too.
        let blocked = |message: &ToCodec| {
            matches!(message, ToCodec::Packet { .. } | ToCodec::Drain { .. })
                && !self
                    .streams
                    .get(&message.stream())
                    .is_none_or(Decoding::room)
        };
        let Some(at) = self.asked.iter().position(|message| !blocked(message)) else {
            return Ok(None);
        };
        let message = self.asked.remove(at).expect("it is there");
        let stream = message.stream();
        if let ToCodec::Open { codec, .. } = message {
            let (out, kept) = (0, BTreeSet::new());
            self.streams.insert(stream, Decoding { codec, out, kept });
            return Ok(Some(vec![FromCodec::Opened { stream }]));
        }
        let (keeps, keeps_sound) = (self.keeps, self.keeps_sound);
        let now = self.streams.get_mut(&stream).expect("it is open");
        let mut said = Vec::new();
        match message {
            ToCodec::Packet { data, .. } if (self.deadly)(&data.0) => return Err(()),
            ToCodec::Packet { time, .. } => {
                now.kept.insert(time);
                let keeps = match now.codec {
                    Codec::Aac => keeps_sound,
                    Codec::H264 => keeps,
                };
                now.gives(stream, keeps, &mut said);
                said.push(FromCodec::Taken { stream });
            }
            ToCodec::Used { .. } => now.out -= 1,
            ToCodec::Flush { .. } => {
                (now.out, now.kept) = (0, BTreeSet::new());
                let gone = |m: &ToCodec| {
                    m.stream() == stream
                        && matches!(m, ToCodec::Packet { .. } | ToCodec::Drain { .. })
                };
                // What came before it, not after.
                let mut before = at;
                self.asked.retain(|m| {
                    let gone = before > 0 && gone(m);
                    before = before.saturating_sub(1);
                    !gone
                });
                said.push(FromCodec::Flushed { stream });
            }
            ToCodec::Drain { .. } => {
                now.gives(stream, 0, &mut said);
                said.push(FromCodec::Drained { stream });
            }
            ToCodec::Open { .. } | ToCodec::Close { .. } => {
                self.streams.remove(&stream);
                self.asked.retain(|m| m.stream() != stream);
            }
        }
        Ok(Some(said))
    }
}

/// A renderer, the browser's relay and its decoders, no process or thread
/// among them.
pub(crate) struct World {
    pub(crate) client: Arc<Client>,
    asked: Arc<Mutex<Vec<ToCodec>>>,
    relay: Relay,
    decoders: BTreeMap<u32, Decoder>,
    /// How many decoders ended.
    pub(crate) ends: usize,
    never: bool,
    /// The packets that end a decoder.
    pub(crate) deadly: fn(&[u8]) -> bool,
    /// How many pictures one holds back, as for the order they are shown
    /// in.
    pub(crate) keeps: usize,
    /// How many blocks of sound one holds back.
    pub(crate) keeps_sound: usize,
}

impl World {
    pub(crate) fn new() -> World {
        let asked: Arc<Mutex<Vec<ToCodec>>> = Arc::default();
        let says = asked.clone();
        let client = Client::new(Box::new(move |message| says.lock().unwrap().push(message)));
        client.turn_on();
        World {
            client,
            asked,
            relay: Relay::new(),
            decoders: BTreeMap::new(),
            ends: 0,
            never: false,
            deadly: |data| data[0] == DEADLY,
            keeps: 0,
            keeps_sound: 0,
        }
    }

    /// Everything under way arrives, and is answered.
    pub(crate) fn settles(&mut self) {
        let now = Duration::ZERO;
        loop {
            let asked = std::mem::take(&mut *self.asked.lock().unwrap());
            let mut idle = asked.is_empty();
            for message in asked {
                let acts = self.relay.asked(now, (1, 1, "https://a.test"), message);
                self.act(acts.expect("the client keeps the rules"));
            }
            let numbers: Vec<u32> = self.decoders.keys().copied().collect();
            for number in numbers {
                let Some(decoder) = self.decoders.get_mut(&number) else {
                    continue;
                };
                match decoder.turn() {
                    Ok(None) => {}
                    Ok(Some(said)) => {
                        idle = false;
                        for message in said {
                            let acts = self.relay.said(now, number, message);
                            self.act(acts);
                        }
                    }
                    Err(()) => {
                        idle = false;
                        self.ends += 1;
                        self.decoders.remove(&number);
                        let acts = self.relay.ended(now, number);
                        self.act(acts);
                    }
                }
            }
            if idle {
                return;
            }
        }
    }

    /// Every decoder there is ends.
    pub(crate) fn loses(&mut self) {
        for number in std::mem::take(&mut self.decoders).into_keys() {
            self.ends += 1;
            let acts = self.relay.ended(Duration::ZERO, number);
            self.act(acts);
        }
    }

    fn act(&mut self, acts: Vec<Act>) {
        for act in acts {
            match act {
                Act::Start { process } => {
                    let how = if self.never {
                        Err(NoStart::Never)
                    } else {
                        let decoder = Decoder {
                            asked: VecDeque::new(),
                            streams: BTreeMap::new(),
                            deadly: self.deadly,
                            keeps: self.keeps,
                            keeps_sound: self.keeps_sound,
                        };
                        self.decoders.insert(process, decoder);
                        Ok(())
                    };
                    let acts = self.relay.started(Duration::ZERO, process, how);
                    self.act(acts);
                    if !self.never {
                        let version = CODEC_VERSION;
                        let ready = FromCodec::Ready { version };
                        let acts = self.relay.said(Duration::ZERO, process, ready);
                        self.act(acts);
                    }
                }
                Act::Send { process, message } => {
                    if let Some(decoder) = self.decoders.get_mut(&process) {
                        decoder.asked.push_back(message);
                    }
                }
                Act::Kill { process } => {
                    self.decoders.remove(&process);
                    let acts = self.relay.ended(Duration::ZERO, process);
                    self.act(acts);
                }
                Act::Tell { message, .. } => self.client.deliver(message),
                Act::Ended { last, why, .. } => self.client.ended(last, why),
            }
        }
    }

    fn video(&self) -> Video {
        self.client.video(Arc::new(|| {}))
    }
}

/// A player of `packets`: it starts again from the first when its stream
/// is lost, as from a keyframe.
struct Player {
    video: Video,
    stream: Option<Stream>,
    packets: Vec<u8>,
    sent: usize,
    shown: Vec<i64>,
}

impl Player {
    fn new(world: &World, packets: Vec<u8>) -> Player {
        Player {
            video: world.video(),
            stream: None,
            packets,
            sent: 0,
            shown: Vec::new(),
        }
    }

    /// Does what it can; whether it is at its end, or why it is not to be.
    fn plays(&mut self) -> Result<bool, Failed> {
        if let Some(why) = self.video.failed() {
            return Err(why);
        }
        if self.stream.is_none() {
            self.stream = self.video.open(Codec::H264, &[1])?;
            self.sent = 0;
        }
        let Some(stream) = &self.stream else {
            return Ok(false);
        };
        while let Some(byte) = self.packets.get(self.sent) {
            if !stream.put(self.sent as i64, self.sent == 0, &mut vec![*byte])? {
                break;
            }
            self.sent += 1;
        }
        while let Some(next) = stream.next() {
            match next {
                Next::Output(FromCodec::Picture { time, .. }) => {
                    if self.shown.last().is_none_or(|last| *last < time) {
                        self.shown.push(time);
                    }
                }
                Next::Lost => {
                    self.stream = None;
                    break;
                }
                other => panic!("{other:?}"),
            }
        }
        Ok(self.shown.len() == self.packets.len())
    }
}

/// Plays all of `players` until each is at its end or has failed.
fn play(world: &mut World, players: &mut [Player]) -> Vec<Result<(), Failed>> {
    let began = Instant::now();
    loop {
        world.settles();
        let now: Vec<Result<bool, Failed>> = players.iter_mut().map(Player::plays).collect();
        if now.iter().all(|now| *now != Ok(false)) {
            return now.into_iter().map(|now| now.map(|_| ())).collect();
        }
        assert!(began.elapsed() < Duration::from_secs(60), "{now:?}");
    }
}

#[test]
fn a_video_is_decoded_and_its_end_asked_for() {
    let mut world = World::new();
    let video = world.video();
    let stream = video.open(Codec::H264, &[1]).unwrap().expect("a stream");
    // Not before it is open.
    assert!(!stream.put(0, true, &mut vec![1]).unwrap() && stream.busy());
    world.settles();
    for time in 0..3 {
        assert!(stream.put(time, time == 0, &mut vec![1]).unwrap());
    }
    assert!(stream.drain() && !stream.drain());
    assert!(!stream.put(3, false, &mut vec![1]).unwrap());
    world.settles();
    for time in 0..3 {
        let next = stream.next();
        assert!(
            matches!(next, Some(Next::Output(FromCodec::Picture { time: t, .. })) if t == time)
        );
    }
    assert_eq!(stream.next(), Some(Next::Drained));
    assert_eq!(stream.next(), None);
    assert!(!stream.busy());
    // A seek: nothing of before it is heard.
    assert!(stream.put(3, true, &mut vec![1]).unwrap());
    stream.flush();
    stream.flush();
    world.settles();
    assert_eq!(stream.next(), None);
    assert!(stream.put(9, true, &mut vec![1]).unwrap());
    world.settles();
    assert!(matches!(
        stream.next(),
        Some(Next::Output(FromCodec::Picture { time: 9, .. }))
    ));
    drop(stream);
    drop(video);
    world.settles();
    assert_eq!(world.ends, 0);
}

#[test]
fn the_longest_packets_wait_for_their_turn_and_break_no_limit() {
    // `World` ends the test at any breach.
    let mut world = World::new();
    let videos = [world.video(), world.video()];
    let streams: Vec<Stream> = videos
        .iter()
        .map(|video| video.open(Codec::H264, &[1]).unwrap().expect("a stream"))
        .collect();
    world.settles();
    let long = || vec![1; MAX_PACKET_BYTES];
    let mut sent = [0; 2];
    let mut shown = [0; 2];
    let mut waited = 0;
    while shown != [12, 12] {
        for (at, stream) in streams.iter().enumerate() {
            while sent[at] < 12 {
                let mut data = long();
                if !stream.put(sent[at], false, &mut data).unwrap() {
                    assert_eq!(data.len(), MAX_PACKET_BYTES, "it is not taken");
                    waited += 1;
                    break;
                }
                sent[at] += 1;
            }
        }
        world.settles();
        for (at, stream) in streams.iter().enumerate() {
            while let Some(next) = stream.next() {
                assert!(matches!(next, Next::Output(_)), "{next:?}");
                shown[at] += 1;
            }
        }
    }
    assert!(waited > 0);
    // Small ones wait by their number.
    let mut small = 0;
    while streams[0].put(0, false, &mut vec![1]).unwrap() {
        small += 1;
    }
    assert_eq!(small, MAX_UNTAKEN);
    let mut longer = vec![1; MAX_PACKET_BYTES + 1];
    assert_eq!(streams[1].put(0, false, &mut longer), Err(Failed::Decode));
    assert_eq!(world.ends, 0);
}

#[test]
fn a_video_that_ends_the_decoder_twice_fails_and_the_others_play_on() {
    // The bad one in each place among three, at its first packet, in the
    // middle and at its last.
    for bad in 0..3 {
        for at in [0, 20, 39] {
            let mut world = World::new();
            let mut players: Vec<Player> = (0..3)
                .map(|player| {
                    let mut packets = vec![1; 40];
                    if player == bad {
                        packets[at] = DEADLY;
                    }
                    Player::new(&world, packets)
                })
                .collect();
            let how = play(&mut world, &mut players);
            for (player, how) in how.iter().enumerate() {
                let wanted = if player == bad {
                    Err(Failed::Decode)
                } else {
                    Ok(())
                };
                assert_eq!(*how, wanted, "{player} of {bad} at {at}");
            }
            assert_eq!(world.ends, 2, "{bad} at {at}");
        }
    }
}

#[test]
fn two_bad_videos_fail_and_a_good_one_plays() {
    let mut world = World::new();
    let mut players: Vec<Player> = [Some(3), None, Some(8)]
        .into_iter()
        .map(|bad| {
            let mut packets = vec![1; 40];
            if let Some(at) = bad {
                packets[at] = DEADLY;
            }
            Player::new(&world, packets)
        })
        .collect();
    let failed = Err(Failed::Decode);
    assert_eq!(play(&mut world, &mut players), [failed, Ok(()), failed]);
    assert!(world.ends <= 4, "{} ends", world.ends);
}

#[test]
fn a_site_that_is_refused_and_codecs_that_are_off_fail_the_videos() {
    let mut world = World::new();
    // Five that end it twice each.
    for _ in 0..MAX_ENDS / 2 {
        let mut players = [Player::new(&world, vec![DEADLY])];
        let how = play(&mut world, &mut players);
        assert_eq!(how, [Err(Failed::Decode)]);
    }
    let mut players = [Player::new(&world, vec![1; 4])];
    let how = play(&mut world, &mut players);
    assert_eq!(how, [Err(Failed::Refused)]);
    // For some minutes: the page may still ask.
    assert!(world.client.on());
    let mut world = World::new();
    world.never = true;
    let mut players = [Player::new(&world, vec![1; 4])];
    let how = play(&mut world, &mut players);
    assert_eq!(how, [Err(Failed::Refused)]);
    assert!(!world.client.on());
    let next = world.video().open(Codec::Aac, &[1]);
    assert!(matches!(next, Err(Failed::Refused)));
}

#[test]
fn one_on_trial_that_rests_or_goes_keeps_the_others_waiting_no_longer() {
    for goes in [false, true] {
        let mut world = World::new();
        let (first, second) = (world.video(), world.video());
        let open = |video: &Video| video.open(Codec::H264, &[1]).unwrap();
        let streams = [open(&first).unwrap(), open(&second).unwrap()];
        world.settles();
        // Both have a packet out as the process ends.
        assert!(streams[0].put(5, true, &mut vec![DEADLY]).unwrap());
        assert!(streams[1].put(5, true, &mut vec![1]).unwrap());
        world.settles();
        assert_eq!(world.ends, 1);
        assert_eq!(
            streams.each_ref().map(Stream::next),
            [Some(Next::Lost), Some(Next::Lost)]
        );
        // The first is tried, and now asks for nothing: it was paused.
        let alone = open(&first).expect("its turn");
        assert!(open(&second).is_none());
        world.settles();
        if goes {
            drop((alone, first));
        } else {
            std::thread::sleep(Duration::from_millis(1_100));
        }
        assert!(open(&second).is_some());
    }
}

#[test]
fn a_decoder_that_breaks_a_rule_unseen_fails_the_videos_and_not_the_page() {
    // As if the browser had let it through.
    let world = World::new();
    let video = world.video();
    let _stream = video.open(Codec::H264, &[1]).unwrap().expect("a stream");
    let version = CODEC_VERSION;
    world.client.deliver(FromCodec::Ready { version });
    world.client.deliver(picture(1, 0));
    assert_eq!(video.failed(), Some(Failed::Refused));
    assert!(!world.client.on());
}
