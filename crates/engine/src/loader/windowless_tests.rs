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
    page_under("", markup, script)
}

/// [`page`] with `head` first, whose policy may ask for the nonce `n`.
fn page_under(head: &str, markup: &str, script: &str) -> (Vec<String>, Vec<String>) {
    let page = format!(
        "<!doctype html>{head}<body>{markup}<script nonce=n>{HELP} \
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

#[test]
fn every_way_to_a_document_without_a_window_is_one() {
    // Each gives the parent of a `b` with a handler, and may name `W.png`.
    let makers = [
        (
            "xml",
            "parse(X(M('xml')), 'application/xhtml+xml').documentElement",
        ),
        ("svg", "parse(X(M('svg')), 'image/svg+xml').documentElement"),
        (
            "created",
            "(d = document.implementation.createDocument(N, 'html', null), \
              d.documentElement.innerHTML = M('created'), d.documentElement)",
        ),
        (
            "constructed",
            "(d = new Document(), d.append(d.createElementNS(N, 'div')), \
              d.documentElement.innerHTML = M('constructed'), d.documentElement)",
        ),
        (
            "nested",
            "templ('<template>' + M('nested') + '</template>').firstChild.content",
        ),
        (
            "parsed template",
            "parse('<template>' + M('parsed template') + '</template>')\
              .querySelector('template').content",
        ),
        (
            "shadow",
            "(e = first('<div></div>').attachShadow({ mode: 'open' }), \
              e.innerHTML = M('shadow'), e)",
        ),
        (
            "declarative",
            "Document.parseHTMLUnsafe('<div><template shadowrootmode=open>' + \
              M('declarative') + '</template></div>').body.firstChild.shadowRoot",
        ),
        (
            "contextual",
            "(d = parse('<p>'), t = d.createRange(), t.selectNode(d.querySelector('p')), \
              t.createContextualFragment(M('contextual')))",
        ),
        (
            "response",
            "(await new Promise((r) => { const x = new XMLHttpRequest(); \
              x.open('GET', 'other.html'); x.responseType = 'document'; \
              x.onload = () => r(x.response); x.send(); })).body",
        ),
    ];
    let mut script = String::from(
        "const N = 'http://www.w3.org/1999/xhtml'; \
         const M = (n) => B(n) + `<img src='W.png?${n}'/>`; \
         const X = (m) => `<div xmlns='${N}'>${m}</div>`; \
         const look = (n, root) => { \
           const b = root.querySelector('b'), out = [kind(b.onclick), fire(b)]; \
           ran.length = 0; b.click(); out.push(ran.join()); \
           b.setAttribute('onclick', 'ran.push(1)'); out.push(kind(b.onclick), fire(b)); \
           out.push(fire(document.importNode(b, true))); \
           const c = b.cloneNode(true); fire(c); document.adoptNode(c); out.push(fire(c)); \
           put(b); out.push(fire(b)); b.remove(); \
           const f = document.createElement('b'); f.setAttribute('onclick', 'ran.push(2)'); \
           const g = f.cloneNode(); f.onclick; root.append(f, g); out.push(fire(f), fire(g)); \
           console.log(n + ': ' + out.join(' ')); };",
    );
    let mut want = Vec::new();
    for (name, maker) in makers {
        script.push_str(&format!("look({name:?}, {maker});"));
        want.push(format!("{name}: null []  null [] [1] [] [] [2] []"));
    }
    script.push_str("await new Promise((r) => setTimeout(r, 200));");
    let other = "<!doctype html><body><b onclick=\"ran.push('response')\">x</b>\
                 <img src=W.png><script>ran.push('script')</script>";
    let page = format!(
        "<!doctype html><body><script>{HELP} \
         const steps = async () => {{ {script} }}; \
         onload = () => steps().catch((x) => console.log('threw ' + x)) \
           .finally(() => console.log('done'));</script>"
    );
    let server = serve(move |path| match path {
        "/page.html" => Some(html(&page)),
        "/other.html" => Some(html(other)),
        _ => None,
    });
    let mut tab = Tab::new();
    tab.engine.set_scripting(true);
    tab.engine.navigate(server.url("/page.html"));
    let mut said = tab.run_until(|lines| lines.iter().any(|line| line == "done"));
    said.retain(|line| line != "done");
    assert_eq!(said, want);
    let asked = server.requests();
    let asked: Vec<&str> = asked
        .iter()
        .map(|request| request.target.as_str())
        .collect();
    assert!(asked.contains(&"/other.html"), "{asked:?}");
    assert!(
        !asked.iter().any(|path| path.contains("W.png")),
        "{asked:?}"
    );
}

/// Markup that would run or fetch something in a page, by itself or once
/// a script clicks, submits, plays or shows it.
const LIVELY: &str = "<svg onload=\"ran.push('svg')\"><image href=W1.png \
    onload=\"ran.push('image')\"/><use href=\"W2.svg#g\"/><animate attributeName=x to=1 \
    dur=0.01s onbegin=\"ran.push('begin')\" onend=\"ran.push('end')\"/><script>ran.push('in svg')\
    <\\/script></svg><div style=\"background: url(W3.png)\">x</div><style \
    onload=\"ran.push('style')\">@import 'W4.css'; div { border-image: url(W5.png) 1 }</style>\
    <link rel=stylesheet href=W6.css><link rel=preload as=image href=W7.png>\
    <img srcset=\"W8.png 1x\"><picture><source srcset=W9.png><img src=W10.png></picture>\
    <img loading=lazy src=W11.png><video autoplay src=W12.mp4 poster=W13.png \
    onloadstart=\"ran.push('video')\"></video><audio autoplay><source src=W14.mp3 \
    onerror=\"ran.push('source')\"></audio><iframe src=W15.html onload=\"ran.push('frame')\">\
    </iframe><iframe srcdoc=\"<script>parent.ran.push('srcdoc')<\\/script>\"></iframe>\
    <object data=W16.svg></object><embed src=W17.svg><input type=image src=W18.png>\
    <script src=W19.js><\\/script><script>ran.push('script')<\\/script>\
    <script type=module>ran.push('module')<\\/script><input id=i autofocus \
    onfocus=\"ran.push('focus')\"><details open ontoggle=\"ran.push('toggle')\"></details>\
    <dialog onclose=\"ran.push('close')\"></dialog><form onsubmit=\"ran.push('submit')\" \
    action=\"javascript:ran.push('action')\"><input required oninvalid=\"ran.push('invalid')\">\
    <button onclick=\"ran.push('button')\"></button></form><a \
    href=\"javascript:ran.push('link')\" onclick=\"ran.push('a')\">x</a><x-e a=1></x-e>";

#[test]
fn markup_without_a_window_does_nothing_even_when_told_to() {
    let (said, asked) = page(
        "",
        &"customElements.define('x-e', class extends HTMLElement { \
           static observedAttributes = ['a']; constructor() { super(); ran.push('made'); } \
           connectedCallback() { ran.push('connected'); } \
           attributeChangedCallback() { ran.push('changed'); } }); \
         const wait = () => new Promise((r) => setTimeout(r, 100)); \
         const L = `LIVELY`; const look = async (n, root) => { \
           const by = (s) => root.querySelector(s); await wait(); \
           const own = ran.splice(0).join(); \
           by('a').click(); by('button').click(); by('form').submit(); \
           by('form').requestSubmit(); by('form').checkValidity(); by('#i').focus(); \
           by('dialog').show(); by('dialog').close(); by('details').open = false; \
           by('video').play().catch(() => 0); by('audio').load(); by('img').src = 'W20.png'; \
           by('svg').dispatchEvent(new Event('load')); by('x-e').setAttribute('a', '2'); \
           e = root.ownerDocument.createElement('script'); e.textContent = \"ran.push('late')\"; \
           root.append(e, root.ownerDocument.createElement('x-e')); await wait(); \
           console.log(`${n}: [${own}] [${ran.splice(0).join()}]`); }; \
         await look('parsed', parse(L).body); \
         e = templ('<div></div>').firstChild; e.innerHTML = L; await look('template', e); \
         d = document.implementation.createHTMLDocument(''); d.body.innerHTML = L; \
         await look('created', d.body);"
            .replace("LIVELY", LIVELY),
    );
    assert_eq!(said, ["parsed: [] []", "template: [] []", "created: [] []"]);
    assert_eq!(asked, [""; 0]);
}

#[test]
fn a_refused_handler_stays_refused_where_it_is_moved() {
    // The page's policy lets no handler run that is written in markup.
    let policy = "<meta http-equiv=Content-Security-Policy content=\"script-src 'nonce-n'\">";
    let (mut said, _) = page_under(
        policy,
        "<b id=own onclick='ran.push(1)'>x</b>",
        "console.log(kind(own.onclick), fire(own)); \
         d = document.implementation.createHTMLDocument(''); \
         for (const make of [() => first(B(1)), () => templ(B(1)).firstChild, \
             () => { d.body.innerHTML = B(1); return d.body.firstChild; }, \
             () => first('<meta http-equiv=Content-Security-Policy ' + \
               'content=\"script-src \\'unsafe-inline\\'\"><b></b>' + B(1)).nextSibling]) { \
           const out = [fire(put(make())), fire(put(document.importNode(make(), true)))]; \
           e = make().cloneNode(true); document.adoptNode(e); out.push(fire(e)); \
           e = make(); e.setAttribute('onclick', 'ran.push(2)'); out.push(fire(put(e))); \
           console.log(out.join(' ')); } \
         put(document.importNode(parse('<script>ran.push(3)<\\/script>').head.firstChild, true)); \
         console.log(ran.length);",
    );
    // The console says each refusal, some twice.
    said.retain(|line| !line.starts_with("Content-Security-Policy refused"));
    assert_eq!(
        said,
        [
            "null []",
            "[] [] [] []",
            "[] [] [] []",
            "[] [] [] []",
            "[] [] [] []",
            "0"
        ]
    );
}

#[test]
fn noscript_without_a_window_is_an_element_like_any() {
    let help = "const S = '<noscript><b title=\"</noscript><i>x</i>\">y</b></noscript>'; \
        const show = (n) => n.querySelector('b') ? 'elements' \
          : n.querySelector('i') ? 'text' : 'none'; \
        const say = (n, v) => console.log(n + ': ' + (typeof v === 'string' ? v : show(v))); \
        const T = () => document.createElement('template'); \
        const range = (n) => { const r = n.ownerDocument.createRange(); \
          r.selectNodeContents(n); return r; }; \
        const P = (of) => { const n = of.createElement('noscript'); n.textContent = '<i>'; \
          const p = of.createElement('p'); p.append(n); return p; };";
    let steps = [
        ("d = parse(S); say('parsed', d)", "elements"),
        ("d.body.innerHTML = S; say('innerHTML', d.body)", "elements"),
        (
            "d.body.innerHTML = ''; d.body.insertAdjacentHTML('beforeend', S); \
              say('insertAdjacentHTML', d.body)",
            "elements",
        ),
        (
            "d.body.innerHTML = '<p></p>'; d.body.firstChild.outerHTML = S; \
              say('outerHTML', d.body)",
            "elements",
        ),
        (
            "say('contextual', range(d.body).createContextualFragment(S))",
            "elements",
        ),
        (
            "d.body.setHTMLUnsafe(S); say('setHTMLUnsafe', d.body)",
            "elements",
        ),
        ("say('template', templ(S))", "elements"),
        (
            "t = T(); t.setHTMLUnsafe(S); say('template, setHTMLUnsafe', t.content)",
            "elements",
        ),
        (
            "t = T(); t.insertAdjacentHTML('beforeend', S); say('child of a template', t)",
            "elements",
        ),
        (
            "say('template, contextual', range(T()).createContextualFragment(S))",
            "elements",
        ),
        (
            "e = templ('<p></p>').firstChild; e.innerHTML = S; say('in a template', e)",
            "elements",
        ),
        (
            "e = first('<div></div>').attachShadow({ mode: 'open' }); e.innerHTML = S; \
              say('in a shadow', e)",
            "elements",
        ),
        // Those of the page.
        (
            "e = document.createElement('div'); e.innerHTML = S; say('page', e)",
            "text",
        ),
        (
            "t = T(); t.append(e); e.innerHTML = S; say('page, in a template element', e)",
            "text",
        ),
        (
            "e = document.createElement('div').attachShadow({ mode: 'open' }); \
              e.innerHTML = S; say('page, in a shadow', e)",
            "text",
        ),
        (
            "say('page, contextual', range(document.body).createContextualFragment(S))",
            "text",
        ),
        // Written out.
        (
            "e = P(d); say('written', e.innerHTML + e.outerHTML + e.firstChild.innerHTML)",
            "<noscript>&lt;i&gt;</noscript><p><noscript>&lt;i&gt;</noscript></p>&lt;i&gt;",
        ),
        (
            "e = P(document); say('written, page', e.innerHTML + e.getHTML())",
            "<noscript><i></noscript><noscript><i></noscript>",
        ),
        (
            "t = T(); t.content.append(e); say('written, template', t.innerHTML)",
            "<p><noscript>&lt;i&gt;</noscript></p>",
        ),
        (
            "e = d.createElement('div').attachShadow({ mode: 'open' }); e.append(P(document)); \
              say('written, shadow', e.innerHTML)",
            "<p><noscript>&lt;i&gt;</noscript></p>",
        ),
    ];
    let mut script = String::from(help);
    let mut want = Vec::new();
    for (step, says) in steps {
        script.push_str(step);
        script.push_str("; ");
        let name = step
            .split("say('")
            .nth(1)
            .and_then(|s| s.split('\'').next());
        want.push(format!("{}: {says}", name.expect("a name")));
    }
    assert_eq!(page("", &script).0, want);
}
