//! Typing in what a page lets the user edit (typing.rs), by keys as the
//! user presses them: what each does, the events in their order with
//! their target ranges, and the caret.

use super::script_tests::scripted;
use crate::testing::*;
use crate::{Key, KeyOutcome, Modifiers};

/// Logs what an edit fires, with the range it is about to change.
const LOGGER: &str = "<script>\
    var box = document.getElementById('box');\
    function place(n, o) { var path = []; \
      while (n !== box) { path.unshift([].indexOf.call(n.parentNode.childNodes, n)); n = n.parentNode; } \
      return path.join('.') + ',' + o; }\
    ['keydown', 'keypress', 'beforeinput', 'input'].forEach(function (t) {\
      box.addEventListener(t, function (e) {\
        var r = e.getTargetRanges ? e.getTargetRanges() : [];\
        console.log([t, e.inputType || e.key, e.data === undefined ? '' : e.data, \
          r.map(function (r) { return place(r.startContainer, r.startOffset) + '-' + \
            place(r.endContainer, r.endOffset); }).join()].join(' ').trim()); }); });\
    function state() { var s = getSelection(); \
      console.log(box.innerHTML + ' @ ' + place(s.anchorNode, s.anchorOffset) + \
        (s.isCollapsed ? '' : ' to ' + place(s.focusNode, s.focusOffset))); }\
    </script>";

fn boxed(markup: &str) -> Tab {
    let page = format!("<div id=box contenteditable style='width: 300px'>{markup}</div>{LOGGER}");
    let (mut tab, _) = scripted(Box::leak(page.into_boxed_str()), true);
    tab.engine.frame(600, 300);
    run(&mut tab, "box.focus();");
    tab
}

fn run(tab: &mut Tab, source: &str) {
    tab.engine.run_classic(source);
}

fn lines(tab: &mut Tab) -> Vec<String> {
    tab.engine
        .take_console()
        .into_iter()
        .map(|entry| entry.text)
        .collect()
}

fn press(tab: &mut Tab, key: &str) -> KeyOutcome {
    let pressed = match key {
        "Enter" => Key::new("Enter", "Enter").with_text("\r"),
        key if key.chars().count() == 1 => Key::new(key, "").with_text(key),
        key => Key::new(key, key),
    };
    let outcome = tab.engine.key_down(&pressed);
    tab.engine.key_up(&pressed);
    outcome
}

/// What the box holds and where the selection is, after `keys`.
fn after(tab: &mut Tab, keys: &[&str]) -> String {
    for key in keys {
        press(tab, key);
    }
    lines(tab);
    run(tab, "state();");
    lines(tab).pop().expect("a state")
}

#[test]
fn a_character_typed_fires_its_events_and_goes_in() {
    let mut tab = boxed("");
    lines(&mut tab);
    assert_eq!(press(&mut tab, "a"), KeyOutcome::Taken);
    assert_eq!(
        lines(&mut tab),
        [
            "keydown a",
            "keypress a",
            "beforeinput insertText a ,0-,0",
            "input insertText a",
        ]
    );
    assert_eq!(after(&mut tab, &["b", " ", "c"]), "ab c @ 0,4");
}

#[test]
fn enter_backspace_and_delete_edit_the_paragraphs() {
    let mut tab = boxed("<p>one</p>");
    assert_eq!(
        after(&mut tab, &["End", "Enter"]),
        "<p>one</p><p><br></p> @ 1,0"
    );
    assert_eq!(after(&mut tab, &["x"]), "<p>one</p><p>x</p> @ 1.0,1");
    assert_eq!(
        after(&mut tab, &["Backspace", "Backspace"]),
        "<p>one</p> @ 0.0,3"
    );
    assert_eq!(after(&mut tab, &["Home", "Delete"]), "<p>ne</p> @ 0.0,0");
}

#[test]
fn an_edit_refused_changes_nothing_and_says_nothing_more() {
    let mut tab = boxed("<p>one</p>");
    run(
        &mut tab,
        "box.addEventListener('beforeinput', function (e) { e.preventDefault(); });",
    );
    lines(&mut tab);
    press(&mut tab, "Backspace");
    press(&mut tab, "Delete");
    assert_eq!(
        lines(&mut tab),
        [
            "keydown Backspace",
            "beforeinput deleteContentBackward  0.0,0-0.0,0",
            "keydown Delete",
            "beforeinput deleteContentForward  0.0,0-0.0,1",
        ]
    );
    assert_eq!(after(&mut tab, &["y"]), "<p>one</p> @ 0.0,0");
}

#[test]
fn an_edits_ranges_are_gone_once_it_is_told() {
    let mut tab = boxed("ab");
    run(
        &mut tab,
        "var kept; box.addEventListener('beforeinput', function (e) { kept = e; \
         console.log('then', e.getTargetRanges().length); });",
    );
    lines(&mut tab);
    press(&mut tab, "x");
    run(
        &mut tab,
        "console.log('later', kept.getTargetRanges().length);",
    );
    let said = lines(&mut tab);
    assert!(said.contains(&"then 1".to_owned()), "{said:?}");
    assert!(said.contains(&"later 0".to_owned()), "{said:?}");
}

