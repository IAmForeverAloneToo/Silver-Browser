//! The text a page shows, as `innerText` collects it (HTML section
//! 3.2.7), for scripts, for `Selection.toString()` and for what the
//! user copies.

use std::cmp::Ordering;

use dom::{Boundary, Document, NodeId, PointPlace};
use style::Styles;
use style::computed::{ComputedStyle, Display, Float, UserSelect, Visibility, WhiteSpaceCollapse};

use super::host::{text_before, text_transform_of};
use crate::caret::{is_object, used_user_select};

/// The rendered text between `start` and `end`, which the reference
/// browser's `Selection.toString()` gives (text-transform applied, white
/// space collapsed, hidden content and what `user-select` keeps the
/// selection from left out); `None` where the range is in nothing
/// rendered. What was read is added to `work`.
///
/// It is not `innerText` of a part: only a paragraph has an empty line
/// after it, none before; a control or an image is content without
/// text; and white space at the range's edge is kept where what is
/// beyond the edge makes it stand.
pub(crate) fn text_between(
    document: &Document,
    styles: &Styles,
    start: Boundary,
    end: Boundary,
    work: &mut u64,
) -> Option<String> {
    let mut root = start.node;
    while !document.is_inclusive_ancestor(root, end.node) {
        root = document.parent(root)?;
    }
    // From the start of the line on: the block both are in.
    while !document.is_element(root) || styles.get(root).is_some_and(|s| !breaks_lines(s)) {
        match document.parent(root) {
            Some(parent) => root = parent,
            None => break,
        }
    }
    // Every place read is compared with the ends by its number: in the
    // tree, one comparison goes past all the siblings between.
    let order = document.boundary_order(root);
    let (first, last) = (order.place(document, start)?, order.place(document, end)?);
    let from_start = |at: Option<PointPlace>| at.map(|at| first.cmp(&at));
    let from_end = |at: Option<PointPlace>| at.map(|at| last.cmp(&at));
    if !document.is_element(root) {
        root = document.document_element()?;
    }
    if !document.in_flat_tree(root) || styles.get(root).is_none_or(|s| s.display == Display::None) {
        return None;
    }
    if document
        .flat_ancestors(root)
        .any(|a| styles.get(a).is_some_and(|s| s.skips_contents()))
    {
        return Some(String::new());
    }
    let mut read = Read {
        word_start: text_before(document, styles, root)
            .is_none_or(|text| text::ends_word(&text, true)),
        ..Read::default()
    };
    // A walk with each element's end visited: the node, whether it is
    // left, and what had been read when it was entered.
    let mut stack = vec![(root, None)];
    while let Some((n, entered)) = stack.pop() {
        *work += 1;
        if let Some(text) = document.text(n) {
            let Some(style) = document.flat_parent(n).and_then(|p| styles.get(p)) else {
                continue;
            };
            let length = text.encode_utf16().count() as u32;
            let Some(from) = from_start(order.in_text(n, 0)) else {
                continue;
            };
            let from = match from {
                Ordering::Greater if start.node == n => start.offset.min(length),
                Ordering::Greater => length,
                _ => 0,
            };
            let to = match from_end(order.in_text(n, length)) {
                Some(Ordering::Less) if end.node == n => end.offset.min(length),
                Some(Ordering::Less) => 0,
                _ => length,
            };
            let shown = style.visibility == Visibility::Visible
                && parent_select(document, styles, n) != UserSelect::None;
            if read.text(text, style, (from, to.max(from)), shown) {
                break;
            }
            continue;
        }
        if !document.is_element(n) {
            continue;
        }
        let Some(style) = styles.get(n) else {
            continue;
        };
        if style.display == Display::None {
            continue;
        }
        let block = breaks_lines(style) && style.display != Display::TableCell;
        let atomic = style.display.is_atomic_inline();
        if let Some(entered) = entered {
            if atomic {
                (read.space, read.line_has) = (None, true);
            }
            if !block && style.display != Display::TableCell {
                continue;
            }
            (read.space, read.line_has, read.word_start) = (None, false, true);
            // The end is in it: nothing after it is wanted.
            if from_end(order.end(n)) != Some(Ordering::Greater) {
                break;
            }
            let begun = from_start(order.end(n)) != Some(Ordering::Greater);
            if block && begun && read.any_text {
                if read.last != Some('\n') {
                    read.push('\n');
                }
                if document.tag(n) == Some("p") && read.seen != entered {
                    read.push('\n');
                }
            }
            continue;
        }
        let begun = from_start(order.start(n)) == Some(Ordering::Less);
        let past = from_end(order.start(n)) == Some(Ordering::Less);
        let selected = style.visibility == Visibility::Visible
            && used_user_select(document, styles, n) != UserSelect::None;
        if document.tag(n) == Some("br") {
            (read.space, read.line_has) = (None, false);
            if past {
                break;
            }
            if begun && selected {
                read.push('\n');
                read.stands();
                read.seen += 1;
            }
            continue;
        }
        if block || style.display == Display::TableCell {
            (read.space, read.line_has, read.word_start) = (None, false, true);
            if past {
                break;
            }
            // All of it is before the range.
            if !begun && from_start(order.end(n)) == Some(Ordering::Greater) {
                continue;
            }
            // The range is on another line, or in another cell, from
            // here on.
            let apart = read.emitted || !document.is_inclusive_ancestor(start.node, n);
            if begun && read.last != Some('\n') && apart {
                if block {
                    read.push('\n');
                } else if document.prev_element_sibling(n).is_some() {
                    read.push('\t');
                }
            }
        }
        let object = is_object(document, n);
        if object || atomic {
            read.stand();
            if past {
                break;
            }
            if object {
                if begun && selected {
                    (read.last, read.emitted) = (None, true);
                    read.stands();
                }
                continue;
            }
            read.line_has = false;
        }
        stack.push((n, Some(read.seen)));
        // The contents a `content-visibility` skips are not rendered
        // (CSS Containment 2 section 4.1).
        if style.skips_contents() {
            continue;
        }
        let children: Vec<NodeId> = document.flat_children(n).collect();
        for child in children.into_iter().rev() {
            stack.push((child, None));
        }
    }
    // The line ended after the last of it, only where the range goes on
    // to what is after.
    let goes_on = !document.is_element(end.node)
        || document
            .children(end.node)
            .skip(end.offset as usize)
            .any(|n| {
                styles.get(n).is_some_and(|s| s.display != Display::None)
                    || document.text(n).is_some_and(|t| !t.trim_ascii().is_empty())
            });
    if !goes_on {
        read.out.truncate(read.stands);
    }
    Some(read.out)
}

