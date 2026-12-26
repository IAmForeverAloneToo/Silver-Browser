//! What layout reads of the document besides its styles, changed by a
//! script: read in the run that changed it, and drawn in the frame after.

use super::*;

fn engine() -> Engine {
    let fonts = text::FontCollection::from_bytes(text::TEST_FONT.to_vec(), 0)
        .expect("the bundled font parses");
    let mut engine = Engine::with_fonts(fonts);
    engine.set_scripting(true);
    engine
}

/// A page, what a script does to its `a`, and what it does to put it back.
const CHANGES: &[(&str, &str, &str)] = &[
    // Under boxes nothing else changes: the layout cache alone could keep
    // the svg as it was, and what stands around it.
    (
        "<div><p>x</p><div><svg id=a viewBox='0 0 2 1' style='width: 100px'></svg>\
         <p>y</p></div><p>z</p></div><p>end</p>",
        "a.setAttribute('viewBox', '0 0 1 1')",
        "a.removeAttribute('viewBox')",
    ),
    (
        "<svg id=a viewBox='0 0 2 1' style='width: 100px'></svg>",
        "a.setAttribute('viewBox', '0 0 1 1')",
        "a.setAttribute('viewBox', '0 0 2 1')",
    ),
    (
        "<svg id=a style='width: 100px'></svg>",
        "a.setAttribute('viewBox', '0 0 4 1')",
        "a.removeAttribute('viewBox')",
    ),
    (
        "<svg id=a style='width: 100px' viewBox='0 0 4 1'></svg>",
        "a.setAttribute('height', '30')",
        "a.removeAttribute('height')",
    ),
    (
        "<video id=a></video>",
        "a.controls = true",
        "a.controls = false",
    ),
    (
        "<audio id=a style='display: block'></audio>",
        "a.controls = true",
        "a.controls = false",
    ),
    (
        "<img id=a alt=one>",
        "a.alt = 'a longer one'",
        "a.alt = 'one'",
    ),
    (
        "<img id=a alt=one>",
        "a.removeAttribute('alt')",
        "a.alt = 'one'",
    ),
    ("<canvas id=a></canvas>", "a.width = 40", "a.width = 300"),
    ("<input id=a>", "a.size = 4", "a.size = 20"),
    ("<input id=a>", "a.type = 'checkbox'", "a.type = 'text'"),
    ("<input id=a>", "a.type = 'color'", "a.type = 'range'"),
    (
        "<input id=a>",
        "a.placeholder = 'words'",
        "a.placeholder = ''",
    ),
    ("<input id=a type=range>", "a.max = 50", "a.max = 100"),
    (
        "<input id=a type=range>",
        "a.min = 60",
        "a.step = 7; a.min = 0",
    ),
    (
        "<textarea id=a></textarea>",
        "a.rows = 5; a.cols = 9",
        "a.rows = 2",
    ),
    (
        "<textarea id=a>a b c d</textarea>",
        "a.wrap = 'off'",
        "a.wrap = 'soft'",
    ),
    (
        "<select id=a><option>x<option>y</select>",
        "a.multiple = true",
        "a.multiple = false",
    ),
    (
        "<select id=a><option>x<option>y</select>",
        "a.size = 2",
        "a.size = 0",
    ),
    (
        "<select><option id=a>x</select>",
        "a.label = 'a longer one'",
        "a.removeAttribute('label')",
    ),
    (
        "<select><optgroup id=a label=x><option>y</select>",
        "a.label = 'a longer one'",
        "a.label = 'x'",
    ),
    (
        "<select size=3><optgroup id=a label=x><option>y</select>",
        "a.label = 'a much longer one'",
        "a.label = 'x'",
    ),
    (
        "<fieldset id=a><input type=checkbox></fieldset>",
        "a.disabled = true",
        "a.disabled = false",
    ),
    (
        "<table><td id=a>x<td>y<tr><td>x<td>y</table>",
        "a.colSpan = 2",
        "a.rowSpan = 2",
    ),
    (
        "<table><col id=a width=30><td>x<td>y</table>",
        "a.span = 2",
        "a.span = 1",
    ),
    (
        "<table id=a><td>x<td>y</table>",
        "a.border = 3",
        "a.border = 0",
    ),
    (
        "<table id=a><td>x<td>y</table>",
        "a.cellPadding = 9",
        "a.cellPadding = 0",
    ),
    (
        "<table id=a><td>x<td>y</table>",
        "a.cellSpacing = 9",
        "a.cellSpacing = 0",
    ),
    (
        "<ol id=a style='list-style-position: inside'><li>x<li>y</ol>",
        "a.start = 1000",
        "a.start = 1",
    ),
    (
        "<ol id=a style='list-style-position: inside'><li>x<li>y</ol>",
        "a.reversed = true",
        "a.reversed = false",
    ),
    (
        "<ol style='list-style-position: inside'><li id=a>x<li>y</ol>",
        "a.value = 1000",
        "a.removeAttribute('value')",
    ),
    (
        "<ol id=a style='list-style-position: inside'><li>x<li>y</ol>",
        "a.type = 'i'",
        "a.type = 'A'",
    ),
    (
        "<details id=a><summary>x</summary>y</details>",
        "a.open = true",
        "a.open = false",
    ),
    ("<dialog id=a>x</dialog>", "a.show()", "a.close()"),
    ("<dialog id=a>x</dialog>", "a.showModal()", "a.close()"),
    (
        "<div id=a popover>x</div>",
        "a.showPopover()",
        "a.hidePopover()",
    ),
    ("<div id=a>x (y)</div>", "a.dir = 'rtl'", "a.dir = 'auto'"),
    (
        "<bdi id=a dir=auto>x (y)</bdi>",
        "a.firstChild.data = '\\u05d0 (y)'",
        "a.dir = 'ltr'",
    ),
    ("<q id=a>x</q>", "a.lang = 'fr'", "a.lang = 'de'"),
    (
        "<div id=a hidden>x</div>",
        "a.hidden = false",
        "a.hidden = true",
    ),
    (
        "<div id=a>x</div>",
        "a.setAttribute('align', 'right')",
        "a.removeAttribute('align')",
    ),
    ("<hr id=a>", "a.size = 9", "a.width = 40"),
    (
        "<iframe id=a></iframe>",
        "a.width = 40; a.frameBorder = 0",
        "a.height = 20",
    ),
    (
        "<div><slot id=a name=x>y</slot></div>",
        "a.name = 'z'",
        "a.name = 'x'",
    ),
    (
        "<p id=a title=x></p><style>#a::before { content: attr(title) }</style>",
        "a.title = 'xyz'",
        "a.title = ''",
    ),
    ("<br id=a>x", "a.clear = 'all'", "a.clear = ''"),
    (
        "<pre id=a>x y</pre>",
        "a.setAttribute('wrap', '')",
        "a.removeAttribute('wrap')",
    ),
    // On a styled first line, and in a first letter, a style inherits from
    // another than its element's own does: one may change alone.
    (
        "<style>p { color: red } p::first-line { color: blue }
         b { color: red } .i { color: inherit }</style><p>x <b id=a>y</b></p>",
        "a.className = 'i'",
        "a.className = ''",
    ),
    (
        "<style>p { font-size: 20px } p::first-line { font-size: 10px }
         b { font-size: 20px } .i { font-size: inherit }</style><p>x <b id=a>y</b></p><p>z</p>",
        "a.className = 'i'",
        "a.className = ''",
    ),
    (
        "<style>p { color: red } p::first-line { color: blue }
         b { color: red } .i b { color: inherit }</style><div id=a><p>x <b>y</b></p></div>",
        "a.className = 'i'",
        "a.className = ''",
    ),
    (
        "<style>p { color: red } p::first-line { color: blue }
         b { color: blue } .i { color: inherit }</style><p>x <b id=a>y</b></p>",
        "a.className = 'i'",
        "a.className = ''",
    ),
    (
        "<style>p { font-size: 20px } p::first-line { font-size: 10px }
         p.i::first-line { font-size: 20px }</style><p id=a>x <b>y</b></p><p>z</p>",
        "a.className = 'i'",
        "a.className = ''",
    ),
    (
        "<style>p { font-size: 20px } b { font-size: 10px }
         p::first-letter { font-size: 20px } p.i::first-letter { font-size: inherit }</style>
         <p id=a><b>yy</b></p><p>z</p>",
        "a.className = 'i'",
        "a.className = ''",
    ),
    (
        "<font id=a>x</font>",
        "a.size = 7; a.face = 'Other'",
        "a.size = 3",
    ),
];

