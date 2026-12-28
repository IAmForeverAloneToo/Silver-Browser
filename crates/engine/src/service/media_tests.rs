//! The relay to the decoder processes, over decoders run as threads.

use std::io::{BufReader, Write};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::thread;
use std::time::{Duration, Instant};

use super::media::{MOST_WAITING, MediaRelay, MediaWatch, TabMedia};
use super::network::{Grants, Lock};
use super::process::{Launched, Launcher, RendererProcess, Serve};
use crate::codec::wire::{CODEC_VERSION, Codec, CodecEnd, FromCodec, Matrix, ToCodec};
use crate::ipc::{self, Bytes, PipeReader, PipeWriter, Sender, ToBrowser, ToRenderer};

const LONG: Duration = Duration::from_secs(30);

/// Waits until `done`, or fails.
fn until(what: &str, done: impl Fn() -> bool) {
    let began = Instant::now();
    while !done() {
        assert!(began.elapsed() < LONG, "{what}");
        thread::sleep(Duration::from_millis(1));
    }
}

/// How many decoders live.
type Living = Arc<AtomicUsize>;

struct Decoder([ipc::PipeBreaker; 2], Option<Living>);

impl RendererProcess for Decoder {
    fn kill(&mut self) {
        self.0.iter().for_each(ipc::PipeBreaker::break_pipe);
        if let Some(living) = self.1.take() {
            living.fetch_sub(1, Ordering::SeqCst);
        }
    }
    fn id(&self) -> u32 {
        0
    }
    fn exit_code(&mut self) -> Option<i64> {
        None
    }
}

/// Starts decoders whose body is `body`; the first starts fail as
/// `fails` says, the last first, and each waits while `held`.
struct Decoders {
    body: fn(PipeReader, PipeWriter),
    fails: Mutex<Vec<std::io::ErrorKind>>,
    held: AtomicBool,
    asked: AtomicUsize,
    living: Living,
}

impl Launcher for Decoders {
    fn launch(&self, _: u32) -> std::io::Result<Launched> {
        Err(std::io::ErrorKind::Unsupported.into())
    }

    fn launch_codec(&self) -> std::io::Result<Launched> {
        self.asked.fetch_add(1, Ordering::SeqCst);
        until("the start is let go", || !self.held.load(Ordering::SeqCst));
        if let Some(kind) = self.fails.lock().unwrap().pop() {
            return Err(kind.into());
        }
        let ((from, to), (input, output)) = ipc::duplex();
        let breakers = [to.breaker(), output.breaker()];
        let body = self.body;
        thread::spawn(move || body(input, output));
        self.living.fetch_add(1, Ordering::SeqCst);
        Ok(Launched {
            from_renderer: Box::new(from),
            to_renderer: Box::new(to),
            log: None,
            process: Box::new(Decoder(breakers, Some(self.living.clone()))),
        })
    }
}

/// How large a picture [`decodes`] gives for a packet of 1.
const LARGE: u32 = 1_024;
const LARGE_BYTES: usize = (LARGE * LARGE) as usize * 3 / 2;

/// A decoder: a picture for a packet, by the packet's first byte: 0 a
/// small one, 1 a large one, 2 none and no answer ever again, 3 its end,
/// 4 what is no message.
fn decodes(input: PipeReader, output: PipeWriter) {
    let mut input = BufReader::new(input);
    let mut output = output;
    let version = CODEC_VERSION;
    let mut said = vec![FromCodec::Ready { version }];
    loop {
        for message in said.drain(..) {
            let frame = ipc::frame(&message).expect("short");
            if output.write_all(&frame).is_err() {
                return;
            }
        }
        let Ok(Some(message)) = ipc::read_message::<ToCodec>(&mut input) else {
            return;
        };
        match message {
            ToCodec::Open { stream, .. } => said.push(FromCodec::Opened { stream }),
            ToCodec::Packet {
                stream, time, data, ..
            } => {
                let side = match data.0[0] {
                    0 => 48,
                    1 => LARGE,
                    2 => {
                        while let Ok(Some(_)) = ipc::read_message::<ToCodec>(&mut input) {}
                        return;
                    }
                    3 => return,
                    _ => {
                        let _ = output.write_all(&[0xFF; 64]);
                        continue;
                    }
                };
                said.push(FromCodec::Taken { stream });
                said.push(FromCodec::Picture {
                    stream,
                    time,
                    width: side,
                    height: side,
                    matrix: Matrix::Bt709,
                    full_range: false,
                    data: Bytes(vec![0; (side * side) as usize * 3 / 2]),
                });
            }
            _ => {}
        }
    }
}

