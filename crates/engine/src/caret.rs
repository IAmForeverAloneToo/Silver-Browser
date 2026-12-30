//! The places a caret can stand (G59, `docs/design/writing.md`): the
//! characters a document shows, in tree order, each with where it is in
//! the tree and on the page, grouped by the block they are set in and
//! by the line. A place is before one of them or after the last of its
//! block, so that the end of a paragraph and the start of the next are
//! two. The next place by character, word, line and paragraph is found
//! here for the mouse and the keys; where the standards say nothing, as
//! the reference browser was measured to do.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};

use dom::{Boundary, Document, NodeId};
use layout::DocumentLayout;
use paint::{ScrollOffsets, Step, Viewport};
use style::Styles;
use style::computed::{Display, UserSelect, Visibility, WhiteSpaceCollapse};

use crate::highlight_spaces::block_of;
use crate::scripts::{Drawn, Slot, advances, map, match_text, text_fragments, text_fragments_near};

/// A character shown, or what stands as one: a line break, or a box on
/// the line such as an image's.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Unit {
    before: Boundary,
    after: Boundary,
    ch: char,
    /// The text box it is drawn in and its number there; none for a
    /// space a line broke at, and for what is not text.
    place: Option<(u32, u32)>,
    block: u32,
    line: u32,
    /// What it is selected with: the element that says it can be edited,
    /// and the one that `user-select: all` takes whole. No word goes
    /// from one to another.
    with: (Option<NodeId>, Option<NodeId>),
}

impl Unit {
    /// Whether it stands for a piece the page keeps from being edited,
    /// and not for an image or the like.
    fn is_uneditable(&self, document: &Document) -> bool {
        self.ch == OBJECT
            && self.place.is_none()
            && document
                .children(self.before.node)
                .nth(self.before.offset as usize)
                .is_some_and(|node| !is_object(document, node))
    }
}

/// How far the point is from the box, up or down and to the side.
fn away([left, top, width, height]: [f32; 4], x: f32, y: f32) -> (f32, f32) {
    let away = |at: f32, from: f32, to: f32| (from - at).max(at - to).max(0.0);
    (away(y, top, top + height), away(x, left, left + width))
}

/// What an image or a control on a line stands as.
const OBJECT: char = '\u{fffc}';

/// A place: a block, and the unit it is before, or the block's end.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct Place {
    block: u32,
    at: usize,
}

/// How far a move goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum By {
    Character,
    Word,
    /// To the line's edge.
    LineEdge,
    /// To the line above or below, near the x kept.
    Line,
    Paragraph,
    Document,
}

/// What `user-select` says of `node`, as used (CSS UI 4 section 6.1):
/// text that can be edited is always let in. The property is inherited,
/// as the reference browser has it, so an `auto` of an element's own is
/// let in inside a `none`; and what can be dragged is not.
pub(crate) fn used_user_select(document: &Document, styles: &Styles, node: NodeId) -> UserSelect {
    if editing_host(document, node).is_some() {
        return UserSelect::Text;
    }
    let elements = || {
        std::iter::once(node)
            .chain(document.flat_ancestors(node))
            .filter(|&n| document.is_element(n))
    };
    let own = elements().find_map(|n| styles.get(n));
    match own.map_or(UserSelect::Auto, |style| style.user_select) {
        UserSelect::Auto => {}
        known => return known,
    }
    let dragged = |n| {
        document
            .attr(n, "draggable")
            .is_some_and(|v| v.eq_ignore_ascii_case("true"))
    };
    match elements().any(dragged) {
        true => UserSelect::None,
        false => UserSelect::Text,
    }
}

/// Whether a press on `node` may begin a selection. Not every text that
/// may be selected may begin one: an `auto` says what is around it says,
/// so inside a `none` it is only selected from elsewhere, as the
/// reference browser has it.
pub(crate) fn may_begin(document: &Document, styles: &Styles, node: NodeId) -> bool {
    if editing_host(document, node).is_some() {
        return true;
    }
    for at in std::iter::once(node)
        .chain(document.flat_ancestors(node))
        .filter(|&n| document.is_element(n))
    {
        match styles.get(at).map(|style| style.user_select) {
            Some(UserSelect::None) => return false,
            Some(UserSelect::Auto) | None => {}
            Some(_) => return true,
        }
        let dragged = document.attr(at, "draggable");
        if dragged.is_some_and(|v| v.eq_ignore_ascii_case("true")) {
            return false;
        }
    }
    true
}

/// The element that says `node` can be edited: the nearest that says
/// anything of it.
fn editing_host(document: &Document, node: NodeId) -> Option<NodeId> {
    let (host, value) = std::iter::once(node)
        .chain(document.flat_ancestors(node))
        .find_map(|n| Some((n, document.attr(n, "contenteditable")?)))?;
    let known = ["", "true", "plaintext-only"];
    known
        .iter()
        .any(|k| value.eq_ignore_ascii_case(k))
        .then_some(host)
}

