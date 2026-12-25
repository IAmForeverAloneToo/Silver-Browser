//! The page unresponsive bar's tab side (2026-11-26, as Chrome's hang
//! monitor): input a renderer has not said it took makes the page
//! unresponsive after [`UNRESPONSIVE_AFTER`]; input taken, a busy page
//! nobody touches and a hidden tab never do; "Wait" gives it the time
//! again and "Exit page" ends its renderer. Time the machine slept is
//! no time (G265): a look far later than the last begins it again.
//!
//! And a page left for another site (G286): it is put away, and runs no
//! more until it is shown again.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use net::test_server::{Reply, TestServer};

use super::awake::LOOK_EVERY;
use super::{RemoteTab, ThreadLauncher, UNRESPONSIVE_AFTER};
use crate::view::View;
use crate::{Button, FrameTime, LoadError, LoadState};

const WAIT: Duration = Duration::from_secs(30);
const SIZE: (u32, u32) = (320, 240);

fn fonts() -> text::FontCollection {
    text::FontCollection::from_bytes(text::TEST_FONT.to_vec(), 0).expect("the bundled font parses")
}

/// A tab of thread renderers whose clock runs `ahead` milliseconds past
/// real time, which a test moves on.
fn tab(ahead: &Arc<AtomicU64>) -> RemoteTab {
    let launcher = Arc::new(ThreadLauncher::with_fonts(fonts()));
    let mut tab = RemoteTab::new(launcher, fonts());
    tab.set_viewport(SIZE.0, SIZE.1);
    tab.set_scripting(true);
    let began = Instant::now();
    let ahead = Arc::clone(ahead);
    tab.set_clock(Arc::new(move || {
        began.elapsed() + Duration::from_millis(ahead.load(Ordering::SeqCst))
    }));
    tab
}

/// Takes what the renderer says until `done` holds of the tab.
fn settle(tab: &mut RemoteTab, what: &str, mut done: impl FnMut(&mut RemoteTab) -> bool) {
    let began = Instant::now();
    loop {
        tab.poll_network();
        tab.run_tasks();
        if done(tab) {
            return;
        }
        assert!(began.elapsed() < WAIT, "waited {WAIT:?} for {what}");
        thread::sleep(Duration::from_millis(2));
    }
}

/// Takes what the renderer says for `long`.
fn pump(tab: &mut RemoteTab, long: Duration) {
    let began = Instant::now();
    while began.elapsed() < long {
        tab.poll_network();
        tab.run_tasks();
        thread::sleep(Duration::from_millis(2));
    }
}

/// A page whose press keeps its renderer's loop for 1.5 s, under the
/// scripts' step budget: input sent meanwhile goes unanswered.
const BUSY_ON_PRESS: &str = "<body style='height: 2000px'><script>\
    addEventListener('pointerdown', () => { \
      const end = performance.now() + 1500; while (performance.now() < end) {} });\
    </script>";

fn loaded(page: &'static str, ahead: &Arc<AtomicU64>) -> (RemoteTab, TestServer) {
    let server = TestServer::plain(move |_| Reply::ok("text/html", page.as_bytes()));
    let mut tab = tab(ahead);
    tab.frame_at(SIZE.0, SIZE.1, FrameTime::at(Duration::ZERO));
    tab.navigate(server.url("/"));
    settle(&mut tab, "the page loaded", |tab| {
        *tab.load_state() == LoadState::Loaded
    });
    settle(&mut tab, "the page's first frame", |tab| tab.needs_frame());
    tab.frame_at(SIZE.0, SIZE.1, FrameTime::at(Duration::ZERO));
    (tab, server)
}

/// The clock moved on by `seconds`, the tab looking every second as the
/// session's loop looks while input waits.
fn awake_for(tab: &RemoteTab, ahead: &Arc<AtomicU64>, seconds: u64) {
    for _ in 0..seconds {
        ahead.fetch_add(1000, Ordering::SeqCst);
        let _ = tab.unresponsive();
    }
}

/// The clock moved on by `UNRESPONSIVE_AFTER` and a second more.
fn later(tab: &RemoteTab, ahead: &Arc<AtomicU64>) {
    awake_for(tab, ahead, UNRESPONSIVE_AFTER.as_secs() + 1);
}

#[test]
fn input_the_renderer_took_never_makes_the_page_unresponsive() {
    let ahead = Arc::new(AtomicU64::new(0));
    let (mut tab, _server) = loaded("<body style='height: 2000px'>still</body>", &ahead);
    tab.wheel(10.0, 10.0, 40.0);
    pump(&mut tab, Duration::from_millis(300));
    later(&tab, &ahead);
    assert!(!tab.unresponsive(), "input taken in time");
}

