//! What has an answer to come is kept until it is heard though a page
//! holds nothing of it, and is let go of after.

use std::time::{Duration, Instant};

use net::test_server::Reply;

use crate::testing::{Tab, serve};

const GIF: &str = "data:image/gif;base64,R0lGODlhAQABAIAAAAAAAP///yH5BAEAAAAALAAAAAABAAEAAAIBRAA7";
/// The same image, as a server sends it.
const GIF_BYTES: &[u8] = b"GIF89a\x01\0\x01\0\x80\0\0\0\0\0\xff\xff\xff!\xf9\x04\x01\0\0\0\0,\0\0\0\0\x01\0\x01\0\0\x02\x01D\0;";

/// The lines `script` says on its page, until the one that is `end`: the
/// tab's tasks run and its frames made, 400 pixels wide and after 300 ms
/// 900.
fn said(script: &str, end: &str) -> Vec<String> {
    let page = format!("<!doctype html><body><script>{script}</script>").into_bytes();
    let server = serve(move |path| {
        (path == "/page.html").then(|| net::test_server::Reply::ok("text/html", &page))
    });
    let mut tab = Tab::new();
    tab.engine.set_scripting(true);
    super::tests::load_all(&mut tab, server.url("/page.html"));
    said_in(&mut tab, end)
}

/// Has the page's garbage collected, and goes on with its script after:
/// [`said_in`] does so where it says "collect". No garbage is made for it,
/// which would take the processor from the tests beside.
const COLLECT: &str =
    "const collect = () => new Promise((r) => { window.collected = r; console.log('collect'); });";

/// The lines said in `tab` from now on, as [`said`] has them.
fn said_in(tab: &mut Tab, end: &str) -> Vec<String> {
    let began = Instant::now();
    let mut lines = Vec::new();
    while !lines.iter().any(|line| line == end) && began.elapsed() < Duration::from_secs(60) {
        std::thread::sleep(Duration::from_millis(5));
        tab.engine.poll_network();
        tab.engine.run_tasks();
        let wide = began.elapsed() > Duration::from_millis(300);
        let now = crate::FrameTime::at(tab.engine.now());
        tab.engine.frame_at(if wide { 900 } else { 400 }, 300, now);
        let entries = tab.engine.take_console();
        lines.extend(entries.into_iter().map(|entry| {
            // A frame's say which first.
            match entry.text.strip_prefix("[frame ") {
                Some(text) => text.split_once("] ").expect("its URL").1.to_owned(),
                None => entry.text,
            }
        }));
        if let Some(at) = lines.iter().position(|line| line == "collect") {
            lines.remove(at);
            tab.engine.shown.scripts.collect();
            tab.engine.run_classic("collected()");
        }
    }
    // Nor what the browser says itself: of a load that failed, or of a
    // preload nothing took yet.
    lines.retain(|line| !line.starts_with("Failed to load") && !line.starts_with("The resource "));
    lines
}

#[test]
fn an_image_asked_for_once_a_font_has_loaded_is_heard_after_load() {
    // As the reference browser has it: `load` waits for the font, and
    // comes before the script hears of it, so not after its image.
    let page = "<!doctype html><script>addEventListener('load', () => console.log('load'));\
         const face = new FontFace('S', 'url(face.ttf)'); face.load();\
         face.loaded.then(() => { console.log('face');\
         const e = new Image(); e.onload = () => console.log('seen');\
         e.onerror = () => console.log('not seen'); e.src = '/seen'; });</script>";
    let server = serve(move |path| {
        let reply = match path {
            "/page.html" => return Some(Reply::ok("text/html", page.as_bytes())),
            "/face.ttf" => Reply::ok("font/ttf", text::TEST_MONO_FONT),
            "/seen" => Reply::ok("image/gif", GIF_BYTES),
            _ => return None,
        };
        Some(Reply::After(Duration::from_millis(200), Box::new(reply)))
    });
    let mut tab = Tab::new();
    tab.engine.set_scripting(true);
    tab.engine.navigate(server.url("/page.html"));
    let lines = said_in(&mut tab, "seen");
    assert_eq!(lines, ["load", "face", "seen"]);
    let asked = server.requests();
    let images = asked.iter().filter(|request| request.target == "/seen");
    assert_eq!(images.count(), 1);
}