/// The outermost element of `user-select: all` around `node`.
pub(crate) fn whole_root(document: &Document, styles: &Styles, node: NodeId) -> Option<NodeId> {
    let mut found = None;
    for at in std::iter::once(node).chain(document.ancestors(node)) {
        if !document.is_element(at) {
            continue;
        }
        if used_user_select(document, styles, at) != UserSelect::All {
            break;
        }
        found = Some(at);
    }
    found
}

/// Whether what is inside `display`'s box is set apart from the lines
/// around it.
pub(crate) fn is_block(display: Display) -> bool {
    !matches!(display, Display::Inline | Display::Contents)
}

/// Whether `node` stands on its line as one thing, nothing in it a place.
pub(crate) fn is_object(document: &Document, node: NodeId) -> bool {
    matches!(
        document.tag(node),
        Some(
            "img"
                | "video"
                | "audio"
                | "canvas"
                | "iframe"
                | "embed"
                | "object"
                | "input"
                | "textarea"
                | "select"
                | "meter"
                | "progress"
        )
    ) || document.svg_tag(node).is_some()
}

/// Whether `node`, in what the user edits, stands there as one thing: an
/// object, or an element the page keeps from being edited, such as a
/// name mentioned in a message.
pub(crate) fn is_whole_in_host(document: &Document, node: NodeId) -> bool {
    is_object(document, node)
        || document
            .attr(node, "contenteditable")
            .is_some_and(|value| value.eq_ignore_ascii_case("false"))
}

/// Where what holds no text is drawn in a part of what may be edited: a
/// line of it is one a caret can stand on too.
#[derive(Debug, Default)]
pub(crate) struct Bare {
    /// The boxes of its blocks near the viewport, and of the images and
    /// the like in it: `[x, y, width, height]`.
    pub(crate) boxes: HashMap<NodeId, [f32; 4]>,
    /// The block each line break is in.
    pub(crate) blocks: HashMap<NodeId, NodeId>,
    /// Where the first line of a block of many breaks is, and how tall
    /// each is.
    pub(crate) lines: HashMap<NodeId, (f32, f32)>,
    /// The blocks that hold nothing to stand on and have a height.
    pub(crate) empty: Vec<NodeId>,
}

/// The characters a document shows.
pub(crate) struct Places<'a> {
    units: Vec<Unit>,
    drawn: Vec<Drawn<'a>>,
    /// Each block's units.
    blocks: Vec<std::ops::Range<usize>>,
    /// Each line's.
    lines: Vec<std::ops::Range<usize>>,
    fonts: &'a text::FontCollection,
    /// How far from the point asked for a line may be that is the
    /// nearest for certain: one further off was not read.
    reach: f32,
    /// The blocks before which there is text that was not read.
    unread: HashSet<usize>,
    /// Where the characters of a text drawn begin, once one is asked for.
    stops: RefCell<HashMap<u32, Vec<f32>>>,
}

/// `nodes` and every node around them: a walk that passes over the others
/// comes to all of them.
pub(crate) fn with_ancestors(
    document: &Document,
    nodes: impl Iterator<Item = NodeId>,
) -> HashSet<NodeId> {
    let mut out = HashSet::new();
    for node in nodes {
        for at in std::iter::once(node).chain(document.ancestors(node)) {
            if !out.insert(at) {
                break;
            }
        }
    }
    out
}

/// The elements with text in the blocks that those of `near` are in.
fn of_the_blocks(
    document: &Document,
    styles: &Styles,
    near: impl Iterator<Item = NodeId>,
) -> HashSet<NodeId> {
    let blocks: HashSet<NodeId> = near
        .filter_map(|element| Some(block_of(document, styles, element)?.0))
        .collect();
    let mut out = HashSet::new();
    for block in blocks {
        let mut stack = vec![block];
        while let Some(element) = stack.pop() {
            for child in document.children(element) {
                if document.text(child).is_some() {
                    out.insert(element);
                } else if styles.get(child).is_some_and(|s| !is_block(s.display)) {
                    stack.push(child);
                }
            }
        }
    }
    out
}