/// The relay over decoders of `body`, its looks at `clock`, in
/// milliseconds.
struct World {
    decoders: Arc<Decoders>,
    relay: Arc<MediaRelay>,
    clock: Arc<AtomicU64>,
}

fn world(fails: Vec<std::io::ErrorKind>) -> World {
    let decoders = Arc::new(Decoders {
        body: decodes,
        fails: Mutex::new(fails),
        held: AtomicBool::new(false),
        asked: AtomicUsize::new(0),
        living: Arc::default(),
    });
    let clock = Arc::new(AtomicU64::new(0));
    let time = clock.clone();
    let watch = MediaWatch {
        tick: Duration::from_millis(1),
        slept: Duration::from_secs(3_600),
        clock: Arc::new(move || Duration::from_millis(time.load(Ordering::SeqCst))),
    };
    World {
        relay: MediaRelay::watched(decoders.clone(), watch),
        decoders,
        clock,
    }
}

/// A renderer as the relay sees it.
struct Renderer {
    number: u32,
    sender: Sender<ToRenderer>,
    heard: mpsc::Receiver<ToRenderer>,
    /// Held while it reads nothing.
    reads: Arc<Mutex<()>>,
}

impl Renderer {
    fn new(number: u32) -> Renderer {
        // No more in the pipe than an operating system's holds.
        let (writer, reader) = ipc::bounded_pipe(64 << 10);
        let (heard, hear) = mpsc::channel();
        let reads: Arc<Mutex<()>> = Arc::default();
        let reading = reads.clone();
        thread::spawn(move || {
            let mut reader = BufReader::new(reader);
            while let Ok(Some(message)) = ipc::read_message::<ToRenderer>(&mut reader) {
                drop(reading.lock().unwrap());
                let _ = heard.send(message);
            }
        });
        let name = format!("renderer-{number}");
        Renderer {
            number,
            sender: Sender::queued(&name, writer, 64 << 20, || panic!("too much unread"))
                .expect("a thread"),
            heard: hear,
            reads,
        }
    }

    fn asks(&self, relay: &Arc<MediaRelay>, message: ToCodec) {
        let from = (self.number, 1, "https://a.test");
        relay
            .asked(from, message, &self.sender)
            .expect("a rule kept");
    }

    fn opens(&self, relay: &Arc<MediaRelay>, stream: u32) {
        let setup = Bytes(vec![1]);
        let codec = Codec::H264;
        self.asks(
            relay,
            ToCodec::Open {
                stream,
                codec,
                setup,
            },
        );
    }

    fn sends(&self, relay: &Arc<MediaRelay>, stream: u32, what: u8) {
        let (time, key) = (0, true);
        let data = Bytes(vec![what]);
        self.asks(
            relay,
            ToCodec::Packet {
                stream,
                time,
                key,
                data,
            },
        );
    }

    /// Opens `stream` and sees it opened.
    fn opened(&self, relay: &Arc<MediaRelay>, stream: u32) {
        self.opens(relay, stream);
        loop {
            match self.hears() {
                ToRenderer::Codec {
                    message: FromCodec::Ready { .. },
                } => {}
                ToRenderer::Codec {
                    message: FromCodec::Opened { stream: opened },
                } => break assert_eq!(opened, stream),
                other => panic!("{other:?}"),
            }
        }
    }

    fn hears(&self) -> ToRenderer {
        self.heard.recv_timeout(LONG).expect("something said")
    }

    /// The side of the next picture.
    fn shown(&self) -> u32 {
        loop {
            match self.hears() {
                ToRenderer::Codec {
                    message: FromCodec::Picture { width, .. },
                } => return width,
                ToRenderer::Codec {
                    message: FromCodec::Taken { .. },
                } => {}
                other => panic!("{other:?}"),
            }
        }
    }

    fn ended(&self) -> (u32, CodecEnd) {
        loop {
            match self.hears() {
                ToRenderer::CodecEnded { last, why } => return (last, why),
                ToRenderer::Codec {
                    message: FromCodec::Picture { .. },
                } => panic!("a picture"),
                _ => {}
            }
        }
    }
}

fn living(world: &World) -> usize {
    world.decoders.living.load(Ordering::SeqCst)
}

