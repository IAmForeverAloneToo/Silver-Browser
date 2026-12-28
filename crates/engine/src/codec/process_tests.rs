//! The decoder process's loop over a decoder of the test's own.

use std::collections::VecDeque;
use std::io::{Cursor, Read};
use std::sync::mpsc;
use std::time::Duration;

use super::process::{Decoder, Failed, Output, System, run};
use super::streams::{MAX_PICTURES, Streams, Verdict};
use super::wire::{Codec, FromCodec, Matrix, ToCodec};
use crate::ipc::{Bytes, frame, read_message};

/// Gives a picture for each packet, two behind, as one that reorders
/// does. A packet's first byte may ask for something else.
#[derive(Default)]
struct Fake {
    held: VecDeque<i64>,
    ended: bool,
    odd: bool,
}

const FAILS: u8 = 1;
const ODD: u8 = 2;

impl Decoder for Fake {
    fn put(&mut self, time: i64, _key: bool, data: &[u8]) -> Result<bool, Failed> {
        match data[0] {
            FAILS => return Err(Failed),
            ODD => self.odd = true,
            _ => {}
        }
        self.held.push_back(time);
        Ok(true)
    }

    fn take(&mut self) -> Result<Option<Output>, Failed> {
        if self.held.len() <= 2 && !self.ended {
            return Ok(None);
        }
        let side = if self.odd { 16 } else { 48 };
        Ok(self.held.pop_front().map(|time| Output::Picture {
            time,
            width: side,
            height: side,
            matrix: Matrix::Bt709,
            full_range: false,
            data: vec![0; (side * side * 3 / 2) as usize],
        }))
    }

    fn end(&mut self) -> Result<(), Failed> {
        self.ended = true;
        Ok(())
    }

    fn flush(&mut self) -> Result<(), Failed> {
        *self = Fake::default();
        Ok(())
    }
}

struct Fakes;

impl System for Fakes {
    type Decoder = Fake;
    fn open(&mut self, _codec: Codec, setup: &[u8]) -> Result<Fake, Failed> {
        if setup[0] == FAILS {
            Err(Failed)
        } else {
            Ok(Fake::default())
        }
    }
}

/// The loop on a thread, its messages written and read by the test, both
/// held to the rules.
struct Process {
    to: Option<std::io::PipeWriter>,
    said: mpsc::Receiver<FromCodec>,
    rules: Streams,
    ran: Option<std::thread::JoinHandle<Result<(), String>>>,
}

impl Process {
    fn start() -> Process {
        let (input, to) = std::io::pipe().expect("a pipe");
        let (mut from, output) = std::io::pipe().expect("a pipe");
        let ran = std::thread::spawn(move || run(Fakes, input, output));
        let (sender, said) = mpsc::channel();
        std::thread::spawn(move || {
            while let Ok(Some(message)) = read_message::<FromCodec>(&mut from) {
                if sender.send(message).is_err() {
                    break;
                }
            }
        });
        let mut process = Process {
            to: Some(to),
            said,
            rules: Streams::new(),
            ran: Some(ran),
        };
        assert!(matches!(process.hears(), FromCodec::Ready { .. }));
        process
    }

    fn says(&mut self, message: &ToCodec) {
        assert_eq!(self.rules.sent(message), Ok(Verdict::Good), "{message:?}");
        self.raw(message);
    }

    fn raw(&mut self, message: &ToCodec) {
        use std::io::Write;
        let frame = frame(message).expect("a frame");
        let to = self.to.as_mut().expect("an open pipe");
        to.write_all(&frame).expect("written");
    }

    fn hears(&mut self) -> FromCodec {
        let message = self
            .said
            .recv_timeout(Duration::from_secs(10))
            .expect("a message");
        self.rules.received(&message).expect("in its place");
        message
    }

    /// Nothing more comes for a moment.
    fn rests(&self) {
        let more = self.said.recv_timeout(Duration::from_millis(50));
        assert!(more.is_err(), "{more:?}");
    }

    fn opened(&mut self, stream: u32) {
        self.says(&ToCodec::Open {
            stream,
            codec: Codec::H264,
            setup: Bytes(vec![0]),
        });
        assert_eq!(self.hears(), FromCodec::Opened { stream });
    }

    fn feeds(&mut self, stream: u32, time: i64, first: u8) {
        self.says(&ToCodec::Packet {
            stream,
            time,
            key: false,
            data: Bytes(vec![first]),
        });
    }

    /// The browser goes: how the loop ended.
    fn ends(mut self) -> Result<(), String> {
        self.to = None;
        self.ran.take().expect("a thread").join().expect("no panic")
    }
}