impl<'a> Places<'a> {
    /// With `near`, the paint order near the viewport, only those of the
    /// blocks with text there, each of these whole. Of what is in
    /// `within` alone, if that is given, and then all of it.
    pub(crate) fn of(
        document: &Document,
        styles: &Styles,
        layout: &'a DocumentLayout,
        (viewport, offsets): (Viewport, &dyn ScrollOffsets),
        fonts: &'a text::FontCollection,
        near: Option<&[Step<'a>]>,
        within: Option<NodeId>,
    ) -> Places<'a> {
        dom::hook!("engine::caret::places_of");
        let root = within.unwrap_or(document.root());
        let with_text = || -> HashSet<NodeId> {
            document
                .subtree(root)
                .filter(|&n| document.text(n).is_some())
                .filter_map(|n| document.parent(n))
                .collect()
        };
        let mut fragments = if let Some(near) = near {
            text_fragments_near(document, layout, near, |near| match within {
                Some(_) => with_text(),
                None => of_the_blocks(document, styles, near.keys().copied()),
            })
        } else {
            text_fragments(layout, viewport, offsets, &with_text())
        };
        let read: Option<HashSet<NodeId>> = near.map(|_| fragments.keys().copied().collect());
        // What the walk goes into: a block with none of them in it holds
        // nothing read. All of `within`, whose empty lines are places too.
        let around = read
            .as_ref()
            .filter(|_| within.is_none())
            .map(|read| with_ancestors(document, read.iter().copied()));
        let mut places = Places {
            units: Vec::new(),
            drawn: Vec::new(),
            blocks: Vec::new(),
            lines: Vec::new(),
            fonts,
            reach: near.map_or(f32::INFINITY, |_| viewport.height),
            unread: HashSet::new(),
            stops: RefCell::default(),
        };
        // The walk, a block's end coming after what is in it.
        enum Visit {
            Enter(NodeId),
            Leave,
        }
        let mut stack = vec![Visit::Enter(root)];
        // The first unit of the block being read.
        let mut start = 0;
        // Of the element whose text is read: where its boxes begin in
        // `drawn`, and its text nodes' characters.
        let mut matched = HashMap::new();
        // Of a parent, the last of its children counted and its number:
        // the next is counted from there, not from the first.
        let mut counted = HashMap::new();
        while let Some(visit) = stack.pop() {
            let node = match visit {
                Visit::Enter(node) => node,
                Visit::Leave => {
                    places.end_block(&mut start);
                    continue;
                }
            };
            if let Some(data) = document.text(node) {
                let Some(parent) = document.parent(node) else {
                    continue;
                };
                if read.as_ref().is_some_and(|read| !read.contains(&parent)) {
                    if data.contains(|c: char| !c.is_ascii_whitespace()) {
                        // What is read of the block around is whole.
                        let open = usize::from(places.units.len() > start);
                        places.unread.insert(places.blocks.len() + open);
                    }
                    continue;
                }
                let Some(style) = styles.get(parent) else {
                    continue;
                };
                if style.visibility != Visibility::Visible
                    || used_user_select(document, styles, parent) == UserSelect::None
                {
                    continue;
                }
                let slots = matched.entry(parent).or_insert_with(|| {
                    let boxes = fragments.remove(&parent).unwrap_or_default();
                    let slots = match_text(document, parent, &boxes);
                    let base = places.drawn.len() as u32;
                    places.drawn.extend(boxes);
                    (base, slots)
                });
                let Some(of_node) = slots.1.get(&node) else {
                    continue;
                };
                let breaks = matches!(
                    style.white_space.collapse,
                    WhiteSpaceCollapse::Preserve
                        | WhiteSpaceCollapse::PreserveBreaks
                        | WhiteSpaceCollapse::BreakSpaces
                );
                let with = (
                    editing_host(document, parent),
                    whole_root(document, styles, parent),
                );
                let mut offset = 0u32;
                for ch in data.chars() {
                    let width = ch.len_utf16() as u32;
                    let place = match of_node.get(offset as usize) {
                        Some(Slot::At((f, c))) => Some(Some((slots.0 + *f as u32, *c as u32))),
                        _ if ch == '\n' && breaks => Some(None),
                        // White space the layout took out: one is the room
                        // between what is before it on the line and after
                        // it, in whichever elements.
                        _ if ch.is_ascii_whitespace()
                            && places.units[start..]
                                .last()
                                .is_some_and(|u| !u.ch.is_ascii_whitespace()) =>
                        {
                            Some(None)
                        }
                        _ => None,
                    };
                    if let Some(place) = place {
                        let kept_break = ch == '\n' && breaks;
                        places.units.push(Unit {
                            before: Boundary { node, offset },
                            after: Boundary {
                                node,
                                offset: offset + width,
                            },
                            ch: match ch {
                                '\n' | '\t' | '\r' if !kept_break => ' ',
                                other => other,
                            },
                            place,
                            block: places.blocks.len() as u32,
                            line: 0,
                            with,
                        });
                    }
                    offset += width;
                }
                continue;
            }
            if document.is_element(node) {
                let Some(style) = styles.get(node) else {
                    continue;
                };
                if style.display == Display::None {
                    continue;
                }
                let line_break = document.tag(node) == Some("br");
                let whole = within.is_some() && is_whole_in_host(document, node);
                if (line_break || whole || is_object(document, node))
                    && let Some(parent) = document.parent(node)
                {
                    // One that is a block of its own is no stop.
                    if whole && is_block(style.display) && !is_object(document, node) {
                        places.end_block(&mut start);
                        continue;
                    }
                    let selected =
                        whole || used_user_select(document, styles, node) != UserSelect::None;
                    if selected && style.visibility == Visibility::Visible {
                        if line_break {
                            places.drop_room(start);
                        }
                        let (mut last, mut index) = *counted
                            .entry(parent)
                            .or_insert((document.first_child(parent), 0));
                        while let Some(child) = last.filter(|&child| child != node) {
                            last = document.next_sibling(child);
                            index += 1;
                        }
                        counted.insert(parent, (last, index));
                        let at = |offset| Boundary {
                            node: parent,
                            offset,
                        };
                        places.units.push(Unit {
                            before: at(index),
                            after: at(index + 1),
                            ch: if line_break { '\n' } else { OBJECT },
                            place: None,
                            block: places.blocks.len() as u32,
                            line: 0,
                            with: (
                                editing_host(document, parent),
                                whole_root(document, styles, parent),
                            ),
                        });
                    }
                    continue;
                }
                if is_block(style.display) {
                    places.end_block(&mut start);
                    if around
                        .as_ref()
                        .is_some_and(|around| !around.contains(&node))
                    {
                        if document.first_child(node).is_some() {
                            places.unread.insert(places.blocks.len());
                        }
                        continue;
                    }
                    stack.push(Visit::Leave);
                }
            }
            let from = stack.len();
            stack.extend(document.children(node).map(Visit::Enter));
            stack[from..].reverse();
        }
        places.end_block(&mut start);
        places.set_lines();
        places
    }