#[test]
fn what_waits_for_its_answer_is_heard_though_the_page_holds_nothing_of_it() {
    // Each `e` is reached from its own listener alone.
    let ways: [(&str, &str); 16] = [
        (
            "img",
            "const e = new Image(); e.onload = e.onerror = hear(e); e.src = '/i' + i;",
        ),
        (
            "img, src first",
            "const e = new Image(); e.src = '/j' + i; e.addEventListener('error', hear(e));",
        ),
        (
            "img of data",
            "const e = new Image(); e.onload = hear(e); e.src = GIF + '#' + i;",
        ),
        (
            "img, srcset",
            "const e = new Image(); e.onload = hear(e); e.srcset = GIF + '#s' + i;",
        ),
        (
            "img, attribute",
            "const e = new Image(); e.onload = hear(e); e.setAttributeNS(null, 'src', GIF + '#a' + i);",
        ),
        (
            "img, decode",
            "const e = new Image(); e.src = GIF + '#d' + i; e.decode().then(hear(e));",
        ),
        (
            "img in a tree",
            "const e = document.createElement('div'); e.innerHTML = '<p><img src=\"/k' + i + '\">'; e.querySelector('img').onerror = hear(e);",
        ),
        (
            "script taken out",
            "const e = document.createElement('script'); e.onerror = hear(e); e.src = '/s' + i; document.body.append(e); e.remove();",
        ),
        (
            "module taken out",
            "const e = document.createElement('script'); e.type = 'module'; e.onerror = hear(e); e.src = '/m' + i; document.body.append(e); e.remove();",
        ),
        (
            "audio",
            "const e = new Audio(); e.onerror = hear(e); e.src = '/a' + i;",
        ),
        (
            "video",
            "const e = document.createElement('video'); e.onloadstart = hear(e); e.src = '/v' + i;",
        ),
        (
            "video asked of its source",
            "const e = document.createElement('video'); e.src = '/x' + i; e.currentSrc; e.onloadstart = hear(e);",
        ),
        (
            "video, source",
            "const e = document.createElement('video'); e.onloadstart = hear(e); const s = document.createElement('source'); s.src = '/w' + i; e.append(s);",
        ),
        (
            "media query",
            "const e = matchMedia('(min-width: ' + (500 + i) + 'px)'); e.onchange = hear(e);",
        ),
        (
            "media query, addListener",
            "const e = matchMedia('(min-width: ' + (600 + i) + 'px)'); e.addListener(hear(e));",
        ),
        (
            "animation",
            "const e = document.body.animate({ opacity: [0, 1] }, 10 + i); e.onfinish = hear(e);",
        ),
    ];
    // Of what plays only five of each: a process has 75 players at most
    // (`MAX_MEDIA_PIPELINES`), and the tests beside are to have theirs.
    let many = |name: &str| {
        if name.starts_with("audio") || name.starts_with("video") {
            5
        } else {
            20
        }
    };
    let mut script = format!(
        "const GIF = '{GIF}'; const got = {{}}; let left = {};",
        ways.iter().map(|(name, _)| many(name)).sum::<i32>()
    );
    script += "const heard = (name) => (e) => () => { if (e.heard) return; e.heard = 1; got[name]--; if (--left === 0) end(); };
        const end = () => { for (const name in got) if (got[name] !== 0) console.log(name + ' unheard: ' + got[name]); console.log('end'); };
        setTimeout(end, 20000);";
    for (name, make) in ways {
        script += &format!(
            "got['{name}'] = {n}; {{ const hear = heard('{name}'); for (let i = 0; i < {n}; i++) {{ {make} }} }}",
            n = many(name)
        );
    }
    // The handler of one whose object no script ever had.
    script += "got.unnamed = 20; left += 20; const unnamed = heard('unnamed');
        for (let i = 0; i < 20; i++) { window['u' + i] = unnamed({}); document.createElement('div').innerHTML = '<img src=\"/u' + i + '\" onerror=\"u' + i + '()\">'; }";
    let mut tab = Tab::new();
    tab.engine.set_scripting(true);
    let server = serve(|path| {
        (path == "/page.html").then(|| net::test_server::Reply::ok("text/html", b"<body>"))
    });
    super::tests::load_all(&mut tab, server.url("/page.html"));
    // Before any answer is taken a collection comes by itself: at the end
    // of the run that makes the 16,384th node (`COLLECT_STEP`). In no tree
    // shown, these cost no layout.
    script += "const lone = new WeakRef(document.createElement('i')), many = document.createElement('div');
        many.innerHTML = '<b></b>'.repeat(16384);";
    tab.engine.run_classic(&script);
    tab.engine
        .run_classic("console.log('collected', lone.deref() === undefined);");
    assert_eq!(said_in(&mut tab, "end"), ["collected true", "end"]);
}

