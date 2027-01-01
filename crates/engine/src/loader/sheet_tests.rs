//! Whose rules a page's scripts read (CSSOM section 6.1's origin-clean
//! flag): a sheet's as the response it came with allows, by every way to
//! it, in the reference browser's words (Chrome 159 on the same pages,
//! `sheet_readable.html` and the worker's below).

use std::sync::{Arc, OnceLock};

use net::Url;
use net::test_server::{Reply, TestServer};

use crate::testing::*;

/// The worker of the second page: how it answers `/worker.css`.
const WORKER: &str = "\
addEventListener('install', () => skipWaiting());
addEventListener('activate', (event) => event.waitUntil(clients.claim()));
addEventListener('fetch', (event) => {
  const [path, kind] = event.request.url.split('/').pop().split('?');
  if (path !== 'worker.css') return;
  const other = 'http://b.localhost:PORT';
  const type = { headers: { 'Content-Type': 'text/css' } };
  const opaque = () => fetch(other + '/a.css', { mode: 'no-cors' });
  event.respondWith(
    kind === 'made' ? new Response('a {} b {}', type)
    : kind === 'own' ? fetch('/a.css')
    : kind === 'opaque' ? opaque()
    : kind === 'cors' ? fetch(other + '/cors.css', { mode: 'cors' })
    : caches.open('kept').then(async (cache) => {
        await cache.put('/kept.css', await opaque());
        return cache.match('/kept.css');
      }));
});
";

/// The page the worker answers.
const WORKED: &str = "\
<!DOCTYPE html><script>
const rules = (sheet) => {
  try { return sheet ? sheet.cssRules.length : 'no sheet'; } catch (error) { return error.name; }
};
(async () => {
  if (!navigator.serviceWorker.controller) {
    await navigator.serviceWorker.register('/sw.js');
    await navigator.serviceWorker.ready;
    location.reload();
    return;
  }
  await new Promise((done) => addEventListener('load', done));
  const urls = ['made', 'own', 'opaque', 'cors', 'kept'].map((kind) => '/worker.css?' + kind);
  for (const url of [...urls, 'http://b.localhost:PORT/worker.css?made']) {
    const link = document.createElement('link');
    link.rel = 'stylesheet';
    await new Promise((done) => {
      link.onload = link.onerror = done; link.href = url; document.head.append(link);
    });
    console.log(url.split('?')[1] + ': ' + rules(link.sheet));
  }
  console.log('done');
})().catch((error) => { console.log('failed: ' + error); console.log('done'); });
</script>
";

/// Both sites, `a.localhost` and `b.localhost`, whose server answers
/// either the same; `PORT` is its port.
fn sites() -> TestServer {
    let port = Arc::new(OnceLock::<u16>::new());
    let seen = port.clone();
    let server = serve(move |target| {
        let any = ("Access-Control-Allow-Origin", "*");
        let (kind, field, body) = match target.split('?').next()? {
            "/page.html" => ("text/html", None, include_str!("sheet_readable.html")),
            "/worked.html" => ("text/html", None, WORKED),
            "/sw.js" => ("text/javascript", None, WORKER),
            "/a.css" => ("text/css", None, "a { color: red } b { color: green }"),
            "/b.css" => (
                "text/css",
                None,
                "@import 'http://a.localhost:PORT/a.css'; secret { color: red } c {}",
            ),
            "/below.css" => (
                "text/css",
                None,
                "@import 'http://a.localhost:PORT/mark.css';",
            ),
            "/mark.css" => ("text/css", None, "i { top: 7px }"),
            "/cors.css" => ("text/css", Some(any), "a {} b {}"),
            "/away.css" => ("", Some(("Location", "http://b.localhost:PORT/a.css")), ""),
            "/back.css" => ("", Some(("Location", "http://a.localhost:PORT/a.css")), ""),
            "/round.css" => ("", Some(("Location", "/a.css")), ""),
            "/imports.css" => (
                "text/css",
                None,
                "@import '/a.css'; @import 'http://b.localhost:PORT/a.css';\
                 @import 'http://b.localhost:PORT/cors.css';",
            ),
            "/cors-imports.css" => (
                "text/css",
                Some(any),
                "@import '/a.css'; @import 'http://a.localhost:PORT/a.css';",
            ),
            "/frame.html" => (
                "text/html",
                None,
                "<link rel=stylesheet href=/a.css>\
                 <link rel=stylesheet href='http://b.localhost:PORT/a.css'><p>",
            ),
            "/sandboxed.html" => (
                "text/html",
                None,
                "<style>a {} b {}</style><link rel=stylesheet href=/a.css>\
                 <link rel=stylesheet crossorigin href=/cors.css>\
                 <script>parent.postMessage([...document.styleSheets].map((sheet) => {\
                   try { return sheet.cssRules.length } catch (error) { return error.name }\
                 }).join(), '*')</script>",
            ),
            _ => return None,
        };
        let port = seen.get().map(u16::to_string).unwrap_or_default();
        let field = field.map(|(name, value)| (name, value.replace("PORT", &port)));
        let mut fields = vec![("Content-Type", kind)];
        fields.extend(field.iter().map(|(name, value)| (*name, value.as_str())));
        let status = match fields.last() {
            Some(("Location", _)) => 302,
            _ => 200,
        };
        Some(Reply::with_fields(
            status,
            &fields,
            body.replace("PORT", &port).as_bytes(),
        ))
    });
    let _ = port.set(server.url("/").port().expect("a port"));
    server
}

