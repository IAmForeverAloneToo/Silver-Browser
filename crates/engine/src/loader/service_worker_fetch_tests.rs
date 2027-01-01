//! A controlled document's requests through its service worker (M39 step
//! 5): `FetchEvent`, `respondWith` and what it may answer, the fallback
//! to the network, as the reference browser answered probe p2's page
//! (scratchpad `m39/pages/p2`, Chrome 155): its subresources (step 5),
//! its reload and its frame (step 6).

use net::test_server::{Reply, TestServer};

use crate::Url;
use crate::testing::*;

fn js(body: &str) -> Reply {
    Reply::with_fields(
        200,
        &[
            ("Content-Type", "text/javascript"),
            ("Cache-Control", "no-store"),
        ],
        body.as_bytes(),
    )
}

/// Probe p2's worker, its fetches of another origin's at `elsewhere`.
fn worker(elsewhere: &str) -> String {
    format!(
        "const seen = [];
self.addEventListener('install', e => e.waitUntil(caches.open('c').then(c => c.put('cached', new Response('from the cache', {{headers: {{'x-sw': 'cache'}}}})))));
self.addEventListener('activate', e => e.waitUntil(clients.claim()));
self.addEventListener('fetch', e => {{
  // The engine has no URL class: the path and the query cut by hand.
  const rest = '/' + e.request.url.split('/').slice(3).join('/');
  const at = rest.indexOf('?');
  const u = {{ search: at < 0 ? '' : rest.slice(at) }};
  const p = (at < 0 ? rest : rest.slice(0, at)).replace('/p2/', '');
  seen.push(p + ':' + e.request.mode + ':' + e.request.destination + ':' + e.request.method + ':' + (e.clientId ? 'c' : '-') + (e.resultingClientId ? 'r' : '-') + ':' + Object.getPrototypeOf(e).constructor.name);
  if (p.startsWith('synth')) e.respondWith(new Response('made ' + e.request.method + ' ' + u.search, {{status: 201, statusText: 'Made', headers: {{'x-sw': '1', 'content-type': 'text/x-made'}}}}));
  else if (p === 'missing.txt') e.respondWith(fetch(e.request));
  else if (p === 'error') e.respondWith(Response.error());
  else if (p === 'reject') e.respondWith(Promise.reject(new Error('no')));
  else if (p === 'twice') {{ e.respondWith(new Response('one')); try {{ e.respondWith(new Response('two')); }} catch (x) {{ seen.push('twice ' + x.name + ': ' + x.message); }} }}
  else if (p === 'late') {{ setTimeout(() => {{ try {{ e.respondWith(new Response('late')); }} catch (x) {{ seen.push('late ' + x.name + ': ' + x.message); }} }}, 0); }}
  else if (p === 'redirect') e.respondWith(Response.redirect('real.txt', 302));
  else if (p === 'opaque') e.respondWith(fetch('{elsewhere}/p2/real.txt', {{mode: 'no-cors'}}));
  else if (p === 'cached') e.respondWith(caches.match(e.request));
  else if (p === 'frame.html') e.respondWith(new Response('<p>made frame</p><script>parent.postMessage(\"frame text \" + document.querySelector(\"p\").textContent + \" controlled \" + !!navigator.serviceWorker.controller, \"*\")</scr' + 'ipt>', {{headers: {{'content-type': 'text/html'}}}}));
}});
self.addEventListener('message', e => e.source.postMessage(seen.join(' ')));"
    )
}

/// Probe p2's page, its log the console's.
fn page(elsewhere: &str) -> String {
    format!(
        "<!doctype html><script>
const log = (s) => console.log(s);
const round = Number(sessionStorage.getItem('round') || '0');
sessionStorage.setItem('round', round + 1);
const show = async (name, p) => {{
  try {{
    const r = await p;
    const text = await r.text();
    log(name + ': ' + r.status + ' ' + JSON.stringify(r.statusText) + ' type ' + r.type + ' url ' + r.url.replace(location.origin, '') + ' redirected ' + r.redirected + ' ct ' + r.headers.get('content-type') + ' x ' + r.headers.get('x-sw') + ' body ' + JSON.stringify(text.slice(0, 40)));
  }} catch (e) {{ log(name + ': ' + e.name + ': ' + e.message); }}
}};
(async () => {{
  if (round === 0) {{
    await navigator.serviceWorker.register('sw.js');
    await navigator.serviceWorker.ready;
    location.reload();
    return;
  }}
  log('controlled ' + !!navigator.serviceWorker.controller);
  await show('synth', fetch('synth?q=1'));
  await show('pass', fetch('real.txt'));
  await show('missing', fetch('missing.txt'));
  await show('error', fetch('error'));
  await show('reject', fetch('reject'));
  await show('twice', fetch('twice'));
  await show('late', fetch('late'));
  await show('redirect', fetch('redirect'));
  await show('cross', fetch('{elsewhere}/p2/real.txt', {{mode: 'no-cors'}}));
  await show('opaque-to-cors', fetch('opaque'));
  await show('post', fetch('synth', {{method: 'POST', body: 'b'}}));
  await show('cached', fetch('cached'));
  const img = new Image(); img.src = 'img.png';
  await new Promise(r => {{ img.onload = img.onerror = r; }});
  // A frame's realm is its own here (D24): it says what it has.
  const told = new Promise(r => addEventListener('message', e => r(e.data), {{once: true}}));
  const iframe = document.createElement('iframe'); iframe.src = 'frame.html';
  document.body.append(iframe);
  log(await told);
  const seen = await new Promise(r => {{ navigator.serviceWorker.onmessage = e => r(e.data); navigator.serviceWorker.controller.postMessage('seen?'); }});
  log('sw saw ' + seen);
  log('done');
}})().catch(e => {{ log('error ' + e.name + ': ' + e.message); log('done'); }});
</script>"
    )
}