#[test]
fn what_was_heard_or_has_nothing_to_come_is_let_go_of() {
    // How many of each kind's objects live once their answers came, or it
    // was clear that none would.
    let script = format!(
        "const GIF = '{GIF}'; const kept = {{}};
        const keep = (name, n, make) => {{ kept[name] = []; for (let i = 0; i < n; i++) kept[name].push(new WeakRef(make(i))); }};
        keep('lazy after', 500, () => {{ const e = new Image(); e.src = GIF; e.loading = 'lazy'; return e; }});
        let loaded = 0;
        keep('heard', 1000, () => {{ const e = new Image(); e.onload = () => {{ if (++loaded === 1000) setTimeout(look, 100); }}; e.src = GIF; return e; }});
        keep('src taken away', 500, () => {{ const e = new Image(); e.onload = () => console.log('told'); e.src = GIF; e.removeAttribute('src'); return e; }});
        keep('src emptied', 500, () => {{ const e = new Image(); e.src = GIF; e.src = ''; return e; }});
        keep('no address', 500, () => {{ const e = new Image(); e.src = 'http://a b/'; return e; }});
        keep('lazy', 500, () => {{ const e = new Image(); e.loading = 'lazy'; e.src = GIF; return e; }});
        keep('script', 100, (i) => {{ const e = document.createElement('script'); e.src = '/s' + i; document.body.append(e); e.remove(); return e; }});
        keep('query', 100, (i) => matchMedia('(min-width: ' + (100 + i) + 'px)'));
        keep('query unlistened', 100, (i) => {{ const e = matchMedia('(min-width: ' + (200 + i) + 'px)'); const f = () => {{}}; e.addEventListener('change', f); e.onchange = f; e.removeEventListener('change', f); e.onchange = null; return e; }});
        keep('query listened', 100, (i) => {{ const e = matchMedia('(min-width: ' + (300 + i) + 'px)'); e.onchange = () => {{}}; return e; }});
        {COLLECT}
        const look = async () => {{
            for (let n = 0; n < 3; n++) await collect();
            for (const name in kept) {{ const n = kept[name].filter((r) => r.deref()).length; if (n > 0) console.log(name + ': ' + n); }}
            console.log('end');
        }};"
    );
    assert_eq!(said(&script, "end"), ["query listened: 100", "end"]);
}

#[test]
fn an_image_says_when_it_can_be_drawn() {
    let script = format!(
        "const GIF = '{GIF}'; const say = (name, p) => p.then((v) => console.log(name, v), (e) => console.log(name, e.name, e.message));
        (async () => {{
            const a = new Image(); a.src = GIF; let loaded = false; a.onload = () => {{ loaded = true; }};
            await say('coming', a.decode()); console.log(loaded, a.complete); await say('there', a.decode());
            const b = new Image(); b.src = '/none'; await say('none', b.decode()); await say('broken', b.decode());
            await say('without', new Image().decode());
            const c = new Image(); c.src = GIF + '#1'; const first = c.decode(); c.src = GIF + '#2';
            await say('changed', first); await say('second', c.decode());
            await say('not one', Image.prototype.decode.call({{}}));
            console.log('end');
        }})();"
    );
    let undecodable = "EncodingError The source image cannot be decoded.";
    assert_eq!(
        said(&script, "end"),
        [
            "coming undefined".to_owned(),
            "true true".to_owned(),
            "there undefined".to_owned(),
            format!("none {undecodable}"),
            format!("broken {undecodable}"),
            format!("without {undecodable}"),
            format!("changed {undecodable}"),
            "second undefined".to_owned(),
            "not one TypeError Illegal invocation".to_owned(),
            "end".to_owned(),
        ]
    );
}

