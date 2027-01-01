//! The engine's event loop (M26, `docs/design/events.md`): timers run
//! as tasks when the engine's clock says they are due, in their order,
//! each with its microtask checkpoint, clamped as HTML says, for the
//! document shown and for the one on its way.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use net::test_server::{Reply, TestServer};

use super::tests::load_all;
use crate::LoadState;
use crate::testing::*;

/// `body` served, loaded with scripts on and a clock the test moves; the
/// tab, the clock and the server, which must outlive the page's fetches.
fn timed(body: &'static str) -> (Tab, HandClock, TestServer) {
    let server = serve(move |path| match path {
        "/page.html" => Some(html(body)),
        _ => None,
    });
    let mut tab = Tab::new();
    let clock = tab.hand_clock();
    tab.engine.set_scripting(true);
    load_all(&mut tab, server.url("/page.html"));
    (tab, clock, server)
}

/// The console's lines since they were last taken.
fn lines(tab: &mut Tab) -> Vec<String> {
    tab.engine
        .take_console()
        .into_iter()
        .map(|entry| entry.text)
        .collect()
}

/// Moves the clock on by `ms` and runs the tasks then due; the lines
/// they logged.
fn after(tab: &mut Tab, clock: &HandClock, ms: u64) -> Vec<String> {
    clock.advance(ms);
    tab.engine.run_tasks();
    lines(tab)
}

#[test]
fn timers_run_as_tasks_when_due_in_the_order_they_were_set() {
    let (mut tab, clock, _server) = timed(
        "<script>\
         setTimeout(function () { console.log('a1'); }, 1);\
         setTimeout(function () { console.log('a0'); }, 0);\
         setTimeout(function () { console.log('b0'); });\
         setTimeout(function () { console.log('m-timer'); \
           Promise.resolve().then(function () { console.log('m-micro'); }); }, 2);\
         setTimeout(function () { console.log('m-after'); }, 2);\
         setTimeout(function (x) { console.log('args', x, this === window); }, 5, 'x');\
         setTimeout(\"console.log('string')\", 5);\
         var gone = setTimeout(function () { console.log('cleared'); }, 3);\
         clearTimeout(gone);\
         console.log('script');\
         </script>",
    );
    assert_eq!(lines(&mut tab), ["script"]);
    assert_eq!(tab.engine.next_task_at(), Some(Duration::ZERO));
    assert_eq!(after(&mut tab, &clock, 0), ["a0", "b0"]);
    assert_eq!(tab.engine.next_task_at(), Some(Duration::from_millis(1)));
    assert_eq!(after(&mut tab, &clock, 1), ["a1"]);
    // A microtask queued in a timer runs before the next timer.
    assert_eq!(
        after(&mut tab, &clock, 1),
        ["m-timer", "m-micro", "m-after"]
    );
    // The cleared timer is gone from the host's queue too.
    assert_eq!(tab.engine.next_task_at(), Some(Duration::from_millis(5)));
    assert_eq!(after(&mut tab, &clock, 2), Vec::<String>::new());
    assert_eq!(after(&mut tab, &clock, 1), ["args x true", "string"]);
    assert_eq!(tab.engine.next_task_at(), None);
}

#[test]
fn nested_timers_wait_4ms_past_the_fifth_level_and_intervals_repeat() {
    let (mut tab, clock, _server) = timed(
        "<script>\
         var level = 0;\
         function nest() { level++; console.log('nest ' + level); \
           if (level < 8) setTimeout(nest, 0); }\
         setTimeout(nest, 0);\
         var n = 0;\
         var tick = setInterval(function () { n++; console.log('tick ' + n); \
           if (n === 3) clearInterval(tick); }, 10);\
         </script>",
    );
    // HTML: a timer set by a task nested more than five deep waits 4ms,
    // as in the reference browser.
    assert_eq!(
        after(&mut tab, &clock, 0),
        ["nest 1", "nest 2", "nest 3", "nest 4", "nest 5", "nest 6"]
    );
    assert_eq!(tab.engine.next_task_at(), Some(Duration::from_millis(4)));
    assert_eq!(after(&mut tab, &clock, 4), ["nest 7"]);
    assert_eq!(after(&mut tab, &clock, 4), ["nest 8"]);
    assert_eq!(after(&mut tab, &clock, 2), ["tick 1"]);
    assert_eq!(after(&mut tab, &clock, 10), ["tick 2"]);
    assert_eq!(after(&mut tab, &clock, 10), ["tick 3"]);
    assert_eq!(after(&mut tab, &clock, 10), Vec::<String>::new());
    assert_eq!(tab.engine.next_task_at(), None);
}

