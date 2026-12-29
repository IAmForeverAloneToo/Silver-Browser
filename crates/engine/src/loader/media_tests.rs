//! A media element's resource (M40 step 5): fetched by ranges into its
//! buffer and read as a file, a read waiting for its bytes; a seek far
//! ahead starts a range there; a server that answers no range sends the
//! whole; a response cut short is taken up again; a failure, or the
//! resource let go, ends the reads; the buffer keeps its bound.

use std::io::{Read, Seek, SeekFrom};
use std::sync::Arc;
use std::time::{Duration, Instant};

use media::ByteSource;
use net::http::BODY_LIMIT;
use net::test_server::{Reply, ServerRequest, TestServer};
use net::transport::Config;
use net::{Client, Delivery, Destination, NetworkError, Request, Response};

use super::media::{MAX_MEDIA_BUFFER, MEDIA_RANGE, MediaError, MediaResource};
use super::{Agreed, Fetcher, SocketEvents, SocketHandle};

/// Bytes that are not all alike.
fn data(len: usize) -> Vec<u8> {
    (0..len).map(|i| (i * 7 + i / 251) as u8).collect()
}

/// The bytes the request's `Range` asks for of `len`, as first and end.
fn asked_of(request: &ServerRequest, len: usize) -> (usize, usize) {
    let range = request
        .header("Range")
        .and_then(|range| range.strip_prefix("bytes="))
        .and_then(|range| range.split_once('-'));
    let first = range.and_then(|(first, _)| first.parse().ok()).unwrap_or(0);
    let last = range
        .and_then(|(_, last)| last.parse::<usize>().ok())
        .unwrap_or(len - 1)
        .min(len - 1);
    (first, last + 1)
}

/// The head of a 206 of the bytes from `first` to `end` of `len`.
fn head_206(len: usize, (first, end): (usize, usize)) -> Vec<u8> {
    format!(
        "HTTP/1.1 206 Partial\r\nContent-Type: video/webm\r\nContent-Range: bytes {first}-{}/{len}\r\nContent-Length: {}\r\n\r\n",
        end - 1,
        end - first
    )
    .into_bytes()
}

/// A 206 of what `request` asks of `data`, sent in pieces a little
/// apart.
fn slow_206(data: &[u8], request: &ServerRequest, pace: Duration) -> Reply {
    let (first, end) = asked_of(request, data.len());
    let mut pieces = vec![(Duration::ZERO, head_206(data.len(), (first, end)))];
    for piece in data[first..end].chunks(64 << 10) {
        pieces.push((pace, piece.to_vec()));
    }
    Reply::Pieces(pieces)
}

fn start(server: &TestServer, path: &str) -> MediaResource {
    MediaResource::start(
        Arc::new(Client::default()),
        Request::get(server.url(path), Destination::Video),
    )
}

/// The range asked for from `first`.
fn asked(first: u64) -> String {
    format!("bytes={first}-{}", first + MEDIA_RANGE - 1)
}

fn ranges_asked(server: &TestServer) -> Vec<String> {
    server
        .requests()
        .iter()
        .filter_map(|r| r.header("Range").map(str::to_owned))
        .collect()
}

#[test]
fn a_resource_is_read_whole_and_a_seek_far_ahead_starts_a_range_there() {
    let bytes = data(4 << 20);
    let served = bytes.clone();
    let server =
        TestServer::plain(move |request| slow_206(&served, request, Duration::from_millis(20)));
    let resource = start(&server, "/clip.webm");
    let mut reader = resource.reader();
    let mut head = [0u8; 100];
    reader.read_exact(&mut head).expect("read");
    assert_eq!(&head[..], &bytes[..100]);
    assert!(reader.seekable());
    assert_eq!(reader.length(), Some(4 << 20));
    // Far ahead of what has come: a range from there.
    let far = (3 << 20) + 12345;
    reader.seek(SeekFrom::Start(far)).expect("seek");
    let mut there = [0u8; 1000];
    reader.read_exact(&mut there).expect("read");
    assert_eq!(&there[..], &bytes[far as usize..far as usize + 1000]);
    assert_eq!(ranges_asked(&server), [asked(0), asked(far)]);
    // Then back to the start, still held, and on to the end.
    reader.seek(SeekFrom::Start(0)).expect("seek");
    let mut all = Vec::new();
    reader.read_to_end(&mut all).expect("read");
    assert_eq!(all, bytes);
    assert_eq!(resource.head().expect("a head").status, 206);
}

