//! The edits of [`super::Edit`] on small editable boxes, each beside what
//! the reference browser made of the same (version 159, December 2026):
//! a place is the path of a node in the box, by child numbers, and an
//! offset in it.

use dom::{Boundary, Document, NodeId};

use super::Edit;
use crate::testing::*;

/// How white space is kept; what is done, with what text, `_` a space;
/// the box before, the range it is done to, the box after, the caret.
type Row = (
    &'static str,
    &'static str,
    &'static str,
    &'static str,
    &'static str,
    &'static str,
    &'static str,
    &'static str,
);

#[rustfmt::skip]
const ROWS: &[Row] = &[
    ("normal", "text", "c", "ab<div><br></div>", "1,0", "1,0", "ab<div>c</div>", "1.0,1"),
    ("normal", "line", "", "ab<div>c</div>", "1.0,1", "1.0,1", "ab<div>c<br><br></div>", "1,2"),
    ("normal", "text", "d", "ab<div>c<br><br></div>", "1,2", "1,2", "ab<div>c<br>d</div>", "1.2,1"),
    ("normal", "delete", "", "ab<div>c<br>d</div>", "1.2,0", "1.2,1", "ab<div>c<br><br></div>", "1,2"),
    ("normal", "delete", "", "ab<div>c<br><br></div>", "1,1", "1,2", "ab<div>c<br></div>", "1.0,1"),
    ("normal", "delete", "", "ab<div>c<br></div>", "1.0,0", "1.0,1", "ab<div><br></div>", "1,0"),
    ("normal", "delete", "", "ab<div><br></div>", "0,2", "1,0", "ab", "0,2"),
    ("normal", "delete", "", "ab", "0,1", "0,2", "a", "0,1"),
    ("normal", "delete", "", "a", "0,0", "0,1", "<br>", ",0"),
    ("normal", "delete", "", "<br>", ",0", ",0", "<br>", ",0"),
    ("normal", "text", "x", "<p>hi</p><p><br></p>", "1,0", "1,0", "<p>hi</p><p>x</p>", "1.0,1"),
    ("normal", "delete", "", "<p>hi</p><p>x</p>", "1.0,0", "1.0,1", "<p>hi</p><p><br></p>", "1,0"),
    ("normal", "delete", "", "<p>hi</p><p><br></p>", "0.0,2", "1,0", "<p>hi</p>", "0.0,2"),
    ("normal", "paragraph", "", "<p>hi</p>", "0.0,2", "0.0,2", "<p>hi</p><p><br></p>", "1,0"),
    ("normal", "paragraph", "", "<p>hi</p><p><br></p>", "1,0", "1,0", "<p>hi</p><p><br></p><p><br></p>", "2,0"),
    ("normal", "text", "y", "<p>hi</p><p><br></p><p><br></p>", "2,0", "2,0", "<p>hi</p><p><br></p><p>y</p>", "2.0,1"),
    ("normal", "paragraph", "", "<p>onetwo</p>", "0.0,3", "0.0,3", "<p>one</p><p>two</p>", "1.0,0"),
    ("normal", "delete", "", "<p>one</p><p>two</p>", "0.0,3", "1,0", "<p>onetwo</p>", "0.0,3"),
    ("normal", "delete", "", "<p>onetwo</p>", "0.0,3", "0.0,4", "<p>onewo</p>", "0.0,3"),
    ("normal", "line", "", "<p>onewo</p>", "0.0,3", "0.0,3", "<p>one<br>wo</p>", "0.2,0"),
    ("normal", "delete", "", "<p>one<br>wo</p>", "0,1", "0,2", "<p>onewo</p>", "0.0,3"),
    ("normal", "text", "-", "<p>onetwo</p>", "0.0,3", "0.0,3", "<p>one-two</p>", "0.0,4"),
    ("normal", "text", "x", "<p>one</p><p>two</p>", "0.0,1", "1.0,1", "<p>oxwo</p>", "0.0,2"),
    ("normal", "delete", "", "<p>one</p><p>two</p>", "0.0,1", "1.0,1", "<p>owo</p>", "0.0,1"),
    ("normal", "paragraph", "", "<p>one</p><p>mid</p><p>two</p>", "0.0,1", "2.0,1", "<p>o</p><p>wo</p>", "1.0,0"),
    ("normal", "delete", "", "<p>one two  three</p>", "0.0,9", "0.0,14", "<p>one two&nbsp;</p>", "0.0,8"),
    ("normal", "delete", "", "<p>one two&nbsp;</p>", "0.0,4", "0.0,8", "<p>one&nbsp;</p>", "0.0,4"),
    ("normal", "delete", "", "<p>one&nbsp;</p>", "0.0,0", "0.0,4", "<p><br></p>", "0,0"),
    ("normal", "delete", "", "<p>one two three</p>", "0.0,0", "0.0,4", "<p>two three</p>", "0.0,0"),
    ("normal", "delete", "", "<p>two three</p>", "0.0,0", "0.0,4", "<p>three</p>", "0.0,0"),
    ("normal", "text", "_", "<p>ab</p>", "0.0,1", "0.0,1", "<p>a b</p>", "0.0,2"),
    ("normal", "text", "_", "<p>a b</p>", "0.0,2", "0.0,2", "<p>a&nbsp; b</p>", "0.0,3"),
    ("normal", "text", "c", "<p>a&nbsp; b</p>", "0.0,3", "0.0,3", "<p>a&nbsp; cb</p>", "0.0,4"),
    ("normal", "text", "_", "<p>a&nbsp; cb</p>", "0.0,4", "0.0,4", "<p>a&nbsp; c b</p>", "0.0,5"),
    ("normal", "delete", "", "<p>a&nbsp; c b</p>", "0.0,4", "0.0,5", "<p>a&nbsp; cb</p>", "0.0,4"),
    ("normal", "delete", "", "<p>a&nbsp; cb</p>", "0.0,3", "0.0,4", "<p>a&nbsp; b</p>", "0.0,3"),
    ("normal", "text", "_", "<p>a</p>", "0.0,1", "0.0,1", "<p>a&nbsp;</p>", "0.0,2"),
    ("normal", "text", "b", "<p>a&nbsp;</p>", "0.0,2", "0.0,2", "<p>a b</p>", "0.0,3"),
    ("normal", "text", "_", "<p>a b</p>", "0.0,3", "0.0,3", "<p>a b&nbsp;</p>", "0.0,4"),
    ("normal", "text", "_", "<p>a b&nbsp;</p>", "0.0,4", "0.0,4", "<p>a b&nbsp;&nbsp;</p>", "0.0,5"),
    ("normal", "text", "_", "<p>a b&nbsp;&nbsp;</p>", "0.0,5", "0.0,5", "<p>a b&nbsp; &nbsp;</p>", "0.0,6"),
    ("normal", "text", "c", "<p>a b&nbsp; &nbsp;</p>", "0.0,6", "0.0,6", "<p>a b&nbsp; &nbsp;c</p>", "0.0,7"),
    ("normal", "text", "_", "<p>a</p>", "0.0,0", "0.0,0", "<p>&nbsp;a</p>", "0.0,1"),
    ("normal", "text", "_", "<p>&nbsp;a</p>", "0.0,1", "0.0,1", "<p>&nbsp; a</p>", "0.0,2"),
    ("normal", "text", "x", "<p>one <b>bold</b> end</p>", "0.1.0,4", "0.1.0,4", "<p>one <b>boldx</b> end</p>", "0.1.0,5"),
    ("normal", "text", "y", "<p>one <b>boldx</b> end</p>", "0.2,1", "0.2,1", "<p>one <b>boldx</b>&nbsp;yend</p>", "0.2,2"),
    ("normal", "text", "z", "<p>one <b>boldx</b>&nbsp;yend</p>", "0.0,0", "0.0,0", "<p>zone <b>boldx</b>&nbsp;yend</p>", "0.0,1"),
    ("normal", "text", "w", "<p>zone <b>boldx</b>&nbsp;yend</p>", "0.2,5", "0.2,5", "<p>zone <b>boldx</b>&nbsp;yendw</p>", "0.2,6"),
    ("normal", "text", "x", "<p>one <b>bold</b> end</p>", "0.0,4", "0.0,4", "<p>one x<b>bold</b> end</p>", "0.0,5"),
    ("normal", "text", "y", "<p>one x<b>bold</b> end</p>", "0.0,4", "0.0,4", "<p>one yx<b>bold</b> end</p>", "0.0,5"),
    ("normal", "delete", "", "<p>one <b>b</b> end</p>", "0.1.0,0", "0.1.0,1", "<p>one &nbsp;end</p>", "0.0,4"),
    ("normal", "text", "x", "<p><b>bold</b></p>", "0.0.0,0", "0.0.0,4", "<p><b>x</b></p>", "0.0.0,1"),
    ("normal", "delete", "", "<p><b>x</b></p>", "0.0.0,0", "0.0.0,1", "<p><br></p>", "0,0"),
    ("normal", "text", "x", "<p>one <a href=\"#\">link</a></p>", "0.1.0,4", "0.1.0,4", "<p>one <a href=\"#\">link</a>x</p>", "0.2,1"),
    ("normal", "paragraph", "", "<ul><li>one</li></ul>", "0.0.0,3", "0.0.0,3", "<ul><li>one</li><li><br></li></ul>", "0.1,0"),
    ("normal", "paragraph", "", "<ul><li>one</li><li>two</li><li><br></li></ul>", "0.2,0", "0.2,0", "<ul><li>one</li><li>two</li></ul><div><br></div>", "1,0"),
    ("normal", "delete", "", "<ul><li>one</li><li>two</li></ul>", "0.0.0,3", "0.1,0", "<ul><li>onetwo</li></ul>", "0.0.0,3"),
    ("normal", "delete", "", "<ul><li>onetwo</li></ul>", "0.0.0,2", "0.0.0,3", "<ul><li>ontwo</li></ul>", "0.0.0,2"),
    ("normal", "paragraph", "", "<h1>head</h1>", "0.0,4", "0.0,4", "<h1>head</h1><div><br></div>", "1,0"),
    ("normal", "text", "x", "<h1>head</h1><div><br></div>", "1,0", "1,0", "<h1>head</h1><div>x</div>", "1.0,1"),
    ("normal", "paragraph", "", "<h1>head</h1>", "0.0,2", "0.0,2", "<h1>he</h1><h1>ad</h1>", "1.0,0"),
    ("normal", "paragraph", "", "<blockquote><p>q</p></blockquote>", "0.0.0,1", "0.0.0,1", "<blockquote><p>q</p><p><br></p></blockquote>", "0.1,0"),
    ("normal", "paragraph", "", "<blockquote><p>q</p><p><br></p></blockquote>", "0.1,0", "0.1,0", "<blockquote><p>q</p><p><br></p><p><br></p></blockquote>", "0.2,0"),
    ("normal", "text", "x", "<blockquote><p>q</p><p><br></p><p><br></p></blockquote>", "0.2,0", "0.2,0", "<blockquote><p>q</p><p><br></p><p>x</p></blockquote>", "0.2.0,1"),
    ("normal", "paragraph", "", "<pre>ab</pre>", "0.0,1", "0.0,1", "<pre>a<br>b</pre>", "0.2,0"),
    ("normal", "text", "c", "<pre>a<br>b</pre>", "0.2,0", "0.2,0", "<pre>a<br>cb</pre>", "0.2,1"),
    ("normal", "paragraph", "", "<div>a</div>", "0.0,1", "0.0,1", "<div>a</div><div><br></div>", "1,0"),
    ("normal", "text", "b", "<div>a</div><div><br></div>", "1,0", "1,0", "<div>a</div><div>b</div>", "1.0,1"),
    ("normal", "paragraph", "", "ab", "0,1", "0,1", "a<div>b</div>", "1.0,0"),
    ("normal", "text", "c", "a<div>b</div>", "1.0,0", "1.0,0", "a<div>cb</div>", "1.0,1"),
    ("normal", "delete", "", "one<br>two", ",1", ",2", "onetwo", "0,3"),
    ("normal", "paragraph", "", "one<br>two", "2,3", "2,3", "one<br>two<div><br></div>", "3,0"),
    ("normal", "text", "x", "one<br>two<div><br></div>", "3,0", "3,0", "one<br>two<div>x</div>", "3.0,1"),
    ("normal", "delete", "", "<p>x</p><img width=\"20\" height=\"20\"><p>y</p>", ",1", ",2", "<p>x</p><p>y</p>", "1.0,0"),
    ("normal", "delete", "", "<p>a<img width=\"20\" height=\"20\">b</p>", "0,1", "0,2", "<p>ab</p>", "0.0,1"),
    ("normal", "text", "z", "<p>one</p><p>two</p>", "0.0,0", "1.0,3", "<p>z</p>", "0.0,1"),
    ("normal", "delete", "", "<p>one</p><p>two</p>", "0.0,0", "1.0,3", "<p><br></p>", "0,0"),
    ("normal", "text", "z", "<p><br></p>", "0,0", "0,0", "<p>z</p>", "0.0,1"),
    ("normal", "delete", "", "<p>e\u{301}x</p>", "0.0,1", "0.0,2", "<p>ex</p>", "0.0,1"),
    ("normal", "delete", "", "<p>\u{1f469}\u{200d}\u{1f4bb}x</p>", "0.0,0", "0.0,5", "<p>x</p>", "0.0,0"),
    ("normal", "delete", "", "<p>one <span contenteditable=\"false\">fixed</span> end</p>", "0.0,4", "0.2,0", "<p>one &nbsp;end</p>", "0.0,4"),
    ("pre", "text", "_", "<p>a</p>", "0.0,1", "0.0,1", "<p>a </p>", "0.0,2"),
    ("pre", "text", "_", "<p>a </p>", "0.0,2", "0.0,2", "<p>a  </p>", "0.0,3"),
    ("pre", "text", "b", "<p>a  </p>", "0.0,3", "0.0,3", "<p>a  b</p>", "0.0,4"),
    ("pre", "text", "_", "<p>a  b</p>", "0.0,4", "0.0,4", "<p>a  b </p>", "0.0,5"),
    ("pre", "delete", "", "<p>a  b </p>", "0.0,4", "0.0,5", "<p>a  b</p>", "0.0,4"),
    ("pre", "paragraph", "", "<p>a  b</p>", "0.0,4", "0.0,4", "<p>a  b</p><p><br></p>", "1,0"),
    ("pre", "text", "_", "<p>a  b</p><p><br></p>", "1,0", "1,0", "<p>a  b</p><p> </p>", "1.0,1"),
    ("pre", "text", "c", "<p>a  b</p><p> </p>", "1.0,1", "1.0,1", "<p>a  b</p><p> c</p>", "1.0,2"),
];

