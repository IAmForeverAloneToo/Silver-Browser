//! Page zoom through renderers (G281): a host's page zoomed before its
//! first script, in whatever renderer shows it, a change heard as it is
//! made, the frames of other sites at their page's zoom, the wheel's
//! turns left to the browser, and no renderer told of a host it shows
//! no page of.

use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use net::test_server::{Reply, TestServer};

use super::zoom::ZoomsTold;
use super::{RemoteTab, ThreadLauncher};
use crate::ipc::{self, Sender, ToRenderer};
use crate::view::View;
use crate::zoom::{Zoom, ZoomChange, Zooms};
use crate::{Button, Context, FrameTime, Modifiers, Url};

const WAIT: Duration = Duration::from_secs(30);
const SIZE: (u32, u32) = (400, 300);

fn fonts() -> text::FontCollection {
    text::FontCollection::from_bytes(text::TEST_FONT.to_vec(), 0).expect("the bundled font parses")
}

fn tab(context: &Context) -> RemoteTab {
    let launcher = Arc::new(ThreadLauncher::with_fonts(fonts()));
    let mut tab = RemoteTab::in_context_with_cap(launcher, fonts(), 16, false, context);
    tab.set_viewport(SIZE.0, SIZE.1);
    tab.set_scripting(true);
    tab.set_window_focus(true);
    let began = Instant::now();
    tab.set_clock(Arc::new(move || began.elapsed()));
    tab
}

/// The console's new lines, a frame's as its page's.
fn said(tab: &mut RemoteTab) -> Vec<String> {
    let lines = tab.take_console().into_iter().map(|entry| entry.text);
    lines
        .map(|line| match line.strip_prefix("[frame ") {
            Some(of) => of.split_once("] ").expect("its frame's address").1.into(),
            None => line,
        })
        .collect()
}

/// Takes what the renderers say, drawing what they draw, until the
/// console has a line `line`; the lines up to it.
#[track_caller]
fn until(tab: &mut RemoteTab, line: &str) -> Vec<String> {
    let mut lines = Vec::new();
    let _: () = drawn_until(tab, |tab| {
        lines.extend(said(tab));
        lines.iter().any(|said| said == line).then_some(())
    });
    lines
}

/// Takes what the renderers say, drawing what they draw, until `done`
/// gives something.
#[track_caller]
fn drawn_until<T>(tab: &mut RemoteTab, mut done: impl FnMut(&mut RemoteTab) -> Option<T>) -> T {
    let began = Instant::now();
    loop {
        tab.poll_network();
        tab.run_tasks();
        if tab.needs_frame() {
            let time = FrameTime::at(began.elapsed());
            tab.frame_at(SIZE.0, SIZE.1, time);
        }
        if let Some(done) = done(tab) {
            return done;
        }
        assert!(
            began.elapsed() < WAIT,
            "not in time: {:?} {:?}",
            tab.renderers(),
            tab.frame_roots()
        );
        thread::sleep(Duration::from_millis(2));
    }
}

/// The window's first frame, before which no renderer draws one.
fn shown(tab: &mut RemoteTab) {
    tab.frame_at(SIZE.0, SIZE.1, FrameTime::at(Duration::ZERO));
}