#[test]
fn a_timer_that_fails_is_reported_alone_and_its_changes_reach_the_frame() {
    let server = serve(|path| match path {
        "/page.html" => Some(html(
            "<p id=p>x</p><script>\
             setTimeout(function () { throw new Error('boom'); });\
             setTimeout(function () { for (;;) {} });\
             setTimeout(function () { document.getElementById('p').textContent = 'changed'; \
               console.log(performance.now()); });\
             console.log(performance.now(), performance.timeOrigin > 1.6e12);\
             </script>",
        )),
        _ => None,
    });
    let mut tab = Tab::new();
    let clock = tab.hand_clock();
    tab.engine.set_scripting(true);
    tab.engine.script_limits = js::Limits {
        steps: 50,
        ..js::Limits::default()
    };
    clock.advance(2);
    load_all(&mut tab, server.url("/page.html"));
    assert_eq!(lines(&mut tab), ["0 true"]);
    tab.engine.frame(200, 100);
    assert!(!tab.engine.needs_frame());
    clock.advance(7);
    assert!(tab.engine.run_tasks());
    let logged = lines(&mut tab);
    let page = server.url("/page.html");
    assert_eq!(
        logged,
        [
            format!("Uncaught Error: boom at {page}:1:36"),
            format!("Script ran too long and was stopped at {page}:1:1"),
            "7".to_owned()
        ]
    );
    let document = tab.engine.document();
    let p = document
        .subtree(document.root())
        .find(|&node| document.attr(node, "id") == Some("p"))
        .expect("the paragraph");
    assert_eq!(document.text_content(p), "changed");
}

#[test]
fn timers_stay_with_their_document() {
    let server = serve(|path| match path {
        "/one.html" => Some(html(
            "<script>setTimeout(function () { console.log('one'); }, 5);</script>",
        )),
        "/two.html" => Some(html("<p>two</p>")),
        _ => None,
    });
    let mut tab = Tab::new();
    let clock = tab.hand_clock();
    tab.engine.set_scripting(true);
    load_all(&mut tab, server.url("/one.html"));
    // Its icon's fetch done too: a page left with a fetch in flight is
    // not kept.
    tab.settle();
    load_all(&mut tab, server.url("/two.html"));
    assert_eq!(after(&mut tab, &clock, 10), Vec::<String>::new());
    assert_eq!(tab.engine.next_task_at(), None);
    // Shown again from the back-forward cache, its timer is overdue.
    tab.engine.go_back();
    tab.wait_until(|engine| engine.load_state() == &LoadState::Loaded);
    assert!(tab.engine.next_task_at().is_some());
    assert_eq!(after(&mut tab, &clock, 0), ["one"]);
}

#[test]
fn a_document_on_its_way_runs_its_timers_before_it_is_shown() {
    // The head comes at once, the body 300ms later: the document is not
    // shown until it has a body, and its timer runs meanwhile.
    // The head is long enough to be known as HTML at once.
    let first = format!(
        "<script>setTimeout(function () {{ console.log('timer'); }});</script><!--{}-->",
        "x".repeat(1500)
    );
    let rest = "<body><script>console.log('rest');</script>";
    let head = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: {}\r\n\r\n{first}",
        first.len() + rest.len()
    );
    let server = TestServer::plain(move |_| {
        Reply::Pieces(vec![
            (Duration::ZERO, head.clone().into_bytes()),
            (Duration::from_millis(300), rest.as_bytes().to_vec()),
        ])
    });
    let mut tab = Tab::new();
    let clock = tab.hand_clock();
    tab.engine.set_scripting(true);
    let url = server.url("/page.html");
    tab.engine.navigate(url.clone());
    let deadline = Instant::now() + WAIT;
    while !(tab.engine.url() == Some(&url) && tab.engine.load_state() == &LoadState::Loaded) {
        assert!(Instant::now() < deadline, "the page loads in time");
        tab.engine.poll_network();
        clock.advance(1);
        tab.engine.run_tasks();
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(lines(&mut tab), ["timer", "rest"]);
}

