//! The messages with the decoder process (docs/design/video.md), and the
//! rules both its neighbours hold them to. By the first byte, either any
//! bytes as messages of either side's: nothing panics, an encoding
//! decodes to the same, and no more streams are open than may be. Or a
//! renderer, a browser and a decoder that keep the rules, their messages
//! crossing in any order: none is ever told it broke one, and the
//! renderer hears nothing of before a seek once it asked for one.

#![no_main]
#![forbid(unsafe_code)]

use std::collections::{BTreeMap, VecDeque};
use std::io::Cursor;

use engine::codec::streams::{
    MAX_PACKET_BYTES, MAX_PICTURES, MAX_SOUNDS, MAX_STREAMS, MAX_UNTAKEN_BYTES, Streams, Verdict,
    samples,
};
use engine::codec::wire::{CODEC_VERSION, Codec, FromCodec, Matrix, ToCodec};
use engine::ipc::{Bytes, Wire, decode_all, encode, read_message};
use libfuzzer_sys::fuzz_target;

fn stable<M: Wire>(message: &M) {
    let once = encode(message);
    let again = decode_all::<M>(&once).expect("an encoding decodes");
    assert_eq!(encode(&again), once);
}

/// Both sides' messages in turn, as bytes, into one checker.
fn hostile(data: &[u8]) {
    let mut streams = Streams::new();
    let (sent, received) = data.split_at(data.len() / 2);
    let (mut sent, mut received) = (Cursor::new(sent), Cursor::new(received));
    loop {
        let to = read_message::<ToCodec>(&mut sent).ok().flatten();
        let from = read_message::<FromCodec>(&mut received).ok().flatten();
        if to.is_none() && from.is_none() {
            break;
        }
        if let Some(message) = to {
            stable(&message);
            let _ = streams.sent(&message);
        }
        if let Some(message) = from {
            stable(&message);
            let good = streams.received(&message) == Ok(Verdict::Good);
            if let (FromCodec::Sound { data, .. }, true) = (&message, good) {
                assert!(samples(&data.0).iter().all(|s| s.is_finite()));
            }
        }
        assert!(streams.len() <= MAX_STREAMS);
        assert!(streams.untaken_bytes() <= MAX_UNTAKEN_BYTES);
        let _ = streams.owed();
    }
}

/// A stream as the decoder has it.
struct Decoding {
    codec: Codec,
    opened: bool,
    packets: usize,
    out: usize,
    draining: bool,
}

/// What the renderer holds of a stream's.
#[derive(Default)]
struct Held {
    out: usize,
    flushing: bool,
    draining: bool,
}

#[derive(Default)]
struct Three {
    /// The renderer's rules and the browser's.
    renderer: Streams,
    browser: Streams,
    held: BTreeMap<u32, Held>,
    decoding: BTreeMap<u32, Decoding>,
    next: u32,
    ready: bool,
    to_browser: VecDeque<ToCodec>,
    to_decoder: VecDeque<ToCodec>,
    from_decoder: VecDeque<FromCodec>,
    to_renderer: VecDeque<FromCodec>,
}

impl Three {
    fn renderer(&mut self, act: u8, which: u8) {
        if act == 0 {
            if self.held.len() >= MAX_STREAMS {
                return;
            }
            let codec = if which & 1 == 0 {
                Codec::H264
            } else {
                Codec::Aac
            };
            // A number may be skipped.
            self.next += 1 + u32::from(which >> 6);
            self.held.insert(self.next, Held::default());
            let setup = Bytes(vec![1]);
            return self.send(ToCodec::Open {
                stream: self.next,
                codec,
                setup,
            });
        }
        let Some((&stream, held)) = pick(&mut self.held, which) else {
            return;
        };
        let message = match act {
            // Some long, so that they come to the limit of bytes.
            1 => {
                let bytes = [1, MAX_PACKET_BYTES][usize::from(which >> 7)];
                if !self.renderer.takes_packet(stream, bytes) {
                    return;
                }
                ToCodec::Packet {
                    stream,
                    time: 0,
                    key: true,
                    data: Bytes(vec![0; bytes]),
                }
            }
            2 if held.out > 0 && !held.flushing => {
                held.out -= 1;
                ToCodec::Used { stream }
            }
            3 if !held.flushing => {
                held.flushing = true;
                ToCodec::Flush { stream }
            }
            4 if self.renderer.takes_end(stream) => {
                held.draining = true;
                ToCodec::Drain { stream }
            }
            5 => {
                self.held.remove(&stream);
                ToCodec::Close { stream }
            }
            _ => return,
        };
        self.send(message);
    }

    fn send(&mut self, message: ToCodec) {
        assert_eq!(self.renderer.sent(&message), Ok(Verdict::Good));
        self.to_browser.push_back(message);
    }