#[test]
fn a_server_that_answers_no_range_sends_the_whole() {
    let bytes = data(300_000);
    let served = bytes.clone();
    let server = TestServer::plain(move |_| Reply::ok("audio/ogg", &served));
    let resource = start(&server, "/a.ogg");
    let mut reader = resource.reader();
    reader.seek(SeekFrom::Start(299_000)).expect("seek");
    let mut tail = Vec::new();
    reader.read_to_end(&mut tail).expect("read");
    assert_eq!(tail, &bytes[299_000..]);
    assert_eq!(reader.length(), Some(300_000));
    assert!(reader.seekable(), "all of it held");
    reader.seek(SeekFrom::Start(0)).expect("seek");
    let mut all = Vec::new();
    reader.read_to_end(&mut all).expect("read");
    assert_eq!(all, bytes);
    assert_eq!(server.requests().len(), 1, "fetched once");
}

#[test]
fn a_ranged_response_cut_short_is_taken_up_again() {
    let bytes = data(200_000);
    let served = bytes.clone();
    let server = TestServer::plain(move |request| {
        let (first, end) = asked_of(request, served.len());
        // The first answer stops half way and closes.
        let cut = if first == 0 { 100_000 } else { end };
        let mut reply = head_206(served.len(), (first, end));
        reply.extend_from_slice(&served[first..cut]);
        Reply::SendAndClose(reply)
    });
    let resource = start(&server, "/clip.webm");
    let mut all = Vec::new();
    resource.reader().read_to_end(&mut all).expect("read");
    assert_eq!(all, bytes);
    assert_eq!(ranges_asked(&server), [asked(0), asked(100_000)]);
}

#[test]
fn a_failure_or_a_resource_let_go_ends_the_reads() {
    let server = TestServer::plain(|request| match request.target.as_str() {
        "/missing.webm" => Reply::with_fields(404, &[], b"no"),
        "/elsewhere.webm" => {
            Reply::with_fields(206, &[("Content-Range", "bytes 5-9/10")], b"later")
        }
        _ => Reply::Hang,
    });
    let missing = start(&server, "/missing.webm");
    // Read once the response has ended, its failure and its end both
    // known: the failure is what the read hears.
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    while !missing.idle() && std::time::Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(5));
    }
    let mut buf = [0u8; 10];
    assert!(missing.reader().read(&mut buf).is_err());
    assert_eq!(
        missing.failed(),
        Some(MediaError::Network("status 404".into()))
    );
    // A range other than the one asked for.
    let elsewhere = start(&server, "/elsewhere.webm");
    assert!(elsewhere.reader().read(&mut buf).is_err());
    assert_eq!(
        elsewhere.failed(),
        Some(MediaError::Network("a range not the one asked for".into()))
    );
    let hanging = start(&server, "/hang.webm");
    let mut reader = hanging.reader();
    let reading = std::thread::spawn(move || reader.read(&mut [0u8; 10]).map_err(|e| e.kind()));
    std::thread::sleep(Duration::from_millis(200));
    drop(hanging);
    assert_eq!(
        reading.join().expect("joined"),
        Err(std::io::ErrorKind::Interrupted)
    );
}

#[test]
fn the_buffer_keeps_its_bound_letting_go_of_what_is_behind_the_reader() {
    let total = MAX_MEDIA_BUFFER + (16 << 20);
    let bytes = Arc::new(data(total));
    let served = bytes.clone();
    let server = TestServer::plain(move |request| {
        let (first, end) = asked_of(request, served.len());
        let mut reply = head_206(served.len(), (first, end));
        reply.extend_from_slice(&served[first..end]);
        Reply::Send(reply)
    });
    let resource = start(&server, "/big.webm");
    let mut reader = resource.reader();
    // Read a chunk at a time: the fetch waits for the reader past the
    // bound, and what is behind the reader goes.
    let mut chunk = vec![0u8; 1 << 20];
    let mut at = 0;
    let mut most = 0;
    while at < total {
        let n = reader.read(&mut chunk).expect("read");
        assert!(n > 0, "ended early at {at}");
        assert_eq!(&chunk[..n], &bytes[at..at + n]);
        at += n;
        most = most.max(resource.bytes_held());
    }
    assert!(most <= MAX_MEDIA_BUFFER + (2 << 20), "{most}");
    assert!(resource.held().first().is_some_and(|(start, _)| *start > 0));
}

const MB: usize = 1 << 20;