    /// Takes back white space not drawn with nothing after it on its
    /// line, of the block that began at `start`.
    fn drop_room(&mut self, start: usize) {
        let room = |u: &Unit| u.place.is_none() && u.ch == ' ';
        if self.units[start..].last().is_some_and(room) {
            self.units.pop();
        }
    }

    /// Ends the block being read, if it has anything.
    fn end_block(&mut self, start: &mut usize) {
        self.drop_room(*start);
        if *start < self.units.len() {
            self.blocks.push(*start..self.units.len());
            *start = self.units.len();
        }
    }

    /// Finds the lines: a new one with each block, after each break, and
    /// where a text box stands below the line so far.
    fn set_lines(&mut self) {
        let mut start = 0;
        let mut extent: Option<(f32, f32)> = None;
        let mut last_box = None;
        for i in 0..self.units.len() {
            let unit = self.units[i];
            let of_box = unit.place.map(|(f, _)| f);
            let bounds = of_box
                .filter(|_| of_box != last_box)
                .and_then(|f| self.drawn.get(f as usize))
                .map(|d| map(&d.matrix, d.rect));
            let broken = i > 0
                && (self.units[i - 1].block != unit.block
                    || self.units[i - 1].ch == '\n'
                    || bounds
                        .zip(extent)
                        .is_some_and(|([_, y, _, h], (top, bottom))| {
                            let middle = y + h / 2.0;
                            middle < top || middle >= bottom
                        }));
            if broken {
                self.lines.push(start..i);
                start = i;
                extent = None;
            }
            if let Some([_, y, _, h]) = bounds {
                extent = Some(extent.map_or((y, y + h), |(a, b)| (a.min(y), b.max(y + h))));
            }
            if of_box.is_some() {
                last_box = of_box;
            }
            self.units[i].line = self.lines.len() as u32;
        }
        if start < self.units.len() {
            self.lines.push(start..self.units.len());
        }
    }

    /// The first place and the last.
    pub(crate) fn ends(&self) -> Option<(Place, Place)> {
        let last = self.blocks.len().checked_sub(1)?;
        Some((
            Place { block: 0, at: 0 },
            Place {
                block: last as u32,
                at: self.blocks[last].end,
            },
        ))
    }

    /// [`Self::nearest`], where what is around `at` was read: `at` is in
    /// a text of a block that was.
    pub(crate) fn nearest_read(&self, document: &Document, at: Boundary) -> Option<Place> {
        let read = self.reach == f32::INFINITY
            || self.units.iter().any(|unit| unit.before.node == at.node)
                && document.text(at.node).is_some();
        read.then(|| self.nearest(document, at)).flatten()
    }

