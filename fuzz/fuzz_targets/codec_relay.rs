//! The browser's relay to the decoder processes (docs/design/video.md,
//! "The relay"), whole but for its threads. Renderers that keep the
//! rules, by the client they have, and ones that send anything; decoder
//! processes that keep them and ones that say anything; starts that fail,
//! ends and looks, in any order, the messages crossing. However it goes:
//! no more processes than there may be, in all and for a tab; nothing a
//! process says reaches another's renderer; no process hears what breaks
//! a rule; a renderer that keeps the rules is never ended for one, nor
//! told what breaks one; and once all are gone, nothing is left.

#![no_main]
#![forbid(unsafe_code)]

use std::collections::{BTreeMap, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use engine::codec::client::{Client, Stream, Video};
use engine::codec::relay::{Act, MAX_DECODERS, MAX_ENDED, MAX_TAB_DECODERS, NoStart, Relay, Seen};
use engine::codec::streams::{Streams, Verdict};
use engine::codec::wire::{CODEC_VERSION, Codec, CodecEnd, FromCodec, Matrix, ToCodec};
use engine::ipc::Bytes;
use libfuzzer_sys::fuzz_target;

/// What the relay tells a renderer.
enum Told {
    Said(FromCodec),
    Ended(u32, CodecEnd),
}

/// The page of a renderer that keeps the rules.
struct Page {
    client: Arc<Client>,
    asks: Arc<Mutex<Vec<ToCodec>>>,
    videos: Vec<(Video, Vec<Stream>)>,
    told: VecDeque<Told>,
    /// Whether it was told that the codecs are off.
    off: bool,
}

struct Renderer {
    place: u8,
    /// None for one that sends anything.
    page: Option<Page>,
}

struct Process {
    tab: u64,
    started: bool,
    killed: bool,
    /// As it sees them; none once it broke one.
    rules: Option<Streams>,
    hears: VecDeque<ToCodec>,
    says: VecDeque<FromCodec>,
}

#[derive(Default)]
struct World {
    relay: Relay,
    now: Duration,
    renderers: BTreeMap<u32, Renderer>,
    processes: BTreeMap<u32, Process>,
    number: u32,
}

const SITES: [&str; 2] = ["https://a.test", "https://b.test"];

/// The tab and the site of the renderer in `place`.
fn of(place: u8) -> (u64, &'static str) {
    (u64::from(place % 3), SITES[usize::from(place / 3 % 2)])
}

impl World {
    fn arrives(&mut self, place: u8, keeps: bool) {
        self.number += 1;
        let page = keeps.then(|| {
            let asks: Arc<Mutex<Vec<ToCodec>>> = Arc::default();
            let says = asks.clone();
            let say = move |message| says.lock().expect("no panic").push(message);
            let client = Client::new(Box::new(say));
            client.turn_on();
            Page {
                client,
                asks,
                videos: Vec::new(),
                told: VecDeque::new(),
                off: false,
            }
        });
        self.renderers.insert(self.number, Renderer { place, page });
    }

    fn goes(&mut self, number: u32) {
        self.renderers.remove(&number);
        let acts = self.relay.gone(self.now, number);
        self.act(None, acts);
    }

    /// Does what the relay asks, as it handles what `from` said, if a
    /// process did.
    fn act(&mut self, from: Option<u32>, acts: Vec<Act>) {
        for act in acts {
            match act {
                Act::Start { process } => {
                    let renderer = self.relay.renderer_of(process).expect("someone's");
                    let (tab, _) = of(self.renderers[&renderer].place);
                    let new = Process {
                        tab,
                        started: false,
                        killed: false,
                        rules: Some(Streams::new()),
                        hears: VecDeque::new(),
                        says: VecDeque::new(),
                    };
                    assert!(self.processes.insert(process, new).is_none());
                }
                Act::Send { process, message } => {
                    let process = self.processes.get_mut(&process).expect("one that is");
                    assert!(process.started && !process.killed);
                    process.hears.push_back(message);
                }
                Act::Kill { process } => {
                    let process = self.processes.get_mut(&process).expect("one that is");
                    assert!(process.started && !process.killed, "killed once");
                    process.killed = true;
                }
                Act::Tell { renderer, message } => {
                    assert_eq!(Some(renderer), from, "its own renderer's");
                    self.tells(renderer, Told::Said(message));
                }
                Act::Ended {
                    renderer,
                    last,
                    why,
                } => self.tells(renderer, Told::Ended(last, why)),
            }
        }
        assert_eq!(self.relay.processes(), self.processes.len());
        assert!(self.processes.len() <= MAX_DECODERS);
        for tab in 0..3 {
            let of_tab = self.processes.values().filter(|p| p.tab == tab).count();
            assert!(of_tab <= MAX_TAB_DECODERS);
        }
        let (sites, tabs) = self.relay.kept();
        assert!(sites <= MAX_ENDED && tabs <= MAX_ENDED);
    }

    fn tells(&mut self, renderer: u32, told: Told) {
        let renderer = self.renderers.get_mut(&renderer).expect("one that is");
        if let Some(page) = &mut renderer.page {
            page.told.push_back(told);
        }
    }

    /// Renderer `number` asks `message`; ended for one that breaks a rule.
    fn asks(&mut self, number: u32, message: ToCodec) {
        let Some(renderer) = self.renderers.get(&number) else {
            return;
        };
        let (tab, site) = of(renderer.place);
        let keeps = renderer.page.is_some();
        match self.relay.asked(self.now, (number, tab, site), message) {
            Ok(acts) => self.act(None, acts),
            Err(breach) => {
                assert!(!keeps, "{breach}");
                self.goes(number);
            }
        }
    }

    fn page(&mut self, number: u32, act: u8, which: u8) {
        let page = self
            .renderers
            .get_mut(&number)
            .and_then(|r| r.page.as_mut());
        let Some(page) = page else {
            return self.asks(number, anything_asked(act, which));
        };
        let at = usize::from(which & 7) % page.videos.len().max(1);
        let room = page.videos.len() < 4;
        let video = page.videos.get_mut(at);
        match (act, video) {
            (0, _) if room => {
                let video = page.client.video(Arc::new(|| {}));
                page.videos.push((video, Vec::new()));
            }
            (1, Some((video, streams))) if streams.len() < 3 => {
                let codec = [Codec::H264, Codec::Aac][usize::from(which >> 7)];
                streams.extend(video.open(codec, &[1]).ok().flatten());
            }
            (2, Some((_, streams))) => {
                for stream in streams {
                    let _ = stream.put(i64::from(which), true, &mut vec![0]);
                }
            }
            (3, Some((_, streams))) => {
                streams.retain(|stream| {
                    !matches!(
                        stream.next(),
                        Some(
                            engine::codec::client::Next::Lost | engine::codec::client::Next::Failed
                        )
                    )
                });
            }
            (4, Some((_, streams))) => streams.iter().for_each(Stream::flush),
            (5, Some((_, streams))) => streams.iter().for_each(|stream| {
                stream.drain();
            }),
            (6, Some(_)) => drop(page.videos.swap_remove(at)),
            // It hears the oldest it was told.
            _ => match page.told.pop_front() {
                Some(Told::Said(message)) => page.client.deliver(message),
                Some(Told::Ended(last, why)) => {
                    page.off |= why == CodecEnd::Off;
                    page.client.ended(last, why);
                }
                None => {}
            },
        }
        assert_eq!(page.client.on(), !page.off, "it was told what broke a rule");
        let asked = std::mem::take(&mut *page.asks.lock().expect("no panic"));
        for message in asked {
            self.asks(number, message);
        }
    }

    fn process(&mut self, number: u32, act: u8, which: u8) {
        let Some(process) = self.processes.get_mut(&number) else {
            return;
        };
        if !process.started {
            let how = match act {
                0 => Err(NoStart::Busy),
                1 if which == 0xFF => Err(NoStart::Never),
                _ => Ok(()),
            };
            match how {
                Ok(()) => process.started = true,
                Err(_) => drop(self.processes.remove(&number)),
            }
            let acts = self.relay.started(self.now, number, how);
            return self.act(None, acts);
        }
        match act {
            // It ends, by itself or killed.
            0 => {
                self.processes.remove(&number);
                let acts = self.relay.ended(self.now, number);
                self.act(None, acts);
            }
            1 | 2 => {
                if let Some(message) = process.hears.pop_front()
                    && let Some(rules) = &mut process.rules
                {
                    let heard = rules.sent(&message);
                    assert!(heard.is_ok(), "{heard:?}: {message:?}");
                }
            }
            // It says something: what it may, or anything.
            3..=5 => {
                let message = anything_said(which);
                match &mut process.rules {
                    Some(rules) if act < 5 => {
                        if rules.received(&message) != Ok(Verdict::Good) {
                            return;
                        }
                    }
                    _ => process.rules = None,
                }
                process.says.push_back(message);
            }
            _ => {
                if let Some(message) = process.says.pop_front() {
                    let whose = self.relay.renderer_of(number);
                    let acts = self.relay.said(self.now, number, message);
                    self.act(whose, acts);
                }
            }
        }
    }

    fn looks(&mut self, which: u8) {
        let awake = Duration::from_millis(u64::from(which & 63) * 100);
        self.now += awake;
        let now = self.now;
        let acts = self
            .relay
            .look(now, (which & 64 == 0).then_some(awake), |process| Seen {
                cpu: (which & 128 == 0).then_some(now * (process % 2)),
                held: process % 3 == 0,
            });
        self.act(None, acts);
    }
}

fn anything_asked(act: u8, which: u8) -> ToCodec {
    let stream = u32::from(which & 15);
    match act {
        0 | 1 => ToCodec::Open {
            stream,
            codec: [Codec::H264, Codec::Aac][usize::from(which >> 7)],
            setup: Bytes(vec![1; usize::from(which >> 4 & 7 != 7)]),
        },
        2 => ToCodec::Packet {
            stream,
            time: 0,
            key: true,
            data: Bytes(vec![0; usize::from(which >> 4 != 15)]),
        },
        3 => ToCodec::Used { stream },
        4 => ToCodec::Flush { stream },
        5 => ToCodec::Drain { stream },
        _ => ToCodec::Close { stream },
    }
}

fn anything_said(which: u8) -> FromCodec {
    let stream = u32::from(which >> 3);
    match which & 7 {
        0 => FromCodec::Ready {
            version: CODEC_VERSION + stream / 31,
        },
        1 => FromCodec::Opened { stream },
        2 => FromCodec::Taken { stream },
        3 => FromCodec::Picture {
            stream,
            time: 0,
            width: 48,
            height: 48,
            matrix: Matrix::Bt709,
            full_range: false,
            data: Bytes(vec![0; 48 * 48 * 3 / 2]),
        },
        4 => FromCodec::Sound {
            stream,
            time: 0,
            rate: 48_000,
            channels: 1,
            data: Bytes(vec![0; 4]),
        },
        5 => FromCodec::Flushed { stream },
        6 => FromCodec::Drained { stream },
        _ => FromCodec::Failed { stream },
    }
}

fuzz_target!(|data: &[u8]| {
    let mut world = World::default();
    for step in data.chunks_exact(3) {
        let [what, whose, which] = *step else {
            continue;
        };
        let pick = |count: usize| usize::from(whose) % count.max(1);
        let act = what >> 4 & 7;
        match what & 15 {
            0 if world.renderers.len() < 12 => world.arrives(which, whose & 1 == 0),
            1 => {
                let number = world.renderers.keys().nth(pick(world.renderers.len()));
                if let Some(number) = number.copied() {
                    world.goes(number);
                }
            }
            2 => world.looks(which),
            3..=8 => {
                let number = world.renderers.keys().nth(pick(world.renderers.len()));
                if let Some(number) = number.copied() {
                    world.page(number, act, which);
                }
            }
            _ => {
                let number = world.processes.keys().nth(pick(world.processes.len()));
                if let Some(number) = number.copied() {
                    world.process(number, act, which);
                }
            }
        }
    }
    // All go.
    let renderers: Vec<u32> = world.renderers.keys().copied().collect();
    for number in renderers {
        world.goes(number);
    }
    while let Some((number, process)) = world.processes.first_key_value() {
        assert!(process.killed || !process.started, "one is left to run");
        // One that starts first is killed next.
        let number = *number;
        world.process(number, if process.started { 0 } else { 2 }, 0);
    }
    assert!(world.relay.quiet());
});