/// The console's lines of `path` of `a.localhost`, up to its `done`.
fn lines_of(path: &str) -> Vec<String> {
    lines_at(&sites(), path)
}

/// [`lines_of`] on `server`, whose port they say as `PORT`.
fn lines_at(server: &TestServer, path: &str) -> Vec<String> {
    let port = server.url("/").port().expect("a port");
    let mut tab = Tab::new();
    tab.engine.set_scripting(true);
    tab.engine
        .navigate(Url::parse(&format!("http://a.localhost:{port}{path}")).expect("a URL"));
    let mut lines = tab.run_until(|lines| lines.iter().any(|line| line == "done"));
    lines.pop();
    // The browser's own of the sheet CORS does not allow.
    lines.retain(|line| !line.starts_with("Failed to load resource"));
    let port = port.to_string();
    lines
        .iter()
        .map(|line| line.replace(&port, "PORT"))
        .collect()
}

#[test]
fn a_sheets_rules_are_read_and_changed_as_its_response_allows() {
    let insert = "SecurityError (Failed to execute 'METHOD' on 'CSSStyleSheet': \
                  Cannot access StyleSheet to insertRule)";
    let delete = insert.replace("insertRule", "deleteRule");
    let [insert_rule, add_rule] =
        ["insertRule", "addRule"].map(|method| insert.replace("METHOD", method));
    let [delete_rule, remove_rule] =
        ["deleteRule", "removeRule"].map(|method| delete.replace("METHOD", method));
    let wanted = [
        "own: 2".to_owned(),
        "other: refused".to_owned(),
        "rules: SecurityError (Failed to read the 'rules' property from 'CSSStyleSheet': \
         Cannot access rules)"
            .to_owned(),
        format!("insertRule: {insert_rule}"),
        format!("insertRule bad: {insert_rule}"),
        "insertRule none: TypeError (Failed to execute 'insertRule' on 'CSSStyleSheet': \
         1 argument required, but only 0 present.)"
            .to_owned(),
        format!("deleteRule: {delete_rule}"),
        format!("deleteRule far: {delete_rule}"),
        format!("addRule: {add_rule}"),
        format!("addRule end: {add_rule}"),
        format!("removeRule: {remove_rule}"),
        "replaceSync: NotAllowedError (Failed to execute 'replaceSync' on 'CSSStyleSheet': \
         Can't call replaceSync on non-constructed CSSStyleSheets.)"
            .to_owned(),
        "replace: NotAllowedError".to_owned(),
        "adopted: NotAllowedError".to_owned(),
        "plain members: true,text/css,,true,,,0,false".to_owned(),
        "disabled: true".to_owned(),
        "media: print".to_owned(),
        "clone: refused".to_owned(),
        "allowed: 2".to_owned(),
        "allowed, not asked: refused".to_owned(),
        // A sheet that failed to come is none with us; the reference
        // browser has an empty one that it refuses.
        "not allowed: no sheet".to_owned(),
        "to another: refused".to_owned(),
        "there and back: refused".to_owned(),
        "their addresses: true,true".to_owned(),
        "own to own: 2".to_owned(),
        "data: 2".to_owned(),
        "blob: 2".to_owned(),
        "parent: 3".to_owned(),
        "its imports: 2,refused,refused".to_owned(),
        "import members: true,true,true,,3".to_owned(),
        format!("import insert: {insert_rule}"),
        "style: 3".to_owned(),
        "its imports: refused,2".to_owned(),
        "allowed parent: 2".to_owned(),
        "its imports: refused,2".to_owned(),
    ];
    let lines = lines_of("/page.html");
    let (first, rest) = lines.split_at(wanted.len().min(lines.len()));
    assert_eq!(first, wanted);
    // What a script kept of a readable sheet is the sheet that took its
    // place, refused; the reference browser's reads the old one.
    let gone = "NotFoundError (The style sheet is gone.)";
    let mut kept = vec![
        "kept before: 2,2,a { color: red; }".to_owned(),
        "moved: refused".to_owned(),
    ];
    kept.extend(
        [
            "sheet",
            "list",
            "item",
            "rule",
            "declarations",
            "selector",
            "rule set",
            "insert",
            "delete",
        ]
        .map(|what| format!("kept {what}: SecurityError (Cannot access rules)")),
    );
    kept.extend([
        "import before: 2,true".to_owned(),
        format!("import kept: {gone},{gone},"),
        "taken out: SecurityError (Cannot access rules)".to_owned(),
    ]);
    let (said, rest) = rest.split_at(kept.len().min(rest.len()));
    assert_eq!(said, kept);
    assert_eq!(
        rest,
        [
            "preloaded: refused",
            "preloaded, asked: 2",
            "asked, then not: refused",
            "frame: 2,refused",
            "srcdoc frame: 2,refused",
            "sandboxed frame: 2,SecurityError,2",
            "shadow: refused",
            "all: 2,refused,refused,2,refused,refused,refused,2,2,2,3,3,2,refused,refused,2,refused",
        ]
    );
}

