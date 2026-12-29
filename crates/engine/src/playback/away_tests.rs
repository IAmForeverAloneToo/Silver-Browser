//! H.264 and AAC played by a decoder elsewhere: a real file through the
//! pipeline, the client and the relay's rules, the decoder a test's own.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

use media::Hint;
use net::test_server::{Reply, TestServer};
use net::{Client as Net, Destination, Request};

use super::ahead::MAX_PACKETS_AHEAD;
use super::pipeline::{ElementSound, Meta, Pipeline, Report};
use crate::codec::client_tests::{FRAMES, World};
use crate::loader::media::MediaResource;

/// Six seconds: 182 pictures, 8 of them keyframes, some shown in another
/// order than they are coded in, and sound.
const FILE: &[u8] = include_bytes!("../../tests/wpt/media/test.mp4");
/// Three seconds, the first picture its one keyframe.
const OTHER: &[u8] = include_bytes!("../../tests/wpt/media/A4.mp4");
const LONG: Duration = Duration::from_secs(60);

/// The decoders, at work on a thread until dropped.
struct Works {
    world: Arc<Mutex<World>>,
    over: Arc<AtomicBool>,
}

impl Works {
    fn new(world: World) -> Works {
        let (world, over) = (Arc::new(Mutex::new(world)), Arc::<AtomicBool>::default());
        let (works, ends) = (world.clone(), over.clone());
        std::thread::spawn(move || {
            while !ends.load(Ordering::Relaxed) {
                works.lock().unwrap().settles();
                std::thread::sleep(Duration::from_millis(1));
            }
        });
        Works { world, over }
    }

    fn ends(&self) -> usize {
        self.world.lock().unwrap().ends
    }
}

impl Drop for Works {
    fn drop(&mut self) {
        self.over.store(true, Ordering::Relaxed);
    }
}

struct Playing {
    pipeline: Pipeline,
    told: mpsc::Receiver<Report>,
    _server: TestServer,
}

impl Playing {
    fn new(works: &Works, file: &'static [u8]) -> Playing {
        let server = TestServer::plain(move |_| Reply::ok("video/mp4", file));
        Playing::of(works, server, MAX_PACKETS_AHEAD)
    }

    /// Of a server's file, so many bytes of packets read ahead.
    fn of(works: &Works, server: TestServer, most: usize) -> Playing {
        let clip = Request::get(server.url("/clip"), Destination::Video);
        let resource = MediaResource::start(Arc::new(Net::default()), clip);
        let (say, told) = mpsc::channel();
        let tell = Box::new(move |report| drop(say.send(report)));
        let sound = Arc::new(ElementSound::default());
        let codecs = works.world.lock().unwrap().client.clone();
        let hint = Hint::default();
        let pipeline =
            Pipeline::start_within(resource, hint, tell, sound, Some(&codecs), most, |_| {});
        Playing {
            pipeline,
            told,
            _server: server,
        }
    }

    /// The next report that is `what`; one of a failure ends the test.
    fn hears(&self, what: &str, is: impl Fn(&Report) -> bool) -> Report {
        // Of all it waits: one that plays on tells its time for good.
        let by = Instant::now() + LONG;
        loop {
            let waits = || panic!("{what}: {}", self.pipeline.waits());
            let left = by.saturating_duration_since(Instant::now());
            let report = self.told.recv_timeout(left).unwrap_or_else(|_| waits());
            if is(&report) {
                return report;
            }
            if let Report::Failed(why) = report {
                panic!("{what}: {why:?}");
            }
        }
    }

    fn is_ready(&self) -> Meta {
        match self.hears("ready", |report| matches!(report, Report::Ready(_))) {
            Report::Ready(meta) => meta,
            _ => unreachable!(),
        }
    }

    fn fails(&self) -> u16 {
        match self.hears("failed", |report| matches!(report, Report::Failed(_))) {
            Report::Failed(why) => why.code,
            _ => unreachable!(),
        }
    }

    fn plays(&self) {
        self.pipeline.set_rate(4.0);
        self.pipeline.set_playing(true);
    }

    fn ends(&self) {
        self.hears("ended", |report| matches!(report, Report::Ended(_)));
    }

