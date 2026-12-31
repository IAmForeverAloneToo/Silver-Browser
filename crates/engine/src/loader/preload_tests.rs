//! Preloads (M38): what the scanner finds past a script that blocks the
//! parser is asked for at once, and the page's own requests take those
//! answers rather than asking again; `<link rel=preload>`, the console's
//! word for one nothing took, the bound, and the policies a preload is
//! held to.

use std::sync::Arc;
use std::time::{Duration, Instant};

use net::test_server::{Reply, TestServer};

use super::MAX_PRELOADS;
use super::tests::load_all;
use crate::LoadState;
use crate::testing::*;

/// Waits for the navigation to `url` under way to load.
fn finish(tab: &mut Tab, url: &net::Url) {
    tab.wait_until(|engine| {
        incoming(engine).is_none()
            && engine.url() == Some(url)
            && engine.load_state() == &LoadState::Loaded
    });
}

/// Lets the engine take what comes for `ms` milliseconds.
fn idle(tab: &mut Tab, ms: u64) {
    let until = Instant::now() + Duration::from_millis(ms);
    while Instant::now() < until {
        tab.engine.poll_network();
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn javascript(body: &str) -> Reply {
    Reply::ok("text/javascript", body.as_bytes())
}

fn png() -> Reply {
    Reply::ok("image/png", b"")
}

/// How many requests for `target` reached `server`.
fn reached(server: &TestServer, target: &str) -> usize {
    server
        .requests()
        .iter()
        .filter(|request| request.target == target)
        .count()
}

/// A server whose `/page.html` is `page`, its `/slow.js` held until
/// `gate` opens, and any other path a script, sheet or image by its
/// extension.
fn gated(page: &'static str, gate: &Arc<Gate>) -> TestServer {
    let gate = gate.clone();
    serve(move |path| {
        let path = path.split('?').next().unwrap_or(path);
        if path == "/page.html" {
            return Some(html(page));
        }
        if path == "/slow.js" {
            gate.wait();
            return Some(javascript("console.log('slow')"));
        }
        if path.ends_with(".js") {
            return Some(javascript(&format!("console.log('{path}')")));
        }
        if path.ends_with(".css") {
            return Some(css(".a { color: red }"));
        }
        path.ends_with(".png").then(png)
    })
}

const BLOCKED: &str = "<script src=slow.js></script>\
    <link rel=stylesheet href=after.css><script src=after.js></script>\
    <img src=after.png><p class=a>x</p>";

#[test]
fn what_follows_a_blocking_script_is_asked_for_before_it_comes_and_once() {
    let gate = Gate::new();
    let server = gated(BLOCKED, &gate);
    let mut tab = Tab::new();
    tab.engine.set_scripting(true);
    tab.engine.navigate(server.url("/page.html"));
    let deadline = Instant::now() + WAIT;
    while ["/after.css", "/after.js", "/after.png"]
        .iter()
        .any(|path| reached(&server, path) == 0)
    {
        assert!(Instant::now() < deadline, "preloaded: {:?}", paths(&server));
        tab.engine.poll_network();
        std::thread::sleep(Duration::from_millis(2));
    }
    gate.open();
    finish(&mut tab, &server.url("/page.html"));
    for path in ["/slow.js", "/after.css", "/after.js", "/after.png"] {
        assert_eq!(reached(&server, path), 1, "{path}");
    }
    let lines: Vec<String> = tab
        .engine
        .take_console()
        .into_iter()
        .map(|entry| entry.text)
        .collect();
    assert_eq!(lines, ["slow", "/after.js"]);
    assert_eq!(tab.names(), ["a"], "the sheet applied");
}

#[test]
fn module_scripts_and_module_preloads_past_a_blocking_script_are_preloaded() {
    let gate = Gate::new();
    let page = "<script src=slow.js></script>\
        <script type=module src=mod.js></script><link rel=modulepreload href=pre.js>";
    let server = gated(page, &gate);
    let mut tab = Tab::new();
    tab.engine.set_scripting(true);
    tab.engine.navigate(server.url("/page.html"));
    let deadline = Instant::now() + WAIT;
    while ["/mod.js", "/pre.js"]
        .iter()
        .any(|path| reached(&server, path) == 0)
    {
        assert!(Instant::now() < deadline, "preloaded: {:?}", paths(&server));
        tab.engine.poll_network();
        std::thread::sleep(Duration::from_millis(2));
    }
    gate.open();
    finish(&mut tab, &server.url("/page.html"));
    // The module graph's own requests took them: each asked for once.
    for path in ["/slow.js", "/mod.js", "/pre.js"] {
        assert_eq!(reached(&server, path), 1, "{path}");
    }
    let lines: Vec<String> = tab
        .engine
        .take_console()
        .into_iter()
        .map(|entry| entry.text)
        .collect();
    assert_eq!(lines, ["slow", "/mod.js"]);
}

#[test]
fn without_the_scanner_nothing_past_the_script_is_asked_for() {
    let gate = Gate::new();
    let server = gated(BLOCKED, &gate);
    let mut tab = Tab::new();
    tab.engine.set_scripting(true);
    tab.engine.set_preload_scanner(false);
    tab.engine.navigate(server.url("/page.html"));
    let deadline = Instant::now() + WAIT;
    while reached(&server, "/slow.js") == 0 {
        assert!(Instant::now() < deadline);
        tab.engine.poll_network();
        std::thread::sleep(Duration::from_millis(2));
    }
    idle(&mut tab, 300);
    assert_eq!(reached(&server, "/after.js"), 0);
    assert_eq!(reached(&server, "/after.png"), 0);
    gate.open();
    finish(&mut tab, &server.url("/page.html"));
    assert_eq!(reached(&server, "/after.js"), 1);
}

#[test]
fn a_link_preload_is_taken_by_its_request_and_one_nothing_took_is_said() {
    let gate = Gate::new();
    let server = gated(
        "<link rel=preload href=used.png as=image>\
         <link rel=preload href=unused.js as=script>\
         <link rel=preload href=font.woff as=font>\
         <link rel=preload href=cors.png as=image crossorigin>\
         <img src=used.png><img src=cors.png>",
        &gate,
    );
    gate.open();
    let mut tab = Tab::new();
    tab.engine.set_scripting(true);
    load_all(&mut tab, server.url("/page.html"));
    // A preload nothing took may still be on its way at the load.
    tab.wait_until(|_| {
        reached(&server, "/unused.js") >= 1
            && reached(&server, "/cors.png") >= 2
            && reached(&server, "/font.woff") >= 1
    });
    assert_eq!(
        reached(&server, "/used.png"),
        1,
        "taken: {:?}",
        server
            .requests()
            .iter()
            .map(|request| request.target.clone())
            .collect::<Vec<_>>()
    );
    assert_eq!(reached(&server, "/unused.js"), 1);
    assert_eq!(reached(&server, "/font.woff"), 1, "a font is preloaded too");
    // A CORS preload is not a plain image's: asked again.
    assert_eq!(reached(&server, "/cors.png"), 2);
    let warnings: Vec<String> = tab
        .engine
        .take_console()
        .into_iter()
        .filter(|entry| entry.level == js::ConsoleLevel::Warn)
        .map(|entry| entry.text.replace(&server.url("/").to_string(), "/"))
        .collect();
    assert_eq!(
        warnings,
        [
            "The resource /cors.png was preloaded using link preload but not used by the \
             window's load event.",
            "The resource /font.woff was preloaded using link preload but not used by the \
             window's load event.",
            "The resource /unused.js was preloaded using link preload but not used by the \
             window's load event."
        ]
    );
}

/// The hashes of the sheet and of the script below.
const RIGHT_CSS: &str = "sha256-54HYCAXWzaBwX2+DlUSVjp5+94cQl9Oz+ssT14SD/JM=";
const RIGHT_JS: &str = "sha256-awNtsP0je5mOXNwqcBWVx7xSXsb7LPTvdoJQAqQkTR0=";

/// What a page says of a sheet and of a script whose `integrity` is `own`
/// after a preload of `first`: for each, the preload's event, its own, and
/// whether it worked; and how often the server was asked for each. The
/// hashes are names: `right`, `wrong` or none. In markup or by a script,
/// the preload come first or not.
fn preloaded_then_used(first: &str, own: &str, how: &str) -> (Vec<String>, [usize; 2]) {
    // In the page's own text, where the scanner sees it.
    let held = |right: &str, name: &str| match name {
        "right" => format!(" integrity='{right}'"),
        "wrong" => format!(" integrity='sha256-{}='", "A".repeat(43)),
        _ => String::new(),
    };
    let mut markup = String::new();
    if how == "markup" {
        for (kind, right) in [("css", RIGHT_CSS), ("js", RIGHT_JS)] {
            let say =
                format!("onload=\"said('{kind}', 'load')\" onerror=\"said('{kind}', 'error')\"");
            let (early, late) = (held(right, first), held(right, own));
            markup += &match kind {
                "css" => format!(
                    "<link rel=preload as=style href=made.css{early}><link rel=stylesheet href=made.css{late} {say}>"
                ),
                _ => format!(
                    "<link rel=preload as=script href=made.js{early}><script src=made.js{late} {say}></script>"
                ),
            };
        }
    }
    let page = format!(
        "<p>p</p><script>\
         const hashes = {{\
           css: {{ right: '{RIGHT_CSS}' }},\
           js: {{ right: '{RIGHT_JS}' }} }};\
         const hash = (kind, name) => name === 'wrong'\
           ? 'sha256-AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=' : hashes[kind][name];\
         let ran = false;\
         const over = (e) => new Promise((done) => {{\
           e.onload = () => done('load'); e.onerror = () => done('error'); }});\
         const make = (kind, name, early) => {{\
           const e = document.createElement(early || kind === 'css' ? 'link' : 'script');\
           if (early) {{ e.rel = 'preload'; e.as = kind === 'css' ? 'style' : 'script'; }}\
           else if (kind === 'css') e.rel = 'stylesheet';\
           if (name) e.setAttribute('integrity', hash(kind, name));\
           e[early || kind === 'css' ? 'href' : 'src'] = 'made.' + kind;\
           return e; }};\
         const works = (kind) => kind === 'js' ? ran\
           : getComputedStyle(document.querySelector('p')).color === 'rgb(1, 2, 3)';\
         const first = '{first}', own = '{own}', how = '{how}';\
         function said(kind, event) {{\
           console.log(`${{kind}}: - ${{event}} ${{works(kind)}}`); }}\
         if (how !== 'markup') (async () => {{ for (const kind of ['css', 'js']) {{\
           const early = make(kind, first, true), late = make(kind, own, false);\
           const was = over(early), is = over(late);\
           document.head.append(early);\
           if (how === 'come') await was;\
           document.head.append(late);\
           const event = await is;\
           console.log(`${{kind}}: ${{await was}} ${{event}} ${{works(kind)}}`);\
         }} }})();</script>{markup}"
    );
    let server = serve(move |path| match path {
        "/page.html" => Some(html(&page)),
        "/made.css" => Some(css("p { color: rgb(1, 2, 3) }")),
        "/made.js" => Some(javascript("ran = true;")),
        _ => None,
    });
    let mut tab = Tab::new();
    tab.engine.set_scripting(true);
    load_all(&mut tab, server.url("/page.html"));
    let said = |lines: &[String]| {
        lines
            .iter()
            .filter(|line| line.contains(": ") && !line.starts_with("Failed to "))
            .count()
    };
    let mut lines = tab.run_until(|lines| said(lines) >= 2);
    lines.retain(|line| line.contains(": ") && !line.starts_with("Failed to "));
    lines.sort();
    let asked = ["/made.css", "/made.js"].map(|path| reached(&server, path));
    (lines, asked)
}

#[test]
fn a_preload_is_taken_only_by_a_request_of_its_own_integrity_or_none() {
    // As in the reference browser: what a wrong hash refuses, a preload
    // held to none or to another does not let in.
    for (first, own, early, late, works, asked) in [
        ("", "", "load", "load", true, 1),
        ("", "right", "load", "load", true, 2),
        ("", "wrong", "load", "error", false, 2),
        ("right", "right", "load", "load", true, 1),
        ("right", "wrong", "load", "error", false, 2),
        ("right", "", "load", "load", true, 1),
        ("wrong", "right", "error", "load", true, 2),
        ("wrong", "wrong", "error", "error", false, 1),
        ("wrong", "", "error", "error", false, 1),
    ] {
        for how in ["come", "together", "markup"] {
            // Added in one task, a link's preload is made after the other's
            // own request: one of no integrity then has a body of its own.
            if (how, first, own) == ("together", "wrong", "") {
                continue;
            }
            let early = if how == "markup" { "-" } else { early };
            let wanted = ["css", "js"].map(|kind| format!("{kind}: {early} {late} {works}"));
            let (said, times) = preloaded_then_used(first, own, how);
            let case = format!("preload {first:?}, use {own:?}, {how}");
            assert_eq!(said, wanted, "{case}");
            if how != "together" {
                assert_eq!(times, [asked; 2], "{case}");
            }
        }
    }
}

#[test]
fn a_blobs_body_is_held_to_the_integrity_of_what_asks_for_it() {
    let mut tab = Tab::new();
    tab.engine.set_scripting(true);
    let server = serve(|path| {
        (path == "/page.html").then(|| {
            html(
                "<script>const url = URL.createObjectURL(new Blob(['ran = true;']));\
                 let ran = false;\
                 const add = (integrity) => new Promise((done) => {\
                   const e = document.createElement('script');\
                   e.integrity = integrity; e.src = url; ran = false;\
                   e.onload = () => done('load ' + ran); e.onerror = () => done('error ' + ran);\
                   document.head.append(e); });\
                 (async () => {\
                   console.log('right: ' + await add('sha256-awNtsP0je5mOXNwqcBWVx7xSXsb7LPTvdoJQAqQkTR0='));\
                   console.log('wrong: ' + await add('sha256-' + 'A'.repeat(43) + '='));\
                 })();</script>",
            )
        })
    });
    load_all(&mut tab, server.url("/page.html"));
    let mut lines = tab.run_until(|lines| lines.iter().any(|l| l.starts_with("wrong: ")));
    lines.retain(|l| !l.starts_with("Failed to "));
    assert_eq!(lines, ["right: load true", "wrong: error false"]);
}

#[test]
fn a_link_preload_a_script_made_is_preloaded_too() {
    let server = serve(|path| match path {
        "/page.html" => Some(html(
            "<script>const add = (href) => { const l = document.createElement('link');\
             l.rel = 'preload'; l.as = 'image'; l.href = href;\
             document.head.append(l); };\
             add('made.png'); onload = () => { const l = document.createElement('link');\
             l.rel = 'preload'; l.href = 'later.png'; document.head.append(l);\
             setTimeout(() => { l.as = 'image'; }, 0); };</script><p>x</p>",
        )),
        "/made.png" | "/later.png" => Some(png()),
        _ => None,
    });
    let mut tab = Tab::new();
    tab.engine.set_scripting(true);
    load_all(&mut tab, server.url("/page.html"));
    // While the page parsed; and after it loaded, its `as` given in a
    // later task, once it was in the tree.
    let deadline = Instant::now() + WAIT;
    while reached(&server, "/later.png") == 0 {
        assert!(Instant::now() < deadline, "{:?}", paths(&server));
        tab.engine.run_tasks();
        tab.engine.poll_network();
        std::thread::sleep(Duration::from_millis(2));
    }
    tab.settle();
    assert_eq!(reached(&server, "/made.png"), 1);
    assert_eq!(reached(&server, "/later.png"), 1);
}

#[test]
fn a_preload_carries_its_elements_nonce() {
    // M38: under a nonce policy, the script with the nonce is preloaded
    // past the one that blocks; the one without is not, nor fetched.
    let gate = Gate::new();
    let server = {
        let gate = gate.clone();
        serve(move |path| match path {
            "/page.html" => Some(Reply::with_fields(
                200,
                &[
                    ("Content-Type", "text/html"),
                    ("Cache-Control", "no-store"),
                    ("Content-Security-Policy", "script-src 'nonce-abc'"),
                ],
                b"<script nonce=abc src=slow.js></script>\
                  <script nonce=abc src=after.js></script><script src=bare.js></script>",
            )),
            "/slow.js" => {
                gate.wait();
                Some(javascript("console.log('slow')"))
            }
            "/after.js" | "/bare.js" => Some(javascript("console.log('after')")),
            _ => None,
        })
    };
    let mut tab = Tab::new();
    tab.engine.set_scripting(true);
    tab.engine.navigate(server.url("/page.html"));
    let deadline = Instant::now() + WAIT;
    while reached(&server, "/after.js") == 0 {
        assert!(Instant::now() < deadline, "{:?}", paths(&server));
        tab.engine.poll_network();
        std::thread::sleep(Duration::from_millis(2));
    }
    gate.open();
    finish(&mut tab, &server.url("/page.html"));
    assert_eq!(reached(&server, "/after.js"), 1);
    assert_eq!(reached(&server, "/bare.js"), 0);
}

#[test]
fn a_page_preloads_at_most_its_bound() {
    let gate = Gate::new();
    let images: String = (0..MAX_PRELOADS + 40)
        .map(|n| format!("<img src=i{n}.png>"))
        .collect();
    let page: &'static str =
        Box::leak(format!("<script src=slow.js></script>{images}").into_boxed_str());
    let server = gated(page, &gate);
    let mut tab = Tab::new();
    tab.engine.set_scripting(true);
    tab.engine.navigate(server.url("/page.html"));
    let images = |server: &TestServer| {
        server
            .requests()
            .iter()
            .filter(|request| request.target.ends_with(".png"))
            .count()
    };
    // The script is one of the page's preloads.
    let deadline = Instant::now() + WAIT;
    while images(&server) < MAX_PRELOADS - 1 {
        assert!(Instant::now() < deadline, "{}", images(&server));
        tab.engine.poll_network();
        std::thread::sleep(Duration::from_millis(2));
    }
    idle(&mut tab, 200);
    assert_eq!(images(&server), MAX_PRELOADS - 1);
    gate.open();
    finish(&mut tab, &server.url("/page.html"));
    assert_eq!(images(&server), MAX_PRELOADS + 40, "each once");
}

#[test]
fn a_meta_policy_stops_the_preloads_and_a_refused_one_is_never_made() {
    let other = serve(|_| Some(png()));
    let elsewhere = other.url("/x.png").to_string();
    let gate = Gate::new();
    let page: &'static str = Box::leak(
        format!(
            "<base href=/b/><script src=/slow.js></script><link rel=stylesheet href=based.css>\
             <meta http-equiv=Content-Security-Policy content=\"img-src 'self'\">\
             <img src={elsewhere}><img src=late.png>"
        )
        .into_boxed_str(),
    );
    let server = gated(page, &gate);
    let mut tab = Tab::new();
    tab.engine.set_scripting(true);
    tab.engine.navigate(server.url("/page.html"));
    // Resolved against the base, before the policy in the head; nothing
    // after it.
    let deadline = Instant::now() + WAIT;
    while reached(&server, "/b/based.css") == 0 {
        assert!(Instant::now() < deadline);
        tab.engine.poll_network();
        std::thread::sleep(Duration::from_millis(2));
    }
    idle(&mut tab, 200);
    assert_eq!(reached(&server, "/b/late.png"), 0);
    gate.open();
    finish(&mut tab, &server.url("/page.html"));
    assert_eq!(reached(&server, "/b/based.css"), 1);
    assert_eq!(reached(&server, "/b/late.png"), 1);
    assert!(other.requests().is_empty(), "the policy refused it");
}

#[test]
fn a_request_held_to_a_policy_a_script_gave_since_does_not_take_the_preload() {
    // M38: the preload was made under no policy; a script's `<meta>` then
    // refuses images from elsewhere, so the image's own request is
    // refused, and says so, rather than taking the preload's answer.
    let other = serve(|_| Some(png()));
    let elsewhere = other.url("/x.png").to_string();
    let page: &'static str = Box::leak(
        format!(
            "<script>const m = document.createElement('meta');\
             m.httpEquiv = 'Content-Security-Policy'; m.content = \"img-src 'self'\";\
             document.head.append(m);</script><img src={elsewhere}>"
        )
        .into_boxed_str(),
    );
    let server = serve(move |path| (path == "/page.html").then(|| html(page)));
    let mut tab = Tab::new();
    tab.engine.set_scripting(true);
    load_all(&mut tab, server.url("/page.html"));
    tab.settle();
    let lines: Vec<String> = tab
        .engine
        .take_console()
        .into_iter()
        .map(|entry| entry.text)
        .collect();
    assert!(
        lines
            .iter()
            .any(|line| line.starts_with("Content-Security-Policy refused the image")),
        "{lines:?}"
    );
}