#[test]
fn the_arrows_move_the_caret_and_shift_selects() {
    let mut tab = boxed("<p>one two</p><p>three</p>");
    assert_eq!(
        after(&mut tab, &["ArrowRight"]),
        "<p>one two</p><p>three</p> @ 0.0,1"
    );
    tab.engine.set_modifiers(Modifiers {
        shift: true,
        ..Modifiers::default()
    });
    assert_eq!(
        after(&mut tab, &["ArrowRight", "ArrowRight"]),
        "<p>one two</p><p>three</p> @ 0.0,1 to 0.0,3"
    );
    tab.engine.set_modifiers(Modifiers::default());
    // Left goes to the selection's start, and a character over it.
    assert_eq!(
        after(&mut tab, &["ArrowLeft"]),
        "<p>one two</p><p>three</p> @ 0.0,1"
    );
    assert_eq!(
        after(&mut tab, &["ArrowDown", "End"]),
        "<p>one two</p><p>three</p> @ 1.0,5"
    );
    // The page does not take the keys the box has a use for.
    assert_eq!(press(&mut tab, " "), KeyOutcome::Taken);
}

#[test]
fn a_page_that_empties_its_box_on_enter_goes_on() {
    let mut tab = boxed("");
    run(
        &mut tab,
        "box.addEventListener('keydown', function (e) { \
         if (e.key === 'Enter' && !e.shiftKey) { e.preventDefault(); box.innerHTML = ''; } });",
    );
    assert_eq!(after(&mut tab, &["h", "i", "Enter"]), " @ ,0");
    assert_eq!(after(&mut tab, &["o", "k"]), "ok @ 0,2");
}

#[test]
fn the_caret_is_drawn_where_the_next_character_goes() {
    let mut tab = boxed("<p>ab</p><p><br></p>");
    let caret = |tab: &mut Tab| {
        tab.engine.frame(600, 300);
        tab.engine.caret_area().expect("a caret")
    };
    let (start, top, _, height) = caret(&mut tab);
    assert!(height > 5.0, "{height}");
    after(&mut tab, &["ArrowRight"]);
    let (next, same, _, _) = caret(&mut tab);
    assert!(next > start && same == top, "{next} {same}");
    // On the empty line, at its start, below.
    after(&mut tab, &["ArrowDown"]);
    let (left, below, _, _) = caret(&mut tab);
    assert!((left - start).abs() < 1.0 && below > top, "{left} {below}");
}

#[test]
fn the_box_scrolls_to_its_caret() {
    let mut tab = boxed("");
    run(
        &mut tab,
        "box.style.height = '60px'; box.style.overflow = 'auto';",
    );
    for _ in 0..12 {
        press(&mut tab, "a");
        press(&mut tab, "Enter");
    }
    tab.engine.frame(600, 300);
    let host = by_id(&tab.engine, "box");
    assert!(tab.engine.element_scroll(host) > 60.0);
    let (_, y, _, h) = tab.engine.caret_area().expect("a caret");
    run(
        &mut tab,
        "console.log(box.getBoundingClientRect().top, box.getBoundingClientRect().bottom);",
    );
    let said = lines(&mut tab).pop().expect("the box");
    let edges: Vec<f32> = said
        .split(' ')
        .map(|n| n.parse().expect("a number"))
        .collect();
    assert!(
        y >= edges[0] && y + h <= edges[1] + 1.0,
        "{y} {h} in {said}"
    );
}

#[test]
fn typing_in_a_box_held_at_the_windows_edge_scrolls_nothing() {
    // A message box under a long conversation: laid out at its end, drawn
    // at the bottom of the window. The reference browser scrolls neither
    // for the focus nor for what is typed (December 2026).
    let (mut tab, _) = scripted(
        "<style>body { margin: 0 }</style><div style='height: 3000px'></div>\
         <div id=box contenteditable style='position: sticky; bottom: 0; height: 40px'></div>",
        true,
    );
    tab.engine.frame(600, 300);
    run(
        &mut tab,
        "scrollTo(0, 1000); document.getElementById('box').focus();",
    );
    tab.engine.frame(600, 300);
    assert_eq!(tab.engine.scroll_y(), 1000.0);
    press(&mut tab, "a");
    tab.engine.frame(600, 300);
    assert_eq!(tab.engine.scroll_y(), 1000.0);
    lines(&mut tab);
    run(
        &mut tab,
        "console.log(document.getElementById('box').textContent, \
         document.getElementById('box').getBoundingClientRect().top);",
    );
    assert_eq!(lines(&mut tab), ["a 260"]);
}