#[test]
fn a_sheet_a_worker_gave_is_read_as_the_answer_it_gave_allows() {
    // An answer its worker may not read comes empty here, and is no sheet;
    // the reference browser's has its rules, and refuses them. Whoever
    // fills it: "SecurityError" belongs in both places then.
    assert_eq!(
        lines_of("/worked.html"),
        [
            "made: 2",
            "own: 2",
            "opaque: no sheet",
            "cors: 2",
            "kept: no sheet",
            "made: 2",
        ]
    );
}

/// A page whose sheets are answered from another place than asked for.
/// Each place has its own `in.css`, and so its own `top`. With `?worker`,
/// those its worker answers.
const PLACED: &str = "\
<!DOCTYPE html><body><script>
const other = 'http://b.localhost:PORT';
const sheets = location.search === '?worker'
  ? ['/work.css?there', '/work.css?on', '/work.css?made']
  : ['/asked/loop.css', '/there/plain.css', '/asked/same.css', '/asked/away.css',
     other + '/asked/home.css', '/asked/twice.css', '/asked/outer.css'];
(async () => {
  if (sheets.length === 3 && !navigator.serviceWorker.controller) {
    await navigator.serviceWorker.register('/work.js');
    await navigator.serviceWorker.ready;
    location.reload();
    return;
  }
  for (const href of sheets) {
    const link = document.createElement('link');
    link.rel = 'stylesheet';
    link.href = href;
    document.head.append(link);
    const mark = document.body.appendChild(document.createElement('i'));
    const style = getComputedStyle(mark);
    while (style.top === 'auto') await new Promise((done) => setTimeout(done, 5));
    let rules = 'open';
    try { link.sheet.cssRules; } catch (error) { rules = error.name; }
    console.log([link.sheet.href === link.href ? href.split('/').pop() : link.sheet.href,
      style.top, style.backgroundImage, rules].join(' '));
    link.remove();
    mark.remove();
  }
  console.log('done');
})().catch((error) => { console.log('failed: ' + error); console.log('done'); });
</script>
";