#[test]
fn a_controlled_documents_requests_go_through_its_worker_as_the_reference_browsers_do() {
    let other =
        serve(|path| (path == "/p2/real.txt").then(|| Reply::ok("text/plain", b"the real text")));
    let elsewhere = other.url("/").origin().serialization();
    let (sw, body) = (worker(&elsewhere), page(&elsewhere));
    let server: TestServer = serve(move |path| match path {
        "/p2/index.html" => Some(html(&body)),
        "/p2/sw.js" => Some(js(&sw)),
        "/p2/real.txt" => Some(Reply::ok("text/plain", b"the real text")),
        _ => None,
    });
    let mut tab = Tab::new();
    tab.engine.set_scripting(true);
    tab.engine.navigate(server.url("/p2/index.html"));
    let lines = tab.run_until(|lines| lines.iter().any(|l| l == "done"));
    let origin = server.url("/").origin().serialization();
    // The console's own lines of the fetches that failed aside.
    let lines: Vec<String> = lines
        .into_iter()
        .filter(|l| !l.starts_with("Failed to fetch ") && !l.starts_with("Failed to load resource"))
        .map(|l| {
            l.replace(&origin, "ORIGIN")
                .replace(&elsewhere, "ELSEWHERE")
        })
        .collect();
    assert_eq!(
        lines,
        [
            "controlled true",
            "synth: 201 \"Made\" type basic url /p2/synth?q=1 redirected false ct text/x-made x 1 body \"made GET ?q=1\"",
            "pass: 200 \"Status\" type basic url /p2/real.txt redirected false ct text/plain x null body \"the real text\"",
            // The test server's reason phrase is "Status", where the
            // reference's server said "OK" and "Not Found".
            "missing: 404 \"Status\" type basic url /p2/missing.txt redirected false ct text/plain x null body \"not here\"",
            "error: TypeError: Failed to fetch",
            "reject: TypeError: Failed to fetch",
            "twice: 200 \"\" type basic url /p2/twice redirected false ct text/plain;charset=UTF-8 x null body \"one\"",
            "late: 404 \"Status\" type basic url /p2/late redirected false ct text/plain x null body \"not here\"",
            "redirect: 200 \"Status\" type basic url /p2/real.txt redirected true ct text/plain x null body \"the real text\"",
            "cross: 0 \"\" type opaque url  redirected false ct null x null body \"\"",
            "opaque-to-cors: TypeError: Failed to fetch",
            "post: 201 \"Made\" type basic url /p2/synth redirected false ct text/x-made x 1 body \"made POST \"",
            "cached: 200 \"\" type basic url /p2/cached redirected false ct text/plain;charset=UTF-8 x cache body \"from the cache\"",
            "frame text made frame controlled true",
            "sw saw index.html:navigate:document:GET:cr:FetchEvent synth:cors::GET:c-:FetchEvent real.txt:cors::GET:c-:FetchEvent missing.txt:cors::GET:c-:FetchEvent error:cors::GET:c-:FetchEvent reject:cors::GET:c-:FetchEvent twice:cors::GET:c-:FetchEvent twice InvalidStateError: Failed to execute 'respondWith' on 'FetchEvent': respondWith() was already called. late:cors::GET:c-:FetchEvent late InvalidStateError: Failed to execute 'respondWith' on 'FetchEvent': The event handler is already finished. redirect:cors::GET:c-:FetchEvent real.txt:cors::GET:c-:FetchEvent real.txt:no-cors::GET:c-:FetchEvent opaque:cors::GET:c-:FetchEvent synth:cors::POST:c-:FetchEvent cached:cors::GET:c-:FetchEvent img.png:no-cors:image:GET:c-:FetchEvent frame.html:navigate:iframe:GET:-r:FetchEvent",
            "done",
        ]
    );
}

