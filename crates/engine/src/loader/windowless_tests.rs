//! Documents without a window: what `DOMParser` and `createHTMLDocument`
//! make, and a template's contents. No script written in their markup runs
//! and nothing they name is fetched. What each step says is the reference
//! browser's answer (version 159, 27 December 2026, the same steps).

use crate::LoadState;
use crate::testing::*;

const HELP: &str = "const ran = []; \
    const parse = (m, t = 'text/html') => new DOMParser().parseFromString(m, t); \
    const fire = (e, t = 'click') => { ran.length = 0; e.dispatchEvent(new Event(t)); \
      return '[' + ran.join() + ']'; }; \
    const kind = (f) => f === null ? 'null' : typeof f; \
    const B = (n) => `<b onclick=\"ran.push('${n}')\">x</b>`; \
    const first = (m) => parse(m).body.firstChild; \
    const put = (e) => document.body.appendChild(e); \
    const templ = (m) => { const t = document.createElement('template'); \
      t.innerHTML = m; return t.content; }; \
    let d, e, t;";

/// A page of `HELP`, `markup` and `script`, loaded; its console's lines
/// but for those of files that did not come, and what it asked for.
fn page(markup: &str, script: &str) -> (Vec<String>, Vec<String>) {
    let page = format!(
        "<!doctype html><body>{markup}<script>{HELP} \
         const steps = async () => {{ {script} }}; \
         onload = () => steps().catch((x) => console.log('threw ' + x)) \
           .finally(() => console.log('done'));</script>"
    );
    let server = serve(move |path| (path == "/page.html").then(|| html(&page)));
    let mut tab = Tab::new();
    tab.engine.set_scripting(true);
    tab.engine.set_viewport(800, 600);
    tab.engine.navigate(server.url("/page.html"));
    let mut lines = tab.run_until(|lines| lines.iter().any(|line| line == "done"));
    tab.settle();
    tab.wait_until(|engine| engine.load_state() == &LoadState::Loaded);
    lines.retain(|line| line != "done" && !line.starts_with("Failed to load"));
    let asked = server.requests().into_iter().map(|request| request.target);
    let asked = asked.filter(|path| path != "/page.html" && path != "/favicon.ico");
    (lines, asked.collect())
}

