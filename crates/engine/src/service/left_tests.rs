//! What becomes of a page's frames in other renderers once it is left
//! (G286): one not kept takes them with it, and one kept for the user to
//! go back to has them stand still, or loses its place. Nothing of them
//! runs on, whatever their page or their own renderer says or doesn't.

use std::sync::mpsc::{Receiver, RecvTimeoutError, channel};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use net::test_server::{Reply, TestServer};
use net::{Client, Destination, Origin, Request};

use super::audio::AudioService;
use super::frames::FramesService;
use super::network::{FrameGrant, Grants, Lock, NetworkService, Standing};
use super::process::{Serve, Services};
use super::storage::StorageService;
use super::tab::LET_GO_WITHIN;
use super::{RemoteTab, ThreadLauncher};
use crate::downloads::DownloadState;
use crate::ipc::{self, Answer, StorageOp, ToBrowser, ToRenderer, WireTask};
use crate::view::View;
use crate::{Button, FrameTime, LoadState, Url};

const WAIT: Duration = Duration::from_secs(30);

fn fonts() -> text::FontCollection {
    text::FontCollection::from_bytes(text::TEST_FONT.to_vec(), 0).expect("the bundled font parses")
}

fn tab() -> RemoteTab {
    let launcher = Arc::new(ThreadLauncher::with_fonts(fonts()));
    let mut tab = RemoteTab::with_cap(launcher, fonts(), 16, false);
    tab.set_viewport(320, 240);
    tab.set_scripting(true);
    let began = Instant::now();
    tab.set_clock(Arc::new(move || began.elapsed()));
    tab
}

/// A browser's clock that a test stops and moves: a bound is then the
/// browser's own, however slow the machine.
struct Stopped(Mutex<(Duration, Option<Instant>)>);

impl Stopped {
    /// `tab`'s clock from now on, running.
    fn of(tab: &mut RemoteTab) -> Arc<Stopped> {
        let clock = Arc::new(Stopped(Mutex::new((Duration::ZERO, Some(Instant::now())))));
        let its = clock.clone();
        tab.set_clock(Arc::new(move || its.now()));
        clock
    }

    fn now(&self) -> Duration {
        let (at, runs) = *self.0.lock().expect("the clock");
        at + runs.map_or(Duration::ZERO, |since| since.elapsed())
    }

    fn stop(&self) {
        let now = self.now();
        *self.0.lock().expect("the clock") = (now, None);
    }

    /// Stopped still, but `by` later.
    fn pass(&self, by: Duration) {
        self.0.lock().expect("the clock").0 += by;
    }

    fn go(&self) {
        self.0.lock().expect("the clock").1 = Some(Instant::now());
    }
}

/// Takes what the renderers say until `done` holds of the tab, the
/// console's lines gathered in `lines`.
fn settle(
    tab: &mut RemoteTab,
    lines: &mut Vec<String>,
    what: &str,
    mut done: impl FnMut(&mut RemoteTab, &[String]) -> bool,
) {
    let began = Instant::now();
    loop {
        tab.poll_network();
        tab.run_tasks();
        lines.extend(tab.take_console().into_iter().map(|entry| entry.text));
        if done(tab, lines) {
            return;
        }
        assert!(
            began.elapsed() < WAIT,
            "{what}: {lines:?} {:?} {:?}",
            tab.renderers(),
            tab.frame_roots()
        );
        thread::sleep(Duration::from_millis(2));
    }
}

fn url(server: &TestServer, host: &str, path: &str) -> Url {
    Url::parse(&format!("http://{host}:{}{path}", server.port())).expect("a URL")
}