#[test]
fn all_is_selected_of_what_is_edited_alone() {
    let mut tab = boxed("<p>one</p><p>two</p>");
    run(
        &mut tab,
        "document.body.append('text around it');\
         document.onselectionchange = function () { console.log('changed'); };",
    );
    tab.engine.frame(600, 300);
    tab.engine.set_modifiers(Modifiers {
        ctrl: cfg!(not(target_os = "macos")),
        meta: cfg!(target_os = "macos"),
        ..Modifiers::default()
    });
    let all = after(&mut tab, &["a"]);
    assert_eq!(all, "<p>one</p><p>two</p> @ 0.0,0 to 1.0,3");
    tab.engine.set_modifiers(Modifiers::default());
    assert_eq!(after(&mut tab, &["x"]), "<p>x</p> @ 0.0,1");
    tab.engine.run_tasks();
    lines(&mut tab);
    // The caret moves with the text taken from under it: that is told.
    press(&mut tab, "Backspace");
    tab.engine.run_tasks();
    let told = lines(&mut tab);
    assert!(told.iter().any(|line| line == "changed"), "{told:?}");
}

#[test]
fn what_is_typed_goes_where_the_caret_is_shown() {
    // The caret put by a script, and what a key makes of it with the
    // range it told of: all as the reference browser was measured.
    let rows = [
        ("<p><br></p>", "box, 0", "x", "<p>x</p> @ 0.0,1", "0,0-0,0"),
        (
            "<p>one <b>bold</b></p>",
            "box.firstChild.lastChild.firstChild, 0",
            "x",
            "<p>one x<b>bold</b></p> @ 0.0,5",
            "0.0,4-0.0,4",
        ),
        (
            "<p>one<br>two</p>",
            "box.firstChild.lastChild, 0",
            "Backspace",
            "<p>onetwo</p> @ 0.0,3",
            "0,1-0,2",
        ),
        (
            "<p>one <b>b</b> end</p>",
            "box.firstChild.childNodes[1].firstChild, 1",
            "Backspace",
            "",
            "0.1.0,0-0.1.0,1",
        ),
        (
            "<p>one <span contenteditable=false>x</span> end</p>",
            "box.firstChild.lastChild, 0",
            "Backspace",
            "",
            "0.0,4-0.2,0",
        ),
    ];
    for (markup, at, key, becomes, range) in rows {
        let mut tab = boxed(markup);
        run(&mut tab, &format!("getSelection().collapse({at});"));
        lines(&mut tab);
        press(&mut tab, key);
        let said = lines(&mut tab);
        let told = said.iter().find(|line| line.starts_with("beforeinput"));
        assert!(told.is_some_and(|told| told.ends_with(range)), "{said:?}");
        if !becomes.is_empty() {
            assert_eq!(after(&mut tab, &[]), becomes, "{markup}");
        }
    }
    // The style deleted is typed on in.
    let mut tab = boxed("<p>one <b>b</b> end</p>");
    run(
        &mut tab,
        "getSelection().collapse(box.firstChild.childNodes[1].firstChild, 1);",
    );
    let typed = after(&mut tab, &["Backspace", "n"]);
    assert!(typed.starts_with("<p>one <b>n</b>"), "{typed}");
}

#[test]
fn a_box_of_plain_text_alone_keeps_its_white_space() {
    let mut tab = boxed("ab");
    run(
        &mut tab,
        "box.contentEditable = 'plaintext-only'; box.style.whiteSpace = 'nowrap';\
         console.log(getComputedStyle(box).whiteSpaceCollapse + ' ' + getComputedStyle(box).overflowWrap);\
         getSelection().collapse(box.firstChild, 1);",
    );
    assert_eq!(
        lines(&mut tab).pop().as_deref(),
        Some("preserve break-word")
    );
    press(&mut tab, "Enter");
    let said = lines(&mut tab);
    assert!(
        said.iter()
            .any(|line| line == "beforeinput insertLineBreak"),
        "{said:?}"
    );
    assert_eq!(after(&mut tab, &["c"]), "a\ncb @ 2,1");
}

#[test]
fn a_page_may_refuse_a_selection_begun_by_a_key() {
    let mut tab = boxed("one two");
    run(
        &mut tab,
        "box.onselectstart = function (e) { console.log('selectstart'); if (window.no) e.preventDefault(); };",
    );
    tab.engine.set_modifiers(Modifiers {
        shift: true,
        ..Modifiers::default()
    });
    run(&mut tab, "no = true;");
    assert_eq!(after(&mut tab, &["ArrowRight"]), "one two @ 0,0");
    run(&mut tab, "no = false;");
    press(&mut tab, "ArrowRight");
    press(&mut tab, "ArrowRight");
    // Once, not again as it grows.
    let said = lines(&mut tab);
    assert_eq!(said.iter().filter(|line| *line == "selectstart").count(), 1);
    assert_eq!(after(&mut tab, &[]), "one two @ 0,0 to 0,2");
}