#[test]
fn a_workers_answer_is_held_to_the_requests_integrity() {
    // As in the reference browser, whatever the worker answers with; and
    // the worker reads what the request is held to.
    let other = serve(|path| match path {
        "/made.css" => Some(Reply::ok("text/css", b"p { color: rgb(1, 2, 3) }")),
        "/made.js" => Some(js("ran++;")),
        _ => None,
    });
    let worker = "self.onfetch = (e) => {
          const [path, how] = e.request.url.split('/').pop().split('?');
          const type = path.endsWith('css') ? 'text/css' : 'text/javascript';
          if (path === 'told') e.respondWith(new Response(e.request.integrity));
          if (how === 'made') e.respondWith(new Response(
            path.endsWith('css') ? 'p { color: rgb(1, 2, 3) }' : 'ran++;', { headers: { 'content-type': type } }));
          if (how === 'passed') e.respondWith(fetch(e.request));
          if (how === 'asked') e.respondWith(fetch(e.request.url));
          if (how === 'opaque') e.respondWith(fetch('OTHER' + path, { mode: 'no-cors' }));
          if (how === 'sent') e.respondWith(Response.redirect('/s/' + path + '?plain'));
        };"
    .replace("OTHER", other.url("/").as_str());
    let page = r#"<p>p</p><script>
        const right = { css: 'sha256-54HYCAXWzaBwX2+DlUSVjp5+94cQl9Oz+ssT14SD/JM=',
          js: 'sha256-BQM4CtRo+SwUWIbKhwLXhPiWQPNnp74r2/cAtMX0ZkY=' };
        const wrong = 'sha256-' + 'A'.repeat(43) + '=';
        let ran = 0;
        const add = (kind, url, integrity) => new Promise((done) => {
          const css = kind === 'css', e = document.createElement(css ? 'link' : 'script');
          if (css) e.rel = 'stylesheet';
          e.setAttribute('integrity', integrity);
          const said = (event) => {
            const works = css ? getComputedStyle(document.querySelector('p')).color === 'rgb(1, 2, 3)' : ran === 1;
            e.remove(); ran = 0; done(event + ' ' + works); };
          e.onload = () => said('load'); e.onerror = () => said('error');
          e[css ? 'href' : 'src'] = url; document.head.append(e); });
        (async () => {
          if (!navigator.serviceWorker.controller) {
            await navigator.serviceWorker.register('sw.js');
            await navigator.serviceWorker.ready;
            location.reload();
            return;
          }
          for (const how of ['made', 'passed', 'asked', 'sent']) for (const kind of ['css', 'js']) {
            const url = 'made.' + kind + '?' + how, say = [];
            for (const value of [right[kind], wrong]) {
              say.push(await add(kind, url, value));
              say.push(await fetch(url, { integrity: value }).then((r) => r.text()).then(() => 'read', (x) => x.name));
            }
            console.log(how + ' ' + kind + ': ' + say.join(', '));
          }
          // Another origin's, which no script may read: refused whatever
          // the hash, and the right one is not told from a wrong one. (With
          // none it is empty here, G186: `sri`'s own test has one with bytes.)
          for (const kind of ['css', 'js']) {
            const say = [];
            for (const value of [right[kind], wrong]) {
              say.push(await add(kind, 'made.' + kind + '?opaque', value));
              say.push(await fetch('made.' + kind + '?opaque', { mode: 'no-cors', integrity: value })
                .then((r) => r.type, (x) => x.name + ' ' + x.message));
            }
            console.log('opaque ' + kind + ': ' + say.join(', '));
          }
          // Nothing to hold it to.
          for (const how of ['made', 'passed']) for (const value of ['', 'md5-x', 'sha256-']) {
            const css = await add('css', 'made.css?' + how, value), js = await add('js', 'made.js?' + how, value);
            console.log(`${how} by "${value}": ${css}, ${js}`);
          }
          console.log('told: ' + await (await fetch('told', { integrity: 'md5-x' })).text());
        })();</script>"#;
    let server = serve(
        move |path| match path.split('?').next().unwrap_or_default() {
            "/s/page.html" => Some(html(page)),
            "/s/sw.js" => Some(js(&worker)),
            "/s/made.css" => Some(Reply::ok("text/css", b"p { color: rgb(1, 2, 3) }")),
            "/s/made.js" => Some(js("ran++;")),
            _ => None,
        },
    );
    let mut tab = Tab::new();
    tab.engine.set_scripting(true);
    tab.engine.navigate(server.url("/s/page.html"));
    let mut lines = tab.run_until(|lines| lines.iter().any(|l| l.starts_with("told: ")));
    lines.retain(|l| !l.starts_with("Failed to "));
    let mut wanted: Vec<String> = ["made", "passed", "asked", "sent"]
        .iter()
        .flat_map(|how| {
            ["css", "js"]
                .map(|kind| format!("{how} {kind}: load true, read, error false, TypeError"))
        })
        .collect();
    let refused = "error false, TypeError Failed to fetch";
    for kind in ["css", "js"] {
        wanted.push(format!("opaque {kind}: {refused}, {refused}"));
    }
    for how in ["made", "passed"] {
        for value in ["", "md5-x", "sha256-"] {
            wanted.push(format!("{how} by \"{value}\": load true, load true"));
        }
    }
    wanted.push("told: md5-x".to_owned());
    assert_eq!(lines, wanted);
}

