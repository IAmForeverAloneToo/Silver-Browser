//! The spaces a highlight or the selection covers. The layout draws no
//! space between two words, it leaves the room for one, so the words'
//! fragments alone would be painted with gaps. As the reference browser
//! paints them (measured, `docs/chrome-surface.md`, "Selection"): a
//! space belongs to its text and has its own width beside it, whatever
//! padding or margin comes after, and is as wide as the room between two
//! words of one text; and where the selection goes on past a line's
//! end, one space more. Each is painted with the fragment beside it.

use std::collections::HashMap;

use dom::{Document, NodeId};
use style::Styles;
use style::computed::{Direction, Display, Visibility};

use crate::caret::is_object;
use crate::scripts::{Drawn, Slot, advance, is_collapsible, match_text};

/// Part of a text node in a range: its units from `from` to `to`, and
/// whether they are painted, which `user-select: none` forbids. One
/// with none of its units in the range stands beside it, or if it is
/// `elsewhere`, for all of the range's text up to the next one that was
/// not read, being drawn far off.
#[derive(Debug, Clone, Copy)]
pub(crate) struct InRange {
    pub(crate) node: NodeId,
    pub(crate) from: u32,
    pub(crate) to: u32,
    pub(crate) painted: bool,
    pub(crate) elsewhere: bool,
}

/// Whether the units from `from` to `to` of the text `node`, not near the
/// viewport, are drawn anywhere: any but white space, in no element that
/// keeps its content from being shown.
pub(crate) fn is_elsewhere(
    document: &Document,
    styles: &Styles,
    node: NodeId,
    (from, to): (u32, u32),
) -> bool {
    let units = document.text(node).unwrap_or("").encode_utf16();
    units
        .skip(from as usize)
        .take(to.saturating_sub(from) as usize)
        .any(|unit| !char::from_u32(u32::from(unit)).is_some_and(is_collapsible))
        && document
            .parent(node)
            .and_then(|element| styles.get(element))
            .is_some_and(|style| style.visibility == Visibility::Visible)
        && document.ancestors(node).all(|around| {
            !document.is_element(around)
                || styles
                    .get(around)
                    .is_some_and(|style| style.display != Display::None)
                    && !is_object(document, around)
        })
}

/// A piece of background beside or past the text of a fragment, from
/// its left edge, painted as the highlight paints `element`'s text.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Space {
    /// The fragment's address.
    pub(crate) fragment: usize,
    pub(crate) element: NodeId,
    pub(crate) from: f32,
    pub(crate) to: f32,
    /// The element whose painted text it meets at its left and at its
    /// right: an opaque background goes on a little into one of the same
    /// colour, since an edge may lie within a pixel of the screen, where
    /// two that only meet let the page through.
    pub(crate) meets: [Option<NodeId>; 2],
}

/// How near two edges are that meet, in CSS pixels.
const TOUCH: f32 = 0.75;

/// Characters drawn one after another in one fragment.
#[derive(Clone, Copy)]
struct Run<'a> {
    node: NodeId,
    element: NodeId,
    drawn: &'a Drawn<'a>,
    first: usize,
    last: usize,
    in_range: bool,
    painted: bool,
}

/// What a range's text comes to, in tree order.
enum Step<'a> {
    Run(Run<'a>),
    /// White space that is not drawn: `painted` or not.
    Space(NodeId, NodeId, bool),
    /// Text of the range that is not near.
    Elsewhere,
}

/// What finding the spaces reads.
pub(crate) struct Reading<'a> {
    pub(crate) document: &'a Document,
    pub(crate) styles: &'a Styles,
    pub(crate) fonts: &'a text::FontCollection,
    pub(crate) drawn: &'a HashMap<NodeId, Vec<Drawn<'a>>>,
}

/// The nearest of `element` and its ancestors whose content has lines of
/// its own, and whether it stands on a line itself.
pub(crate) fn block_of(
    document: &Document,
    styles: &Styles,
    element: NodeId,
) -> Option<(NodeId, bool)> {
    std::iter::once(element)
        .chain(document.ancestors(element))
        .find_map(|node| match styles.get(node)?.display {
            Display::Inline | Display::Contents => None,
            display => Some((node, display.is_atomic_inline())),
        })
}

