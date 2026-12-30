//! Typing in what a page lets the user edit (typing.rs), by keys as the
//! user presses them: what each does, the events in their order with
//! their target ranges, and the caret.

use super::script_tests::scripted;
use crate::testing::*;
use crate::{Button, Key, KeyOutcome, Modifiers};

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
        assert!(
            after <= before,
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

#[test]
fn a_press_in_a_box_of_many_empty_lines_is_soon_done() {
    // Every line found by a walk over those before it is the square of
    // how many there are.
    let page = "<style>body { margin: 0 }</style><div id=box contenteditable></div><script>\
        document.getElementById('box').innerHTML = '<br>'.repeat(30000)</script>";
    let (mut tab, _) = scripted(page, true);
    tab.engine.frame(600, 300);
    let began = std::time::Instant::now();
    tab.engine.pointer_down(100.0, 5.0, Button::Primary, 1);
    for y in [100.0, 200.0, 290.0] {
        tab.engine.pointer_move(100.0, y);
    }
    tab.engine.pointer_up(100.0, 290.0, Button::Primary, 1);
    let took = began.elapsed();
    let (anchor, focus) = tab.engine.document().selection().expect("a selection");
    assert_eq!(anchor.offset, 0);
    assert!(focus.offset > 5, "{focus:?}");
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

/// A click in a box that may be edited: the place a page is told of there
/// (`caretPositionFromPoint`), where the caret goes, what "hi" typed then
/// makes of the box, and the first letter's events. All as the reference
/// browser was measured, 2026-12-30.
type Clicked = (
    &'static str,
    &'static str,
    (&'static str, f32, f32),
    &'static str,
    &'static str,
    &'static str,
    &'static str,
);
#[rustfmt::skip]
const CLICKS: &[Clicked] = &[
    ("empty beside text", "<p>before</p><div contenteditable class=b id=box></div><p>after</p>", ("box", 100.0, 30.0), "box,0", "box,0", "hi", "beforeinput insertText h box,0-box,0 @box; input insertText h @box"),
    ("empty beside text, its first pixel", "<p>before</p><div contenteditable class=b id=box></div><p>after</p>", ("box", 1.0, 1.0), "box,0", "box,0", "hi", "beforeinput insertText h box,0-box,0 @box; input insertText h @box"),
    ("empty beside text, its last pixel", "<p>before</p><div contenteditable class=b id=box></div><p>after</p>", ("box", 319.0, 59.0), "box,0", "box,0", "hi", "beforeinput insertText h box,0-box,0 @box; input insertText h @box"),
    ("empty alone", "<div contenteditable class=b id=box></div>", ("box", 100.0, 30.0), "box,0", "box,0", "hi", "beforeinput insertText h box,0-box,0 @box; input insertText h @box"),
    ("empty span in a line", "before <span contenteditable class=b id=box style='display:inline-block'></span> after", ("box", 100.0, 30.0), "box,0", "box,0", "hi", "beforeinput insertText h box,0-box,0 @box; input insertText h @box"),
    ("empty, plain text only", "<p>before</p><div contenteditable=plaintext-only class=b id=box></div><p>after</p>", ("box", 100.0, 30.0), "box,0", "box,0", "hi", "beforeinput insertText h @box; input insertText h @box"),
    ("a br", "<p>before</p><div contenteditable class=b id=box><br></div><p>after</p>", ("box", 100.0, 50.0), "box,0", "box,0", "hi", "beforeinput insertText h box,0-box,0 @box; input insertText h @box"),
    ("an empty div", "<p>before</p><div contenteditable class=b id=box><div></div></div><p>after</p>", ("box", 100.0, 50.0), "box.0,0", "box,0", "hi<div></div>", "beforeinput insertText h box,0-box,0 @box; input insertText h @box"),
    ("a div with br", "<p>before</p><div contenteditable class=b id=box><div><br></div></div><p>after</p>", ("box", 100.0, 50.0), "box.0,0", "box.0,0", "<div>hi</div>", "beforeinput insertText h box.0,0-box.0,0 @box; input insertText h @box"),
    ("a p with br", "<p>before</p><div contenteditable class=b id=box><p><br></p></div><p>after</p>", ("box", 100.0, 50.0), "box.0,0", "box.0,0", "<p>hi</p>", "beforeinput insertText h box.0,0-box.0,0 @box; input insertText h @box"),
    ("two empty divs", "<p>before</p><div contenteditable class=b id=box><div></div><div></div></div><p>after</p>", ("box", 100.0, 50.0), "box.0,0", "box,0", "hi<div></div><div></div>", "beforeinput insertText h box,0-box,0 @box; input insertText h @box"),
    ("white space", "<p>before</p><div contenteditable class=b id=box> \n </div><p>after</p>", ("box", 100.0, 50.0), "box,0", "box,0", "hi", "beforeinput insertText h box,0-box,0 @box; input insertText h @box"),
    ("white space kept", "<p>before</p><div contenteditable class=b id=box style='white-space:pre-wrap'>  </div><p>after</p>", ("box", 100.0, 50.0), "box.0,2", "box.0,2", "  hi", "beforeinput insertText h box.0,2-box.0,2 @box; input insertText h @box"),
    ("a comment", "<p>before</p><div contenteditable class=b id=box><!--x--></div><p>after</p>", ("box", 100.0, 50.0), "box,0", "box,0", "hi<!--x-->", "beforeinput insertText h box,0-box,0 @box; input insertText h @box"),
    ("placeholder on the empty box", "<style>#box:empty::before{content:'Say something'}</style><p>before</p><div contenteditable class=b id=box></div><p>after</p>", ("box", 60.0, 18.0), "box,0", "box,0", "hi", "beforeinput insertText h box,0-box,0 @box; input insertText h @box"),
    ("placeholder, beside it", "<style>#box:empty::before{content:'Say something'}</style><p>before</p><div contenteditable class=b id=box></div><p>after</p>", ("box", 250.0, 50.0), "box,0", "box,0", "hi", "beforeinput insertText h box,0-box,0 @box; input insertText h @box"),
    ("placeholder floating in a p with br", "<style>#box p::before{content:'Say something';float:left;height:0;pointer-events:none}</style><p>before</p><div contenteditable class=b id=box><p><br></p></div><p>after</p>", ("box", 60.0, 18.0), "box.0,0", "box.0,0", "<p>hi</p>", "beforeinput insertText h box.0,0-box.0,0 @box; input insertText h @box"),
    ("placeholder laid over", "<p>before</p><div style='position:relative'><div contenteditable class=b id=box></div><div style='position:absolute;top:10px;left:10px;pointer-events:none'>Say something</div></div><p>after</p>", ("box", 60.0, 18.0), "box,0", "box,0", "hi", "beforeinput insertText h box,0-box,0 @box; input insertText h @box"),
    ("text, left padding", "<p>before</p><div contenteditable class=b id=box><p>one</p><p>two</p></div><p>after</p>", ("box", 4.0, 20.0), "box.0.0,0", "box.0.0,0", "<p>hione</p><p>two</p>", "beforeinput insertText h box.0.0,0-box.0.0,0 @box; input insertText h @box"),
    ("text, top padding", "<p>before</p><div contenteditable class=b id=box><p>one</p><p>two</p></div><p>after</p>", ("box", 60.0, 3.0), "box.0.0,3", "box.0.0,3", "<p>onehi</p><p>two</p>", "beforeinput insertText h box.0.0,3-box.0.0,3 @box; input insertText h @box"),
    ("text, right of a line", "<p>before</p><div contenteditable class=b id=box><p>one</p><p>two</p></div><p>after</p>", ("box", 250.0, 20.0), "box.0.0,3", "box.0.0,3", "<p>onehi</p><p>two</p>", "beforeinput insertText h box.0.0,3-box.0.0,3 @box; input insertText h @box"),
    ("text, bottom padding", "<p>before</p><div contenteditable class=b id=box><p>one</p><p>two</p></div><p>after</p>", ("box", 20.0, 58.0), "box.1.0,1", "box.1.0,1", "<p>one</p><p>thiwo</p>", "beforeinput insertText h box.1.0,1-box.1.0,1 @box; input insertText h @box"),
    ("text, far below the last line", "<p>before</p><div contenteditable class=b id=box style='height:200px'><p>one</p><p>two</p></div><p>after</p>", ("box", 250.0, 205.0), "box.1.0,3", "box.1.0,3", "<p>one</p><p>twohi</p>", "beforeinput insertText h box.1.0,3-box.1.0,3 @box; input insertText h @box"),
    ("bare text, far below", "<p>before</p><div contenteditable class=b id=box style='height:200px'>one two</div><p>after</p>", ("box", 250.0, 205.0), "box.0,7", "box.0,7", "one twohi", "beforeinput insertText h box.0,7-box.0,7 @box; input insertText h @box"),
    ("empty in a fixed part", "<div contenteditable class=b id=outer>outer<div contenteditable=false>fixed<div contenteditable class=b id=box></div>more</div>end</div>", ("box", 100.0, 30.0), "box,0", "box,0", "hi", "beforeinput insertText h box,0-box,0 @box; input insertText h @box"),
    ("empty in a fixed part of the page", "<div contenteditable=false>fixed<div contenteditable class=b id=box></div>more</div>", ("box", 100.0, 30.0), "box,0", "box,0", "hi", "beforeinput insertText h box,0-box,0 @box; input insertText h @box"),
    ("on a fixed span", "<p>before</p><div contenteditable class=b id=box>one <span contenteditable=false id=f>fixed</span> two</div><p>after</p>", ("f", 10.0, 8.0), "f.0,2", "f.0,2", "one <span contenteditable=\"false\" id=\"f\">fixed</span> two", ""),
    ("on a fixed block", "<p>before</p><div contenteditable class=b id=box><div contenteditable=false id=f>fixed</div></div><p>after</p>", ("f", 10.0, 8.0), "f.0,2", "f.0,2", "<div contenteditable=\"false\" id=\"f\">fixed</div>", ""),
    ("below a fixed block alone", "<p>before</p><div contenteditable class=b id=box style='height:200px'><div contenteditable=false id=f>fixed</div></div><p>after</p>", ("box", 100.0, 180.0), "f,0", "f.0,0", "<div contenteditable=\"false\" id=\"f\">fixed</div>", ""),
    ("below a fixed block and text", "<p>before</p><div contenteditable class=b id=box style='height:200px'>one<div contenteditable=false id=f>fixed</div></div><p>after</p>", ("box", 100.0, 180.0), "f,0", "f.0,0", "one<div contenteditable=\"false\" id=\"f\">fixed</div>", ""),
    ("an image alone", "<p>before</p><div contenteditable class=b id=box><img width=20 height=20></div><p>after</p>", ("box", 200.0, 40.0), "box,1", "box,1", "<img width=\"20\" height=\"20\">hi", "beforeinput insertText h box,1-box,1 @box; input insertText h @box"),
    ("not to be selected around it", "<div style='user-select:none'><p>before</p><div contenteditable class=b id=box></div><p>after</p></div>", ("box", 100.0, 30.0), "box,0", "box,0", "hi", "beforeinput insertText h box,0-box,0 @box; input insertText h @box"),
    ("not to be selected itself", "<p>before</p><div contenteditable class=b id=box style='user-select:none'></div><p>after</p>", ("box", 100.0, 30.0), "box,0", "box,0", "hi", "beforeinput insertText h box,0-box,0 @box; input insertText h @box"),
    ("fixed over the page's text", "<p>before</p><p>under it</p><p>and more</p><p>and more</p><div contenteditable class=b id=box style='position:fixed;top:20px;left:0;background:#fff'></div>", ("box", 100.0, 20.0), "box,0", "box,0", "hi", "beforeinput insertText h box,0-box,0 @box; input insertText h @box"),
    ("two boxes, the second empty", "<div contenteditable class=b id=other>text</div><div contenteditable class=b id=box></div>", ("box", 100.0, 30.0), "box,0", "box,0", "hi", "beforeinput insertText h box,0-box,0 @box; input insertText h @box"),
    ("nested, the inner empty", "<div contenteditable class=b id=outer>outer<div id=box contenteditable style='min-height:40px'></div>end</div>", ("box", 100.0, 20.0), "box,0", "box,0", "hi", "beforeinput insertText h box,0-box,0 @outer; input insertText h @outer"),
    ("a last empty line, below it", "<p>before</p><div contenteditable class=b id=box style='height:120px'><p>one</p><p><br></p></div><p>after</p>", ("box", 100.0, 110.0), "box.1,0", "box.1,0", "<p>one</p><p>hi</p>", "beforeinput insertText h box.1,0-box.1,0 @box; input insertText h @box"),
    ("a last empty line, on it", "<p>before</p><div contenteditable class=b id=box style='height:120px'><p>one</p><p><br></p></div><p>after</p>", ("box", 100.0, 38.0), "box.1,0", "box.1,0", "<p>one</p><p>hi</p>", "beforeinput insertText h box.1,0-box.1,0 @box; input insertText h @box"),
    ("a last empty line, on the text", "<p>before</p><div contenteditable class=b id=box style='height:120px'><p>one</p><p><br></p></div><p>after</p>", ("box", 200.0, 20.0), "box.0.0,3", "box.0.0,3", "<p>onehi</p><p><br></p>", "beforeinput insertText h box.0.0,3-box.0.0,3 @box; input insertText h @box"),
    ("a first empty line, above it", "<p>before</p><div contenteditable class=b id=box><p><br></p><p>two</p></div><p>after</p>", ("box", 100.0, 3.0), "box.0,0", "box.0,0", "<p>hi</p><p>two</p>", "beforeinput insertText h box.0,0-box.0,0 @box; input insertText h @box"),
    ("a first empty line, left of it", "<p>before</p><div contenteditable class=b id=box><p><br></p><p>two</p></div><p>after</p>", ("box", 3.0, 20.0), "box.0,0", "box.0,0", "<p>hi</p><p>two</p>", "beforeinput insertText h box.0,0-box.0,0 @box; input insertText h @box"),
    ("three empty lines, below", "<p>before</p><div contenteditable class=b id=box style='height:120px'><p><br></p><p><br></p><p><br></p></div><p>after</p>", ("box", 100.0, 110.0), "box.2,0", "box.2,0", "<p><br></p><p><br></p><p>hi</p>", "beforeinput insertText h box.2,0-box.2,0 @box; input insertText h @box"),
    ("three empty lines, the second", "<p>before</p><div contenteditable class=b id=box style='height:120px'><p><br></p><p><br></p><p><br></p></div><p>after</p>", ("box", 100.0, 38.0), "box.1,0", "box.1,0", "<p><br></p><p>hi</p><p><br></p>", "beforeinput insertText h box.1,0-box.1,0 @box; input insertText h @box"),
    ("three empty lines, beside the second", "<p>before</p><div contenteditable class=b id=box style='height:120px'><p><br></p><p><br></p><p><br></p></div><p>after</p>", ("box", 3.0, 38.0), "box.1,0", "box.1,0", "<p><br></p><p>hi</p><p><br></p>", "beforeinput insertText h box.1,0-box.1,0 @box; input insertText h @box"),
    ("text and an empty line of its own, below", "<p>before</p><div contenteditable class=b id=box style='height:120px'>one<br><br></div><p>after</p>", ("box", 100.0, 110.0), "box,2", "box,2", "one<br>hi", "beforeinput insertText h box,2-box,2 @box; input insertText h @box"),
    ("text and an empty line of its own, on it", "<p>before</p><div contenteditable class=b id=box style='height:120px'>one<br><br></div><p>after</p>", ("box", 100.0, 38.0), "box,2", "box,2", "one<br>hi", "beforeinput insertText h box,2-box,2 @box; input insertText h @box"),
    ("text and two empty lines of its own, the second", "<p>before</p><div contenteditable class=b id=box style='height:120px'>one<br><br><br></div><p>after</p>", ("box", 100.0, 56.0), "box,3", "box,3", "one<br><br>hi", "beforeinput insertText h box,3-box,3 @box; input insertText h @box"),
    ("text and two empty lines of its own, below", "<p>before</p><div contenteditable class=b id=box style='height:120px'>one<br><br><br></div><p>after</p>", ("box", 100.0, 110.0), "box,3", "box,3", "one<br><br>hi", "beforeinput insertText h box,3-box,3 @box; input insertText h @box"),
    ("text and two empty lines of its own, the first", "<p>before</p><div contenteditable class=b id=box style='height:120px'>one<br><br><br></div><p>after</p>", ("box", 100.0, 38.0), "box,2", "box,2", "one<br>hi<br><br>", "beforeinput insertText h box,2-box,2 @box; input insertText h @box"),
    ("line breaks alone, the first", "<p>before</p><div contenteditable class=b id=box style='height:120px'><br><br><br></div><p>after</p>", ("box", 100.0, 20.0), "box,0", "box,0", "hi<br><br><br>", "beforeinput insertText h box,0-box,0 @box; input insertText h @box"),
    ("line breaks alone, the second", "<p>before</p><div contenteditable class=b id=box style='height:120px'><br><br><br></div><p>after</p>", ("box", 100.0, 38.0), "box,1", "box,1", "<br>hi<br><br>", "beforeinput insertText h box,1-box,1 @box; input insertText h @box"),
    ("line breaks alone, below", "<p>before</p><div contenteditable class=b id=box style='height:120px'><br><br><br></div><p>after</p>", ("box", 100.0, 110.0), "box,2", "box,2", "<br><br>hi", "beforeinput insertText h box,2-box,2 @box; input insertText h @box"),
    ("an image alone, left of it", "<p>before</p><div contenteditable class=b id=box><img width=20 height=20></div><p>after</p>", ("box", 3.0, 20.0), "box,0", "box,0", "hi<img width=\"20\" height=\"20\">", "beforeinput insertText h box,0-box,0 @box; input insertText h @box"),
    ("an image under text, below", "<p>before</p><div contenteditable class=b id=box style='height:120px'><p>one</p><p><img width=20 height=20></p></div><p>after</p>", ("box", 200.0, 110.0), "box.1,1", "box.1,1", "<p>one</p><p><img width=\"20\" height=\"20\">hi</p>", "beforeinput insertText h box.1,1-box.1,1 @box; input insertText h @box"),
    ("an image under text, beside it", "<p>before</p><div contenteditable class=b id=box style='height:120px'><p>one</p><p><img width=20 height=20></p></div><p>after</p>", ("box", 200.0, 40.0), "box.1,1", "box.1,1", "<p>one</p><p><img width=\"20\" height=\"20\">hi</p>", "beforeinput insertText h box.1,1-box.1,1 @box; input insertText h @box"),
    ("an empty block of a height between texts", "<p>before</p><div contenteditable class=b id=box><p>one</p><div style='min-height:30px'></div><p>two</p></div><p>after</p>", ("box", 100.0, 43.0), "box.1,0", "box.1,0", "<p>one</p><div style=\"min-height:30px\">hi</div><p>two</p>", "beforeinput insertText h box.1,0-box.1,0 @box; input insertText h @box"),
    ("an empty block of a height last, below it", "<p>before</p><div contenteditable class=b id=box style='height:120px'><p>one</p><div style='min-height:30px'></div></div><p>after</p>", ("box", 100.0, 110.0), "box.1,0", "box.1,0", "<p>one</p><div style=\"min-height:30px\">hi</div>", "beforeinput insertText h box.1,0-box.1,0 @box; input insertText h @box"),
    ("an empty block of a height last, left of it", "<p>before</p><div contenteditable class=b id=box style='height:120px'><p>one</p><div style='min-height:30px'></div></div><p>after</p>", ("box", 3.0, 43.0), "box.1,0", "box.1,0", "<p>one</p><div style=\"min-height:30px\">hi</div>", "beforeinput insertText h box.1,0-box.1,0 @box; input insertText h @box"),
    ("an empty block of a height first, above it", "<p>before</p><div contenteditable class=b id=box style='height:120px'><div style='min-height:30px'></div><p>two</p></div><p>after</p>", ("box", 100.0, 3.0), "box.0,0", "box.0,0", "<div style=\"min-height:30px\">hi</div><p>two</p>", "beforeinput insertText h box.0,0-box.0,0 @box; input insertText h @box"),
    ("empty blocks of a height, below the last", "<p>before</p><div contenteditable class=b id=box style='height:120px'><div style='min-height:30px'></div><div style='min-height:30px'></div></div><p>after</p>", ("box", 100.0, 110.0), "box.1,0", "box.1,0", "<div style=\"min-height:30px\"></div><div style=\"min-height:30px\">hi</div>", "beforeinput insertText h box.1,0-box.1,0 @box; input insertText h @box"),
    ("an empty block of a height alone, below it", "<p>before</p><div contenteditable class=b id=box style='height:120px'><div style='min-height:30px'></div></div><p>after</p>", ("box", 100.0, 110.0), "box.0,0", "box.0,0", "<div style=\"min-height:30px\">hi</div>", "beforeinput insertText h box.0,0-box.0,0 @box; input insertText h @box"),
    ("an empty list item", "<p>before</p><div contenteditable class=b id=box><ul style='margin:0'><li><br></li></ul></div><p>after</p>", ("box", 100.0, 20.0), "box.0.0,0", "box.0.0,0", "<ul style=\"margin:0\"><li>hi</li></ul>", "beforeinput insertText h box.0.0,0-box.0.0,0 @box; input insertText h @box"),
    ("an empty list item, below", "<p>before</p><div contenteditable class=b id=box style='height:120px'><ul style='margin:0'><li>one</li><li><br></li></ul></div><p>after</p>", ("box", 100.0, 110.0), "box.0.1,0", "box.0.1,0", "<ul style=\"margin:0\"><li>one</li><li>hi</li></ul>", "beforeinput insertText h box.0.1,0-box.0.1,0 @box; input insertText h @box"),
    ("a break in a span", "<p>before</p><div contenteditable class=b id=box><p><span><br></span></p></div><p>after</p>", ("box", 100.0, 55.0), "box.0.0,0", "box.0.0,0", "<p><span>hi</span></p>", "beforeinput insertText h box.0.0,0-box.0.0,0 @box; input insertText h @box"),
    ("empty, the page below the last box", "<p>before</p><div contenteditable class=b id=box></div>", ("at", 100.0, 300.0), "body,1", "body.0.0,6", "", ""),
    ("text, the page below the last box", "<p>before</p><div contenteditable class=b id=box>one</div>", ("at", 100.0, 300.0), "body,1", "body.0.0,6", "one", ""),
    ("beside the box, between texts", "<p>before</p><div contenteditable class=b id=box>one</div><p>after</p>", ("at", 500.0, 60.0), "body,2", "body.2.0,0", "one", ""),
    ("beside an empty box", "<p>before</p><div contenteditable class=b id=box></div><p>after</p>", ("at", 500.0, 60.0), "body,2", "body.2.0,0", "", ""),
];

/// Presses in, into and out of a box that may be edited: how many there
/// are, or a drag to a second point, or Shift held there; the selection's
/// two ends then, and what "hi" typed makes of the box. All as the
/// reference browser was measured, 2026-12-30.
type Moved = (
    &'static str,
    &'static str,
    (&'static str, f32, f32),
    Option<(&'static str, f32, f32)>,
    u32,
    bool,
    &'static str,
    &'static str,
);
#[rustfmt::skip]
const MOVES: &[Moved] = &[
    ("empty: double", "<p id=p>before</p><div contenteditable class=b id=box></div><p id=q>after</p>", ("box", 100.0, 30.0), None, 2, false, "box,0 box,0", "hi"),
    ("empty: triple", "<p id=p>before</p><div contenteditable class=b id=box></div><p id=q>after</p>", ("box", 100.0, 30.0), None, 3, false, "box,0 box,0", "hi"),
    ("a p with br: double", "<p id=p>before</p><div contenteditable class=b id=box><p><br></p></div><p id=q>after</p>", ("box", 100.0, 50.0), None, 2, false, "box.0,0 box.0,0", "<p>hi</p>"),
    ("a p with br: triple", "<p id=p>before</p><div contenteditable class=b id=box><p><br></p></div><p id=q>after</p>", ("box", 100.0, 50.0), None, 3, false, "box.0,0 box.0,0", "<p>hi</p>"),
    ("text and an empty line, below: double", "<p id=p>before</p><div contenteditable class=b id=box style='height:120px'>one<br><br></div><p id=q>after</p>", ("box", 100.0, 110.0), None, 2, false, "box,2 box,2", "one<br>hi"),
    ("text and an empty line, below: triple", "<p id=p>before</p><div contenteditable class=b id=box style='height:120px'>one<br><br></div><p id=q>after</p>", ("box", 100.0, 110.0), None, 3, false, "box,2 box,2", "one<br>hi"),
    ("text, beside it: double", "<p id=p>before</p><div contenteditable class=b id=box>one two</div><p id=q>after</p>", ("box", 200.0, 20.0), None, 2, false, "box.0,7 box.0,7", "one twohi"),
    ("text, beside it: triple", "<p id=p>before</p><div contenteditable class=b id=box>one two</div><p id=q>after</p>", ("box", 200.0, 20.0), None, 3, false, "box.0,0 box.0,7", "hi"),
    ("an empty line between: double", "<p id=p>before</p><div contenteditable class=b id=box style='height:120px'><p>one</p><p><br></p><p>two</p></div><p id=q>after</p>", ("box", 100.0, 38.0), None, 2, false, "box.1,0 box.2,0", "<p>one</p><p>hitwo</p>"),
    ("an empty line between: triple", "<p id=p>before</p><div contenteditable class=b id=box style='height:120px'><p>one</p><p><br></p><p>two</p></div><p id=q>after</p>", ("box", 100.0, 38.0), None, 3, false, "box.1,0 box.2,0", "<p>one</p><p>hitwo</p>"),
    ("empty: from before it", "<p id=p>before</p><div contenteditable class=b id=box></div><p id=q>after</p>", ("p", 2.0, 8.0), Some(("box", 100.0, 30.0)), 1, false, "p.0,0 box,0", ""),
    ("empty: from after it", "<p id=p>before</p><div contenteditable class=b id=box></div><p id=q>after</p>", ("q", 30.0, 8.0), Some(("box", 100.0, 30.0)), 1, false, "q.0,5 box,0", "hi"),
    ("empty: shift from before it", "<p id=p>before</p><div contenteditable class=b id=box></div><p id=q>after</p>", ("p", 2.0, 8.0), Some(("box", 100.0, 30.0)), 1, true, "p.0,0 box,0", ""),
    ("empty: out of it, down", "<p id=p>before</p><div contenteditable class=b id=box></div><p id=q>after</p>", ("box", 100.0, 30.0), Some(("q", 30.0, 8.0)), 1, false, "box,0 box,0", "hi"),
    ("empty: out of it, up", "<p id=p>before</p><div contenteditable class=b id=box></div><p id=q>after</p>", ("box", 100.0, 30.0), Some(("p", 2.0, 8.0)), 1, false, "box,0 box,0", "hi"),
    ("a p with br: from before it", "<p id=p>before</p><div contenteditable class=b id=box><p><br></p></div><p id=q>after</p>", ("p", 2.0, 8.0), Some(("box", 100.0, 50.0)), 1, false, "p.0,0 box,0", "<p><br></p>"),
    ("a p with br: from after it", "<p id=p>before</p><div contenteditable class=b id=box><p><br></p></div><p id=q>after</p>", ("q", 30.0, 8.0), Some(("box", 100.0, 50.0)), 1, false, "q.0,5 box,1", "<p><br></p>hi"),
    ("a p with br: shift from before it", "<p id=p>before</p><div contenteditable class=b id=box><p><br></p></div><p id=q>after</p>", ("p", 2.0, 8.0), Some(("box", 100.0, 50.0)), 1, true, "p.0,0 box,0", "<p><br></p>"),
    ("a p with br: out of it, down", "<p id=p>before</p><div contenteditable class=b id=box><p><br></p></div><p id=q>after</p>", ("box", 100.0, 50.0), Some(("q", 30.0, 8.0)), 1, false, "box.0,0 box.0,0", "<p>hi</p>"),
    ("a p with br: out of it, up", "<p id=p>before</p><div contenteditable class=b id=box><p><br></p></div><p id=q>after</p>", ("box", 100.0, 50.0), Some(("p", 2.0, 8.0)), 1, false, "box.0,0 box.0,0", "<p>hi</p>"),
    ("text and an empty line, below: from before it", "<p id=p>before</p><div contenteditable class=b id=box style='height:120px'>one<br><br></div><p id=q>after</p>", ("p", 2.0, 8.0), Some(("box", 100.0, 110.0)), 1, false, "p.0,0 box,0", "one<br><br>"),
    ("text and an empty line, below: from after it", "<p id=p>before</p><div contenteditable class=b id=box style='height:120px'>one<br><br></div><p id=q>after</p>", ("q", 30.0, 8.0), Some(("box", 100.0, 110.0)), 1, false, "q.0,5 box,3", "one<br><br>hi"),
    ("text and an empty line, below: shift from before it", "<p id=p>before</p><div contenteditable class=b id=box style='height:120px'>one<br><br></div><p id=q>after</p>", ("p", 2.0, 8.0), Some(("box", 100.0, 110.0)), 1, true, "p.0,0 box,0", "one<br><br>"),
    ("text and an empty line, below: out of it, down", "<p id=p>before</p><div contenteditable class=b id=box style='height:120px'>one<br><br></div><p id=q>after</p>", ("box", 100.0, 110.0), Some(("q", 30.0, 8.0)), 1, false, "box,2 box,2", "one<br>hi"),
    ("text and an empty line, below: out of it, up", "<p id=p>before</p><div contenteditable class=b id=box style='height:120px'>one<br><br></div><p id=q>after</p>", ("box", 100.0, 110.0), Some(("p", 2.0, 8.0)), 1, false, "box,2 box.0,0", "hi"),
    ("text, beside it: from before it", "<p id=p>before</p><div contenteditable class=b id=box>one two</div><p id=q>after</p>", ("p", 2.0, 8.0), Some(("box", 200.0, 20.0)), 1, false, "p.0,0 box,0", "one two"),
    ("text, beside it: from after it", "<p id=p>before</p><div contenteditable class=b id=box>one two</div><p id=q>after</p>", ("q", 30.0, 8.0), Some(("box", 200.0, 20.0)), 1, false, "q.0,5 box,1", "one twohi"),
    ("text, beside it: shift from before it", "<p id=p>before</p><div contenteditable class=b id=box>one two</div><p id=q>after</p>", ("p", 2.0, 8.0), Some(("box", 200.0, 20.0)), 1, true, "p.0,0 box,0", "one two"),
    ("text, beside it: out of it, down", "<p id=p>before</p><div contenteditable class=b id=box>one two</div><p id=q>after</p>", ("box", 200.0, 20.0), Some(("q", 30.0, 8.0)), 1, false, "box.0,7 box.0,2", "onhi"),
    ("text, beside it: out of it, up", "<p id=p>before</p><div contenteditable class=b id=box>one two</div><p id=q>after</p>", ("box", 200.0, 20.0), Some(("p", 2.0, 8.0)), 1, false, "box.0,7 box.0,0", "hi"),
    ("empty: within it", "<p id=p>before</p><div contenteditable class=b id=box></div><p id=q>after</p>", ("box", 20.0, 20.0), Some(("box", 200.0, 40.0)), 1, false, "box,0 box,0", "hi"),
    ("an empty line between: from it to the end", "<p id=p>before</p><div contenteditable class=b id=box style='height:120px'><p>one</p><p><br></p><p>two</p></div><p id=q>after</p>", ("box", 100.0, 38.0), Some(("box", 200.0, 60.0)), 1, false, "box.1,0 box.2.0,3", "<p>one</p><p>hi</p>"),
    ("an empty line between: from the text to it", "<p id=p>before</p><div contenteditable class=b id=box style='height:120px'><p>one</p><p><br></p><p>two</p></div><p id=q>after</p>", ("box", 12.0, 18.0), Some(("box", 100.0, 38.0)), 1, false, "box.0.0,0 box.1,0", "<p>hi</p><p>two</p>"),
    ("an empty line between: shift to it", "<p id=p>before</p><div contenteditable class=b id=box style='height:120px'><p>one</p><p><br></p><p>two</p></div><p id=q>after</p>", ("box", 12.0, 18.0), Some(("box", 100.0, 38.0)), 1, true, "box.0.0,0 box.1,0", "<p>hi</p><p>two</p>"),
];

/// What of the two tables is ours and not the reference browser's: the
/// row, what of it, and what it is here.
#[rustfmt::skip]
const OURS: &[(&str, &str, &str)] = &[
    // What a page is told of an empty line or block (the roadmap's known gaps).
    ("an empty div", "asked", "box,0"),
    ("two empty divs", "asked", "box,0"),
    ("text and an empty line of its own, below", "asked", "box.0,3"),
    ("text and an empty line of its own, on it", "asked", "box.0,3"),
    ("text and two empty lines of its own, the second", "asked", "box.0,3"),
    ("text and two empty lines of its own, below", "asked", "box.0,3"),
    ("text and two empty lines of its own, the first", "asked", "box.0,3"),
    ("line breaks alone, the second", "asked", "box,0"),
    ("line breaks alone, below", "asked", "box,0"),
    ("a break in a span", "asked", "box.0,0"),
    ("empty, the page below the last box", "asked", "box,0"),
    ("text, the page below the last box", "asked", "box.0,3"),
    ("beside the box, between texts", "asked", "box.0,3"),
    ("beside an empty box", "asked", "box,0"),
    // White space and a break that nobody sees are left there (the same).
    ("white space", "typed", "hi \n "),
    ("a break in a span", "typed", "<p><span>hi<br></span></p>"),
    // Below a part that may not be edited the box is written in; there
    // what is typed is lost.
    ("below a fixed block alone", "asked", "f.0,5"),
    ("below a fixed block alone", "clicked", "f.0,5"),
    ("below a fixed block and text", "asked", "box.0,3"),
    ("below a fixed block and text", "clicked", "box.0,3"),
    ("below a fixed block and text", "typed", "onehi<div contenteditable=\"false\" id=\"f\">fixed</div>"),
    ("below a fixed block and text", "events", "beforeinput insertText h box.0,3-box.0,3 @box; input insertText h @box"),
    // Beside the box, and not in it.
    ("text, the page below the last box", "clicked", "box.0,3"),
    ("beside the box, between texts", "clicked", "box.0,3"),
    ("beside an empty box", "clicked", "body.2.0,5"),
    // Two presses beside a line's end select its last word, and on an empty
    // line none, where the next line would be joined to it.
    ("text, beside it: double", "selected", "box.0,4 box.0,7"),
    ("text, beside it: double", "typed", "one hi"),
    ("an empty line between: double", "selected", "box.1,0 box.1,0"),
    ("an empty line between: double", "typed", "<p>one</p><p>hi</p><p>two</p>"),
    ("an empty line between: triple", "selected", "box.1,0 box.1,0"),
    ("an empty line between: triple", "typed", "<p>one</p><p>hi</p><p>two</p>"),
    // A drag from outside takes the page's places, as anywhere in it.
    ("empty: from before it", "selected", "p.0,0 p.0,6"),
    ("empty: from after it", "selected", "q.0,4 p.0,6"),
    ("empty: from after it", "typed", ""),
    ("a p with br: from before it", "selected", "p.0,0 q.0,5"),
    ("a p with br: from after it", "selected", "q.0,4 q.0,5"),
    ("a p with br: from after it", "typed", "<p><br></p>"),
    ("text and an empty line, below: from before it", "selected", "p.0,0 box.0,3"),
    ("text and an empty line, below: from after it", "selected", "q.0,4 box.0,3"),
    ("text and an empty line, below: from after it", "typed", "one<br><br>"),
    ("text, beside it: from before it", "selected", "p.0,0 box.0,7"),
    ("text, beside it: from after it", "selected", "q.0,4 box.0,7"),
    ("text, beside it: from after it", "typed", "one two"),
    // A press with Shift moves the focus to the box, and the selection's
    // start with it.
    ("empty: shift from before it", "selected", "box,0 box,0"),
    ("empty: shift from before it", "typed", "hi"),
    ("a p with br: shift from before it", "selected", "box.0,0 box.0,0"),
    ("a p with br: shift from before it", "typed", "<p>hi</p>"),
    ("text and an empty line, below: shift from before it", "selected", "box.0,0 box,2"),
    ("text and an empty line, below: shift from before it", "typed", "hi"),
    ("text, beside it: shift from before it", "selected", "box.0,0 box.0,7"),
    ("text, beside it: shift from before it", "typed", "hi"),
    // A drag out of the box goes on outside it (the roadmap's known gaps).
    ("empty: out of it, down", "selected", "box,0 q.0,4"),
    ("empty: out of it, up", "selected", "box,0 p.0,0"),
    ("a p with br: out of it, down", "selected", "box.0,0 q.0,4"),
    ("a p with br: out of it, up", "selected", "box.0,0 p.0,0"),
    ("a p with br: out of it, up", "typed", "hi"),
    ("text and an empty line, below: out of it, down", "selected", "box,2 q.0,4"),
    ("text and an empty line, below: out of it, up", "selected", "box,2 p.0,0"),
    ("text, beside it: out of it, down", "selected", "box.0,7 q.0,4"),
    ("text, beside it: out of it, down", "typed", "one twohi"),
    ("text, beside it: out of it, up", "selected", "box.0,7 p.0,0"),
];

/// What `row` of a table wants of `says`: the reference browser's, or
/// ours where [`OURS`] has one, which is another.
fn ours_or(row: &str, says: &str, theirs: &'static str) -> &'static str {
    let ours = OURS.iter().find(|(r, s, _)| (*r, *s) == (row, says));
    assert!(
        ours.is_none_or(|(.., ours)| *ours != theirs),
        "{row}: {says}: no longer ours alone"
    );
    ours.map_or(theirs, |(.., ours)| *ours)
}

const CLICK_STYLE: &str = "<!doctype html><style>body { margin: 8px; font: 16px serif } \
    .b { width: 300px; min-height: 40px; padding: 10px; border: 1px solid } p { margin: 0 }</style>";

const CLICK_TELLS: &str = "<script>\
    function name(n) { if (n.id) return n.id; if (n === document.body) return 'body'; \
      if (n === document.documentElement) return 'html'; \
      return name(n.parentNode) + '.' + [].indexOf.call(n.parentNode.childNodes, n); }\
    function place(n, o) { return n ? name(n) + ',' + o : 'none'; }\
    var log = [];\
    ['beforeinput', 'input'].forEach(function (t) { document.addEventListener(t, function (e) {\
      var r = e.getTargetRanges()[0];\
      log.push(t + ' ' + e.inputType + ' ' + e.data + (r ? ' ' + place(r.startContainer, r.startOffset) + \
        '-' + place(r.endContainer, r.endOffset) : '') + ' @' + name(e.target)); }, true); });\
    </script>";

/// `source`'s value, as text.
fn told(tab: &mut Tab, source: &str) -> String {
    lines(tab);
    run(tab, &format!("console.log({source});"));
    lines(tab).pop().expect("a line")
}

/// Where in the window the point is, told from the corner of what has the
/// id, or `at` for the window's.
fn spot(tab: &mut Tab, (id, dx, dy): (&str, f32, f32)) -> (f32, f32) {
    if id == "at" {
        return (dx, dy);
    }
    let at = told(
        tab,
        &format!(
            "(r => r.left + ' ' + r.top)(document.getElementById('{id}').getBoundingClientRect())"
        ),
    );
    let (left, top) = at.split_once(' ').expect("two numbers");
    let number = |text: &str| text.parse::<f32>().expect("a number");
    (number(left) + dx, number(top) + dy)
}

#[test]
fn presses_and_drags_in_what_may_be_edited_begin_in_it() {
    let mut wrong = Vec::new();
    for (what, markup, from, to, count, shift, selected, typed) in MOVES {
        let page = format!("{CLICK_STYLE}<body>{markup}{CLICK_TELLS}");
        let (mut tab, _) = scripted(Box::leak(page.into_boxed_str()), true);
        tab.engine.frame(900, 700);
        let (x, y) = spot(&mut tab, *from);
        tab.engine.pointer_move(x, y);
        for press in 1..=*count {
            tab.engine.pointer_down(x, y, Button::Primary, press);
            if to.is_none() || *shift {
                tab.engine.pointer_up(x, y, Button::Primary, press);
            }
        }
        if let Some(to) = to {
            let (x, y) = spot(&mut tab, *to);
            tab.engine.pointer_move(x, y);
            if *shift {
                tab.engine.set_modifiers(Modifiers {
                    shift: true,
                    ..Modifiers::default()
                });
                tab.engine.pointer_down(x, y, Button::Primary, 1);
            }
            tab.engine.pointer_up(x, y, Button::Primary, 1);
            tab.engine.set_modifiers(Modifiers::default());
        }
        let found = told(
            &mut tab,
            "(s => place(s.anchorNode, s.anchorOffset) + ' ' + place(s.focusNode, s.focusOffset))(getSelection())",
        );
        press(&mut tab, "h");
        press(&mut tab, "i");
        let made = told(&mut tab, "box.innerHTML");
        for (says, found, wanted) in [("selected", &found, selected), ("typed", &made, typed)] {
            let wanted = ours_or(what, says, wanted);
            if found != wanted {
                wrong.push(format!("{what}: {says}: {found:?}, not {wanted:?}"));
            }
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

#[test]
fn a_click_in_what_may_be_edited_puts_the_caret_in_it() {
    let mut wrong = Vec::new();
    for (what, markup, (id, dx, dy), asked, clicked, typed, events) in CLICKS {
        let page = format!("{CLICK_STYLE}<body>{markup}{CLICK_TELLS}");
        let (mut tab, _) = scripted(Box::leak(page.into_boxed_str()), true);
        tab.engine.frame(900, 700);
        let (x, y) = spot(&mut tab, (id, *dx, *dy));
        let mut found = vec![told(
            &mut tab,
            &format!(
                "(p => p ? place(p.offsetNode, p.offset) : 'none')(document.caretPositionFromPoint({x}, {y}))"
            ),
        )];
        tab.engine.pointer_move(x, y);
        tab.engine.pointer_down(x, y, Button::Primary, 1);
        tab.engine.pointer_up(x, y, Button::Primary, 1);
        found.push(told(
            &mut tab,
            "(s => place(s.anchorNode, s.anchorOffset))(getSelection())",
        ));
        press(&mut tab, "h");
        found.push(told(&mut tab, "log.join('; ')"));
        press(&mut tab, "i");
        found.insert(2, told(&mut tab, "box.innerHTML"));
        for (says, found, wanted) in [
            ("asked", &found[0], asked),
            ("clicked", &found[1], clicked),
            ("typed", &found[2], typed),
            ("events", &found[3], events),
        ] {
            let wanted = ours_or(what, says, wanted);
            if found != wanted {
                wrong.push(format!("{what}: {says}: {found:?}, not {wanted:?}"));
            }
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}