/// `/page?ticks` shows the frame page `/ticks` of `b.localhost`, and so for
/// the others: each ticks, and says how it is left and shown. The page is
/// kept for the user to go back to, or not with `&unkept`: a fetch of its
/// is under way as it is left. No page has an icon to fetch.
fn leaving() -> TestServer {
    TestServer::plain(|request| {
        let host = request.header("Host").unwrap_or_default().to_owned();
        let port = host.rsplit(':').next().unwrap_or_default().to_owned();
        let says = |who: &str| {
            format!(
                "for (const kind of ['pagehide', 'pageshow', 'unload']) \
                   addEventListener(kind, e => console.log(`{who} ${{kind}} ${{e.persisted}}`)); \
                 addEventListener('visibilitychange', \
                   () => console.log('{who} ' + document.visibilityState));"
            )
        };
        let (path, query) = request
            .target
            .split_once('?')
            .unwrap_or((&request.target, ""));
        // What the frame does beside ticking.
        if path == "/file" {
            let head = "HTTP/1.1 200 OK\r\nContent-Type: application/zip\r\n\
                        Content-Length: 40000\r\n\r\n";
            let mut pieces = vec![(Duration::ZERO, head.as_bytes().to_vec())];
            pieces.extend(file().map(|piece| (Duration::from_millis(300), piece)));
            return Reply::Pieces(pieces);
        }
        let does = match path {
            "/works" => "window.w = new Worker(URL.createObjectURL(new Blob(['0'])));",
            "/sounds" => "window.c = new AudioContext();",
            "/connects" => "window.s = new WebSocket(`ws://${location.host}/slow`);",
            // Until its renderer is ended: the answer never comes.
            "/hangs" => {
                "onload = () => setTimeout(() => { const x = new XMLHttpRequest(); \
                 x.open('GET', '/hung', false); x.send(); }, 700);"
            }
            "/clings" => {
                "for (const kind of ['pagehide', 'unload']) addEventListener(kind, () => { \
                 console.log(kind + ' begins'); const end = performance.now() + 12000; \
                 while (performance.now() < end) {} });"
            }
            // Its `unload` keeps what it may, and tries what it may not.
            "/tries" => {
                "addEventListener('unload', () => { \
                 localStorage.left = '1'; \
                 const tries = [() => alert('stay'), () => open('/next'), \
                   () => { top.location = '/other'; }, \
                   () => { const a = document.createElement('a'); a.href = '/next'; \
                     a.download = 'x'; document.body.append(a); a.click(); }, \
                   () => document.body.append(document.createElement('iframe')), \
                   () => parent.postMessage('gone', '*'), () => new AudioContext(), \
                   () => new WebSocket(`ws://${location.host}/socket`)]; \
                 for (const t of tries) try { t(); } catch (e) {} \
                 console.log('tried ' + tries.length); });"
            }
            // Says one thing as it loads, one asked for, one as it goes.
            "/posts" => {
                "addEventListener('message', () => parent.postMessage('asked', '*')); \
                 addEventListener('pagehide', () => parent.postMessage('last', '*')); \
                 parent.postMessage('ready', '*'); parent.postMessage('queued', '*');"
            }
            "/tone" => {
                "onmousedown = () => { const c = new AudioContext(), o = c.createOscillator(), \
                 quiet = location.hash === '#0.1', \
                 g = c.createGain(); g.gain.value = Number(location.hash.slice(1)); \
                 o.frequency.value = quiet ? 620 : 440; \
                 o.connect(g).connect(c.destination); o.start(); };"
            }
            "/kept" => "console.log(`kept ${localStorage.left}`);",
            // Fetches, posts and draws without a pause.
            "/talks" => {
                "setInterval(() => { fetch('/none').catch(() => {}); \
                 parent.postMessage('a', '*'); localStorage.n = performance.now(); \
                 document.body.textContent = performance.now(); }, 1);"
            }
            _ => "",
        };
        let body = match path {
            // Under way until the server stops, however slow the machine.
            "/slow" | "/hung" => return Reply::Hang,
            "/page" => {
                let (frame, unkept) = query.split_once('&').unwrap_or((query, ""));
                let fetches = match unkept {
                    "" => "",
                    _ => "addEventListener('load', () => { fetch('/slow'); });",
                };
                format!(
                    "<title>page</title><iframe src='http://b.localhost:{port}/{frame}'>\
                     </iframe><script>{}{fetches}</script>",
                    says("page")
                )
            }
            // Takes its frame out, or navigates it, as it hears `ready`.
            "/hears" => {
                let (site, way) = query.split_once('&').unwrap_or((query, ""));
                let does = match way {
                    "removed" => "f.remove()",
                    _ => "f.src = 'about:blank'",
                };
                format!(
                    "<title>page</title><iframe src='http://{site}.localhost:{port}/posts'>\
                     </iframe><script>const f = document.querySelector('iframe'), \
                     w = f.contentWindow; addEventListener('message', e => {{ \
                     console.log(`${{e.data}} ${{e.source === w ? 'the frame' : e.source}}`); \
                     if (e.data === 'ready') {{ w.postMessage('go', '*'); \
                     const end = performance.now() + 700; \
                     while (performance.now() < end) {{}} {does}; }} }});</script>"
                )
            }
            "/tones" => format!(
                "<title>page</title><style>iframe {{ position: absolute; top: 0; border: 0; \
                 width: 100px; height: 100px }} iframe + iframe {{ left: 150px }}</style>\
                 <iframe src='http://b.localhost:{port}/tone#0.5'></iframe>\
                 <iframe src='http://b.localhost:{port}/tone#0.1'></iframe>\
                 <script>onmousedown = () => document.querySelector('iframe').remove();</script>"
            ),
            // Takes the hidden frame of a download out once it has begun.
            "/fetches" => format!(
                "<title>page</title><iframe src='http://{query}.localhost:{port}/file'></iframe>\
                 <script>onmousedown = () => {{ document.querySelector('iframe').remove(); \
                 console.log('out'); }}; console.log('here');</script>"
            ),
            "/middle" => format!(
                "<iframe src='http://c.localhost:{port}/ticks'></iframe><script>{}</script>",
                says("middle")
            ),
            "/ticks" | "/works" | "/sounds" | "/connects" | "/hangs" | "/talks" | "/clings"
            | "/tries" | "/posts" | "/tone" | "/kept" => format!(
                "<body><script>setInterval(() => console.log('tick'), 50); {}{does}</script>",
                says("frame")
            ),
            _ => format!("<title>{path}</title>next"),
        };
        let body = format!("<link rel=icon href='data:,'>{body}");
        Reply::ok("text/html", body.as_bytes())
    })
}

/// `/file`, in the pieces it comes in.
fn file() -> [Vec<u8>; 10] {
    std::array::from_fn(|n| vec![n as u8; 4000])
}

/// What was said, without the frame each line is from.
fn bare(lines: &[String]) -> Vec<String> {
    lines
        .iter()
        .map(|line| line.rsplit("] ").next().unwrap_or_default().to_owned())
        .collect()
}

/// How often the frames ticked in the next `long`, and what else was said.
fn ticks_in(tab: &mut RemoteTab, long: Duration) -> (usize, Vec<String>) {
    let mut lines = Vec::new();
    let from = Instant::now();
    settle(tab, &mut lines, "a while", |_, _| from.elapsed() > long);
    let (ticks, more): (Vec<_>, Vec<_>) = bare(&lines).into_iter().partition(|line| line == "tick");
    (ticks.len(), more)
}