    /// The place nearest `at` in the tree: before the first character
    /// after it, or the end of a block it is at.
    pub(crate) fn nearest(&self, document: &Document, at: Boundary) -> Option<Place> {
        use std::cmp::Ordering::{Equal, Greater, Less};
        let (_, last) = self.ends()?;
        // Before a unit, or inside it.
        let i = self
            .units
            .partition_point(|u| document.compare_boundaries(u.after, at) != Some(Greater));
        let Some(unit) = self.units.get(i) else {
            return Some(last);
        };
        if i > 0 && self.units[i - 1].block != unit.block {
            let end = self.units[i - 1];
            let same = document.compare_boundaries(end.after, at) == Some(Equal);
            // Past the end of the text and still in its element.
            let within = document.compare_boundaries(end.after, at) == Some(Less)
                && document
                    .parent(end.after.node)
                    .is_some_and(|p| document.is_inclusive_ancestor(p, at.node))
                && !document.is_inclusive_ancestor(at.node, unit.before.node);
            if same || within {
                return Some(Place {
                    block: end.block,
                    at: i,
                });
            }
        }
        Some(Place {
            block: unit.block,
            at: i,
        })
    }

    /// Where `place` is in the tree: after the character before it in
    /// its block. At a block's start, before its first character; or,
    /// as the `end` of a range, before what holds it in the block, as
    /// the reference browser says it. After a break, or a piece that may
    /// not be edited with text after it, before the next character,
    /// unless it is the `end`.
    pub(crate) fn boundary(&self, document: &Document, place: Place, end: bool) -> Boundary {
        let block = &self.blocks[place.block as usize];
        if place.at > block.start {
            let on_to = |next: &Unit| {
                let last = &self.units[place.at - 1];
                last.ch == '\n'
                    || document.text(next.before.node).is_some() && last.is_uneditable(document)
            };
            let on = place.at < block.end && on_to(&self.units[place.at]);
            return match on && !end {
                true => self.units[place.at].before,
                false => self.units[place.at - 1].after,
            };
        }
        let first = self.units[place.at].before;
        if !end || document.text(first.node).is_none() {
            return first;
        }
        match document.parent(first.node) {
            Some(parent) => Boundary {
                node: parent,
                offset: document.index_of(first.node),
            },
            None => first,
        }
    }

    /// Where a range that begins at `place` does: before the character
    /// there, in that character's own text.
    pub(crate) fn first_of(&self, document: &Document, place: Place) -> Boundary {
        let block = &self.blocks[place.block as usize];
        match place.at < block.end {
            true => self.units[place.at].before,
            false => self.boundary(document, place, false),
        }
    }

    fn block(&self, place: Place) -> std::ops::Range<usize> {
        self.blocks[place.block as usize].clone()
    }

    /// The line `place` is on: its next character's, or at the end of
    /// its block or before a break, its last one's.
    fn line(&self, place: Place) -> usize {
        let block = self.block(place);
        let unit = if place.at < block.end {
            place.at
        } else {
            place.at - 1
        };
        self.units[unit].line as usize
    }

    /// The last place of line `line`: before the break or the space it
    /// ends with, if the block goes on after it.
    fn line_end(&self, line: usize) -> Place {
        let range = &self.lines[line];
        let last = self.units[range.end - 1];
        let ends_block = self.blocks[last.block as usize].end == range.end;
        let at = match last.ch {
            '\n' => range.end - 1,
            c if c.is_whitespace() && !ends_block => range.end - 1,
            _ => range.end,
        };
        // Where a line broke without a space, its end is the next one's
        // start.
        Place {
            block: last.block,
            at,
        }
    }

    fn line_start(&self, line: usize) -> Place {
        let at = self.lines[line].start;
        Place {
            block: self.units[at].block,
            at,
        }
    }

    /// The boundaries of the segments of `block`'s text: words, or
    /// characters as they are seen.
    fn segments(&self, block: std::ops::Range<usize>, words: bool) -> Vec<usize> {
        let units = &self.units[block.clone()];
        let text: String = units.iter().map(|u| u.ch).collect();
        let mut out = Vec::new();
        let mut utf16 = 0;
        let mut at = 0;
        for stop in js::text_segments(&text, words) {
            while utf16 < stop && at < units.len() {
                utf16 += units[at].ch.len_utf16();
                at += 1;
            }
            out.push(block.start + at);
        }
        // What is selected apart ends a segment too.
        let apart = |i: &usize| self.units[i - 1].with != self.units[*i].with;
        out.extend((block.start + 1..block.end).filter(apart));
        out.sort_unstable();
        out.dedup();
        out
    }

    /// The word at `place`, the white space after it with it, as a
    /// double click selects.
    pub(crate) fn word_at(&self, place: Place) -> (Place, Place) {
        let block = self.block(place);
        let stops = self.segments(block.clone(), true);
        let at = place.at.min(block.end.saturating_sub(1)).max(block.start);
        let start = stops
            .iter()
            .copied()
            .rfind(|&s| s <= at)
            .unwrap_or(block.start);
        let mut end = stops.iter().copied().find(|&s| s > at).unwrap_or(block.end);
        if self.units[start].ch != '\n' {
            end = self.past_spaces(end, block.end);
        }
        let of = |at| Place {
            block: place.block,
            at,
        };
        (of(start), of(end))
    }