#[test]
fn each_renderer_has_a_decoder_that_goes_with_it() {
    let world = world(Vec::new());
    let renderers = [Renderer::new(1), Renderer::new(2)];
    for renderer in &renderers {
        renderer.opened(&world.relay, 1);
        renderer.sends(&world.relay, 1, 0);
        assert_eq!(renderer.shown(), 48);
    }
    assert_eq!((living(&world), world.relay.processes()), (2, 2));
    world.relay.renderer_gone(1);
    until("its decoder goes", || living(&world) == 1);
    renderers[1].sends(&world.relay, 1, 0);
    assert_eq!(renderers[1].shown(), 48);
    world.relay.renderer_gone(2);
    until("none is left", || world.relay.processes() == 0);
    assert_eq!(living(&world), 0);
}

#[test]
fn a_decoder_that_ends_or_says_no_message_is_told_of_and_another_starts() {
    for deadly in [3, 4] {
        let world = world(Vec::new());
        let (renderer, other) = (Renderer::new(1), Renderer::new(2));
        renderer.opened(&world.relay, 1);
        other.opened(&world.relay, 1);
        renderer.sends(&world.relay, 1, deadly);
        assert_eq!(renderer.ended(), (1, CodecEnd::Died), "{deadly}");
        renderer.opened(&world.relay, 2);
        renderer.sends(&world.relay, 2, 0);
        assert_eq!(renderer.shown(), 48);
        // The other's saw nothing of it.
        other.sends(&world.relay, 1, 0);
        assert_eq!(other.shown(), 48);
        until("the first is gone", || living(&world) == 2);
    }
}

#[test]
fn a_renderer_gone_while_its_decoder_starts_leaves_none() {
    let world = world(Vec::new());
    world.decoders.held.store(true, Ordering::SeqCst);
    let renderer = Renderer::new(1);
    renderer.opens(&world.relay, 1);
    until("asked for", || {
        world.decoders.asked.load(Ordering::SeqCst) == 1
    });
    world.relay.renderer_gone(1);
    assert_eq!(world.relay.processes(), 1, "on its way");
    world.decoders.held.store(false, Ordering::SeqCst);
    until("none is left", || world.relay.processes() == 0);
    until("nor lives", || living(&world) == 0);
}

#[test]
fn one_is_asked_for_again_while_no_container_is_free() {
    let busy = std::io::ErrorKind::ResourceBusy;
    let world = world(vec![busy, busy]);
    let renderer = Renderer::new(1);
    renderer.opened(&world.relay, 1);
    assert_eq!(world.decoders.asked.load(Ordering::SeqCst), 3);
    world.relay.renderer_gone(1);
}

#[test]
fn none_is_asked_for_again_once_none_can_be_made() {
    let world = world(vec![std::io::ErrorKind::Unsupported]);
    let renderer = Renderer::new(1);
    renderer.opens(&world.relay, 1);
    assert_eq!(renderer.ended(), (1, CodecEnd::Off));
    renderer.opens(&world.relay, 2);
    assert_eq!(renderer.ended(), (2, CodecEnd::Off));
    assert_eq!(world.decoders.asked.load(Ordering::SeqCst), 1);
}