/// Whether the megabyte at `at` comes to a reader as it was sent, before ten
/// seconds are over.
fn comes(resource: &MediaResource, bytes: &Arc<Vec<u8>>, at: usize) -> bool {
    let (mut reader, bytes) = (resource.reader(), bytes.clone());
    let (say, told) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut read = vec![0; MB];
        let came = (reader.seek(SeekFrom::Start(at as u64)))
            .and_then(|_| reader.read_exact(&mut read))
            .is_ok();
        let _ = say.send(came && read == bytes[at..at + MB]);
    });
    told.recv_timeout(Duration::from_secs(10)).unwrap_or(false)
}

/// Waits until the buffer is full and the fetch waits for the reader.
fn stands_full(resource: &MediaResource) {
    let deadline = std::time::Instant::now() + Duration::from_secs(60);
    let mut last = (0, 0);
    while last.0 < MAX_MEDIA_BUFFER || last.1 < 20 {
        assert!(std::time::Instant::now() < deadline, "{last:?}");
        std::thread::sleep(Duration::from_millis(10));
        let held = resource.bytes_held();
        last = (held, if held == last.0 { last.1 + 1 } else { 0 });
    }
}

/// Plays for a while and goes back past what is kept behind, twice, the
/// buffer full each time: each megabyte comes.
fn plays_through_jumps_back(resource: &MediaResource, bytes: &Arc<Vec<u8>>) {
    for at in (0..=40).chain(10..=40).chain(2..6) {
        assert!(
            comes(resource, bytes, at * MB),
            "{at}: {:?}",
            resource.held()
        );
        let held = resource.bytes_held();
        assert!(held <= MAX_MEDIA_BUFFER + 2 * MB, "{held}");
        if at == 40 {
            stands_full(resource);
            // The last 16 MB behind the reader stay.
            let first = resource.held()[0].0;
            let kept = (12 * MB as u64..=25 * MB as u64).contains(&first);
            assert!(kept, "{:?}", resource.held());
        }
    }
}

/// A server of `bytes` by ranges, the fields of each head by `fields` of how
/// often it was asked.
fn by_ranges(bytes: &Arc<Vec<u8>>, fields: fn(usize) -> &'static str) -> TestServer {
    let (served, asked) = (bytes.clone(), std::sync::atomic::AtomicUsize::new(0));
    TestServer::plain(move |request| {
        let (first, end) = asked_of(request, served.len());
        let n = asked.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let mut reply = head_206(served.len(), (first, end));
        reply.truncate(reply.len() - 2);
        reply.extend_from_slice(fields(n).as_bytes());
        reply.extend_from_slice(b"\r\n");
        reply.extend_from_slice(&served[first..end]);
        Reply::Send(reply)
    })
}

#[test]
fn a_jump_back_to_what_a_full_buffer_let_go_asks_for_it_again() {
    let bytes = Arc::new(data(MAX_MEDIA_BUFFER + 48 * MB));
    let server = by_ranges(&bytes, |_| "");
    let resource = start(&server, "/long.webm");
    plays_through_jumps_back(&resource, &bytes);
    // Nothing that is held is asked for: far less than the file each time.
    let asked = ranges_asked(&server);
    assert!(asked.len() < 24, "{asked:?}");
}

#[test]
fn jumps_back_where_no_range_is_answered_ask_for_the_whole_once_more() {
    let bytes = Arc::new(data(MAX_MEDIA_BUFFER + 48 * MB));
    let served = bytes.clone();
    let server = TestServer::plain(move |_| {
        let head = format!(
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n",
            served.len()
        );
        Reply::Send([head.as_bytes(), &served].concat())
    });
    // The network's limit on a body, the buffer's own, would end it before.
    let mut config = Config::default();
    config.limits.body_bytes = 2 * bytes.len();
    let whole = Request::get(server.url("/long.webm"), Destination::Video);
    let resource = MediaResource::start(Arc::new(Client::new(config)), whole);
    plays_through_jumps_back(&resource, &bytes);
    assert_eq!(server.requests().len(), 3);
    // Some quick ones.
    for at in [40, 60, 30, 20, 12, 4] {
        assert!(
            comes(&resource, &bytes, at * MB),
            "{at}: {:?}",
            resource.held()
        );
    }
    assert!(server.requests().len() <= 4, "{}", server.requests().len());
}