#[test]
fn an_image_a_page_lets_go_of_at_once_is_asked_for() {
    // A page that counts its visits writes no more than this.
    let asked = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let heard = std::sync::Arc::clone(&asked);
    let server = serve(move |path| {
        heard.lock().unwrap().push(path.to_owned());
        (path == "/page.html").then(|| {
            let page = b"<body><script>new Image().src = '/seen';\
                document.createElement('img').setAttribute('src', '/seen2');\
                document.createElement('div').innerHTML = '<img src=\"/seen3\">';</script>";
            net::test_server::Reply::ok("text/html", page)
        })
    });
    let mut tab = Tab::new();
    tab.engine.set_scripting(true);
    super::tests::load_all(&mut tab, server.url("/page.html"));
    let began = Instant::now();
    let seen = || {
        asked
            .lock()
            .unwrap()
            .iter()
            .filter(|p| p.starts_with("/seen"))
            .count()
    };
    while seen() < 3 && began.elapsed() < Duration::from_secs(5) {
        std::thread::sleep(Duration::from_millis(5));
        tab.engine.poll_network();
        tab.engine.run_tasks();
        tab.engine.frame(400, 300);
    }
    let mut asked = asked.lock().unwrap().clone();
    asked.sort();
    asked.retain(|path| path.starts_with("/seen"));
    assert_eq!(asked, ["/seen", "/seen2", "/seen3"]);
}

#[test]
fn an_image_let_go_of_before_the_page_is_shown_is_asked_for_and_heard() {
    // The first script's run ends with a collection, as it makes the
    // 16,384th node; the page has no body yet, so it is on its way still
    // as the next script comes.
    let server = serve(|path| match path {
        "/page.html" => Some(net::test_server::Reply::ok(
            "text/html",
            b"<!DOCTYPE html><head><script>\
              const lone = new WeakRef(document.createElement('i'));\
              (() => { const i = new Image(); i.onload = () => console.log('heard'); \
                i.src = '/counted.svg'; })();\
              const many = document.createElement('div');\
              many.innerHTML = '<b></b>'.repeat(16384);</script>\
              <script src=/next.js></script></head><body>x",
        )),
        "/next.js" => Some(net::test_server::Reply::ok(
            "text/javascript",
            b"console.log(lone.deref() === undefined, document.body)",
        )),
        "/counted.svg" => Some(net::test_server::Reply::ok(
            "image/svg+xml",
            b"<svg xmlns='http://www.w3.org/2000/svg' width='1' height='1'/>",
        )),
        _ => None,
    });
    let mut tab = Tab::new();
    tab.engine.set_scripting(true);
    tab.engine.navigate(server.url("/page.html"));
    let said = tab.run_until(|lines| lines.iter().any(|line| line == "heard"));
    assert_eq!(said, ["true null", "heard"]);
}

/// The paths asked for by the page at `/page.html`, whose fields are
/// `fields`, beside its own, in order of their names, each with its
/// `Referer`, the server's own address left out; and the console's lines.
fn asked_by(fields: &'static [(&str, &str)], page: &'static str) -> (Vec<String>, Vec<String>) {
    let server = serve(move |path| {
        let mut all = vec![("Content-Type", "text/html")];
        all.extend_from_slice(fields);
        match path {
            "/page.html" => Some(net::test_server::Reply::with_fields(
                200,
                &all,
                page.as_bytes(),
            )),
            "/doc" => Some(net::test_server::Reply::ok("text/html", b"<img src=/xhr>")),
            _ => None,
        }
    });
    let mut tab = Tab::new();
    tab.engine.set_scripting(true);
    super::tests::load_all(&mut tab, server.url("/page.html"));
    let mut lines = Vec::new();
    let began = Instant::now();
    while began.elapsed() < Duration::from_millis(400) {
        std::thread::sleep(Duration::from_millis(5));
        tab.engine.poll_network();
        tab.engine.run_tasks();
        tab.engine.frame(400, 300);
        let entries = tab.engine.take_console();
        lines.extend(entries.into_iter().map(|entry| entry.text));
    }
    let own = server.url("/").to_string();
    let mut asked: Vec<String> = server
        .requests()
        .iter()
        .filter(|request| !["/page.html", "/favicon.ico"].contains(&&*request.target))
        .map(|request| match request.header("Referer") {
            Some(from) => format!("{} from {}", request.target, from.replace(&own, "/")),
            None => request.target.clone(),
        })
        .collect();
    asked.sort();
    (asked, lines)
}