fn node_at(document: &Document, host: NodeId, place: &str) -> Boundary {
    let (path, offset) = place.split_once(',').expect("a place");
    let mut node = host;
    for index in path.split('.').filter(|part| !part.is_empty()) {
        let index = index.parse().expect("a child's number");
        node = document.children(node).nth(index).expect("a child");
    }
    Boundary {
        node,
        offset: offset.parse().expect("an offset"),
    }
}

fn place_of(document: &Document, host: NodeId, at: Boundary) -> String {
    let mut path = Vec::new();
    let mut node = at.node;
    while node != host {
        path.push(document.index_of(node).to_string());
        node = document.parent(node).expect("in the box");
    }
    path.reverse();
    format!("{},{}", path.join("."), at.offset)
}

/// What `edit` makes of `before` in a box: its markup and the caret.
fn edited(
    (space, before): (&str, &str),
    edit: impl FnOnce(&mut Edit<'_>) -> Boundary,
) -> (String, String) {
    let mut tab = Tab::new();
    let space = if space == "pre" { "pre-wrap" } else { "normal" };
    tab.engine.load_document(&format!(
        "<div id=box contenteditable style='white-space: {space}'>{before}</div>"
    ));
    tab.engine.frame(600, 400);
    let host = by_id(&tab.engine, "box");
    let shown = &mut tab.engine.shown;
    let styles = shown.styled.as_ref().map(|styled| &styled.styles);
    let caret = edit(&mut Edit::new(&mut shown.document, styles, host));
    let document = &shown.document;
    let place = place_of(document, host, caret);
    (html::serialize_children(document, host, true), place)
}

#[test]
fn edits_make_what_the_reference_browser_makes() {
    let mut wrong = Vec::new();
    for &(space, what, data, before, from, to, after, caret) in ROWS {
        let made = edited((space, before), |edit| {
            let from = node_at(edit.document, edit.host, from);
            let to = node_at(edit.document, edit.host, to);
            let (at, style) = match from == to {
                true => (from, Vec::new()),
                false => edit.delete(from, to).expect("deleted"),
            };
            match what {
                "text" => edit.insert_text(at, &data.replace('_', " "), &style),
                "paragraph" => edit.break_paragraph(at),
                "line" => edit.break_line(at, true),
                _ => Ok(at),
            }
            .expect("edited")
        });
        if (made.0.as_str(), made.1.as_str()) != (after, caret) {
            wrong.push(format!(
                "{what} {data:?} in {before}, {from} to {to}:\n  wanted {after} at {caret}\n  made   {} at {}",
                made.0, made.1
            ));
        }
    }
    assert!(
        wrong.is_empty(),
        "{} of {}:\n{}",
        wrong.len(),
        ROWS.len(),
        wrong.join("\n")
    );
}

#[test]
fn typing_goes_on_in_the_formatting_deleted() {
    for (before, from, to, after) in [
        ("<p><b>x</b></p>", "0.0.0,0", "0.0.0,1", "<p><b>y</b></p>"),
        (
            "<p>one <b>b</b> end</p>",
            "0.1.0,0",
            "0.1.0,1",
            "<p>one <b>y</b>&nbsp;end</p>",
        ),
        (
            "<p><b><i>x</i></b></p>",
            "0.0.0.0,0",
            "0.0.0.0,1",
            "<p><b><i>y</i></b></p>",
        ),
    ] {
        let made = edited(("", before), |edit| {
            let from = node_at(edit.document, edit.host, from);
            let to = node_at(edit.document, edit.host, to);
            let (at, style) = edit.delete(from, to).expect("deleted");
            edit.insert_text(at, "y", &style).expect("typed")
        });
        assert_eq!(made.0, after);
    }
}

#[test]
fn a_new_line_is_text_where_white_space_is_kept() {
    let made = edited(("pre", "hello"), |edit| {
        let at = node_at(edit.document, edit.host, "0,5");
        edit.break_line(at, true).expect("broken")
    });
    assert_eq!(made, ("hello\n\n".to_owned(), "2,0".to_owned()));
    // The second held the empty line open: what is typed takes its place.
    let made = edited(("pre", "hello"), |edit| {
        let at = node_at(edit.document, edit.host, "0,5");
        let at = edit.break_line(at, true).expect("broken");
        edit.insert_text(at, "two", &[]).expect("typed")
    });
    assert_eq!(made, ("hello\ntwo".to_owned(), "2,3".to_owned()));
}

#[test]
fn a_deletion_walks_what_it_takes_out_alone() {
    // A key in a text of 50,000 paragraphs: a walk over them all, each
    // with its place among the others, is billions of steps.
    let mut document = Document::new();
    let host = document.create_element("div").unwrap();
    document.append_child(document.root(), host).unwrap();
    let mut texts = Vec::new();
    for _ in 0..50_000 {
        let paragraph = document.create_element("p").unwrap();
        let text = document.create_text("one").unwrap();
        document.append_new(host, paragraph).unwrap();
        document.append_new(paragraph, text).unwrap();
        texts.push(text);
    }
    let at = |n: usize, offset| Boundary {
        node: texts[n],
        offset,
    };
    let began = std::time::Instant::now();
    let mut edit = Edit::new(&mut document, None, host);
    for (start, end) in [
        (at(49_999, 2), at(49_999, 3)),
        (at(0, 2), at(0, 3)),
        (at(49_997, 1), at(49_999, 1)),
        (at(10, 1), at(12, 1)),
    ] {
        edit.delete(start, end).expect("deleted");
    }
    assert_eq!(edit.document.children(host).count(), 49_996);
    // All of it, from the first letter to the host's end.
    let end = Boundary {
        node: host,
        offset: 49_996,
    };
    let (end, _) = edit.delete(at(0, 0), end).expect("deleted");
    assert_eq!(edit.document.children(host).count(), 1);
    assert!(edit.document.is_inclusive_ancestor(host, end.node));
    let took = began.elapsed();
    assert!(took.as_secs() < 10, "{took:?}");
}