#[test]
fn a_navigation_a_stale_registration_controls_checks_it_for_an_update() {
    // M39 step 6: Soft Update, a day after the last check.
    let fetched = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let count = fetched.clone();
    let server = serve(move |path| match path {
        "/s/page.html" => Some(html(
            "<script>navigator.serviceWorker.register('sw.js').then(() => navigator.serviceWorker.ready).then(() => console.log('ready'));</script>",
        )),
        "/s/sw.js" => {
            count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Some(js("self.onfetch = () => {};"))
        }
        _ => None,
    });
    let context = crate::Context::new();
    let mut tab = Tab::new();
    tab.engine.join(&context);
    tab.engine.set_scripting(true);
    tab.engine.navigate(server.url("/s/page.html"));
    tab.run_until(|lines| lines.iter().any(|l| l == "ready"));
    assert_eq!(fetched.load(std::sync::atomic::Ordering::SeqCst), 1);
    let key = server.url("/").origin().serialization();
    let scope = server.url("/s/");
    // A fresh registration is not checked again.
    tab.engine.navigate(server.url("/s/page.html"));
    tab.run_until(|lines| lines.iter().any(|l| l == "ready"));
    assert_eq!(fetched.load(std::sync::atomic::Ordering::SeqCst), 1);
    // Two days on, the next navigation it controls checks it.
    {
        let mut storage = context.shared_storage().lock().unwrap();
        let registry = storage.service_workers(&key);
        let id = registry.get(&key, scope.as_str()).expect("registered");
        registry.age(id, 2 * 24 * 60 * 60);
    }
    tab.engine.navigate(server.url("/s/page.html"));
    wait_for(|| fetched.load(std::sync::atomic::Ordering::SeqCst) == 2);
}

#[test]
fn a_page_a_worker_made_reaches_what_the_workers_own_server_may() {
    // A page its worker answers was taken for a public one, and waited for
    // leave to ask its own server, on this machine, for anything.
    let server = serve(move |path| {
        match path {
        "/s/page.html" => Some(html(
            "<script>navigator.serviceWorker.register('sw.js').then(() => navigator.serviceWorker.ready).then(() => console.log('ready'));</script>",
        )),
        "/s/sw.js" => Some(js(
            "self.onfetch = (e) => {
               if (e.request.url.endsWith('/made')) e.respondWith(new Response(
                 '<script>fetch(\"/data\").then(r => r.text()).then(t => console.log(\"read \" + t), () => console.log(\"refused\"))</scr' + 'ipt>',
                 {headers: {'content-type': 'text/html'}}));
             };",
        )),
        "/data" => Some(Reply::ok("text/plain", b"the data")),
        _ => None,
    }
    });
    let context = crate::Context::new();
    let mut tab = Tab::new();
    tab.engine.join(&context);
    tab.engine.set_scripting(true);
    tab.engine.navigate(server.url("/s/page.html"));
    tab.run_until(|lines| lines.iter().any(|l| l == "ready"));
    let asked = || {
        let requests = server.requests().into_iter();
        requests.filter(|r| r.target == "/data").count()
    };
    let read = |lines: &[String]| lines.iter().any(|l| l == "read the data");
    tab.engine.navigate(server.url("/s/made"));
    tab.run_until(read);
    assert_eq!((tab.engine.permission_prompt(), asked()), (None, 1));
    // One whose script came from the public network has to ask, and so has
    // one kept from before that was known.
    let key = server.url("/").origin().serialization();
    let scope = server.url("/s/");
    let registry = |change: &dyn Fn(&mut crate::service_worker::Registry, u64)| {
        let mut storage = context.shared_storage().lock().unwrap();
        let registry = storage.service_workers(&key);
        let id = registry.get(&key, scope.as_str()).expect("registered");
        change(registry, id);
    };
    for space in [Some(net::AddressSpace::Public), None] {
        registry(&|registry, id| registry.came_from(id, space));
        tab.engine.navigate(server.url("/s/made"));
        wait_for(|| {
            tab.engine.poll_network();
            tab.engine.run_tasks();
            tab.engine.permission_prompt().is_some()
        });
        let prompt = tab.engine.permission_prompt().expect("one");
        assert_eq!(asked(), 1, "not before the answer");
        tab.engine.answer_prompt(prompt.id, None);
        tab.run_until(|lines| lines.iter().any(|l| l == "refused"));
        assert_eq!(asked(), 1);
    }
    // Its next update, the script the same, tells where it comes from.
    registry(&|registry, id| registry.age(id, 2 * 24 * 60 * 60));
    tab.engine.navigate(server.url("/s/page.html"));
    wait_for(|| {
        let known = context.service_workers().query(&key, |registry| {
            let id = registry.get(&key, scope.as_str())?;
            let active = registry.registration(id)?.active?;
            registry.version(active)?.space
        });
        known == Some(net::AddressSpace::Loopback)
    });
    tab.engine.navigate(server.url("/s/made"));
    tab.run_until(read);
    assert_eq!((tab.engine.permission_prompt(), asked()), (None, 2));
}