    fn past_spaces(&self, mut at: usize, end: usize) -> usize {
        let from = at;
        while at < end
            && self.units[at].ch.is_whitespace()
            && self.units[at].ch != '\n'
            && from
                .checked_sub(1)
                .is_none_or(|i| self.units[i].with == self.units[at].with)
        {
            at += 1;
        }
        at
    }

    /// The paragraph at `place`, a block's text between its breaks, and
    /// the break it ends with: the next block's start, if it is the
    /// last of its own.
    pub(crate) fn paragraph_at(&self, place: Place) -> Option<(Place, Place)> {
        let block = self.block(place);
        let start = (block.start..place.at)
            .rev()
            .find(|&i| self.units[i].ch == '\n')
            .map_or(block.start, |i| i + 1);
        let end = (place.at..block.end).find(|&i| self.units[i].ch == '\n');
        let of = |at| Place {
            block: place.block,
            at,
        };
        let end = match end {
            Some(i) => of(i + 1),
            None if self.unread.contains(&(place.block as usize + 1)) => return None,
            None => self.next_block(place).unwrap_or(of(block.end)),
        };
        Some((of(start), end))
    }

    /// The end of the paragraph at `place`, before the break it ends
    /// with, or its start.
    pub(crate) fn paragraph_edge(&self, place: Place, forward: bool) -> Place {
        let block = self.block(place);
        let breaks = |&i: &usize| self.units[i].ch == '\n';
        let at = match forward {
            true => (place.at..block.end).find(breaks).unwrap_or(block.end),
            false => (block.start..place.at)
                .rfind(breaks)
                .map_or(block.start, |i| i + 1),
        };
        Place {
            block: place.block,
            at,
        }
    }

    fn next_block(&self, place: Place) -> Option<Place> {
        let block = place.block + 1;
        self.blocks.get(block as usize).map(|range| Place {
            block,
            at: range.start,
        })
    }

    fn previous_block_end(&self, place: Place) -> Option<Place> {
        let block = place.block.checked_sub(1)?;
        Some(Place {
            block,
            at: self.blocks[block as usize].end,
        })
    }

    /// The place `by` after `place`, or before it; itself where there
    /// is none. `x` is where a move by lines keeps to, set by the first.
    pub(crate) fn moved(&self, place: Place, by: By, forward: bool, x: &mut Option<f32>) -> Place {
        let block = self.block(place);
        let of = |at| Place {
            block: place.block,
            at,
        };
        match by {
            By::Character if forward => self
                .segments(block, false)
                .into_iter()
                .find(|&s| s > place.at)
                .map(of)
                .or_else(|| self.next_block(place))
                .unwrap_or(place),
            By::Character => self
                .segments(block, false)
                .into_iter()
                .rfind(|&s| s < place.at)
                .map(of)
                .or_else(|| self.previous_block_end(place))
                .unwrap_or(place),
            By::Word if forward => {
                if place.at >= block.end {
                    return self.next_block(place).unwrap_or(place);
                }
                let end = self
                    .segments(block.clone(), true)
                    .into_iter()
                    .find(|&s| s > place.at)
                    .unwrap_or(block.end);
                of(self.past_spaces(end, block.end))
            }
            By::Word => {
                let mut at = place.at;
                while at > block.start && self.units[at - 1].ch.is_whitespace() {
                    at -= 1;
                }
                if at == block.start {
                    return match self.previous_block_end(place) {
                        Some(end) => self.moved(end, By::Word, false, x),
                        None => of(block.start),
                    };
                }
                let start = self
                    .segments(block.clone(), true)
                    .into_iter()
                    .rfind(|&s| s < at)
                    .unwrap_or(block.start);
                of(start)
            }
            By::LineEdge if forward => self.line_end(self.line(place)),
            By::LineEdge => self.line_start(self.line(place)),
            By::Line => {
                let line = self.line(place);
                let x = *x.get_or_insert_with(|| self.x_of(place));
                match self.line_by(line, forward) {
                    Some(to) => self.at_x(to, x),
                    None if forward => self.line_end(line),
                    None => self.line_start(line),
                }
            }
            By::Paragraph => {
                let mut at = place;
                let own = self.paragraph_at(place);
                loop {
                    let next = self.moved(at, By::Line, forward, x);
                    if next == at || self.paragraph_at(next) != own {
                        return next;
                    }
                    at = next;
                }
            }
            By::Document => match self.ends() {
                Some((_, last)) if forward => last,
                Some((first, _)) => first,
                None => place,
            },
        }
    }

    fn line_by(&self, line: usize, forward: bool) -> Option<usize> {
        if forward {
            Some(line + 1).filter(|&l| l < self.lines.len())
        } else {
            line.checked_sub(1)
        }
    }