/// Pages that say the size their first script reads and each `resize`,
/// one with a frame of another site's.
fn server() -> TestServer {
    TestServer::plain(|request| {
        let host = request.header("Host").unwrap_or_default().to_owned();
        let port = host.rsplit(':').next().unwrap_or_default().to_owned();
        let name = request.target.trim_start_matches('/').to_owned();
        let size = format!(
            "<body style='margin:0'><script>const say = (what) => \
             console.log('{name}', what, Math.round(devicePixelRatio * 100), innerWidth, \
             innerHeight); say('first'); onresize = () => say('resized'); \
             onload = () => console.log('{name} loaded');</script>"
        );
        let body = match name.as_str() {
            "framing" => format!(
                "{size}<iframe src='http://b.localhost:{port}/framed' style='border:0;\
                 margin:10px;width:100px;height:80px'></iframe>"
            ),
            "framed" => format!(
                "{size}<div style='height:500px'></div><script>\
                 onclick = (e) => console.log('click', e.clientX, e.clientY);\
                 onscroll = () => console.log('scrolled')</script>"
            ),
            "text" => format!(
                "{size}<div id=d style='font:20px/30px serif;white-space:nowrap'>\
                 one two three four<br>five six seven eight</div><script>\
                 const at = (node, offset) => {{ const r = document.createRange(); \
                 r.setStart(node, offset); r.setEnd(node, offset + 1); \
                 const b = r.getBoundingClientRect(); \
                 return [b.left + 1, b.top + b.height / 2]; }}; \
                 onresize = () => console.log('at', Math.round(devicePixelRatio * 100), \
                 ...at(d.firstChild, 4), ...at(d.lastChild, 6)); onresize()</script>"
            ),
            "tall" => format!("{size}<div style='height:2000px'></div>"),
            "holds" => format!(
                "{size}<script>addEventListener('wheel', (e) => {{ e.preventDefault(); \
                 console.log('held', e.ctrlKey) }}, {{ passive: false }})</script>"
            ),
            _ => size,
        };
        Reply::ok("text/html", body.as_bytes())
    })
}

fn url(server: &TestServer, host: &str, path: &str) -> Url {
    Url::parse(&format!("http://{host}:{}{path}", server.port())).expect("a URL")
}

/// `context`'s zoom of `url`'s host is `percent` from now on.
fn zoomed(context: &Context, url: &Url, percent: u16) {
    context.change_zoom(url, ZoomChange::Reset);
    let by = match percent < 100 {
        true => ZoomChange::Out,
        false => ZoomChange::In,
    };
    while context.zoom_of(url).percent() != percent {
        let before = context.zoom_of(url);
        context.change_zoom(url, by);
        assert_ne!(context.zoom_of(url), before, "{percent} is no step");
    }
    assert_eq!(context.zoom_of(url).percent(), percent);
}

#[test]
fn a_hosts_pages_are_zoomed_before_their_first_script_in_any_renderer() {
    let server = server();
    let context = Context::new();
    zoomed(&context, &url(&server, "a.localhost", "/"), 150);
    let mut tab = tab(&context);
    // In the first renderer, and in the next, handed over to it. The
    // window has drawn no frame yet, and its page has its size.
    tab.navigate(url(&server, "b.localhost", "/one"));
    let lines = until(&mut tab, "one loaded");
    assert!(
        lines.contains(&"one first 100 400 300".to_owned()),
        "{lines:?}"
    );
    shown(&mut tab);
    tab.navigate(url(&server, "a.localhost", "/two"));
    let lines = until(&mut tab, "two loaded");
    assert!(
        lines.contains(&"two first 150 267 200".to_owned()),
        "{lines:?}"
    );
    // Changed while it shows: a `resize`, and none before.
    assert!(
        !lines.iter().any(|line| line.contains("resized")),
        "{lines:?}"
    );
    zoomed(&context, &url(&server, "a.localhost", "/"), 200);
    tab.follow_zoom();
    until(&mut tab, "two resized 200 200 150");
    assert_eq!(tab.scale_factor(), 1.0, "the window's is its own");
    // Another page of the host in the renderer that has the zoom.
    tab.navigate(url(&server, "a.localhost", "/three"));
    let lines = until(&mut tab, "three loaded");
    assert!(
        lines.contains(&"three first 200 200 150".to_owned()),
        "{lines:?}"
    );
}

