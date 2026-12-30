//! The user's selection of a page's text (G59, `docs/design/writing.md`):
//! by presses, drags and keys, its events, what `user-select` says, what
//! is drawn and what is copied. The expected values are the reference
//! browser's, measured on the same pages (December 2026).

use super::script_tests::scripted;
use crate::testing::*;
use crate::{Button, ColorScheme, FrameTime, Key, KeyOutcome, Modifiers, Preferences};

const PAGE: &str = "<!doctype html><meta charset=utf-8><style>\
    body { margin: 20px; font: 20px/30px serif; width: 600px } p { margin: 0 0 10px }</style>\n\
    <p id=a>one two, three <b>bold words</b> end.</p>\
    <p id=b>second   paragraph with <a id=l href='#x'>a link</a> in it</p>\
    <div id=c>line one<br>line two</div>\
    <p id=n style='user-select: none'>not to be selected</p>\
    <p id=all style='user-select: all'>all of this</p><p id=last>the last one</p>";

/// Says where a character is, what is selected and which events came.
const HELPERS: &str = "<script>\
    const text = (id, n) => { const w = document.createTreeWalker(document.getElementById(id), 4);\
      while (n-- >= 0) w.nextNode(); return w.currentNode; };\
    const where = (node) => node === null ? 'none' : node.nodeType === 3 ? \
      (node.parentNode.id || node.parentNode.localName) + '#' + \
      [...node.parentNode.childNodes].indexOf(node) : node.id || node.localName;\
    const chosen = () => { const s = getSelection(); return [where(s.anchorNode) + ',' + s.anchorOffset, \
      where(s.focusNode) + ',' + s.focusOffset, JSON.stringify(s.toString())].join(' '); };\
    let events = [];\
    for (const t of ['mousedown', 'selectstart', 'mouseup', 'click', 'keydown'])\
      addEventListener(t, (e) => events.push(t), true);\
    document.addEventListener('selectionchange', () => events.push('selectionchange'));\
    </script>";

struct Page(Tab);

impl Page {
    fn new(body: &str) -> Page {
        let (mut tab, _) = scripted(Box::leak(format!("{body}{HELPERS}").into_boxed_str()), true);
        tab.engine.frame(700, 500);
        Page(tab)
    }

    fn ask(&mut self, expression: &str) -> String {
        let engine = &mut self.0.engine;
        engine.take_console();
        engine.run_classic(&format!("console.log(String({expression}))"));
        let lines = engine.take_console();
        lines.into_iter().map(|entry| entry.text).collect()
    }

    /// The point at the left of character `offset` of text node `n` of
    /// element `id`, a little into it.
    fn at(&mut self, (id, n, offset): (&str, i32, u32)) -> (f32, f32) {
        let said = self.ask(&format!(
            "(() => {{ const t = text('{id}', {n}), r = document.createRange(); \
             const end = {offset} >= t.length; r.setStart(t, end ? t.length - 1 : {offset}); \
             r.setEnd(t, end ? t.length : {offset} + 1); const b = r.getBoundingClientRect(); \
             return (end ? b.right - 1 : b.left + 1) + ' ' + (b.top + b.height / 2); }})()"
        ));
        let (x, y) = said.split_once(' ').expect("a point");
        (x.parse().unwrap(), y.parse().unwrap())
    }

    fn press(&mut self, at: (f32, f32), count: u32) {
        let engine = &mut self.0.engine;
        engine.pointer_move(at.0, at.1);
        for n in 1..=count {
            engine.pointer_down(at.0, at.1, Button::Primary, n);
            engine.pointer_up(at.0, at.1, Button::Primary, n);
        }
    }

    fn drag(&mut self, from: (f32, f32), to: (f32, f32)) {
        let engine = &mut self.0.engine;
        engine.pointer_move(from.0, from.1);
        engine.pointer_down(from.0, from.1, Button::Primary, 1);
        engine.pointer_move((from.0 + to.0) / 2.0, (from.1 + to.1) / 2.0);
        engine.pointer_move(to.0, to.1);
        engine.pointer_up(to.0, to.1, Button::Primary, 1);
    }

    fn key(&mut self, name: &str, modifiers: Modifiers) -> KeyOutcome {
        self.0.engine.set_modifiers(modifiers);
        let outcome = self.0.engine.key_down(&Key::new(name, ""));
        self.0.engine.set_modifiers(Modifiers::default());
        outcome
    }

    fn chosen(&mut self) -> String {
        self.ask("chosen()")
    }

    /// The events since they were last asked for, once what waits ran.
    fn events(&mut self) -> String {
        self.0.engine.run_tasks();
        self.ask("events.splice(0).join(' ')")
    }
}

const SHIFT: Modifiers = Modifiers {
    shift: true,
    ctrl: false,
    alt: false,
    meta: false,
};
const MAC: bool = cfg!(target_os = "macos");
/// The modifier of commands such as select-all: Cmd on macOS.
const COMMAND: Modifiers = Modifiers {
    shift: false,
    ctrl: !MAC,
    alt: false,
    meta: MAC,
};
/// The modifier of words, Option on macOS, with Shift.
const WORD_SHIFT: Modifiers = Modifiers {
    ctrl: !MAC,
    alt: MAC,
    ..SHIFT
};