/// Whether a page has to ask before it reaches a server of this machine's,
/// which its worker answered `way`: the worker's server in the space
/// `server`, its script recorded as from `script`.
fn asks(way: &str, server: net::AddressSpace, script: net::AddressSpace) -> bool {
    let data = TestServer::plain(|_| {
        Reply::with_fields(
            200,
            &[
                ("Content-Type", "text/plain"),
                ("Access-Control-Allow-Origin", "*"),
            ],
            b"the data",
        )
    });
    let behind = format!(
        "<script>fetch('{}').then(r => r.text()).then(t => console.log('read ' + t), () => console.log('refused'));</script>",
        data.url("/data")
    );
    let site = serve(move |path| match path {
        "/s/page.html" => Some(html(
            "<script>navigator.serviceWorker.register('sw.js').then(() => navigator.serviceWorker.ready).then(() => console.log('ready'));</script>",
        )),
        "/s/sw.js" => Some(js("const kept = async (at) => {
               const cache = await caches.open('c');
               await cache.put(at, await fetch(at));
               return cache.match(at);
             };
             self.onfetch = (e) => {
               const way = e.request.url.split('/').pop();
               if (way === 'passed') e.respondWith(fetch('/behind'));
               if (way === 'cloned') e.respondWith(fetch('/behind').then(r => r.clone()));
               if (way === 'kept') e.respondWith(kept('/behind'));
             };")),
        "/behind" => Some(html(&behind)),
        _ => None,
    });
    let at = std::net::SocketAddr::from(([127, 0, 0, 1], site.port()));
    let context =
        crate::Context::with_transport(net::transport::Config::default().treat_as(at, server));
    let mut tab = Tab::new();
    tab.engine.join(&context);
    tab.engine.set_scripting(true);
    tab.engine.navigate(site.url("/s/page.html"));
    tab.run_until(|lines| lines.iter().any(|l| l == "ready"));
    let key = site.url("/").origin().serialization();
    {
        let mut storage = context.shared_storage().lock().unwrap();
        let registry = storage.service_workers(&key);
        let id = registry.get(&key, site.url("/s/").as_str());
        registry.came_from(id.expect("registered"), Some(script));
    }
    tab.engine.navigate(site.url(&format!("/s/{way}")));
    let mut read = false;
    wait_for(|| {
        tab.engine.poll_network();
        tab.engine.run_tasks();
        let lines = tab.engine.take_console();
        read |= lines.iter().any(|line| line.text == "read the data");
        read || tab.engine.permission_prompt().is_some()
    });
    let asked = tab.engine.permission_prompt().is_some();
    assert_eq!(data.requests().is_empty(), asked, "not before the answer");
    asked
}

#[test]
fn a_page_a_worker_fetched_is_as_public_as_its_server_and_its_worker() {
    use net::AddressSpace::{Loopback, Public};
    for way in ["passed", "cloned"] {
        assert!(!asks(way, Loopback, Loopback), "{way}");
        assert!(asks(way, Public, Loopback), "{way}: its server is public");
        assert!(asks(way, Loopback, Public), "{way}: its worker is");
    }
    // One of its own server's from a cache is where the worker is.
    assert!(!asks("kept", Loopback, Loopback));
    assert!(asks("kept", Loopback, Public));
}

#[test]
fn a_navigations_resulting_client_is_the_document_it_makes() {
    // M39 step 6: the id the navigation reserved is its document's.
    let server = serve(|path| {
        match path {
        "/r/page.html" => Some(html(
            "<script>
             (async () => {
               if (!navigator.serviceWorker.controller) {
                 await navigator.serviceWorker.register('sw.js');
                 await navigator.serviceWorker.ready;
                 location.reload();
                 return;
               }
               navigator.serviceWorker.onmessage = (e) => console.log(e.data);
               navigator.serviceWorker.controller.postMessage('who');
             })();
             </script>",
        )),
        "/r/sw.js" => Some(js(
            "self.onfetch = (e) => { if (e.request.mode === 'navigate') e.waitUntil(caches.open('r').then(c => c.put('/resulting', new Response(e.resultingClientId)))); };
             self.onmessage = async (e) => {
               const resulting = await (await caches.match('/resulting')).text();
               e.source.postMessage('resulting is the document ' + (resulting === e.source.id) + ' ' + (resulting.length > 0));
             };",
        )),
        _ => None,
    }
    });
    let mut tab = Tab::new();
    tab.engine.set_scripting(true);
    tab.engine.navigate(server.url("/r/page.html"));
    let lines = tab.run_until(|lines| lines.iter().any(|l| l.starts_with("resulting")));
    assert!(
        lines.contains(&"resulting is the document true true".to_owned()),
        "{lines:?}"
    );
}

#[test]
fn a_worker_has_no_unreadable_partial_answer_to_give_a_script() {
    // Fetch refuses an opaque 206 asked for with a range to a request
    // without one: a script would run from a place in another site's file
    // that the page chose. Here a worker's `no-cors` requests ask for no
    // range, and what it passes on of an opaque answer is empty. Whoever
    // changes either needs Fetch's rule.
    let other = TestServer::plain(|request| match request.header("Range") {
        Some(range) => Reply::with_fields(
            206,
            &[
                ("Content-Type", "text/javascript"),
                ("Content-Range", "bytes 0-24/99"),
            ],
            format!("console.log('ran {range:9.9}')").as_bytes(),
        ),
        None => Reply::ok("text/javascript", b"console.log('ran the whole')"),
    });
    let file = other.url("/file.js");
    let sw = format!(
        "const kept = {{}};
         const ways = {{
           itself: (r) => r,
           clone: (r) => r.clone(),
           again: (r) => new Request(r),
           fields: (r) => new Request(r, {{headers: r.headers}}),
           made: (r) => new Request(r.url, {{mode: 'no-cors', headers: {{Range: 'bytes=0-'}}}}),
         }};
         self.addEventListener('activate', e => e.waitUntil(clients.claim()));
         self.addEventListener('fetch', e => {{
           const [name, way] = e.request.url.split('?');
           if (name === '{file}') {{
             const asked = e.request.headers.get('Range') + ' ' + e.request.clone().destination + ' ' + e.request.mode;
             kept[way] = fetch(ways[way](e.request)).then(r => [asked + ' got ' + r.type + ' ' + r.status, r], x => [asked + ' ' + x, Response.error()]);
             e.respondWith(kept[way].then(k => k[1].clone()));
           }} else if (name.endsWith('/kept.js')) e.respondWith(kept[way].then(k => k[1]));
           else if (name.endsWith('/asked')) e.respondWith(kept[way].then(k => new Response(k[0])));
         }});"
    );
    let page = format!(
        "<!doctype html><script>
         (async () => {{
           if (!navigator.serviceWorker.controller) {{
             await navigator.serviceWorker.register('sw.js');
             await navigator.serviceWorker.ready;
             location.reload();
             return;
           }}
           for (const way of ['itself', 'clone', 'again', 'fields', 'made']) {{
             const audio = new Audio();
             await new Promise(r => {{ audio.onerror = r; audio.src = '{file}?' + way; audio.load(); }});
             console.log(way + ': ' + await (await fetch('asked?' + way)).text());
             const script = document.createElement('script');
             script.src = 'kept.js?' + way;
             console.log(await new Promise(r => {{
               script.onload = () => r('loaded');
               script.onerror = () => r('refused');
               document.head.append(script);
             }}));
           }}
           console.log('done');
         }})().catch(e => {{ console.log(e.name + ': ' + e.message); console.log('done'); }});
         </script>"
    );
    let server = serve(move |path| match path {
        "/k/page.html" => Some(html(&page)),
        "/k/sw.js" => Some(js(&sw)),
        _ => None,
    });
    let mut tab = Tab::new();
    tab.engine.set_scripting(true);
    tab.engine.navigate(server.url("/k/page.html"));
    let mut lines = tab.run_until(|lines| lines.iter().any(|l| l == "done"));
    lines.retain(|line| !line.starts_with("Failed to load script "));
    let want: Vec<String> = ["itself", "clone", "again", "fields", "made"]
        .iter()
        .flat_map(|way| {
            [
                format!("{way}: bytes=0-16777215 audio no-cors got opaque 0"),
                "refused".to_owned(),
            ]
        })
        .chain(["done".to_owned()])
        .collect();
    assert_eq!(lines, want);
    let ranges = other.requests();
    let ranges: Vec<_> = ranges.iter().map(|r| r.header("Range")).collect();
    assert_eq!(ranges, [None; 5]);
}

/// The page a worker answers `way` with, which says its origin, and where
/// the browser has it; nothing said where it is an error page.
fn stands(way: &str) -> (String, String) {
    let says = "<title>answered</title><script>console.log(location.origin + ' ' + document.baseURI + ' ' + new URL('rel.png', document.baseURI).pathname)</script>";
    let elsewhere = TestServer::plain(move |_| {
        Reply::with_fields(
            200,
            &[
                ("Content-Type", "text/html"),
                ("Access-Control-Allow-Origin", "*"),
            ],
            says.as_bytes(),
        )
    });
    let other = elsewhere.url("/page");
    let away = other.to_string();
    let site = serve(move |path| match path {
        "/s/page.html" => Some(html(
            "<title>first</title><script>navigator.serviceWorker.register('sw.js').then(() => navigator.serviceWorker.ready).then(() => console.log('ready'));</script>",
        )),
        "/s/sw.js" => Some(js(&format!(
            "self.onfetch = (e) => {{
               const way = e.request.url.split('/').pop();
               if (way === 'other') e.respondWith(fetch('{other}'));
               if (way === 'own') e.respondWith(fetch('/behind'));
               if (way === 'stayed') e.respondWith(fetch('/hop'));
               if (way === 'moved') e.respondWith(fetch('/away'));
               if (way === 'app') e.respondWith(fetch(e.request));
             }};"
        ))),
        "/behind" | "/s/app/" => Some(html(says)),
        "/s/app" => Some(Reply::with_fields(302, &[("Location", "/s/app/")], b"")),
        "/hop" => Some(Reply::with_fields(302, &[("Location", "/behind")], b"")),
        "/away" => Some(Reply::with_fields(302, &[("Location", &away)], b"")),
        _ => None,
    });
    let context = crate::Context::new();
    let mut tab = Tab::new();
    tab.engine.join(&context);
    tab.engine.set_scripting(true);
    tab.engine.navigate(site.url("/s/page.html"));
    tab.run_until(|lines| lines.iter().any(|l| l == "ready"));
    tab.engine.navigate(site.url(&format!("/s/{way}")));
    let mut said = String::new();
    wait_for(|| {
        tab.engine.poll_network();
        tab.engine.run_tasks();
        let lines = tab.engine.take_console();
        said.extend(lines.into_iter().map(|line| line.text));
        let title = tab.engine.title();
        !said.is_empty() || !["first", "answered"].contains(&title.as_str())
    });
    let own = site.url("/").to_string();
    let own = own.trim_end_matches('/');
    let at = tab.engine.url().map(Url::to_string).unwrap_or_default();
    (said.replace(own, "own"), at.replace(own, "own"))
}