/// The worker of [`PLACED`].
const PLACED_WORKER: &str = "\
addEventListener('install', () => skipWaiting());
addEventListener('activate', (event) => event.waitUntil(clients.claim()));
addEventListener('fetch', (event) => {
  const [path, kind] = event.request.url.split('/').pop().split('?');
  if (path !== 'work.css') return;
  event.respondWith(
    kind === 'there' ? fetch('/there/plain.css')
    : kind === 'on' ? fetch('/asked/same.css')
    : new Response('@import \"/there/in.css\"; i { background-image: url(pic.png) }',
      { headers: { 'Content-Type': 'text/css' } }));
});
";

/// The server of [`PLACED`], the same for both its sites: each path asked
/// for with its site's letter.
fn places() -> TestServer {
    TestServer::plain(|request| {
        let host = request.header("Host").unwrap_or_default();
        let port = host.rsplit(':').next().unwrap_or_default();
        let site = |name: &str, path: &str| format!("http://{name}.localhost:{port}{path}");
        let body = "@import 'in.css'; i { background-image: url(pic.png) }";
        let to = match request.target.as_str() {
            "/asked/loop.css" => site("a", "/there/loop.css"),
            "/asked/same.css" => "/there/plain.css".to_owned(),
            "/asked/away.css" => site("b", "/there/plain.css"),
            "/asked/home.css" => site("a", "/there/plain.css"),
            "/asked/twice.css" => site("b", "/asked/home.css"),
            "/asked/inner.css" => "/there/plain.css".to_owned(),
            _ => String::new(),
        };
        if !to.is_empty() {
            return Reply::with_fields(302, &[("Location", &to)], b"");
        }
        let (kind, body) = match request.target.split('?').next().unwrap_or_default() {
            "/placed.html" => ("text/html", PLACED),
            "/work.js" => ("text/javascript", PLACED_WORKER),
            "/there/plain.css" => ("text/css", body),
            "/there/loop.css" => (
                "text/css",
                "@import 'loop.css'; @import '/asked/loop.css'; @import '/there/loop.css?again';\
                 @import 'in.css';",
            ),
            "/asked/outer.css" => ("text/css", "@import '/asked/inner.css';"),
            "/asked/in.css" => ("text/css", "i { top: 1px }"),
            "/there/in.css" => ("text/css", "i { top: 7px }"),
            _ => return Reply::with_fields(404, &[], b""),
        };
        let body = body.replace("PORT", port);
        Reply::ok(kind, body.as_bytes())
    })
}

#[test]
fn a_sheets_urls_resolve_against_where_its_answer_came_from() {
    // As in Chrome 159: `href` is the URL asked for throughout, and rules
    // that came by way of another site stay closed (`twice.css`, from this
    // site to the other and back), though the last URL is this site's.
    let server = places();
    assert_eq!(
        lines_at(&server, "/placed.html"),
        [
            "loop.css 7px none open",
            "plain.css 7px url(\"http://a.localhost:PORT/there/pic.png\") open",
            "same.css 7px url(\"http://a.localhost:PORT/there/pic.png\") open",
            "away.css 7px url(\"http://b.localhost:PORT/there/pic.png\") SecurityError",
            "home.css 7px url(\"http://a.localhost:PORT/there/pic.png\") SecurityError",
            "twice.css 7px url(\"http://a.localhost:PORT/there/pic.png\") SecurityError",
            "outer.css 7px url(\"http://a.localhost:PORT/there/pic.png\") open",
        ]
    );
    // A sheet that imports itself, by either of its URLs, is asked for
    // once; by another, once more.
    let asked = server.requests();
    let count = |target: &str| asked.iter().filter(|r| r.target == target).count();
    assert_eq!(
        [
            "/asked/loop.css",
            "/there/loop.css",
            "/there/loop.css?again"
        ]
        .map(count),
        [1, 1, 1]
    );
    assert_eq!(count("/asked/in.css"), 0);
}

#[test]
fn a_sheet_a_worker_gave_resolves_against_its_answers_url() {
    assert_eq!(
        lines_at(&places(), "/placed.html?worker"),
        [
            "work.css?there 7px url(\"http://a.localhost:PORT/there/pic.png\") open",
            "work.css?on 7px url(\"http://a.localhost:PORT/there/pic.png\") open",
            "work.css?made 7px url(\"http://a.localhost:PORT/pic.png\") open",
        ]
    );
}