#[test]
fn what_the_cache_holds_fresh_is_not_preloaded() {
    // M38: the page's own request is answered at once from the cache;
    // a preload would only cost. The script is held the second time.
    let gate = Gate::new();
    let asked = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let server = {
        let (gate, asked) = (gate.clone(), asked.clone());
        serve(move |path| match path {
            "/page.html" => Some(html("<script src=slow.js></script><img src=kept.png>")),
            "/slow.js" => {
                if asked.fetch_add(1, std::sync::atomic::Ordering::SeqCst) > 0 {
                    gate.wait();
                }
                Some(Reply::with_fields(
                    200,
                    &[
                        ("Content-Type", "text/javascript"),
                        ("Cache-Control", "no-store"),
                    ],
                    b"var x = 1;",
                ))
            }
            "/kept.png" => Some(Reply::with_fields(
                200,
                &[
                    ("Content-Type", "image/png"),
                    ("Cache-Control", "max-age=600"),
                ],
                b"",
            )),
            _ => None,
        })
    };
    let mut tab = Tab::new();
    tab.engine.set_scripting(true);
    load_all(&mut tab, server.url("/page.html"));
    assert_eq!(reached(&server, "/kept.png"), 1);
    tab.engine.navigate(server.url("/page.html"));
    let deadline = Instant::now() + WAIT;
    while reached(&server, "/slow.js") < 2 {
        assert!(Instant::now() < deadline);
        tab.engine.poll_network();
        std::thread::sleep(Duration::from_millis(2));
    }
    idle(&mut tab, 100);
    // The script, preloaded, its request taking it; no image.
    assert_eq!(tab.engine.network.preloads_waiting(), 0);
    gate.open();
    finish(&mut tab, &server.url("/page.html"));
    assert_eq!(reached(&server, "/kept.png"), 1, "from the cache");
}