/// The texts beside `texts`, first and last, that decide whether a space
/// at their ends stands on a line with something after or before it:
/// each only where there is such a space.
pub(crate) fn beside(
    document: &Document,
    styles: &Styles,
    texts: &[InRange],
) -> [Option<NodeId>; 2] {
    let blank = |text: &InRange, at: u32| {
        let data = document.text(text.node).unwrap_or("");
        data.encode_utf16()
            .nth(at as usize)
            .and_then(|unit| char::from_u32(u32::from(unit)))
            .is_some_and(is_collapsible)
    };
    let next = |node: NodeId, back: bool| {
        let (block, _) = block_of(document, styles, document.parent(node)?)?;
        let words = |&n: &NodeId| {
            n == node
                || document
                    .text(n)
                    .is_some_and(|data| data.chars().any(|c| !is_collapsible(c)))
        };
        let mut all = document.subtree(block).filter(words);
        if back {
            let mut before = None;
            all.find(|&n| {
                n == node || {
                    before = Some(n);
                    false
                }
            });
            before
        } else {
            all.find(|&n| n == node)?;
            all.next()
        }
    };
    [
        texts
            .first()
            .filter(|text| !text.elsewhere && blank(text, text.from))
            .and_then(|text| next(text.node, true)),
        texts
            .last()
            .filter(|text| text.to > text.from && blank(text, text.to - 1))
            .and_then(|text| next(text.node, false)),
    ]
}

/// The spaces of the range that holds `texts`; `line_ends`, as the
/// selection has them, one space past each line it goes on from.
pub(crate) fn spaces(
    reading: &Reading<'_>,
    matched: &mut HashMap<NodeId, HashMap<NodeId, Vec<Slot>>>,
    texts: &[InRange],
    line_ends: bool,
) -> Vec<Space> {
    let steps = steps(reading, matched, texts);
    let mut out = Vec::new();
    let mut before: Option<Run<'_>> = None;
    let mut space: Option<(NodeId, NodeId, bool)> = None;
    for step in &steps {
        let after = match step {
            Step::Space(node, element, painted) => {
                space = space.or(Some((*node, *element, *painted)));
                continue;
            }
            Step::Run(run) => run,
            Step::Elsewhere => {
                if let Some(before) = before.take().filter(|run| line_ends && run.painted) {
                    out.push(reading.past_line(&before));
                }
                space = None;
                continue;
            }
        };
        if let Some(before) = &before {
            let on_one_line = reading.on_one_line(before, after);
            if on_one_line == Some(true) {
                out.extend(match space {
                    Some((node, element, true)) => reading.between(before, after, node, element),
                    Some(_) => None,
                    None => reading.meeting(before, after),
                });
            }
            if line_ends && before.painted && after.in_range && on_one_line == Some(false) {
                out.push(reading.past_line(before));
            }
        }
        before = Some(*after);
        space = None;
    }
    out
}

/// `width` past the end `x` of `run`, as `element` is painted; `far`,
/// the element whose painted text it meets there.
fn beyond(
    run: &Run<'_>,
    end: (f32, f32),
    width: f32,
    element: NodeId,
    far: Option<NodeId>,
) -> Space {
    let (x, way) = end;
    let to = x + way * width;
    let near = run.painted.then_some(run.element);
    Space {
        fragment: std::ptr::from_ref(run.drawn.fragment) as usize,
        element,
        from: x.min(to),
        to: x.max(to),
        meets: if way > 0.0 { [near, far] } else { [far, near] },
    }
}