/// `/page?{what}` shown, its frame ticking.
fn show(tab: &mut RemoteTab, server: &TestServer, what: &str) {
    tab.navigate(url(server, "a.localhost", &format!("/page?{what}")));
    settle(tab, &mut Vec::new(), "the frame ticking", |tab, lines| {
        *tab.load_state() == LoadState::Loaded
            && tab.title() == "page"
            && lines.iter().any(|line| line.ends_with("] tick"))
    });
    // The fetch of an unkept page is under way by then.
    let _ = ticks_in(tab, Duration::from_millis(300));
}

/// `/next` of `host` shown in place of the page; what was said by a second
/// later.
fn leave_for(tab: &mut RemoteTab, server: &TestServer, host: &str) -> Vec<String> {
    let mut lines = Vec::new();
    tab.navigate(url(server, host, "/next"));
    settle(tab, &mut lines, "the next page", |tab, _| {
        *tab.load_state() == LoadState::Loaded && tab.title() == "/next"
    });
    let mut said = bare(&lines);
    said.extend(ticks_in(tab, Duration::from_secs(1)).1);
    said.retain(|line| line != "tick");
    said
}

/// The page gone back to; what is said until its frame has ticked.
fn back(tab: &mut RemoteTab) -> Vec<String> {
    tab.go_back();
    let mut lines = Vec::new();
    settle(tab, &mut lines, "a tick again", |tab, lines| {
        *tab.load_state() == LoadState::Loaded
            && tab.title() == "page"
            && lines.iter().any(|line| line.ends_with("] tick"))
    });
    let mut said = bare(&lines);
    said.retain(|line| line != "tick");
    said
}

fn sorted(mut said: Vec<String>) -> Vec<String> {
    said.sort();
    said
}

fn alive(tab: &RemoteTab, number: u32) -> bool {
    tab.renderers().iter().any(|(alive, _)| *alive == number)
}

/// A page kept as it is left, for its own site or another: its frame in
/// another renderer hears so and stands still, and goes on when the page
/// is shown again.
#[test]
fn a_kept_pages_frame_stands_still_until_it_is_shown_again() {
    let server = leaving();
    for host in ["a.localhost", "c.localhost"] {
        let mut tab = tab();
        show(&mut tab, &server, "ticks");
        assert_eq!(
            sorted(leave_for(&mut tab, &server, host)),
            [
                "frame hidden",
                "frame pagehide true",
                "page hidden",
                "page pagehide true"
            ],
            "left for {host}"
        );
        // Past the time the browser gives each to answer.
        let still = ticks_in(&mut tab, LET_GO_WITHIN + Duration::from_secs(1));
        assert_eq!(still, (0, Vec::new()), "left for {host}");
        let roots = tab.frame_roots();
        assert_eq!(roots.len(), 1, "left for {host}");
        assert_eq!(
            sorted(back(&mut tab)),
            [
                "frame pageshow true",
                "frame visible",
                "page pageshow true",
                "page visible"
            ],
            "back from {host}"
        );
        assert_eq!(tab.frame_roots(), roots, "the same view, not loaded again");
    }
}

/// A page not kept takes its frame with it at once: told as a page left
/// for good is, its view gone, and its renderer once it has shown nothing
/// for a while.
#[test]
fn a_page_not_kept_takes_its_frames_with_it() {
    let server = leaving();
    for host in ["a.localhost", "c.localhost"] {
        let mut tab = tab();
        tab.set_retire_after(Duration::from_millis(300));
        show(&mut tab, &server, "ticks&unkept");
        let framed = tab.frame_roots()[0].0;
        let said = leave_for(&mut tab, &server, host);
        for told in ["frame pagehide false", "frame unload undefined"] {
            assert!(
                said.iter().any(|line| line == told),
                "{host} {told}: {said:?}"
            );
        }
        let (ticks, _) = ticks_in(&mut tab, Duration::from_secs(1));
        assert_eq!(ticks, 0, "left for {host}");
        assert_eq!(tab.frame_roots(), [], "left for {host}");
        assert!(!alive(&tab, framed), "left for {host}: its renderer goes");
    }
}

/// A frame of a third site in it stands still and goes on with it, told
/// by its own renderer.
#[test]
fn a_frame_in_a_frame_stands_still_too() {
    let server = leaving();
    let mut tab = tab();
    show(&mut tab, &server, "middle");
    let said = leave_for(&mut tab, &server, "a.localhost");
    for who in ["page", "middle", "frame"] {
        let told = format!("{who} pagehide true");
        assert!(said.contains(&told), "{told}: {said:?}");
    }
    let still = ticks_in(&mut tab, Duration::from_secs(2));
    assert_eq!(still, (0, Vec::new()));
    let said = back(&mut tab);
    for who in ["page", "middle", "frame"] {
        let told = format!("{who} pageshow true");
        assert!(said.contains(&told), "{told}: {said:?}");
    }
}

/// A frame with a worker, a sound or a socket can't stand still, as a page
/// with one is not kept: it goes, and its page is loaded anew.
#[test]
fn a_frame_that_cannot_stand_still_costs_its_page_its_place() {
    let server = leaving();
    for what in ["works", "sounds", "connects"] {
        let mut tab = tab();
        show(&mut tab, &server, what);
        let said = leave_for(&mut tab, &server, "a.localhost");
        assert!(
            said.iter().any(|line| line == "frame pagehide false"),
            "{what}: {said:?}"
        );
        let (ticks, _) = ticks_in(&mut tab, Duration::from_secs(1));
        assert_eq!((ticks, tab.frame_roots()), (0, Vec::new()), "{what}");
        assert_eq!(
            sorted(back(&mut tab)),
            ["frame pageshow false", "page pageshow false"],
            "{what}"
        );
    }
}