/// The boxes a script reads, of `a` and of the page.
const READ: &str = "{ const at = e => { const r = e.getBoundingClientRect(); \
     return [r.x, r.y, r.width, r.height].join() }; \
     console.log(at(a), at(document.body), document.body.scrollWidth) }";

fn read(engine: &mut Engine, script: &str) -> String {
    differential::run_script(engine, script);
    let said = engine.take_console().into_iter().map(|entry| entry.text);
    said.collect::<Vec<_>>().join("|")
}

#[test]
fn what_layout_reads_is_read_and_drawn_as_it_is_set() {
    let mut wrong = Vec::new();
    for (page, set, back) in CHANGES {
        let mut engine = engine();
        engine.load_document(&format!("<!doctype html><body>{page}"));
        engine.frame(200, 100);
        for change in [set, back] {
            let within = read(&mut engine, &format!("{change}; {READ}"));
            // The frame drawn after, against a page of its own; the snapshot
            // that one is made from holds no top layer.
            if !change.contains("show") {
                let mut fresh = self::engine();
                let same = differential::compare_with_fresh(&mut engine, &mut fresh, 200, 100);
                if let Err(difference) = same {
                    wrong.push(format!("{page}, {change}, drawn: {difference:.300}"));
                }
            }
            // And against a frame that keeps nothing.
            let drawn = engine.frame(200, 100);
            engine.shown.layout = None;
            engine.shown.layout_cache.clear();
            engine.shown.set_recascade();
            engine.backend.forget_frame();
            if drawn != engine.frame(200, 100) {
                wrong.push(format!("{page}, {change}: drawn as before"));
            }
            let after = read(&mut engine, READ);
            if within != after {
                wrong.push(format!("{page}, {change}, read: {within}, then {after}"));
            }
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}