#[test]
fn a_page_its_worker_fetched_is_at_the_address_asked_for() {
    for way in ["own", "other", "stayed"] {
        let at = format!("own/s/{way}");
        assert_eq!(stands(way), (format!("own {at} /s/rel.png"), at));
    }
    // The load itself redirected on its way: in its own origin, its
    // relative URLs are of where it ended; to another's, an error.
    let end = "own/s/app/".to_owned();
    assert_eq!(stands("app"), (format!("own {end} /s/app/rel.png"), end));
    assert_eq!(stands("moved"), (String::new(), "own/s/moved".to_owned()));
}

/// What is said, and where the tab is, once `/s/next`, which is `page`,
/// or another of a site whose worker answers by `ways`, is loaded.
fn answered(path: &str, ways: String, page: &str) -> (Vec<String>, String) {
    let page = page.to_owned();
    let site = serve(move |asked| match asked {
        "/s/page.html" => Some(html(
            "<title>first</title><script>navigator.serviceWorker.register('sw.js').then(() => navigator.serviceWorker.ready).then(() => console.log('ready'));</script>",
        )),
        "/s/sw.js" => Some(js(&ways)),
        "/s/next" => Some(html(&page)),
        _ => None,
    });
    let context = crate::Context::new();
    let mut tab = Tab::new();
    tab.engine.join(&context);
    tab.engine.set_scripting(true);
    tab.engine.navigate(site.url("/s/page.html"));
    tab.run_until(|lines| lines.iter().any(|l| l == "ready"));
    tab.engine.navigate(site.url(path));
    let mut said: Vec<String> = Vec::new();
    wait_for(|| {
        tab.engine.poll_network();
        tab.engine.run_tasks();
        // What the page says, not what the engine says of a failed load.
        let lines = tab.engine.take_console().into_iter().map(|line| line.text);
        said.extend(lines.filter(|line| !line.starts_with("Failed to ")));
        !said.is_empty() || !["first", "next"].contains(&tab.engine.title().as_str())
    });
    let own = site.url("/").to_string();
    let own = own.trim_end_matches('/');
    let at = tab.engine.url().map(Url::to_string).unwrap_or_default();
    (
        said.iter().map(|line| line.replace(own, "own")).collect(),
        at.replace(own, "own"),
    )
}