#[test]
fn a_document_may_set_no_more_than_its_timers() {
    let (mut tab, _clock, _server) = timed(
        "<script>\
         try { for (var i = 0; i < 100001; i++) setTimeout(function () {}, 1000); } \
         catch (e) { console.log(i, String(e)); }\
         </script>",
    );
    assert_eq!(
        lines(&mut tab),
        ["100000 RangeError: No more than 100000 timers may be set."]
    );
}

#[test]
fn a_message_to_the_window_is_a_task_for_its_target_origin() {
    let (mut tab, clock, _server) = timed(
        "<script>\
         window.onmessage = function (e) { var d = e.data; console.log('message', \
           d instanceof Array ? Array.from(d[0]) + ' ' + d[0].constructor.name + ' ' + \
           Object.is(d[1], -0) : JSON.stringify(d), \
           e.origin === location.origin, e.source === window, e.isTrusted, e.ports.length); \
           if (!window.timed) { window.timed = setTimeout(function () { console.log('timer'); }); } };\
         window.postMessage({ a: [1, 2] }, '*');\
         window.postMessage('own', '/');\
         window.postMessage('other', 'https://other.test');\
         window.postMessage('options', { targetOrigin: location.origin + '/any/path' });\
         window.postMessage('default', {});\
         var u = new Uint8Array([1, 250]);\
         window.postMessage([u, -0], '*', [u.buffer]);\
         console.log('detached', u.byteLength);\
         try { window.postMessage('x', 'nope'); } catch (e) { console.log(e.name, e.message); }\
         console.log('script');\
         </script>",
    );
    assert_eq!(
        lines(&mut tab),
        [
            "detached 0",
            "SyntaxError Failed to execute 'postMessage' on 'Window': \
             Invalid target origin 'nope' in a call to 'postMessage'.",
            "script"
        ]
    );
    assert_eq!(tab.engine.next_task_at(), Some(Duration::ZERO));
    // Each a task of its own, before a timer due when they are (set by
    // the first), the one for another origin dropped.
    assert_eq!(
        after(&mut tab, &clock, 0),
        [
            "message {\"a\":[1,2]} true true true 0",
            "message \"own\" true true true 0",
            "message \"options\" true true true 0",
            "message \"default\" true true true 0",
            "message 1,250 Uint8Array true true true true 0",
            "timer"
        ]
    );
    assert_eq!(tab.engine.next_task_at(), None);
}

/// A page whose head runs `script`, which adds sheets with `add(href,
/// next)`, and which is held back from being shown by a sheet of its own
/// until the server is asked for `/last.css`, or for five seconds:
/// whether it was asked in time, and what each sheet and the page said, up
/// to the page's `load` and `count` lines.
fn while_held(
    head: &'static str,
    files: &'static [(&'static str, &'static str)],
    count: usize,
) -> Said {
    let asked = Arc::new(AtomicBool::new(false));
    let in_time = Arc::new(AtomicBool::new(false));
    let (seen, told) = (asked.clone(), in_time.clone());
    // An early script comes well after the held one is asked for, which
    // the scanner does ahead of the parser: the parser waits by then.
    let waits = Arc::new(AtomicBool::new(false));
    let waiting = waits.clone();
    let hold = move || {
        let until = Instant::now() + Duration::from_secs(5);
        while !seen.load(Ordering::SeqCst) && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(2));
        }
        told.store(seen.load(Ordering::SeqCst), Ordering::SeqCst);
    };
    let server = serve(move |path| match path {
        "/page.html" => Some(html(&format!(
            "<!doctype html><script>\
             const add = (href, next, to = document) => {{\
               const link = to.createElement('link'); link.rel = 'stylesheet';\
               for (const kind of ['load', 'error']) link.addEventListener(kind, () => {{\
                 console.log(href + ' ' + kind); if (next) next(); }});\
               link.href = href; to.head.append(link); }};\
             addEventListener('load', () => console.log('page load'));\
             </script>{head}<body><p>text"
        ))),
        "/held.css" => {
            hold();
            Some(css("p { color: green }"))
        }
        "/held.js" => {
            waits.store(true, Ordering::SeqCst);
            hold();
            Some(Reply::ok("text/javascript", b"console.log('held')"))
        }
        "/last.css" => {
            asked.store(true, Ordering::SeqCst);
            Some(css("p { color: red }"))
        }
        "/one.css" | "/two.css" => Some(css("p { color: blue }")),
        _ => files
            .iter()
            .find(|(name, _)| *name == path)
            .inspect(|(name, _)| {
                if *name == "/early.js" {
                    let until = Instant::now() + Duration::from_secs(5);
                    while !waiting.load(Ordering::SeqCst) && Instant::now() < until {
                        std::thread::sleep(Duration::from_millis(2));
                    }
                    std::thread::sleep(Duration::from_millis(200));
                }
            })
            .map(|(name, body)| match name.ends_with(".js") {
                true => Reply::ok("text/javascript", body.as_bytes()),
                false => html(body),
            }),
    });
    let mut tab = Tab::new();
    tab.engine.set_scripting(true);
    tab.engine.navigate(server.url("/page.html"));
    let mut lines = tab.run_until(|lines| {
        let said = lines.iter().filter(|line| told_by_the_page(line)).count();
        said >= count && lines.iter().any(|line| line == "page load")
    });
    lines.retain(|line| told_by_the_page(line));
    Said {
        in_time: in_time.load(Ordering::SeqCst),
        lines,
    }
}