#[test]
fn a_piece_that_may_not_be_edited_is_passed_as_one() {
    let name = "<span contenteditable=false>@name</span>";
    let unselected = "<span contenteditable=false style='user-select: none'>@name</span>";
    // The places as the reference browser was measured to go by them, to
    // the right and back.
    for (markup, places) in [
        (format!("a{name}b"), &["0,0", "0,1", "2,0", "2,1"][..]),
        (format!("a{unselected}b"), &["0,0", "0,1", "2,0", "2,1"]),
        (format!("a {name}"), &["0,0", "0,1", "0,2", ",2"]),
        (
            format!("a{name}<b>c</b>"),
            &["0,0", "0,1", "2.0,0", "2.0,1"],
        ),
        // An image is passed as one too, and the caret stays beside it.
        ("a<img alt=''>b".to_owned(), &["0,0", "0,1", ",2", "2,1"]),
        (format!("{name} b"), &[",0", "1,0", "1,1", "1,2"]),
        (
            "<p>a</p><div contenteditable=false>not this</div><p>b</p>".to_owned(),
            &["0.0,0", "0.0,1", "2.0,0", "2.0,1"],
        ),
        (
            "<p>a</p><p><span contenteditable=false>x y</span><br></p>".to_owned(),
            &["0.0,0", "0.0,1", "1,0", "1,1"],
        ),
    ] {
        let mut tab = boxed(&markup);
        let at = |tab: &mut Tab, key: &str| {
            let keys = [key];
            let state = after(tab, if key.is_empty() { &[] } else { &keys });
            state.rsplit(" @ ").next().expect("a place").to_owned()
        };
        assert_eq!(at(&mut tab, ""), places[0], "{markup}");
        for place in &places[1..] {
            assert_eq!(&at(&mut tab, "ArrowRight"), place, "{markup}, right");
        }
        for place in places.iter().rev().skip(1) {
            assert_eq!(&at(&mut tab, "ArrowLeft"), place, "{markup}, left");
        }
    }
    // The caret is drawn before it and behind it.
    let mut tab = boxed(&format!("a{unselected}b"));
    let mut left = |keys: &[&str]| {
        after(&mut tab, keys);
        tab.engine.caret_area().expect("a caret").0
    };
    let (start, before, behind) = (left(&[]), left(&["ArrowRight"]), left(&["ArrowRight"]));
    let letter = before - start;
    assert!(letter > 0.0 && behind > before + 2.0 * letter, "{behind}");
}

/// `boxed`, whose clipboard events say what they carry, and are refused
/// while `no` says so.
fn clipped(markup: &str) -> Tab {
    let mut tab = boxed(markup);
    run(
        &mut tab,
        "var no = false, held; ['copy', 'cut', 'paste'].forEach(function (t) {\
           box.addEventListener(t, function (e) { held = e.clipboardData;\
             console.log([t, e.isTrusted, e instanceof ClipboardEvent, e.cancelable,\
               [].join.call(held.types, '+'), held.getData('text')].join(' '));\
             if (no) { e.preventDefault(); if (t !== 'paste') held.setData('text/plain', no); } }); });",
    );
    lines(&mut tab);
    tab
}

#[test]
fn a_paste_tells_the_page_and_puts_its_text_in() {
    let mut tab = clipped("<p>xy</p>");
    run(
        &mut tab,
        "getSelection().collapse(box.firstChild.firstChild, 1);\
         box.addEventListener('beforeinput', function (e) {\
           console.log(e.data + ' ' + e.dataTransfer.getData('text/plain')); });",
    );
    assert!(tab.engine.paste("one"));
    assert_eq!(
        lines(&mut tab),
        [
            "paste true true true text/plain one",
            "beforeinput insertFromPaste  0.0,1-0.0,1",
            "null one",
            "input insertFromPaste",
        ]
    );
    assert_eq!(after(&mut tab, &[]), "<p>xoney</p> @ 0.0,4");
    // Nobody reads it once its event is over.
    run(
        &mut tab,
        "console.log(held.types.length + held.getData('text'));",
    );
    assert_eq!(lines(&mut tab).pop().as_deref(), Some("0"));
    // A page that takes the paste on itself gets the text, and no more.
    run(&mut tab, "no = 'x';");
    assert!(tab.engine.paste("two"));
    assert_eq!(lines(&mut tab), ["paste true true true text/plain two"]);
    assert_eq!(after(&mut tab, &[]), "<p>xoney</p> @ 0.0,4");
}

#[test]
fn a_paste_of_several_lines_makes_paragraphs_like_the_one_it_is_in() {
    for (markup, text, made) in [
        ("<p>xy</p>", "a\nb", "<p>xa</p><p>by</p>"),
        ("<p>xy</p>", "a\r\n\r\nb", "<p>xa</p><p><br></p><p>by</p>"),
        (
            "<ul><li>xy</li></ul>",
            "a\nb",
            "<ul><li>xa</li><li>by</li></ul>",
        ),
        ("<h1>xy</h1>", "a\nb", "<h1>xa</h1><h1>by</h1>"),
        (
            "<p>xy</p>",
            "a\tb",
            "<p>xa<span style=\"white-space: pre\">\t</span>by</p>",
        ),
        ("<pre>xy</pre>", "a\n  b\t", "<pre>xa\n  b\ty</pre>"),
    ] {
        let mut tab = clipped(markup);
        run(
            &mut tab,
            "var t = box; while (t.firstChild) t = t.firstChild; getSelection().collapse(t, 1);",
        );
        assert!(tab.engine.paste(text));
        lines(&mut tab);
        run(&mut tab, "console.log(box.innerHTML);");
        assert_eq!(lines(&mut tab), [made], "{markup} with {text:?}");
    }
}