impl Reading<'_> {
    /// Whether `b`, the next text after `a`, goes on along its line.
    fn on_one_line(&self, a: &Run<'_>, b: &Run<'_>) -> Option<bool> {
        let (block, a_inline) = block_of(self.document, self.styles, a.element)?;
        let (other, b_inline) = block_of(self.document, self.styles, b.element)?;
        let (r, s) = (a.drawn.rect, b.drawn.rect);
        let level = a.drawn.matrix == b.drawn.matrix && r.y < s.y + s.h && s.y < r.y + r.h;
        Some(level && (block == other || a_inline || b_inline))
    }

    /// Where `run` ends, from its fragment's left edge, and which way
    /// its text goes.
    fn end(&self, run: &Run<'_>) -> (f32, f32) {
        let end = advance(run.drawn.fragment, run.last, self.fonts);
        (end, self.way(run))
    }

    fn way(&self, run: &Run<'_>) -> f32 {
        let fragment = run.drawn.fragment;
        let start = advance(fragment, 0, self.fonts);
        match start > advance(fragment, usize::MAX, self.fonts) {
            true => -1.0,
            false => 1.0,
        }
    }

    /// A space's width beside `run`, with what its text puts between
    /// words and characters or without.
    fn space(&self, run: &Run<'_>, spaced: bool) -> f32 {
        let fragment = run.drawn.fragment;
        let style = &fragment.style;
        let width = self
            .fonts
            .measure_in(fragment.font, " ", style.font_size_px);
        let more = style.word_spacing + style.letter_spacing;
        (width + if spaced { more } else { 0.0 }).max(0.0)
    }

    /// What is painted past the end of the line `run` ends, where the
    /// selection goes on.
    fn past_line(&self, run: &Run<'_>) -> Space {
        beyond(
            run,
            self.end(run),
            self.space(run, false),
            run.element,
            None,
        )
    }

    /// Where `b` goes on right where `a` ends, their edge.
    fn meeting(&self, a: &Run<'_>, b: &Run<'_>) -> Option<Space> {
        let (end, way) = self.end(a);
        let start = advance(b.drawn.fragment, b.first, self.fonts);
        let room = (b.drawn.rect.x + start) - (a.drawn.rect.x + end);
        (a.painted && b.painted && way == self.way(b) && room.abs() < TOUCH)
            .then(|| beyond(a, (end, way), 0.0, a.element, Some(a.element)))
    }

    /// The space of the text `node` between `a` and `b`, on one line.
    fn between(&self, a: &Run<'_>, b: &Run<'_>, node: NodeId, element: NodeId) -> Option<Space> {
        let (mut end, mut a_way) = self.end(a);
        let mut start = advance(b.drawn.fragment, b.first, self.fonts);
        let mut b_way = self.way(b);
        let (left, right) = (a.drawn.rect, b.drawn.rect);
        if a_way < 0.0 && b_way < 0.0 && left.x + left.w <= right.x {
            // The layout has put words that go to the left in the order
            // they are seen (M8.3): the room is between their boxes.
            (end, start) = (left.w, 0.0);
            (a_way, b_way) = (1.0, 1.0);
        }
        let natural = self.space(if b.node == node { b } else { a }, true);
        let (to_a, width, room) = if a_way == b_way {
            let room = ((b.drawn.rect.x + start) - (a.drawn.rect.x + end)) * a_way;
            let width = match a.node == b.node {
                true => room,
                false => natural.min(room),
            };
            (a.node == node || b.node != node, width, room)
        } else {
            // Beside the one that goes the way the line does.
            let line = match self.styles.get(element)?.direction {
                Direction::Rtl => -1.0,
                Direction::Ltr => 1.0,
            };
            (a_way == line, natural, f32::MAX)
        };
        if width <= 0.0 {
            return None;
        }
        let meets = room - width < TOUCH;
        Some(match to_a {
            // What comes after is painted over it, whatever its colour.
            true => {
                let far = (meets && b.painted).then_some(element);
                beyond(a, (end, a_way), width, element, far)
            }
            false => {
                let far = (meets && a.painted).then_some(a.element);
                beyond(b, (start, -b_way), width, element, far)
            }
        })
    }
}

/// `texts` as they are drawn: of each, its units in the range and, on
/// either side, those up to the nearest character drawn.
fn steps<'a>(
    reading: &Reading<'a>,
    matched: &mut HashMap<NodeId, HashMap<NodeId, Vec<Slot>>>,
    texts: &[InRange],
) -> Vec<Step<'a>> {
    let mut out: Vec<Step<'a>> = Vec::new();
    for text in texts {
        if text.elsewhere {
            out.push(Step::Elsewhere);
            continue;
        }
        let (Some(data), Some(element)) = (
            reading.document.text(text.node),
            reading.document.parent(text.node),
        ) else {
            continue;
        };
        let none = Vec::new();
        let boxes: &'a [Drawn<'a>] = reading.drawn.get(&element).map_or(&[], Vec::as_slice);
        let slots = matched
            .entry(element)
            .or_insert_with(|| match_text(reading.document, element, boxes))
            .get(&text.node)
            .unwrap_or(&none);
        let units: Vec<u16> = data.encode_utf16().collect();
        let is_drawn = |at: &usize| matches!(slots.get(*at), Some(Slot::At(_)));
        let (from, to) = (text.from as usize, (text.to as usize).min(units.len()));
        let (first, last) = match from < to {
            true => (
                (0..from).rev().find(is_drawn).unwrap_or(0),
                (to..units.len())
                    .find(is_drawn)
                    .map_or(units.len(), |at| at + 1),
            ),
            false => (0, units.len()),
        };
        for (at, &unit) in units.iter().enumerate().take(last).skip(first) {
            let in_range = (from..to).contains(&at);
            let painted = in_range && text.painted;
            match slots.get(at) {
                Some(&Slot::At((fragment, c))) => {
                    let Some(drawn) = boxes.get(fragment) else {
                        continue;
                    };
                    if let Some(Step::Run(run)) = out.last_mut()
                        && std::ptr::eq(run.drawn, drawn)
                        && run.last == c
                        && (run.in_range, run.painted) == (in_range, painted)
                    {
                        run.last = c + 1;
                        continue;
                    }
                    out.push(Step::Run(Run {
                        node: text.node,
                        element,
                        drawn,
                        first: c,
                        last: c + 1,
                        in_range,
                        painted,
                    }));
                }
                _ if char::from_u32(u32::from(unit)).is_some_and(is_collapsible) => {
                    match out.last_mut() {
                        Some(Step::Space(_, _, all)) => *all |= painted,
                        _ => out.push(Step::Space(text.node, element, painted)),
                    }
                }
                _ => {}
            }
        }
    }
    out
}