/// Not the browser's own line of a file that did not come.
fn told_by_the_page(line: &str) -> bool {
    !line.starts_with("Failed to load")
}

/// What [`while_held`] saw.
struct Said {
    in_time: bool,
    lines: Vec<String>,
}

#[test]
fn a_sheet_a_script_adds_is_fetched_before_the_page_is_shown_whatever_ran_it() {
    const HELD: &str = "<link rel=stylesheet href=held.css>";
    // By each of what runs a script in a document on its way.
    for (from, script, wanted) in [
        (
            "a sheet's load",
            "add('one.css', () => add('two.css', () => add('last.css')))",
            &["one.css load", "two.css load", "last.css load"][..],
        ),
        (
            "a sheet's error",
            "add('gone.css', () => add('last.css'))",
            &["gone.css error", "last.css load"],
        ),
        (
            "a timer",
            "setTimeout(() => add('last.css'))",
            &["last.css load"],
        ),
        (
            "a message",
            "onmessage = () => add('last.css'); postMessage('', '*')",
            &["last.css load"],
        ),
    ] {
        let head: &'static str = format!("<script>{script}</script>{HELD}").leak();
        let said = while_held(head, &[], 1);
        assert!(said.in_time, "{from}: {:?}", said.lines);
        assert_eq!(said.lines.split_last().expect("lines").1, wanted, "{from}");
    }
}

#[test]
fn a_sheet_added_as_the_parser_waits_for_a_script_is_fetched_at_once() {
    // A script that need not wait runs, and its `load`, while the parser
    // waits for another: what each adds is found then.
    let files: &[(&str, &str)] = &[("/early.js", "add('one.css', () => add('two.css'))")];
    let said = while_held(
        "<script async src=early.js onload=\"add('last.css')\"></script>\
         <script src=held.js></script>",
        files,
        1,
    );
    assert!(said.in_time, "{:?}", said.lines);
    let mut lines = said.lines;
    lines.sort_unstable();
    assert_eq!(
        lines,
        [
            "held",
            "last.css load",
            "one.css load",
            "page load",
            "two.css load"
        ]
    );
}

#[test]
fn a_sheet_a_parent_adds_to_a_frames_document_on_its_way_is_fetched() {
    // Its own parser waits for a sheet, or for a script.
    for held in [
        "<link rel=stylesheet href=held.css>",
        "<script src=held.js></script>",
    ] {
        let child: &'static str =
            format!("<!doctype html><script>parent.postMessage('', '*')</script>{held}<body>child")
                .leak();
        let said = while_held(
            "<script>onmessage = () => setTimeout(() => { const frame = frames[0].document;\
               console.log(frame.readyState); add('last.css', null, frame); }, 200)</script>\
             <iframe src=child.html></iframe>",
            vec![("/child.html", child)].leak(),
            1,
        );
        assert!(said.in_time, "{held}: {:?}", said.lines);
        let mut lines = said.lines;
        lines.retain(|line| !line.ends_with("held"));
        assert_eq!(lines, ["loading", "last.css load", "page load"], "{held}");
    }
}

