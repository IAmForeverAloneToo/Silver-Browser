//! Typing in what a page lets the user edit (G59,
//! `docs/design/writing.md`): the keys and the text that change it, each
//! with its `beforeinput`, which may refuse it, its edit by
//! [`crate::editable`] and its `input`. The order of the events and
//! their target ranges is the reference browser's, as it was measured
//! (December 2026).

use std::collections::{HashMap, HashSet};

use dom::{Boundary, NodeId};
use layout::FragmentKind;
use paint::DisplayItem;
use style::computed::Display;

use crate::caret::{By, is_whole_in_host};
use crate::editable::{Edit, Like};
use crate::highlight_spaces::block_of;
use crate::near::{self, first_box};
use crate::{Engine, Key, Reveal, focus, scripts};

/// What an edit does once what was selected is out.
enum Change<'a> {
    Delete,
    Text(&'a str),
    /// The user's paste of plain text, of any number of lines.
    Paste(&'a str),
    Paragraph,
    Line,
}

/// The formatting deleted around the caret, which typing goes on in as
/// long as the caret is where it was left.
#[derive(Debug, Clone)]
pub(crate) struct TypingStyle {
    at: Boundary,
    style: Vec<Like>,
}

impl Engine {
    /// The editing host the keys move the caret in: the one the
    /// selection's focus is in, while it or something in it has the focus.
    pub(crate) fn editing_host(&self) -> Option<NodeId> {
        self.focused_host_of(self.shown.document.selection()?.1)
    }

    /// The editing host an edit changes: the one the selection's anchor is
    /// in, as in the reference browser. A selection that began outside, or
    /// in a piece that may not be edited, edits nothing.
    pub(crate) fn edited_host(&self) -> Option<NodeId> {
        self.focused_host_of(self.shown.document.selection()?.0)
    }

    /// The editing host `at` is in and may be edited in, while it or
    /// something in it has the focus.
    fn focused_host_of(&self, at: Boundary) -> Option<NodeId> {
        let document = &self.shown.document;
        let focused = document.focused()?;
        let host = host_of(document, at)?;
        document
            .is_inclusive_ancestor(host, focused)
            .then_some(host)
    }

    /// What of the selection an edit of `host` takes the place of: it
    /// ends where the host does, and before a piece in it that may not be
    /// edited. A selection drawn back into such a piece takes nothing, as
    /// in the reference browser.
    fn edited_range(&self, host: NodeId) -> Option<(Boundary, Boundary)> {
        use std::cmp::Ordering::Less;
        let document = &self.shown.document;
        let (anchor, focus) = document.selection()?;
        if host_of(document, anchor) != Some(host) {
            return None;
        }
        let back = document.compare_boundaries(focus, anchor)? == Less;
        let to = if host_of(document, focus) == Some(host) {
            focus
        } else if !document.is_inclusive_ancestor(host, focus.node) {
            Boundary {
                node: host,
                offset: match back {
                    true => 0,
                    false => document.node_length(host),
                },
            }
        } else {
            if back {
                return None;
            }
            let piece = std::iter::once(focus.node)
                .chain(document.ancestors(focus.node))
                .take_while(|&n| n != host)
                .filter(|&n| document.is_element(n) && !focus::editable(document, n))
                .last()?;
            Boundary {
                node: document.parent(piece)?,
                offset: document.index_of(piece),
            }
        };
        Some(match back {
            true => (to, anchor),
            false => (anchor, to),
        })
    }

    /// Whether only plain text may be put in `host`.
    fn plain_only(&self, host: NodeId) -> bool {
        self.shown
            .document
            .attr(host, "contenteditable")
            .is_some_and(|v| v.eq_ignore_ascii_case("plaintext-only"))
    }

    /// The selection's ends in the document's order.
    pub(crate) fn selected_range(&self) -> Option<(Boundary, Boundary)> {
        let document = &self.shown.document;
        let (anchor, focus) = document.selection()?;
        match document.compare_boundaries(anchor, focus)? {
            std::cmp::Ordering::Greater => Some((focus, anchor)),
            _ => Some((anchor, focus)),
        }
    }

    /// The range a deletion from the caret takes out: to the next place
    /// `by`, or what is selected.
    fn deletion(&mut self, host: NodeId, by: By, forward: bool) -> Option<(Boundary, Boundary)> {
        let (start, end) = self.edited_range(host)?;
        let (anchor, focus) = self.shown.document.selection()?;
        if anchor != focus {
            return Some((start, end));
        }
        // Backspace takes a character's last mark alone, though not a
        // part of a pictograph.
        if by == By::Character
            && !forward
            && let Some(text) = self.shown.document.text(start.node)
            && let Some(from) = backspace_from(text, start.offset)
            && self.shown_character_before(host, start)
        {
            let from = Boundary {
                offset: from,
                ..start
            };
            return Some((from, start));
        }
        self.with_places_in(host, |places, document| {
            let at = places.nearest(document, start)?;
            let to = places.moved(at, by, forward, &mut None);
            // Told of all the same, with nothing in its range.
            if at == to {
                return Some((start, start));
            }
            Some(match forward {
                true => (
                    places.boundary(document, at, false),
                    places.boundary(document, to, true),
                ),
                false => places.taken(document, to, at),
            })
        })
    }

    /// Whether the character before `at` in its text is one that is
    /// seen: not white space collapsed away.
    fn shown_character_before(&mut self, host: NodeId, at: Boundary) -> bool {
        self.with_places_in(host, |places, document| {
            let place = places.nearest(document, at)?;
            let before = places.moved(place, By::Character, false, &mut None);
            let from = places.boundary(document, before, false);
            Some(from.node == at.node && from.offset < at.offset)
        })
        .unwrap_or(false)
    }

    /// A key's default action in an editing host that is no typing: a
    /// deletion. Whether it had one.
    pub(crate) fn delete_key(&mut self, key: &Key) -> bool {
        let Some(host) = self.edited_host() else {
            // Nothing there may be edited, and the key is the caret's.
            let deletes = matches!(key.key.as_str(), "Backspace" | "Delete");
            return deletes && self.editing_host().is_some();
        };
        let m = self.modifiers;
        let mac = cfg!(target_os = "macos");
        let (word, other) = match mac {
            true => (m.alt, m.ctrl || m.meta),
            false => (m.ctrl, m.alt || m.meta),
        };
        let forward = match key.key.as_str() {
            _ if other => return false,
            "Backspace" => false,
            "Delete" => true,
            _ => return false,
        };
        let (by, input_type) = match (word, forward) {
            (true, true) => (By::Word, "deleteWordForward"),
            (true, false) => (By::Word, "deleteWordBackward"),
            (false, true) => (By::Character, "deleteContentForward"),
            (false, false) => (By::Character, "deleteContentBackward"),
        };
        if let Some(range) = self.deletion(host, by, forward) {
            self.edit_page(host, (input_type, None), range, &Change::Delete, |engine| {
                engine.deletion(host, by, forward)
            });
        }
        true
    }

    /// Whether `key` types: a character or Enter, with no shortcut's
    /// modifier held but as AltGr.
    pub(crate) fn types(&self, key: &Key) -> bool {
        let m = self.modifiers;
        let text = key.text.as_deref().unwrap_or("");
        !((m.ctrl && !m.alt) || m.meta)
            && (key.key == "Enter" || text.chars().any(|c| !c.is_control()))
    }

    /// A key that types, after its `keypress`: a character, or Enter.
    /// Whether an editing host took it.
    pub(crate) fn type_in_page(&mut self, key: &Key) -> bool {
        let Some(host) = self.edited_host().filter(|_| self.types(key)) else {
            return false;
        };
        if key.key == "Enter" {
            let line = self.modifiers.shift || self.plain_only(host);
            let (input_type, change) = match line {
                true => ("insertLineBreak", Change::Line),
                false => ("insertParagraph", Change::Paragraph),
            };
            return self.change_selected(host, (input_type, None), &change);
        }
        match &key.text {
            Some(text) if !text.is_empty() && !text.chars().any(char::is_control) => {
                self.change_selected(host, ("insertText", Some(text)), &Change::Text(text))
            }
            _ => false,
        }
    }

    /// Text an input method committed, put in the editing host the
    /// selection is in. Whether there is one.
    pub(crate) fn commit_in_page(&mut self, text: &str) -> bool {
        match self.edited_host() {
            Some(host) => {
                self.change_selected(host, ("insertText", Some(text)), &Change::Text(text))
            }
            None => false,
        }
    }

    /// The user's paste of `text` in the editing host the selection is in.
    /// Whether there is one.
    pub(crate) fn paste_in_page(&mut self, text: &str) -> bool {
        match self.edited_host() {
            Some(host) => {
                let data = self.plain_only(host).then_some(text);
                self.change_selected(host, ("insertFromPaste", data), &Change::Paste(text))
            }
            None => false,
        }
    }

    /// What is selected in an editing host cut out (`deleteByCut`), its
    /// text given.
    pub(crate) fn cut_from_page(&mut self) -> Option<String> {
        let host = self.edited_host()?;
        let text = self.copy()?;
        let range = self.edited_range(host)?;
        self.edit_page(
            host,
            ("deleteByCut", None),
            range,
            &Change::Delete,
            |engine| engine.edited_range(host),
        );
        Some(text)
    }

    /// `change` made where the selection is, in its place.
    fn change_selected(
        &mut self,
        host: NodeId,
        event: (&str, Option<&str>),
        change: &Change<'_>,
    ) -> bool {
        let Some(range) = self.typed_over(host) else {
            return false;
        };
        self.edit_page(host, event, range, change, |engine| engine.typed_over(host));
        true
    }

    /// The range that what is typed takes the place of: what is selected,
    /// or the caret. One an element holds, or the start of a text, is
    /// first put where the reference browser has it: in the block it is
    /// shown in, after the character before it.
    fn typed_over(&mut self, host: NodeId) -> Option<(Boundary, Boundary)> {
        let (start, end) = self.edited_range(host)?;
        let in_text = self.shown.document.text(start.node).is_some();
        if start != end || (in_text && start.offset > 0) {
            return Some((start, end));
        }
        // An empty block that has a height is a place of its own.
        if !in_text
            && let Some(block) = self.caret_block(start)
            && self.is_bare(block)
        {
            return Some((start, start));
        }
        let shown = self.with_places_in(host, |places, document| {
            let place = places.nearest(document, start)?;
            let shown = places.boundary(document, place, false);
            (!in_text || document.text(shown.node).is_some()).then_some(shown)
        });
        let at = shown.unwrap_or(start);
        Some((at, at))
    }

    /// The elements in `host` that hold nothing and have a box of a size
    /// by their style, not in a line as text is: what an edit beside them
    /// leaves ([`Edit::standing`]).
    pub(crate) fn standing(&mut self, host: NodeId) -> HashSet<NodeId> {
        let empty = |engine: &Engine| -> HashSet<NodeId> {
            let document = &engine.shown.document;
            let Some(styled) = &engine.shown.styled else {
                return HashSet::new();
            };
            let has_box = |n: &NodeId| {
                styled.styles.get(*n).is_some_and(|style| {
                    !matches!(
                        style.display,
                        Display::Inline | Display::Contents | Display::None
                    )
                })
            };
            document
                .subtree(host)
                .filter(|&n| n != host && document.first_child(n).is_none())
                .filter(|&n| document.is_element(n) && document.tag(n) != Some("br"))
                .filter(has_box)
                .collect()
        };
        let mut found = empty(self);
        if found.is_empty() || self.viewport.0 == 0.0 {
            return HashSet::new();
        }
        self.layout(self.viewport.0);
        let mut sized = HashSet::new();
        if let Some(laid_out) = &self.shown.layout {
            for f in laid_out.layout.iter() {
                if f.generated.is_none() && f.w > 0.0 && f.h > 0.0 && found.remove(&f.node) {
                    sized.insert(f.node);
                }
            }
        }
        sized
    }

    /// An edit of `host` as the user makes it (Input Events 2): a
    /// `beforeinput` that names `range`; unless it is refused, the edit
    /// where `again` says it is by then, the caret after it, and `input`.
    fn edit_page(
        &mut self,
        host: NodeId,
        (input_type, data): (&str, Option<&str>),
        range: (Boundary, Boundary),
        change: &Change<'_>,
        again: impl FnOnce(&mut Engine) -> Option<(Boundary, Boundary)>,
    ) {
        let node = |at: Boundary| js::Field::Node(Some(scripts::handle(at.node)));
        let offset = |at: Boundary| js::Field::Number(f64::from(at.offset));
        let mut event = crate::editing::input_event("beforeinput", input_type, data, true);
        // Where only plain text goes in, no range is told of (as the
        // reference browser has it).
        if !self.plain_only(host) {
            event = event
                .with("startContainer", node(range.0))
                .with("startOffset", offset(range.0))
                .with("endContainer", node(range.1))
                .with("endOffset", offset(range.1));
            if let Change::Paste(text) = change {
                event = event.with("pasted", js::Field::String((*text).to_owned()));
            }
        }
        let target = js::Target::Node(scripts::handle(host));
        if self.fire(target, event) == Some(true) || self.edited_host() != Some(host) {
            return;
        }
        let Some((start, end)) = again(self) else {
            return;
        };
        self.cached_styles();
        let standing = self.standing(host);
        let before = self.shown.document.selection();
        let changes = self.shown.document.selection_changes();
        let kept = self.shown.typing_style.take();
        let version = self.shown.document.version();
        let deletes = start != end;
        if !deletes && matches!(change, Change::Delete) {
            return;
        }
        let shown = &mut self.shown;
        let styles = shown.styled.as_ref().map(|styled| &styled.styles);
        let mut edit = Edit::new(&mut shown.document, styles, host);
        edit.standing = standing;
        let taken_out = match deletes {
            true => edit.delete(start, end),
            false => Ok((start, Vec::new())),
        };
        // An error is a limit reached: what was done stays, and is told
        // of like any edit.
        let caret = taken_out.ok().map(|(at, mut style)| {
            if !deletes && let Some(kept) = kept.filter(|kept| kept.at == at) {
                style = kept.style;
            }
            match change {
                Change::Delete => {
                    if !style.is_empty() {
                        shown.typing_style = Some(TypingStyle { at, style });
                    }
                    Ok(at)
                }
                Change::Text(text) => edit.insert_text(at, text, &style),
                Change::Paste(text) => edit.paste(at, text, &style),
                Change::Paragraph => edit.break_paragraph(at),
                Change::Line => edit.break_line(at, true),
            }
            .unwrap_or(at)
        });
        let removed = std::mem::take(&mut edit.removed);
        shown.scripts.taken_out(&mut shown.document, removed);
        if caret.is_none() && self.shown.document.version() == version {
            return;
        }
        // Where a deletion stopped midway, the selection was kept by the
        // document.
        let kept = self.selected_range().map(|(start, _)| start);
        if let Some(caret) = caret.or(kept) {
            let _ = self.shown.document.select(caret, caret);
        }
        self.shown.document.selection_edited(before, changes);
        self.shown.selecting_x = None;
        self.state_changed();
        self.selection_changed();
        self.reveal_caret();
        let mut event = crate::editing::input_event("input", input_type, data, false);
        if let Change::Paste(text) = change {
            event = crate::editing::input_event("input", input_type, None, false)
                .with("pasted", js::Field::String((*text).to_owned()));
        }
        if self.shown.document.contains(host) {
            self.fire(js::Target::Node(scripts::handle(host)), event);
        }
    }
}

impl Engine {
    /// The box the caret's line is in: the element, its block.
    fn caret_block(&self, at: Boundary) -> Option<NodeId> {
        let document = &self.shown.document;
        let styles = &self.shown.styled.as_ref()?.styles;
        let element = match document.is_element(at.node) {
            true => at.node,
            false => document.parent(at.node)?,
        };
        Some(block_of(document, styles, element)?.0)
    }

    /// Where the caret in what the page lets the user edit is in the
    /// viewport, `(x, top, height)`; the selection's moving end.
    pub(crate) fn page_caret(&mut self) -> Option<(f32, f32, f32)> {
        let host = self.editing_host()?;
        let (_, at) = self.shown.document.selection()?;
        if self.viewport.0 == 0.0 {
            return None;
        }
        self.keep_near(near::Which::Beside);
        let boxes = self.object_boxes(host);
        let drawn = self.with_places_in(host, |places, document| {
            let object = |at: Boundary| {
                let node = document.children(at.node).nth(at.offset as usize)?;
                boxes.get(&node).copied()
            };
            places.drawn_at(places.nearest(document, at)?, &object)
        });
        // The block may have nothing drawn, as an empty paragraph, and
        // the place nearest be another's.
        let block = self.caret_block(at)?;
        let document = &self.shown.document;
        let has_line = document.subtree(block).any(|n| {
            document.text(n).is_some_and(|text| !text.is_empty())
                || n != block && is_whole_in_host(document, n)
        });
        if let Some(drawn) = drawn.filter(|_| has_line) {
            return Some(drawn);
        }
        let placed = self.placed_near(block)?;
        let content = placed.content;
        Some((content.x, content.y, placed.line_height))
    }

    /// The boxes of the images and the like in `host` near the viewport,
    /// and of what in it may not be edited.
    fn object_boxes(&self, host: NodeId) -> HashMap<NodeId, [f32; 4]> {
        let document = &self.shown.document;
        let objects: Vec<NodeId> = document
            .subtree(host)
            .filter(|&n| n != host && is_whole_in_host(document, n))
            .collect();
        if objects.is_empty() {
            return HashMap::new();
        }
        let steps = self.near_steps(near::Which::Beside);
        objects
            .into_iter()
            .filter_map(|n| {
                let of = |kind: &_| matches!(kind, FragmentKind::Box | FragmentKind::InlineBox);
                Some((n, first_box(&steps, n, of)?))
            })
            .collect()
    }

    /// The caret drawn in what the page lets the user edit: none while
    /// something is selected.
    pub(crate) fn page_caret_items(&mut self) -> Vec<DisplayItem> {
        let collapsed = self.shown.document.selection().filter(|(a, f)| a == f);
        let Some((at, _)) = collapsed else {
            return Vec::new();
        };
        let Some((x, y, h)) = self.page_caret() else {
            return Vec::new();
        };
        let color = self.caret_block(at).and_then(|block| {
            let styles = &self.shown.styled.as_ref()?.styles;
            Some(styles.get(block)?.color)
        });
        let Some(color) = color else {
            return Vec::new();
        };
        let byte = |c: f32| (c * 255.0).round() as u8;
        vec![DisplayItem::Rect {
            x: x.floor(),
            y,
            w: 1.0,
            h,
            color: paint::Rgba8 {
                r: byte(color.r),
                g: byte(color.g),
                b: byte(color.b),
                a: byte(color.a),
            },
        }]
    }

    /// Scrolls what holds the caret for it to be seen.
    pub(crate) fn reveal_caret(&mut self) {
        let Some((_, at)) = self.shown.document.selection() else {
            return;
        };
        if let Some((x, y, h)) = self.page_caret()
            && let Some(block) = self.caret_block(at)
        {
            self.reveal_part(block, Some([x, y, 1.0, h]), Reveal::IfNeeded);
        }
    }
}

/// The editing host `at` is in, if it may be edited there.
pub(crate) fn host_of(document: &dom::Document, at: Boundary) -> Option<NodeId> {
    let element = match document.is_element(at.node) {
        true => at.node,
        false => document.parent(at.node)?,
    };
    if !focus::editable(document, element) {
        return None;
    }
    std::iter::once(element)
        .chain(document.ancestors(element))
        .find(|&n| focus::is_editing_host(document, n))
}

/// Where Backspace at UTF-16 unit `at` of `text` deletes from, when that
/// is inside a character as it is seen: a mark joined to a letter goes
/// alone. `None` where the character goes whole.
fn backspace_from(text: &str, at: u32) -> Option<u32> {
    let units: Vec<u16> = text.encode_utf16().take(at as usize).collect();
    let before = String::from_utf16_lossy(&units);
    let last = before.chars().next_back()?;
    let mark = matches!(last, '\u{300}'..='\u{36f}' | '\u{591}'..='\u{5bd}' | '\u{610}'..='\u{61a}'
        | '\u{64b}'..='\u{65f}' | '\u{900}'..='\u{903}' | '\u{93a}'..='\u{94f}'
        | '\u{e31}' | '\u{e34}'..='\u{e3a}' | '\u{e47}'..='\u{e4e}' | '\u{3099}' | '\u{309a}');
    mark.then(|| at - last.len_utf16() as u32)
}
