//! Edits of what a page lets the user edit (G59,
//! `docs/design/writing.md`): text put in, a range taken out, a
//! paragraph or a line broken, by plain operations on the document, so
//! that a mutation observer sees each. Nothing here fires an event or
//! moves the selection: the caret after an edit is what each gives.
//! What the standards leave open is as the reference browser was
//! measured to do it (December 2026).

use std::collections::HashSet;

use dom::{Boundary, Document, LiveRange, MutationError, NodeId};
use style::Styles;
use style::computed::{Display, WhiteSpaceCollapse};

/// The elements around text that typing goes on in after all they held
/// is deleted.
const FORMATTING: &[&str] = &[
    "b", "strong", "i", "em", "u", "s", "strike", "del", "sub", "sup", "code", "font", "span",
    "mark", "small", "big", "tt", "ins",
];

/// An edit in an editing host.
pub(crate) struct Edit<'a> {
    pub(crate) document: &'a mut Document,
    pub(crate) styles: Option<&'a Styles>,
    pub(crate) host: NodeId,
    /// The elements that hold nothing and are seen all the same, by a box
    /// their style gives a size: an icon. They are the page's or a
    /// person's content, and go only with a range they are in.
    pub(crate) standing: HashSet<NodeId>,
    /// What the edit took out of the document, for whoever makes it to
    /// have freed.
    pub(crate) removed: Vec<NodeId>,
}

/// A formatting element that was taken out, for one like it to be made:
/// its tag and attributes, as the node itself may be freed by then.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Like {
    tag: String,
    attrs: Vec<(String, String)>,
}

type Done<T> = Result<T, MutationError>;