    /// Waits until `is` of the pipeline.
    fn waits_until(&self, what: &str, is: impl Fn(&Pipeline) -> bool) {
        let by = Instant::now() + LONG;
        while !is(&self.pipeline) {
            assert!(Instant::now() < by, "{what}: {}", self.pipeline.waits());
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    fn shown(&self) -> f64 {
        self.pipeline.picture().map_or(-1.0, |picture| picture.time)
    }
}

/// Decoders that hold three pictures back, and end at a packet that is
/// `deadly`.
fn works(deadly: fn(&[u8]) -> bool) -> Works {
    let mut world = World::new();
    (world.keeps, world.deadly) = (3, deadly);
    Works::new(world)
}

fn none(_: &[u8]) -> bool {
    false
}

#[test]
fn a_file_of_h264_and_aac_plays_to_its_end() {
    let works = works(none);
    let playing = Playing::new(&works, FILE);
    let meta = playing.is_ready();
    assert!(meta.sound && meta.size == Some((320, 240)), "{meta:?}");
    playing.plays();
    // The other speed is a seek to where it is, with no picture meanwhile.
    playing.hears("at that speed", |report| {
        matches!(report, Report::Seeked(0, _))
    });
    let mut last = -1.0;
    let began = Instant::now();
    let mut pictures = 0;
    while playing.pipeline.position() < 5.5 {
        assert!(began.elapsed() < LONG, "{}", playing.pipeline.waits());
        let shown = playing.shown();
        assert!(shown >= last, "{shown} after {last}");
        pictures += u32::from(shown > last);
        last = shown;
        std::thread::sleep(Duration::from_millis(1));
    }
    assert!(pictures > 30, "{pictures} pictures");
    playing.ends();
    assert!(playing.shown() > 5.9, "{}", playing.shown());
    assert_eq!(works.ends(), 0);
}

/// [`FILE`] with so many of its 260 packets of sound, 23 ms each: the rest
/// of its pictures have none.
fn of_less_sound(packets: u32) -> Vec<u8> {
    const COUNT: usize = 889;
    let mut file = FILE.to_vec();
    assert_eq!(file[COUNT..COUNT + 4], 260u32.to_be_bytes());
    file[COUNT..COUNT + 4].copy_from_slice(&packets.to_be_bytes());
    file
}

/// Decoders that hold back two blocks of sound, too.
fn works_that_keep_sound() -> Works {
    let mut world = World::new();
    (world.keeps, world.keeps_sound, world.deadly) = (3, 2, none);
    Works::new(world)
}

#[test]
fn a_video_whose_end_is_found_once_its_sound_is_out_ends_with_all_of_it() {
    const SOUNDS: usize = 30;
    let works = works_that_keep_sound();
    let file = of_less_sound(SOUNDS as u32);
    let server = TestServer::plain(move |_| Reply::ok("video/mp4", &file));
    let playing = Playing::of(&works, server, MAX_PACKETS_AHEAD);
    // Longer a look than a block of sound: the queue is out as it reads all
    // the pictures that follow.
    playing.pipeline.rests_between(Duration::from_millis(30));
    playing.is_ready();
    playing.pipeline.set_playing(true);
    playing.waits_until("the system's clock", |pipeline| pipeline.sound_now().2);
    let (_, heard, _) = playing.pipeline.sound_now();
    assert_eq!(heard, SOUNDS * FRAMES, "what the decoder held back is lost");
    playing.pipeline.rests_between(Duration::ZERO);
    playing.ends();
    assert!(playing.shown() > 5.9, "{}", playing.shown());
}

#[test]
fn a_video_whose_sound_ends_long_before_its_pictures_ends() {
    let works = works_that_keep_sound();
    let file = of_less_sound(100);
    let server = TestServer::plain(move |_| Reply::ok("video/mp4", &file));
    // Far less than all the pictures that follow the sound.
    let playing = Playing::of(&works, server, 4_000);
    playing.is_ready();
    playing.plays();
    playing.waits_until("the system's clock", |pipeline| {
        pipeline.position() > 2.2 && pipeline.sound_now().2
    });
    let (_, heard, _) = playing.pipeline.sound_now();
    playing.ends();
    assert!(playing.shown() > 5.9, "{}", playing.shown());
    let (_, all, _) = playing.pipeline.sound_now();
    assert_eq!(all, heard, "sound of long ago was heard");
}

#[test]
fn a_seek_in_h264_shows_the_picture_there() {
    let works = works(none);
    let playing = Playing::new(&works, FILE);
    playing.is_ready();
    for (id, to) in [(1, 4.1), (2, 0.5), (3, 5.0), (4, 0.0)] {
        playing.pipeline.seek(id, to);
        playing.hears(
            "there",
            |report| matches!(report, Report::Seeked(n, _) if *n == id),
        );
        let shown = playing.shown();
        assert!((shown - to).abs() < 0.05, "{shown} for {to}");
    }
    // Many in a row: the last is where it comes to.
    for id in 5..40u32 {
        playing.pipeline.seek(u64::from(id), f64::from(id % 6));
    }
    playing.hears("the last", |report| matches!(report, Report::Seeked(39, _)));
    assert!((playing.shown() - 3.0).abs() < 0.05, "{}", playing.shown());
}

#[test]
fn a_seek_given_up_for_the_next_is_not_told_done() {
    let works = works(none);
    let playing = Playing::new(&works, FILE);
    playing.is_ready();
    // The decoder says nothing while the first waits for its picture.
    let still = works.world.lock().unwrap();
    for (id, to) in [(1, 4.1), (2, 0.5)] {
        playing.pipeline.seek(id, to);
        let by = Instant::now() + LONG;
        while !playing.pipeline.waits().contains("no seek to do") {
            assert!(Instant::now() < by, "{}", playing.pipeline.waits());
            std::thread::sleep(Duration::from_millis(1));
        }
    }
    drop(still);
    let told = playing.hears("a seek", |report| matches!(report, Report::Seeked(..)));
    assert!(
        matches!(told, Report::Seeked(2, _)),
        "the first was told done"
    );
    assert!((playing.shown() - 0.5).abs() < 0.05, "{}", playing.shown());
}

#[test]
fn an_answer_that_comes_between_two_looks_is_waited_for() {
    let works = works(none);
    let playing = Playing::new(&works, FILE);
    playing.is_ready();
    for (id, to) in [(1, 4.1), (2, 0.5), (3, 5.0), (4, 0.0)] {
        // The decoder forgets what it had only once the pipeline waits for
        // that, nearly all of the time between its two looks.
        playing.pipeline.rests_between(Duration::from_millis(50));
        let still = works.world.lock().unwrap();
        playing.pipeline.seek(id, to);
        let by = Instant::now() + LONG;
        while !playing.pipeline.waits().contains("no seek to do") {
            assert!(Instant::now() < by, "{}", playing.pipeline.waits());
            std::thread::sleep(Duration::from_millis(1));
        }
        std::thread::sleep(Duration::from_millis(150));
        drop(still);
        std::thread::sleep(Duration::from_millis(100));
        playing.pipeline.rests_between(Duration::ZERO);
        playing.hears(
            "there",
            |report| matches!(report, Report::Seeked(n, _) if *n == id),
        );
        let shown = playing.shown();
        assert!((shown - to).abs() < 0.05, "{shown} for {to}");
    }
}

/// The long packet a decoder ends at, once there is to be one.
struct Met {
    now: bool,
    at: Vec<u8>,
    again: bool,
}

static MET: Mutex<Met> = Mutex::new(Met {
    now: false,
    at: Vec::new(),
    again: false,
});

/// Whether `data` is the first long packet since it was to end at one.
fn once(data: &[u8]) -> bool {
    let mut met = MET.lock().unwrap();
    if !met.now || data.len() <= 1_500 {
        return false;
    }
    if met.at.is_empty() {
        met.at = data.to_vec();
        return true;
    }
    met.again |= met.at == data;
    false
}

#[test]
fn a_video_whose_decoder_ends_once_plays_on() {
    let works = works(once);
    let playing = Playing::new(&works, FILE);
    playing.is_ready();
    playing.plays();
    // After the seek of the other speed, which starts it again too.
    playing.hears("at that speed", |report| {
        matches!(report, Report::Seeked(0, _))
    });
    MET.lock().unwrap().now = true;
    playing.ends();
    assert!(playing.shown() > 5.9, "{}", playing.shown());
    assert_eq!(works.ends(), 1);
    // From a keyframe before it, not from where the decoder ended.
    assert!(MET.lock().unwrap().again, "what it ended at was left out");
}

/// Whether `data` is a packet of [`OTHER`]'s, about its middle.
fn of_other(data: &[u8]) -> bool {
    let at = OTHER.len() / 2;
    let half = &OTHER[at..];
    data.len() > 64 && half.windows(data.len()).any(|bytes| bytes == data)
}

#[test]
fn of_two_videos_in_a_page_only_the_deadly_one_fails() {
    let works = works(of_other);
    let good = Playing::new(&works, FILE);
    let bad = Playing::new(&works, OTHER);
    // At once: paused, it could pass its trial before that packet, and end
    // the process a third time.
    bad.plays();
    good.is_ready();
    good.plays();
    assert_eq!(bad.fails(), 3);
    good.ends();
    assert!(good.shown() > 5.9, "{}", good.shown());
    assert_eq!(works.ends(), 2);
}

#[test]
fn without_a_decoder_the_file_is_of_no_format_we_play() {
    let works = works(none);
    let client = works.world.lock().unwrap().client.clone();
    let playing = Playing::new(&works, FILE);
    client.ended(u32::MAX, crate::codec::wire::CodecEnd::Off);
    assert_eq!(playing.fails(), 4);
    assert!(!client.on());
    let playing = Playing::new(&works, FILE);
    assert_eq!(playing.fails(), 4);
}

/// The page heard a time up to a quarter of a second old after the
/// `error`: the position stepped back.
#[test]
fn a_video_that_fails_stays_where_its_clock_was() {
    let works = works(none);
    let playing = Playing::new(&works, FILE);
    playing.is_ready();
    playing.pipeline.seek(1, 2.0);
    playing.hears("there", |report| matches!(report, Report::Seeked(1, _)));
    let mut document = dom::Document::new();
    let node = document.create_element("video").unwrap();
    let mut player = super::Player::new(node, true, &document, None);
    super::PIPELINES.fetch_add(1, Ordering::Relaxed);
    player.pipeline = Some(playing.pipeline);
    player.ready = super::HAVE_METADATA;
    player.paused = false;
    // The last time it told, and where it began to play.
    player.position = 1.8;
    player.played_from = Some(1.0);
    let why = super::Failure {
        code: 3,
        message: String::new(),
    };
    super::fail(&mut player, why, &mut Vec::new());
    assert_eq!((player.position(), player.paused), (2.0, true));
    assert_eq!(player.played, [(1.0, 2.0)]);
}

/// [`FILE`] without its sound: the clock is the system's.
fn of_no_sound() -> &'static [u8] {
    let mut file = FILE.to_vec();
    let find = |data: &[u8], what: &[u8]| data.windows(4).rposition(|w| w == what);
    let sound = find(&file, b"soun").expect("a track of sound");
    let track = find(&file[..sound], b"trak").expect("its box");
    file[track..track + 4].copy_from_slice(b"skip");
    file.leak()
}

/// Asks for its position until `until`: it never goes back.
fn goes_on(pipeline: &Pipeline, last: &mut f64, why: &str, mut until: impl FnMut(f64) -> bool) {
    let by = Instant::now() + LONG;
    loop {
        let now = pipeline.position();
        assert!(now >= *last, "{why}: back from {last} to {now}");
        *last = now;
        if until(now) {
            return;
        }
        assert!(Instant::now() < by, "{why}: {}", pipeline.waits());
        std::thread::sleep(Duration::from_micros(200));
    }
}

/// A page reads the position whenever it likes: at a change of the rate, at
/// a decoder lost, and while its answers are waited for.
#[test]
fn the_position_never_goes_back_as_it_plays() {
    for (file, sound) in [(FILE, true), (of_no_sound(), false)] {
        let works = works(none);
        let playing = Playing::new(&works, file);
        assert_eq!(playing.is_ready().sound, sound);
        let pipeline = &playing.pipeline;
        pipeline.set_playing(true);
        let mut last = 0.0;
        goes_on(pipeline, &mut last, "at first", |now| now > 0.5);
        for (n, rate) in [0.25, 1.0, 0.5, 2.0, 0.25, 1.0].into_iter().enumerate() {
            // Its decoder is slow to answer, once gone.
            let mut world = works.world.lock().unwrap();
            pipeline.set_rate(rate);
            if n == 1 {
                world.loses();
            }
            let held = Instant::now();
            let why = format!("rate {rate}, sound {sound}");
            goes_on(pipeline, &mut last, &why, |_| {
                held.elapsed() > Duration::from_millis(60)
            });
            drop(world);
            let from = last;
            goes_on(pipeline, &mut last, &why, |now| now > from + 0.05);
        }
    }
}

/// The clock of a video without sound stands for all of a wait, though its
/// decoder goes meanwhile, and its rate changes: none of it is skipped.
#[test]
fn what_a_decoder_was_waited_for_is_not_skipped() {
    let works = works(none);
    let playing = Playing::new(&works, of_no_sound());
    playing.is_ready();
    let pipeline = &playing.pipeline;
    pipeline.set_playing(true);
    let mut last = 0.0;
    goes_on(pipeline, &mut last, "at first", |now| now > 0.5);
    let mut world = works.world.lock().unwrap();
    pipeline.set_rate(0.5);
    playing.waits_until("it waits", |p| {
        let waits = p.waits();
        waits.contains("no seek to do") && waits.contains("not ready")
    });
    let stood = pipeline.position();
    assert!(stood >= last);
    let stands = |why: &str| {
        let from = Instant::now();
        while from.elapsed() < Duration::from_millis(150) {
            assert_eq!(pipeline.position(), stood, "{why}");
            std::thread::sleep(Duration::from_micros(500));
        }
    };
    stands("its answers held back");
    // Once: one that ends its decoder twice has failed.
    world.loses();
    stands("its decoder gone");
    pipeline.set_rate(2.0);
    stands("its rate changed");
    let let_go = Instant::now();
    drop(world);
    last = stood;
    goes_on(pipeline, &mut last, "let go", |now| {
        let most = stood + let_go.elapsed().as_secs_f64() * 2.0;
        assert!(now <= most + 1e-6, "{now}, from {stood}, {most} at most");
        now > stood + 0.3
    });
}
