//! The user's selection of a page's text by mouse and keyboard (G59,
//! `docs/design/writing.md`): a press puts it at a place, a drag or
//! Shift moves its focus, a second press takes the word and a third the
//! paragraph, and the keys move it by the places of [`crate::caret`].
//! The selection itself is the document's, which scripts change too.
//! What the standards leave to the browser is as the reference browser
//! was measured to do it (December 2026).

use std::collections::HashSet;
use std::time::Duration;

use dom::{Boundary, NodeId};
use paint::Viewport;
use style::computed::UserSelect;

use crate::caret::{
    Bare, By, Place, Places, is_block, is_whole_in_host, may_begin, used_user_select, whole_root,
};
use crate::highlight_spaces::block_of;
use crate::scripts::{self, Caret};
use crate::typing::host_of;
use crate::{Engine, Key, KeyOutcome, near};

/// What a press selects by, and a drag from it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Unit {
    Place,
    Word,
    Paragraph,
}

/// How far `at` is before `from`, as a negative, or after `to`.
fn past(at: f32, from: f32, to: f32) -> f32 {
    (at - from).min(0.0) + (at - to).max(0.0)
}

/// A press the pointer selects from.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Press {
    unit: Unit,
    /// Where in the viewport.
    at: (f32, f32),
    /// The word or paragraph pressed, which a drag keeps selected.
    from: (Boundary, Boundary),
    target: NodeId,
    /// Whether the button is down.
    held: bool,
    /// Whether it was on what was selected already, which its release
    /// ends.
    inside: bool,
    /// Whether a script refused `selectstart`: a drag asks again.
    refused: bool,
    /// Where the pointer is held past an edge, and when what is behind
    /// the edge scrolls towards it.
    pull: Option<((f32, f32), Duration)>,
}

/// How often a selection held past an edge scrolls, as the reference
/// browser does: by as much as the pointer is past it.
const PULL_EVERY: Duration = Duration::from_millis(50);

/// How far the pointer goes, in the window's CSS pixels on an axis,
/// before a press on what is selected is a drag of it, as in the
/// reference browser.
const DRAG_OF_TEXT: f32 = 3.0;