/// Each case's `script` ends in what it says; `says` is the reference's.
fn hold(cases: &[(&str, &str)]) {
    let mut wrong = Vec::new();
    for (script, says) in cases {
        let script = match script.rfind(';') {
            Some(end) => format!("{}; console.log({})", &script[..end], &script[end + 1..]),
            None => format!("console.log({script})"),
        };
        let (lines, _) = page("", &script);
        if lines != [*says] {
            wrong.push(format!("{script}\n    says {lines:?}, not {says:?}"));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

#[test]
fn a_handler_in_markup_waits_for_a_window() {
    hold(&[
        ("e = first(B('a')); kind(e.onclick), fire(e)", "null []"),
        // Asked for or fired there, it is gone for good.
        (
            "e = first(B('a')); fire(e); put(e); kind(e.onclick), fire(e)",
            "null []",
        ),
        ("e = first(B('a')); e.onclick; put(e); fire(e)", "[]"),
        // Not asked for, it is the page's where it is moved or copied.
        (
            "e = put(first(B('b'))); kind(e.onclick), fire(e)",
            "function [b]",
        ),
        (
            "e = document.importNode(first(B('c')), true); fire(e)",
            "[c]",
        ),
        ("e = first(B('c')).cloneNode(true); fire(e)", "[]"),
        // A template's contents.
        (
            "e = templ(B('t')).firstChild; kind(e.onclick), fire(e)",
            "null []",
        ),
        (
            "e = templ(B('t')).cloneNode(true).firstChild; fire(e)",
            "[]",
        ),
        (
            "e = document.importNode(templ(B('t')), true).firstChild; fire(e)",
            "[t]",
        ),
        // Other makers of documents, and other kinds of element.
        (
            "d = document.implementation.createHTMLDocument(''); \
             d.body.innerHTML = B('h'); fire(d.body.firstChild)",
            "[]",
        ),
        (
            "d = parse('<b xmlns=\"http://www.w3.org/1999/xhtml\" onclick=\"ran.push(1)\"/>', \
             'text/xml'); fire(d.documentElement)",
            "[]",
        ),
        (
            "e = first('<svg><g onclick=\"ran.push(1)\"/></svg>').firstChild; fire(e)",
            "[]",
        ),
        // Set there by a script, as text; and as a function, which runs.
        (
            "e = first('<b>x</b>'); e.setAttribute('onclick', 'ran.push(1)'); fire(e)",
            "[]",
        ),
        (
            "e = first(B('a')); e.onclick = () => ran.push('f'); \
             e.addEventListener('click', () => ran.push('l')); fire(e)",
            "[f,l]",
        ),
        // One of the page keeps the function made there.
        (
            "e = document.createElement('div'); e.innerHTML = B('live'); e = e.firstChild; \
             e.onclick; templ('').append(e); fire(e)",
            "[live]",
        ),
    ]);
}

#[test]
fn what_is_made_of_a_node_is_its_documents() {
    // Each made of `p`, a paragraph of `B('a')` and a letter, whose
    // document it is then in, but where the page's own takes it.
    let cases = [
        ("range(p).cloneContents()", "same"),
        ("range(p).extractContents()", "same"),
        ("cut(p).cloneContents()", "same"),
        ("cut(p).extractContents()", "same"),
        ("range(p).createContextualFragment(B('a'))", "same"),
        ("p.cloneNode(true)", "same"),
        (
            "(e = p.firstChild, (() => { try { e.append('y', e); } catch { t = e.parentNode; } })(), \
          { ownerDocument: e.ownerDocument, firstChild: e })",
            "same",
        ),
        ("(p.remove(), p)", "same"),
        ("(p.innerHTML = B('a'), p)", "same"),
        (
            "(p.innerHTML = '', p.insertAdjacentHTML('beforeend', B('a')), p)",
            "same",
        ),
        ("(p.firstChild.outerHTML = B('a'), p)", "same"),
        (
            "(e = of.createElement('i'), range(p).surroundContents(e), e)",
            "same",
        ),
        (
            "(e = of.createDocumentFragment(), e.append(p.firstChild, 'y'), e)",
            "same",
        ),
        (
            "(e = of.createElement('div'), e.attachShadow({ mode: 'open' }).append(p.firstChild), \
          e.shadowRoot)",
            "same",
        ),
        (
            "(p.innerHTML = '<template>' + B('a') + '</template>', p.firstChild.cloneNode(true).content)",
            "another",
        ),
        (
            "(e = document.createDocumentFragment(), e.append(p.firstChild, 'y'), e)",
            "the page",
        ),
    ];
    let help = "const range = (n) => { const r = n.ownerDocument.createRange(); \
          r.selectNodeContents(n); return r; }; \
        const cut = (n) => { const r = range(n); r.setStart(n.firstChild.firstChild, 0); \
          r.setEnd(n, 2); return r; }; let of; \
        const where = (n) => n.ownerDocument === document ? 'the page' \
          : n.ownerDocument === of ? 'same' : 'another';";
    let mut script = String::from(help);
    let mut want = Vec::new();
    let makers = [
        (
            "parsed",
            "parse('<p>' + B('a') + 'x</p>').querySelector('p')",
        ),
        ("template", "templ('<p>' + B('a') + 'x</p>').firstChild"),
    ];
    for (kind, paragraph) in makers {
        for (made, whose) in cases {
            // A template's contents' templates share its document.
            let whose = if (kind, whose) == ("template", "another") {
                "same"
            } else {
                whose
            };
            script.push_str(&format!(
                "{{ const p = {paragraph}; of = p.ownerDocument; const m = {made}; \
                 console.log(`{kind}: ${{where(m)}} ${{fire(m.firstChild)}}`, {made:?}); }}"
            ));
            let runs = if whose == "the page" { "[a]" } else { "[]" };
            want.push(format!("{kind}: {whose} {runs} {made}"));
        }
    }
    let (said, asked) = page("", &script);
    assert_eq!(said, want);
    assert_eq!(asked, [""; 0]);
}

#[test]
fn a_body_without_a_window_leaves_the_pages_handlers() {
    let body = "'<body onresize=\"ran.push(1)\" onclick=\"ran.push(2)\">'";
    let case = |script: &str| script.replace("BODY", body);
    let cases = [
        (
            case(
                "d = parse(BODY).body; kind(d.onresize), kind(window.onresize), fire(window, 'resize')",
            ),
            "null null []",
        ),
        (
            case(
                "window.onresize = () => ran.push('mine'); d = parse(BODY).body; \
                  d.onresize = () => ran.push('there'); d.removeAttribute('onresize'); \
                  kind(d.onresize), fire(window, 'resize')",
            ),
            "null [mine]",
        ),
        (
            case(
                "d = document.implementation.createHTMLDocument('').body; \
                  d.setAttribute('onresize', 'ran.push(3)'); fire(window, 'resize')",
            ),
            "[]",
        ),
        (
            case("d = document.importNode(parse(BODY).body, true); fire(window, 'resize')"),
            "[1]",
        ),
        // The page's own still set them.
        (
            case(
                "document.body.setAttribute('onresize', 'ran.push(4)'); \
                  kind(document.body.onresize), fire(window, 'resize')",
            ),
            "function [4]",
        ),
    ];
    let cases: Vec<(&str, &str)> = cases.iter().map(|(s, says)| (s.as_str(), *says)).collect();
    hold(&cases);
}

const MEDIA: &str = "<img src=NAME.png onerror=\"ran.push(1)\"><video poster=NAME-poster.png \
    src=NAME.mp4></video><audio src=NAME.mp3 onerror=\"ran.push(2)\"></audio>\
    <audio><source src=NAME.ogg></audio><img srcset=\"NAME-2x.png 2x, NAME-1x.png 1x\">";

#[test]
fn nothing_a_document_without_a_window_names_is_fetched() {
    // In the page's own markup, which is read ahead as well.
    let markup = format!("<template>{}</template>", MEDIA.replace("NAME", "markup"));
    let (said, asked) = page(
        &markup,
        &"const M = 'MEDIA'; const make = (n) => M.replaceAll('NAME', n); const kept = []; \
         kept.push(parse(make('parsed'))); \
         d = document.implementation.createHTMLDocument(''); d.body.innerHTML = make('made'); \
         kept.push(d, templ(make('templ')), templ(make('copied')).cloneNode(true)); \
         e = kept[0].createElement('img'); e.src = 'created.png'; kept.push(e); \
         await new Promise((r) => setTimeout(r, 200)); \
         const i = kept[0].images[0]; \
         console.log(ran.join(), i.complete, i.naturalWidth, i.currentSrc === '');"
            .replace("MEDIA", MEDIA),
    );
    assert_eq!(asked, [""; 0]);
    assert_eq!(said, [" true 0 true"]);
}

#[test]
fn an_image_moved_to_the_page_is_fetched_there() {
    let (said, asked) = page(
        "",
        "d = parse('<img src=moved.png><img src=left.png>'); e = d.images[0]; \
         await new Promise((r) => { e.onload = e.onerror = r; put(e); \
           setTimeout(() => { console.log('not told'); r(); }, 20000); }); \
         t = document.importNode(templ('<img src=copied.png>'), true).firstChild; \
         await new Promise((r) => { t.onload = t.onerror = r; \
           setTimeout(() => { console.log('not told'); r(); }, 20000); });",
    );
    assert_eq!(said, [""; 0]);
    assert_eq!(asked, ["/moved.png", "/copied.png"]);
}