#[test]
fn a_copy_and_a_cut_ask_the_page_first() {
    let mut tab = clipped("<p>one two</p>");
    let choose = "var t = box.firstChild.firstChild; getSelection().setBaseAndExtent(t, 0, t, 3);";
    run(&mut tab, choose);
    assert_eq!(tab.engine.copy_asked(false).as_deref(), Some("one"));
    assert_eq!(lines(&mut tab), ["copy true true true  "]);
    // What the page writes goes in its place where it refuses.
    run(&mut tab, "no = 'its own';");
    assert_eq!(tab.engine.copy_asked(false).as_deref(), Some("its own"));
    // And a cut it refuses takes nothing out.
    assert_eq!(tab.engine.copy_asked(true).as_deref(), Some("its own"));
    assert_eq!(tab.engine.cut(), None);
    assert_eq!(after(&mut tab, &[]), "<p>one two</p> @ 0.0,0 to 0.0,3");
    run(&mut tab, "no = false;");
    lines(&mut tab);
    assert_eq!(tab.engine.copy_asked(true).as_deref(), Some("one"));
    assert_eq!(tab.engine.cut().as_deref(), Some("one"));
    assert_eq!(
        lines(&mut tab),
        [
            "cut true true true  ",
            "beforeinput deleteByCut  0.0,0-0.0,3",
            "input deleteByCut",
        ]
    );
    run(&mut tab, "console.log(box.textContent.trim());");
    assert_eq!(lines(&mut tab), ["two"]);
}

#[test]
fn a_page_may_refuse_the_key_of_a_paste_and_a_script_starts_none() {
    let mut tab = clipped("<p>xy</p>");
    run(
        &mut tab,
        "box.addEventListener('keydown', function (e) { if (e.ctrlKey || e.metaKey) e.preventDefault(); });",
    );
    let mac = cfg!(target_os = "macos");
    tab.engine.set_modifiers(Modifiers {
        ctrl: !mac,
        meta: mac,
        ..Modifiers::default()
    });
    assert_eq!(press(&mut tab, "v"), KeyOutcome::Taken);
    tab.engine.set_modifiers(Modifiers::default());
    lines(&mut tab);
    tab.engine.paste("one");
    assert_eq!(lines(&mut tab), [""; 0]);
    // The next one is not refused by it.
    assert!(tab.engine.paste("one"));
    assert_eq!(lines(&mut tab)[0], "paste true true true text/plain one");
    // A script's own event puts nothing in, and nothing on the clipboard.
    let before = after(&mut tab, &[]);
    run(
        &mut tab,
        "var d = new DataTransfer(); d.setData('text/plain', 'q');\
         box.dispatchEvent(new ClipboardEvent('paste', { clipboardData: d, bubbles: true, cancelable: true }));\
         console.log(typeof document.execCommand);",
    );
    assert_eq!(
        lines(&mut tab),
        ["paste false true true text/plain q", "undefined"]
    );
    assert_eq!(after(&mut tab, &[]), before);
}

#[test]
fn a_script_moves_the_selection_by_the_same_places() {
    let mut tab = boxed("<p>one two</p><p>a<b>b</b></p>");
    run(
        &mut tab,
        "box.insertAdjacentHTML('afterend', '<p>outside</p>');\
         function go(path, at, how, to, by) { var n = box; \
           path.split('.').forEach(function (i) { n = n.childNodes[i]; });\
           getSelection().collapse(n, at); getSelection().modify(how, to, by); state(); }",
    );
    // As the reference browser was measured to; the word in any case.
    for (step, stands) in [
        (
            "'0.0', 5, 'extend', 'forward', 'character'",
            "0.0,5 to 0.0,6",
        ),
        (
            "'0.0', 5, 'extend', 'backward', 'character'",
            "0.0,5 to 0.0,4",
        ),
        ("'0.0', 0, 'extend', 'forward', 'word'", "0.0,0 to 0.0,4"),
        ("'0.0', 7, 'extend', 'backward', 'word'", "0.0,7 to 0.0,4"),
        (
            "'0.0', 5, 'extend', 'backward', 'lineboundary'",
            "0.0,5 to 0.0,0",
        ),
        ("'0.0', 5, 'move', 'right', 'lineboundary'", "0.0,7"),
        (
            "'0.0', 5, 'extend', 'forward', 'paragraphboundary'",
            "0.0,5 to 0.0,7",
        ),
        ("'0.0', 5, 'MOVE', 'Forward', 'Character'", "0.0,6"),
        ("'0.0', 5, 'move', 'left', 'line'", "0.0,5"),
        ("'0.0', 5, 'move', 'forward', 'page'", "0.0,5"),
        ("'0.0', 0, 'extend', 'backward', 'character'", "0.0,0"),
        // A paragraph's end, and nothing past what is edited.
        ("'0.0', 7, 'extend', 'forward', 'character'", "0.0,7 to 1,0"),
        ("'0.0', 5, 'move', 'forward', 'documentboundary'", "1.1.0,1"),
        ("'1.1.0', 1, 'move', 'forward', 'character'", "1.1.0,1"),
    ] {
        run(&mut tab, &format!("go({step});"));
        let said = lines(&mut tab).pop().expect("a line");
        let (_, place) = said.rsplit_once(" @ ").expect("a place");
        assert_eq!(place, stands, "{step}");
    }
    // What is selected ends in a caret by a character that way.
    run(
        &mut tab,
        "var t = box.firstChild.firstChild; getSelection().setBaseAndExtent(t, 1, t, 4);\
         getSelection().modify('move', 'backward', 'character'); state();\
         getSelection().removeAllRanges(); getSelection().modify('move', 'forward', 'word');\
         console.log(getSelection().rangeCount + ' ' + Selection.prototype.modify.length);",
    );
    assert_eq!(
        lines(&mut tab),
        ["<p>one two</p><p>a<b>b</b></p> @ 0.0,1", "0 0"]
    );
}