/// A frame still busy with being left when its time is over stands half
/// put away: its page loses its place, and is loaded anew.
#[test]
fn a_frame_cut_short_as_its_page_is_left_costs_it_its_place() {
    let server = leaving();
    let mut tab = tab();
    show(&mut tab, &server, "clings");
    let mut said = leave_for(&mut tab, &server, "a.localhost");
    settle(&mut tab, &mut said, "the frame goes", |tab, _| {
        tab.frame_roots().is_empty()
    });
    assert_eq!(
        sorted(back(&mut tab)),
        ["frame pageshow false", "page pageshow false"]
    );
}

/// A frame that never stops has its renderer ended in time, its page kept
/// or not; and the page is loaded anew.
#[test]
fn a_hung_frame_is_ended_in_time() {
    let server = leaving();
    let hung = || {
        let asked = server.requests();
        asked.iter().filter(|asked| asked.target == "/hung").count()
    };
    for (what, host) in [
        ("hangs", "a.localhost"),
        ("hangs", "c.localhost"),
        ("hangs&unkept", "a.localhost"),
    ] {
        let mut tab = tab();
        let clock = Stopped::of(&mut tab);
        let before = hung();
        show(&mut tab, &server, what);
        let framed = tab.frame_roots()[0].0;
        settle(&mut tab, &mut Vec::new(), "it hung", |_, _| hung() > before);
        // Left, and all its time but a moment gone, by the browser's clock.
        clock.stop();
        let _ = leave_for(&mut tab, &server, host);
        let moment = Duration::from_millis(1);
        clock.pass(LET_GO_WITHIN - moment);
        let _ = ticks_in(&mut tab, Duration::from_millis(300));
        assert!(alive(&tab, framed), "{what} {host}: it has its time");
        clock.pass(moment);
        tab.run_tasks();
        assert!(!alive(&tab, framed), "{what} {host}: and no more");
        clock.go();
        assert_eq!(tab.frame_roots(), [], "{what} {host}");
        assert_eq!(tab.title(), "/next", "{what} {host}: the page shown stays");
        let said = back(&mut tab);
        assert!(
            said.iter().any(|line| line == "page pageshow false"),
            "{what} {host}: {said:?}"
        );
    }
}

/// A renderer that has a frame of the next page too goes on with that one,
/// though the left page's is gone.
#[test]
fn a_renderer_the_next_page_needs_goes_on() {
    let server = leaving();
    for what in ["ticks", "ticks&unkept"] {
        let mut tab = tab();
        show(&mut tab, &server, what);
        let framed = tab.frame_roots()[0].0;
        show(&mut tab, &server, "works");
        // Two frames would tick twice as often.
        let (ticks, _) = ticks_in(&mut tab, LET_GO_WITHIN + Duration::from_secs(1));
        assert!((1..=66).contains(&ticks), "{what}: {ticks} ticks in 3 s");
        assert!(
            tab.frame_roots()
                .iter()
                .any(|(number, url)| *number == framed
                    && url
                        .as_ref()
                        .is_some_and(|url| url.as_str().ends_with("/works"))),
            "{what}: {:?}",
            tab.frame_roots()
        );
    }
}

/// The page gone back to and left again at once, over and over.
#[test]
fn a_page_left_again_while_it_is_shown_again_stands_still() {
    let server = leaving();
    for host in ["a.localhost", "c.localhost"] {
        let mut tab = tab();
        show(&mut tab, &server, "ticks");
        let _ = leave_for(&mut tab, &server, host);
        for _ in 0..5 {
            // Forward asked for before the browser hears of the page back
            // is of no entry it knows.
            tab.go_back();
            settle(&mut tab, &mut Vec::new(), "the page", |tab, _| {
                tab.title() == "page"
            });
            tab.go_forward();
            settle(&mut tab, &mut Vec::new(), "the next page", |tab, _| {
                tab.title() == "/next"
            });
        }
        settle(&mut tab, &mut Vec::new(), "the next page", |tab, _| {
            *tab.load_state() == LoadState::Loaded && tab.title() == "/next"
        });
        let _ = ticks_in(&mut tab, Duration::from_secs(1));
        let (ticks, _) = ticks_in(&mut tab, LET_GO_WITHIN + Duration::from_secs(1));
        assert_eq!(ticks, 0, "left for {host}");
        let said = back(&mut tab);
        assert!(
            said.iter().any(|line| line == "frame pageshow true"),
            "left for {host}: {said:?}"
        );
    }
}

/// The renderer of a kept page's frame dies: the page is loaded anew, not
/// shown with a hole in it.
#[test]
fn a_frame_that_dies_while_its_page_is_kept_costs_it_its_place() {
    let server = leaving();
    let mut tab = tab();
    show(&mut tab, &server, "ticks");
    let framed = tab.frame_roots()[0].0;
    let _ = leave_for(&mut tab, &server, "a.localhost");
    tab.end_renderer(framed);
    let _ = ticks_in(&mut tab, Duration::from_millis(300));
    assert_eq!(
        sorted(back(&mut tab)),
        ["frame pageshow false", "page pageshow false"]
    );
}