/// What came of `/away`, which redirects to another origin the policy of
/// `field` leaves out.
#[derive(Debug, PartialEq)]
struct Away {
    /// The console's lines that name it, the page's `violation` events
    /// and the reports to its server, each with the address it names.
    lines: Vec<String>,
    events: Vec<String>,
    reports: Vec<String>,
    /// The requests that reached the other origin.
    asked: usize,
}

/// Loads a page whose `/first.js` blocks its parser before `markup`, with
/// `head` before that. The answer of `/away` comes before the parser goes
/// on or, `late`, only then: once what asks for it took the scanner's
/// request. `said`: a report is to come.
fn redirected_away(field: &'static str, head: &str, markup: &str, late: bool, said: bool) -> Away {
    let other = serve(|_| Some(javascript("console.log('other')")));
    let target = other.url("/target").to_string();
    let (first_gate, away_gate) = (Gate::new(), Gate::new());
    let page = format!(
        "<script>document.addEventListener('securitypolicyviolation', e => \
         console.log('event', e.blockedURI))</script>{head}<body><script src=/first.js></script>{markup}"
    );
    let server = {
        let (first_gate, away_gate) = (first_gate.clone(), away_gate.clone());
        serve(move |path| match path {
            "/page.html" => Some(Reply::with_fields(
                200,
                &[
                    ("Content-Type", "text/html"),
                    (
                        field,
                        "script-src 'self' 'unsafe-inline'; style-src 'self'; img-src 'self'; \
                         report-uri /report",
                    ),
                ],
                page.as_bytes(),
            )),
            "/first.js" => {
                first_gate.wait();
                Some(javascript(""))
            }
            "/hide.js" => Some(javascript("document.write('<!--')")),
            "/away" => {
                away_gate.wait();
                Some(Reply::with_fields(302, &[("Location", &target)], b""))
            }
            "/report" => Some(Reply::with_fields(204, &[], b"")),
            _ => None,
        })
    };
    let mut tab = Tab::new();
    tab.engine.set_scripting(true);
    tab.engine.navigate(server.url("/page.html"));
    let deadline = Instant::now() + WAIT;
    while reached(&server, "/away") < 1 {
        assert!(Instant::now() < deadline, "asked for ahead of its parser");
        tab.engine.poll_network();
        std::thread::sleep(Duration::from_millis(2));
    }
    let run = |tab: &mut Tab| {
        let until = Instant::now() + Duration::from_millis(200);
        while Instant::now() < until {
            tab.engine.poll_network();
            tab.engine.run_tasks();
            tab.engine.frame(400, 300);
            std::thread::sleep(Duration::from_millis(5));
        }
    };
    let gates = match late {
        true => [first_gate, away_gate],
        false => [away_gate, first_gate],
    };
    for gate in gates {
        gate.open();
        run(&mut tab);
    }
    finish(&mut tab, &server.url("/page.html"));
    // The report asked for is given its time; a second would come too.
    let deadline = Instant::now() + if said { WAIT } else { Duration::ZERO };
    while reached(&server, "/report") < 1 && Instant::now() < deadline {
        run(&mut tab);
    }
    run(&mut tab);
    let own = server.url("/").to_string();
    let console: Vec<String> = tab
        .engine
        .take_console()
        .into_iter()
        .map(|entry| entry.text.replace(&own, "/"))
        .collect();
    // No word of where the redirect led.
    let told = other.url("/").to_string();
    assert!(
        !console.iter().any(|line| line.contains(&told)),
        "{console:?}"
    );
    let of = |start: &str| {
        let lines = console.iter().filter_map(|line| line.strip_prefix(start));
        lines.map(str::to_owned).collect::<Vec<_>>()
    };
    let reports = server
        .requests()
        .into_iter()
        .filter(|request| request.target == "/report")
        .map(|request| {
            let body = String::from_utf8_lossy(&request.body).replace(&own, "/");
            assert!(!body.contains(&told), "{body}");
            let (_, blocked) = body
                .split_once("\"blocked-uri\":\"")
                .expect("a report's address");
            blocked.split('"').next().unwrap_or_default().to_owned()
        });
    Away {
        lines: of("Content-Security-Policy "),
        events: of("event "),
        reports: reports.collect(),
        asked: other.requests().len(),
    }
}