/// The time of a picture.
fn time(message: &FromCodec) -> Option<i64> {
    match message {
        FromCodec::Picture { time, .. } => Some(*time),
        _ => None,
    }
}

#[test]
fn packets_become_pictures_and_the_end_gives_the_last_ones() {
    let mut process = Process::start();
    process.opened(1);
    for at in 0..4 {
        process.feeds(1, at, 0);
    }
    process.says(&ToCodec::Drain { stream: 1 });
    let mut times = Vec::new();
    let mut taken = 0;
    loop {
        match process.hears() {
            FromCodec::Taken { .. } => taken += 1,
            FromCodec::Drained { stream: 1 } => break,
            message => times.extend(time(&message)),
        }
    }
    assert_eq!((taken, times), (4, vec![0, 1, 2, 3]));
    process.rests();
    assert_eq!(process.ends(), Ok(()));
}

#[test]
fn a_stream_with_its_pictures_out_rests_until_one_is_used() {
    let mut process = Process::start();
    process.opened(1);
    let packets = MAX_PICTURES as i64 + 5;
    for at in 0..packets {
        process.feeds(1, at, 0);
    }
    let mut pictures = 0;
    while pictures < MAX_PICTURES {
        pictures += usize::from(time(&process.hears()).is_some());
    }
    process.rests();
    process.says(&ToCodec::Used { stream: 1 });
    // The packet waited for and its picture, or only the picture.
    while time(&process.hears()) != Some(MAX_PICTURES as i64) {}
    process.rests();
    // One that rests so and is flushed says no more of what was before.
    process.says(&ToCodec::Flush { stream: 1 });
    assert_eq!(process.hears(), FromCodec::Flushed { stream: 1 });
    process.rests();
    process.feeds(1, 100, 0);
    assert_eq!(process.hears(), FromCodec::Taken { stream: 1 });
    assert_eq!(process.ends(), Ok(()));
}

#[test]
fn a_packet_is_taken_once_all_it_gives_is_out() {
    let mut process = Process::start();
    process.opened(1);
    for at in 0..2 {
        process.feeds(1, at, 0);
        assert_eq!(process.hears(), FromCodec::Taken { stream: 1 });
    }
    process.feeds(1, 2, 0);
    assert_eq!(time(&process.hears()), Some(0));
    assert!(process.rules.owed(), "a picture came, more may");
    assert_eq!(process.hears(), FromCodec::Taken { stream: 1 });
    process.rests();
    assert_eq!(process.ends(), Ok(()));
}

#[test]
fn a_flush_forgets_what_was_before_it() {
    let mut process = Process::start();
    process.opened(1);
    for at in 0..2 {
        process.feeds(1, at, 0);
    }
    process.says(&ToCodec::Flush { stream: 1 });
    while process.hears() != (FromCodec::Flushed { stream: 1 }) {}
    process.feeds(1, 100, 0);
    process.says(&ToCodec::Drain { stream: 1 });
    let mut times = Vec::new();
    loop {
        match process.hears() {
            FromCodec::Drained { .. } => break,
            message => times.extend(time(&message)),
        }
    }
    assert_eq!(times, [100]);
    assert_eq!(process.ends(), Ok(()));
}

#[test]
fn a_stream_that_fails_leaves_the_others() {
    let mut process = Process::start();
    process.says(&ToCodec::Open {
        stream: 1,
        codec: Codec::H264,
        setup: Bytes(vec![FAILS]),
    });
    assert_eq!(process.hears(), FromCodec::Failed { stream: 1 });
    for (stream, first) in [(2, FAILS), (3, ODD)] {
        process.opened(stream);
        for at in 0..3 {
            process.feeds(stream, at, first);
        }
        while process.hears() != (FromCodec::Failed { stream }) {}
    }
    process.opened(4);
    process.feeds(4, 7, 0);
    process.says(&ToCodec::Drain { stream: 4 });
    while time(&process.hears()) != Some(7) {}
    assert_eq!(process.ends(), Ok(()));
}

#[test]
fn a_message_out_of_place_ends_the_process() {
    let mut process = Process::start();
    process.raw(&ToCodec::Used { stream: 9 });
    let ended = process.ends();
    assert!(ended.is_err_and(|why| why.contains("never opened")));
    // And bytes that are no message at all, as the browser's going.
    let mut nothing = Vec::new();
    Cursor::new(vec![0xFF; 64])
        .read_to_end(&mut nothing)
        .expect("read");
    let (from, output) = std::io::pipe().expect("a pipe");
    assert_eq!(run(Fakes, Cursor::new(nothing), output), Ok(()));
    drop(from);
}
