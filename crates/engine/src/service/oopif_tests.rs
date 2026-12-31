//! Frames across processes (M34.1, D33): a frame of another site shown by
//! that site's renderer, its pixels in its parent's hole as one engine
//! draws them, the pointer's events in it its own, its load its parent's
//! `load`, messages both ways with the browser's word on their origin, its
//! sandboxing kept, and its view gone with its element.

use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use net::test_server::{Reply, TestServer};

use super::{RemoteTab, ThreadLauncher};
use crate::view::View;
use crate::{Button, Engine, FrameTime, LoadState, Url};

const WAIT: Duration = Duration::from_secs(30);
const SIZE: (u32, u32) = (400, 300);

fn fonts() -> text::FontCollection {
    text::FontCollection::from_bytes(text::TEST_FONT.to_vec(), 0).expect("the bundled font parses")
}

fn tab() -> RemoteTab {
    let launcher = Arc::new(ThreadLauncher::with_fonts(fonts()));
    let mut tab = RemoteTab::with_cap(launcher, fonts(), 16, false);
    tab.set_viewport(SIZE.0, SIZE.1);
    tab.set_scripting(true);
    tab.set_window_focus(true);
    let began = Instant::now();
    tab.set_clock(Arc::new(move || began.elapsed()));
    tab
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

/// A page that tells the sizes it reads: at its first script, at each
/// `resize`, and at its first frame.
const TELLING: &str = "<script>const say = (when) => \
     console.log('told', when, innerWidth + 'x' + innerHeight); say('first'); \
     onresize = () => say('resize'); requestAnimationFrame(() => say('frame')); \
     fetch('/ran'); parent.postMessage('ran', '*');</script>";

/// What has happened, for a server's answers to wait on: no longer than
/// a test waits.
#[derive(Default)]
struct Gate {
    open: Mutex<[bool; 2]>,
    changed: Condvar,
}

/// The page has drawn the frame's box; the frame's first script has run.
const DRAWN: usize = 0;
const RAN: usize = 1;

impl Gate {
    fn open(&self, which: usize) {
        self.open.lock().unwrap()[which] = true;
        self.changed.notify_all();
    }

    /// Whether `which` happened in time.
    fn wait(&self, which: usize) -> bool {
        let open = self.open.lock().unwrap();
        let (open, _) = self
            .changed
            .wait_timeout_while(open, WAIT / 2, |open| !open[which])
            .unwrap();
        open[which]
    }
}

/// The sizes a [`TELLING`] page told, as it told them.
fn told(lines: &[String]) -> Vec<&str> {
    lines
        .iter()
        .filter_map(|line| line.split_once("told ").map(|(_, told)| told))
        .collect()
}

/// A server of `a.localhost` pages framing `b.localhost` ones.
fn server() -> TestServer {
    let gate = Gate::default();
    TestServer::plain(move |request| {
        let host = request.header("Host").unwrap_or_default().to_owned();
        let port = host.rsplit(':').next().unwrap_or_default().to_owned();
        let body = match request.target.as_str() {
            "/parent" => format!(
                "<body style='margin: 0; background: #fed'>\
                 <iframe id=f src='http://b.localhost:{port}/child' \
                 style='border: 0; margin: 20px; width: 200px; height: 100px'></iframe>\
                 <div id=o style='position: absolute; left: 150px; top: 60px; width: 40px; \
                 height: 30px; background: rgb(0, 0, 255)'></div>\
                 <script>document.getElementById('o').onclick = () => console.log('overlay click'); \
                 document.getElementById('f').onload = () => console.log('framed load'); \
                 addEventListener('message', e => {{ console.log('parent got', e.data, e.origin); \
                 e.source.postMessage('back', '*'); }});</script>"
            ),
            "/child" => "<body style='margin: 0; background: rgb(0, 128, 0)'>\
                 <div id=d style='height: 100px'></div>\
                 <script>console.log('child ran'); \
                 document.getElementById('d').onclick = e => console.log('child click', e.clientX, e.clientY); \
                 addEventListener('message', e => console.log('child got', e.data, e.origin)); \
                 parent.postMessage('hello', '*');</script>"
                .to_owned(),
            "/sandboxed" => format!(
                "<iframe sandbox src='http://b.localhost:{port}/child'></iframe>"
            ),
            "/plain" => format!(
                "<body style='margin: 0; background: #fed'>\
                 <iframe src='http://b.localhost:{port}/still' \
                 style='border: 0; margin: 20px; width: 200px; height: 100px'></iframe>\
                 <div style='position: absolute; left: 150px; top: 60px; width: 40px; \
                 height: 30px; background: rgb(0, 0, 255)'></div>"
            ),
            "/still" => "<body style='margin: 0; background: rgb(0, 128, 0)'>\
                 <p style='margin: 10px'>framed</p>"
                .to_owned(),
            "/fraction" => format!(
                "<body style='margin: 0'><iframe src='http://b.localhost:{port}/sized' \
                 style='border: 0; width: 200.3px; height: 100.6px'></iframe>"
            ),
            "/sized" => "<body style='margin: 0; background: rgb(0, 128, 0)'>\
                 <div id=d style='width: 100vw; height: 100vh; background: rgb(0, 0, 255)'></div>\
                 <script>let last; const say = () => { \
                 const r = document.getElementById('d').getBoundingClientRect(); \
                 const now = ['sized', innerWidth, innerHeight, \
                 visualViewport.width.toFixed(3), visualViewport.height.toFixed(3), \
                 r.width.toFixed(3), r.height.toFixed(3)].join(' '); \
                 if (now !== last) console.log(last = now); }; \
                 say(); setInterval(say, 20);</script>"
                .to_owned(),
            // A frame answered once its page has drawn its box, which then
            // draws no more until the frame's first script has run.
            "/awaited" => format!(
                "<body style='margin: 0'><iframe src='http://b.localhost:{port}/told-late' \
                 style='border: 0; width: 200px; height: 100px'></iframe><script>\
                 requestAnimationFrame(() => requestAnimationFrame(() => setTimeout(() => {{ \
                 const x = new XMLHttpRequest(); x.open('GET', '/until-it-ran', false); x.send(); \
                 console.log(x.responseText); }})));</script>"
            ),
            "/told-late" => {
                gate.wait(DRAWN);
                TELLING.to_owned()
            }
            "/until-it-ran" => {
                gate.open(DRAWN);
                match gate.wait(RAN) {
                    true => "it ran".to_owned(),
                    false => "it did not run".to_owned(),
                }
            }
            "/ran" => {
                gate.open(RAN);
                String::new()
            }
            // One shown once its first script has said so.
            "/shown-later" => format!(
                "<body style='margin: 0'><iframe id=f src='http://b.localhost:{port}/telling' \
                 style='display: none; border: 0; width: 200px; height: 100px'></iframe><script>\
                 addEventListener('message', () => {{ f.style.display = 'block' }});</script>"
            ),
            "/telling" => TELLING.to_owned(),
            // A frame of its own site, which frames another's.
            "/around" => "<body style='margin: 0'><iframe src='/parent' \
                 style='border: 0; margin: 10px; width: 280px; height: 180px'></iframe>"
                .to_owned(),
            "/own" => "<body style='margin: 0'><iframe src='/still' \
                 style='border: 0; width: 200px; height: 100px'></iframe>"
                .to_owned(),
            "/removed" => format!(
                "<iframe id=f src='http://b.localhost:{port}/still'></iframe>\
                 <script>document.getElementById('f').onload = () => \
                 setTimeout(() => {{ document.getElementById('f').remove(); \
                 console.log('removed') }}, 100);</script>"
            ),
            "/readded" => format!(
                "<iframe id=f src='http://b.localhost:{port}/still'></iframe>                 <script>document.getElementById('f').onload = () =>                  setTimeout(() => {{ document.getElementById('f').remove();                  console.log('removed'); setTimeout(() => {{                  const g = document.createElement('iframe');                  g.src = 'http://b.localhost:{port}/still'; document.body.append(g);                  console.log('added') }}, 200) }}, 100);</script>"
            ),
            "/back" => format!(
                "<iframe id=f src='http://b.localhost:{port}/still'></iframe>\
                 <script>let once = false; document.getElementById('f').onload = () => {{ \
                 if (once) {{ return; }} once = true; \
                 document.getElementById('f').src = '/again'; }};</script>"
            ),
            "/again" => "<p>again</p>".to_owned(),
            "/counted" => format!(
                "<iframe id=f src='/same'></iframe><img src='/slow'>\
                 <script>let loads = 0; document.getElementById('f').onload = () => {{ \
                 loads++; if (loads > 1) {{ return; }} \
                 document.getElementById('f').src = 'http://b.localhost:{port}/child'; }}; \
                 onload = () => console.log('load ' + loads);</script>"
            ),
            "/same" => "<p>same</p>".to_owned(),
            "/reached" => format!(
                "<iframe id=f src='http://b.localhost:{port}/still'></iframe>                 <script>const f = document.getElementById('f');                  addEventListener('message', e => console.log('parent got', e.data));                  f.onload = () => {{                    let r; try {{ r = typeof f.contentWindow.document; }} catch (e) {{ r = e.name; }}                    console.log('reach', r, f.contentDocument === null);                    f.src = 'javascript:void(parent.postMessage(\"ran \" + (window === top), \"*\"))';                    setTimeout(() => console.log('after'), 300); }};</script>"
            ),
            "/margined" => format!(
                "<body style='margin: 0; background: #fed'>                 <iframe src='http://b.localhost:{port}/bare' marginwidth=0 marginheight=0                  style='border: 0; width: 200px; height: 100px'></iframe>"
            ),
            "/bare" => "<body style='background: rgb(0, 128, 0)'>                 <div style='height: 20px; background: rgb(255, 0, 0)'></div>"
                .to_owned(),
            "/slow" => {
                return Reply::After(
                    Duration::from_millis(1000),
                    Box::new(Reply::ok("text/plain", b"not an image")),
                );
            }
            _ => String::new(),
        };
        Reply::ok("text/html", body.as_bytes())
    })
}

fn url(server: &TestServer, host: &str, path: &str) -> Url {
    Url::parse(&format!("http://{host}:{}{path}", server.port())).expect("a URL")
}

/// The tab's composited frame once it has drawn the page and its frame.
fn composed(tab: &mut RemoteTab) -> Vec<u8> {
    let mut frame = Vec::new();
    let mut last = Instant::now();
    let began = Instant::now();
    while last.elapsed() < Duration::from_millis(400) && began.elapsed() < WAIT {
        tab.poll_network();
        if tab.needs_frame() || frame.is_empty() {
            frame = tab
                .frame_at(SIZE.0, SIZE.1, FrameTime::at(Duration::ZERO))
                .to_vec();
            last = Instant::now();
        }
        thread::sleep(Duration::from_millis(5));
    }
    frame
}

/// [`composed`] once its pixel at `(x, y)` is of that colour: a picture
/// that stands still for a moment may be one on its way.
fn composed_with(tab: &mut RemoteTab, (x, y): (u32, u32), colour: [u8; 4]) -> Vec<u8> {
    let began = Instant::now();
    loop {
        let frame = composed(tab);
        let found = pixel(&frame, x, y);
        if found == colour {
            return frame;
        }
        assert!(began.elapsed() < WAIT, "{x}, {y}: {found:?}");
    }
}

fn pixel(frame: &[u8], x: u32, y: u32) -> [u8; 4] {
    let at = ((y * SIZE.0 + x) * 4) as usize;
    frame[at..at + 4].try_into().expect("a pixel")
}

#[test]
fn a_frame_of_another_site_is_its_sites_renderers_and_drawn_in_its_hole() {
    let server = server();
    let mut tab = tab();
    tab.frame_at(SIZE.0, SIZE.1, FrameTime::at(Duration::ZERO));
    tab.navigate(url(&server, "a.localhost", "/plain"));
    let mut lines = Vec::new();
    settle(&mut tab, &mut lines, "the frame shown", |tab, _| {
        *tab.load_state() == LoadState::Loaded
            && tab.frame_roots().iter().any(|(_, url)| {
                url.as_ref()
                    .is_some_and(|url| url.as_str().ends_with("/still"))
            })
    });
    let renderers = tab.renderers();
    assert_eq!(renderers.len(), 2, "{renderers:?}");
    let frame = composed(&mut tab);
    assert_eq!(pixel(&frame, 5, 5), [255, 238, 221, 255], "the parent's");
    assert_eq!(
        pixel(&frame, 200, 110),
        [0, 128, 0, 255],
        "the frame's, in its hole"
    );
    assert_eq!(
        pixel(&frame, 160, 70),
        [0, 0, 255, 255],
        "the parent's over the frame"
    );

    // As one engine draws the same page.
    let mut engine = Engine::with_fonts(fonts());
    engine.set_viewport(SIZE.0, SIZE.1);
    engine.navigate(url(&server, "a.localhost", "/plain"));
    let began = Instant::now();
    while !(*engine.load_state() == LoadState::Loaded && engine.frames_settled()) {
        engine.poll_network();
        engine.run_tasks();
        assert!(began.elapsed() < WAIT);
        thread::sleep(Duration::from_millis(2));
    }
    let own = engine.frame_at(SIZE.0, SIZE.1, FrameTime::at(Duration::ZERO));
    let differ = frame
        .as_chunks::<4>()
        .0
        .iter()
        .zip(own.as_chunks::<4>().0)
        .filter(|(a, b)| a != b)
        .count();
    assert_eq!(differ, 0, "pixels that differ from one engine's");
}

#[test]
fn a_frame_of_another_site_takes_its_iframes_margins() {
    // The iframe's `marginwidth` and `marginheight` cross to the frame's
    // renderer with its hole (D60): its body has none of the 8px.
    let server = server();
    let mut tab = tab();
    tab.frame_at(SIZE.0, SIZE.1, FrameTime::at(Duration::ZERO));
    tab.navigate(url(&server, "a.localhost", "/margined"));
    let mut lines = Vec::new();
    settle(&mut tab, &mut lines, "the frame shown", |tab, _| {
        *tab.load_state() == LoadState::Loaded
            && tab.frame_roots().iter().any(|(_, url)| {
                url.as_ref()
                    .is_some_and(|url| url.as_str().ends_with("/bare"))
            })
    });
    assert_eq!(tab.renderers().len(), 2);
    let frame = composed(&mut tab);
    assert_eq!(
        pixel(&frame, 1, 1),
        [255, 0, 0, 255],
        "the frame's div at 0, 0"
    );
    assert_eq!(pixel(&frame, 100, 30), [0, 128, 0, 255], "the frame's body");
}

/// The size of a frame of another renderer crosses to it in device
/// pixels: at 1.25 one 200.3 CSS px wide is 250 of them, 200 CSS px, and
/// one 100.6 high is 126 of them, 100.8, which its page is told and laid
/// out by, to its last row.
#[test]
fn a_frame_of_another_site_is_told_its_exact_size() {
    let server = server();
    let mut tab = tab();
    tab.set_scale_factor(1.25);
    tab.frame_at(SIZE.0, SIZE.1, FrameTime::at(Duration::ZERO));
    tab.navigate(url(&server, "a.localhost", "/fraction"));
    let mut lines = Vec::new();
    settle(&mut tab, &mut lines, "the frame sized", |tab, lines| {
        if tab.needs_frame() {
            tab.frame_at(SIZE.0, SIZE.1, FrameTime::at(Duration::ZERO));
        }
        *tab.load_state() == LoadState::Loaded
            && lines
                .last()
                .is_some_and(|line| line.ends_with("sized 200 101 200.000 100.800 200.000 100.800"))
    });
    assert_eq!(tab.renderers().len(), 2);
    let frame = composed_with(&mut tab, (249, 125), [0, 0, 255, 255]);
    for (x, y) in [(0, 0), (249, 0), (0, 125), (249, 125)] {
        assert_eq!(pixel(&frame, x, y), [0, 0, 255, 255], "{x}, {y}");
    }
    assert_eq!(pixel(&frame, 251, 60), [255, 255, 255, 255]);
    assert_eq!(pixel(&frame, 100, 127), [255, 255, 255, 255]);
}

/// A frame of another site knows its size at its first script, its page
/// having drawn its box, however busy the page is by then; and hears no
/// `resize`, as in the reference browser.
#[test]
fn a_frame_of_another_site_knows_its_size_at_its_first_script() {
    let server = server();
    let mut tab = tab();
    tab.frame_at(SIZE.0, SIZE.1, FrameTime::at(Duration::ZERO));
    tab.navigate(url(&server, "a.localhost", "/awaited"));
    let mut lines = Vec::new();
    settle(
        &mut tab,
        &mut lines,
        "the frame's first frame",
        |tab, lines| {
            if tab.needs_frame() {
                tab.frame_at(SIZE.0, SIZE.1, FrameTime::at(Duration::ZERO));
            }
            *tab.load_state() == LoadState::Loaded
                && lines.iter().any(|line| line.contains("told frame"))
        },
    );
    composed(&mut tab);
    lines.extend(tab.take_console().into_iter().map(|entry| entry.text));
    assert_eq!(told(&lines), ["first 200x100", "frame 200x100"]);
    assert!(
        lines.iter().any(|line| line.ends_with("it ran")),
        "{lines:?}"
    );
    assert_eq!(tab.renderers().len(), 2);
}

/// A frame of another site that had no box at its first script, or whose
/// page had not drawn it, read 0 by 0 there: it hears `resize` once it has
/// one, before its first frame, as in the reference browser.
#[test]
fn a_frame_of_another_site_sized_after_its_first_script_hears_resize() {
    let server = server();
    let mut tab = tab();
    tab.frame_at(SIZE.0, SIZE.1, FrameTime::at(Duration::ZERO));
    tab.navigate(url(&server, "a.localhost", "/shown-later"));
    let mut lines = Vec::new();
    settle(
        &mut tab,
        &mut lines,
        "the frame's first frame",
        |tab, lines| {
            if tab.needs_frame() {
                tab.frame_at(SIZE.0, SIZE.1, FrameTime::at(Duration::ZERO));
            }
            lines.iter().any(|line| line.contains("told frame"))
        },
    );
    composed(&mut tab);
    lines.extend(tab.take_console().into_iter().map(|entry| entry.text));
    assert_eq!(
        told(&lines),
        ["first 0x0", "resize 200x100", "frame 200x100"]
    );
    assert_eq!(tab.renderers().len(), 2);
}

#[test]
fn a_frames_load_messages_and_clicks_cross_the_renderers() {
    let server = server();
    let mut tab = tab();
    tab.frame_at(SIZE.0, SIZE.1, FrameTime::at(Duration::ZERO));
    tab.navigate(url(&server, "a.localhost", "/parent"));
    let mut lines = Vec::new();
    let b = format!("http://b.localhost:{}", server.port());
    let a = format!("http://a.localhost:{}", server.port());
    settle(&mut tab, &mut lines, "load and messages", |_, lines| {
        lines.iter().any(|line| line == "framed load")
            && lines.iter().any(|line| {
                line.ends_with("child got back ".to_owned().as_str())
                    || line.contains("child got back")
            })
    });
    assert!(
        lines.contains(&format!("parent got hello {b}")),
        "the browser's word on the sender's origin: {lines:?}"
    );
    assert!(
        lines
            .iter()
            .any(|line| line.contains(&format!("child got back {a}"))),
        "{lines:?}"
    );
    composed(&mut tab);
    // A click in the frame is the frame's, in its own coordinates.
    tab.pointer_move(50.0, 40.0);
    tab.pointer_down(50.0, 40.0, Button::Primary, 1);
    tab.pointer_up(50.0, 40.0, Button::Primary, 1);
    settle(&mut tab, &mut lines, "the click", |_, lines| {
        lines.iter().any(|line| line.contains("child click 30 20"))
    });
    // One on the parent's content over the frame is the parent's.
    tab.pointer_move(160.0, 70.0);
    tab.pointer_down(160.0, 70.0, Button::Primary, 1);
    tab.pointer_up(160.0, 70.0, Button::Primary, 1);
    settle(&mut tab, &mut lines, "the overlay's click", |_, lines| {
        lines.iter().any(|line| line == "overlay click")
    });
    assert!(
        !lines.iter().any(|line| line.contains("child click 140 50")),
        "{lines:?}"
    );
}

/// A click in a frame of another site is that frame's though the frame
/// around it, of the page's own renderer, holds the point too.
#[test]
fn a_click_reaches_another_sites_frame_in_a_frame_of_the_pages_own() {
    let server = server();
    let mut tab = tab();
    tab.frame_at(SIZE.0, SIZE.1, FrameTime::at(Duration::ZERO));
    tab.navigate(url(&server, "a.localhost", "/around"));
    let mut lines = Vec::new();
    settle(&mut tab, &mut lines, "the inner frame", |_, lines| {
        lines.iter().any(|line| line.contains("child got back"))
    });
    composed_with(&mut tab, (60, 50), [0, 128, 0, 255]);
    assert_eq!(tab.renderers().len(), 2);
    tab.pointer_move(60.0, 50.0);
    tab.pointer_down(60.0, 50.0, Button::Primary, 1);
    tab.pointer_up(60.0, 50.0, Button::Primary, 1);
    settle(&mut tab, &mut lines, "the click", |_, lines| {
        lines.iter().any(|line| line.contains("child click 30 20"))
    });
}

/// A page whose frames are all of its own renderer is given as that one
/// drew it, with what changed known: the browser puts nothing in it.
#[test]
fn a_page_with_frames_of_its_own_alone_says_what_changed() {
    let server = server();
    let mut tab = tab();
    tab.frame_at(SIZE.0, SIZE.1, FrameTime::at(Duration::ZERO));
    tab.navigate(url(&server, "a.localhost", "/own"));
    let mut lines = Vec::new();
    settle(&mut tab, &mut lines, "the page", |tab, _| {
        *tab.load_state() == LoadState::Loaded
    });
    composed_with(&mut tab, (100, 50), [0, 128, 0, 255]);
    assert_eq!(tab.renderers().len(), 1);
    let (_, damage) = tab.frame_with_damage(SIZE.0, SIZE.1, FrameTime::at(Duration::ZERO));
    assert_eq!(damage, Some(Vec::new()));
}

#[test]
fn a_sandboxed_frame_of_another_site_runs_no_scripts() {
    let server = server();
    let mut tab = tab();
    tab.navigate(url(&server, "a.localhost", "/sandboxed"));
    let mut lines = Vec::new();
    settle(&mut tab, &mut lines, "the frame shown", |tab, _| {
        tab.frame_roots().iter().any(|(_, url)| {
            url.as_ref()
                .is_some_and(|url| url.as_str().ends_with("/child"))
        })
    });
    thread::sleep(Duration::from_millis(300));
    tab.poll_network();
    lines.extend(tab.take_console().into_iter().map(|entry| entry.text));
    assert!(
        !lines.iter().any(|line| line.contains("child ran")),
        "{lines:?}"
    );
}

#[test]
fn a_frames_view_goes_with_its_element() {
    let server = server();
    let mut tab = tab();
    tab.navigate(url(&server, "a.localhost", "/removed"));
    let mut lines = Vec::new();
    settle(&mut tab, &mut lines, "the frame shown", |tab, _| {
        !tab.frame_roots().is_empty()
    });
    settle(&mut tab, &mut lines, "the frame gone", |tab, lines| {
        lines.iter().any(|line| line == "removed") && tab.frame_roots().is_empty()
    });
}

#[test]
fn keys_go_to_the_frame_last_clicked_in() {
    let server = TestServer::plain(|request| {
        let host = request.header("Host").unwrap_or_default().to_owned();
        let port = host.rsplit(':').next().unwrap_or_default().to_owned();
        let body = match request.target.as_str() {
            "/top" => format!(
                "<body style='margin: 0'><iframe src='http://b.localhost:{port}/field' \
                 style='border: 0; width: 300px; height: 100px'></iframe>"
            ),
            _ => "<body style='margin: 0'><input id=i style='width: 200px; height: 40px'>\
                  <script>document.getElementById('i').oninput = e => \
                  console.log('typed', e.target.value)</script>"
                .to_owned(),
        };
        Reply::ok("text/html", body.as_bytes())
    });
    let mut tab = tab();
    tab.frame_at(SIZE.0, SIZE.1, FrameTime::at(Duration::ZERO));
    tab.navigate(url(&server, "a.localhost", "/top"));
    let mut lines = Vec::new();
    settle(&mut tab, &mut lines, "the frame shown", |tab, _| {
        *tab.load_state() == LoadState::Loaded && !tab.frame_roots().is_empty()
    });
    composed(&mut tab);
    tab.pointer_move(20.0, 20.0);
    tab.pointer_down(20.0, 20.0, Button::Primary, 1);
    tab.pointer_up(20.0, 20.0, Button::Primary, 1);
    settle(&mut tab, &mut lines, "the field focused", |tab, _| {
        tab.can_paste()
    });
    tab.insert_text("hi");
    settle(&mut tab, &mut lines, "the text typed", |_, lines| {
        lines.iter().any(|line| line.ends_with("typed hi"))
    });
}

#[test]
fn a_paste_goes_to_the_frame_that_has_the_focus_and_no_other() {
    let server = TestServer::plain(|request| {
        let host = request.header("Host").unwrap_or_default().to_owned();
        let port = host.rsplit(':').next().unwrap_or_default().to_owned();
        let hears = "<script>['keydown', 'copy', 'paste'].forEach(t => addEventListener(t, e => \
             console.log(location.pathname, t, e.clipboardData ? \
               e.clipboardData.getData('text') : '')))</script>";
        let body = match request.target.as_str() {
            "/top" => format!(
                "<body style='margin: 0'><iframe src='http://b.localhost:{port}/field' \
                 style='border: 0; width: 300px; height: 100px'></iframe><p>outside</p>{hears}"
            ),
            _ => format!(
                "<body style='margin: 0'><input id=i style='width: 200px; height: 40px'>{hears}"
            ),
        };
        Reply::ok("text/html", body.as_bytes())
    });
    let mut tab = tab();
    tab.frame_at(SIZE.0, SIZE.1, FrameTime::at(Duration::ZERO));
    tab.navigate(url(&server, "a.localhost", "/top"));
    let mut lines = Vec::new();
    settle(&mut tab, &mut lines, "the frame shown", |tab, _| {
        *tab.load_state() == LoadState::Loaded && !tab.frame_roots().is_empty()
    });
    composed(&mut tab);
    let press = |tab: &mut RemoteTab, y: f32| {
        tab.pointer_move(20.0, y);
        tab.pointer_down(20.0, y, Button::Primary, 1);
        tab.pointer_up(20.0, y, Button::Primary, 1);
    };
    press(&mut tab, 20.0);
    settle(&mut tab, &mut lines, "the field focused", |tab, _| {
        tab.can_paste()
    });
    tab.paste("for the frame");
    settle(&mut tab, &mut lines, "the frame's paste", |_, lines| {
        lines.iter().any(|line| line.contains("/field paste"))
    });
    // Pressed in, the page around it gets the next one.
    press(&mut tab, 250.0);
    tab.paste("for the page");
    settle(&mut tab, &mut lines, "the page's paste", |_, lines| {
        lines.iter().any(|line| line.contains("/top paste"))
    });
    let heard: Vec<&String> = lines.iter().filter(|line| line.contains("paste")).collect();
    assert_eq!(heard.len(), 2, "{lines:?}");
    assert!(
        heard[0].ends_with("/field paste for the frame"),
        "{lines:?}"
    );
    assert!(heard[1].ends_with("/top paste for the page"), "{lines:?}");
}

#[test]
fn a_frame_shown_elsewhere_stays_so_when_its_parent_navigates_it_home() {
    let server = server();
    let mut tab = tab();
    tab.navigate(url(&server, "a.localhost", "/back"));
    let mut lines = Vec::new();
    settle(
        &mut tab,
        &mut lines,
        "the frame back on the parent's site",
        |tab, _| {
            tab.frame_roots().iter().any(|(_, url)| {
                url.as_ref()
                    .is_some_and(|url| url.as_str().ends_with("/again"))
            })
        },
    );
    let roots = tab.frame_roots();
    assert_eq!(roots.len(), 1, "{roots:?}");
}

#[test]
fn a_parents_load_waits_for_its_frame_handed_over_however_late_the_browser_says_so() {
    let server = server();
    let mut tab = tab();
    tab.navigate(url(&server, "a.localhost", "/counted"));
    // The renderers go on without the tab. The frame shows a document of
    // its parent's site, then is sent to another site while its parent
    // still loads (an image comes late): the parent's renderer hears the
    // navigation moved long before the browser tells it the frame is
    // another renderer's, and its load must wait for that frame's: the
    // frame's element hears both documents load before it.
    thread::sleep(Duration::from_millis(2000));
    let mut lines = Vec::new();
    settle(&mut tab, &mut lines, "the parent's load", |_, lines| {
        lines.iter().any(|line| line.starts_with("load "))
    });
    assert!(lines.contains(&"load 2".to_owned()), "{lines:?}");
}

/// The renderer of a frame of another site, removed, is shut down once it
/// has shown nothing for the grace period (2026-11-19).
#[test]
fn a_removed_frames_renderer_goes_after_the_grace_period() {
    let server = server();
    let mut tab = tab();
    tab.set_retire_after(Duration::from_millis(300));
    tab.navigate(url(&server, "a.localhost", "/removed"));
    let mut lines = Vec::new();
    settle(&mut tab, &mut lines, "the frame shown", |tab, _| {
        !tab.frame_roots().is_empty()
    });
    let framing = tab.frame_roots()[0].0;
    settle(&mut tab, &mut lines, "the frame gone", |tab, lines| {
        lines.iter().any(|line| line == "removed") && tab.frame_roots().is_empty()
    });
    // Kept meanwhile, shut down after.
    assert!(tab.renderers().iter().any(|(number, _)| *number == framing));
    settle(&mut tab, &mut lines, "its renderer gone", |tab, _| {
        tab.renderers().iter().all(|(number, _)| *number != framing)
    });
    assert_eq!(tab.renderers().len(), 1, "{:?}", tab.renderers());
}

/// A frame of the same site put back within the grace period is shown by
/// the same renderer, no other started.
#[test]
fn a_frame_put_back_within_the_grace_period_reuses_its_renderer() {
    let server = server();
    let mut tab = tab();
    tab.set_retire_after(Duration::from_secs(5));
    tab.navigate(url(&server, "a.localhost", "/readded"));
    let mut lines = Vec::new();
    settle(&mut tab, &mut lines, "the frame shown", |tab, _| {
        !tab.frame_roots().is_empty()
    });
    let framing = tab.frame_roots()[0].0;
    let (started, _) = tab.renderers_launched();
    settle(&mut tab, &mut lines, "the frame back", |tab, lines| {
        lines.iter().any(|line| line == "added") && !tab.frame_roots().is_empty()
    });
    assert_eq!(tab.frame_roots()[0].0, framing);
    assert_eq!(tab.renderers_launched().0, started);
}

/// A renderer whose site is in the tab's history stays, for going back.
#[test]
fn a_renderer_of_a_site_in_the_history_stays() {
    let server = server();
    let mut tab = tab();
    tab.set_retire_after(Duration::from_millis(200));
    tab.navigate(url(&server, "b.localhost", "/still"));
    let mut lines = Vec::new();
    settle(&mut tab, &mut lines, "the first page", |tab, _| {
        tab.load_state() == &LoadState::Loaded
    });
    let first = tab.shown_renderer().expect("a renderer");
    tab.navigate(url(&server, "a.localhost", "/same"));
    settle(&mut tab, &mut lines, "the second page", |tab, _| {
        tab.load_state() == &LoadState::Loaded && tab.shown_renderer() != Some(first)
    });
    let waited = Instant::now();
    settle(&mut tab, &mut lines, "past the grace period", |_, _| {
        waited.elapsed() > Duration::from_millis(800)
    });
    assert!(tab.renderers().iter().any(|(number, _)| *number == first));
}

/// A frame of another site is shown by its own renderer, and its parent's
/// handle on it is another origin's window (G90, 2026-11-20): its
/// document refused (SecurityError, `contentDocument` null), and a
/// `javascript:` URL set into it runs nowhere, as Chrome's refuses it.
/// The frame's initial `about:blank` left behind here answers nothing.
#[test]
fn a_frame_of_another_renderer_is_another_origins_window_to_its_parent() {
    let server = server();
    let mut tab = tab();
    tab.frame_at(SIZE.0, SIZE.1, FrameTime::at(Duration::ZERO));
    tab.navigate(url(&server, "a.localhost", "/reached"));
    let mut lines = Vec::new();
    settle(&mut tab, &mut lines, "the reach", |_, lines| {
        lines.iter().any(|line| line == "after")
    });
    assert!(
        lines.contains(&"reach SecurityError true".to_owned()),
        "{lines:?}"
    );
    assert!(
        !lines.iter().any(|line| line.starts_with("parent got ran")),
        "{lines:?}"
    );
}

/// A renderer that says its crypto lane left dead work past its bound
/// (G255 step 7) gets no new document of its site: the next goes to a
/// new renderer, and it goes once it shows nothing, though the tab's
/// history holds its site.
#[test]
fn a_retiring_renderer_gets_no_new_document_and_goes() {
    let server = server();
    let mut tab = tab();
    tab.navigate(url(&server, "a.localhost", "/same"));
    let mut lines = Vec::new();
    settle(&mut tab, &mut lines, "the first page", |tab, _| {
        tab.load_state() == &LoadState::Loaded
    });
    let first = tab.shown_renderer().expect("a renderer");
    tab.told(first, crate::ipc::ToBrowser::Retire { view: 0 })
        .expect("taken");
    // Shown, it stays.
    assert!(tab.renderers().iter().any(|(number, _)| *number == first));
    tab.navigate(url(&server, "a.localhost", "/same"));
    settle(
        &mut tab,
        &mut lines,
        "the same site's next page",
        |tab, _| {
            tab.load_state() == &LoadState::Loaded
                && tab.shown_renderer().is_some_and(|n| n != first)
        },
    );
    settle(
        &mut tab,
        &mut lines,
        "the retiring renderer gone",
        |tab, _| tab.renderers().iter().all(|(number, _)| *number != first),
    );
}

#[test]
fn a_frame_of_another_site_sends_the_top_only_where_a_link_of_a_page_goes() {
    for (to, said) in [
        ("about:settings", "the browser's own pages"),
        ("file:///no/such/file.txt", "files on this computer"),
        ("data:text/html,x", "data: address"),
        ("mailto:a@b.test", "mailto: links open in another program"),
    ] {
        let server = TestServer::plain(move |request| {
            let host = request.header("Host").unwrap_or_default();
            let port = host.rsplit(':').next().unwrap_or_default();
            let body = match request.target.as_str() {
                "/page" => format!(
                    "<title>page</title><iframe src='http://b.localhost:{port}/framed'></iframe>\
                     <script>onload = () => frames[0].postMessage('go', '*')</script>"
                ),
                _ => format!("<script>onmessage = () => {{ top.location = '{to}' }}</script>"),
            };
            Reply::ok("text/html", body.as_bytes())
        });
        let port = server.url("/").port().expect("a port");
        let page = Url::parse(&format!("http://a.localhost:{port}/page")).expect("a URL");
        let mut tab = tab();
        tab.navigate(page.clone());
        let mut notice = None;
        settle(&mut tab, &mut Vec::new(), to, |tab, _| {
            notice = notice.take().or_else(|| tab.take_notice());
            notice.is_some() && *tab.load_state() == LoadState::Loaded
        });
        assert_eq!(tab.frame_roots().len(), 1, "{to}");
        assert!(
            notice.as_deref().is_some_and(|n| n.contains(said)),
            "{to}: {notice:?}"
        );
        assert_eq!(tab.url(), Some(&page), "{to}");
    }
}

#[test]
fn a_frame_of_another_site_sends_the_top_to_another_page_in_its_own_name() {
    const WAYS: [(&str, &str, &str); 5] = [
        ("top.location = T", "GET", ""),
        ("top.location.replace(T)", "GET", ""),
        ("a.href = T; a.click()", "GET", ""),
        ("form.action = T; form.submit()", "GET", "?n=1"),
        (
            "form.action = T; form.setAttribute('method', 'post'); form.submit()",
            "POST",
            "",
        ),
    ];
    // What the frame runs, as a script's string: the way of number `n` to
    // a page of `host`, `asked` being the two with a dash between.
    fn go(asked: &str, port: &str) -> String {
        let (host, n) = asked.split_once('-').expect("a host and a number");
        let (way, ..) = WAYS[n.parse::<usize>().expect("a number")];
        format!(
            "{:?}",
            format!("const T = 'http://{host}.localhost:{port}/next-{asked}'; {way}")
        )
    }
    let server = TestServer::plain(|request| {
        let host = request.header("Host").unwrap_or_default();
        let port = host.rsplit(':').next().unwrap_or_default();
        let body = match request.target.split('?').next().unwrap_or_default() {
            "/set" => {
                return Reply::with_fields(
                    200,
                    &[
                        ("Content-Type", "text/html"),
                        ("Set-Cookie", "lax=1; SameSite=Lax"),
                        ("Set-Cookie", "strict=1; SameSite=Strict"),
                    ],
                    b"<title>set</title>",
                );
            }
            "/page" => format!(
                "<iframe src='http://b.localhost:{port}/framed'></iframe>\
                 <script>onload = () => frames[0].postMessage({}, '*')</script>",
                go(
                    request
                        .target
                        .split_once('?')
                        .map_or("", |(_, asked)| asked),
                    port
                )
            ),
            "/framed" => {
                "<a id=a target=_top>a</a><form id=form target=_top><input name=n value=1>\
                          </form><script>onmessage = (e) => eval(e.data)</script>"
                    .to_owned()
            }
            _ => "<title>next</title><p>next".to_owned(),
        };
        Reply::ok("text/html", body.as_bytes())
    });
    let port = server.url("/").port().expect("a port");
    let at = |host: &str, path: &str| {
        Url::parse(&format!("http://{host}.localhost:{port}{path}")).expect("a URL")
    };
    let mut tab = tab();
    let mut arrive = |url: Url, wanted: &Url| {
        tab.navigate(url);
        settle(&mut tab, &mut Vec::new(), wanted.as_str(), |tab, _| {
            tab.url() == Some(wanted) && *tab.load_state() == LoadState::Loaded
        });
    };
    for host in ["a", "c"] {
        arrive(at(host, "/set"), &at(host, "/set"));
    }
    // To a page of the top's site and to one of a third.
    for (host, n) in ["a", "c"]
        .into_iter()
        .flat_map(|host| (0..WAYS.len()).map(move |n| (host, n)))
    {
        let (way, method, query) = WAYS[n];
        let next = format!("/next-{host}-{n}{query}");
        arrive(at("a", &format!("/page?{host}-{n}")), &at(host, &next));
        let requests = server.requests();
        let asked: Vec<_> = (requests.iter())
            .filter(|request| request.target == next)
            .collect();
        assert_eq!(asked.len(), 1, "{way} to {host}");
        let said = ["Cookie", "Sec-Fetch-Site", "Sec-Fetch-User", "Origin"]
            .map(|name| asked[0].header(name).unwrap_or("-"));
        // Another site's asking: a cookie that is Lax goes with a GET, and
        // the frame's origin with a POST.
        let b = at("b", "/").origin().serialization();
        let wanted = match method {
            "GET" => ["lax=1", "cross-site", "-", "-"],
            _ => ["-", "cross-site", "-", b.as_str()],
        };
        assert_eq!(said, wanted, "{way} to {host}");
        assert_eq!(asked[0].method, method, "{way} to {host}");
        assert_eq!(
            asked[0].body,
            if method == "POST" { &b"n=1"[..] } else { b"" }
        );
    }
}

/// The way of a card check: the shop's page has the bank's frame, which
/// sends the top to the shop, which sends it on to its thanks or to
/// another site's; the person then reloads it, goes back and comes again.
#[test]
fn a_frame_of_another_site_sends_the_top_on_by_a_redirect_and_the_way_back_stands() {
    let server = TestServer::plain(|request| {
        let host = request.header("Host").unwrap_or_default();
        let port = host.rsplit(':').next().unwrap_or_default();
        let (path, asked) = request
            .target
            .split_once('?')
            .unwrap_or((request.target.as_str(), ""));
        let body = match path {
            "/shop" => format!(
                "<title>shop</title><iframe src='http://bank.localhost:{port}/check?{asked}'></iframe>                 <script>onload = () => frames[0].postMessage('', '*')</script>"
            ),
            "/check" => format!(
                "<form id=form target=_top method={} action='http://shop.localhost:{port}/paid?{asked}'>                 <input name=n value=1></form><script>onmessage = () => form.submit()</script>",
                asked.split('-').next().unwrap_or_default()
            ),
            "/paid" => {
                let mut asked = asked.split('-').skip(1);
                let status = asked.next().map_or(0, |status| status.parse().unwrap_or(0));
                let to = asked.next().unwrap_or_default();
                let to = format!("http://{to}.localhost:{port}/thanks");
                return Reply::with_fields(status, &[("Location", &to)], b"");
            }
            _ => "<title>thanks</title>".to_owned(),
        };
        Reply::ok("text/html", body.as_bytes())
    });
    let port = server.url("/").port().expect("a port");
    let at = |host: &str, path: &str| {
        Url::parse(&format!("http://{host}.localhost:{port}{path}")).expect("a URL")
    };
    for (status, to) in [(302, "shop"), (302, "other"), (307, "shop"), (307, "other")] {
        let mut tab = tab();
        let what = format!("{status} to {to}");
        let shop = at("shop", &format!("/shop?post-{status}-{to}"));
        let thanks = at(to, "/thanks");
        let before = server.requests().len();
        tab.navigate(shop.clone());
        let stands = |tab: &RemoteTab, title: &str, url: &Url| {
            assert_ne!(
                *tab.load_state(),
                LoadState::Failed(crate::LoadError::Lost),
                "{what}"
            );
            tab.title() == title && tab.url() == Some(url) && *tab.load_state() == LoadState::Loaded
        };
        settle(&mut tab, &mut Vec::new(), &what, |tab, _| {
            stands(tab, "thanks", &thanks)
        });
        let asked: Vec<_> = (server.requests()[before..].iter())
            .filter(|request| request.target.starts_with("/paid") || request.target == "/thanks")
            .map(|request| {
                let origin = request.header("Origin").unwrap_or("-").to_owned();
                (request.method.clone(), origin, request.body.clone())
            })
            .collect();
        let bank = at("bank", "/").origin().serialization();
        let sent = |origin: &str| ("POST".to_owned(), origin.to_owned(), b"n=1".to_vec());
        let last = match (status, to) {
            (302, _) => ("GET".to_owned(), "-".to_owned(), Vec::new()),
            // Sent on by the shop to another site, it is no one's.
            (_, "other") => sent("null"),
            _ => sent(&bank),
        };
        assert_eq!(asked, [sent(&bank), last], "{what}");
        // The person's own ways to it, none of them the bank's any more. A
        // form sent again is asked about first, by a page of the browser's.
        let again = |tab: &RemoteTab| {
            assert_ne!(
                *tab.load_state(),
                LoadState::Failed(crate::LoadError::Lost),
                "{what}"
            );
            tab.url() == Some(&thanks) && *tab.load_state() != LoadState::Loading
        };
        tab.reload();
        settle(&mut tab, &mut Vec::new(), &what, |tab, _| again(tab));
        tab.go_back();
        settle(&mut tab, &mut Vec::new(), &what, |tab, _| {
            stands(tab, "shop", &shop)
        });
        tab.go_forward();
        settle(&mut tab, &mut Vec::new(), &what, |tab, _| again(tab));
    }
}