#[test]
fn an_image_let_go_of_obeys_the_pages_policies() {
    // Its Content-Security-Policy.
    let (asked, lines) = asked_by(
        &[("Content-Security-Policy", "img-src 'none'")],
        "<script>new Image().src = '/seen'; document.createElement('div').innerHTML = '<img src=/seen2>';</script>",
    );
    assert_eq!(asked, [""; 0]);
    let refused = |path: &str| {
        lines
            .iter()
            .any(|line| line.contains(path) && line.contains("img-src 'none'"))
    };
    assert!(refused("/seen:") && refused("/seen2:"), "{lines:?}");
    // Its referrer policy, and its own.
    let (asked, _) = asked_by(
        &[("Referrer-Policy", "origin")],
        "<script>new Image().src = '/seen'; let e = new Image(); e.referrerPolicy = 'no-referrer'; e.src = '/none'; \
         e = new Image(); e.referrerPolicy = 'unsafe-url'; e.src = '/whole'; e = null;</script>",
    );
    assert_eq!(asked, ["/none", "/seen from /", "/whole from /page.html"]);
}

#[test]
fn an_image_of_a_document_without_a_window_is_never_asked_for() {
    let (asked, _) = asked_by(
        &[],
        r#"<body><template><img src="/template"></template><script>
        const parse = (html) => new DOMParser().parseFromString(html, 'text/html');
        parse('<img src="/parser"><img srcset="/parser-set 1x"><video poster="/poster" src="/video"></video><audio src="/audio"></audio><script src="/script"></' + 'script><link rel=stylesheet href="/sheet">');
        window.held = parse('<img src="/held">');
        const made = document.implementation.createHTMLDocument('');
        made.body.innerHTML = '<img src="/made">';
        const one = made.createElement('img'); one.src = '/made-src';
        const template = document.createElement('template');
        template.innerHTML = '<img src="/template-html">';
        template.content.firstChild.src = '/template-src';
        const x = new XMLHttpRequest(); x.open('GET', '/doc'); x.responseType = 'document';
        x.onload = () => { window.doc = x.response; }; x.send();
        // Brought into the page's document, they are its own.
        document.adoptNode(parse('<img src="/adopted">').querySelector('img'));
        const copied = document.createElement('template');
        copied.innerHTML = '<img src="/copied">';
        document.importNode(copied.content, true);
        new Image().src = '/seen';
        </script>"#,
    );
    let asked: Vec<&str> = asked
        .iter()
        .map(|path| path.split(' ').next().unwrap())
        .collect();
    assert_eq!(asked, ["/adopted", "/copied", "/doc", "/seen"]);
}

/// What the scripts below wait for the collector with: `look(refs)` says
/// the names of those of `refs`, by name, whose object lives.
const LOOK: &str = "const look = async (refs) => {
        for (let n = 0; n < 3; n++) await collect();
        for (const name in refs) if (refs[name].deref()) console.log(name);
        console.log('end');
    };";