#[test]
fn what_a_sheets_load_adds_is_fetched_when_the_sheet_was_all_the_page_waited_for() {
    // The page is shown as its last sheet comes: what the sheet's `load`
    // or `error` put in the document before that is found too.
    for (from, script, wanted) in [
        (
            "load",
            "add('one.css', () => add('two.css', () => add('last.css')))",
            &["one.css load", "two.css load", "last.css load", "page load"][..],
        ),
        (
            "error",
            "add('gone.css', () => add('last.css'))",
            &["gone.css error", "last.css load", "page load"],
        ),
        (
            "a module's preload",
            "add('one.css', () => { const link = document.createElement('link');\
               link.rel = 'modulepreload'; link.href = 'm.js';\
               link.onload = () => console.log('module load'); document.head.append(link); })",
            &["one.css load", "module load", "page load"],
        ),
        (
            "a video",
            "add('one.css', () => { const video = document.createElement('video');\
               video.onerror = () => console.log('video error'); video.src = 'gone.mp4';\
               (document.body || document.head).append(video); })",
            &["one.css load", "page load", "video error"],
        ),
    ] {
        for place in ["", "<body>"] {
            let head: &'static str = format!("{place}<script>{script}</script>").leak();
            let mut lines = while_held(head, &[("/m.js", "")], wanted.len()).lines;
            let mut wanted = wanted.to_vec();
            // The module and the video hold the page's `load` or do not.
            if from.starts_with("a ") {
                lines.sort_unstable();
                wanted.sort_unstable();
            }
            assert_eq!(lines, wanted, "{from}, after {place:?}");
        }
    }
}

#[test]
fn a_class_set_as_a_sheet_is_added_is_read_and_drawn() {
    // The styles read before the change were kept by none: neither a
    // later run, before the page is shown, nor the page's first frame has
    // them, though what changed was taken to find the sheet.
    let server = serve(|path| match path {
        "/page.html" => Some(html(
            "<!doctype html><style>.on { color: rgb(1, 2, 3); width: 70px }\
               #p { height: 5px }</style><div id=p></div><script>\
             const say = () => { const at = getComputedStyle(p);\
               console.log(at.color, p.offsetWidth === 70, at.top); };\
             const link = document.createElement('link'); link.rel = 'stylesheet';\
             link.href = 'one.css'; link.onload = () => { say(); p.className = 'on';\
               const next = document.createElement('link'); next.rel = 'stylesheet';\
               next.href = 'last.css'; next.onload = say; document.head.append(next);\
               setTimeout(say); };\
             say(); document.head.append(link);\
             </script><link rel=stylesheet href=held.css>",
        )),
        "/one.css" => Some(css("p { color: blue }")),
        "/last.css" => {
            std::thread::sleep(Duration::from_millis(100));
            Some(css("#p { top: 9px }"))
        }
        "/held.css" => {
            std::thread::sleep(Duration::from_millis(200));
            Some(css("p { color: green }"))
        }
        _ => None,
    });
    let mut tab = Tab::new();
    tab.engine.set_scripting(true);
    tab.engine.set_viewport(200, 100);
    tab.engine.navigate(server.url("/page.html"));
    let lines = tab.run_until(|lines| lines.len() == 4);
    assert_eq!(
        lines,
        [
            "rgb(0, 0, 0) false auto",
            "rgb(0, 0, 0) false auto",
            "rgb(1, 2, 3) true auto",
            "rgb(1, 2, 3) true 9px",
        ]
    );
    tab.engine.frame(200, 100);
    let node = by_id(&tab.engine, "p");
    let width = tab
        .engine
        .layout(200.0)
        .iter()
        .find(|f| f.node == node)
        .map(|f| f.w);
    assert_eq!(width, Some(70.0));
    let drawn = color(&mut tab.engine, "p");
    assert_eq!(drawn, (1.0 / 255.0, 2.0 / 255.0, 3.0 / 255.0));
}