#[test]
fn what_is_held_is_not_asked_for_again_when_a_fetch_comes_to_it() {
    let bytes = Arc::new(data(40 * MB));
    let served = bytes.clone();
    let server = TestServer::plain(move |request| {
        let slow = asked_of(request, served.len()).0 == 0;
        slow_206(
            &served,
            request,
            Duration::from_millis(50 * u64::from(slow)),
        )
    });
    let resource = start(&server, "/clip.webm");
    assert!(comes(&resource, &bytes, 0));
    assert!(comes(&resource, &bytes, 24 * MB));
    let holds = |from: usize| {
        let deadline = std::time::Instant::now() + Duration::from_secs(60);
        let all = |(start, end): &(u64, u64)| *start <= from as u64 && *end == 40 * MB as u64;
        while !resource.held().iter().any(all) {
            assert!(std::time::Instant::now() < deadline, "{from}");
            std::thread::sleep(Duration::from_millis(10));
        }
    };
    holds(24 * MB);
    assert!(comes(&resource, &bytes, 20 * MB));
    holds(20 * MB);
    // Time to ask for more, which it does not.
    std::thread::sleep(Duration::from_millis(300));
    let to_held = format!("bytes={}-{}", 20 * MB, 24 * MB - 1);
    let wanted = [asked(0), asked(24 * MB as u64), to_held];
    assert_eq!(ranges_asked(&server), wanted);
}

/// A client that notes where the bytes that come belong: first and end.
struct Counting(Client, std::sync::Mutex<Vec<(u64, u64)>>);

impl Counting {
    /// How many bytes came, and how many of them not for the first time.
    fn came(&self) -> (u64, u64) {
        let mut spans = self.1.lock().expect("no panic").clone();
        spans.sort_unstable();
        let (mut came, mut once, mut to) = (0, 0, 0);
        for (first, end) in spans {
            came += end - first;
            once += end.saturating_sub(first.max(to));
            to = to.max(end);
        }
        (came, came - once)
    }
}

impl Fetcher for Counting {
    fn fetch(&self, request: &Request) -> Result<Response, NetworkError> {
        self.0.fetch(request)
    }