#[test]
fn a_script_gets_nothing_of_the_clipboard_and_puts_text_alone_there() {
    let mut tab = clipped("<p>one</p>");
    run(
        &mut tab,
        "console.log(typeof navigator.clipboard);\
         box.dispatchEvent(new ClipboardEvent('paste', { bubbles: true, clipboardData: new DataTransfer() }));",
    );
    assert_eq!(lines(&mut tab), ["undefined", "paste false true false  "]);
    // What a refused copy has of another kind is not taken.
    run(
        &mut tab,
        "getSelection().selectAllChildren(box);\
         box.addEventListener('copy', function (e) { e.preventDefault();\
           e.clipboardData.setData('text/html', '<b>x</b>'); });",
    );
    assert_eq!(tab.engine.copy_asked(false), None);
}

#[test]
fn a_paste_in_a_frame_of_the_same_site_is_the_frames_alone() {
    let (mut tab, _) = scripted(
        "<body><iframe id=f srcdoc='<p id=t contenteditable>x</p>'></iframe><script>\
         addEventListener('paste', function () { console.log('the page'); });</script>",
        true,
    );
    tab.engine.frame(600, 300);
    run(
        &mut tab,
        "var d = document.getElementById('f').contentDocument, t = d.getElementById('t');\
         d.addEventListener('paste', function (e) { console.log('the frame ' + e.clipboardData.getData('text')); });\
         t.focus();",
    );
    // The page takes up its frame's focus in its next turn.
    tab.engine.run_tasks();
    assert_eq!(lines(&mut tab), [""; 0]);
    assert!(tab.engine.paste("y"));
    assert_eq!(lines(&mut tab), ["the frame y"]);
    run(&mut tab, "console.log(t.textContent.length);");
    assert_eq!(lines(&mut tab), ["2"]);
}

#[test]
fn what_is_deleted_is_freed_and_typing_goes_on_in_its_formatting() {
    let mut tab = boxed("<p>one <b class=k>x</b></p>");
    press(&mut tab, "End");
    press(&mut tab, "Backspace");
    // The sweeps free the element that typing goes on like.
    for _ in 0..3 {
        run(&mut tab, "1;");
    }
    assert_eq!(
        after(&mut tab, &["y"]),
        "<p>one <b class=\"k\">y</b></p> @ 0.1.0,1"
    );
    // The spaces around are the reference browser's.
    press(&mut tab, "Backspace");
    assert_eq!(
        after(&mut tab, &[" "]),
        "<p>one&nbsp;<b class=\"k\">&nbsp;</b></p> @ 0.1.0,1"
    );
    let mut tab = boxed("<p><b class=k>x</b> one</p>");
    press(&mut tab, "Delete");
    assert_eq!(
        after(&mut tab, &["y"]),
        "<p><b class=\"k\">y</b> one</p> @ 0.0.0,1"
    );
    // A thousand paragraphs put in and deleted are freed, whether
    // scripts run or not.
    let text = vec!["one two"; 100].join("\n");
    for scripting in [true, false] {
        let (mut tab, _) = scripted("<div contenteditable><p>x</p></div>", scripting);
        tab.engine.frame(600, 300);
        assert!(tab.engine.focus_next(false));
        let all = |tab: &mut Tab| {
            tab.engine.set_modifiers(Modifiers {
                ctrl: cfg!(not(target_os = "macos")),
                meta: cfg!(target_os = "macos"),
                ..Modifiers::default()
            });
            tab.engine.key_down(&Key::new("a", "KeyA"));
            tab.engine.set_modifiers(Modifiers::default());
            press(tab, "Delete");
            tab.engine.run_classic("1;");
        };
        all(&mut tab);
        let before = tab.engine.document().len();
        for _ in 0..10 {
            assert!(tab.engine.paste(&text));
            // The first line goes in the paragraph there is.
            assert!(tab.engine.document().len() >= before + 2 * 99);
            all(&mut tab);
        }
        tab.engine.shown.scripts.collect();
        tab.engine.run_classic("1;");
        let after = tab.engine.document().len();
        // Two nodes of each round are still held where scripts run: not
        // yet known by what, and not to become more.
        let held = if scripting { 2 * 10 } else { 0 };
        assert!(
            after <= before + held,
            "{before} nodes, then {after}, scripts {scripting}"
        );
    }
}