#[test]
fn a_frame_of_another_site_is_at_its_pages_zoom_and_takes_the_pointer_in_it() {
    let server = server();
    let context = Context::new();
    zoomed(&context, &url(&server, "a.localhost", "/"), 200);
    // The frame's own host's zoom is for its pages alone.
    zoomed(&context, &url(&server, "b.localhost", "/"), 110);
    let mut tab = tab(&context);
    shown(&mut tab);
    tab.navigate(url(&server, "a.localhost", "/framing"));
    let mut lines = until(&mut tab, "framing loaded");
    if !lines.contains(&"framed loaded".to_owned()) {
        lines.extend(until(&mut tab, "framed loaded"));
    }
    let first = lines
        .iter()
        .find(|line| line.starts_with("framed first"))
        .expect("it ran");
    assert!(first.starts_with("framed first 200 "), "{first}");
    // The frame's corner is 10 of the page's pixels in, 20 of the
    // window's: the click is 15 of the frame's from it.
    let at = (50.0, 50.0);
    let began = Instant::now();
    let mut heard = Vec::new();
    while !heard.iter().any(|line: &String| line.starts_with("click")) {
        tab.pointer_move(at.0, at.1);
        tab.pointer_down(at.0, at.1, Button::Primary, 1);
        tab.pointer_up(at.0, at.1, Button::Primary, 1);
        tab.poll_network();
        tab.run_tasks();
        tab.frame_at(SIZE.0, SIZE.1, FrameTime::at(began.elapsed()));
        heard.extend(said(&mut tab));
        assert!(began.elapsed() < WAIT, "no click: {heard:?}");
        thread::sleep(Duration::from_millis(5));
    }
    assert!(heard.contains(&"click 15 15".to_owned()), "{heard:?}");
}

#[test]
fn a_turn_of_the_wheel_with_ctrl_is_the_browsers_unless_the_page_holds_it() {
    let server = server();
    let context = Context::new();
    let mut tab = tab(&context);
    shown(&mut tab);
    tab.navigate(url(&server, "a.localhost", "/tall"));
    until(&mut tab, "tall loaded");
    let ctrl = Modifiers {
        ctrl: true,
        ..Modifiers::default()
    };
    tab.set_modifiers(ctrl);
    tab.wheel(50.0, 50.0, -40.0);
    let left = |tab: &mut RemoteTab| {
        let began = Instant::now();
        loop {
            tab.poll_network();
            let left = tab.take_wheel_left();
            if left != 0.0 {
                return left;
            }
            assert!(began.elapsed() < WAIT, "no turn left");
            thread::sleep(Duration::from_millis(2));
        }
    };
    assert_eq!(left(&mut tab), -40.0);
    // Zoomed, a turn is as long.
    zoomed(&context, &url(&server, "a.localhost", "/"), 200);
    tab.follow_zoom();
    until(&mut tab, "tall resized 200 200 150");
    // The scrollbar is as wide in the window, and its thumb, a 13th of it
    // now, no shorter than one may be there.
    let began = Instant::now();
    let bar = loop {
        tab.poll_network();
        tab.run_tasks();
        tab.frame_at(SIZE.0, SIZE.1, FrameTime::at(began.elapsed()));
        match tab.scrollbar() {
            Some(bar) if bar.thumb_h == paint::SCROLLBAR_MIN_THUMB => break bar,
            bar => assert!(began.elapsed() < WAIT, "{bar:?}"),
        }
        thread::sleep(Duration::from_millis(5));
    };
    let width = crate::SCROLLBAR_WIDTH;
    assert_eq!((bar.x, bar.w), (SIZE.0 as f32 - width, width));
    tab.wheel(50.0, 50.0, 40.0);
    assert_eq!(left(&mut tab), 40.0);
    // A page that cancels the event keeps the turn: the next, let go, is
    // the first the browser hears of.
    tab.navigate(url(&server, "a.localhost", "/holds"));
    until(&mut tab, "holds loaded");
    tab.wheel(50.0, 50.0, 40.0);
    until(&mut tab, "held true");
    tab.poll_network();
    assert_eq!(tab.take_wheel_left(), 0.0);
}