#[test]
fn what_a_stopped_load_was_to_bring_hears_so_and_is_let_go_of() {
    let page = format!(
        "<!doctype html><body><script>{COLLECT} {LOOK}
        const refs = {{}}, body = document.body; let left = 5;
        const make = (name, e) => {{
            refs[name] = new WeakRef(e);
            e.onload = () => console.log(name, 'load');
            e.onerror = () => {{ console.log(name, 'error', e.complete, e.naturalWidth); if (--left === 0) look(refs); }};
            return e;
        }};
        {{ const e = make('image', new Image()); e.src = '/never-image'; e.decode().catch((error) => console.log('decode', error.name)); }}
        {{ const e = make('script', document.createElement('script')); e.src = '/never-script'; body.append(e); e.remove(); }}
        {{ const e = make('ordered', document.createElement('script')); e.async = false; e.src = '/never-ordered'; body.append(e); e.remove(); }}
        {{ const e = make('module', document.createElement('script')); e.type = 'module'; e.src = '/never-module'; body.append(e); e.remove(); }}
        {{ const e = make('preload', document.createElement('link')); e.rel = 'modulepreload'; e.href = '/never-preload'; body.append(e); setTimeout(() => {{ e.remove(); console.log('ready'); }}, 300); }}
        </script>"
    )
    .into_bytes();
    let server = serve(move |path| match path {
        "/page.html" => Some(net::test_server::Reply::ok("text/html", &page)),
        path if path.starts_with("/never") => Some(net::test_server::Reply::Hang),
        _ => None,
    });
    let mut tab = Tab::new();
    tab.engine.set_scripting(true);
    tab.engine.navigate(server.url("/page.html"));
    assert_eq!(said_in(&mut tab, "ready"), ["ready"]);
    assert_eq!(tab.engine.load_state(), &crate::LoadState::Loading);
    tab.engine.stop();
    let mut lines = said_in(&mut tab, "end");
    lines.sort();
    assert_eq!(
        lines,
        [
            "decode EncodingError",
            "end",
            "image error true 0",
            "module error undefined undefined",
            "ordered error undefined undefined",
            "preload error undefined undefined",
            "script error undefined undefined",
        ]
    );
    assert_eq!(tab.engine.load_state(), &crate::LoadState::Loaded);
}

#[test]
fn a_stop_keeps_the_answers_that_have_come() {
    // Preloaded, each has its answer as it is asked for: to be taken with
    // the next tasks, and the load is stopped before them.
    let page = b"<!doctype html><link rel=preload as=image href=/image>
        <link rel=preload as=script href=/script><body>";
    let server = serve(move |path| match path {
        "/page.html" => Some(net::test_server::Reply::ok("text/html", page)),
        "/image" => Some(net::test_server::Reply::ok("image/gif", GIF_BYTES)),
        "/script" => Some(net::test_server::Reply::ok(
            "text/javascript",
            b"console.log('ran')",
        )),
        _ => None,
    });
    let mut tab = Tab::new();
    tab.engine.set_scripting(true);
    super::tests::load_all(&mut tab, server.url("/page.html"));
    tab.wait_until(|engine| {
        engine.network.preloads_waiting() == 2 && engine.network.in_flight() == 0
    });
    tab.engine.run_classic(
        "let left = 2; for (const [name, e] of [['image', new Image()], ['script', document.createElement('script')]]) {
            const heard = (event) => { console.log(name, event.type); if (--left === 0) setTimeout(() => console.log('end'), 50); };
            e.onload = heard; e.onerror = heard; e.src = '/' + name; document.body.append(e);
        }",
    );
    // Come, and not taken yet.
    assert_eq!(tab.engine.network.in_flight(), 2);
    tab.engine.stop();
    let mut lines = said_in(&mut tab, "end");
    lines.sort();
    assert_eq!(lines, ["end", "image load", "ran", "script load"]);
    let asked = |path| {
        server
            .requests()
            .iter()
            .filter(|r| r.target == path)
            .count()
    };
    assert_eq!((asked("/image"), asked("/script")), (1, 1));
}

#[test]
fn a_script_the_parser_waited_for_is_let_go_of_as_a_script_opens_the_document() {
    let page = format!(
        "<!doctype html><script>{COLLECT} {LOOK}
        setTimeout(() => {{
            const refs = {{}}; for (const e of document.querySelectorAll('script[src]')) refs[e.id] = new WeakRef(e);
            document.open(); document.write('<p>new'); document.close();
            // Heard of nothing, they go as all that wait are looked at,
            // which so many new nodes bring about.
            setTimeout(() => {{ window.held = document.createElement('div'); held.innerHTML = '<b></b>'.repeat(16384); look(refs); }}, 100);
        }}, 300);
        </script><script id=deferred defer src=/never-d></script><script id=blocking src=/never-b></script>"
    )
    .into_bytes();
    let server = serve(move |path| match path {
        "/page.html" => Some(net::test_server::Reply::ok("text/html", &page)),
        path if path.starts_with("/never") => Some(net::test_server::Reply::Hang),
        _ => None,
    });
    let mut tab = Tab::new();
    tab.engine.set_scripting(true);
    tab.engine.navigate(server.url("/page.html"));
    assert_eq!(said_in(&mut tab, "end"), ["end"]);
}