    fn fetch_streaming(
        &self,
        request: &Request,
        deliver: &mut dyn FnMut(Delivery<'_>),
    ) -> Result<Response, NetworkError> {
        let range = request.headers.get(b"Range").unwrap_or_default();
        let range = String::from_utf8_lossy(&range).replace("bytes=", "");
        let first = range.split('-').next().and_then(|first| first.parse().ok());
        let mut at = first.unwrap_or(0);
        Fetcher::fetch_streaming(&self.0, request, &mut |delivery| {
            if let Delivery::Body(bytes) = &delivery {
                let end = at + bytes.len() as u64;
                (self.1.lock().expect("no panic")).push((at, end));
                at = end;
            }
            deliver(delivery);
        })
    }

    fn open_socket(
        &self,
        request: &Request,
        protocols: &[String],
        events: SocketEvents,
    ) -> Result<(Agreed, Box<dyn SocketHandle>), String> {
        self.0.open_socket(request, protocols, events)
    }
}

/// The most a fetch still gives after another ended it: what it had read of
/// the network then, 8 KB as a rule.
const ON_ITS_WAY: u64 = 64 << 10;

/// Reads two tracks in turn that lie half of `bytes` apart, `samples` of
/// each, resting for `pace` after two: how often was asked, how many bytes
/// came, and how many of them again.
fn read_in_turn(bytes: &Arc<Vec<u8>>, samples: usize, pace: Duration) -> (usize, u64, u64) {
    let server = by_ranges(bytes, |_| "");
    let counting = Arc::new(Counting(Client::default(), Default::default()));
    let clip = Request::get(server.url("/apart.mp4"), Destination::Video);
    let resource = MediaResource::start(counting.clone(), clip);
    let mut reader = resource.reader();
    let mut sample = vec![0; 200 << 10];
    let mut most = 0;
    for n in 0..samples {
        for track in [0, bytes.len() / 2] {
            let at = track + n * sample.len();
            reader.seek(SeekFrom::Start(at as u64)).expect("a place");
            reader.read_exact(&mut sample).expect("a sample");
            assert!(sample == bytes[at..at + sample.len()], "{at}");
            most = most.max(resource.bytes_held());
        }
        std::thread::sleep(pace);
    }
    assert!(most <= MAX_MEDIA_BUFFER + 2 * MB, "{most}");
    let (came, again) = counting.came();
    let asked = ranges_asked(&server).len();
    println!("{asked} times, {came} bytes, {again} again");
    (asked, came, again)
}

#[test]
fn tracks_that_lie_farther_apart_than_the_buffer_are_read_in_turn() {
    let bytes = Arc::new(data(160 * MB));
    let (asked, _, again) = read_in_turn(&bytes, 200, Duration::ZERO);
    // A request brings a megabyte or more of the 78 read before the next
    // ends it, however slow the machine.
    assert!(asked <= 90, "{asked} times");
    assert!(again <= asked as u64 * ON_ITS_WAY, "{again} bytes again");
}

#[test]
fn a_film_whose_tracks_lie_apart_comes_once() {
    // The network is faster than the film: the buffer is always full. What
    // was fetched for one track stays when some is for the other, and where
    // the first ends, the second's start does not come again.
    let bytes = Arc::new(data(4 * MAX_MEDIA_BUFFER));
    let (asked, _, again) = read_in_turn(&bytes, 600, Duration::from_millis(10));
    assert!(asked <= 90, "{asked} times");
    // As the first ends, a fetch is begun past what is held, in what the
    // second read already, and gives its least (`LEAST`) while the reader
    // waits elsewhere.
    let least = 1 << 20;
    assert!(
        again <= asked as u64 * ON_ITS_WAY + least,
        "{again} bytes again"
    );
}

#[test]
fn a_file_that_changed_is_not_joined_to_what_came_of_it() {
    let bytes = Arc::new(data(40 * MB));
    type Fields = fn(usize) -> &'static str;
    let changes: [(Fields, bool); 4] = [
        (
            |n| {
                [
                    "ETag: \"a\"\r\nLast-Modified: Fri, 25 Dec 2026 10:00:00 GMT\r\n",
                    "ETag: \"b\"\r\nLast-Modified: Fri, 25 Dec 2026 10:00:01 GMT\r\n",
                ][n.min(1)]
            },
            true,
        ),
        // Two servers behind one name, each with a tag or a date of its own.
        (|n| ["ETag: \"a\"\r\n", "ETag: \"b\"\r\n"][n.min(1)], false),
        (
            |n| {
                [
                    "ETag: \"a\"\r\nLast-Modified: Fri, 25 Dec 2026 10:00:00 GMT\r\n",
                    "ETag: \"a\"\r\nLast-Modified: Fri, 25 Dec 2026 10:00:01 GMT\r\n",
                ][n.min(1)]
            },
            false,
        ),
        (
            |n| {
                [
                    "ETag: \"a\"\r\nLast-Modified: Fri, 25 Dec 2026 10:00:00 GMT\r\n",
                    "ETag: \"b\"\r\nLast-Modified: Fri, 25 Dec 2026 10:00:00 GMT\r\n",
                ][n.min(1)]
            },
            false,
        ),
    ];
    for (n, (fields, changed)) in changes.into_iter().enumerate() {
        let server = by_ranges(&bytes, fields);
        let resource = start(&server, "/clip.webm");
        assert!(comes(&resource, &bytes, 0), "{n}");
        assert_eq!(comes(&resource, &bytes, 36 * MB), !changed, "{n}");
        let failed = changed.then(|| MediaError::Network("the file changed".to_owned()));
        assert_eq!(resource.failed(), failed, "{n}");
    }
}

#[test]
fn nothing_more_comes_of_an_answer_that_failed() {
    let bytes = Arc::new(data(20 * MB));
    type Head = fn(usize) -> String;
    let bad: [(&str, Head); 3] = [
        ("the file changed", |len| {
            format!("200 OK\r\nContent-Length: {}", len + 1)
        }),
        ("a range not the one asked for", |len| {
            format!("206 Partial\r\nContent-Range: bytes 5-{}/{len}", len - 1)
        }),
        ("status 503", |_| "503 Busy".to_owned()),
    ];
    for (why, head) in bad {
        let served = bytes.clone();
        let server = TestServer::plain(move |request| {
            let (first, end) = asked_of(request, served.len());
            if first == 0 {
                let mut reply = head_206(served.len(), (0, end));
                reply.extend_from_slice(&served[..end]);
                return Reply::Send(reply);
            }
            // Its body would come for a minute.
            let head = format!(
                "HTTP/1.1 {}\r\nConnection: close\r\n\r\n",
                head(served.len())
            );
            let mut pieces = vec![(Duration::ZERO, head.into_bytes())];
            pieces.resize(6000, (Duration::from_millis(10), vec![0; 1 << 10]));
            Reply::Pieces(pieces)
        });
        let resource = start(&server, "/clip.webm");
        assert!(comes(&resource, &bytes, 0), "{why}");
        assert!(!comes(&resource, &bytes, 18 * MB), "{why}");
        let failed = Some(MediaError::Network(why.to_owned()));
        assert_eq!(resource.failed(), failed);
        // It is not waited for: its connection goes.
        let deadline = Instant::now() + Duration::from_secs(20);
        while server.open() > 0 {
            assert!(Instant::now() < deadline, "{why}");
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}

#[test]
fn a_fetch_gone_silent_does_not_hold_up_another_track() {
    const PIECE: usize = 64 << 10;
    let bytes = Arc::new(data(40 * MB));
    let served = bytes.clone();
    let server = TestServer::plain(move |request| {
        let (first, end) = asked_of(request, served.len());
        let mut some = head_206(served.len(), (first, end));
        some.extend_from_slice(&served[first..first + PIECE]);
        let rest = served[first + PIECE..end].to_vec();
        Reply::Pieces(vec![
            (Duration::ZERO, some),
            (Duration::from_secs(300), rest),
        ])
    });
    let resource = start(&server, "/apart.mp4");
    let mut reader = resource.reader();
    let places = [0, 20 * MB, PIECE, 20 * MB + PIECE];
    let (say, told) = std::sync::mpsc::channel();
    let all = bytes.clone();
    std::thread::spawn(move || {
        for at in places {
            let mut read = vec![0; PIECE];
            let came = (reader.seek(SeekFrom::Start(at as u64)))
                .and_then(|_| reader.read_exact(&mut read))
                .is_ok();
            let _ = say.send(came && read == all[at..at + PIECE]);
        }
    });
    // The network waits a minute for a silent server.
    for at in places {
        assert_eq!(told.recv_timeout(Duration::from_secs(20)), Ok(true), "{at}");
    }
    let wanted = places.map(|at| asked(at as u64));
    assert_eq!(ranges_asked(&server), wanted);
}

#[test]
fn a_place_no_file_has_is_not_asked_for() {
    // Its length is not said.
    let server = TestServer::plain(|request| match asked_of(request, 1 << 30).0 {
        0 => Reply::with_fields(206, &[("Content-Range", "bytes 0-9/*")], b"0123456789"),
        _ => Reply::Hang,
    });
    let resource = start(&server, "/clip.mp4");
    let mut reader = resource.reader();
    let mut read = [0; 10];
    reader.read_exact(&mut read).expect("the start");
    for at in [u64::MAX, u64::MAX - 1, u64::MAX - MEDIA_RANGE] {
        reader.seek(SeekFrom::Start(at)).expect("a place");
        let kind = reader.read(&mut read).map_err(|error| error.kind());
        assert_eq!(kind, Err(std::io::ErrorKind::InvalidInput), "{at}");
    }
    let near = |range: &String| range.len() < 30;
    assert!(ranges_asked(&server).iter().all(near));
    reader.seek(SeekFrom::Start(0)).expect("the start");
    reader.read_exact(&mut read).expect("still held");
    assert_eq!(&read, b"0123456789");
}

#[test]
fn a_pipeline_tells_that_its_picture_is_back_after_a_change_of_speed() {
    // A paused video's page may draw while there is none, and would show
    // nothing for good.
    use crate::playback::pipeline::{ElementSound, Pipeline, Report};
    let clip = include_bytes!("../../../media/fixtures/clip-video.webm");
    let server = TestServer::plain(move |request| slow_206(clip, request, Duration::ZERO));
    let (say, told) = std::sync::mpsc::channel();
    let tell = Box::new(move |report| {
        let _ = say.send(report);
    });
    let resource = start(&server, "/clip");
    let pipeline = Pipeline::start(
        resource,
        media::Hint::default(),
        tell,
        Arc::<ElementSound>::default(),
        None,
        |_| {},
    );
    let hears = |what: fn(&Report) -> bool| {
        while !what(&told.recv_timeout(Duration::from_secs(20)).expect("told")) {}
    };
    hears(|report| matches!(report, Report::Ready(_)));
    pipeline.set_rate(2.0);
    hears(|report| matches!(report, Report::Seeked(0, _)));
    assert!(pipeline.has_picture());
}

/// `clip.mp4` with its tables after its samples, those padded to `len`
/// bytes of file; behind the head of a 200, which says a length or not.
fn tables_last(len: usize, says: bool) -> Vec<u8> {
    let clip = include_bytes!("../../../media/fixtures/clip.mp4");
    let (mut boxes, mut at) = (std::collections::HashMap::new(), 0);
    while at < clip.len() {
        let size = u32::from_be_bytes(clip[at..at + 4].try_into().expect("a size")) as usize;
        boxes.insert(&clip[at + 4..at + 8], (at, &clip[at..at + size]));
        at += size;
    }
    let (_, ftyp) = boxes[&b"ftyp"[..]];
    let (was, mdat) = boxes[&b"mdat"[..]];
    let mut moov = boxes[&b"moov"[..]].1.to_vec();
    // Its chunks' places, moved with them.
    for table in 0..moov.len() - 4 {
        if &moov[table..table + 4] == b"stco" {
            let number = |at: usize| u32::from_be_bytes(moov[at..at + 4].try_into().expect("four"));
            let places: Vec<u32> = (0..number(table + 8) as usize)
                .map(|i| number(table + 12 + 4 * i) + ftyp.len() as u32 - was as u32)
                .collect();
            for (i, place) in places.iter().enumerate() {
                moov[table + 12 + 4 * i..][..4].copy_from_slice(&place.to_be_bytes());
            }
        }
    }
    let samples = len - ftyp.len() - moov.len();
    let said = if says {
        format!("Content-Length: {len}")
    } else {
        format!("Transfer-Encoding: chunked\r\n\r\n{len:x}")
    };
    // A chunked body's one chunk begins after the line that says its length.
    let between = if says { "\r\n\r\n" } else { "\r\n" };
    let mut reply =
        format!("HTTP/1.1 200 OK\r\nContent-Type: video/mp4\r\n{said}{between}").into_bytes();
    let end = reply.len() + ftyp.len() + samples;
    reply.extend_from_slice(ftyp);
    reply.extend_from_slice(&(samples as u32).to_be_bytes());
    reply.extend_from_slice(&mdat[4..]);
    reply.resize(end, 0);
    reply.extend_from_slice(&moov);
    if !says {
        reply.extend_from_slice(b"\r\n0\r\n\r\n");
    }
    reply
}

/// What a pipeline tells first of `reply`, its head aside: that it can play
/// (`None`), or why not; how often it was asked for, and the most bytes held.
/// The network takes `limit` bytes of a body.
fn opens(reply: Reply, limit: usize) -> (Option<u16>, usize, usize) {
    use crate::playback::pipeline::{ElementSound, Pipeline, Report};
    let server = TestServer::plain(move |_| reply.clone());
    let (say, told) = std::sync::mpsc::channel();
    let tell = Box::new(move |report| drop(say.send(report)));
    let mut config = Config::default();
    config.limits.body_bytes = limit;
    let clip = Request::get(server.url("/clip.mp4"), Destination::Video);
    let resource = MediaResource::start(Arc::new(Client::new(config)), clip);
    let held = resource.holds();
    let sound = Arc::<ElementSound>::default();
    let hint = media::Hint::default();
    let _pipeline = Pipeline::start(resource, hint, tell, sound, None, |_| {});
    let mut most = 0;
    let deadline = std::time::Instant::now() + Duration::from_secs(60);
    loop {
        most = most.max(held());
        match told.recv_timeout(Duration::from_millis(2)) {
            Ok(Report::Ready(_)) => return (None, server.requests().len(), most),
            Ok(Report::Failed(why)) => return (Some(why.code), server.requests().len(), most),
            _ => assert!(std::time::Instant::now() < deadline, "neither"),
        }
    }
}

#[test]
fn an_mp4_whose_tables_come_last_plays_from_a_server_without_ranges() {
    // The rest comes once its start was looked at. Its length is said, or
    // known once all of it is held.
    for says in [true, false] {
        let mut first = tables_last(1_500_000, says);
        let rest = first.split_off(1_200_000);
        let mut pieces = vec![(Duration::ZERO, first)];
        pieces.push((Duration::from_millis(300), rest));
        let (failed, asked, _) = opens(Reply::Pieces(pieces), BODY_LIMIT);
        assert_eq!((failed, asked), (None, 1), "said: {says}");
    }
}

#[test]
fn such_an_mp4_past_the_buffer_fails_with_no_more_held() {
    let len = MAX_MEDIA_BUFFER + (8 << 20);
    // Refused by the network, or by its length where that would take it.
    for (says, limit) in [(true, BODY_LIMIT), (false, BODY_LIMIT), (true, 2 * len)] {
        let (failed, asked, most) = opens(Reply::Send(tables_last(len, says)), limit);
        assert_eq!((failed, asked), (Some(4), 1), "said: {says}, {limit}");
        assert!(most <= MAX_MEDIA_BUFFER + (2 << 20), "{most}");
    }
}

#[test]
fn an_element_gone_ends_its_wait_for_the_tables() {
    use crate::playback::pipeline::{ElementSound, Pipeline};
    // The server says more than it sends, and keeps the connection.
    let mut reply = tables_last(3 << 20, true);
    reply.truncate(2 << 20);
    let server = TestServer::plain(move |_| Reply::Send(reply.clone()));
    let resource = start(&server, "/clip.mp4");
    let held = resource.holds();
    let (say, told) = std::sync::mpsc::channel();
    let tell = Box::new(move |report| drop(say.send(report)));
    let sound = Arc::<ElementSound>::default();
    let hint = media::Hint::default();
    let pipeline = Pipeline::start(resource, hint, tell, sound, None, |_| {});
    told.recv_timeout(Duration::from_secs(20))
        .expect("its head");
    assert!(pipeline.decoding() && held() > 0);
    drop(pipeline);
    // Its thread ends, and what it told by, and the resource with it.
    while told.recv_timeout(Duration::from_secs(20)).is_ok() {}
    assert_eq!(
        told.try_recv().expect_err("no more"),
        std::sync::mpsc::TryRecvError::Disconnected
    );
}

/// A server of `bytes`, the first hundred, then the rest: by a range, or the
/// whole again. After `/first?`, `/rest?` or `/each?` in its path comes where
/// it sends who asks for the one, the other, or either.
fn in_two(bytes: &[u8], whole: bool) -> TestServer {
    let bytes = bytes.to_vec();
    TestServer::plain(move |request| {
        let (first, end) = asked_of(request, bytes.len());
        let sent = match request.target.split_once('?') {
            Some(("/first", to)) if first == 0 => Some(to),
            Some(("/rest", to)) if first > 0 => Some(to),
            Some(("/each", to)) => Some(to),
            _ => None,
        };
        if let Some(to) = sent {
            let fields = [("Location", to), ("Access-Control-Allow-Origin", "*")];
            return Reply::with_fields(302, &fields, b"");
        }
        let any = ("Access-Control-Allow-Origin", "*");
        if whole && first > 0 {
            return Reply::with_fields(200, &[any], &bytes);
        }
        let end = if first == 0 { 100 } else { end };
        let range = format!("bytes {first}-{}/{}", end - 1, bytes.len());
        Reply::with_fields(206, &[any, ("Content-Range", &range)], &bytes[first..end])
    })
}

#[test]
fn what_follows_the_first_answer_is_as_readable_and_of_its_origin() {
    let bytes = data(4000);
    let mut wrong = Vec::new();
    for whole in [false, true] {
        let [page, other, third] = [(); 3].map(|()| in_two(&bytes, whole));
        let own = page.url("/clip").to_string();
        let there = other.url("/clip").to_string();
        let back = other.url(&format!("/each?{own}")).to_string();
        for (name, server, path, cors, comes) in [
            (
                "the page's, then another's",
                &page,
                format!("/rest?{there}"),
                false,
                false,
            ),
            (
                "another's, then a third's",
                &third,
                format!("/rest?{there}"),
                false,
                false,
            ),
            (
                "another's, then the page's",
                &third,
                format!("/rest?{own}"),
                false,
                false,
            ),
            (
                "the page's, unreadable at first",
                &page,
                format!("/first?{back}"),
                false,
                false,
            ),
            ("another's", &other, "/clip".to_owned(), false, true),
            (
                "sent to another each time",
                &page,
                format!("/each?{there}"),
                false,
                true,
            ),
            (
                "another's by CORS",
                &page,
                format!("/rest?{there}"),
                true,
                true,
            ),
        ] {
            let mut request = Request::get(server.url(&path), Destination::Video);
            if cors {
                request = request.with_cors(net::Credentials::SameOrigin);
            }
            request.origin = Some(page.url("/").origin());
            let resource = MediaResource::start(Arc::new(Client::default()), request);
            let mut all = Vec::new();
            let read = resource.reader().read_to_end(&mut all);
            let joined = read.is_ok() && all == bytes;
            let apart = read.is_err() && resource.held() == [(0, 100)];
            if !(if comes { joined } else { apart }) {
                wrong.push(format!("{name}, whole: {whole}: {read:?}"));
            }
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}