#[test]
fn an_edit_that_comes_to_a_limit_midway_is_told() {
    let mut tab = boxed("<p>one</p>");
    run(&mut tab, "getSelection().selectAllChildren(box);");
    let full = tab.engine.document().len();
    tab.engine.shown.document.limit_nodes(full);
    lines(&mut tab);
    press(&mut tab, "Delete");
    // The break that would hold the line open is one node too many.
    let said = lines(&mut tab);
    assert!(
        said.contains(&"input deleteContentForward".to_owned()),
        "{said:?}"
    );
    run(&mut tab, "state();");
    let state = lines(&mut tab).pop().expect("a state");
    assert!(!state.contains("one"), "{state}");
}

#[test]
fn a_key_in_a_text_area_of_one_long_line_is_soon_done() {
    // Every character's place found by a walk from the line's start is
    // the square of its length.
    let line = "word and more, ".repeat(16_000);
    let page = "<textarea id=box wrap=off style='width: 300px; height: 60px'></textarea>";
    let (mut tab, _) = scripted(page, true);
    let control = by_id(&tab.engine, "box");
    dom::forms::set_value(&mut tab.engine.shown.document, control, &line).expect("set");
    run(&mut tab, "document.getElementById('box').focus();");
    tab.engine.frame(600, 300);
    let began = std::time::Instant::now();
    for key in ["End", "x", "Home", "y", "ArrowRight", "Backspace"] {
        press(&mut tab, key);
        tab.engine.frame(600, 300);
    }
    let took = began.elapsed();
    let value = dom::forms::value(tab.engine.document(), control);
    assert_eq!(value.len(), line.len() + 1);
    assert!(took.as_secs() < 30, "{took:?}");
}

/// A page with a box to edit between two texts that may not be, and
/// `put`, which fills the box and selects from one place to another: an
/// `id` or the box, and the child numbers and the offset from there.
const BETWEEN: &str = "<!doctype html><style>p { margin: 0 }\
    .icon { display: inline-block; width: 16px; height: 16px; background: #c00 }\
    .glyph::before { content: '*' } .sized { display: block; height: 12px }</style>\
    <div id=before></div><div id=box contenteditable></div><div id=after></div><script>\
    function by(id) { return document.getElementById(id); }\
    function at(p) { var part = p.split(','), n = null; part[0].split('.').forEach(function (s) {\
      n = n ? n.childNodes[s] : by(s); }); return [n, +part[1]]; }\
    function put(inside, a, f) { by('before').innerHTML = '<p>first</p>';\
      by('after').innerHTML = '<p>last</p>'; by('box').innerHTML = inside; by('box').focus();\
      a = at(a); f = at(f); getSelection().setBaseAndExtent(a[0], a[1], f[0], f[1]); }\
    function told() { console.log(by('before').textContent + '|' + by('box').innerHTML + '|' + \
      by('after').textContent); }</script>";