#[test]
fn a_drag_selects_text_and_the_events_say_so() {
    let mut page = Page::new(PAGE);
    let (from, to) = (page.at(("a", 0, 2)), page.at(("a", 1, 1)));
    page.events();
    page.drag(from, to);
    assert_eq!(page.chosen(), r##"a#0,2 b#0,1 "e two, three b""##);
    // One `selectstart`, and one `selectionchange` for all that changed
    // before it runs.
    assert_eq!(
        page.events(),
        "mousedown selectstart mouseup click selectionchange"
    );
    assert_eq!(page.0.engine.copy().as_deref(), Some("e two, three b"));
    // From where it ends the selection is dragged, not begun anew: it
    // stays, and nothing is said of it (the reference browser, 159).
    page.events();
    page.drag(to, from);
    assert_eq!(page.chosen(), r##"a#0,2 b#0,1 "e two, three b""##);
    assert!(!page.events().contains("select"));
    page.press((600.0, 480.0), 1);
    page.drag(to, from);
    assert_eq!(
        page.chosen(),
        r##"b#0,1 a#0,2 "e two, three b""##,
        "backward"
    );
}

#[test]
fn a_press_puts_a_caret_and_one_on_what_is_selected_clears_it() {
    let mut page = Page::new(PAGE);
    let (a, b, c) = (
        page.at(("a", 0, 2)),
        page.at(("a", 0, 5)),
        page.at(("a", 0, 9)),
    );
    page.press(a, 1);
    assert_eq!(page.chosen(), r##"a#0,2 a#0,2 """##);
    assert_eq!(page.0.engine.copy(), None);
    page.drag(a, c);
    page.events();
    page.press(b, 1);
    assert_eq!(page.chosen(), r#"none,0 none,0 """#);
    assert_eq!(page.events(), "mousedown mouseup click selectionchange");
    // A hand that shakes drags nothing.
    page.drag(a, c);
    page.drag(b, (b.0 + 2.0, b.1));
    assert_eq!(page.chosen(), r#"none,0 none,0 """#);
    // Below the page, the end of what is selected to its end.
    let (from, to) = (page.at(("last", 0, 4)), page.at(("last", 0, 12)));
    page.drag(from, to);
    assert_eq!(page.chosen(), r##"last#0,4 last#0,12 "last one""##);
    page.press((600.0, 480.0), 1);
    assert_eq!(page.chosen(), r#"none,0 none,0 """#);
    // Right of a line's text, its end.
    page.press((600.0, a.1), 1);
    assert_eq!(page.chosen(), r##"a#2,5 a#2,5 """##);
}

#[test]
fn a_press_on_a_link_or_a_control_leaves_the_selection() {
    let mut page = Page::new(&format!(
        "{PAGE}<p id=d><button id=bt>press</button> <span id=drag draggable=true>dragged</span></p>"
    ));
    let (a, b) = (page.at(("a", 0, 0)), page.at(("a", 0, 3)));
    page.drag(a, b);
    let selected = r##"a#0,0 a#0,3 "one""##;
    page.events();
    for (id, count) in [
        ("l", 1),
        ("l", 3),
        ("bt", 1),
        ("drag", 2),
        ("n", 1),
        ("n", 2),
    ] {
        let at = page.at((id, 0, 2));
        page.press(at, count);
        assert_eq!(page.chosen(), selected, "a press on #{id}");
        assert!(!page.events().contains("selectstart"), "#{id}");
    }
}

#[test]
fn two_presses_take_the_word_and_three_the_paragraph() {
    let mut page = Page::new(&format!("{PAGE}<p id=z>last-word. A.B can't $5.50 x_y</p>"));
    for (at, text) in [
        (("a", 0, 5), r##"a#0,4 a#0,7 "two""##),
        (("z", 0, 1), r##"z#0,0 z#0,4 "last""##),
        (("z", 0, 4), r##"z#0,4 z#0,5 "-""##),
        (("z", 0, 12), r##"z#0,12 z#0,13 ".""##),
        (("z", 0, 17), r##"z#0,15 z#0,21 "can't ""##),
        (("z", 0, 21), r##"z#0,21 z#0,22 "$""##),
        (("z", 0, 24), r##"z#0,22 z#0,27 "5.50 ""##),
        (("z", 0, 28), r##"z#0,27 z#0,30 "x_y""##),
    ] {
        let point = page.at(at);
        page.press(point, 2);
        assert_eq!(page.chosen(), text, "{at:?}");
    }
    let at = page.at(("b", 0, 3));
    page.press(at, 3);
    assert_eq!(
        page.chosen(),
        r##"b#0,0 c,0 "second paragraph with a link in it\n\n""##
    );
    // A line of a block of breaks, with its break.
    let at = page.at(("c", 0, 3));
    page.press(at, 3);
    assert!(
        page.chosen().ends_with(r##""line one\n""##),
        "{}",
        page.chosen()
    );
}

#[test]
fn a_drag_from_a_word_goes_by_words_and_shift_keeps_to_them() {
    let mut page = Page::new(PAGE);
    let (two, bold) = (page.at(("a", 0, 5)), page.at(("a", 1, 7)));
    let engine = &mut page.0.engine;
    engine.pointer_down(two.0, two.1, Button::Primary, 1);
    engine.pointer_up(two.0, two.1, Button::Primary, 1);
    engine.pointer_down(two.0, two.1, Button::Primary, 2);
    engine.pointer_move(bold.0, bold.1);
    engine.pointer_up(bold.0, bold.1, Button::Primary, 2);
    assert_eq!(page.chosen(), r##"a#0,4 a#2,1 "two, three bold words ""##);
    page.press(two, 2);
    let end = page.at(("a", 1, 7));
    page.0.engine.set_modifiers(SHIFT);
    page.press(end, 1);
    page.0.engine.set_modifiers(Modifiers::default());
    assert_eq!(page.chosen(), r##"a#0,4 a#2,1 "two, three bold words ""##);
}

#[test]
fn shift_and_a_press_extend_from_where_it_began() {
    let mut page = Page::new(PAGE);
    let (a, b, before) = (
        page.at(("a", 0, 4)),
        page.at(("b", 0, 2)),
        page.at(("a", 0, 1)),
    );
    page.press(a, 1);
    page.0.engine.set_modifiers(SHIFT);
    page.press(b, 1);
    assert_eq!(
        page.chosen(),
        r##"a#0,4 b#0,2 "two, three bold words end.\n\nse""##
    );
    page.press(before, 1);
    assert_eq!(page.chosen(), r##"a#0,4 a#0,1 "ne ""##);
}

#[test]
fn the_keys_move_the_end_of_a_selection_that_is_not_empty() {
    let mut page = Page::new(PAGE);
    let (from, to) = (page.at(("a", 0, 2)), page.at(("a", 1, 1)));
    // From a caret alone nothing is selected.
    page.press(from, 1);
    page.key("ArrowRight", SHIFT);
    assert_eq!(page.chosen(), r##"a#0,2 a#0,2 """##);
    page.drag(from, to);
    page.events();
    for (key, modifiers, focus) in [
        ("ArrowRight", SHIFT, "b#0,2"),
        ("ArrowLeft", SHIFT, "b#0,1"),
        ("ArrowRight", WORD_SHIFT, "b#0,5"),
        ("ArrowRight", WORD_SHIFT, "a#2,1"),
        ("ArrowLeft", WORD_SHIFT, "b#0,5"),
        // The line's end, on macOS the document's.
        ("End", SHIFT, if MAC { "last#0,12" } else { "a#2,5" }),
        ("Home", SHIFT, "a#0,0"),
        ("ArrowDown", SHIFT, "b,0"),
        ("ArrowDown", SHIFT, "c,0"),
        ("ArrowUp", SHIFT, "b,0"),
        ("ArrowDown", WORD_SHIFT, "c,0"),
        ("End", WORD_SHIFT, "last#0,12"),
        ("Home", WORD_SHIFT, "a#0,0"),
    ] {
        page.key(key, modifiers);
        let chosen = page.chosen();
        let mut parts = chosen.split(' ');
        let got = (parts.next(), parts.next());
        assert_eq!(got, (Some("a#0,2"), Some(focus)), "after {key}");
        assert_eq!(page.events(), "keydown selectionchange", "{key}");
    }
    // Without Shift the arrows leave it.
    page.key("ArrowRight", Modifiers::default());
    assert_eq!(page.chosen(), r##"a#0,2 a#0,0 "on""##);
}

#[test]
fn select_all_takes_what_may_be_selected() {
    let mut page = Page::new(PAGE);
    page.events();
    assert_eq!(page.key("a", COMMAND), KeyOutcome::Taken);
    let all = "one two, three bold words end.\n\nsecond paragraph with a link in it\n\n\
               line one\nline two\n\nall of this\n\nthe last one";
    assert_eq!(page.chosen(), format!("a#0,0 last#0,12 {all:?}"));
    assert_eq!(page.events(), "keydown selectstart selectionchange");
    assert_eq!(page.0.engine.copy().as_deref(), Some(all));
    page.0.engine.run_classic(
        "for (const e of document.querySelectorAll('body, p')) e.style.userSelect = 'none'",
    );
    page.key("a", COMMAND);
    assert_eq!(page.chosen(), r#"none,0 none,0 """#);
}

#[test]
fn a_page_may_refuse_a_selection() {
    let mut page = Page::new(PAGE);
    page.0.engine.run_classic(
        "document.getElementById('a').addEventListener('selectstart', (e) => e.preventDefault()); \
         document.getElementById('b').addEventListener('mousedown', (e) => e.preventDefault());",
    );
    for id in ["a", "b"] {
        let (from, to) = (page.at((id, 0, 1)), page.at((id, 0, 5)));
        page.events();
        page.drag(from, to);
        assert_eq!(page.chosen(), r#"none,0 none,0 """#, "#{id}");
        // Refused, it is asked for again with each move.
        let asked = page.events().matches("selectstart").count();
        assert_eq!(asked, if id == "a" { 3 } else { 0 });
    }
}

#[test]
fn a_canvas_and_a_refused_press_leave_the_selection_and_the_focus() {
    let mut page = Page::new(
        "<style>body { margin: 20px; font: 20px/30px serif } canvas { display: block; \
         width: 100px; height: 60px }</style><p id=a>one two, three</p><canvas id=c></canvas>\
         <p id=b tabindex=0>refused</p><p id=d>four</p><script>\
         b.addEventListener('pointerdown', (e) => e.preventDefault());\
         const mid = (e) => { const r = e.getBoundingClientRect(); \
           return (r.x + 20) + ' ' + (r.y + r.height / 2); };</script>",
    );
    let from = page.at(("a", 0, 2));
    let to = page.at(("a", 0, 5));
    let mid = |page: &mut Page, id: &str| {
        let said = page.ask(&format!("mid({id})"));
        let (x, y) = said.split_once(' ').expect("two numbers");
        (x.parse().expect("a number"), y.parse().expect("a number"))
    };
    let (canvas, refused): ((f32, f32), (f32, f32)) = (mid(&mut page, "c"), mid(&mut page, "b"));
    let kept = r##"a#0,2 a#0,5 "e t""##;
    page.drag(from, to);
    assert_eq!(page.chosen(), kept);
    page.events();
    page.press(canvas, 1);
    page.drag(canvas, to);
    page.press(refused, 1);
    page.drag(refused, to);
    assert_eq!(page.chosen(), kept);
    assert!(!page.events().contains("select"));
    assert_eq!(page.ask("document.activeElement.localName"), "body");
}

#[test]
fn where_nothing_may_be_selected_no_selection_begins() {
    let mut page = Page::new("<details id=a></details><img><style>body { margin: 0 }</style>");
    page.drag((5.0, 5.0), (50.0, 50.0));
    page.press((100.0, 200.0), 1);
    assert_eq!(page.chosen(), r#"none,0 none,0 """#);
}

#[test]
fn selectionchange_comes_before_a_timer_set_after_the_change() {
    // The clock goes on between the change and the run's end.
    let mut page = Page::new("<p id=a>text</p>");
    page.0.engine.run_classic(
        "document.addEventListener('selectionchange', () => console.log('selectionchange')); \
         getSelection().setPosition(a, 0); setTimeout(() => console.log('timer')); \
         { const t = performance.now(); while (performance.now() < t + 20); }",
    );
    let lines = page.0.run_until(|lines| lines.len() >= 2);
    assert_eq!(lines, ["selectionchange", "timer"]);
}

#[test]
fn user_select_all_is_taken_whole() {
    let mut page = Page::new(PAGE);
    let (all, to) = (page.at(("all", 0, 5)), page.at(("last", 0, 3)));
    page.drag(all, to);
    assert_eq!(page.chosen(), r##"all#0,0 last#0,3 "all of this\n\nthe""##);
}

#[test]
fn a_word_begins_in_its_own_text() {
    let mut page = Page::new(
        "<body style='font: 20px/30px monospace'><p>see <b id=w>bold</b></p>\
         <p style='user-select: all'>all of <i id=t style='user-select: text'>this</i></p>",
    );
    for (id, chosen) in [
        ("w", r##"w#0,0 w#0,4 "bold""##),
        ("t", r##"t#0,0 t#0,4 "this""##),
    ] {
        let at = page.at((id, 0, 2));
        page.press(at, 2);
        assert_eq!(page.chosen(), chosen);
    }
}

#[test]
fn auto_inside_none_is_selected_only_from_elsewhere() {
    let mut page = Page::new(
        "<body style='font: 20px/30px monospace'><p id=a>before</p>\
         <p style='user-select: none'>not <b id=in style='user-select: auto'>this</b></p>\
         <p id=z>after</p>",
    );
    let (from, within, to) = (
        page.at(("a", 0, 0)),
        page.at(("in", 0, 2)),
        page.at(("z", 0, 5)),
    );
    page.press(within, 2);
    assert_eq!(page.chosen(), r##"none,0 none,0 """##);
    assert!(!page.events().contains("selectstart"));
    page.drag(from, to);
    assert_eq!(
        page.ask("getSelection().toString().includes('this')"),
        "true"
    );
}

#[test]
fn a_press_below_the_page_goes_to_its_last_text() {
    let mut page = Page::new(
        "<body style='font: 20px/30px monospace'><p id=a>one</p>\
         <textarea></textarea><p id=z>the last</p>",
    );
    page.press((600.0, 480.0), 1);
    assert_eq!(page.chosen(), r##"z#0,8 z#0,8 """##);
}

#[test]
fn a_selection_is_drawn_and_lasts_without_scripts() {
    let (mut tab, _) = scripted(
        "<style>body { margin: 0; font: 20px/30px serif } ::selection { background: #0f0 } \
         p { margin: 0 }</style><p>first words</p><style>em::selection { background: #f0f }</style>\
         <p><em>second words</em></p>",
        false,
    );
    // Whether a pixel of each `::selection` background is drawn.
    let backgrounds = |tab: &mut Tab| {
        let frame = tab.engine.frame(400, 200);
        // The last is the colour where no rule says one.
        [[0, 255, 0], [255, 0, 255], [51, 144, 255]]
            .map(|c| frame.chunks(4).any(|pixel| pixel[..3] == c))
    };
    assert_eq!(backgrounds(&mut tab), [false, false, false]);
    tab.engine.pointer_down(1.0, 15.0, Button::Primary, 1);
    tab.engine.pointer_move(300.0, 45.0);
    tab.engine.pointer_up(300.0, 45.0, Button::Primary, 1);
    assert_eq!(
        tab.engine.copy().as_deref(),
        Some("first words\n\nsecond words")
    );
    assert_eq!(backgrounds(&mut tab), [true, true, false]);
}

#[test]
fn a_selection_held_past_an_edge_scrolls() {
    let lines = "line<br>".repeat(60);
    let mut page = Page::new(&format!(
        "<!doctype html><style>body {{ margin: 0; font: 20px/30px serif }} \
         #s {{ height: 90px; overflow: auto }}</style><div id=s>{lines}</div><div id=p>{lines}</div>"
    ));
    let clock = std::sync::Arc::new(std::sync::Mutex::new(std::time::Duration::ZERO));
    let read = clock.clone();
    page.0.engine.set_clock(std::sync::Arc::new(move || {
        *read.lock().expect("the clock")
    }));
    let tops = |page: &mut Page| page.ask("document.getElementById('s').scrollTop + ' ' + scrollY");
    let held = |page: &mut Page, from: (f32, f32), to: (f32, f32)| {
        let engine = &mut page.0.engine;
        engine.pointer_down(from.0, from.1, Button::Primary, 1);
        engine.pointer_move(to.0, to.1);
        for _ in 0..4 {
            let due = page.0.engine.pull_due().expect("a pull is due");
            *clock.lock().expect("the clock") = due;
            page.0.engine.run_tasks();
            page.0.engine.frame_at(700, 500, FrameTime::at(due));
        }
        // Where the last of them glides to.
        let done = {
            let mut now = clock.lock().expect("the clock");
            *now += std::time::Duration::from_secs(2);
            *now
        };
        page.0.engine.frame_at(700, 500, FrameTime::at(done));
    };
    // Of a scroller in the page: the scroller, by how far past it is.
    held(&mut page, (5.0, 15.0), (5.0, 100.0));
    assert!(tops(&mut page).starts_with("40 "), "{}", tops(&mut page));
    page.0.engine.pointer_up(5.0, 100.0, Button::Primary, 1);
    assert_eq!(page.0.engine.pull_due(), None, "let go");
    // Of the page: the page.
    held(&mut page, (5.0, 200.0), (5.0, 530.0));
    assert!(tops(&mut page).ends_with(" 120"), "{}", tops(&mut page));
    // Held on, to its end: the last line in view is chosen, though the
    // page came to rest after the last pull.
    for _ in 0..200 {
        let Some(due) = page.0.engine.pull_due() else {
            break;
        };
        *clock.lock().expect("the clock") = due;
        page.0.engine.run_tasks();
        page.0.engine.frame_at(700, 500, FrameTime::at(due));
    }
    assert!(tops(&mut page).ends_with(" 1390"), "{}", tops(&mut page));
    page.0.engine.pointer_up(5.0, 530.0, Button::Primary, 1);
    let chosen = page.ask("getSelection().toString().split('\\n').length");
    assert_eq!(chosen, "57");
}

#[test]
fn a_selection_held_past_an_edge_scrolls_as_far_once_the_page_is_zoomed() {
    let lines = "line<br>".repeat(60);
    let mut page = Page::new(&format!(
        "<!doctype html><style>body {{ margin: 0; font: 20px/30px serif }}</style>{lines}"
    ));
    let clock = std::sync::Arc::new(std::sync::Mutex::new(std::time::Duration::ZERO));
    let read = clock.clone();
    page.0.engine.set_clock(std::sync::Arc::new(move || {
        *read.lock().expect("the clock")
    }));
    // Four pulls and the glide of the last: where the page is.
    let pulled = |page: &mut Page| {
        for _ in 0..4 {
            let due = page.0.engine.pull_due().expect("a pull is due");
            *clock.lock().expect("the clock") = due;
            page.0.engine.run_tasks();
            page.0.engine.frame_at(700, 500, FrameTime::at(due));
        }
        page.ask("innerHeight + ' ' + Math.round(scrollY)")
    };
    page.0.engine.pointer_down(5.0, 200.0, Button::Primary, 1);
    page.0.engine.pointer_move(5.0, 530.0);
    page.0.engine.set_preferences(Preferences {
        color_scheme: ColorScheme::Light,
        reduced_motion: true,
    });
    assert_eq!(pulled(&mut page), "500 120");
    // Twice as large under a pointer that stays: 30 of the window's
    // pixels past the edge, 15 of the page's.
    let url = page.0.engine.url().cloned().expect("it was loaded");
    let zooms = crate::zoom::Zooms::default();
    let zooms = std::sync::Arc::new(std::sync::Mutex::new(zooms));
    let zoom = crate::zoom::Zoom::of(200).expect("a step");
    let host = crate::zoom::key_of(&url);
    zooms.lock().expect("the zooms").set(&host, zoom);
    page.0.engine.share_zooms(zooms);
    assert_eq!(pulled(&mut page), "250 180");
    // What is drawn of it, the selection aside, is what a fresh engine
    // draws at that zoom, its scrollbar as wide as the window's.
    page.0.engine.pointer_up(5.0, 265.0, Button::Primary, 1);
    page.ask("getSelection().removeAllRanges()");
    let mut fresh = Tab::new().engine;
    crate::differential::compare_with_fresh(&mut page.0.engine, &mut fresh, 700, 500)
        .expect("the same");
}

/// Markup, and the text of all of it selected.
const WHOLE: &[(&str, &str)] = &[
    (r"<p>a</p><p>b</p>", "a\n\nb"),
    (r"<p class=m0>a</p><p class=m0>b</p>", "a\n\nb"),
    (r"<div>a</div><div>b</div>", "a\nb"),
    (r"<h1>a</h1><h2>b</h2><div>c</div>", "a\nb\nc"),
    (r"<h1 class=m0>a</h1><div>b</div>", "a\nb"),
    (r"<div>a</div><p>b</p><div>c</div>", "a\nb\n\nc"),
    (r"x<p>y</p>z", "x\ny\n\nz"),
    (r"<ul><li>a</li><li>b</li></ul>c", "a\nb\nc"),
    (
        r"<ol><li>a<ul><li>b</li></ul></li><li>c</li></ol>",
        "a\nb\nc",
    ),
    (
        r"<table><tr><td>a</td><td>b</td></tr><tr><td>c</td><td>d</td></tr></table>e",
        "a\tb\nc\td\ne",
    ),
    (
        r"<table><tr><td><p>a</p></td><td>b</td></tr></table>",
        "a\n\nb",
    ),
    (r"a<br>b<br><br>c", "a\nb\n\nc"),
    (r"a<br> b <br>c", "a\nb\nc"),
    (r"<div>a<br></div><div>b</div>", "a\nb"),
    (r"<div><br></div><div>b</div>", "\nb"),
    (
        r"<pre>a
  b
</pre><div>c</div>",
        "a\n  b\nc",
    ),
    (r"a <img width=5 height=5> b", "a  b"),
    (r"<p>a</p><img width=5 height=5><p>b</p>", "a\n\n\nb"),
    (r"<p>a</p><hr><p>b</p>", "a\n\nb"),
    (r"a<hr>b", "a\nb"),
    (r"a <span class=ib> b </span> c", "a b c"),
    (r"a<span class=ib><div>b</div></span>c", "a\nb\nc"),
    (r"a <button>b</button> c", "a b c"),
    (r"a <select><option>o1<option>o2</select> c", "a  c"),
    (r"a <input value=v> c", "a  c"),
    (r"<p>a</p><textarea>t</textarea><p>b</p>", "a\n\n\nb"),
    (r"<div>a</div><textarea>t</textarea><div>b</div>", "a\n\nb"),
    (r#"a<span style="display:none">b</span>c"#, "ac"),
    (r#"a <span style="visibility:hidden">b</span> c"#, "a  c"),
    (r"<div class=up>ab <b>c</b></div>", "AB C"),
    (r"<div class=cap>ab cd</div>", "Ab Cd"),
    (r"a&nbsp; b", "a\u{a0} b"),
    (r"<blockquote><p>a</p></blockquote><p>b</p>", "a\n\nb"),
    (r"<div><div>a</div></div><div>b</div>", "a\nb"),
    (r"<section><p>a</p></section>b", "a\n\nb"),
    (r"<div>a</div>   <div></div><div>b</div>", "a\nb"),
    (
        r#"<div style="display:flex"><span>a</span><span>b</span></div>c"#,
        "a\nb\nc",
    ),
    (r"<dl><dt>a<dd>b</dl>c", "a\nb\nc"),
    (r"<p>a <b>b </b> c</p>", "a b c"),
    (r"<p> a <!-- x --> b </p>", "a b"),
    (r"<p>a</p><p></p><p>b</p>", "a\n\nb"),
    (r"<p>a</p><p>&nbsp;</p><p>b</p>", "a\n\n\u{a0}\n\nb"),
    (r"<fieldset><legend>l</legend>a</fieldset>b", "l\na\nb"),
    (r"<details open><summary>s</summary>a</details>b", "s\na\nb"),
    (r"<ruby>a<rt>b</rt></ruby>c", "abc"),
    (r"<p>a</p>", "a"),
    (r"<div>a</div>", "a"),
    (r"a", "a"),
    (r"a ", "a"),
    (r"<p>a<br></p><p>b</p>", "a\n\nb"),
    (r"<p><br></p><p>b</p>", "\nb"),
    (r"<p>a</p><p><br></p><p>b</p>", "a\n\n\n\nb"),
    (r"<div>a</div><div><br></div><div>b</div>", "a\n\nb"),
    (r"<div>a</div><p><br></p><div>b</div>", "a\n\n\nb"),
    (
        r"<p>a</p><p><img width=5 height=5></p><p>b</p>",
        "a\n\n\n\nb",
    ),
    (
        r"<div>a</div><div><img width=5 height=5></div><div>b</div>",
        "a\n\nb",
    ),
    (r"<img width=5 height=5><p>b</p>", "\nb"),
    (r"<p><img width=5 height=5></p><p>b</p>", "\nb"),
    (r"<div><p>a</p></div><div><p>b</p></div>", "a\n\nb"),
    (r"<ul><li><p>a</p></li><li><p>b</p></li></ul>", "a\n\nb"),
    (r"a <span class=no>b</span> c", "a  c"),
    (r"a <img class=no width=5 height=5> c", "a  c"),
    (r"<p>a</p><p class=no>x</p><p>b</p>", "a\n\n\nb"),
    (r"<div>a</div><div class=no>x</div><div>b</div>", "a\nb"),
    (r"a<br class=no>b", "ab"),
    (r"a <br><br> b", "a\n\nb"),
    (r"<b>a </b> <i> b</i>", "a b"),
    (r"a <span class=ib></span> b", "a  b"),
    (r"a<span class=ib> b</span>", "ab"),
    (r"<p>a</p> <p>b</p> c", "a\n\nb\n\nc"),
    (
        r#"<div style="white-space:pre-wrap">a 
 b </div>c"#,
        "a \n b \nc",
    ),
    (
        r#"<div style="white-space:pre-line">a 
 b </div>c"#,
        "a\nb\nc",
    ),
    (r"<p>a<!-- --></p><!-- --><p>b</p>", "a\n\nb"),
    (r#"<div style="position:absolute">a</div>b"#, "ab"),
    (r#"<span style="float:left">a</span>b"#, "ab"),
    (r"a<video width=5 height=5></video>b", "ab"),
    (r"a&shy;b&#8203;c", "a\u{ad}b\u{200b}c"),
    (r"a<wbr>b", "ab"),
    (
        r#"<div style="content-visibility:hidden;height:9px">a</div>b"#,
        "b",
    ),
];

/// Markup, two places in it, and the text between them. A place is a
/// text node by its number, `box` around it all, a child of it as `p1`,
/// the second list item, or the text after the box; and an offset.
const PARTS: &[(&str, &str, &str)] = &[
    (r"<p>ab</p><p>cd</p>", "0,2 1,1", "\nc"),
    (r"<p>ab</p><p>cd</p>", "0,1 1,0", "b\n\n"),
    (r"<p>ab</p><p>cd</p>", "0,0 0,2", "ab"),
    (r"<p>ab</p><p>cd</p>", "0,0 p1,0", "ab\n\n"),
    (r"<div>ab</div><div>cd</div>", "0,0 p1,0", "ab\n"),
    (r"<div>ab</div><div>cd</div>", "0,2 1,1", "\nc"),
    (r"<div>ab</div><div>cd</div>", "0,2 1,0", "\n"),
    (r"<p>ab</p><p>cd</p>", "0,2 1,0", "\n"),
    (r"<p>ab</p><p>cd</p>", "0,0 box,1", "ab\n\n"),
    (r"ab<br>cd", "0,2 1,1", "\nc"),
    (r"ab<br>cd", "0,0 1,0", "ab\n"),
    (r"ab <b>cd</b> ef", "0,0 0,3", "ab "),
    (r"ab <b>cd</b> ef", "0,2 1,1", " c"),
    (r"ab <b>cd</b> ef", "1,0 2,1", "cd "),
    (r"ab <b>cd</b> ef", "0,3 2,0", "cd"),
    (r"ab   cd", "0,0 0,4", "ab "),
    (r"ab   cd", "0,4 0,6", "c"),
    (r"<p>ab </p><p>cd</p>", "0,0 0,3", "ab"),
    (
        r"<table><tr><td>a</td><td>b</td></tr></table>",
        "0,1 1,1",
        "\tb",
    ),
    (
        r"<table><tr><td>a</td><td>b</td></tr></table>",
        "0,0 1,0",
        "a\t",
    ),
    (r"<ul><li>a</li><li>b</li></ul>", "0,0 li1,0", "a\n"),
    (
        r"<p>a</p><img width=5 height=5><p>b</p>",
        "0,0 box,1",
        "a\n\n",
    ),
    (
        r"<p>a</p><img width=5 height=5><p>b</p>",
        "0,0 box,2",
        "a\n\n",
    ),
    (
        r"<div>a</div><img width=5 height=5><div>b</div>",
        "0,0 1,1",
        "a\n\nb",
    ),
    (r"<p>ab</p><p>cd</p>", "0,0 p0,1", "ab"),
    (r"<div>ab</div><div>cd</div>", "0,0 p0,1", "ab"),
    (r"<p>ab</p><p>cd</p>", "p0,1 1,1", "\nc"),
    (r"<p>ab</p><p>cd</p>", "box,1 1,1", "c"),
    (r"<p>ab</p><p>cd</p>", "box,0 1,1", "ab\n\nc"),
    (r"<p>ab</p>", "0,0 after,0", "ab\n\n"),
    (r"<p>ab</p>", "0,0 after,2", "ab\n\nta"),
    (r"a<br>b", "0,0 box,1", "a"),
    (r"a<br>b", "0,0 box,2", "a\n"),
    (r"a<br>b", "0,1 box,2", "\n"),
    (r"a<br>b", "box,1 1,1", "\nb"),
    (r"<p>ab </p><p> cd</p>", "0,0 1,1", "ab\n\n"),
    (r"<p>ab </p><p> cd</p>", "0,2 1,2", "\nc"),
    (r"ab <img width=5 height=5> cd", "0,0 0,3", "ab "),
    (r"ab <img width=5 height=5> cd", "0,0 box,2", "ab "),
    (r"ab <img width=5 height=5> cd", "box,1 1,1", " "),
    (r"ab <img width=5 height=5> cd", "box,2 1,1", " "),
    (r"ab <br> cd", "0,0 0,3", "ab"),
    (r"a<br><br>b", "0,0 box,2", "a\n"),
    (r"<p>a</p><p><br></p><p>b</p>", "0,0 p1,0", "a\n\n"),
    (r"<p>a</p><p><br></p><p>b</p>", "p1,0 1,1", "\nb"),
    (r"x <b> y</b>", "0,1 1,2", " y"),
    (r"x <b> y</b>", "1,0 1,2", "y"),
    (r"<b>x</b> y", "1,0 1,2", " y"),
    (r"<b>x</b> y", "1,1 1,2", "y"),
];

#[test]
fn a_selections_text_is_the_reference_browsers() {
    let mut page = Page::new(
        "<!doctype html><style>body { font: 16px/20px monospace; width: 600px } .m0 { margin: 0 } \
         .ib { display: inline-block } .up { text-transform: uppercase } \
         .cap { text-transform: capitalize } .no { user-select: none }</style>\
         <div id=box></div><div id=after>tail</div><script>\
         const box = document.getElementById('box');\
         const place = (said) => { const [name, offset] = said.split(',');\
           const texts = document.createTreeWalker(box, 4);\
           let node = name === 'box' ? box : name[0] === 'p' ? box.children[+name.slice(1)]\
             : name === 'li1' ? box.querySelectorAll('li')[1]\
             : name === 'after' ? document.getElementById('after').firstChild : null;\
           if (node === null) { for (let n = 0; n <= +name; n++) texts.nextNode(); node = texts.currentNode; }\
           return [node, +offset]; };\
         const said = (html, places) => { box.innerHTML = html;\
           if (places) getSelection().setBaseAndExtent(...places.split(' ').flatMap(place));\
           else getSelection().selectAllChildren(box);\
           return JSON.stringify(getSelection().toString()); };</script>",
    );
    let mut wrong = Vec::new();
    let whole = WHOLE.iter().map(|&(html, text)| (html, "", text));
    for (html, places, text) in whole.chain(PARTS.iter().copied()) {
        let said = page.ask(&format!("said({html:?}, {places:?})"));
        // As a script writes it.
        let text = page.ask(&format!("JSON.stringify(\"{}\")", text.escape_unicode()));
        if said != text {
            wrong.push(format!("{html} {places}: {said}, not {text}"));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// What is painted behind selected text, by columns: a page, what is
/// selected of its `#t`, and the bands expected, each its line, its left
/// edge and its right, as the reference browser paints them.
const BANDS: &[(&str, &str, &str, &str)] = &[
    (
        "the spaces between words",
        "<div id=t>one two  three</div>",
        "all()",
        "[[0, 0, box(0, 0, 14).right]]",
    ),
    (
        "a part of a word up to past a space",
        "<div id=t>one two three</div>",
        "part(0, 2, 0, 8)",
        "[[0, box(0, 2, 3).left, box(0, 8, 9).left]]",
    ),
    (
        "spaces around elements",
        "<div id=t>one <b>two</b> <i>three</i> four</div>",
        "all()",
        "[[0, 0, box(4, 0, 5).right]]",
    ),
    (
        "a space at the end of an element",
        "<div id=t><i>one </i>two</div>",
        "all()",
        "[[0, 0, box(1, 0, 3).right]]",
    ),
    (
        "a space with nothing selected after it",
        "<div id=t>one <b>two</b> three</div>",
        "part(0, 0, 0, 4)",
        "[[0, 0, box(1, 0, 1).left]]",
    ),
    (
        "a line that broke at a space, justified",
        "<div id=t style='text-align: justify'>one two three four five six seven eight nine ten</div>",
        "all()",
        "[[0, 0, 300 + space()], [1, 0, last()]]",
    ),
    (
        "a line broken by the page",
        "<div id=t>before<br>after it</div>",
        "all()",
        "[[0, 0, box(0, 0, 6).right + space()], [1, 0, box(1, 0, 8).right]]",
    ),
    (
        "paragraphs",
        "<div id=t><p>first line</p><p>second</p></div>",
        "all()",
        "[[0, 0, box(0, 0, 10).right + space()], [1, 0, box(1, 0, 6).right]]",
    ),
    (
        "cells",
        "<table id=t cellpadding=0 style='border-spacing: 20px 0'><tr><td>a cell </td><td>two</td></tr></table>",
        "all()",
        "[[0, box(0, 0, 1).left, box(0, 0, 6).right + space()], \
          [0, box(1, 0, 1).left, box(1, 0, 3).right]]",
    ),
    (
        "from right to left",
        "<div id=t dir=rtl>\u{5d0}\u{5d1} \u{5d2}\u{5d3} \u{5d4}\u{5d5}</div>",
        "all()",
        "[[0, box(0, 0, 8).left, 300]]",
    ),
    (
        "padding beside spaces",
        "<div id=t>one <code style='padding: 0 10px'>two</code> three</div>",
        "all()",
        "[[0, 0, box(0, 0, 3).right + space()], [0, box(1, 0, 1).left, box(1, 0, 3).right], \
          [0, box(2, 1, 2).left - space(), box(2, 1, 6).right]]",
    ),
    (
        "what can't be selected",
        "<div id=t>one <span style='user-select: none'>two</span> three</div>",
        "all()",
        "[[0, 0, box(1, 0, 1).left], [0, box(1, 0, 3).right, box(2, 1, 6).right]]",
    ),
    (
        "a box on the line",
        "<div id=t>one <span style='display: inline-block'>two</span> three</div>",
        "all()",
        "[[0, 0, box(2, 1, 6).right]]",
    ),
    (
        "a highlight, which ends with its line's text",
        "<div id=t><p>first line</p><p>second one</p></div>",
        "mark()",
        "[[0, 0, box(0, 0, 10).right], [1, 0, box(1, 0, 10).right]]",
    ),
];

#[test]
fn a_text_shortened_as_it_is_pressed_is_selected_no_further_than_it_goes() {
    // The second press of two finds the text whole and the script then
    // takes most of it away, as the first of one does.
    for (count, left) in [(1, ""), (2, ""), (1, "one"), (2, "one"), (3, "one")] {
        let mut page = Page::new(PAGE);
        page.ask(&format!(
            "document.addEventListener('selectstart', () => {{ \
             if (++window.starts === {count}) text('a', 0).data = '{left}'; }}), window.starts = 0"
        ));
        let at = page.at(("a", 0, 10));
        page.press(at, count);
        let whole = "(() => { const s = getSelection(); \
             return [[s.anchorNode, s.anchorOffset], [s.focusNode, s.focusOffset]].every(([n, o]) => \
             n === null || o <= (n.data ?? n.childNodes).length); })()";
        let said = [page.ask("window.starts"), page.ask(whole)];
        assert_eq!(
            said,
            [count.to_string(), "true".to_owned()],
            "{count}, {left:?}"
        );
        // And a drag from there.
        let to = page.at(("b", 0, 3));
        page.drag(at, to);
        page.0.engine.frame(700, 500);
        assert_eq!(page.ask(whole), "true", "dragged: {count}, {left:?}");
    }
}

#[test]
fn the_spaces_of_selected_text_are_painted_with_it() {
    let mut wrong = Vec::new();
    for (what, html, choose, expected) in BANDS {
        let mut page = Page::new(&format!(
            "<!doctype html><meta charset=utf-8><style>\
             body {{ margin: 0; font: 20px/30px serif; width: 300px }} p {{ margin: 0 }}\
             ::selection, ::highlight(h) {{ background: #00f; color: #fff }}\
             #w {{ position: absolute; top: 200px; white-space: pre }}</style>{html}<div id=w>a b</div>\
             <script>const box = (n, a, b) => {{ const r = document.createRange(); \
             r.setStart(text('t', n), a); r.setEnd(text('t', n), b); return r.getBoundingClientRect(); }};\
             const space = () => {{ const r = document.createRange(), t = text('w', 0); \
             r.setStart(t, 1); r.setEnd(t, 2); return r.getBoundingClientRect().width; }};\
             const last = () => {{ const r = document.createRange(); r.selectNodeContents(t); \
             return [...r.getClientRects()].pop().right; }};\
             const all = () => getSelection().selectAllChildren(t);\
             const part = (n, a, m, b) => getSelection().setBaseAndExtent(text('t', n), a, text('t', m), b);\
             const mark = () => {{ const r = document.createRange(); r.selectNodeContents(t); \
             CSS.highlights.set('h', new Highlight(r)); }};</script>"
        ));
        // At a scale of 1.25 or 1.5 the words' edges lie within pixels.
        for scale in [1.0, 1.25, 1.5_f32] {
            let (width, height) = ((700.0 * scale) as usize, (500.0 * scale) as usize);
            page.0.engine.set_scale_factor(scale);
            page.0.engine.frame(width as u32, height as u32);
            page.ask(choose);
            let said = page.ask(&format!("({expected}).flat().join(' ')"));
            let numbers: Vec<f32> = said
                .split(' ')
                .map(|n| n.parse().unwrap_or_else(|_| panic!("{what}: {said}")))
                .collect();
            let frame = page.0.engine.frame(width as u32, height as u32);
            let blue = |x: usize, y: usize| frame[(y * width + x) * 4..][..3] == [0, 0, 255];
            let mut found: Vec<(usize, usize, usize)> = Vec::new();
            // A line's first row: the one its edge is nearest, a half to the
            // later, as the reference browser draws a selection (0 to 37 at 1.25).
            let row = |line: usize| (line as f32 * 30.0 * scale).round() as usize;
            for line in 0..4 {
                let rows = row(line)..row(line + 1);
                for x in (0..width).filter(|&x| rows.clone().any(|y| blue(x, y))) {
                    match found.last_mut() {
                        Some((l, _, end)) if *l == line && *end == x => *end = x + 1,
                        _ => found.push((line, x, x + 1)),
                    }
                }
            }
            let as_expected = found.len() * 3 == numbers.len()
                && found.iter().zip(numbers.chunks(3)).all(|(band, n)| {
                    band.0 as f32 == n[0]
                        && (band.1 as f32 - n[1] * scale).abs() <= 2.0
                        && (band.2 as f32 - n[2] * scale).abs() <= 2.0
                });
            if !as_expected {
                wrong.push(format!("{what} at {scale}: {found:?}, not {numbers:?}"));
            }
        }
    }
    assert!(wrong.is_empty(), "\n{}", wrong.join("\n"));
}

#[test]
fn a_text_field_that_takes_the_focus_takes_the_selection() {
    let page = "<!doctype html><style>body { margin: 0; font: 20px/30px serif } p { margin: 0 }\
        ::selection { background: #00f }\
        textarea, input, button { display: block; margin: 0; height: 30px; box-sizing: border-box }</style>\
        <p id=p>one two</p><textarea id=t>a box</textarea><input id=i value=field>\
        <input id=c type=checkbox><button id=b>go</button><div id=h></div>\
        <script>const all = () => getSelection().selectAllChildren(p);\
        const inner = () => { const s = h.attachShadow({ mode: 'closed' }); \
        s.innerHTML = '<input>'; s.firstChild.focus(); };</script>";
    let at = |n: u32| format!("body,{n} body,{n} \"\"");
    // Whether the page's text is painted as selected.
    let painted = |page: &mut Page| {
        let frame = page.0.engine.frame(700, 500);
        let line = &frame[..700 * 30 * 4];
        line.chunks(4).any(|pixel| pixel[..3] == [0, 0, 255])
    };
    let whole = "p,0 p,1 \"one two\"".to_owned();
    for (does, expected) in [
        ("t.focus()", at(1)),
        ("t.focus(); t.select()", at(1)),
        ("i.focus()", at(2)),
        ("i.setSelectionRange(1, 2)", whole.clone()),
        ("c.focus()", whole.clone()),
        ("b.focus()", whole.clone()),
        ("t.focus(); all()", whole.clone()),
        ("t.focus(); all(); t.setSelectionRange(1, 2)", at(1)),
        // Of a field in a shadow tree, the page is told of the host.
        ("inner()", at(5)),
    ] {
        let mut page = Page::new(page);
        page.ask("all()");
        assert!(painted(&mut page), "before {does}");
        page.ask(&format!("(() => {{ {does} }})()"));
        assert_eq!(page.chosen(), expected, "{does}");
        assert_eq!(painted(&mut page), expected == whole, "{does}");
    }
    // By a press; one on a checkbox leaves the selection alone.
    let mut page = Page::new(page);
    for (y, expected) in [(105.0, whole.clone()), (45.0, at(1)), (75.0, at(2))] {
        page.ask("(document.activeElement.blur(), all())");
        assert!(painted(&mut page), "before a press at {y}");
        page.press((8.0, y), 1);
        assert_eq!(page.chosen(), expected, "a press at {y}");
        assert_eq!(painted(&mut page), expected == whole, "a press at {y}");
    }
}

/// Scrolls are there at once.
const STILL: Preferences = Preferences {
    color_scheme: ColorScheme::Light,
    reduced_motion: true,
};

/// A page several windows long, its texts not in the order they stand in:
/// a float and columns beside others, a text longer than the window, a
/// table, a list, and what is not shown or not to be selected between.
fn long_page() -> String {
    let words = "some words of a paragraph that goes on over several lines of the page ";
    let mut page = String::from(
        "<!doctype html><meta charset=utf-8><style>\
         body { margin: 10px; font: 16px/20px serif; width: 560px }\
         .f { float: left; width: 120px } .c { columns: 2 } .n { user-select: none }\
         .h { display: none } td { padding: 4px; border: 1px solid }\
         ::selection { background: #00f; color: #ff0 }</style>",
    );
    for i in 0..6 {
        page += &format!(
            "<div class=f>aside {i} <b>bold</b> <i>slanted</i></div>\
             <p id=p{i}>{i} {words}<b>and bold</b> <i>and slanted</i> {}</p>\n\
             <p class=h>not shown</p><p class=n>not to be selected {i}</p>\
             <div class=c><p>{words}</p><p>{words}</p></div>\
             <table><tr><td>one<td>two {i}<tr><td><td>four</table>\
             <ul><li>first<li><span>second</span> <span>item</span></ul><div style='height: 90px'></div>",
            words.repeat(if i == 3 { 30 } else { 2 })
        );
    }
    page + "<pre>one\n\n  two\nthree</pre>"
}

#[test]
fn what_is_selected_is_painted_the_same_however_much_of_the_page_is_near() {
    let mut page = Page::new(&long_page());
    page.0.engine.set_preferences(STILL);
    page.0.engine.set_scale_factor(1.0);
    page.0.engine.frame(600, 200);
    let tall = page.ask("document.documentElement.scrollHeight");
    let tall: u32 = tall.parse().expect("a height");
    assert!(tall > 2000, "{tall}");
    for choose in [
        "getSelection().selectAllChildren(document.body)",
        "getSelection().setBaseAndExtent(p1.firstChild, 5, p4.lastChild, 9)",
        "getSelection().setBaseAndExtent(p3.lastChild, 1600, p3.lastChild, 40)",
    ] {
        page.ask(choose);
        let whole = page.0.engine.frame(600, tall);
        let row = 600 * 4;
        let selected = whole.chunks(4).filter(|p| p[..3] == [0, 0, 255]).count();
        assert!(selected > 5000, "{choose}: {selected}");
        for y in (0..tall - 200).step_by(130) {
            page.0.engine.frame(600, 200);
            page.0.engine.scroll_to(y as f32);
            let part = page.0.engine.frame(600, 200);
            let at = y as usize * row;
            // The bar at the right edge aside.
            let same = (0..200).all(|r| {
                let (a, b) = (r * row, at + r * row);
                part[a..a + 580 * 4] == whole[b..b + 580 * 4]
            });
            assert!(same, "{choose}, from {y} on");
        }
    }
}

#[test]
fn a_drag_ends_at_the_same_place_however_much_of_the_page_is_near() {
    for count in [1, 2, 3] {
        let mut page = Page::new(&long_page());
        page.0.engine.set_preferences(STILL);
        page.0.engine.frame(600, 200);
        let tall = page.ask("document.documentElement.scrollHeight");
        let tall: u32 = tall.parse().expect("a height");
        let mut found: Vec<Vec<String>> = Vec::new();
        for near in [false, true] {
            page.0.engine.frame(600, if near { 200 } else { tall });
            page.0.engine.scroll_to(0.0);
            page.ask("getSelection().empty()");
            let from = page.at(("p0", 0, 9));
            for n in 1..=count {
                page.0
                    .engine
                    .pointer_down(from.0, from.1, Button::Primary, n);
                if n < count {
                    page.0.engine.pointer_up(from.0, from.1, Button::Primary, n);
                }
            }
            let mut ends = Vec::new();
            for step in 0..60 {
                let (x, y) = ((step * 97 % 590) as f32, (step * 45) as f32);
                let mut at = y;
                if near {
                    page.0.engine.scroll_to((y - 100.0).max(0.0));
                    page.0.engine.frame(600, 200);
                    at = y - page.0.engine.scroll_y();
                }
                page.0.engine.pointer_move(x, at);
                ends.push(format!(
                    "{x},{y}: {}",
                    page.ask(
                        "(() => { const s = getSelection(); return where(s.anchorNode) + ',' + \
                     s.anchorOffset + ' ' + where(s.focusNode) + ',' + s.focusOffset; })()",
                    )
                ));
            }
            page.0.engine.pointer_up(0.0, 0.0, Button::Primary, count);
            found.push(ends);
        }
        assert!(
            found[0]
                .iter()
                .collect::<std::collections::HashSet<_>>()
                .len()
                > 30
        );
        let wrong: Vec<_> = found[0]
            .iter()
            .zip(&found[1])
            .filter(|(a, b)| a != b)
            .collect();
        assert!(wrong.is_empty(), "{count} presses: {wrong:#?}");
    }
}