#[test]
fn a_workers_redirect_leads_to_the_web_alone() {
    let file = std::env::temp_dir().join(format!("silver-redirect-{}.html", std::process::id()));
    let says = "<title>shown</title><script>top.console.log('shown'); parent.postMessage('shown', '*')</script>";
    std::fs::write(&file, says).expect("written");
    let address = Url::from_file_path(&file).expect("a file URL").to_string();
    for to in [address, format!("data:text/html,{says}")] {
        let ways = format!(
            "self.onfetch = (e) => {{ if (e.request.url.endsWith('/elsewhere')) e.respondWith(Response.redirect({to:?})); }};"
        );
        let refused = (Vec::<String>::new(), "own/s/elsewhere".to_owned());
        assert_eq!(answered("/s/elsewhere", ways.clone(), ""), refused, "{to}");
        // Nor a frame's, nor a request of the page's own.
        let page = "<title>next</title><iframe src=elsewhere></iframe><script>
            let heard = ''; onmessage = (e) => heard += e.data;
            onload = () => fetch('elsewhere').then(() => 'answered', (x) => x.name).then((said) => setTimeout(() => console.log(said + heard), 50));
            </script>";
        let (said, _) = answered("/s/next", ways, page);
        assert_eq!(said, ["TypeError"], "{to}");
    }
    let _ = std::fs::remove_file(&file);
}