/// The browser knows by itself that a page was left: its frames go even
/// when its renderer says nothing of them.
#[test]
fn a_page_that_says_nothing_of_its_frames_loses_them() {
    let server = leaving();
    for host in ["a.localhost", "c.localhost"] {
        let mut tab = tab();
        show(&mut tab, &server, "ticks");
        // The page shown keeps them, however long.
        tab.lose_word();
        let (ticks, _) = ticks_in(&mut tab, LET_GO_WITHIN + Duration::from_secs(1));
        assert!(ticks > 5, "{ticks}");
        let _ = leave_for(&mut tab, &server, host);
        let _ = ticks_in(&mut tab, LET_GO_WITHIN + Duration::from_secs(1));
        let (ticks, _) = ticks_in(&mut tab, Duration::from_secs(1));
        assert_eq!((ticks, tab.frame_roots()), (0, Vec::new()), "{host}");
    }
}

/// What a frame's renderer says before it hears that its frame went is no
/// lie of its: the renderer lives.
#[test]
fn a_frame_that_goes_while_it_talks_costs_its_renderer_nothing() {
    let server = leaving();
    for _ in 0..5 {
        let mut tab = tab();
        show(&mut tab, &server, "talks&unkept");
        let framed = tab.frame_roots()[0].0;
        let _ = leave_for(&mut tab, &server, "a.localhost");
        assert_eq!(tab.frame_roots(), []);
        assert!(alive(&tab, framed), "its renderer was ended");
    }
}

/// A handler that never ends is ended itself, long before its renderer
/// would be: the renderer lives, the frame gone from it. Its page is not
/// kept either way, the frame's work as it was left half done.
#[test]
fn a_frame_that_clings_to_its_page_costs_its_renderer_nothing() {
    let server = leaving();
    for what in ["clings", "clings&unkept"] {
        let mut tab = tab();
        show(&mut tab, &server, what);
        let framed = tab.frame_roots()[0].0;
        let said = leave_for(&mut tab, &server, "a.localhost");
        assert!(
            said.iter().any(|line| line == "pagehide begins"),
            "{what}: {said:?}"
        );
        let (ticks, _) = ticks_in(&mut tab, LET_GO_WITHIN + Duration::from_secs(1));
        assert_eq!((ticks, tab.frame_roots().len()), (0, 0), "{what}");
        assert!(alive(&tab, framed), "{what}: its renderer was ended");
    }
}

/// What a frame's `unload` keeps for its own site is kept; what the user
/// would see or hear of it, or another site, is not to be seen.
#[test]
fn an_unload_keeps_what_is_its_sites_and_shows_nothing() {
    let server = leaving();
    let mut tab = tab();
    let folder = std::env::temp_dir().join(format!("silver-left-tries-{}", std::process::id()));
    let downloads = tab.downloads().expect("a tab saves");
    downloads.set_folder(folder.clone());
    show(&mut tab, &server, "tries&unkept");
    let framed = tab.frame_roots()[0].0;
    let said = leave_for(&mut tab, &server, "a.localhost");
    assert!(said.iter().any(|line| line == "tried 8"), "{said:?}");
    assert_eq!(tab.title(), "/next", "the page shown stays");
    assert!(tab.dialog().is_none(), "a dialog");
    assert_eq!(tab.take_opened(), [], "a tab");
    assert_eq!(downloads.list(), [], "a download");
    let requests = server.requests();
    assert!(
        !requests.iter().any(|asked| asked.target == "/socket"),
        "a socket"
    );
    let _ = std::fs::remove_dir_all(&folder);
    assert!(alive(&tab, framed), "its renderer was ended");
    tab.navigate(url(&server, "a.localhost", "/page?kept"));
    settle(&mut tab, &mut Vec::new(), "what was kept", |_, lines| {
        lines.iter().any(|line| line.ends_with("kept 1"))
    });
}

/// What comes through `pipe`, read on a thread of its own, so that a test
/// waits for an answer that never comes no longer than it says.
fn listen(mut pipe: impl std::io::Read + Send + 'static) -> Receiver<ToRenderer> {
    let (told, heard) = channel();
    thread::spawn(move || {
        while let Ok(Some(message)) = ipc::read_message(&mut pipe) {
            if told.send(message).is_err() {
                break;
            }
        }
    });
    heard
}