impl<'a> Edit<'a> {
    pub(crate) fn new(
        document: &'a mut Document,
        styles: Option<&'a Styles>,
        host: NodeId,
    ) -> Edit<'a> {
        Edit {
            document,
            styles,
            host,
            standing: HashSet::new(),
            removed: Vec::new(),
        }
    }

    fn is_block(&self, node: NodeId) -> bool {
        if node == self.host {
            return true;
        }
        if let Some(style) = self.styles.and_then(|styles| styles.get(node)) {
            return !matches!(
                style.display,
                Display::Inline
                    | Display::Contents
                    | Display::None
                    | Display::InlineBlock
                    | Display::InlineFlex
                    | Display::InlineGrid
                    | Display::InlineTable
            );
        }
        // One just made has no style yet.
        matches!(
            self.document.tag(node),
            Some(
                "p" | "div"
                    | "li"
                    | "ul"
                    | "ol"
                    | "h1"
                    | "h2"
                    | "h3"
                    | "h4"
                    | "h5"
                    | "h6"
                    | "blockquote"
                    | "pre"
                    | "dl"
                    | "dt"
                    | "dd"
                    | "table"
                    | "tbody"
                    | "tr"
                    | "td"
                    | "th"
                    | "section"
                    | "article"
                    | "figure"
                    | "hr"
            )
        )
    }

    /// The nearest block around `node`, itself or the host at last.
    fn block_of(&self, node: NodeId) -> NodeId {
        std::iter::once(node)
            .chain(self.document.ancestors(node))
            .find(|&n| self.is_block(n))
            .unwrap_or(self.host)
    }

    /// Whether white space is kept as written in `node`.
    fn keeps_spaces(&self, node: NodeId) -> bool {
        let style = std::iter::once(node)
            .chain(self.document.ancestors(node))
            .find_map(|n| self.styles.and_then(|styles| styles.get(n)));
        style.is_some_and(|style| {
            !matches!(
                style.white_space.collapse,
                WhiteSpaceCollapse::Collapse | WhiteSpaceCollapse::PreserveBreaks
            )
        })
    }

    /// The child of `parent` that `node` is in, or is.
    fn child_around(&self, parent: NodeId, node: NodeId) -> Option<NodeId> {
        std::iter::once(node)
            .chain(self.document.ancestors(node))
            .find(|&n| self.document.parent(n) == Some(parent))
    }

    fn child_at(&self, at: Boundary) -> Option<NodeId> {
        self.document.children(at.node).nth(at.offset as usize)
    }

    fn before(&self, node: NodeId) -> Option<Boundary> {
        Some(Boundary {
            node: self.document.parent(node)?,
            offset: self.document.index_of(node),
        })
    }

    fn is_break(&self, node: NodeId) -> bool {
        self.document.tag(node) == Some("br")
    }

    /// Whether anything in `node` is seen: text that is not white space
    /// collapsed away, a break, or an element that stands for itself.
    fn shows(&self, node: NodeId) -> bool {
        if let Some(text) = self.document.text(node) {
            return !text.is_empty()
                && (self.keeps_spaces(node) || text.chars().any(|c| !is_collapsible(c)));
        }
        if !self.document.is_element(node) {
            return false;
        }
        if matches!(
            self.document.tag(node),
            Some(
                "br" | "img"
                    | "input"
                    | "textarea"
                    | "select"
                    | "button"
                    | "video"
                    | "audio"
                    | "canvas"
                    | "iframe"
                    | "embed"
                    | "object"
                    | "svg"
                    | "hr"
                    | "table"
            )
        ) || self
            .document
            .attr(node, "contenteditable")
            .is_some_and(|v| v.eq_ignore_ascii_case("false"))
        {
            return true;
        }
        self.document.children(node).any(|child| self.shows(child))
    }

    /// Whether `node` is one of [`Edit::standing`], or holds one.
    fn stands(&self, node: NodeId) -> bool {
        !self.standing.is_empty()
            && self
                .document
                .subtree(node)
                .any(|n| self.standing.contains(&n))
    }

    /// The nodes of `block` that follow `at` on its line, up to a break
    /// or a block, each whole; and the break, if one ends it.
    fn rest_of_line(&self, block: NodeId, at: Boundary) -> (Vec<NodeId>, Option<NodeId>) {
        let mut next = if at.node == block {
            self.child_at(at)
        } else {
            self.child_around(block, at.node)
                .and_then(|child| self.document.next_sibling(child))
        };
        let mut found = Vec::new();
        while let Some(node) = next {
            if self.is_block(node) {
                break;
            }
            if self.is_break(node) {
                return (found, Some(node));
            }
            found.push(node);
            next = self.document.next_sibling(node);
        }
        (found, None)
    }

    /// Whether nothing is seen in `block` after `at`, but a break that
    /// only holds its last line open.
    fn at_end(&self, block: NodeId, at: Boundary) -> bool {
        let mut after = Vec::new();
        let mut node = at.node;
        if let Some(text) = self.document.text(node) {
            let rest: String = utf16_from(text, at.offset);
            if !rest.is_empty()
                && (self.keeps_spaces(node) || rest.chars().any(|c| !is_collapsible(c)))
            {
                return false;
            }
        } else {
            after.extend(self.document.children(node).skip(at.offset as usize));
        }
        while node != block {
            let mut next = self.document.next_sibling(node);
            while let Some(sibling) = next {
                after.push(sibling);
                next = self.document.next_sibling(sibling);
            }
            match self.document.parent(node) {
                Some(parent) => node = parent,
                None => break,
            }
        }
        let mut seen = after
            .into_iter()
            .filter(|&n| self.shows(n) || self.stands(n));
        match seen.next() {
            None => true,
            // In the host itself what follows may be a block of its own.
            Some(first) if self.is_block(first) => true,
            Some(first) => {
                self.is_break(first)
                    && seen.next().is_none_or(|n| self.is_block(n))
                    && !self.line_has_text(block, at)
            }
        }
    }

    /// Whether anything is seen before `at` in `block`.
    fn at_start(&self, block: NodeId, at: Boundary) -> bool {
        let mut node = at.node;
        if let Some(text) = self.document.text(node) {
            let before = utf16_to(text, at.offset);
            if !before.is_empty()
                && (self.keeps_spaces(node) || before.chars().any(|c| !is_collapsible(c)))
            {
                return false;
            }
        } else if self
            .document
            .children(node)
            .take(at.offset as usize)
            .any(|n| (self.shows(n) || self.stands(n)) && !(node == self.host && self.is_block(n)))
        {
            return false;
        }
        while node != block {
            let mut before = self.document.prev_sibling(node);
            while let Some(sibling) = before {
                if self.is_block(sibling) {
                    break;
                }
                if self.shows(sibling) || self.stands(sibling) {
                    return false;
                }
                before = self.document.prev_sibling(sibling);
            }
            match self.document.parent(node) {
                Some(parent) => node = parent,
                None => break,
            }
        }
        true
    }

    /// Whether text or an object is seen before `at` on its line.
    fn line_has_text(&self, block: NodeId, at: Boundary) -> bool {
        if self
            .document
            .text(at.node)
            .is_some_and(|text| !utf16_to(text, at.offset).is_empty())
        {
            return true;
        }
        let mut before = if at.node == block {
            at.offset
                .checked_sub(1)
                .and_then(|offset| self.child_at(Boundary { offset, ..at }))
        } else {
            self.child_around(block, at.node)
                .and_then(|child| self.document.prev_sibling(child))
        };
        while let Some(node) = before {
            if self.is_break(node) || self.is_block(node) {
                return false;
            }
            if self.shows(node) {
                return true;
            }
            before = self.document.prev_sibling(node);
        }
        false
    }

    /// Runs `change` with a caret that the document keeps in its place
    /// through it, and gives where it is after.
    fn keeping<T>(
        &mut self,
        at: Boundary,
        change: impl FnOnce(&mut Self, u32) -> Done<T>,
    ) -> Done<(Boundary, T)> {
        let id = self.document.create_range(at.node)?;
        self.document
            .set_range(id, LiveRange { start: at, end: at })?;
        let made = change(self, id);
        let kept = self.document.range(id).map_or(at, |range| range.start);
        self.document.drop_range(id);
        Ok((kept, made?))
    }

    fn caret(&self, id: u32, or: Boundary) -> Boundary {
        self.document.range(id).map_or(or, |range| range.start)
    }

    fn remove(&mut self, node: NodeId) -> Done<()> {
        if let Some(parent) = self.document.parent(node) {
            self.document.remove_child(parent, node)?;
            self.removed.push(node);
        }
        Ok(())
    }

    /// The nodes that are whole between two places, the outermost of
    /// each, in tree order. The walk goes from the one to the other and
    /// passes nothing else: a key in a long text costs what it changes.
    fn between(&self, start: Boundary, end: Boundary) -> Vec<NodeId> {
        let is_text = |node| self.document.text(node).is_some();
        let mut whole = Vec::new();
        if start.node == end.node && is_text(start.node) {
            return whole;
        }
        let around: Vec<NodeId> = std::iter::once(end.node)
            .chain(self.document.ancestors(end.node))
            .collect();
        // Where it stops, if `end` is before a child.
        let stop = match is_text(end.node) {
            true => None,
            false => self.child_at(end),
        };
        // The next node past all of one; none past the last that `end`'s
        // own node, or the host, holds.
        let past = |mut node: NodeId| loop {
            if node == self.host || node == end.node {
                return None;
            }
            if let Some(next) = self.document.next_sibling(node) {
                return Some(next);
            }
            node = self.document.parent(node)?;
        };
        let mut next = match is_text(start.node) {
            true => past(start.node),
            false => self.child_at(start).or_else(|| past(start.node)),
        };
        while let Some(node) = next.filter(|_| next != stop) {
            if !around.contains(&node) {
                whole.push(node);
                next = past(node);
            } else if node == end.node && is_text(node) {
                break;
            } else {
                next = self.document.first_child(node);
            }
        }
        whole
    }

    /// Takes out what is between two places, joining the paragraphs they
    /// are in. The caret after it, and the formatting elements that went
    /// from around it, innermost first, which typing goes on in.
    pub(crate) fn delete(
        &mut self,
        mut start: Boundary,
        end: Boundary,
    ) -> Done<(Boundary, Vec<Like>)> {
        // One that begins just before the paragraph it ends in begins in
        // it: the paragraph stays.
        while let Some(child) = self.child_at(start).filter(|&child| {
            child != end.node
                && self.is_block(child)
                && self.document.is_inclusive_ancestor(child, end.node)
        }) {
            start = Boundary {
                node: child,
                offset: 0,
            };
        }
        self.keeping(start, |edit, caret| edit.delete_from(caret, start, end))
    }

    fn delete_from(&mut self, caret: u32, start: Boundary, end: Boundary) -> Done<Vec<Like>> {
        let (first, last) = (self.block_of(start.node), self.block_of(end.node));
        // What is whole between them, found before anything moves.
        let whole = self.between(start, end);
        // Where the paragraph `end` is in goes on, kept as the rest goes.
        let id = self.document.create_range(end.node)?;
        self.document.set_range(id, LiveRange { start: end, end })?;
        let done = self.take_out(caret, (first, last), (start, end), whole, id);
        self.document.drop_range(id);
        done
    }

    fn take_out(
        &mut self,
        caret: u32,
        (first, last): (NodeId, NodeId),
        (start, end): (Boundary, Boundary),
        whole: Vec<NodeId>,
        goes_on: u32,
    ) -> Done<Vec<Like>> {
        let is_text = |edit: &Self, node| edit.document.text(node).is_some();
        let mut chains = Vec::new();
        for at in [start.node, end.node] {
            chains.extend(
                std::iter::once(at)
                    .chain(self.document.ancestors(at))
                    .take_while(|&n| n != self.host),
            );
        }
        if start.node == end.node && is_text(self, start.node) {
            let count = end.offset - start.offset;
            self.document
                .replace_data(start.node, start.offset, count, "")?;
        } else {
            if is_text(self, start.node) {
                let count = self.document.node_length(start.node) - start.offset;
                self.document
                    .replace_data(start.node, start.offset, count, "")?;
            }
            if is_text(self, end.node) {
                self.document.replace_data(end.node, 0, end.offset, "")?;
            }
            for node in whole {
                self.remove(node)?;
            }
        }
        if first != last && self.document.contains(first) && self.document.contains(last) {
            self.join(caret, first, last, goes_on)?;
        }
        // What was emptied of all it held goes, the blocks but the one
        // the caret is in with it.
        let at = self.caret(caret, start);
        let block = self.block_of(at.node);
        let mut style = Vec::new();
        for node in chains {
            let around = std::iter::once(self.caret(caret, start).node)
                .chain(self.document.ancestors(self.caret(caret, start).node))
                .any(|n| n == node);
            if self.document.parent(node).is_none()
                || node == block
                || self.shows(node)
                || self.stands(node)
                || (self.is_block(node) && around)
                || (self
                    .document
                    .text(node)
                    .is_some_and(|text| !text.is_empty()))
            {
                continue;
            }
            if around
                && self
                    .document
                    .tag(node)
                    .is_some_and(|tag| FORMATTING.contains(&tag))
            {
                style.push(self.like(node));
            }
            self.remove(node)?;
        }
        self.settle(caret, start)?;
        Ok(style)
    }

    /// The line of `last` that goes on where `goes_on` is becomes the
    /// end of the caret's.
    fn join(&mut self, caret: u32, first: NodeId, last: NodeId, goes_on: u32) -> Done<()> {
        let Some(from) = self.document.range(goes_on).map(|range| range.start) else {
            return Ok(());
        };
        let top = if from.node == last {
            self.child_at(from)
        } else {
            self.child_around(last, from.node)
        };
        let mut line = Vec::new();
        let mut line_break = None;
        if let Some(top) = top.filter(|&top| !self.is_block(top)) {
            if self.is_break(top) {
                line_break = Some(top);
            } else {
                line.push(top);
                let after = Boundary {
                    node: last,
                    offset: self.document.index_of(top) + 1,
                };
                let (rest, ends) = self.rest_of_line(last, after);
                line.extend(rest);
                line_break = ends;
            }
        }
        let at = self.caret(caret, from);
        // The caret's own line holds itself open no longer.
        if !line.is_empty()
            && let (rest, Some(open)) = self.rest_of_line(first, at)
            && rest.is_empty()
            && !self.line_has_text(first, at)
        {
            self.remove(open)?;
        }
        let at = self.caret(caret, from);
        let before = if at.node == first {
            self.child_at(at)
        } else {
            self.child_around(first, at.node)
                .and_then(|child| self.document.next_sibling(child))
        };
        for node in line {
            self.document.insert_before(first, node, before)?;
        }
        if let Some(line_break) = line_break {
            self.remove(line_break)?;
        }
        // The blocks it left with nothing.
        let mut empty = last;
        while empty != self.host
            && !self.document.is_inclusive_ancestor(empty, first)
            && !self
                .document
                .children(empty)
                .any(|n| self.shows(n) || self.stands(n))
        {
            let Some(parent) = self.document.parent(empty) else {
                break;
            };
            self.remove(empty)?;
            empty = parent;
        }
        Ok(())
    }

    /// Joins the text around the caret, keeps its white space seen, and
    /// holds its line open if nothing else does.
    fn settle(&mut self, caret: u32, or: Boundary) -> Done<()> {
        let at = self.caret(caret, or);
        let block = self.block_of(at.node);
        if !self.document.children(block).any(|n| self.shows(n)) {
            // As the reference browser has it, an element before the caret
            // stays, whatever it holds; one after it only if it stands.
            let from = match at.node == block {
                true => at.offset as usize,
                false => self
                    .child_around(block, at.node)
                    .map_or(0, |child| self.document.index_of(child) as usize),
            };
            let children: Vec<NodeId> = self.document.children(block).collect();
            for (i, child) in children.into_iter().enumerate() {
                if !(self.document.is_element(child) && (i < from || self.stands(child))) {
                    self.remove(child)?;
                }
            }
            let at = self.caret(caret, or);
            let before = self.child_at(at).filter(|_| at.node == block);
            return self.hold_open(block, before);
        }
        let at = self.caret(caret, or);
        // What stood between two paragraphs by itself is gone with its
        // line: the caret is in the one after it, or the one before.
        if at == or && at.node == block && !self.line_has_text(block, at) {
            let is_block = |n: &NodeId| self.is_block(*n) && self.shows(*n);
            let after = self.child_at(at);
            let before = at
                .offset
                .checked_sub(1)
                .and_then(|offset| self.child_at(Boundary { offset, ..at }));
            let to = match (after.filter(is_block), before.filter(is_block)) {
                (Some(next), _) => Some(self.edge_of(next, false)),
                (None, Some(last)) if after.is_none() => Some(self.edge_of(last, true)),
                _ => None,
            };
            if let Some(at) = to {
                let range = LiveRange { start: at, end: at };
                return self.document.set_range(caret, range);
            }
        }
        if !self.line_has_text(block, at) {
            let (rest, ends) = self.rest_of_line(block, at);
            let text_after = self
                .document
                .text(at.node)
                .is_some_and(|text| !utf16_from(text, at.offset).is_empty());
            if ends.is_none() && !text_after && !rest.iter().any(|&n| self.shows(n)) {
                let before = self.child_at(at).filter(|_| at.node == block);
                self.hold_open(block, before)?;
                return Ok(());
            }
        }
        self.join_text(caret, or)?;
        // In the text before it, if it is after one.
        let mut at = self.caret(caret, or);
        if self.document.text(at.node).is_none()
            && let Some(offset) = at.offset.checked_sub(1)
            && let Some(before) = self.child_at(Boundary { offset, ..at })
            && self.document.text(before).is_some_and(|t| !t.is_empty())
        {
            at = Boundary {
                node: before,
                offset: self.document.node_length(before),
            };
        }
        // Or in the one its paragraph begins with.
        if at.offset == 0
            && let Some(first) = self.child_at(at)
            && self.document.text(first).is_some_and(|t| !t.is_empty())
        {
            at = Boundary {
                node: first,
                offset: 0,
            };
        }
        let at = self.balance_spaces(at, true)?;
        let range = LiveRange { start: at, end: at };
        self.document.set_range(caret, range)
    }

    /// The first place in `node`, or its last.
    fn edge_of(&self, node: NodeId, last: bool) -> Boundary {
        let mut node = node;
        loop {
            let child = match last {
                true => self.document.children(node).last(),
                false => self.document.first_child(node),
            };
            match child {
                Some(child)
                    if self.document.text(child).is_some()
                        || (self.document.is_element(child)
                            && self.document.first_child(child).is_some()) =>
                {
                    node = child;
                }
                _ => break,
            }
        }
        // Not after the break that holds an empty line open.
        let holds = last
            && self
                .document
                .children(node)
                .last()
                .is_some_and(|n| self.is_break(n));
        Boundary {
            node,
            offset: match last {
                true => self.document.node_length(node) - u32::from(holds),
                false => 0,
            },
        }
    }

    /// Puts a break into `block`, for an empty line to have a height.
    fn hold_open(&mut self, block: NodeId, before: Option<NodeId>) -> Done<()> {
        let line_break = self.document.create_element("br")?;
        self.document.insert_before(block, line_break, before)
    }

    /// Makes the text nodes on both sides of the caret one.
    fn join_text(&mut self, caret: u32, or: Boundary) -> Done<()> {
        let at = self.caret(caret, or);
        let (left, right) = if self.document.text(at.node).is_some() {
            if at.offset == 0 && self.document.prev_sibling(at.node).is_some() {
                (self.document.prev_sibling(at.node), Some(at.node))
            } else {
                (Some(at.node), self.document.next_sibling(at.node))
            }
        } else {
            let left = at
                .offset
                .checked_sub(1)
                .and_then(|offset| self.child_at(Boundary { offset, ..at }));
            (left, self.child_at(at))
        };
        let (Some(left), Some(right)) = (left, right) else {
            return Ok(());
        };
        let (Some(_), Some(text)) = (self.document.text(left), self.document.text(right)) else {
            return Ok(());
        };
        let text = text.to_owned();
        let length = self.document.node_length(left);
        self.document.replace_data(left, length, 0, &text)?;
        self.remove(right)?;
        let at = Boundary {
            node: left,
            offset: length,
        };
        // The caret was between them, wherever it was counted from.
        self.document
            .set_range(caret, LiveRange { start: at, end: at })
    }

    /// Writes the white space around `at` so that all of it is seen: no
    /// two plain spaces together, and none at an edge of its text. After
    /// a deletion, what was seen as one space is one, and nothing changes
    /// where all is seen as it is. Where `at` is then.
    fn balance_spaces(&mut self, at: Boundary, deleted: bool) -> Done<Boundary> {
        let Some(text) = self.document.text(at.node) else {
            return Ok(at);
        };
        if self.keeps_spaces(at.node) {
            return Ok(at);
        }
        let units: Vec<u16> = text.encode_utf16().collect();
        let plain = |u: u16| matches!(u, 0x20 | 0x9 | 0xa | 0xd);
        let space = |u: u16| plain(u) || u == 0xa0;
        let at_unit = (at.offset as usize).min(units.len());
        let mut from = at_unit;
        while from > 0 && space(units[from - 1]) {
            from -= 1;
        }
        let mut to = at_unit;
        while to < units.len() && space(units[to]) {
            to += 1;
        }
        if from == to {
            return Ok(at);
        }
        let (starts, ends) = (from == 0, to == units.len());
        // How many are seen, before the caret and after it.
        let seen = |side: &[u16]| match deleted {
            true => side
                .iter()
                .enumerate()
                .filter(|&(i, &u)| !(i > 0 && plain(u) && plain(side[i - 1])))
                .count(),
            false => side.len(),
        };
        let before = seen(&units[from..at_unit]);
        let length = before + seen(&units[at_unit..to]);
        let run = &units[from..to];
        let as_it_is = deleted
            && length == run.len()
            && !run.windows(2).any(|two| plain(two[0]) && plain(two[1]))
            && !(starts && plain(run[0]))
            && !(ends && plain(run[length - 1]));
        if as_it_is {
            return Ok(at);
        }
        let mut balanced = String::new();
        let mut soft = false;
        for i in 0..length {
            let first = i == 0 && (starts || (length > 1 && !deleted));
            let hard = soft || first || (i + 1 == length && ends);
            balanced.push(if hard { '\u{a0}' } else { ' ' });
            soft = !hard;
        }
        if !balanced.encode_utf16().eq(run.iter().copied()) {
            let count = run.len() as u32;
            self.document
                .replace_data(at.node, from as u32, count, &balanced)?;
        }
        Ok(Boundary {
            offset: (from + before) as u32,
            ..at
        })
    }

    /// Puts `text`, one line, in at `at`, in elements like those of
    /// `style`; the caret after it.
    pub(crate) fn insert_text(
        &mut self,
        at: Boundary,
        text: &str,
        style: &[Like],
    ) -> Done<Boundary> {
        if text.is_empty() {
            return Ok(at);
        }
        let at = self.out_of_link(at);
        let block = self.block_of(at.node);
        // The break that held the empty line open.
        let open = match self.rest_of_line(block, at) {
            (rest, Some(open)) if rest.iter().all(|&n| !self.shows(n)) => {
                let last = {
                    let mut next = self.document.next_sibling(open);
                    loop {
                        match next {
                            Some(n) if self.stands(n) => break false,
                            Some(n) if self.is_block(n) => break true,
                            Some(n) if self.shows(n) => break false,
                            Some(n) => next = self.document.next_sibling(n),
                            None => break true,
                        }
                    }
                };
                let text_after = self
                    .document
                    .text(at.node)
                    .is_some_and(|text| !utf16_from(text, at.offset).is_empty());
                (last && !text_after && !self.line_has_text(block, at)).then_some(open)
            }
            _ => None,
        };
        // Or the new line that did, a text of its own.
        let holds_open = self.keeps_spaces(at.node)
            && self.document.text(at.node) == Some("\n")
            && at.offset == 0
            && self.after_new_line(at.node)
            && !self.shows_after(block, at.node);
        let length = text.encode_utf16().count() as u32;
        // In a text it goes in as it is, and is wrapped once the spaces
        // around it are right, as in the reference browser.
        let wraps = !style.is_empty() && self.document.text(at.node).is_some();
        if wraps && at.offset > 0 {
            // What follows is a text of its own there, left as it is.
            self.split_at(at)?;
        }
        let caret = if self.document.text(at.node).is_some() {
            self.document.replace_data(at.node, at.offset, 0, text)?;
            Boundary {
                node: at.node,
                offset: at.offset + length,
            }
        } else {
            let (parent, before) = self.split_at(at)?;
            let made = self.document.create_text(text)?;
            let mut top = made;
            for like in style {
                let around = self.make(like)?;
                self.document.append_child(around, top)?;
                top = around;
            }
            self.document.insert_before(parent, top, before)?;
            Boundary {
                node: made,
                offset: length,
            }
        };
        if let Some(open) = open {
            self.remove(open)?;
        }
        if holds_open {
            self.document
                .replace_data(caret.node, caret.offset, 1, "")?;
        }
        let mut caret = caret;
        if !self.keeps_spaces(caret.node) {
            let start = Boundary {
                offset: caret.offset - length,
                ..caret
            };
            self.balance_spaces(start, false)?;
            caret = self.balance_spaces(caret, false)?;
        }
        match wraps {
            true => self.wrap(caret, length, style),
            false => Ok(caret),
        }
    }

    /// Puts the `length` units of text before `caret` in elements like
    /// those of `style`, innermost first; the caret after them.
    fn wrap(&mut self, caret: Boundary, length: u32, style: &[Like]) -> Done<Boundary> {
        self.split_at(caret)?;
        let made = match caret.offset - length {
            0 => caret.node,
            from => self.document.split_text(caret.node, from)?,
        };
        let parent = self
            .document
            .parent(made)
            .ok_or(MutationError::NoSuchNode)?;
        let before = self.document.next_sibling(made);
        let mut top = made;
        for like in style {
            let around = self.make(like)?;
            self.document.append_child(around, top)?;
            top = around;
        }
        self.document.insert_before(parent, top, before)?;
        Ok(Boundary {
            node: made,
            offset: length,
        })
    }

    /// Whether the text before `node` ends in a new line.
    fn after_new_line(&self, node: NodeId) -> bool {
        let before = self.document.prev_sibling(node);
        before
            .and_then(|before| self.document.text(before))
            .is_some_and(|text| text.ends_with('\n'))
    }

    /// Whether anything is seen in `block` after `node`.
    fn shows_after(&self, block: NodeId, mut node: NodeId) -> bool {
        while node != block {
            let mut next = self.document.next_sibling(node);
            while let Some(sibling) = next {
                if self.shows(sibling) {
                    return !self.is_block(sibling);
                }
                next = self.document.next_sibling(sibling);
            }
            match self.document.parent(node) {
                Some(parent) => node = parent,
                None => return false,
            }
        }
        false
    }

    /// `at`, or after the link it is at the end of: what is typed there
    /// is not the link's.
    fn out_of_link(&self, at: Boundary) -> Boundary {
        let Some(link) = std::iter::once(at.node)
            .chain(self.document.ancestors(at.node))
            .take_while(|&n| n != self.host)
            .find(|&n| {
                self.document.tag(n) == Some("a") && self.document.attr(n, "href").is_some()
            })
        else {
            return at;
        };
        if at.offset < self.document.node_length(at.node) {
            return at;
        }
        let mut node = at.node;
        while node != link {
            if self.document.next_sibling(node).is_some() {
                return at;
            }
            match self.document.parent(node) {
                Some(parent) => node = parent,
                None => return at,
            }
        }
        match self.before(link) {
            Some(before) => Boundary {
                offset: before.offset + 1,
                ..before
            },
            None => at,
        }
    }

    /// The parent and the next sibling of what is put in at `at`, the
    /// text there split if it is inside one.
    fn split_at(&mut self, at: Boundary) -> Done<(NodeId, Option<NodeId>)> {
        if self.document.text(at.node).is_none() {
            return Ok((at.node, self.child_at(at)));
        }
        let parent = self
            .document
            .parent(at.node)
            .ok_or(MutationError::NoSuchNode)?;
        if at.offset == 0 {
            return Ok((parent, Some(at.node)));
        }
        if at.offset >= self.document.node_length(at.node) {
            return Ok((parent, self.document.next_sibling(at.node)));
        }
        let after = self.document.split_text(at.node, at.offset)?;
        Ok((parent, Some(after)))
    }

    /// What makes an element like `node`, without its `id`.
    fn like(&self, node: NodeId) -> Like {
        Like {
            tag: self.document.tag(node).unwrap_or("span").to_owned(),
            attrs: self
                .document
                .attrs(node)
                .unwrap_or_default()
                .iter()
                .filter(|(name, _)| name != "id")
                .cloned()
                .collect(),
        }
    }

    fn make(&mut self, like: &Like) -> Done<NodeId> {
        self.document
            .create_element_with(&like.tag, like.attrs.clone())
    }

    /// An element like `node`, with nothing in it and no `id`.
    fn shallow(&mut self, node: NodeId) -> Done<NodeId> {
        let like = self.like(node);
        self.make(&like)
    }

    /// Breaks the line at `at`, by a new line in the text where white
    /// space is kept and `text` allows it, else by an element; the caret
    /// at the start of the new one.
    pub(crate) fn break_line(&mut self, at: Boundary, text: bool) -> Done<Boundary> {
        let block = self.block_of(at.node);
        let ends = self.at_end(block, at);
        let held = matches!(self.rest_of_line(block, at), (_, Some(_)));
        let (parent, before) = self.split_at(at)?;
        let newline = text && self.keeps_spaces(parent);
        let made = |edit: &mut Self| match newline {
            true => edit.document.create_text("\n"),
            false => edit.document.create_element("br"),
        };
        let first = made(self)?;
        self.document.insert_before(parent, first, before)?;
        let next = if ends && !held {
            let second = made(self)?;
            self.document.insert_before(parent, second, before)?;
            Some(second)
        } else {
            before
        };
        Ok(match next.filter(|&n| self.document.text(n).is_some()) {
            Some(text) => Boundary {
                node: text,
                offset: 0,
            },
            None => Boundary {
                node: parent,
                offset: self.document.index_of(first) + 1,
            },
        })
    }

    /// Puts `text`, of any number of lines, in at `at`, its first piece in
    /// elements like those of `style`; the caret after it. Where white
    /// space is kept its line ends are too; else each line is a paragraph
    /// like the one it is put in, and a tab keeps its width by an element
    /// of its own.
    pub(crate) fn paste(&mut self, at: Boundary, text: &str, style: &[Like]) -> Done<Boundary> {
        let text = text.replace("\r\n", "\n").replace('\r', "\n");
        if self.keeps_spaces(at.node) {
            // The last line's end is one that opens an empty line.
            let (whole, ended) = match text.strip_suffix('\n') {
                Some(whole) => (whole, true),
                None => (text.as_str(), false),
            };
            let at = self.insert_text(at, whole, style)?;
            return match ended {
                true => self.break_line(at, true),
                false => Ok(at),
            };
        }
        let mut at = at;
        let mut style = style;
        for (i, line) in text.split('\n').enumerate() {
            if i > 0 {
                at = self.split_paragraph(at, true)?;
            }
            for (j, piece) in line.split('\t').enumerate() {
                if j > 0 {
                    at = self.insert_tab(at)?;
                }
                if !piece.is_empty() {
                    at = self.insert_text(at, piece, style)?;
                    style = &[];
                }
            }
        }
        Ok(at)
    }

    /// A tab at `at` where white space collapses; the place after it.
    fn insert_tab(&mut self, at: Boundary) -> Done<Boundary> {
        // Typed as text first: what holds an empty line open goes.
        let at = self.insert_text(at, "\u{a0}", &[])?;
        let from = Boundary {
            offset: at.offset - 1,
            ..at
        };
        self.document.replace_data(from.node, from.offset, 1, "")?;
        let (parent, before) = self.split_at(from)?;
        let span = self.document.create_element("span")?;
        self.document
            .set_attribute(span, "style", "white-space: pre")?;
        let tab = self.document.create_text("\t")?;
        self.document.append_child(span, tab)?;
        self.document.insert_before(parent, span, before)?;
        Ok(Boundary {
            node: parent,
            offset: self.document.index_of(span) + 1,
        })
    }

    /// Breaks the paragraph at `at`; the caret at the start of the new
    /// one.
    pub(crate) fn break_paragraph(&mut self, at: Boundary) -> Done<Boundary> {
        self.split_paragraph(at, false)
    }

    /// [`Edit::break_paragraph`]; one of the same kind whatever is in it,
    /// if so said: no list left by an empty item, no heading ended.
    fn split_paragraph(&mut self, at: Boundary, same: bool) -> Done<Boundary> {
        let block = self.block_of(at.node);
        let tag = self.document.tag(block).unwrap_or("").to_owned();
        if tag == "pre" {
            return self.break_line(at, false);
        }
        if tag == "li"
            && !same
            && !self
                .document
                .children(block)
                .any(|n| self.shows_more(n) || self.stands(n))
        {
            return self.leave_list(block);
        }
        let ends = self.at_end(block, at);
        let starts = self.at_start(block, at);
        let heading = matches!(tag.as_str(), "h1" | "h2" | "h3" | "h4" | "h5" | "h6");
        let own = block == self.host || matches!(tag.as_str(), "td" | "th" | "body");
        let new = match own || (heading && ends && !same) {
            true => self.document.create_element("div")?,
            false => self.shallow(block)?,
        };
        if starts && !ends && !own {
            // An empty one before it; the caret stays.
            self.hold_open(new, None)?;
            let parent = self
                .document
                .parent(block)
                .ok_or(MutationError::NoSuchNode)?;
            self.document.insert_before(parent, new, Some(block))?;
            return Ok(at);
        }
        // What follows goes into it, in elements like those it was in.
        let mut moved: Vec<NodeId> = Vec::new();
        let mut around = at.node;
        let mut caret = None;
        if self.document.text(at.node).is_some() {
            let length = self.document.node_length(at.node);
            around = self
                .document
                .parent(at.node)
                .ok_or(MutationError::NoSuchNode)?;
            if at.offset < length {
                let after = match at.offset {
                    0 => at.node,
                    offset => self.document.split_text(at.node, offset)?,
                };
                caret = Some(Boundary {
                    node: after,
                    offset: 0,
                });
                moved.push(after);
            }
            let mut next = match moved.last() {
                Some(&last) => self.document.next_sibling(last),
                None => self.document.next_sibling(at.node),
            };
            while let Some(node) = next {
                if around == block && self.is_block(node) {
                    break;
                }
                moved.push(node);
                next = self.document.next_sibling(node);
            }
        } else {
            for node in self.document.children(at.node).skip(at.offset as usize) {
                if around == block && self.is_block(node) {
                    break;
                }
                moved.push(node);
            }
        }
        let mut inner = None;
        while around != block {
            let like = self.shallow(around)?;
            for node in std::mem::take(&mut moved) {
                self.document.append_child(like, node)?;
            }
            inner.get_or_insert(like);
            moved.push(like);
            let mut next = self.document.next_sibling(around);
            let parent = self
                .document
                .parent(around)
                .ok_or(MutationError::NoSuchNode)?;
            while let Some(node) = next {
                if parent == block && self.is_block(node) {
                    break;
                }
                moved.push(node);
                next = self.document.next_sibling(node);
            }
            around = parent;
        }
        // Where it goes: after the block, or after the line in the host.
        let (parent, before) = if own {
            let last = moved
                .last()
                .copied()
                .filter(|&n| self.document.parent(n) == Some(block));
            let after = last
                .or_else(|| self.child_around(block, at.node))
                .or_else(|| {
                    at.offset
                        .checked_sub(1)
                        .filter(|_| at.node == block)
                        .and_then(|offset| self.child_at(Boundary { offset, ..at }))
                });
            let next = match after {
                Some(after) => self.document.next_sibling(after),
                None => self.document.first_child(block),
            };
            (block, next)
        } else {
            let parent = self
                .document
                .parent(block)
                .ok_or(MutationError::NoSuchNode)?;
            (parent, self.document.next_sibling(block))
        };
        for node in moved {
            // What holds nothing stays at the end of the paragraph.
            let stays = ends
                && self.document.is_element(node)
                && self.document.parent(node) == Some(block)
                && !self.shows(node)
                && !self.stands(node);
            if !stays {
                self.document.append_child(new, node)?;
            }
        }
        self.document.insert_before(parent, new, before)?;
        if !self.shows(new) {
            let within = inner.unwrap_or(new);
            self.hold_open(within, self.document.first_child(within))?;
            caret = Some(Boundary {
                node: within,
                offset: 0,
            });
        }
        if !own && !self.document.children(block).any(|n| self.shows(n)) {
            self.hold_open(block, None)?;
        }
        Ok(caret.unwrap_or(Boundary {
            node: new,
            offset: 0,
        }))
    }

    /// Whether `node` shows more than the break that holds a line open.
    fn shows_more(&self, node: NodeId) -> bool {
        self.shows(node) && !self.is_break(node)
    }

    /// Enter in an empty list item: it leaves its list.
    fn leave_list(&mut self, item: NodeId) -> Done<Boundary> {
        let list = self
            .document
            .parent(item)
            .ok_or(MutationError::NoSuchNode)?;
        let parent = self
            .document
            .parent(list)
            .ok_or(MutationError::NoSuchNode)?;
        // In a list of a list's item: an item of the outer one.
        let (around, after, tag) = match self.document.tag(parent) {
            Some("li") => (
                self.document
                    .parent(parent)
                    .ok_or(MutationError::NoSuchNode)?,
                parent,
                "li",
            ),
            _ => (parent, list, "div"),
        };
        let rest: Vec<NodeId> = std::iter::successors(self.document.next_sibling(item), |&n| {
            self.document.next_sibling(n)
        })
        .collect();
        let made = self.document.create_element(tag)?;
        self.hold_open(made, None)?;
        let before = self.document.next_sibling(after);
        self.document.insert_before(around, made, before)?;
        if rest.iter().any(|&n| self.document.is_element(n)) {
            let like = self.shallow(list)?;
            for node in rest {
                self.document.append_child(like, node)?;
            }
            match tag {
                "li" => self.document.append_child(made, like)?,
                _ => self.document.insert_before(around, like, before)?,
            }
        }
        self.remove(item)?;
        if !self
            .document
            .children(list)
            .any(|n| self.document.is_element(n))
        {
            self.remove(list)?;
        }
        Ok(Boundary {
            node: made,
            offset: 0,
        })
    }
}

/// White space that collapses; not U+00A0.
fn is_collapsible(c: char) -> bool {
    matches!(c, ' ' | '\t' | '\n' | '\r' | '\u{c}')
}

/// `text` up to UTF-16 unit `offset`.
fn utf16_to(text: &str, offset: u32) -> String {
    let units: Vec<u16> = text.encode_utf16().take(offset as usize).collect();
    String::from_utf16_lossy(&units)
}

/// `text` from UTF-16 unit `offset`.
fn utf16_from(text: &str, offset: u32) -> String {
    let units: Vec<u16> = text.encode_utf16().skip(offset as usize).collect();
    String::from_utf16_lossy(&units)
}

#[cfg(test)]
mod tests;