    fn decoder(&mut self, act: u8, which: u8) {
        if !self.ready {
            self.ready = true;
            let version = CODEC_VERSION;
            return self.from_decoder.push_back(FromCodec::Ready { version });
        }
        let Some((&stream, now)) = pick(&mut self.decoding, which) else {
            return;
        };
        let ahead = match now.codec {
            Codec::H264 => MAX_PICTURES,
            Codec::Aac => MAX_SOUNDS,
        };
        let message = match act {
            0 if !now.opened => {
                now.opened = true;
                FromCodec::Opened { stream }
            }
            1 if now.opened && now.packets > 0 => {
                now.packets -= 1;
                FromCodec::Taken { stream }
            }
            2 if now.opened && now.out < ahead => {
                now.out += 1;
                output(stream, now.codec)
            }
            3 if now.opened && now.draining && now.packets == 0 => {
                now.draining = false;
                FromCodec::Drained { stream }
            }
            4 => {
                self.decoding.remove(&stream);
                FromCodec::Failed { stream }
            }
            _ => return,
        };
        self.from_decoder.push_back(message);
    }

    /// The oldest message on one of the four ways arrives.
    fn arrive(&mut self, way: u8) {
        match way {
            0 => {
                if let Some(message) = self.to_browser.pop_front()
                    && self.browser.sent(&message).expect("the renderer's right") == Verdict::Good
                {
                    self.to_decoder.push_back(message);
                }
            }
            // It reads nothing before it has said that it is ready.
            1 => {
                if self.ready
                    && let Some(message) = self.to_decoder.pop_front()
                {
                    self.decode(message);
                }
            }
            2 => {
                if let Some(message) = self.from_decoder.pop_front()
                    && self
                        .browser
                        .received(&message)
                        .expect("the decoder's right")
                        == Verdict::Good
                {
                    self.to_renderer.push_back(message);
                }
            }
            _ => {
                if let Some(message) = self.to_renderer.pop_front()
                    && self
                        .renderer
                        .received(&message)
                        .expect("the browser's right")
                        == Verdict::Good
                {
                    self.hear(&message);
                }
            }
        }
    }

    fn decode(&mut self, message: ToCodec) {
        let stream = message.stream();
        if let ToCodec::Open { codec, .. } = message {
            self.decoding.insert(
                stream,
                Decoding {
                    codec,
                    opened: false,
                    packets: 0,
                    out: 0,
                    draining: false,
                },
            );
            return;
        }
        // Gone: it failed.
        let Some(now) = self.decoding.get_mut(&stream) else {
            return;
        };
        match message {
            ToCodec::Open { .. } => {}
            ToCodec::Packet { .. } => now.packets += 1,
            ToCodec::Used { .. } => now.out -= 1,
            ToCodec::Drain { .. } => now.draining = true,
            ToCodec::Flush { .. } => {
                (now.packets, now.out, now.draining) = (0, 0, false);
                // It is opened by then: a decoder answers in turn.
                if !now.opened {
                    now.opened = true;
                    self.from_decoder.push_back(FromCodec::Opened { stream });
                }
                self.from_decoder.push_back(FromCodec::Flushed { stream });
            }
            ToCodec::Close { .. } => {
                self.decoding.remove(&stream);
            }
        }
    }

    fn hear(&mut self, message: &FromCodec) {
        match message {
            FromCodec::Picture { stream, .. } | FromCodec::Sound { stream, .. } => {
                let held = self.held.get_mut(stream).expect("a stream it has");
                assert!(!held.flushing, "a picture of before the seek");
                held.out += 1;
            }
            FromCodec::Flushed { stream } => {
                let held = self.held.insert(*stream, Held::default());
                assert!(
                    held.is_some_and(|held| held.flushing),
                    "a flush it asked for"
                );
            }
            FromCodec::Drained { stream } => {
                let held = self.held.get_mut(stream).expect("a stream it has");
                assert!(held.draining && !held.flushing, "an end it asked for");
                held.draining = false;
            }
            FromCodec::Failed { stream } => {
                self.held.remove(stream);
            }
            _ => {}
        }
    }
}

fn pick<T>(map: &mut BTreeMap<u32, T>, which: u8) -> Option<(&u32, &mut T)> {
    let at = usize::from(which) % map.len().max(1);
    map.iter_mut().nth(at)
}

fn output(stream: u32, codec: Codec) -> FromCodec {
    match codec {
        Codec::H264 => FromCodec::Picture {
            stream,
            time: 0,
            width: 48,
            height: 48,
            matrix: Matrix::Bt709,
            full_range: false,
            data: Bytes(vec![0; 48 * 48 * 3 / 2]),
        },
        Codec::Aac => FromCodec::Sound {
            stream,
            time: 0,
            rate: 48_000,
            channels: 1,
            data: Bytes(vec![0; 4]),
        },
    }
}

fn honest(data: &[u8]) {
    let mut three = Three::default();
    for step in data.chunks_exact(2) {
        match step[0] % 16 {
            act @ 0..=5 => three.renderer(act, step[1]),
            act @ 6..=10 => three.decoder(act - 6, step[1]),
            way => three.arrive((way - 11).min(3)),
        }
    }
    // Everything still under way arrives.
    if !three.ready {
        three.decoder(0, 0);
    }
    while !(three.to_browser.is_empty()
        && three.to_decoder.is_empty()
        && three.from_decoder.is_empty()
        && three.to_renderer.is_empty())
    {
        (0..4).for_each(|way| three.arrive(way));
    }
    assert_eq!(three.renderer.len(), three.held.len());
    assert_eq!(three.browser.len(), three.renderer.len());
}

fuzz_target!(|data: &[u8]| {
    match data.split_first() {
        Some((0, rest)) => hostile(rest),
        Some((_, rest)) => honest(rest),
        None => {}
    }
});
