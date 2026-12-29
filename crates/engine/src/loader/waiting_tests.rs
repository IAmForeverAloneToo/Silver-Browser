//! What has an answer to come is kept until it is heard though a page
//! holds nothing of it, and is let go of after.

use std::time::{Duration, Instant};

use crate::testing::{Tab, serve};

/// Garbage enough for the engine's collections to come on their own.
const GARBAGE: &str = "for (let i = 0; i < 400000; i++) { const o = {}; o.o = { o }; }";
const GIF: &str = "data:image/gif;base64,R0lGODlhAQABAIAAAAAAAP///yH5BAEAAAAALAAAAAABAAEAAAIBRAA7";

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
        lines.extend(entries.into_iter().map(|entry| entry.text));
    }
    lines.retain(|line| !line.starts_with("Failed to load"));
    lines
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
    let mut script = format!(
        "const GIF = '{GIF}'; const got = {{}}; let left = {};",
        20 * ways.len()
    );
    script += "const heard = (name) => (e) => () => { if (e.heard) return; e.heard = 1; got[name]++; if (--left === 0) end(); };
        const end = () => { for (const name in got) if (got[name] !== 20) console.log(name + ': ' + got[name]); console.log('end'); };
        setTimeout(end, 20000);";
    for (name, make) in ways {
        script += &format!(
            "got['{name}'] = 0; {{ const hear = heard('{name}'); for (let i = 0; i < 20; i++) {{ {make} }} }}"
        );
    }
    // The handler of one whose object no script ever had.
    script += "got.unnamed = 0; left += 20; const unnamed = heard('unnamed');
        for (let i = 0; i < 20; i++) { window['u' + i] = unnamed({}); document.createElement('div').innerHTML = '<img src=\"/u' + i + '\" onerror=\"u' + i + '()\">'; }";
    script += GARBAGE;
    assert_eq!(said(&script, "end"), ["end"]);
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
        let looks = 0;
        const look = () => {{
            {GARBAGE}
            if (++looks < 5) return setTimeout(look, 50);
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