#[test]
fn a_drag_selects_and_copies_what_is_under_the_pointer_at_any_zoom() {
    let server = server();
    let context = Context::new();
    let mut tab = tab(&context);
    shown(&mut tab);
    tab.navigate(url(&server, "a.localhost", "/text"));
    for percent in [100, 50, 150] {
        zoomed(&context, &url(&server, "a.localhost", "/"), percent);
        tab.follow_zoom();
        // Where the page says the characters are, in its own pixels.
        let start = format!("at {percent} ");
        let places: Vec<f32> = drawn_until(&mut tab, |tab| {
            let lines = said(tab);
            let places = lines.iter().find_map(|line| line.strip_prefix(&start))?;
            Some(places.split(' ').map(|n| n.parse().unwrap()).collect())
        });
        let window: Vec<f32> = places
            .iter()
            .map(|at| at * f32::from(percent) / 100.0)
            .collect();
        tab.pointer_move(window[0], window[1]);
        tab.pointer_down(window[0], window[1], Button::Primary, 1);
        tab.pointer_move(window[0] + 10.0, window[1]);
        tab.pointer_move(window[2], window[3]);
        tab.pointer_up(window[2], window[3], Button::Primary, 1);
        assert_eq!(tab.copy(), None, "the answer comes later");
        let copied = drawn_until(&mut tab, |tab| tab.take_copied());
        let text = "two three four\nfive s".to_owned();
        assert_eq!(copied, (text, false), "at {percent}");
        // A press elsewhere, so that the next drag selects anew.
        tab.pointer_down(300.0, 250.0, Button::Primary, 1);
        tab.pointer_up(300.0, 250.0, Button::Primary, 1);
    }
}

/// What was sent on `renderer`'s pipe, up to its end.
fn heard(mut from: impl std::io::Read) -> Vec<(String, u16)> {
    let mut heard = Vec::new();
    while let Ok(Some(message)) = ipc::read_message::<ToRenderer>(&mut from) {
        let ToRenderer::Zoom { host, percent } = message else {
            panic!("{message:?}");
        };
        heard.push((host, percent));
    }
    heard
}

#[test]
fn a_renderer_hears_the_zooms_of_the_hosts_it_is_given_pages_of_alone() {
    let zoom = |percent| Zoom::of(percent).expect("a step");
    let zooms = Arc::new(Mutex::new(Zooms::default()));
    let set = |host: &str, percent| zooms.lock().unwrap().set(host, zoom(percent));
    set("a.test", 110);
    set("secret.test", 125);
    let told = ZoomsTold::new(zooms.clone());
    let ((_one_in, one_out), (one, _)) = ipc::duplex();
    let ((_two_in, two_out), (two, _)) = ipc::duplex();
    told.started(1, Sender::new(one_out));
    told.started(2, Sender::new(two_out));
    let page = |text: &str| Url::parse(text).unwrap();
    told.page(1, &page("https://a.test/x"));
    told.page(1, &page("https://a.test/again"));
    told.page(2, &page("https://b.test/"));
    // A renderer's word on its page is good for a host it was given.
    assert_eq!(told.of(1, &page("https://a.test/")), zoom(110));
    assert_eq!(told.of(2, &page("https://a.test/")), Zoom::ACTUAL);
    assert_eq!(told.of(1, &page("https://secret.test/")), Zoom::ACTUAL);
    // None is said of one at 100, till it changes.
    set("b.test", 90);
    set("secret.test", 150);
    set("a.test", 100);
    told.changed();
    told.changed();
    // Gone, a renderer is told nothing.
    told.gone(2);
    set("b.test", 80);
    told.changed();
    told.gone(1);
    drop(told);
    let said = |list: &[(&str, u16)]| -> Vec<(String, u16)> {
        list.iter().map(|&(h, p)| (h.to_owned(), p)).collect()
    };
    assert_eq!(heard(one), said(&[("a.test", 110), ("a.test", 100)]));
    assert_eq!(heard(two), said(&[("b.test", 90)]));
}