/// Whether a box of `style` is on lines of its own: not an inline box,
/// an atomic inline, one out of the flow, nor an element of `display:
/// contents`, which has no box (D77).
fn breaks_lines(style: &ComputedStyle) -> bool {
    !style.is_inline_box()
        && !style.display.is_atomic_inline()
        && !matches!(
            style.display,
            Display::None | Display::Contents | Display::InlineListItem | Display::Math
        )
        && !style.position.is_out_of_flow()
        && style.float == Float::None
}

/// What [`text_between`] has read so far.
#[derive(Default)]
struct Read {
    out: String,
    /// The last character given, none after an image or a control.
    last: Option<char>,
    /// Whether anything of the range was given, and any text of it.
    emitted: bool,
    any_text: bool,
    /// How much of `out` is content, not the end of a line after it.
    stands: usize,
    /// How many pieces of content were met.
    seen: usize,
    /// White space waiting for what comes after it on its line: whether
    /// the first of it is in the range.
    space: Option<bool>,
    /// Whether anything is on the line.
    line_has: bool,
    /// Whether the next text starts a word, for `capitalize`.
    word_start: bool,
}

impl Read {
    fn push(&mut self, c: char) {
        self.out.push(c);
        (self.last, self.emitted) = (Some(c), true);
    }

    fn stands(&mut self) {
        self.stands = self.out.len();
    }

    /// Something stands on the line: white space before it does too.
    fn stand(&mut self) {
        if self.space.take() == Some(true) {
            self.push(' ');
            self.any_text = true;
            self.stands();
        }
        self.line_has = true;
        self.seen += 1;
    }

    /// Reads `text`, the units `from` to `to` of it in the range, `shown`
    /// where it may be given: whether something after the range was met
    /// on its line, so that nothing more is wanted.
    fn text(
        &mut self,
        text: &str,
        style: &ComputedStyle,
        (from, to): (u32, u32),
        shown: bool,
    ) -> bool {
        // As `text-transform` renders it (CSS Text 3 section 2.1), in
        // three parts, since it may change the length.
        let how = text_transform_of(style);
        let byte = |unit: u32| {
            let mut units = 0;
            text.char_indices()
                .find(|(_, c)| {
                    let here = units >= unit;
                    units += c.len_utf16() as u32;
                    here
                })
                .map_or(text.len(), |(at, _)| at)
        };
        let (from, to) = (byte(from), byte(to));
        let parts = [&text[..from], &text[from..to], &text[to..]];
        for (part, within) in parts.into_iter().zip([Some(false), Some(true), None]) {
            let changed;
            let part = if how.is_none() {
                self.word_start = text::ends_word(part, self.word_start);
                part
            } else {
                changed = text::transform(part, how, &mut self.word_start);
                changed.as_str()
            };
            let given = within == Some(true) && shown;
            for c in part.chars() {
                let kept = match style.white_space.collapse {
                    WhiteSpaceCollapse::Collapse => false,
                    WhiteSpaceCollapse::PreserveBreaks => c == '\n',
                    _ => true,
                };
                if matches!(c, ' ' | '\t' | '\n' | '\r' | '\u{c}') && !kept {
                    if self.line_has && self.space.is_none() {
                        self.space = Some(given);
                    }
                    continue;
                }
                let line_end = c == '\n' && kept;
                if line_end {
                    self.space = None;
                }
                self.stand();
                // The first after the range.
                if within.is_none() {
                    return true;
                }
                if given {
                    self.push(c);
                    self.any_text = true;
                    self.stands();
                }
                if line_end {
                    self.line_has = false;
                }
            }
        }
        false
    }
}