#[test]
fn a_decoder_that_hangs_is_ended() {
    let world = world(Vec::new());
    let renderer = Renderer::new(1);
    renderer.opened(&world.relay, 1);
    renderer.sends(&world.relay, 1, 2);
    let began = Instant::now();
    // The clock goes on by a tenth of a second at a time.
    while living(&world) == 1 {
        assert!(began.elapsed() < LONG, "it lives");
        world.clock.fetch_add(100, Ordering::SeqCst);
        thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(renderer.ended(), (1, CodecEnd::Died));
    assert!(world.clock.load(Ordering::SeqCst) >= 5_000);
}

#[test]
fn a_renderer_that_reads_nothing_holds_its_decoder_and_no_other() {
    let world = world(Vec::new());
    let (slow, other) = (Renderer::new(1), Renderer::new(2));
    for stream in 1..=8 {
        slow.opened(&world.relay, stream);
    }
    other.opened(&world.relay, 1);
    let reads = slow.reads.clone();
    let stops = reads.lock().unwrap();
    // As much as a renderer may have in flight, and more than may wait.
    let sent = 32;
    assert!(sent as usize * LARGE_BYTES > MOST_WAITING + 4 * LARGE_BYTES);
    for at in 0..sent {
        slow.sends(&world.relay, 1 + at % 8, 1);
    }
    until("much waits", || slow.sender.queued_bytes() > MOST_WAITING);
    // A minute goes by: it is not the decoder that hangs.
    for _ in 0..600 {
        world.clock.fetch_add(100, Ordering::SeqCst);
        thread::sleep(Duration::from_millis(2));
        assert!(slow.sender.queued_bytes() <= MOST_WAITING + 2 * LARGE_BYTES);
    }
    other.sends(&world.relay, 1, 0);
    assert_eq!(other.shown(), 48);
    assert_eq!(living(&world), 2);
    drop(stops);
    for _ in 0..sent {
        assert_eq!(slow.shown(), LARGE);
    }
}

#[test]
fn a_renderer_held_goes_with_its_decoder() {
    let world = world(Vec::new());
    let slow = Renderer::new(1);
    for stream in 1..=8 {
        slow.opened(&world.relay, stream);
    }
    let reads = slow.reads.clone();
    let _stops = reads.lock().unwrap();
    for at in 0..32 {
        slow.sends(&world.relay, 1 + at % 8, 1);
    }
    until("much waits", || slow.sender.queued_bytes() > MOST_WAITING);
    world.relay.renderer_gone(1);
    until("none is left", || world.relay.processes() == 0);
}

#[test]
fn only_a_renderer_with_a_document_asks_and_only_with_the_codecs_on() {
    let world = world(Vec::new());
    let grants = Grants::new();
    let renderer = Renderer::new(7);
    let ask = || ToBrowser::Codec {
        message: ToCodec::Open {
            stream: 1,
            codec: Codec::H264,
            setup: Bytes(vec![1]),
        },
    };
    let on = TabMedia::new(Some(world.relay.clone()), grants.clone(), 1);
    let refused = on.serve(7, ask(), &renderer.sender);
    assert_eq!(refused, Err("a decoder asked for, with no document".into()));
    let url = net::Url::parse("https://a.test/").unwrap();
    assert!(grants.set_lock(7, Lock::of(&url)));
    let off = TabMedia::new(None, grants.clone(), 1);
    let refused = off.serve(7, ask(), &renderer.sender);
    let why = "a decoder asked for, the codecs being off";
    assert_eq!(refused, Err(why.into()));
    assert_eq!(world.decoders.asked.load(Ordering::SeqCst), 0);
    // What is another's is given back.
    let hello = || ToBrowser::Hello { version: 1 };
    let given = on.serve(7, hello(), &renderer.sender);
    assert_eq!(given, Ok(Some(hello())));
    assert_eq!(on.serve(7, ask(), &renderer.sender), Ok(None));
    until("it starts", || living(&world) == 1);
    // A rule broken ends the renderer: the number again.
    let broke = on.serve(7, ask(), &renderer.sender);
    let why = "to its decoder: a stream's number used again";
    assert_eq!(broke, Err(why.into()));
}

#[test]
fn a_renderer_that_goes_as_it_breaks_a_rule_leaves_nothing_behind() {
    // Its end is told of before the relay hears of it at all, and does
    // nothing: only the second look at its lock is left to see it.
    let world = world(Vec::new());
    let grants = Grants::new();
    let renderer = Renderer::new(7);
    let tab = TabMedia::new(Some(world.relay.clone()), grants.clone(), 1);
    let url = net::Url::parse("https://a.test/").unwrap();
    let mut late = false;
    let began = Instant::now();
    while !late {
        assert!(began.elapsed() < LONG, "never between the two looks");
        assert!(grants.set_lock(7, Lock::of(&url)));
        thread::scope(|scope| {
            let mut asking = None;
            world.relay.standing_still(|| {
                let (tab, sender) = (&tab, &renderer.sender);
                asking = Some(scope.spawn(move || {
                    // No stream is open: a rule broken.
                    let message = ToCodec::Close { stream: 9 };
                    tab.serve(7, ToBrowser::Codec { message }, sender)
                }));
                thread::sleep(Duration::from_millis(5));
                grants.forget(7);
            });
            let told = asking.unwrap().join().unwrap().unwrap_err();
            // Else it was gone before its first look.
            late = told.starts_with("to its decoder: ");
        });
        assert_eq!(world.relay.knows(), 0);
    }
    assert_eq!(world.relay.processes(), 0);
}