#[test]
fn input_left_unanswered_makes_the_page_unresponsive_until_it_is_taken() {
    let ahead = Arc::new(AtomicU64::new(0));
    let (mut tab, _server) = loaded(BUSY_ON_PRESS, &ahead);
    tab.pointer_down(10.0, 10.0, Button::Primary, 1);
    pump(&mut tab, Duration::from_millis(150));
    // The renderer is in the press's handler: the wheel waits.
    tab.wheel(10.0, 10.0, 40.0);
    pump(&mut tab, Duration::from_millis(150));
    assert!(!tab.unresponsive(), "not before its time");
    later(&tab, &ahead);
    assert!(tab.unresponsive(), "input unanswered past its time");
    settle(&mut tab, "the busy renderer to take the wheel", |tab| {
        !tab.unresponsive()
    });
}

#[test]
fn a_busy_page_nobody_touches_is_never_unresponsive() {
    let ahead = Arc::new(AtomicU64::new(0));
    let (mut tab, _server) = loaded(
        "<script>setTimeout(() => { const end = performance.now() + 1500; \
           while (performance.now() < end) {} }, 0);</script>",
        &ahead,
    );
    pump(&mut tab, Duration::from_millis(300));
    later(&tab, &ahead);
    assert!(!tab.unresponsive(), "no input, no bar, as Chrome");
}

#[test]
fn a_hidden_tab_waits_wait_gives_it_time_and_exit_ends_its_renderer() {
    let ahead = Arc::new(AtomicU64::new(0));
    let (mut tab, _server) = loaded(BUSY_ON_PRESS, &ahead);
    tab.pointer_down(10.0, 10.0, Button::Primary, 1);
    pump(&mut tab, Duration::from_millis(150));
    tab.wheel(10.0, 10.0, 40.0);
    later(&tab, &ahead);
    assert!(tab.unresponsive());
    // Hidden, never; shown again, its time starts again.
    tab.set_hidden(true);
    assert!(!tab.unresponsive(), "a hidden tab is never unresponsive");
    tab.set_hidden(false);
    assert!(!tab.unresponsive(), "shown again, its time starts again");
    later(&tab, &ahead);
    assert!(tab.unresponsive());
    // "Wait": its time again.
    tab.wait_unresponsive();
    assert!(!tab.unresponsive(), "Wait gives it its time again");
    later(&tab, &ahead);
    assert!(tab.unresponsive());
    // "Exit page": its renderer ends, as a crash ends it.
    tab.exit_unresponsive();
    assert!(!tab.unresponsive());
    settle(&mut tab, "the page's renderer gone", |tab| {
        matches!(tab.load_state(), LoadState::Failed(LoadError::Lost))
    });
}

#[test]
fn an_hour_asleep_with_input_unanswered_is_no_time_waited() {
    let ahead = Arc::new(AtomicU64::new(0));
    let (mut tab, _server) = loaded(BUSY_ON_PRESS, &ahead);
    // The tab's clock, which the test reads too.
    let began = Instant::now();
    let now = {
        let ahead = Arc::clone(&ahead);
        Arc::new(move || began.elapsed() + Duration::from_millis(ahead.load(Ordering::SeqCst)))
    };
    tab.set_clock(now.clone());
    tab.pointer_down(10.0, 10.0, Button::Primary, 1);
    pump(&mut tab, Duration::from_millis(150));
    tab.wheel(10.0, 10.0, 40.0);
    awake_for(&tab, &ahead, 10);
    assert!(!tab.unresponsive(), "ten seconds awake");
    // While input waits the loop is woken every second to look, not
    // only when the input is due.
    let next = tab.next_task_at().expect("a look is due");
    assert!(next <= now() + LOOK_EVERY, "a look within a second");
    // An hour asleep, input still unanswered: no bar, and its time
    // begins again from the wake.
    ahead.fetch_add(3_600_000, Ordering::SeqCst);
    assert!(!tab.unresponsive(), "an hour asleep is no time waited");
    awake_for(&tab, &ahead, 10);
    assert!(!tab.unresponsive(), "ten seconds awake since the wake");
    awake_for(&tab, &ahead, 6);
    assert!(tab.unresponsive(), "sixteen seconds awake since the wake");
    settle(&mut tab, "the busy renderer to take the wheel", |tab| {
        !tab.unresponsive()
    });
}

/// A server whose pages are called by their paths.
fn pages() -> TestServer {
    TestServer::plain(|request| {
        let page = format!("<title>{}</title><body>a page", request.target);
        Reply::ok("text/html", page.as_bytes())
    })
}

fn show(tab: &mut RemoteTab, url: crate::Url, title: &str) {
    tab.navigate(url);
    shown(tab, title);
}

fn shown(tab: &mut RemoteTab, title: &str) {
    settle(tab, title, |tab| {
        *tab.load_state() == LoadState::Loaded && tab.title() == title
    });
}