#[test]
fn an_image_another_of_its_attributes_changes_is_asked_for() {
    // Each alone in its turn: any other image made or changed meanwhile
    // has all of them looked at.
    let page = "<!doctype html><body><img id=a><img id=b loading=lazy style='display: none' src='/lazy'><script>
        const tick = (ms) => new Promise((r) => setTimeout(r, ms)), a = document.getElementById('a'), b = document.getElementById('b');
        const heard = async (name, e, change) => {
            let end; const told = new Promise((r) => { end = r; });
            e.onload = () => end('load'); e.onerror = () => end('error');
            await tick(300); change(); console.log(name, await Promise.race([told, tick(3000)]));
        };
        onload = async () => {
            const apart = new Image();
            await heard('srcset apart', apart, () => { apart.srcset = '/apart'; });
            await heard('srcset', a, () => { a.srcset = '/one 100w, /two 2000w'; a.sizes = '50px'; });
            await heard('sizes', a, () => { a.sizes = '1900px'; });
            await heard('crossorigin', a, () => { a.crossOrigin = 'anonymous'; });
            await heard('loading', b, () => { b.loading = 'eager'; });
            console.log('end');
        };</script>";
    let server = serve(move |path| match path {
        "/page.html" => Some(net::test_server::Reply::ok("text/html", page.as_bytes())),
        _ => Some(net::test_server::Reply::ok("image/gif", GIF_BYTES)),
    });
    let mut tab = Tab::new();
    tab.engine.set_scripting(true);
    tab.engine.navigate(server.url("/page.html"));
    assert_eq!(
        said_in(&mut tab, "end"),
        [
            "srcset apart load",
            "srcset load",
            "sizes load",
            "crossorigin load",
            "loading load",
            "end"
        ]
    );
    let mut asked: Vec<String> = server.requests().into_iter().map(|r| r.target).collect();
    asked.retain(|path| path != "/page.html" && path != "/favicon.ico");
    assert_eq!(asked, ["/apart", "/one", "/two", "/two", "/lazy"]);
}

#[test]
fn a_page_left_with_images_on_their_way_hears_no_error_of_them() {
    let scripts = "<script>
        const watch = (e) => { e.onerror = () => console.log(name, 'image error'); e.onload = () => console.log(name, 'image load'); return e; };
        addEventListener('error', () => console.log(name, 'error'), true);
        addEventListener('pagehide', () => console.log(name, 'pagehide'));
        // No more than six in all, the most connections a server is given.
        for (const kept of name === 'page' ? [1, 0] : [0]) { const e = watch(new Image()); e.src = '/never-' + name + kept; if (kept) document.body.append(e); }
        if (name === 'page') { const e = watch(document.createElement('script')); e.src = '/never-script'; document.body.append(e); }
        </script>";
    let page = format!(
        "<!doctype html><body><a href=/next.html>next</a><script>window.name = 'page';</script>{scripts}<iframe name=frame src=/inner.html></iframe>"
    );
    let inner = format!("<!doctype html><body>{scripts}<script>console.log('ready')</script>");
    let server = serve(move |path| match path {
        "/page.html" => Some(net::test_server::Reply::ok("text/html", page.as_bytes())),
        "/inner.html" => Some(net::test_server::Reply::ok("text/html", inner.as_bytes())),
        "/next.html" => Some(net::test_server::Reply::After(
            Duration::from_millis(700),
            Box::new(net::test_server::Reply::ok(
                "text/html",
                b"<script>setTimeout(() => console.log('next'), 300)</script>",
            )),
        )),
        path if path.starts_with("/never") => Some(net::test_server::Reply::Hang),
        _ => None,
    });
    let mut tab = Tab::new();
    tab.engine.set_scripting(true);
    tab.engine.navigate(server.url("/page.html"));
    assert_eq!(said_in(&mut tab, "ready"), ["ready"]);
    tab.engine
        .run_classic("document.querySelector('a').click();");
    let mut lines = said_in(&mut tab, "next");
    lines.sort();
    assert_eq!(lines, ["frame pagehide", "next", "page pagehide"]);
    // Come back to, it is loaded anew, and so are they.
    tab.engine.go_back();
    assert_eq!(said_in(&mut tab, "ready"), ["ready"]);
}