/// The rendered text of `node`; `None` where it is not rendered.
pub(super) fn rendered_text(
    document: &Document,
    styles: &Styles,
    node: NodeId,
    work: &mut u64,
) -> Option<String> {
    let rendered = |n: NodeId| styles.get(n).is_some_and(|s| s.display != Display::None);
    // Rendered is in the flat tree (D68), a slot's assigned nodes in
    // its place.
    if !document.in_flat_tree(node) || !rendered(node) {
        return None;
    }
    // In the contents a `content-visibility` skips: nothing rendered
    // (CSS Containment 2 section 4.1), as the reference browser has
    // it (gap batch H).
    if document
        .flat_ancestors(node)
        .any(|a| styles.get(a).is_some_and(|s| s.skips_contents()))
    {
        return Some(String::new());
    }
    // The text, and line breaks still to come (a count, or none).
    let mut out = String::new();
    let mut pending: usize = 0;
    let mut started = false;
    let push = |out: &mut String, pending: &mut usize, started: &mut bool, text: &str| {
        if text.is_empty() {
            return;
        }
        if *started {
            out.extend(std::iter::repeat_n('\n', *pending));
        }
        *pending = 0;
        *started = true;
        out.push_str(text);
    };
    // A walk with each element's end visited: (node, leaving).
    let mut stack = vec![(node, false)];
    let mut space = false;
    // Whether the next text starts a word, for `capitalize`: as the
    // text before the element, in its block, leaves it.
    let mut word_start =
        text_before(document, styles, node).is_none_or(|text| text::ends_word(&text, true));
    while let Some((n, leaving)) = stack.pop() {
        *work += 1;
        if let Some(text) = document.text(n) {
            let Some(style) = document.flat_parent(n).and_then(|p| styles.get(p)) else {
                continue;
            };
            if style.visibility != Visibility::Visible {
                continue;
            }
            let collapse = style.white_space.collapse;
            let piece = match collapse {
                WhiteSpaceCollapse::Collapse => {
                    let mut piece = String::new();
                    for c in text.chars() {
                        if matches!(c, ' ' | '\t' | '\n' | '\r' | '\u{c}') {
                            space = true;
                        } else {
                            if space && !piece.is_empty()
                                || space && started && pending == 0 && !out.ends_with('\n')
                            {
                                piece.push(' ');
                            }
                            space = false;
                            piece.push(c);
                        }
                    }
                    piece
                }
                _ => {
                    space = false;
                    text.to_owned()
                }
            };
            // As `text-transform` renders it (CSS Text 3 section 2.1).
            let how = text_transform_of(style);
            let piece = if how.is_none() {
                word_start = text::ends_word(&piece, word_start);
                piece
            } else {
                text::transform(&piece, how, &mut word_start)
            };
            push(&mut out, &mut pending, &mut started, &piece);
            continue;
        }
        if !document.is_element(n) {
            continue;
        }
        let Some(style) = styles.get(n) else {
            continue;
        };
        if style.display == Display::None {
            continue;
        }
        let tag = document.tag(n);
        // An inline box, an atomic inline, or an element of `display:
        // contents`, which has no box (D77), breaks no line.
        let block = !style.is_inline_box()
            && !matches!(
                style.display,
                Display::None
                    | Display::Contents
                    | Display::InlineBlock
                    | Display::InlineFlex
                    | Display::InlineGrid
                    | Display::InlineTable
                    | Display::InlineListItem
                    | Display::Math
            );
        if leaving {
            match tag {
                Some("p") => pending = pending.max(2),
                _ if style.display == Display::TableCell
                    && document.next_element_sibling(n).is_some() =>
                {
                    push(&mut out, &mut pending, &mut started, "\t");
                }
                _ if style.display == Display::TableRow => pending = pending.max(1),
                _ if block => pending = pending.max(1),
                _ => {}
            }
            if block || tag == Some("p") {
                space = false;
                word_start = true;
            }
            continue;
        }
        if n != node {
            if tag == Some("br") {
                push(&mut out, &mut 0, &mut started, "\n");
                space = false;
                continue;
            }
            match tag {
                Some("p") => pending = pending.max(2),
                _ if block && style.display != Display::TableCell => {
                    pending = pending.max(1);
                }
                _ => {}
            }
            if block {
                space = false;
                word_start = true;
            }
        }
        stack.push((n, true));
        // The contents a `content-visibility` skips, `hidden` or an
        // `auto` not relevant to the user, are not rendered (CSS
        // Containment 2 section 4.1).
        if style.skips_contents() {
            continue;
        }
        let children: Vec<NodeId> = document.flat_children(n).collect();
        for child in children.into_iter().rev() {
            stack.push((child, false));
        }
    }
    Some(out)
}

/// What `user-select` says of the text `text`.
fn parent_select(document: &Document, styles: &Styles, text: NodeId) -> UserSelect {
    document.parent(text).map_or(UserSelect::Text, |parent| {
        used_user_select(document, styles, parent)
    })
}