impl Engine {
    /// What `read` finds in the places near the viewport, or if it finds
    /// nothing there, in all of the document's: for the pointer, which
    /// each move asks for.
    fn with_near_places<R>(
        &mut self,
        read: impl Fn(&Places<'_>, &dom::Document) -> Option<R>,
    ) -> Option<R> {
        self.with_these_places(true, None, &read)
            .flatten()
            .or_else(|| self.with_these_places(false, None, &read).flatten())
    }

    /// What `read` finds in the places of `host`, what is edited: those
    /// far from the viewport stand on no line, and where it finds nothing
    /// for that, all are read where they are.
    pub(crate) fn with_places_in<R>(
        &mut self,
        host: NodeId,
        read: impl Fn(&Places<'_>, &dom::Document) -> Option<R>,
    ) -> Option<R> {
        self.with_these_places(true, Some(host), &read)
            .flatten()
            .or_else(|| self.with_these_places(false, Some(host), &read).flatten())
    }

    /// The places of the document shown, and what `read` finds in them.
    fn with_places<R>(&mut self, read: impl FnOnce(&Places<'_>, &dom::Document) -> R) -> Option<R> {
        self.with_these_places(false, None, read)
    }

    fn with_these_places<R>(
        &mut self,
        near: bool,
        within: Option<NodeId>,
        read: impl FnOnce(&Places<'_>, &dom::Document) -> R,
    ) -> Option<R> {
        let (width, height) = self.viewport;
        if width == 0.0 {
            return None;
        }
        self.cached_styles();
        self.layout(width);
        if near {
            self.keep_near(near::Which::Beside);
        }
        let (scroll_y, offsets) = self.drawn_offsets();
        let viewport = Viewport {
            width,
            height,
            scroll_y,
        };
        let document = &self.shown.document;
        let styles = &self.shown.styled.as_ref()?.styles;
        let layout = &self.shown.layout.as_ref()?.layout;
        let fonts = self.document_fonts();
        let steps = near.then(|| self.near_steps(near::Which::Beside));
        let shown = (viewport, &offsets as &dyn paint::ScrollOffsets);
        let places = Places::of(
            document,
            styles,
            layout,
            shown,
            fonts,
            steps.as_deref(),
            within,
        );
        Some(read(&places, document))
    }

    /// The boundary point nearest the viewport point: before a text
    /// control there, whose text is not the document's. In a box that may
    /// be edited it is one of the box's, whatever is nearer outside it,
    /// unless the selection made began outside, at `from`. With it,
    /// whether that is on a line without text.
    fn boundary_at(&mut self, x: f32, y: f32, from: Option<Boundary>) -> Option<(Boundary, bool)> {
        let (width, height) = self.viewport;
        let hit = self.hit_test(x, y);
        let document = &self.shown.document;
        let hit = hit
            .into_iter()
            .chain(hit.into_iter().flat_map(|n| document.ancestors(n)))
            .find(|&n| document.is_element(n))
            .or_else(|| document.document_element())?;
        self.keep_near(near::Which::Beside);
        let (scroll_y, offsets) = self.drawn_offsets();
        let viewport = Viewport {
            width,
            height,
            scroll_y,
        };
        let layout = &self.shown.layout.as_ref()?.layout;
        let caret = scripts::caret_at(
            &self.shown.document,
            layout,
            (viewport, &offsets),
            self.document_fonts(),
            hit,
            None,
            (x, y),
            Some(&self.near_steps(near::Which::Beside)),
        );
        let at = match caret? {
            Caret::At(at) => at,
            Caret::Control(control, _) => {
                let document = &self.shown.document;
                let at = Boundary {
                    node: document.parent(control)?,
                    offset: document.index_of(control),
                };
                return Some((at, false));
            }
        };
        // In text, the place is a character's; all the page's need not
        // be read for it, as the pointer moves.
        self.cached_styles();
        let document = &self.shown.document;
        let styles = self.shown.styled.as_ref().map(|styled| &styled.styles);
        let host = host_of(
            document,
            Boundary {
                node: hit,
                offset: 0,
            },
        )
        .filter(|&host| from.is_none_or(|from| document.is_inclusive_ancestor(host, from.node)));
        // In what may be edited, only where the nearest line has text.
        let nearest = host.is_none_or(|host| {
            document.is_inclusive_ancestor(host, at.node)
                && !document.subtree(hit).any(|n| {
                    n != hit
                        && (document.tag(n) == Some("br")
                            || is_whole_in_host(document, n)
                            || styles
                                .and_then(|styles| styles.get(n))
                                .is_some_and(|style| is_block(style.display)))
                })
        });
        if document.text(at.node).is_some()
            && nearest
            && let (Some(parent), Some(styles)) = (document.parent(at.node), styles)
            && used_user_select(document, styles, parent) != UserSelect::None
        {
            return Some((at, false));
        }
        // Beside the text, the end of the nearest line that may be
        // selected; next to an image or a control, only beside it.
        let steps = self.near_steps(near::Which::Beside);
        let beside = match document.is_element(at.node) {
            true => [at.offset.checked_sub(1), Some(at.offset)]
                .into_iter()
                .flatten()
                .filter_map(|i| document.children(at.node).nth(i as usize))
                .filter_map(|node| near::bounds_of(&steps, node))
                .any(|[_, top, _, height]| y >= top && y < top + height),
            false => true,
        };
        let read = |places: &Places<'_>, document: &dom::Document| {
            if beside && places.is_place(document, at) {
                return Some(at);
            }
            let place = places.at_point(x, y)?;
            Some(places.boundary(document, place, false))
        };
        if let Some(host) = host {
            // The nearest line of the block hit, one without text too.
            let block = self.block_in(host, hit);
            let bare = self.bare_in(block);
            let found = self.with_places_in(block, |places, document| {
                match places.bare_at(document, (x, y), &bare) {
                    Some(at) => Some((at, true)),
                    None => read(places, document).map(|at| (at, false)),
                }
            });
            let document = &self.shown.document;
            let inside = document.is_inclusive_ancestor(host, at.node);
            return found.or(Some(match inside && document.text(at.node).is_some() {
                true => (at, false),
                false => {
                    let start = Boundary {
                        node: block,
                        offset: 0,
                    };
                    (start, true)
                }
            }));
        }
        let near = self.with_near_places(read);
        // Where nothing may be selected no selection begins, but for a
        // caret in what may be written in.
        near.or_else(|| {
            let document = &self.shown.document;
            let element = match document.is_element(at.node) {
                true => at.node,
                false => document.parent(at.node)?,
            };
            crate::focus::editable(document, element).then_some(at)
        })
        .map(|at| (at, false))
    }

    /// Where what holds no text is drawn in `within`, a part of what may
    /// be edited: near the viewport alone, where a point can be.
    fn bare_in(&mut self, within: NodeId) -> Bare {
        self.cached_styles();
        self.keep_near(near::Which::Beside);
        let mut bare = Bare::default();
        let document = &self.shown.document;
        let Some(styles) = self.shown.styled.as_ref().map(|styled| &styled.styles) else {
            return bare;
        };
        let mut wanted = HashSet::new();
        let mut full = HashSet::new();
        let mut blocks = Vec::new();
        for node in document.subtree(within).filter(|&n| document.is_element(n)) {
            if node != within && is_whole_in_host(document, node) {
                wanted.insert(node);
                full.extend(document.ancestors(node));
            } else if document.tag(node) == Some("br") {
                let block = document
                    .parent(node)
                    .and_then(|parent| block_of(document, styles, parent));
                if let Some((block, _)) = block {
                    wanted.insert(block);
                    bare.blocks.insert(node, block);
                }
            } else if styles
                .get(node)
                .is_some_and(|style| is_block(style.display))
            {
                wanted.insert(node);
                blocks.push(node);
            }
        }
        bare.boxes = near::first_boxes(&self.near_steps(near::Which::Beside), &wanted);
        // The innermost of those with a height.
        for &node in blocks.iter().rev() {
            let tall = bare
                .boxes
                .get(&node)
                .is_some_and(|[.., height]| *height > 0.0);
            if tall && !full.contains(&node) && crate::focus::editable(document, node) {
                bare.empty.push(node);
                full.extend(document.ancestors(node));
            }
        }
        let mut seen = HashSet::new();
        let many: HashSet<NodeId> = bare
            .blocks
            .values()
            .copied()
            .filter(|&block| !seen.insert(block) && bare.boxes.contains_key(&block))
            .collect();
        for block in many {
            if let Some(placed) = self.placed_near(block) {
                bare.lines
                    .insert(block, (placed.content.y, placed.line_height));
            }
        }
        bare
    }

    /// Whether the block has a height and nothing a caret can stand on:
    /// what is typed there goes in it, and not beside the nearest text.
    pub(crate) fn is_bare(&mut self, block: NodeId) -> bool {
        self.keep_near(near::Which::Beside);
        near::bounds_of(&self.near_steps(near::Which::Beside), block)
            .is_some_and(|[.., height]| height > 0.0)
            && self
                .with_places_in(block, |places, _| places.ends())
                .is_none()
    }

    /// The nearest block around `node`, itself with it, in `host`.
    fn block_in(&self, host: NodeId, node: NodeId) -> NodeId {
        let document = &self.shown.document;
        let styles = self.shown.styled.as_ref().map(|styled| &styled.styles);
        std::iter::once(node)
            .chain(document.ancestors(node))
            .take_while(|&n| n != host)
            .find(|&n| {
                styles
                    .and_then(|styles| styles.get(n))
                    .is_some_and(|style| is_block(style.display))
            })
            .unwrap_or(host)
    }

    /// Whether a press on `target` leaves the selection as it is: on a
    /// link or an image, which a drag would take along, on a control, or
    /// where `user-select` keeps it out.
    fn press_selects_nothing(&mut self, target: NodeId) -> bool {
        self.cached_styles();
        let document = &self.shown.document;
        let dragged = std::iter::once(target)
            .chain(document.flat_ancestors(target))
            .any(|node| {
                let is = |name: &str, value: &str| {
                    document
                        .attr(node, name)
                        .is_some_and(|v| v.eq_ignore_ascii_case(value))
                };
                let taken = match document.tag(node) {
                    // A canvas is the page's own to press and drag on.
                    Some("canvas") => return true,
                    Some("a" | "area") => document.attr(node, "href").is_some(),
                    Some(
                        "img" | "video" | "audio" | "iframe" | "embed" | "object" | "input"
                        | "textarea" | "select" | "button" | "option",
                    ) => true,
                    _ => false,
                };
                (taken && !is("draggable", "false")) || is("draggable", "true")
            });
        dragged
            || self
                .shown
                .styled
                .as_ref()
                .is_none_or(|styled| !may_begin(document, &styled.styles, target))
    }

    /// `selectstart` at `target`: whether the user may select.
    fn may_select(&mut self, target: NodeId) -> bool {
        if !self.shown.document.contains(target) {
            return false;
        }
        let event = js::EventInit::new("Event", "selectstart")
            .with("bubbles", js::Field::Bool(true))
            .with("cancelable", js::Field::Bool(true))
            .with("composed", js::Field::Bool(true));
        self.fire(js::Target::Node(scripts::handle(target)), event) != Some(true)
    }

    /// The primary button went down on `target`, no text control, the
    /// `count`th press of a run: what mousedown's default action does to
    /// the selection.
    pub(crate) fn press_text(&mut self, target: NodeId, x: f32, y: f32, count: u32) {
        self.shown.selecting_x = None;
        let old = self.shown.pressing.take();
        if self.press_selects_nothing(target) {
            return;
        }
        let shift = self.modifiers.shift && count <= 1;
        let selection = self.shown.document.selection();
        let anchor = selection.map(|(anchor, _)| anchor).filter(|_| shift);
        let Some((at, bare)) = self.boundary_at(x, y, anchor) else {
            return;
        };
        let unit = match count {
            0 | 1 => Unit::Place,
            2 => Unit::Word,
            _ => Unit::Paragraph,
        };
        let mut press = Press {
            unit,
            at: (x, y),
            from: (at, at),
            target,
            held: true,
            inside: false,
            refused: false,
            pull: None,
        };
        if let Some((anchor, focus)) = selection {
            if shift {
                // From where the selection began, by what it was made by.
                press.from = (anchor, anchor);
                if let Some(old) = old
                    && old.unit != Unit::Place
                {
                    press.unit = old.unit;
                    press.from = old.from;
                }
            } else if count == 2 && anchor != focus {
                // The first press took it whole (`user-select: all`).
                return;
            } else if count <= 1 && self.within(at, anchor, focus) {
                press.inside = true;
                self.shown.pressing = Some(press);
                return;
            }
        }
        if !self.may_select(target) {
            press.refused = true;
            self.shown.pressing = Some(press);
            return;
        }
        let words = |places: &Places<'_>, document: &dom::Document| {
            let place = places.nearest_read(document, at)?;
            let (start, end) = match unit {
                Unit::Word => places.word_at(place),
                _ => places.paragraph_at(place)?,
            };
            Some((
                places.first_of(document, start),
                places.boundary(document, end, true),
            ))
        };
        // On a line without text there is no word; in a box that may be
        // edited none outside it is taken.
        let from = match host_of(&self.shown.document, at) {
            _ if unit == Unit::Place || bare => None,
            Some(host) => {
                let block = self.block_in(host, at.node);
                self.with_places_in(block, words)
            }
            None => self.with_near_places(words),
        };
        if let Some(from) = from {
            press.from = from;
            self.shown.pressing = Some(press);
            self.select_between(from.0, from.1);
            return;
        }
        self.shown.pressing = Some(press);
        if shift && selection.is_some() {
            self.extend_to(at);
        } else {
            self.select_between(at, at);
        }
    }

    /// Whether a press whose nearest place is `at` is on the selection
    /// from `a` to `b`, its ends with it.
    fn within(&self, at: Boundary, a: Boundary, b: Boundary) -> bool {
        use std::cmp::Ordering::Greater;
        let document = &self.shown.document;
        let after = |one, other| document.compare_boundaries(one, other) == Some(Greater);
        let (start, end) = match after(a, b) {
            true => (b, a),
            false => (a, b),
        };
        a != b && !after(start, at) && !after(at, end)
    }

    /// The pointer moved with the primary button down.
    pub(crate) fn select_to(&mut self, x: f32, y: f32) {
        let Some(press) = self.shown.pressing.filter(|press| press.held) else {
            return;
        };
        if press.inside {
            // To drag what is selected, which nothing takes yet: it stays
            // selected, and what the pointer passes is not.
            let drag = self.page_length(DRAG_OF_TEXT);
            if (x - press.at.0).abs().max((y - press.at.1).abs()) >= drag
                && let Some(press) = &mut self.shown.pressing
            {
                press.inside = false;
                press.held = false;
            }
            return;
        }
        if press.refused {
            if !self.may_select(press.target) {
                return;
            }
            if let Some(press) = &mut self.shown.pressing {
                press.refused = false;
            }
        }
        self.reach(x, y);
        let due = self.now() + PULL_EVERY;
        let pulls =
            self.pull_by(press.target, x, y).is_some() || press.pull.is_some() && self.animating();
        if let Some(press) = &mut self.shown.pressing {
            // A pull going on keeps its time, however the pointer moves.
            let due = press.pull.map_or(due, |(_, due)| due);
            press.pull = pulls.then_some(((x, y), due));
        }
    }

    /// A CSS pixel of the page is `by` of what it was: the pointer that
    /// selects stays where it is in the window.
    pub(crate) fn zoom_press(&mut self, by: f32) {
        if let Some(press) = &mut self.shown.pressing {
            let held = press.pull.as_mut().map(|(at, _)| at);
            for (x, y) in std::iter::once(&mut press.at).chain(held) {
                (*x, *y) = (*x * by, *y * by);
            }
        }
    }

    /// When a selection held past an edge scrolls next.
    pub(crate) fn pull_due(&self) -> Option<Duration> {
        self.shown.pressing?.pull.map(|(_, due)| due)
    }

    /// Scrolls towards the pointer held past an edge, and selects to
    /// what came there.
    pub(crate) fn pull(&mut self) {
        let Some(press) = self.shown.pressing else {
            return;
        };
        let Some(((x, y), _)) = press.pull else {
            return;
        };
        let by = self.pull_by(press.target, x, y);
        let due = self.now() + PULL_EVERY;
        // At the end of what scrolls, once more after the glide there.
        let on = by.is_some() || self.animating();
        if let Some(press) = &mut self.shown.pressing {
            press.pull = on.then_some(((x, y), due));
        }
        for (axis, scroller, by) in by.into_iter().flatten() {
            match (scroller, axis) {
                (Some(node), 0) => self.scroll_element_across_by(node, by),
                (Some(node), _) => self.scroll_element_by(node, by),
                (None, 0) => self.scroll_across_by(by),
                (None, _) => self.scroll_by(by),
            }
        }
        self.reach(x, y);
    }

    /// What scrolls for a pointer at `(x, y)` that selects from
    /// `target`: by axis, the scroller around it whose edge the pointer
    /// is past, none for the viewport, and how far past.
    fn pull_by(
        &mut self,
        target: NodeId,
        x: f32,
        y: f32,
    ) -> Option<[(usize, Option<NodeId>, f32); 2]> {
        let (width, height) = self.viewport;
        self.keep_near(near::Which::Beside);
        let mut found = [(0, None, 0.0), (1, None, 0.0)];
        for (axis, scroller, by) in &mut found {
            let (at, size) = [(x, width), (y, height)][*axis];
            for way in [-1.0, 1.0] {
                if let Some(node) = self.key_scroller(Some(target), *axis, way)
                    && let Some([x, y, w, h]) =
                        near::bounds_of(&self.near_steps(near::Which::Beside), node)
                {
                    let (from, long) = [(x, w), (y, h)][*axis];
                    let past = past(at, from, from + long);
                    if past * way > 0.0 {
                        (*scroller, *by) = (Some(node), past);
                    }
                }
            }
            if *by != 0.0 || !self.viewport_takes_user_scrolls(*axis) {
                continue;
            }
            let past = past(at, 0.0, size);
            let (now_x, now_y) = self.scroll_targets(None);
            let now = [now_x, now_y][*axis];
            let (min, max) = match *axis {
                0 => (0.0, self.max_scroll_x()),
                _ => (0.0, self.max_scroll()),
            };
            if (past < 0.0 && now > min) || (past > 0.0 && now < max) {
                *by = past;
            }
        }
        found.iter().any(|(_, _, by)| *by != 0.0).then_some(found)
    }

    /// The pointer that selects is at `(x, y)`.
    fn reach(&mut self, x: f32, y: f32) {
        // Past the viewport's edge, what is at the edge.
        let (width, height) = self.viewport;
        let x = x.clamp(0.0, (width - 1.0).max(0.0));
        let y = y.clamp(0.0, (height - 1.0).max(0.0));
        let from = self.shown.pressing.map(|press| press.from.0);
        if let Some((at, _)) = self.boundary_at(x, y, from) {
            self.extend_to(at);
        }
    }

    /// Selects from the press to `at`, by its words or paragraphs.
    fn extend_to(&mut self, at: Boundary) {
        let Some(press) = self.shown.pressing else {
            return;
        };
        let (start, end) = press.from;
        let document = &self.shown.document;
        // A script may have taken away what was pressed.
        if [start, end]
            .iter()
            .any(|b| !document.contains(b.node) || b.offset > document.node_length(b.node))
        {
            self.shown.pressing = None;
            return;
        }
        // As at a place, where two or three presses found no word.
        if press.unit == Unit::Place || (start == end && at == start) {
            self.select_between(start, at);
            return;
        }
        let reached = self.with_near_places(|places, document| {
            let place = places.nearest_read(document, at)?;
            let (first, last) = match press.unit {
                Unit::Word => places.word_at(place),
                _ => places.paragraph_at(place)?,
            };
            let before = document.compare_boundaries(at, start) == Some(std::cmp::Ordering::Less);
            Some(if before {
                (end, places.first_of(document, first))
            } else {
                (start, places.boundary(document, last, true))
            })
        });
        if let Some((anchor, focus)) = reached {
            self.select_between(anchor, focus);
        }
    }

    /// The primary button came up.
    pub(crate) fn release_text(&mut self) {
        let Some(press) = &mut self.shown.pressing else {
            return;
        };
        press.held = false;
        press.pull = None;
        if press.inside {
            self.shown.pressing = None;
            self.shown.document.set_selected(None);
            self.selection_changed();
        }
    }

    /// Makes the selection the one from `anchor` to `focus`, as wide as
    /// what it reaches of `user-select: all`.
    fn select_between(&mut self, anchor: Boundary, focus: Boundary) {
        let (anchor, focus) = self.with_whole(anchor, focus);
        if self.shown.document.select(anchor, focus).is_ok() {
            self.selection_changed();
        }
    }

    /// The ends given, each past the whole of an element of `user-select:
    /// all` it is in.
    fn with_whole(&mut self, anchor: Boundary, focus: Boundary) -> (Boundary, Boundary) {
        self.cached_styles();
        let document = &self.shown.document;
        let Some(styles) = self.shown.styled.as_ref().map(|styled| &styled.styles) else {
            return (anchor, focus);
        };
        let whole = |at: Boundary| whole_root(document, styles, at.node);
        let (a, f) = (whole(anchor), whole(focus));
        if a.is_none() && f.is_none() {
            return (anchor, focus);
        }
        let backward =
            document.compare_boundaries(anchor, focus) == Some(std::cmp::Ordering::Greater);
        let texts = |root: NodeId| {
            document
                .subtree(root)
                .filter(|&n| document.text(n).is_some())
        };
        let first = |root: NodeId| {
            let node = texts(root).next().unwrap_or(root);
            Boundary { node, offset: 0 }
        };
        let last = |root: NodeId| {
            let node = texts(root).last().unwrap_or(root);
            Boundary {
                node,
                offset: document.node_length(node),
            }
        };
        let edge = |root: Option<NodeId>, at: Boundary, end: bool| match root {
            Some(root) if end => last(root),
            Some(root) => first(root),
            None => at,
        };
        (edge(a, anchor, backward), edge(f, focus, !backward))
    }

    /// The selection is another: it is drawn, and scripts hear of it.
    pub(crate) fn selection_changed(&mut self) {
        let shown = &mut self.shown;
        if shown.scripts.selection_moved(&shown.document) {
            self.changed = true;
        }
    }

    /// What a key does to the selection with no text control focused:
    /// Ctrl+A selects all there is; with Shift, the arrows, Home and End
    /// move the focus of one that is not empty. In what is edited they
    /// move the caret, with Shift and without, and leave it nowhere else.
    pub(crate) fn selection_key(&mut self, key: &Key) -> Option<KeyOutcome> {
        let m = self.modifiers;
        // Words and commands: Option and Cmd on macOS, Ctrl elsewhere.
        let mac = cfg!(target_os = "macos");
        let (word, command, other) = match mac {
            true => (m.alt, m.meta, m.ctrl),
            false => (m.ctrl, m.ctrl, m.alt || m.meta),
        };
        if other {
            return None;
        }
        if command && !m.shift && key.key.eq_ignore_ascii_case("a") {
            self.select_all();
            return Some(KeyOutcome::Taken);
        }
        let host = self.editing_host();
        let (by, forward) = match key.key.as_str() {
            _ if !m.shift && host.is_none() => return None,
            "ArrowRight" if mac && command => (By::LineEdge, true),
            "ArrowLeft" if mac && command => (By::LineEdge, false),
            "ArrowDown" if mac && command => (By::Document, true),
            "ArrowUp" if mac && command => (By::Document, false),
            "ArrowRight" if word => (By::Word, true),
            "ArrowLeft" if word => (By::Word, false),
            "ArrowRight" => (By::Character, true),
            "ArrowLeft" => (By::Character, false),
            "ArrowDown" if word => (By::Paragraph, true),
            "ArrowUp" if word => (By::Paragraph, false),
            "ArrowDown" => (By::Line, true),
            "ArrowUp" => (By::Line, false),
            "End" if mac || command => (By::Document, true),
            "Home" if mac || command => (By::Document, false),
            "End" => (By::LineEdge, true),
            "Home" => (By::LineEdge, false),
            _ => return None,
        };
        // A caret that begins to select asks the page first.
        if m.shift
            && let Some(host) = host
            && let Some((anchor, focus)) = self.shown.document.selection()
            && anchor == focus
            && (!self.may_select(host) || self.editing_host() != Some(host))
        {
            return Some(KeyOutcome::Taken);
        }
        let (anchor, focus) = self
            .shown
            .document
            .selection()
            .filter(|(anchor, focus)| anchor != focus || host.is_some())?;
        // Without Shift a selection ends in a caret at its end that way.
        let (start, end) = self.selected_range()?;
        let from = match (m.shift, forward) {
            (true, _) => focus,
            (false, true) => end,
            (false, false) => start,
        };
        let collapses = !m.shift && start != end && by == By::Character;
        let x = self
            .shown
            .selecting_x
            .filter(|_| matches!(by, By::Line | By::Paragraph));
        let lines = matches!(by, By::Line | By::LineEdge | By::Paragraph);
        let read = |places: &Places<'_>, document: &dom::Document| {
            let mut x = x;
            let at = places.nearest(document, from)?;
            let to = match collapses {
                true => at,
                false => places.moved(at, by, forward, &mut x),
            };
            if lines && !(places.is_near(at) && places.is_near(to)) {
                return None;
            }
            let after = m.shift && to > places.nearest(document, anchor)?;
            Some((places.boundary(document, to, after), x))
        };
        let (to, x) = match host {
            Some(host) => self.with_places_in(host, read),
            None => self.with_these_places(false, None, read).flatten(),
        }?;
        self.shown.selecting_x = x;
        self.shown.pressing = None;
        self.select_between(if m.shift { anchor } else { to }, to);
        if host.is_some() {
            self.reveal_caret();
        }
        Some(KeyOutcome::Taken)
    }

    /// Selects all the document shows, or all of what the user edits;
    /// nothing where nothing may be.
    fn select_all(&mut self) {
        if let Some(host) = self.editing_host() {
            if !self.may_select(host) || self.editing_host() != Some(host) {
                return;
            }
            let ends = self.with_places_in(host, |places, document| {
                let (first, last): (Place, Place) = places.ends()?;
                Some((
                    places.boundary(document, first, false),
                    places.boundary(document, last, true),
                ))
            });
            if let Some((first, last)) = ends {
                self.shown.pressing = None;
                self.select_between(first, last);
            }
            return;
        }
        let document = &self.shown.document;
        let body = document.document_element().and_then(|html| {
            document
                .element_children(html)
                .find(|&child| document.tag(child) == Some("body"))
        });
        let Some(target) = document.focused().or(body) else {
            return;
        };
        if !self.may_select(target) {
            return;
        }
        self.shown.pressing = None;
        let ends = self.with_places(|places, document| {
            let (first, last): (Place, Place) = places.ends()?;
            Some((
                places.boundary(document, first, false),
                places.boundary(document, last, true),
            ))
        });
        match ends {
            Some(Some((first, last))) => self.select_between(first, last),
            _ => {
                self.shown.document.set_selected(None);
                self.selection_changed();
            }
        }
    }

    /// The text selected on the page, as it is copied.
    pub(crate) fn selected_text(&self) -> Option<String> {
        let document = &self.shown.document;
        let (anchor, focus) = document.selection()?;
        let (start, end) = match document.compare_boundaries(anchor, focus)? {
            std::cmp::Ordering::Greater => (focus, anchor),
            _ => (anchor, focus),
        };
        let styles = &self.shown.styled.as_ref()?.styles;
        scripts::text_between(document, styles, start, end, &mut 0).filter(|text| !text.is_empty())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// At a point: what is found in what is near, `None` where that is
    /// not enough, and what is found in all of the page.
    type At = ((f32, f32), [Option<Boundary>; 2]);

    fn boundary(caret: Caret) -> Option<Boundary> {
        match caret {
            Caret::At(at) => Some(at),
            Caret::Control(..) => None,
        }
    }

    /// The carets ([`scripts::caret_at`]) in each element around what is
    /// hit, and the places nearest, over the whole viewport.
    fn found(engine: &mut Engine) -> [Vec<At>; 2] {
        let (width, height) = engine.viewport();
        let points: Vec<(f32, f32)> = (1..height)
            .step_by(13)
            .flat_map(|y| (1..width).step_by(37).map(move |x| (x as f32, y as f32)))
            .collect();
        let hits: Vec<_> = points.iter().map(|&(x, y)| engine.hit_test(x, y)).collect();
        engine.keep_near(near::Which::Beside);
        let (viewport, offsets) = engine.drawn_viewport();
        let shown = (viewport, &offsets as &dyn paint::ScrollOffsets);
        let document = &engine.shown.document;
        let layout = &engine.shown.layout.as_ref().expect("laid out").layout;
        let fonts = engine.document_fonts();
        let steps = engine.near_steps(near::Which::Beside);
        let mut carets = Vec::new();
        for (&at, hit) in points.iter().zip(hits) {
            let around = hit
                .into_iter()
                .chain(hit.into_iter().flat_map(|n| document.ancestors(n)))
                .filter(|&n| document.is_element(n));
            for hit in around {
                let near =
                    scripts::caret_near(document, layout, viewport.height, fonts, hit, at, &steps);
                let all = scripts::caret_at(document, layout, shown, fonts, hit, None, at, None);
                if near.is_some() {
                    assert_eq!(near, all, "in {hit:?} at {at:?}");
                }
                carets.push((at, [near.and_then(boundary), all.and_then(boundary)]));
            }
        }
        let [near, all] = [true, false].map(|near| {
            let at = |places: &Places<'_>, document: &dom::Document| {
                let place = |&(x, y): &(f32, f32)| {
                    let place = places.at_point(x, y)?;
                    Some(places.boundary(document, place, false))
                };
                points.iter().map(place).collect::<Vec<_>>()
            };
            engine.with_these_places(near, None, at).expect("shown")
        });
        let both = near.into_iter().zip(all).map(|(near, all)| [near, all]);
        [carets, points.into_iter().zip(both).collect()]
    }

    /// Whether what is near says what all of the page does, wherever it
    /// says anything, and says it for `least` in a hundred of the points.
    /// Not what is scrolled out of one of `panes` that is itself not
    /// near: all of the page has it where it would be, seen by nobody,
    /// and the reference browser does not go there. How many such there
    /// were.
    fn agree(engine: &mut Engine, what: &str, least: usize, panes: &[NodeId]) -> usize {
        let mut out_of_sight = 0;
        for (kind, found) in ["caret", "place"].into_iter().zip(found(engine)) {
            let document = &engine.shown.document;
            let steps = engine.near_steps(near::Which::Beside);
            let hidden = |at: &Option<Boundary>| {
                panes.iter().any(|&pane| {
                    near::bounds_of(&steps, pane).is_none()
                        && at.is_some_and(|at| document.is_inclusive_ancestor(pane, at.node))
                })
            };
            let said = found.iter().filter(|(_, [near, _])| near.is_some());
            let (gone, apart): (Vec<&At>, Vec<&At>) = said
                .clone()
                .filter(|(_, [near, all])| near != all)
                .partition(|(_, [near, all])| hidden(all) && !hidden(near));
            out_of_sight += gone.len();
            let (said, of) = (said.count(), found.len());
            assert!(apart.is_empty(), "{what}, {kind}: {apart:?}");
            assert!(said * 100 >= of * least, "{what}, {kind}: {said} of {of}");
        }
        out_of_sight
    }

    #[test]
    fn the_nearest_place_is_the_same_read_from_what_is_near_or_from_all() {
        let font = text::FontCollection::from_bytes(text::TEST_FONT.to_vec(), 0);
        let mut engine = Engine::with_fonts(font.expect("the test font"));
        engine.set_scripting(true);
        engine.set_preferences(crate::Preferences {
            color_scheme: crate::ColorScheme::Light,
            reduced_motion: true,
        });
        let lines = |n: usize, text: &str| {
            (0..n).fold(String::new(), |all, i| all + &format!("<p>{text} {i}</p>"))
        };
        let items = |n: usize, width: usize| {
            (0..n).fold(String::new(), |all, i| {
                all + &format!(
                    "<div style='flex: none; width: {width}px; margin: 9px'>item {i}</div>"
                )
            })
        };
        let page = format!(
            "<!doctype html><style>body {{ margin: 20px; font-size: 16px }} p {{ margin: 6px 30px }}
             .row {{ display: flex }} .pane {{ height: 90px; overflow: auto; margin: 12px }}</style>
             <div style='position: fixed; bottom: 0; left: 40px; right: 0; background: #eee'>
             a bar <span style='margin-left: 500px'>and its far end</span></div>
             <h2 style='position: sticky; top: 0'>a heading that stays</h2>
             {before}<div class=pane id=down>{inside}</div>
             <div class=pane id=side style='white-space: nowrap'><p>{long}</p><p>short</p></div>
             <div class=row id=row>{items}</div>
             <div style='transform: translate(12px, 8px) scale(0.8)'>{few}</div>
             <div style='transform: rotate(180deg)'>{few}</div>
             <div style='height: 70px'></div>
             <div style='white-space: nowrap'>{long}</div>
             <div style='margin-left: 700px'><p>only to the side</p></div>
             <div style='float: right; width: 60px'>a float</div>
             <div class=row style='flex-wrap: wrap; width: 900px'>{many}</div>
             <div class=pane id=later>{inside}</div>{before}",
            before = lines(60, "a line of the page"),
            inside = lines(40, "in the pane"),
            long = "words that go on and on ".repeat(12),
            items = items(12, 130),
            many = items(80, 100),
            few = lines(3, "turned"),
        );
        engine.load_document(&page);
        engine.frame(320, 200);
        let document = &engine.shown.document;
        let is_pane = |&n: &NodeId| document.attr(n, "class") == Some("pane");
        let panes: Vec<NodeId> = document.subtree(document.root()).filter(is_pane).collect();
        assert_eq!(panes.len(), 3);
        agree(&mut engine, "at the top", 90, &panes);
        let run = crate::differential::run_script;
        run(
            &mut engine,
            "down.scrollTop = 300; side.scrollLeft = 400; later.scrollTop = 700",
        );
        let (mut at, mut out_of_sight) = (0.0, 0);
        while at < engine.max_scroll() {
            at += 190.0;
            engine.scroll_to(at);
            engine.frame(320, 200);
            out_of_sight += agree(&mut engine, &format!("{at} down"), 90, &panes);
        }
        assert!(out_of_sight > 0, "the pane is scrolled far enough");
        run(&mut engine, "scrollTo(350, down.offsetTop)");
        engine.frame(320, 200);
        agree(&mut engine, "to the side", 90, &panes);
    }
}
