//! The network service through a renderer's link (M34.1, D31): fetches,
//! streamed and whole, cookies, cancellation, violations, and every check
//! a renderer's word meets.

use std::sync::{Arc, Mutex, mpsc};
use std::thread;
use std::time::Duration;

use net::cookies::Context;
use net::test_server::{Reply, TestServer};
use net::{
    Client, Delivery, Destination, NetworkError, Origin, Partition, Referrer, Request,
    ResponseType, Url,
};

use super::network::{
    FrameGrant, Grants, Lock, MAX_RENDERER_STREAMS, MOST_UNTAKEN_OF_STREAM, NO_STREAM,
    NetworkService,
};
use crate::ipc::{self, Sender, ToBrowser, ToRenderer};
use crate::loader::{Cookies, Fetcher};
use crate::renderer::link::{Link, RemoteCookies, RemoteFetcher};

/// What a renderer is ended for that flags a fetch not `EventSource`'s.
const NO_EVENTS: &str = "a lasting fetch that is no event stream's";

const WAIT: Duration = Duration::from_secs(20);

/// A body longer than the longest message.
const BIG: usize = ipc::MAX_MESSAGE + (1 << 20);

/// A renderer's link to a browser's network service over pipes in memory,
/// renderer 1 locked to `lock`, its frame 7 of `grant`; and where the
/// browser says why it would kill the renderer.
struct Wired {
    link: Arc<Link>,
    grants: Arc<Grants>,
    service: Arc<NetworkService>,
    bad: mpsc::Receiver<String>,
}

fn wired(lock: Lock, grant: FrameGrant) -> Wired {
    let grants = Grants::new();
    assert!(grants.set_lock(1, lock));
    grants.grant_frame(1, 7, grant);
    let service = NetworkService::new(Client::default(), grants.clone());
    let ((browser_in, browser_out), (renderer_in, renderer_out)) = ipc::duplex();
    let reply = Sender::<ToRenderer>::new(browser_out);
    let (said, bad) = mpsc::channel();
    let serving = service.clone();
    ipc::spawn_reader::<ToBrowser, _>(
        "test-browser",
        browser_in,
        move |message| match serving.serve(1, message, &reply) {
            Ok(None) => {}
            Ok(Some(other)) => panic!("not the network's: {other:?}"),
            Err(why) => {
                let _ = said.send(why);
            }
        },
        |_| {},
    )
    .expect("a thread");
    let link = Link::new(Sender::new(renderer_out));
    let routing = link.clone();
    ipc::spawn_reader::<ToRenderer, _>(
        "test-renderer",
        renderer_in,
        move |message| {
            let left = routing.route(message).expect("routed");
            assert!(left.is_none(), "{left:?}");
        },
        |_| {},
    )
    .expect("a thread");
    Wired {
        link,
        grants,
        service,
        bad,
    }
}

fn site_of(server: &TestServer) -> Lock {
    Lock::of(&server.url("/"))
}

fn top(server: &TestServer) -> FrameGrant {
    FrameGrant {
        top: server.url("/").origin(),
        cross_site: false,
    }
}

/// A request of the page at `server`'s root for `url`, as a document
/// asks: of its origin.
fn of_page(server: &TestServer, url: Url, destination: Destination) -> Request {
    let mut request = Request::get(url, destination);
    request.origin = Some(server.url("/").origin());
    request
}

fn serve(script: impl Fn(&str) -> Option<Reply> + Send + Sync + 'static) -> TestServer {
    TestServer::plain(move |request| {
        script(&request.target).unwrap_or_else(|| Reply::with_fields(404, &[], b""))
    })
}

#[test]
fn a_renderer_fetches_through_the_browser() {
    let server = serve(|path| match path {
        "/a.css" => Some(Reply::with_fields(
            200,
            &[("Content-Type", "text/css"), ("Set-Cookie", "s=1")],
            b"p { color: red }",
        )),
        "/big" => Some(Reply::ok("text/plain", &vec![b'x'; BIG])),
        _ => None,
    });
    let wired = wired(site_of(&server), top(&server));
    let fetcher = RemoteFetcher::new(wired.link.clone(), 7);
    let mut request = Request::get(server.url("/a.css"), Destination::Style);
    request.origin = Some(server.url("/").origin());
    let response = fetcher.fetch(&request).expect("fetched");
    assert_eq!(response.status, 200);
    assert_eq!(response.body, b"p { color: red }");
    assert_eq!(response.headers.get(b"Set-Cookie"), None, "the jar's alone");
    // The jar kept it, in the browser.
    let kept = wired.service.jar().lock().expect("a jar").header(
        &server.url("/"),
        net::cookies::Api::Http,
        Context::SAME_SITE,
        std::time::SystemTime::now(),
    );
    assert_eq!(kept.as_deref(), Some(&b"s=1"[..]));

    // A body longer than a message comes in pieces, whole or streamed
    // (a navigation's).
    let big = of_page(&server, server.url("/big"), Destination::Empty);
    assert_eq!(fetcher.fetch(&big).expect("fetched").body.len(), BIG);
    let mut heads = 0;
    let mut pieces = Vec::new();
    let navigation = Request::get(server.url("/big"), Destination::Document);
    let streamed = fetcher
        .fetch_streaming(&navigation, &mut |delivery| match delivery {
            Delivery::Head(head) => {
                heads += 1;
                assert_eq!(head.status, 200);
            }
            Delivery::Body(bytes) => pieces.push(bytes.len()),
        })
        .expect("fetched");
    assert_eq!(heads, 1);
    assert_eq!(pieces.iter().sum::<usize>(), BIG);
    assert!(streamed.body.is_empty());
    assert!(wired.bad.try_recv().is_err());
}

#[test]
fn document_cookie_is_read_and_written_in_the_browser() {
    let server = serve(|_| None);
    let wired = wired(site_of(&server), top(&server));
    let cookies = RemoteCookies::new(wired.link.clone(), 7);
    let url = server.url("/page.html");
    cookies.set_script_cookie(b"a=1", &url, Context::SAME_SITE);
    cookies.set_script_cookie(b"b=2; HttpOnly", &url, Context::SAME_SITE);
    assert_eq!(
        cookies.script_cookies(&url, Context::SAME_SITE).as_deref(),
        Some(&b"a=1"[..])
    );
    assert!(wired.bad.try_recv().is_err());
}