/// One of each kind, as a renderer may send it for a frame going, for one
/// gone, and for one it is not told of: carried out, dropped with no word
/// of a lie, or a lie as ever.
#[test]
fn what_a_frame_going_may_do() {
    let asked = Arc::new(Mutex::new(Vec::new()));
    let seen = asked.clone();
    let server = TestServer::plain(move |request| {
        seen.lock().expect("a lock").push(request.target.clone());
        Reply::ok("text/plain", b"x")
    });
    let site = server.url("/").origin();
    let other = Url::parse("http://other.test/").expect("a URL");
    let requests = || std::mem::take(&mut *asked.lock().expect("a lock"));
    for standing in [Standing::Whole, Standing::Leaving, Standing::Over] {
        let grants = Grants::new();
        assert!(grants.set_lock(1, Lock::of(&server.url("/"))));
        let grant = FrameGrant {
            top: site.clone(),
            cross_site: false,
        };
        grants.grant_frame(1, 7, grant.clone());
        let registry = super::frames::SharedRegistry::default();
        // Another renderer's frames, one staying and one going.
        grants.grant_frame(2, 9, grant.clone());
        grants.grant_frame(2, 10, grant.clone());
        grants.stand(2, &[10], Standing::Leaving);
        let ((told, _), (_, telling)) = ipc::duplex();
        let told = listen(told);
        {
            let mut registry = super::frames::lock(&registry);
            registry.reach(2, ipc::Sender::new(telling));
            for key in [9, 10] {
                let info = super::frames::FrameInfo {
                    renderer: 2,
                    parent: None,
                    origin: None,
                    url: None,
                    sandbox: 0,
                    root: None,
                };
                registry.frames.insert(key, info);
            }
        }
        let events = Arc::default();
        let network = NetworkService::new(Client::default(), grants.clone());
        let downloads = crate::downloads::Downloads::new();
        let folder = std::env::temp_dir().join(format!("silver-left-{}", std::process::id()));
        downloads.set_folder(folder.clone());
        network.save_downloads(downloads.clone(), Arc::new(|_| true));
        let storage = StorageService::new(
            Arc::new(Mutex::new(crate::storage::Storage::new())),
            grants.clone(),
            1,
        );
        let services = Services(vec![
            network.clone(),
            storage,
            FramesService::new(registry.clone(), grants.clone(), events, Arc::new(|| {})),
            AudioService::new(Arc::new(crate::audio_output::ClockOutput), grants.clone()),
        ]);
        let ((heard, _), (_, replies)) = ipc::duplex();
        let heard = listen(heard);
        let reply = ipc::Sender::<ToRenderer>::new(replies);
        let say = |message: ToBrowser| services.serve(1, message, &reply).map(|_| ());
        let hear = || heard.recv_timeout(WAIT).expect("an answer");
        if standing != Standing::Whole {
            grants.stand(1, &[7], standing);
        }
        let (whole, over) = (standing == Standing::Whole, standing == Standing::Over);
        let fetch = |url: Url, navigates: bool, origin: &Origin| {
            let destination = match navigates {
                true => Destination::Document,
                false => Destination::Empty,
            };
            let mut request = Request::get(url, destination);
            request.origin = Some(origin.clone());
            ToBrowser::Fetch {
                id: 1,
                frame: 7,
                streamed: navigates,
                request: Box::new(request),
            }
        };
        let storage_op = |op: StorageOp, origin: &Origin| ToBrowser::Storage {
            call: 2,
            frame: 7,
            local: true,
            origin: origin.clone(),
            partition: None,
            op,
        };
        // Its own site's: a request, a cookie, storage.
        say(fetch(server.url("/own"), false, &site)).expect("no lie");
        loop {
            if let ToRenderer::FetchDone { .. } = hear() {
                break;
            }
        }
        assert_eq!(requests().len(), usize::from(!over), "{standing:?}");
        say(ToBrowser::SetCookie {
            frame: 7,
            url: server.url("/"),
            value: ipc::Bytes(b"a=1".to_vec()),
            context: net::cookies::Context::SAME_SITE,
        })
        .expect("no lie");
        let set = StorageOp::Set {
            item: "a".into(),
            value: "1".into(),
        };
        say(storage_op(set, &site)).expect("no lie");
        match hear() {
            ToRenderer::Answer { answer, .. } => assert_eq!(
                matches!(answer, Answer::StorageSet { stored: true, .. }),
                !over,
                "{standing:?} {answer:?}"
            ),
            other => panic!("{other:?}"),
        }
        let cookies = network.jar().lock().expect("a jar").header(
            &server.url("/"),
            net::cookies::Api::Http,
            net::cookies::Context::SAME_SITE,
            std::time::SystemTime::now(),
        );
        assert_eq!(cookies.is_some(), !over, "{standing:?}");
        // What is seen or heard, or reaches further.
        say(ToBrowser::NewFrame { call: 3, parent: 7 }).expect("no lie");
        match hear() {
            ToRenderer::Answer {
                answer: Answer::Frame { key },
                ..
            } => assert_eq!(key.is_some(), whole, "{standing:?}"),
            other => panic!("{other:?}"),
        }
        say(ToBrowser::Download {
            frame: 7,
            url: Url::parse("data:text/plain,x").expect("a URL"),
            name: None,
        })
        .expect("no lie");
        // On a thread of its own, if at all.
        let asked = Instant::now();
        let long = if whole {
            WAIT
        } else {
            Duration::from_millis(500)
        };
        while downloads.list().is_empty() && asked.elapsed() < long {
            thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(downloads.list().is_empty(), !whole, "{standing:?}");
        let _ = std::fs::remove_dir_all(&folder);
        let sound = ToBrowser::Audio {
            samples: ipc::Bytes(Vec::new()),
        };
        say(sound).expect("no lie");
        assert!(matches!(hear(), ToRenderer::AudioPlayed { .. }));
        // Never its right, however it stands.
        let post = |to: u32, data: &str, origin: &str| ToBrowser::PostFrame {
            from: Some(7),
            to,
            task: WireTask::Message {
                data: data.into(),
                origin: origin.into(),
                target_origin: "*".into(),
            },
        };
        let own = site.serialization();
        say(post(10, "to one that goes", &own)).expect("no lie");
        say(post(9, "to one that stays", &own)).expect("no lie");
        assert!(
            say(post(9, "x", "http://other.test")).is_err(),
            "{standing:?}"
        );
        let navigate = ToBrowser::PostFrame {
            from: Some(7),
            to: 9,
            task: WireTask::Navigate {
                url: Box::new(server.url("/next")),
                replace: false,
                post: None,
                origin: site.clone(),
                from_file: false,
            },
        };
        say(navigate).expect("no lie");
        // Its pipe ends with the way in.
        super::frames::lock(&registry).unreach(2);
        let mut reached = Vec::new();
        loop {
            let (from, to, task) = match told.recv_timeout(WAIT) {
                Ok(ToRenderer::FrameTask { from, to, task }) => (from, to, task),
                Ok(other) => panic!("{other:?}"),
                Err(RecvTimeoutError::Disconnected) => break,
                Err(RecvTimeoutError::Timeout) => panic!("{standing:?}: the pipe is open"),
            };
            reached.push(match task {
                WireTask::Message { data, .. } => (from, to, data),
                WireTask::Navigate { .. } => (from, to, "a navigation".to_owned()),
            });
        }
        let stays = "to one that stays".to_owned();
        let expected = match standing {
            Standing::Whole => vec![
                (Some(7), 10, "to one that goes".to_owned()),
                (Some(7), 9, stays),
                (Some(7), 9, "a navigation".to_owned()),
            ],
            Standing::Leaving => vec![(None, 9, stays)],
            Standing::Over => Vec::new(),
        };
        assert_eq!(reached, expected, "{standing:?}");
        let get = StorageOp::Get { item: "a".into() };
        let lies = [
            fetch(server.url("/own"), false, &other.origin()),
            storage_op(get, &other.origin()),
            ToBrowser::SetCookie {
                frame: 7,
                url: other.clone(),
                value: ipc::Bytes(b"a=1".to_vec()),
                context: net::cookies::Context::SAME_SITE,
            },
            ToBrowser::Download {
                frame: 7,
                url: other.clone(),
                name: None,
            },
            ToBrowser::NewFrame { call: 4, parent: 8 },
        ];
        for lie in lies {
            let what = format!("{standing:?} {lie:?}");
            assert!(say(lie).is_err(), "{what}");
        }
        // Its rights never come back.
        grants.stand(1, &[7], Standing::Whole);
        if over {
            assert_eq!(grants.standing(1, 7), Standing::Over);
        }
    }
}

/// The last words of a frame reach the page that stays, as in Chrome 159
/// (measured 2026-12-25): one said before it was taken out always, one of
/// its `pagehide` when it is of the page's own site or only navigated
/// away. Its window is no source any more by then, in another renderer.
/// One difference is meant: a message still on its way as the frame is
/// taken out is heard here (`asked`), where Chrome loses it, by a race no
/// page can count on. A frame of the page's own site navigated away is an
/// item of its own: what it says as it goes is lost.
#[test]
fn a_frame_going_is_heard_by_the_page_that_stays() {
    let server = leaving();
    for (site, way, last) in [
        ("b", "removed", None),
        ("b", "navigated", Some("last null")),
        ("a", "removed", Some("last the frame")),
    ] {
        let what = format!("{site} {way}");
        let mut tab = tab();
        tab.navigate(url(&server, "a.localhost", &format!("/hears?{site}&{way}")));
        let mut lines = Vec::new();
        settle(&mut tab, &mut lines, &what, |_, lines| {
            lines.iter().any(|line| line.starts_with("queued"))
        });
        lines.extend(ticks_in(&mut tab, Duration::from_secs(1)).1);
        let said = bare(&lines);
        assert!(
            said.contains(&"ready the frame".to_owned()),
            "{what}: {said:?}"
        );
        let heard = said.iter().find(|line| line.starts_with("last"));
        assert_eq!(heard.map(String::as_str), last, "{what}: {said:?}");
        if site == "b" {
            assert!(said.contains(&"asked null".to_owned()), "{what}: {said:?}");
        }
        // Navigated, it depends on whether the page had taken it by then.
        let queued = match (site, way) {
            ("b", "removed") => "queued null",
            ("a", _) => "queued the frame",
            _ => "queued",
        };
        assert!(
            said.iter().any(|line| line.starts_with(queued)),
            "{what}: {said:?}"
        );
        assert!(
            !said.iter().any(|line| line.contains("object")),
            "{what}: another window for its source: {said:?}"
        );
    }
}

/// A download a hidden frame began goes on once the page takes the frame
/// out, its renderer gone too.
#[test]
fn a_download_begun_outlives_its_frame() {
    // Ten pieces over 3 s, the frame taken out once the first has come.
    let server = leaving();
    for site in ["a", "b"] {
        let folder =
            std::env::temp_dir().join(format!("silver-left-file-{}-{site}", std::process::id()));
        let mut tab = tab();
        let downloads = tab.downloads().expect("a tab saves");
        downloads.set_folder(folder.clone());
        tab.navigate(url(&server, "a.localhost", &format!("/fetches?{site}")));
        // Its page's load waits for the file (an item of its own).
        settle(&mut tab, &mut Vec::new(), "the file begun", |_, lines| {
            lines.iter().any(|line| line == "here") && !downloads.list().is_empty()
        });
        tab.pointer_move(50.0, 200.0);
        tab.pointer_down(50.0, 200.0, Button::Primary, 1);
        tab.pointer_up(50.0, 200.0, Button::Primary, 1);
        settle(
            &mut tab,
            &mut Vec::new(),
            "the frame taken out",
            |_, lines| lines.iter().any(|line| line.ends_with("out")),
        );
        let at = downloads.list();
        assert!(
            matches!(at[..], [ref one] if one.state == DownloadState::InProgress),
            "{site}: under way as its frame goes: {at:?}"
        );
        settle(&mut tab, &mut Vec::new(), "the file", |_, _| {
            downloads.list()[0].state != DownloadState::InProgress
        });
        let list = downloads.list();
        let saved = std::fs::read(&list[0].path);
        let _ = std::fs::remove_dir_all(&folder);
        assert_eq!(list[0].state, DownloadState::Complete, "{site}");
        assert_eq!(saved.ok(), Some(file().concat()), "{site}");
    }
}

/// A frame taken out is silent at once by its own renderer's doing, which
/// goes on playing another's: the browser hears the two mixed.
#[test]
fn a_frame_taken_out_is_silent_while_another_plays_on() {
    let _turn = crate::testing::audio_turn();
    let capture = Arc::new(crate::testing::Capture::paced());
    crate::audio_output::set_audio_sink(capture.clone());
    let server = leaving();
    let mut tab = tab();
    tab.navigate(url(&server, "a.localhost", "/tones"));
    settle(&mut tab, &mut Vec::new(), "both frames", |tab, lines| {
        *tab.load_state() == LoadState::Loaded && tab.frame_roots().len() == 2 && lines.len() > 20
    });
    // Drawn, so that a click finds the frames in their page.
    let drawn = Instant::now();
    settle(&mut tab, &mut Vec::new(), "the page drawn", |tab, _| {
        tab.frame_at(320, 240, FrameTime::at(Duration::ZERO));
        drawn.elapsed() > Duration::from_secs(1)
    });
    let loudest = |tab: &mut RemoteTab, long| {
        capture.samples.lock().expect("a lock").clear();
        let _ = ticks_in(tab, long);
        let samples = capture.samples.lock().expect("a lock");
        samples.iter().fold(0.0f32, |most, s| most.max(s.abs()))
    };
    for x in [50.0, 200.0] {
        tab.pointer_move(x, 50.0);
        tab.pointer_down(x, 50.0, Button::Primary, 1);
        tab.pointer_up(x, 50.0, Button::Primary, 1);
    }
    let began = Instant::now();
    // Of two pitches, so that they add up somewhere in any fifth of a
    // second.
    loop {
        let both = loudest(&mut tab, Duration::from_millis(300));
        if both > 0.55 {
            break;
        }
        assert!(
            began.elapsed() < WAIT,
            "both heard: {both}{}",
            crate::webaudio::mixer::state()
        );
    }
    let roots = tab.frame_roots();
    assert_eq!(roots[0].0, roots[1].0, "of one renderer");
    tab.pointer_move(50.0, 200.0);
    tab.pointer_down(50.0, 200.0, Button::Primary, 1);
    tab.pointer_up(50.0, 200.0, Button::Primary, 1);
    settle(&mut tab, &mut Vec::new(), "one taken out", |tab, _| {
        tab.frame_roots().len() == 1
    });
    // What was mixed ahead by then is played.
    let _ = ticks_in(&mut tab, Duration::from_millis(500));
    let after = loudest(&mut tab, Duration::from_secs(1));
    crate::audio_output::set_audio_sink(Arc::new(crate::audio_output::ClockSink::new()));
    assert!(
        (0.05..0.15).contains(&after),
        "{after}: the one that stays alone"
    );
}

/// `/streams?own`, `?other` and `?page` show a page with an event stream
/// its renderer never closes: that of a frame of its own site or of
/// another, or its own. Another frame of the other site has none, so that
/// its renderer goes on. The page takes its first frame out at a press.
fn streaming() -> TestServer {
    TestServer::plain(|request| {
        let host = request.header("Host").unwrap_or_default().to_owned();
        let port = host.rsplit(':').next().unwrap_or_default().to_owned();
        let (path, query) = request
            .target
            .split_once('?')
            .unwrap_or((&request.target, ""));
        let stream = "<script>new EventSource('/events?never-closed')</script>";
        let body = match path {
            "/events" => {
                let head = "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\n\
                            Content-Length: 1000000\r\n\r\n: quiet\n\n";
                return Reply::Pieces(vec![(Duration::ZERO, head.as_bytes().to_vec())]);
            }
            "/streams" => {
                let first = match query {
                    "own" => "<iframe src='/framed'></iframe>".to_owned(),
                    "other" => format!("<iframe src='http://b.localhost:{port}/framed'></iframe>"),
                    _ => stream.to_owned(),
                };
                format!(
                    "<title>page</title>{first}<iframe src='http://b.localhost:{port}/still'>\
                     </iframe><script>onmousedown = () => \
                     document.querySelector('iframe').remove();</script>"
                )
            }
            "/framed" => stream.to_owned(),
            _ => format!("<title>{path}</title>next"),
        };
        let body = format!("<link rel=icon href='data:,'>{body}");
        Reply::ok("text/html", body.as_bytes())
    })
}

/// An event stream ends with its frame's view and with its page whatever
/// the renderer does: here one that never says it gave the stream up, and
/// runs on for another frame.
#[test]
fn a_stream_its_renderer_never_closes_ends_with_its_frame_and_its_page() {
    let server = streaming();
    for (of, way) in [
        ("other", "frame"),
        ("page", "page"),
        ("own", "page"),
        ("other", "page"),
    ] {
        let mut tab = tab();
        tab.navigate(url(&server, "a.localhost", &format!("/streams?{of}")));
        let mut lines = Vec::new();
        let what = format!("{of} {way}");
        settle(
            &mut tab,
            &mut lines,
            &format!("{what}: a stream"),
            |tab, _| {
                *tab.load_state() == LoadState::Loaded
                    && tab
                        .in_flight()
                        .iter()
                        .map(|(_, count)| count)
                        .sum::<usize>()
                        == 1
            },
        );
        let streams = tab.in_flight()[0].0;
        match way {
            "frame" => tab.pointer_down(316.0, 100.0, Button::Primary, 1),
            // Another site's page: the one left is put away in its own
            // renderer.
            _ => tab.navigate(url(&server, "c.localhost", "/next")),
        }
        settle(
            &mut tab,
            &mut lines,
            &format!("{what}: it ends"),
            |tab, _| tab.in_flight().is_empty(),
        );
        // By the browser's own doing, not as its renderer ended.
        if (of, way) != ("other", "page") {
            assert!(alive(&tab, streams), "{what}");
        }
    }
}