const ENFORCED: &str = "Content-Security-Policy";
const REPORTED: &str = "Content-Security-Policy-Report-Only";

#[test]
fn what_a_preload_finds_at_a_redirect_is_said_once_by_what_takes_it() {
    let link = "<link rel=preload as=script href=/away>";
    let script = "<script src=/away></script>";
    let both = format!("{link}{script}");
    let kinds = [
        ("the script", "", script),
        ("the stylesheet", "", "<link rel=stylesheet href=/away>"),
        ("the image", "", "<img src=/away>"),
        ("the script", "", both.as_str()),
        ("the script", link, script),
    ];
    for (noun, head, markup) in kinds {
        for (field, late) in [
            (ENFORCED, false),
            (ENFORCED, true),
            (REPORTED, false),
            (REPORTED, true),
        ] {
            let found = redirected_away(field, head, markup, late, true);
            let case = format!("{head}{markup}, {field}, late: {late}: {found:?}");
            assert_eq!(found.lines.len(), 1, "{case}");
            assert!(
                found
                    .lines
                    .iter()
                    .all(|line| line.contains(&format!("{noun} /away: "))),
                "{case}"
            );
            assert_eq!(found.events, ["/away"], "{case}");
            assert_eq!(found.reports, ["/away"], "{case}");
            // Refused before it is asked; only reported, it is fetched.
            assert_eq!(found.asked > 0, field == REPORTED, "{case}");
        }
    }
}

#[test]
fn what_a_preload_nothing_takes_finds_is_not_said() {
    for late in [false, true] {
        let markup = "<script src=/hide.js></script><script src=/away></script>";
        let found = redirected_away(ENFORCED, "", markup, late, false);
        assert_eq!(
            (
                &found.lines[..],
                &found.events[..],
                &found.reports[..],
                found.asked
            ),
            (&[][..], &[][..], &[][..], 0),
            "late: {late}"
        );
    }
}