/// What each of `rows` leaves: what is in the box, what is selected, the
/// keys pressed, and the box after them.
fn between(rows: &[(&str, &str, &str, &[&str], &str)]) {
    let (mut tab, _) = scripted(BETWEEN, true);
    tab.engine.frame(600, 300);
    let mut wrong = Vec::new();
    for (inside, anchor, focus, keys, expected) in rows {
        let quoted = inside.replace('"', "\\\"");
        run(
            &mut tab,
            &format!("put(\"{quoted}\", '{anchor}', '{focus}');"),
        );
        for key in *keys {
            press(&mut tab, key);
        }
        lines(&mut tab);
        run(&mut tab, "told();");
        let told = lines(&mut tab).pop().unwrap_or_default();
        if told != format!("first|{expected}|last") {
            wrong.push(format!(
                "{inside} from {anchor} to {focus}, {keys:?}:\n  {told}\n  not {expected}"
            ));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

#[test]
fn an_edit_changes_nothing_outside_its_host_or_in_what_may_not_be_edited() {
    // As the reference browser has it: the selection's anchor says what is
    // edited, and its other end stops at the host's edge, or before the
    // piece it is in.
    let two = "<p>one two</p><p>three</p>";
    let piece = "<p>one <span contenteditable=\"false\">fixed</span> two</p>";
    let block = "<p>one</p><div contenteditable=\"false\">fixed</div><p>two</p>";
    let (first, last) = ("before.0.0,3", "after.0.0,2");
    between(&[
        (two, first, "box.0.0,3", &["Backspace"], two),
        (two, first, "box.0.0,3", &["x"], two),
        (two, first, "box.0.0,3", &["Enter"], two),
        (two, last, "box.0.0,3", &["Backspace"], two),
        (two, last, "box.0.0,3", &["x"], two),
        (two, first, last, &["Backspace"], two),
        (two, first, last, &["x"], two),
        (two, first, "box,0", &["Backspace"], two),
        (
            two,
            "box.0.0,3",
            first,
            &["Backspace"],
            "<p>&nbsp;two</p><p>three</p>",
        ),
        (two, "box.0.0,3", first, &["x"], "<p>x two</p><p>three</p>"),
        (two, "box.0.0,3", last, &["Backspace"], "<p>one</p>"),
        (two, "box.0.0,3", last, &["x"], "<p>onex</p>"),
        (two, "box.0.0,3", last, &["Enter"], "<p>one</p><p><br></p>"),
        (piece, "box.0.1.0,2", "box.0.2,3", &["Backspace"], piece),
        (piece, "box.0.1.0,2", "box.0.2,3", &["x"], piece),
        (piece, "box.0.2,3", "box.0.1.0,2", &["Backspace"], piece),
        (piece, "box.0.2,3", "box.0.1.0,2", &["x"], piece),
        (piece, "box.0.1.0,1", "box.0.1.0,3", &["Backspace"], piece),
        (
            piece,
            "box.0.0,2",
            "box.0.1.0,3",
            &["Backspace"],
            "<p>on<span contenteditable=\"false\">fixed</span> two</p>",
        ),
        (
            piece,
            "box.0.0,2",
            "box.0.1.0,3",
            &["x"],
            "<p>onx<span contenteditable=\"false\">fixed</span> two</p>",
        ),
        (block, "box.1.0,2", "box.2.0,1", &["Backspace"], block),
        (
            block,
            "box.0.0,1",
            "box.1.0,2",
            &["Backspace"],
            "<p>o</p><div contenteditable=\"false\">fixed</div><p>two</p>",
        ),
        (
            block,
            "box.0.0,1",
            "box.2.0,1",
            &["Backspace"],
            "<p>owo</p>",
        ),
    ]);
}

#[test]
fn what_only_its_style_shows_is_not_deleted_with_the_letter_beside_it() {
    // The boxes after are the reference browser's: what has a box of a
    // size stays, and what is before the caret whatever it is.
    const ICON: &str = "<i class=\"icon\"></i>";
    const GLYPH: &str = "<i class=\"glyph\"></i>";
    let end = "<p>end</p>";
    let p = |inside: &str| format!("<p>{inside}</p>{end}");
    let rows: Vec<(String, &str, &[&str], String)> = vec![
        (
            p(&format!("a{ICON}")),
            "box.0.0,1",
            &["Backspace"],
            p(&format!("<br>{ICON}")),
        ),
        (
            p(&format!("a{ICON}")),
            "box.0.0,1",
            &["Backspace", "b"],
            p(&format!("b<br>{ICON}")),
        ),
        (
            p(&format!("{ICON}a")),
            "box.0.1,1",
            &["Backspace"],
            p(&format!("{ICON}<br>")),
        ),
        (
            p(&format!("{ICON}a")),
            "box.0.1,1",
            &["Backspace", "b"],
            p(&format!("{ICON}b")),
        ),
        (
            format!("a{ICON}"),
            "box.0,1",
            &["Backspace"],
            format!("<br>{ICON}"),
        ),
        (
            p(&format!("a{ICON}")),
            "box.0.0,1",
            &["Enter"],
            format!("<p>a</p><p><br>{ICON}</p>{end}"),
        ),
        (
            p(&format!("a{ICON}")),
            "box.0.0,1",
            &["Enter", "c"],
            format!("<p>a</p><p>c<br>{ICON}</p>{end}"),
        ),
        (
            p(&format!("{ICON}a")),
            "box.0.1,0",
            &["Enter"],
            format!("<p>{ICON}<br></p><p>a</p>{end}"),
        ),
        (
            p(&format!("{GLYPH}a")),
            "box.0.1,1",
            &["Backspace"],
            p(&format!("{GLYPH}<br>")),
        ),
        (
            p(&format!("{GLYPH}a")),
            "box.0.1,1",
            &["Backspace", "b"],
            p(&format!("{GLYPH}b")),
        ),
        (
            p(&format!("a{GLYPH}")),
            "box.0.0,1",
            &["Backspace"],
            p("<br>"),
        ),
        (
            p(&format!("a{GLYPH}")),
            "box.0.0,1",
            &["Enter"],
            format!("<p>a{GLYPH}</p><p><br></p>{end}"),
        ),
        (p("<b></b>a"), "box.0.1,1", &["Backspace"], p("<b></b><br>")),
        (
            p("a<i class=\"sized\"></i>"),
            "box.0.0,1",
            &["Backspace", "b"],
            p("b<br><i class=\"sized\"></i>"),
        ),
    ];
    let rows: Vec<(&str, &str, &str, &[&str], &str)> = rows
        .iter()
        .map(|(inside, at, keys, after)| (&**inside, *at, *at, *keys, &**after))
        .collect();
    between(&rows);
}