#[test]
fn a_requests_authorization_stays_with_its_site_by_its_workers_redirect() {
    let (sender, heard) = std::sync::mpsc::channel();
    let sender = std::sync::Mutex::new(sender);
    let elsewhere = TestServer::plain(move |request| {
        if request.method == "GET" {
            let field = request.header("Authorization").map(str::to_owned);
            let _ = sender.lock().expect("no panic").send(field);
        }
        Reply::with_fields(
            200,
            &[
                ("Access-Control-Allow-Origin", "*"),
                ("Access-Control-Allow-Headers", "authorization"),
            ],
            b"heard",
        )
    });
    let ways = format!(
        "self.onfetch = (e) => {{ if (e.request.url.endsWith('/signed')) e.respondWith(Response.redirect('{}')); }};",
        elsewhere.url("/heard")
    );
    let page = "<title>next</title><script>fetch('signed', {headers: {Authorization: 'Basic eDp5'}}).then((r) => r.text()).then((t) => console.log('got ' + t), (x) => console.log('error ' + x));</script>";
    let (said, _) = answered("/s/next", ways, page);
    assert_eq!(said, ["got heard"]);
    assert_eq!(heard.try_iter().collect::<Vec<_>>(), [None]);
}

#[test]
fn a_module_workers_script_is_not_redirected_to_another_site() {
    let elsewhere = TestServer::plain(|_| {
        Reply::with_fields(
            200,
            &[
                ("Content-Type", "text/javascript"),
                ("Access-Control-Allow-Origin", "*"),
            ],
            b"postMessage(self.origin)",
        )
    });
    let away = elsewhere.url("/who.js").to_string();
    let site = TestServer::plain(move |request| match request.target.as_str() {
        "/away.js" => Reply::with_fields(302, &[("Location", &away)], b""),
        "/own.js" => Reply::with_fields(302, &[("Location", "/who.js")], b""),
        "/who.js" => js("postMessage('ran')"),
        _ => html(
            "<script>for (const name of ['away', 'own']) { const w = new Worker(name + '.js', {type: 'module'}); w.onmessage = (e) => console.log(name + ' ' + e.data); w.onerror = () => console.log(name + ' error'); }</script>",
        ),
    });
    let mut tab = Tab::new();
    tab.engine.set_scripting(true);
    tab.engine.navigate(site.url("/"));
    let mut said = tab.run_until(|lines| lines.len() == 2);
    said.sort();
    assert_eq!(said, ["away error", "own ran"]);
}