    /// The viewport's left and right edges of a unit drawn, and its top
    /// and bottom.
    fn edges(&self, unit: &Unit) -> Option<[f32; 4]> {
        let (f, c) = unit.place?;
        let drawn = self.drawn.get(f as usize)?;
        let mut stops = self.stops.borrow_mut();
        let stops = stops
            .entry(f)
            .or_insert_with(|| advances(drawn.fragment, self.fonts));
        let stop = |n: usize| stops.get(n).or(stops.last()).copied().unwrap_or(0.0);
        let (a, b) = (stop(c as usize), stop(c as usize + 1));
        let r = drawn.rect;
        let [x, y, w, h] = map(
            &drawn.matrix,
            paint::Rect {
                x: r.x + a.min(b),
                y: r.y,
                w: (a - b).abs(),
                h: r.h,
            },
        );
        Some([x, y, x + w, y + h])
    }

    fn x_of(&self, place: Place) -> f32 {
        let line = &self.lines[self.line(place)];
        let next = self
            .units
            .get(place.at)
            .filter(|_| line.contains(&place.at));
        if let Some([x, ..]) = next.and_then(|u| self.edges(u)) {
            return x;
        }
        self.units[line.start..place.at.min(line.end)]
            .iter()
            .rev()
            .find_map(|u| self.edges(u))
            .map_or(0.0, |[_, _, right, _]| right)
    }

    /// Whether the line of `place` stands near the viewport, or has
    /// nothing drawn: one read as further off is on no line's side.
    pub(crate) fn is_near(&self, place: Place) -> bool {
        let line = self.lines[self.line(place)].clone();
        self.units[line]
            .iter()
            .find_map(|u| self.edges(u))
            .is_none_or(|[_, top, ..]| top < 1.0e29)
    }

    /// Where a caret at `place` is drawn, `(x, top, height)`: after the
    /// character before it on its line, else before the next; on an empty
    /// line, below the one before it. `object` gives the box of what
    /// stands at a boundary. `None` where the block has nothing drawn.
    pub(crate) fn drawn_at(
        &self,
        place: Place,
        object: &dyn Fn(Boundary) -> Option<[f32; 4]>,
    ) -> Option<(f32, f32, f32)> {
        let block = self.block(place);
        let edges = |i: usize| {
            let unit = &self.units[i];
            match unit.ch {
                OBJECT if unit.place.is_none() => {
                    object(unit.before).map(|[x, y, w, h]| [x, y, x + w, y + h])
                }
                _ => self.edges(unit),
            }
        };
        let line = |i: usize| self.units[i].line;
        let own = match place.at < block.end {
            true => Some(line(place.at)),
            false => (self.units[place.at - 1].ch != '\n').then(|| line(place.at - 1)),
        };
        let on = |i: &usize| Some(line(*i)) == own;
        let before = (block.start..place.at).rev().take_while(on).find_map(edges);
        if let Some([_, top, right, bottom]) = before {
            return Some((right, top, bottom - top));
        }
        let after = (place.at..block.end).take_while(on).find_map(edges);
        if let Some([left, top, _, bottom]) = after {
            return Some((left, top, bottom - top));
        }
        let mut last = (block.start..place.at).rev();
        let (i, [_, top, _, bottom]) = last.find_map(|i| Some((i, edges(i)?)))?;
        let own = own.unwrap_or(line(place.at - 1) + 1);
        let first = (block.start..=i).filter(|&j| line(j) == line(i));
        let left = first.clone().find_map(edges).map_or(0.0, |[left, ..]| left);
        let height = bottom - top;
        Some((left, top + (own - line(i)) as f32 * height, height))
    }

    /// The range a deletion takes from `from` to `to`, a place after it:
    /// what is before the first character stays out, as the reference
    /// browser says it; around a piece that may not be edited, from the
    /// text before it to the text after.
    pub(crate) fn taken(
        &self,
        document: &Document,
        from: Place,
        to: Place,
    ) -> (Boundary, Boundary) {
        let one = from.block == to.block && from.at < to.at;
        match self.units.get(from.at).filter(|_| one) {
            Some(first) if first.is_uneditable(document) => (
                self.boundary(document, from, false),
                self.boundary(document, to, false),
            ),
            Some(first) => (first.before, self.boundary(document, to, true)),
            None => (
                self.boundary(document, from, false),
                self.boundary(document, to, true),
            ),
        }
    }

    /// Whether `at` is just before or after a character shown.
    pub(crate) fn is_place(&self, document: &Document, at: Boundary) -> bool {
        self.nearest(document, at).is_some_and(|place| {
            let around = [place.at.checked_sub(1), Some(place.at)];
            around
                .into_iter()
                .flatten()
                .filter_map(|i| self.units.get(i))
                .any(|u| u.before == at || u.after == at)
        })
    }

    /// The place nearest the point: on the nearest line, up or down
    /// first, then to the side; none where a line not read may be nearer.
    pub(crate) fn at_point(&self, x: f32, y: f32) -> Option<Place> {
        let (_, line) = self.line_at(x, y)?;
        Some(self.at_x(line, x))
    }