#[test]
fn a_fetch_is_cancelled_when_it_is_aborted() {
    let (release, released) = mpsc::channel::<()>();
    let released = Arc::new(Mutex::new(released));
    let server = TestServer::plain(move |_| {
        let _ = released
            .lock()
            .expect("held")
            .recv_timeout(Duration::from_secs(30));
        Reply::ok("text/plain", b"late")
    });
    let wired = wired(site_of(&server), top(&server));
    let fetcher = RemoteFetcher::new(wired.link.clone(), 7);
    let request = of_page(&server, server.url("/slow"), Destination::Empty);
    let abort = request.abort.clone();
    let fetching = thread::spawn(move || fetcher.fetch(&request).map(|r| r.status));
    thread::sleep(Duration::from_millis(100));
    abort.abort();
    let result = fetching.join().expect("joined");
    assert!(matches!(result, Err(NetworkError::Aborted)), "{result:?}");
    // The browser was told, and let go of it.
    let began = std::time::Instant::now();
    while wired.service.in_flight(1) > 0 && began.elapsed() < WAIT {
        thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(wired.service.in_flight(1), 0);
    drop(release);
}

#[test]
fn a_fetch_numbered_again_while_in_flight_kills_the_renderer() {
    let (release, released) = mpsc::channel::<()>();
    let released = Arc::new(Mutex::new(released));
    let server = TestServer::plain(move |_| {
        let _ = released
            .lock()
            .expect("held")
            .recv_timeout(Duration::from_secs(30));
        Reply::ok("text/plain", b"late")
    });
    let wired = wired(site_of(&server), top(&server));
    for _ in 0..2 {
        wired
            .link
            .send(&ToBrowser::Fetch {
                id: 5,
                frame: 7,
                streamed: false,
                request: Box::new(of_page(&server, server.url("/slow"), Destination::Empty)),
            })
            .expect("sent");
    }
    assert_eq!(killed_for(&wired), "fetch 5 again");
    drop(release);
}

#[test]
fn a_policys_violations_come_back_to_the_renderer() {
    let server = serve(|_| Some(Reply::ok("text/plain", b"x")));
    let wired = wired(site_of(&server), top(&server));
    let fetcher = RemoteFetcher::new(wired.link.clone(), 7);
    let page = server.url("/");
    let mut headers = net::HeaderList::new();
    headers.append(b"Content-Security-Policy", b"connect-src 'none'");
    let csp = net::csp::Csp::from_headers(&headers, &page).with_sink();
    let request = of_page(&server, server.url("/data"), Destination::Empty).with_csp(csp.clone());
    let result = fetcher.fetch(&request);
    assert!(matches!(result, Err(NetworkError::Csp(_))), "{result:?}");
    let violations = csp.take_violations();
    assert_eq!(violations.len(), 1, "{violations:?}");
    assert_eq!(violations[0].directive, "connect-src");
}

#[test]
fn an_opaque_response_keeps_its_body_only_if_blocking_lets_it() {
    let server = serve(|path| match path {
        "/page.html" => Some(Reply::ok("text/html", b"<!doctype html><p>secret")),
        "/data.json" => Some(Reply::ok("application/json", b"{\"secret\": 1}")),
        "/script.js" => Some(Reply::ok("text/javascript", b"var x = 1;")),
        "/pixel" => Some(Reply::ok("image/png", b"\x89PNG\r\n\x1a\nrest")),
        _ => None,
    });
    // The renderer is of another site than the server's: its requests are
    // no-cors and cross-origin.
    let other = Url::parse("http://other.test/").expect("a URL");
    let wired = wired(
        Lock::of(&other),
        FrameGrant {
            top: other.origin(),
            cross_site: false,
        },
    );
    let fetcher = RemoteFetcher::new(wired.link.clone(), 7);
    let get = |path: &str, destination| {
        let mut request = Request::get(server.url(path), destination);
        request.origin = Some(other.origin());
        fetcher.fetch(&request).expect("fetched")
    };
    let page = get("/page.html", Destination::Image);
    assert_eq!(page.response_type, ResponseType::Opaque);
    assert!(page.body.is_empty(), "HTML blocked");
    assert_eq!(page.headers.len(), 1, "its type alone");
    assert!(get("/data.json", Destination::Script).body.is_empty());
    assert_eq!(get("/script.js", Destination::Script).body, b"var x = 1;");
    assert_eq!(get("/pixel", Destination::Image).body.len(), 12);
    assert!(wired.bad.try_recv().is_err());
}

/// The reason the browser gave for killing the renderer.
fn killed_for(wired: &Wired) -> String {
    wired.bad.recv_timeout(WAIT).expect("a bad message")
}

#[test]
fn what_a_renderer_may_not_ask_for_kills_it() {
    let server = serve(|_| Some(Reply::ok("text/plain", b"x")));
    let other = Url::parse("http://victim.test/").expect("a URL");
    let wired = wired(site_of(&server), top(&server));
    let send = |message: ToBrowser| wired.link.send(&message).expect("sent");
    let request = |url: Url| of_page(&server, url, Destination::Empty);

    send(ToBrowser::Fetch {
        id: 1,
        frame: 8,
        streamed: false,
        request: Box::new(request(server.url("/"))),
    });
    assert_eq!(killed_for(&wired), "frame 8 is not renderer 1's");

    let mut claimed = request(other.clone());
    claimed.origin = Some(other.origin());
    send(ToBrowser::Fetch {
        id: 2,
        frame: 7,
        streamed: false,
        request: Box::new(claimed),
    });
    assert_eq!(killed_for(&wired), "a request of http://victim.test");

    let mut partitioned = request(server.url("/"));
    partitioned.partition = Some(Partition {
        top: other.origin(),
        cross_site: true,
    });
    send(ToBrowser::Fetch {
        id: 3,
        frame: 7,
        streamed: false,
        request: Box::new(partitioned),
    });
    assert_eq!(
        killed_for(&wired),
        "a request in the partition of http://victim.test"
    );

    let mut initiated = request(server.url("/"));
    initiated.initiator = Some(net::Initiator {
        url: other.clone(),
        address_space: net::AddressSpace::Public,
        origin: other.origin(),
        refers: true,
    });
    send(ToBrowser::Fetch {
        id: 4,
        frame: 7,
        streamed: false,
        request: Box::new(initiated),
    });
    assert_eq!(
        killed_for(&wired),
        "a request initiated by http://victim.test"
    );

    let mut asking = request(server.url("/"));
    asking.local_network = Some(net::LocalNetworkAccess {
        origin: other.origin(),
        local: true,
        loopback: true,
    });
    send(ToBrowser::Fetch {
        id: 5,
        frame: 7,
        streamed: false,
        request: Box::new(asking),
    });
    assert_eq!(
        killed_for(&wired),
        "local network access for http://victim.test"
    );

    // No origin, or a navigation's mode, is the user's own load, which
    // the fetch would not filter; and only a navigation is streamed.
    send(ToBrowser::Fetch {
        id: 6,
        frame: 7,
        streamed: false,
        request: Box::new(Request::get(other.clone(), Destination::Empty)),
    });
    assert_eq!(killed_for(&wired), "a request of no origin");
    let mut navigating = request(other.clone());
    navigating.mode = net::Mode::Navigate;
    send(ToBrowser::Fetch {
        id: 7,
        frame: 7,
        streamed: true,
        request: Box::new(navigating),
    });
    assert_eq!(killed_for(&wired), "a fetch in a navigation's mode");
    send(ToBrowser::Fetch {
        id: 8,
        frame: 7,
        streamed: true,
        request: Box::new(request(server.url("/"))),
    });
    assert_eq!(killed_for(&wired), NO_STREAM);
    send(ToBrowser::Fetch {
        id: 9,
        frame: 7,
        streamed: false,
        request: Box::new(Request::get(server.url("/"), Destination::Document)),
    });
    assert_eq!(killed_for(&wired), NO_STREAM);

    // An event stream is `EventSource`'s request, streamed, and no other:
    // a whole response is filtered, a streamed one is not.
    let lasting = |change: fn(&mut Request)| {
        let mut request = request(other.clone());
        request.mode = net::Mode::Cors;
        request.lasting = true;
        change(&mut request);
        Box::new(request)
    };
    type Change = (bool, fn(&mut Request), &'static str);
    let changes: [Change; 7] = [
        (false, |_| {}, NO_STREAM),
        (true, |request| request.mode = net::Mode::NoCors, NO_EVENTS),
        (
            true,
            |request| request.destination = Destination::Image,
            NO_EVENTS,
        ),
        (
            true,
            |request| request.method = net::Method::POST,
            NO_EVENTS,
        ),
        (
            true,
            |request| request.body = Some(b"x".to_vec()),
            NO_EVENTS,
        ),
        // The flag lets a field by no preflight but `EventSource`'s own.
        (
            true,
            |request| request.headers.append(b"X-Any", b"1"),
            "the field X-Any on an event stream",
        ),
        (
            true,
            |request| request.headers.append(b"Accept", b"text/html"),
            "the field Accept on an event stream",
        ),
    ];
    for (id, (streamed, change, why)) in (10..).zip(changes) {
        send(ToBrowser::Fetch {
            id,
            frame: 7,
            streamed,
            request: lasting(change),
        });
        assert_eq!(killed_for(&wired), why, "fetch {id}");
    }

    send(ToBrowser::Cookies {
        call: 1,
        frame: 7,
        url: other.clone(),
        context: Context::SAME_SITE,
    });
    assert_eq!(
        killed_for(&wired),
        "the cookies of http://victim.test/, not of its site"
    );
    send(ToBrowser::SetCookie {
        frame: 7,
        url: other,
        value: ipc::Bytes(b"a=1".to_vec()),
        context: Context::SAME_SITE,
    });
    assert_eq!(
        killed_for(&wired),
        "the cookies of http://victim.test/, not of its site"
    );
    assert!(wired.grants.set_lock(1, site_of(&server)), "the lock stays");
    assert!(!wired.grants.set_lock(1, Lock::File), "and is not changed");
}

#[test]
fn the_browser_decides_the_partition_and_drops_a_referrer_of_another_site() {
    let server = serve(|_| Some(Reply::ok("text/plain", b"x")));
    let top_url = Url::parse("http://top.test/").expect("a URL");
    // Frame 7 is of the server's site, framed under another.
    let wired = wired(
        site_of(&server),
        FrameGrant {
            top: top_url.origin(),
            cross_site: true,
        },
    );
    let fetcher = RemoteFetcher::new(wired.link.clone(), 7);
    let mut request = of_page(&server, server.url("/x"), Destination::Empty);
    request.partition = Some(Partition {
        top: top_url.origin(),
        cross_site: false,
    });
    request.referrer = Referrer::Url(Box::new(
        Url::parse("http://victim.test/secret").expect("a URL"),
    ));
    let response = fetcher.fetch(&request).expect("fetched");
    assert_eq!(response.status, 200);
    let sent = server.requests();
    assert_eq!(sent[0].header("Referer"), None, "the referrer dropped");
    assert!(wired.bad.try_recv().is_err());
    let file = of_page(
        &server,
        Url::parse("file:///C:/Windows/win.ini").expect("a URL"),
        Destination::Empty,
    );
    assert_eq!(
        fetcher.fetch(&file).map(|r| r.status),
        Err(NetworkError::Refused("file".into()))
    );
    let _ = Origin::new_opaque();
}

#[test]
fn the_devtools_panels_renderer_fetches_nothing() {
    let server = serve(|_| Some(Reply::ok("text/plain", b"x")));
    let panel = Url::parse(devtools::PANEL_URL).expect("a URL");
    let wired = wired(
        Lock::of(&panel),
        FrameGrant {
            top: panel.origin(),
            cross_site: false,
        },
    );
    let fetcher = RemoteFetcher::new(wired.link.clone(), 7);
    for url in [server.url("/"), Url::parse("data:,x").expect("a URL")] {
        let mut request = Request::get(url, Destination::Empty);
        request.origin = Some(panel.origin());
        assert_eq!(
            fetcher.fetch(&request).map(|r| r.status),
            Err(NetworkError::Refused("devtools".into()))
        );
    }
    assert!(server.requests().is_empty());
}

#[test]
fn an_engine_fetches_and_reaches_its_cookies_through_the_browser() {
    let server = serve(|path| match path {
        "/page.html" => Some(Reply::with_fields(
            200,
            &[
                ("Content-Type", "text/html"),
                ("Set-Cookie", "a=1"),
                ("Set-Cookie", "h=secret; HttpOnly"),
            ],
            b"<script>console.log(document.cookie, navigator.cookieEnabled); \
              document.cookie = 'b=2; Path=/'; document.cookie = 'h=evil'; \
              document.cookie = 'x=1; HttpOnly'; document.cookie = 'a=; Max-Age=0'; \
              console.log(document.cookie)</script>",
        )),
        "/next.html" => Some(Reply::ok("text/html", b"<p>next</p>")),
        _ => None,
    });
    let wired = wired(site_of(&server), top(&server));
    let mut tab = crate::testing::Tab::new();
    tab.engine.set_scripting(true);
    tab.engine.set_remote_network(
        Arc::new(RemoteFetcher::new(wired.link.clone(), 7)),
        Arc::new(RemoteCookies::new(wired.link.clone(), 7)),
    );
    tab.engine.navigate(server.url("/page.html"));
    let lines = tab.run_until(|lines| lines.len() >= 2);
    assert_eq!(lines, ["a=1 true", "b=2"], "as in one process");
    let next = server.url("/next.html");
    tab.engine.navigate(next.clone());
    tab.wait_until(|engine| {
        engine.url() == Some(&next) && engine.load_state() == &crate::LoadState::Loaded
    });
    let sent = server
        .requests()
        .into_iter()
        .rev()
        .find(|request| request.target == "/next.html")
        .and_then(|request| request.header("Cookie").map(str::to_owned));
    assert_eq!(sent.as_deref(), Some("h=secret; b=2"));
    assert!(wired.bad.try_recv().is_err());
}

#[test]
fn an_event_stream_comes_through_the_browser_as_it_is_sent() {
    // The stream does not end while the test runs: what the page has, it
    // had as it came.
    let head = |fields: &str| format!("HTTP/1.1 200 OK\r\n{fields}\r\n").into_bytes();
    let server = serve(move |path| match path {
        "/page.html" => Some(Reply::ok(
            "text/html",
            b"<!doctype html><script>\
              const s = new EventSource('/events'); \
              s.onmessage = e => console.log(e.data);</script>",
        )),
        "/events" => Some(Reply::Pieces(vec![
            (
                Duration::ZERO,
                head("Content-Type: text/event-stream\r\nContent-Length: 1000\r\n"),
            ),
            (Duration::ZERO, b"data: one\n\n".to_vec()),
            (Duration::from_millis(50), b"data: two\n\n".to_vec()),
        ])),
        _ => None,
    });
    let wired = wired(site_of(&server), top(&server));
    let mut tab = behind(&wired);
    tab.engine.navigate(server.url("/page.html"));
    let lines = tab.run_until(|lines| {
        if let Ok(why) = wired.bad.try_recv() {
            panic!("the renderer is ended: {why}");
        }
        lines.len() >= 2
    });
    assert_eq!(lines, ["one", "two"]);
}

/// A request for an event stream of `server`'s, as `EventSource` makes
/// it.
fn stream_of(server: &TestServer, path: &str) -> Request {
    let mut request = of_page(server, server.url(path), Destination::Empty);
    request.mode = net::Mode::Cors;
    request.headers.append(b"Accept", b"text/event-stream");
    request.headers.append(b"Last-Event-ID", b"7");
    request.lasting = true;
    request
}

/// Asks for such a stream as the renderer's fetch `id`, as a renderer
/// does that takes nothing and gives nothing up.
fn ask_for_stream(wired: &Wired, server: &TestServer, id: u64) {
    let fetch = ToBrowser::Fetch {
        id: 1000 + id,
        frame: 7,
        streamed: true,
        request: Box::new(stream_of(server, "/events")),
    };
    wired.link.send(&fetch).expect("sent");
}

/// A server of an event stream that sends `body` and never ends.
fn endless(body: Vec<u8>) -> TestServer {
    serve(move |path| match path {
        "/events" => {
            let head = "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\n\
                        Content-Length: 1000000000\r\n\r\n";
            Some(Reply::Pieces(vec![
                (Duration::ZERO, head.as_bytes().to_vec()),
                (Duration::ZERO, body.clone()),
            ]))
        }
        "/page.html" => Some(Reply::ok(
            "text/html",
            b"<!doctype html><script>new EventSource('/events')</script>",
        )),
        "/next.html" => Some(Reply::ok("text/html", b"next")),
        _ => None,
    })
}

/// Waits until renderer 1 has `count` fetches in flight.
#[track_caller]
fn wait_for_flights(wired: &Wired, count: usize) {
    let began = std::time::Instant::now();
    while wired.service.in_flight(1) != count {
        assert!(
            began.elapsed() < WAIT,
            "{} in flight, not {count}",
            wired.service.in_flight(1)
        );
        thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn a_renderer_that_takes_nothing_of_an_event_stream_is_sent_no_more() {
    const ALL: usize = 32 << 20;
    let server = endless(vec![b'x'; ALL]);
    let wired = wired(site_of(&server), top(&server));
    let fetcher = RemoteFetcher::new(wired.link.clone(), 7);
    let request = stream_of(&server, "/events");
    let abort = request.abort.clone();
    let (go_on, may_go_on) = mpsc::channel::<()>();
    let (took, taken) = mpsc::channel();
    let fetching = thread::spawn(move || {
        let mut waited = false;
        let _ = fetcher.fetch_streaming(&request, &mut |delivery| {
            if let Delivery::Body(bytes) = delivery {
                if !std::mem::replace(&mut waited, true) {
                    let _ = may_go_on.recv();
                }
                let _ = took.send(bytes.len());
            }
        });
    });
    let began = std::time::Instant::now();
    while wired.service.untaken(1) <= MOST_UNTAKEN_OF_STREAM {
        assert!(began.elapsed() < WAIT, "it is sent as much as may wait");
        thread::sleep(Duration::from_millis(5));
    }
    // Were it sent more, it would be by now.
    thread::sleep(Duration::from_millis(300));
    let most = MOST_UNTAKEN_OF_STREAM + (1 << 20);
    assert!(wired.service.untaken(1) <= most, "and no more");
    go_on.send(()).expect("waited for");
    let mut sum = 0;
    while sum < ALL {
        sum += taken
            .recv_timeout(WAIT)
            .expect("the rest comes as it is taken");
    }
    assert_eq!(sum, ALL);
    abort.abort();
    fetching.join().expect("joined");
    assert!(wired.bad.try_recv().is_err());
}

#[test]
fn a_renderer_has_so_many_event_streams_and_other_fetches_besides() {
    let server = endless(Vec::new());
    let wired = wired(site_of(&server), top(&server));
    for id in 0..MAX_RENDERER_STREAMS as u64 {
        ask_for_stream(&wired, &server, id);
    }
    wait_for_flights(&wired, MAX_RENDERER_STREAMS);
    let fetcher = RemoteFetcher::new(wired.link.clone(), 7);
    let one_more = fetcher.fetch_streaming(&stream_of(&server, "/events"), &mut |_| {});
    assert!(
        matches!(one_more, Err(NetworkError::Refused(_))),
        "{one_more:?}"
    );
    wired.service.renderer_gone(1);
    wait_for_flights(&wired, 0);
}

#[test]
fn a_quiet_event_stream_ends_with_its_frame_its_renderer_and_its_page() {
    let server = endless(Vec::new());
    let wired = wired(site_of(&server), top(&server));
    ask_for_stream(&wired, &server, 0);
    wait_for_flights(&wired, 1);
    wired.service.end_streams(1, &[8]);
    thread::sleep(Duration::from_millis(100));
    assert_eq!(wired.service.in_flight(1), 1, "another frame's");
    wired.service.end_streams(1, &[7]);
    wait_for_flights(&wired, 0);
    ask_for_stream(&wired, &server, 1);
    wait_for_flights(&wired, 1);
    wired.service.renderer_gone(1);
    wait_for_flights(&wired, 0);
    // And as its page is left: one with a stream is not kept for Back.
    let asked = |path: &str| {
        let requests = server.requests();
        requests.iter().filter(|r| r.target == path).count()
    };
    let before = asked("/events");
    let mut tab = behind(&wired);
    tab.engine.navigate(server.url("/page.html"));
    tab.run_until(|_| asked("/events") > before && wired.service.in_flight(1) == 1);
    tab.engine.navigate(server.url("/next.html"));
    tab.run_until(|_| asked("/next.html") == 1 && wired.service.in_flight(1) == 0);
    assert!(wired.bad.try_recv().is_err());
}

#[test]
fn an_event_stream_no_script_may_read_never_reaches_the_renderer() {
    let server = serve(|path| match path {
        "/moved" => Some(Reply::with_fields(302, &[("Location", "/secret")], b"no")),
        "/plain" => Some(Reply::ok("text/event-stream", b"data: x\n\n")),
        _ => None,
    });
    let wired = wired(site_of(&server), top(&server));
    let fetcher = RemoteFetcher::new(wired.link.clone(), 7);
    let stream = |path: &str, redirect| {
        let mut request = stream_of(&server, path);
        request.redirect = redirect;
        let mut parts = 0;
        let result = fetcher.fetch_streaming(&request, &mut |_| parts += 1);
        (result.map(|response| response.status), parts)
    };
    let (result, parts) = stream("/plain", net::Redirect::Follow);
    assert!(matches!(result, Ok(200)) && parts >= 2, "{result:?}");
    // A redirect not followed is opaque, and no error of the fetch's.
    let (result, parts) = stream("/moved", net::Redirect::Manual);
    assert!(
        matches!(result, Err(NetworkError::Refused(_))),
        "{result:?}"
    );
    assert_eq!(parts, 0, "neither head nor body");
    assert!(wired.bad.try_recv().is_err());
}

/// A client whose every response is one no script may read, whatever was
/// asked: what the network never makes of a request that wants CORS.
struct Unreadable(Client);

impl Unreadable {
    fn of(response: &net::Response) -> net::Response {
        let mut response = response.clone();
        response.response_type = ResponseType::Opaque;
        response
    }
}

impl Fetcher for Unreadable {
    fn fetch(&self, request: &Request) -> Result<net::Response, NetworkError> {
        self.0.fetch(request).map(|response| Self::of(&response))
    }

    fn fetch_streaming(
        &self,
        request: &Request,
        deliver: &mut dyn FnMut(Delivery<'_>),
    ) -> Result<net::Response, NetworkError> {
        let result = Fetcher::fetch_streaming(&self.0, request, &mut |delivery| match delivery {
            Delivery::Head(head) => deliver(Delivery::Head(&Self::of(head))),
            other => deliver(other),
        });
        result.map(|response| Self::of(&response))
    }

    fn open_socket(
        &self,
        _: &Request,
        _: &[String],
        _: crate::loader::SocketEvents,
    ) -> Result<(net::websocket::Agreed, Box<dyn crate::loader::SocketHandle>), String> {
        Err("no socket".to_owned())
    }
}

/// What the browser sends of `request`, asked for by frame 7 of `wired`'s
/// renderer: every message, not what the renderer's side makes of them.
fn sent_for(wired: &Wired, request: &Request, streamed: bool) -> String {
    let ((_browser_in, browser_out), (renderer_in, _renderer_out)) = ipc::duplex();
    let (tells, told) = mpsc::channel();
    ipc::spawn_reader::<ToRenderer, _>(
        "test-renderer",
        renderer_in,
        move |message| {
            let _ = tells.send(message);
        },
        |_| {},
    )
    .expect("a thread");
    let fetch = ToBrowser::Fetch {
        id: 1,
        frame: 7,
        streamed,
        request: Box::new(request.clone()),
    };
    let taken = wired.service.serve(1, fetch, &Sender::new(browser_out));
    assert!(matches!(taken, Ok(None)), "{taken:?}");
    let mut sent = Vec::new();
    loop {
        sent.push(match told.recv_timeout(WAIT).expect("an answer") {
            ToRenderer::FetchHead { .. } => "head",
            ToRenderer::FetchBody { .. } => "body",
            ToRenderer::FetchDone { result, .. } => {
                sent.push(match result {
                    Ok(_) => "done",
                    Err(NetworkError::Refused(_)) => "refused",
                    Err(_) => "failed",
                });
                return sent.join(" ");
            }
            other => panic!("not a fetch's: {other:?}"),
        });
    }
}

#[test]
fn a_response_the_request_may_not_have_is_stopped_at_its_head() {
    let server = serve(|_| Some(Reply::ok("text/css", b"p { color: red }")));
    let wired = wired(site_of(&server), top(&server));
    *wired.service.stand_in.lock().unwrap() = Some(Arc::new(Unreadable(Client::default())));
    // As it comes: an event stream, and a media element's file.
    let stream = stream_of(&server, "/events");
    assert_eq!(sent_for(&wired, &stream, true), "refused");
    let mut video = of_page(&server, server.url("/video"), Destination::Video);
    video.mode = net::Mode::Cors;
    assert_eq!(sent_for(&wired, &video, true), "refused");
    // Whole.
    let mut plain = of_page(&server, server.url("/plain"), Destination::Empty);
    plain.mode = net::Mode::Cors;
    assert_eq!(sent_for(&wired, &plain, false), "refused");
    // A request that takes one gets it: the stand-in does answer.
    plain.mode = net::Mode::NoCors;
    assert_eq!(sent_for(&wired, &plain, false), "head body done");
}

/// A tab whose engine fetches as frame 7 of `wired`'s renderer.
fn behind(wired: &Wired) -> crate::testing::Tab {
    let mut tab = crate::testing::Tab::new();
    tab.engine.set_scripting(true);
    tab.engine.set_remote_network(
        Arc::new(RemoteFetcher::new(wired.link.clone(), 7)),
        Arc::new(RemoteCookies::new(wired.link.clone(), 7)),
    );
    tab
}

/// A document with one of every kind of request there is, each for a
/// file of its own.
const EVERY_KIND: &str = "<link rel=stylesheet href=B/link.css>\
    <style>@import 'B/import.css'; \
    @font-face { font-family: f; src: url(B/font.woff2) } \
    p { font-family: f; background: url(B/back.png) }</style><p>x</p>\
    <link rel=icon href=B/icon.png>\
    <link rel=preload as=image href=B/preload.png>\
    <link rel=modulepreload href=B/modulepreload.js>\
    <img src=B/image.png><script src=B/script.js></script>\
    <script type=module src=B/module.js></script>\
    <video src=B/video.mp4 poster=B/poster.png></video>\
    <iframe src=B/frame.html></iframe>\
    <script>fetch('B/fetch.txt').catch(() => 0); \
    fetch('B/post.txt', { method: 'POST', body: 'x' }).catch(() => 0); \
    { const x = new XMLHttpRequest(); x.open('GET', 'B/xhr.txt'); x.send(); } \
    navigator.sendBeacon?.('B/beacon.txt', 'x'); \
    new EventSource('B/events.txt'); \
    new WebSocket('B/socket'.replace('http', 'ws')); \
    try { new Worker('B/worker.js'); } catch (e) {}</script>\
    <iframe name=ff></iframe><form method=post action=B/form.html target=ff></form>\
    <script>document.querySelector('form').submit()</script>\
    <iframe name=ll></iframe><a href=B/followed.html target=ll>x</a>\
    <script>document.querySelector('a').click()</script>";

/// Loads a page with one frame that `script` makes, `f`, for a document
/// of [`EVERY_KIND`], `m`, and gives what the server had of each request
/// but the page's: its file, its `Referer` and its `Origin`, the server's
/// own address left out. Ends when the browser ends the renderer, or
/// every file of `want` was asked for.
fn requests_of(script: &str, want: &[&str]) -> Vec<(String, String, String)> {
    let script = script.to_owned();
    let server = TestServer::plain(move |request| {
        let base = format!("http://{}/t", request.header("Host").unwrap_or_default());
        let cors = |kind: &str, body: &str| {
            let fields = [("Content-Type", kind), ("Access-Control-Allow-Origin", "*")];
            Reply::with_fields(200, &fields, body.as_bytes())
        };
        let file = request.target.rsplit('/').next().unwrap_or_default();
        match file {
            "page.html" => {
                let markup = EVERY_KIND.replace("B/", &format!("{base}/"));
                let page = if script.is_empty() {
                    format!("<!doctype html><body>{markup}")
                } else {
                    let quoted = markup.replace("</script>", "<\\/script>");
                    format!(
                        "<!doctype html><body><script>const m = `{quoted}`; onload = () => {{ \
                         const f = document.createElement('iframe'); {script} }};</script>"
                    )
                };
                Reply::ok("text/html", page.as_bytes())
            }
            "link.css" => cors(
                "text/css",
                "@import 'nested.css'; @font-face { font-family: g; src: url(sheetfont.woff2) } \
                 body { font-family: g } \
                 body::after { content: 'z'; background: url(sheetback.png) }",
            ),
            "module.js" => cors("text/javascript", "import './dep.js'; import('./dyn.js');"),
            file if file.ends_with(".css") => cors("text/css", ""),
            file if file.ends_with(".js") => cors("text/javascript", ""),
            file if file.ends_with(".html") => cors("text/html", ""),
            file if file.ends_with(".txt") => cors("text/plain", ""),
            _ => Reply::with_fields(404, &[("Access-Control-Allow-Origin", "*")], b""),
        }
    });
    let wired = wired(site_of(&server), top(&server));
    let mut tab = behind(&wired);
    tab.engine.navigate(server.url("/page.html"));
    let asked = || {
        let own = server.url("/").origin().serialization();
        server
            .requests()
            .iter()
            .filter_map(|request| {
                let file = request.target.strip_prefix("/t/")?.to_owned();
                let field = |name| request.header(name).unwrap_or("none").replace(&own, "");
                Some((file, field("Referer"), field("Origin")))
            })
            .collect::<Vec<_>>()
    };
    let began = std::time::Instant::now();
    loop {
        // Fonts and backgrounds are asked for as they are drawn.
        tab.engine.frame(800, 600);
        let turn = std::time::Instant::now();
        tab.run_until(|_| turn.elapsed() > Duration::from_millis(50));
        let asked = asked();
        if let Ok(why) = wired.bad.try_recv() {
            panic!("the renderer is ended: {why}; so far {asked:?}");
        }
        let had = |file: &&&str| asked.iter().any(|(name, _, _)| name == **file);
        let missing: Vec<_> = want.iter().filter(|file| !had(file)).collect();
        if missing.is_empty() {
            return asked;
        }
        assert!(
            began.elapsed() < WAIT,
            "never asked for: {missing:?}; {asked:?}"
        );
    }
}

/// Every request a document can make, whatever document it is, is one
/// the browser takes, and names the referrer the reference browser
/// (version 159) names: the whole tab is ended for one that is not. A
/// frame's `about:` document asks in its creator's name, whose origin it
/// has; the creator is its referrer once it was given something to show.
fn every_request_is_taken(script: &str, referrer: &str, origin: &str) {
    // The reference sends no worker's request for a document of an
    // opaque origin.
    let mut want: Vec<&str> = "link.css import.css nested.css font.woff2 back.png sheetfont.woff2 \
        sheetback.png preload.png modulepreload.js image.png script.js module.js dep.js dyn.js \
        video.mp4 poster.png frame.html fetch.txt post.txt xhr.txt events.txt socket"
        .split_whitespace()
        .collect();
    // A document made by script does not find the frame of a name it has
    // itself, once its parsing waited (the roadmap's list).
    if !script.contains("contentDocument") {
        want.extend(["form.html", "followed.html"]);
    }
    if origin != "null" {
        want.push("worker.js");
    }
    let mut wrong = Vec::new();
    for (file, from, of) in requests_of(script, &want) {
        let expected = match file.as_str() {
            "dep.js" | "dyn.js" => "/t/module.js",
            "socket" => "none",
            // What a sheet names too, whose own address the reference
            // sends (G108).
            _ => referrer,
        };
        // Left out where the document's own server is asked under CORS,
        // the reference sends it: `none` is no more than it says.
        let right = match file.as_str() {
            "post.txt" | "form.html" | "beacon.txt" | "socket" => of == origin,
            "font.woff2" | "sheetfont.woff2" | "module.js" | "modulepreload.js" | "dep.js"
            | "dyn.js" | "fetch.txt" | "xhr.txt" | "events.txt" => {
                of == origin || (origin != "null" && of == "none")
            }
            _ => of == "none",
        };
        // Where less is said than the reference says (the roadmap's list):
        // of a module's `import()` and an opaque origin's imports, and by
        // a form or a link that shows in another frame.
        let less = match file.as_str() {
            "dyn.js" => from == referrer || from == "none",
            "dep.js" => origin == "null" && from == "none",
            "form.html" | "followed.html" => from == "none",
            _ => false,
        };
        if (from != expected && !less) || !right {
            wrong.push(format!("{file}: Referer {from:?}, Origin {of:?}"));
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

const WRITE: &str = "w.open(); w.write(m); w.close();";

#[test]
fn every_request_of_a_page_is_taken() {
    every_request_is_taken("", "/page.html", "");
}

#[test]
fn every_request_of_a_blank_frame_is_taken_and_names_no_referrer() {
    // Its elements made by script: nothing was written to it.
    let made = "document.body.append(f); const w = f.contentDocument; \
        const from = new DOMParser().parseFromString(m, 'text/html'); \
        for (const e of from.querySelectorAll( \
            'link, style, img, video, p, form, a, iframe, script')) { \
          const n = w.createElement(e.localName); \
          for (const a of e.attributes) n.setAttribute(a.name, a.value); \
          n.textContent = e.textContent; w.body.append(n); }";
    every_request_is_taken(made, "none", "");
}

#[test]
fn every_request_of_a_written_frame_is_taken() {
    let script = format!("document.body.append(f); const w = f.contentDocument; {WRITE}");
    every_request_is_taken(&script, "/page.html", "");
}

#[test]
fn every_request_of_a_written_frame_in_a_blank_one_is_taken() {
    let script = format!(
        "document.body.append(f); const g = f.contentDocument.createElement('iframe'); \
         f.contentDocument.body.append(g); \
         setTimeout(() => {{ const w = g.contentDocument; {WRITE} }}, 100);"
    );
    every_request_is_taken(&script, "/page.html", "");
}

#[test]
fn every_request_of_a_sandboxed_frame_of_its_makers_origin_is_taken() {
    let script = format!(
        "f.sandbox = 'allow-scripts allow-same-origin allow-forms'; \
         document.body.append(f); const w = f.contentDocument; {WRITE}"
    );
    every_request_is_taken(&script, "/page.html", "");
}

#[test]
fn every_request_of_a_srcdoc_frame_is_taken() {
    every_request_is_taken("f.srcdoc = m; document.body.append(f);", "/page.html", "");
}

#[test]
fn every_request_of_a_sandboxed_srcdoc_frame_is_taken() {
    let script = "f.sandbox = 'allow-scripts allow-forms'; f.srcdoc = m; document.body.append(f);";
    every_request_is_taken(script, "none", "null");
}

#[test]
fn every_request_of_a_blob_frame_is_taken() {
    let script = "f.src = URL.createObjectURL(new Blob([m], { type: 'text/html' })); \
        document.body.append(f);";
    every_request_is_taken(script, "none", "");
}

#[test]
fn every_request_of_a_data_frame_is_taken() {
    let script = "f.src = 'data:text/html,' + encodeURIComponent(m); document.body.append(f);";
    every_request_is_taken(script, "none", "null");
}

#[test]
fn a_framed_documents_cookies_are_cross_site_whatever_the_renderer_says() {
    let server = serve(|_| None);
    let top_url = Url::parse("http://top.test/").expect("a URL");
    let wired = wired(
        site_of(&server),
        FrameGrant {
            top: top_url.origin(),
            cross_site: true,
        },
    );
    let url = server.url("/page.html");
    {
        let mut jar = wired.service.jar().lock().expect("a jar");
        let now = std::time::SystemTime::now();
        for cookie in ["lax=1; SameSite=Lax", "none=1; SameSite=None; Secure"] {
            jar.store(
                cookie.as_bytes(),
                &url,
                net::cookies::Api::Http,
                Context::SAME_SITE,
                now,
            );
        }
    }
    let cookies = RemoteCookies::new(wired.link.clone(), 7);
    // The renderer claims a same-site context: the browser knows better.
    let seen = cookies.script_cookies(&url, Context::SAME_SITE);
    assert!(
        !seen.as_deref().unwrap_or_default().starts_with(b"lax"),
        "{seen:?}"
    );
    assert!(wired.bad.try_recv().is_err());
}

/// `data` as a server that answers ranges answers `request`: a 206 from
/// the first byte its `Range` asks, or a 200 without one.
fn ranged(request: &net::test_server::ServerRequest, kind: &str, data: &[u8]) -> Reply {
    let first = request
        .header("Range")
        .and_then(|range| range.strip_prefix("bytes="))
        .and_then(|range| range.split('-').next()?.parse::<usize>().ok());
    match first {
        Some(first) if first < data.len() => Reply::with_fields(
            206,
            &[
                ("Content-Type", kind),
                (
                    "Content-Range",
                    &format!("bytes {first}-{}/{}", data.len() - 1, data.len()),
                ),
            ],
            &data[first..],
        ),
        _ => Reply::ok(kind, data),
    }
}

#[test]
fn a_media_request_of_another_site_is_sniffed_first_and_its_ranges_follow() {
    let clip = include_bytes!("../../../media/fixtures/clip.webm");
    let server = TestServer::plain(move |request| match request.target.as_str() {
        "/clip.webm" => ranged(request, "video/webm", clip),
        "/page.html" => ranged(
            request,
            "video/webm",
            b"<!doctype html><p>a secret page, long enough",
        ),
        _ => Reply::with_fields(404, &[], b""),
    });
    let other = Url::parse("http://other.test/").expect("a URL");
    let wired = wired(
        Lock::of(&other),
        FrameGrant {
            top: other.origin(),
            cross_site: false,
        },
    );
    let fetcher = RemoteFetcher::new(wired.link.clone(), 7);
    let stream = |path: &str, destination, range: Option<&str>| {
        let mut request = Request::get(server.url(path), destination);
        request.origin = Some(other.origin());
        if let Some(range) = range {
            request.headers.append(b"Range", range.as_bytes());
        }
        let mut status = 0;
        let mut body = Vec::new();
        fetcher
            .fetch_streaming(&request, &mut |delivery| match delivery {
                Delivery::Head(head) => status = head.status,
                Delivery::Body(bytes) => body.extend_from_slice(bytes),
            })
            .expect("fetched");
        (status, body)
    };
    // A later range of a URL no initial request admitted: blocked.
    let (_, body) = stream("/clip.webm", Destination::Video, Some("bytes=100-"));
    assert!(body.is_empty(), "a range before its initial request");
    // The initial request: sniffed as video, and admitted.
    let (status, body) = stream("/clip.webm", Destination::Video, Some("bytes=0-"));
    assert_eq!((status, body.len()), (206, clip.len()));
    // Its later ranges then follow.
    let (status, body) = stream("/clip.webm", Destination::Video, Some("bytes=100-"));
    assert_eq!((status, &body[..]), (206, &clip[100..]));
    // A page asked for as video: blocked, whatever its type says.
    let (_, body) = stream("/page.html", Destination::Video, Some("bytes=0-"));
    assert!(body.is_empty(), "HTML as video");
    // Nor does a range of it follow, never admitted.
    let (_, body) = stream("/page.html", Destination::Video, Some("bytes=5-"));
    assert!(body.is_empty());
    assert!(wired.bad.try_recv().is_err());
}

#[test]
fn nothing_is_admitted_for_a_renderer_that_went_while_it_fetched() {
    let clip = include_bytes!("../../../media/fixtures/clip.webm");
    let (release, released) = mpsc::channel::<()>();
    let released = Mutex::new(released);
    let server = TestServer::plain(move |request| {
        let _ = released.lock().expect("held").recv_timeout(WAIT);
        ranged(request, "video/webm", clip)
    });
    let other = Url::parse("http://other.test/").expect("a URL");
    for goes in [false, true] {
        let grant = FrameGrant {
            top: other.origin(),
            cross_site: false,
        };
        let wired = wired(Lock::of(&other), grant);
        let fetcher = RemoteFetcher::new(wired.link.clone(), 7);
        let mut request = Request::get(server.url("/clip.webm"), Destination::Video);
        request.origin = Some(other.origin());
        let fetching =
            thread::spawn(move || fetcher.fetch_streaming(&request, &mut |_| {}).is_ok());
        let began = std::time::Instant::now();
        while wired.service.in_flight(1) == 0 && began.elapsed() < WAIT {
            thread::sleep(Duration::from_millis(5));
        }
        if goes {
            wired.grants.forget(1);
            wired.service.renderer_gone(1);
        }
        release.send(()).expect("the server waits");
        assert!(fetching.join().expect("joined"));
        assert_eq!(wired.service.admitted_for(), usize::from(!goes));
    }
}

#[test]
fn a_later_range_follows_only_from_where_the_first_answer_came_and_as_media() {
    const CLIP: &[u8] = include_bytes!("../../../media/fixtures/clip.webm");
    const SECRET: &[u8] = b"{\"secret\": \"of a user, long enough to have a later part\"}";
    // Answers by its path: `kind/subtype`, `+nosniff` after it or not, or no
    // type; a clip, and past its start what is no clip where the query says,
    // with `nosniff` or as a PDF if it is that.
    let site = || {
        TestServer::plain(|request| {
            let (path, query) = request
                .target
                .split_once('?')
                .unwrap_or((&request.target, ""));
            let data = match query {
                "secret" | "nosniff" | "pdf" => SECRET,
                _ => CLIP,
            };
            if path == "/whole" {
                return Reply::ok("video/webm", data);
            }
            let first = if request.header("Range") == Some("bytes=0-") {
                0
            } else {
                9
            };
            let range = format!("bytes {first}-{}/{}", data.len() - 1, data.len());
            let mut fields = vec![("Content-Range", range.as_str())];
            let kind = path.trim_start_matches("/other").trim_start_matches('/');
            let (kind, nosniff) = kind
                .split_once('+')
                .map_or((kind, false), |(kind, _)| (kind, true));
            let kind = if query == "pdf" {
                "application/pdf"
            } else {
                kind
            };
            if !kind.is_empty() {
                fields.push(("Content-Type", kind));
            }
            if nosniff || query == "nosniff" {
                fields.push(("X-Content-Type-Options", "nosniff"));
            }
            Reply::with_fields(206, &fields, &data[first..])
        })
    };
    let (one, two) = (site(), site());
    let (here, there) = (one.url("/").to_string(), two.url("/").to_string());
    // Sends each request on: its path says where the first goes and where the
    // later do, `h` here and `t` there, each time signed anew with `*`.
    let signs = std::sync::atomic::AtomicU32::new(0);
    let sends = TestServer::plain(move |request| {
        let (first, later) = request.target[1..].split_once(',').expect("two");
        let to = if request.header("Range") == Some("bytes=0-") {
            first
        } else {
            later
        };
        let (site, path) = to.split_at(1);
        let sign = signs.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let site = if site == "h" { &here } else { &there };
        let to = format!("{site}{}", path.replace('*', &format!("?{sign}")));
        Reply::with_fields(302, &[("Location", &to)], b"")
    });
    let page = Url::parse("http://other.test/").expect("a URL");
    let grant = FrameGrant {
        top: page.origin(),
        cross_site: false,
    };
    let wired = wired(Lock::of(&page), grant.clone());
    wired.grants.grant_frame(1, 8, grant);
    let stream = |frame: u32, path: &str, range: &str| {
        let mut request = Request::get(sends.url(path), Destination::Video);
        request.origin = Some(page.origin());
        request.headers.append(b"Range", range.as_bytes());
        let mut body = Vec::new();
        RemoteFetcher::new(wired.link.clone(), frame)
            .fetch_streaming(&request, &mut |delivery| {
                if let Delivery::Body(bytes) = delivery {
                    body.extend_from_slice(bytes);
                }
            })
            .expect("fetched");
        body
    };
    let mut wrong = Vec::new();
    for (first, later, comes) in [
        // Audio or video: from the origin, signed anew or by its path.
        ("hvideo/webm*", "hvideo/webm*", true),
        ("hvideo/webm", "hother/video/webm*", true),
        ("hvideo/webm", "tvideo/webm", false),
        // What says it is none, though from the very path.
        ("happlication/json", "happlication/json?secret", false),
        ("htext/html", "htext/html?secret", false),
        ("htext/xml", "htext/xml?secret", false),
        ("htext/plain", "htext/plain?nosniff", false),
        ("hvideo/webm", "happlication/json?secret", false),
        ("h", "h?pdf", false),
        // What does not say: from the path too.
        (
            "happlication/octet-stream+nosniff*",
            "happlication/octet-stream+nosniff*",
            true,
        ),
        (
            "happlication/octet-stream+nosniff",
            "hother/application/octet-stream+nosniff?secret",
            false,
        ),
        (
            "happlication/octet-stream",
            "tapplication/octet-stream",
            false,
        ),
        ("h*", "h*", true),
        ("h", "hother?secret", false),
        ("htext/plain*", "htext/plain*", true),
        // No range at all: sniffed as a first answer is.
        ("hvideo/webm", "hwhole?secret", false),
    ] {
        let path = format!("/{first},{later}");
        assert!(stream(7, &path, "bytes=0-") == CLIP, "{path}");
        // Nor does one frame's first answer open the way for another's.
        for (frame, comes) in [(7, comes), (8, false), (7, comes)] {
            let body = stream(frame, &path, "bytes=9-");
            if body != if comes { &CLIP[9..] } else { &[] } {
                wrong.push(format!("{path} in {frame}: {} bytes", body.len()));
            }
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
    assert!(wired.bad.try_recv().is_err());
}