/// A page that is never idle: a busy one, not a hung one. It says how it
/// is left.
/// It has no icon to fetch: left while its icon loads, a page is not kept,
/// as it should be (an item of its own, "an icon under way keeps a page
/// out of the cache"), and this one's was a race.
const TICKS: &str = "<link rel=icon href='data:,'><title>ticks</title><body><script>\
    setInterval(() => console.log('tick'), 50); \
    addEventListener('visibilitychange', () => console.log(document.visibilityState)); \
    addEventListener('pagehide', (e) => console.log('pagehide ' + e.persisted)); \
    addEventListener('pageshow', (e) => { console.log('pageshow ' + e.persisted); \
      if (e.persisted) document.title = 'again' });\
    </script>";

/// How the page said it was left and shown since it was last asked.
fn told(tab: &mut RemoteTab, lines: &mut Vec<String>) {
    let said = tab.take_console().into_iter().map(|line| line.text);
    lines.extend(said.filter(|line| line != "tick"));
}

fn ticks(tab: &mut RemoteTab) -> usize {
    let lines = tab.take_console();
    lines.iter().filter(|line| line.text == "tick").count()
}

/// `server`'s `path` under another host's name: another site.
fn elsewhere(server: &TestServer, path: &str) -> crate::Url {
    let url = server
        .url(path)
        .to_string()
        .replace("127.0.0.1", "localhost");
    crate::Url::parse(&url).expect("a URL")
}

#[test]
fn a_page_left_for_another_site_runs_no_more_until_it_is_shown_again() {
    let ahead = Arc::new(AtomicU64::new(0));
    let server = TestServer::plain(|_| Reply::ok("text/html", TICKS.as_bytes()));
    let other = pages();
    let mut tab = tab(&ahead);
    show(&mut tab, server.url("/"), "ticks");
    settle(&mut tab, "a tick", |tab| ticks(tab) > 0);
    let mut lines = Vec::new();
    tab.navigate(elsewhere(&other, "/else"));
    settle(&mut tab, "the page told it is left", |tab| {
        told(tab, &mut lines);
        lines.len() >= 2
    });
    shown(&mut tab, "/else");
    // A hidden page's timers would run each second.
    let _ = ticks(&mut tab);
    pump(&mut tab, Duration::from_millis(3500));
    assert_eq!(ticks(&mut tab), 0, "a page left runs nothing");
    tab.go_back();
    settle(&mut tab, "the page told it is shown", |tab| {
        told(tab, &mut lines);
        lines.len() >= 4
    });
    shown(&mut tab, "again");
    assert_eq!(
        lines,
        ["pagehide true", "hidden", "visible", "pageshow true"],
        "in HTML's order"
    );
    settle(&mut tab, "a tick again", |tab| ticks(tab) > 0);
    tab.go_forward();
    shown(&mut tab, "/else");
}

#[test]
fn a_page_with_a_socket_left_for_another_site_ends_and_is_loaded_again() {
    /// Says so as the socket's server is done with it.
    struct Ended(std::sync::mpsc::Sender<()>);
    impl Drop for Ended {
        fn drop(&mut self) {
            let _ = self.0.send(());
        }
    }
    let ahead = Arc::new(AtomicU64::new(0));
    let (ends, ended) = std::sync::mpsc::channel();
    let (port, _socket) = net::test_server::sockets::serve_socket(None, move |_, mut peer| {
        let _ended = Ended(ends);
        // Its close, or the connection's end.
        let _ = peer.frame();
    });
    let server = TestServer::plain(move |_| {
        let page = format!(
            "<title>socket</title><body><script>\
             const w = new WebSocket('ws://127.0.0.1:{port}/'); \
             w.onopen = () => console.log('open'); \
             addEventListener('pagehide', (e) => console.log('pagehide ' + e.persisted));\
             </script>"
        );
        Reply::ok("text/html", page.as_bytes())
    });
    let other = pages();
    let mut tab = tab(&ahead);
    show(&mut tab, server.url("/"), "socket");
    let mut lines = Vec::new();
    settle(&mut tab, "the socket open", |tab| {
        told(tab, &mut lines);
        lines.iter().any(|line| line == "open")
    });
    assert!(ended.try_recv().is_err(), "open while its page is shown");
    tab.navigate(elsewhere(&other, "/else"));
    settle(&mut tab, "the socket ended", |tab| {
        told(tab, &mut lines);
        ended.try_recv().is_ok()
    });
    shown(&mut tab, "/else");
    assert_eq!(
        lines,
        ["open", "pagehide false"],
        "not kept, as it had a socket"
    );
    let pages = || server.requests().iter().filter(|r| r.target == "/").count();
    assert_eq!(pages(), 1);
    tab.go_back();
    shown(&mut tab, "socket");
}