    /// The line of text nearest the point, and how far it is, up or down
    /// and to the side.
    fn line_at(&self, x: f32, y: f32) -> Option<((f32, f32), usize)> {
        let mut best: Option<((f32, f32), usize)> = None;
        for (i, line) in self.lines.iter().enumerate() {
            let boxes = self.units[line.clone()]
                .iter()
                .filter_map(|u| u.place)
                .map(|(f, _)| f);
            let mut last = None;
            for f in boxes {
                if last.replace(f) == Some(f) {
                    continue;
                }
                let Some(d) = self.drawn.get(f as usize) else {
                    continue;
                };
                let far = away(map(&d.matrix, d.rect), x, y);
                if best.is_none_or(|(near, _)| far < near) {
                    best = Some((far, i));
                }
            }
        }
        best.filter(|((off, _), _)| *off < self.reach)
    }

    /// Where the caret goes for the point if a line without text is
    /// nearer to it than any with: an empty line, before or after an
    /// image alone on its line, or the start of an empty block.
    pub(crate) fn bare_at(
        &self,
        document: &Document,
        (x, y): (f32, f32),
        bare: &Bare,
    ) -> Option<Boundary> {
        let mut best = self.line_at(x, y).map(|(far, _)| (far, None));
        let mut offer = |rect: [f32; 4], at: Boundary| {
            let far = away(rect, x, y);
            if best.is_none_or(|(near, _)| far < near) {
                best = Some((far, Some(at)));
            }
        };
        // A box may hold thousands of lines: each parent's children are
        // read once.
        let read: RefCell<HashMap<NodeId, Vec<NodeId>>> = RefCell::default();
        let child = |at: Boundary| {
            let mut read = read.borrow_mut();
            let children = read
                .entry(at.node)
                .or_insert_with(|| document.children(at.node).collect());
            children.get(at.offset as usize).copied()
        };
        let object = |at: Boundary| bare.boxes.get(&child(at)?).copied();
        // The last empty line: where it is, and the number after its own
        // with its block.
        let mut drawn: Option<(f32, f32, f32)> = None;
        let mut next = None;
        for (i, line) in self.lines.iter().enumerate() {
            let units = &self.units[line.clone()];
            if units.iter().any(|unit| unit.place.is_some()) {
                continue;
            }
            let mut objects = units
                .iter()
                .filter(|unit| unit.ch == OBJECT)
                .filter_map(|unit| Some((unit, object(unit.before)?)))
                .peekable();
            if objects.peek().is_some() {
                for (unit, rect) in objects {
                    let [left, _, width, _] = rect;
                    let at = match x > left + width / 2.0 {
                        true => unit.after,
                        false => unit.before,
                    };
                    offer(rect, at);
                }
                continue;
            }
            let start = self.line_start(i);
            let first = self.units[self.block(start).start].line as usize;
            drawn = match next == Some((i, start.block)) {
                true => drawn.map(|(left, top, height)| (left, top + height, height)),
                false => self.drawn_at(start, &object),
            };
            next = Some((i + 1, start.block));
            let rect = match drawn {
                Some((left, top, height)) => Some([left, top, 0.0, height]),
                None => child(units[0].before)
                    .and_then(|node| bare.blocks.get(&node))
                    .and_then(|block| {
                        let [left, top, width, height] = *bare.boxes.get(block)?;
                        Some(match bare.lines.get(block) {
                            Some((top, tall)) => {
                                [left, top + (i - first) as f32 * tall, width, *tall]
                            }
                            None => [left, top, width, height],
                        })
                    }),
            };
            if let Some(rect) = rect {
                offer(rect, self.boundary(document, start, false));
            }
        }
        let mut nodes: Vec<NodeId> = self.units.iter().map(|unit| unit.before.node).collect();
        nodes.dedup();
        let stood = with_ancestors(document, nodes.into_iter());
        for &node in &bare.empty {
            if let Some(rect) = bare.boxes.get(&node).filter(|_| !stood.contains(&node)) {
                offer(*rect, Boundary { node, offset: 0 });
            }
        }
        best?.1
    }

    /// The place on line `line` nearest `x`.
    fn at_x(&self, line: usize, x: f32) -> Place {
        let end = self.line_end(line);
        let range = self.lines[line].clone();
        let mut best = (f32::MAX, self.line_start(line).at);
        for i in range.start..end.at.max(range.start) {
            let Some([left, _, right, _]) = self.edges(&self.units[i]) else {
                continue;
            };
            for (edge, at) in [(left, i), (right, i + 1)] {
                let far = (edge - x).abs();
                if far < best.0 {
                    best = (far, at);
                }
            }
        }
        Place {
            block: end.block,
            at: best.1,
        }
    }
}
