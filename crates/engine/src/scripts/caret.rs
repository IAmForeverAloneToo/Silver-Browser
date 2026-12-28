//! Caret positions from points (CSSOM View section 6.1, gap batch H):
//! what `caretPositionFromPoint` and `caretRangeFromPoint` find at a
//! viewport point, over the layout the hit test reads. The box hit is
//! found as `elementFromPoint` finds it; in a text the boundary nearest
//! the point is taken, its character matched to the text node's as a
//! range's boxes are (`range_rects`); in a box with no text under the
//! point the reference browser's "position for point" is followed: a
//! block container's line nearest the point, else its child box the
//! point is in or after, a flex or grid container's child nearest it,
//! and an empty box's start.

use std::cell::Cell;
use std::collections::{HashMap, HashSet};

use dom::{Boundary, Document, NodeId, forms};
use layout::{DocumentLayout, Fragment, FragmentKind};
use paint::{Rect, ScrollOffsets, Step, Viewport};
use style::computed::{Position, Visibility};
use style::transform::Matrix;

use super::range_rects::{
    Drawn, Slot, advance, complete, drawn_chars, map, match_data, match_text,
};

/// What a point's caret position is.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum Caret {
    /// A boundary point of the tree.
    At(Boundary),
    /// A place in a text control's value, in UTF-16 units: the control,
    /// which the reference browser's `caretRangeFromPoint` stands for
    /// with the point before it.
    Control(NodeId, u32),
}

/// What the walk drew of `layout`: every box and text not in contents a
/// box skips, its bounds in viewport coordinates by its address.
struct Drawing<'a> {
    /// And whether no more is done to it than moved and scaled.
    seen: HashMap<usize, ([f32; 4], bool)>,
    /// The text fragments of each element, in the order drawn.
    texts: HashMap<NodeId, Vec<Drawn<'a>>>,
    /// The boxes of each element, in the order drawn.
    boxes: HashMap<NodeId, Vec<&'a Fragment>>,
    /// The layout, where only what is near the viewport was read.
    near: Option<&'a DocumentLayout>,
    /// How far above and below a point in the viewport all is read, to
    /// whichever side.
    reach: f32,
    /// Whether what was not read may be nearer the point than what was.
    unsure: Cell<bool>,
}

/// A fragment's address, which names it while the layout is borrowed.
fn key(f: &Fragment) -> usize {
    std::ptr::from_ref(f) as usize
}

impl<'a> Drawing<'a> {
    /// `near`, that `steps` is only the paint order near the viewport,
    /// what is beside it too, and how far above and below it.
    fn of(layout: &'a DocumentLayout, steps: &[Step<'a>], near: Option<f32>) -> Self {
        let mut seen = HashMap::new();
        let mut texts: HashMap<NodeId, Vec<Drawn<'a>>> = HashMap::new();
        let mut boxes: HashMap<NodeId, Vec<&'a Fragment>> = HashMap::new();
        let mut matrices = vec![(Matrix::IDENTITY, true)];
        for step in steps {
            let (matrix, upright) = *matrices.last().expect("the viewport's");
            match step {
                Step::PushGroup { matrix: inner, .. } => {
                    let matrix = matrix.then(inner);
                    matrices.push((matrix, matrix.scale_and_translation().is_some()));
                }
                Step::PopGroup => {
                    if matrices.len() > 1 {
                        matrices.pop();
                    }
                }
                &Step::Box { fragment, rect, .. } => {
                    if fragment.generated.is_none()
                        && matches!(fragment.kind, FragmentKind::Box | FragmentKind::InlineBox)
                    {
                        boxes.entry(fragment.node).or_default().push(fragment);
                    }
                    seen.insert(key(fragment), (map(&matrix, rect), upright));
                }
                &Step::Text { fragment, rect, .. } => {
                    if fragment.generated.is_none()
                        && fragment.ellipsis != layout::Ellipsis::Mark
                        && matches!(fragment.kind, FragmentKind::Text(_))
                    {
                        texts.entry(fragment.node).or_default().push(Drawn {
                            fragment,
                            rect,
                            matrix,
                        });
                    }
                    seen.insert(key(fragment), (map(&matrix, rect), upright));
                }
                _ => {}
            }
        }
        Drawing {
            seen,
            texts,
            boxes,
            near: near.map(|_| layout),
            reach: near.unwrap_or(f32::INFINITY),
            unsure: Cell::new(false),
        }
    }

    /// All that is drawn of `layout`.
    fn whole(layout: &'a DocumentLayout, viewport: Viewport, offsets: &dyn ScrollOffsets) -> Self {
        let steps = paint::paint_order_drawn_everywhere(&layout.roots, viewport, offsets);
        Drawing::of(layout, &steps, None)
    }

    /// Notes that what was chosen may not be what all of the page would
    /// say, if some of it was not read.
    fn guessed(&self) {
        self.unsure.set(self.near.is_some());
    }

    /// Notes that the nearest line of what was read is `far` above or
    /// below the point, where one that was not may be nearer.
    fn nearest_is(&self, far: f32) {
        if far >= self.reach {
            self.guessed();
        }
    }

    /// The children of `f` that a point can be placed in ([`candidate`]),
    /// and where each is: of one that was not read, as far from one that
    /// was as the layout and its own transform have them apart; `None`
    /// where the paint order moves it otherwise, or none was read.
    fn candidates<'f>(&self, f: &'f Fragment) -> Vec<(&'f Fragment, Option<[f32; 4]>)> {
        let flat = f.style.effects().perspective.is_none();
        // Its box where the layout has it, as its transform draws it.
        let drawn = |child: &Fragment| {
            let effects = child.style.effects();
            let own = Rect {
                x: 0.0,
                y: 0.0,
                w: child.w,
                h: child.h,
            };
            let [x, y, w, h] = match effects.has_transform() {
                false => [0.0, 0.0, child.w, child.h],
                true if flat && !child.in_3d && !effects.transform_box.uses_content_box() => {
                    map(&child.matrix(child.w)?, own)
                }
                true => return None,
            };
            let still = child.style.position != Position::Sticky;
            still.then_some([child.x + x, child.top() + y, w, h])
        };
        let beside = std::cell::OnceCell::new();
        let beside = || {
            *beside.get_or_init(|| {
                f.children.iter().find_map(|child| {
                    let &(bounds, upright) = self.seen.get(&key(child))?;
                    let from = drawn(child).filter(|_| upright && candidate(child))?;
                    (from[2] > 0.0 && from[3] > 0.0).then_some((from, bounds))
                })
            })
        };
        let placed = |child: &Fragment| {
            let (by, [left, top, w, h]) = beside()?;
            let [x, y, width, height] = drawn(child)?;
            let (across, down) = (w / by[2], h / by[3]);
            Some([
                left + (x - by[0]) * across,
                top + (y - by[1]) * down,
                width * across,
                height * down,
            ])
        };
        f.children
            .iter()
            .filter(|child| candidate(child))
            .filter_map(|child| match self.bounds(child) {
                Some(bounds) => (bounds[3] > 0.0).then_some((child, Some(bounds))),
                None => (self.near.is_some() && child.h > 0.0).then(|| (child, placed(child))),
            })
            .collect()
    }

    /// The text fragments of `element`, all of them.
    fn texts_of(&self, element: NodeId) -> Option<Vec<Drawn<'a>>> {
        let boxes = self.texts.get(&element)?.clone();
        let Some(layout) = self.near else {
            return Some(boxes);
        };
        let mut all = HashMap::from([(element, boxes)]);
        complete(layout, &mut all, &HashSet::from([element]));
        all.remove(&element)
    }

    fn bounds(&self, f: &Fragment) -> Option<[f32; 4]> {
        self.seen.get(&key(f)).map(|(bounds, _)| *bounds)
    }
}

/// Whether `[x, y, w, h]` holds the point.
fn holds([x, y, w, h]: [f32; 4], (px, py): (f32, f32)) -> bool {
    px >= x && px < x + w && py >= y && py < y + h
}

/// How far the point is from `[x, y, w, h]`, squared; zero inside.
fn distance([x, y, w, h]: [f32; 4], (px, py): (f32, f32)) -> f32 {
    let dx = (x - px).max(px - (x + w)).max(0.0);
    let dy = (y - py).max(py - (y + h)).max(0.0);
    dx * dx + dy * dy
}

/// The boundary of `fragment`, a text drawn at viewport `bounds`, whose
/// edge is nearest `x`: its number among the fragment's characters'.
fn nearest_boundary(
    fragment: &Fragment,
    bounds: [f32; 4],
    x: f32,
    fonts: &text::FontCollection,
) -> usize {
    let FragmentKind::Text(text) = &fragment.kind else {
        return 0;
    };
    let count = text.chars().count();
    let scale = if fragment.w > 0.0 {
        bounds[2] / fragment.w
    } else {
        1.0
    };
    (0..=count)
        .min_by(|&a, &b| {
            let at = |n| (bounds[0] + advance(fragment, n, fonts) * scale - x).abs();
            at(a).total_cmp(&at(b))
        })
        .unwrap_or(0)
}

/// The caret position at the viewport point `(x, y)`: in what `hit`,
/// the element the hit test answers there, shows; `svg` the shape of an
/// outer `<svg>` under the point, when the hit is one. With `near`, the
/// paint order near the viewport, only that is read, if it is enough.
#[allow(clippy::too_many_arguments)]
pub(crate) fn caret_at<'a>(
    document: &Document,
    layout: &'a DocumentLayout,
    (viewport, offsets): (Viewport, &dyn ScrollOffsets),
    fonts: &text::FontCollection,
    hit: NodeId,
    svg: Option<NodeId>,
    point: (f32, f32),
    near: Option<&[Step<'a>]>,
) -> Option<Caret> {
    if let Some(shape) = svg {
        return Some(Caret::At(Boundary {
            node: shape,
            offset: 0,
        }));
    }
    if let Some(steps) = near {
        let caret = caret_near(document, layout, viewport.height, fonts, hit, point, steps);
        if caret.is_some() {
            return caret;
        }
    }
    let drawing = Drawing::whole(layout, viewport, offsets);
    Some(caret_in(document, &drawing, fonts, hit, point))
}

/// [`caret_at`] of `steps`, all there is no further than `reach` above
/// and below the viewport; `None` where what is further off is needed.
pub(crate) fn caret_near<'a>(
    document: &Document,
    layout: &'a DocumentLayout,
    reach: f32,
    fonts: &text::FontCollection,
    hit: NodeId,
    point: (f32, f32),
    steps: &[Step<'a>],
) -> Option<Caret> {
    let drawing = Drawing::of(layout, steps, Some(reach));
    let caret = caret_in(document, &drawing, fonts, hit, point);
    (!drawing.unsure.get()).then_some(caret)
}

/// [`caret_at`] of what `drawing` read.
fn caret_in(
    document: &Document,
    drawing: &Drawing<'_>,
    fonts: &text::FontCollection,
    hit: NodeId,
    point: (f32, f32),
) -> Caret {
    // A text control's place in its value.
    if forms::is_text_control(document, hit) {
        drawing.unsure.set(drawing.near.is_some());
        let offset = control_offset(document, drawing, hit, point, fonts);
        return Caret::Control(hit, offset);
    }
    // A text of the element hit under the point, the last drawn.
    let texts = drawing.texts.get(&hit);
    if let Some(drawn) = texts.and_then(|texts| {
        texts
            .iter()
            .rev()
            .find(|d| drawing.bounds(d.fragment).is_some_and(|b| holds(b, point)))
    }) {
        return text_caret(document, drawing, drawn.fragment, point, fonts)
            .unwrap_or_else(|| start_of(hit));
    }
    // The element's box under the point, else its first.
    let boxes = drawing.boxes.get(&hit).map_or(&[][..], Vec::as_slice);
    let under = boxes
        .iter()
        .find(|f| drawing.bounds(f).is_some_and(|b| holds(b, point)));
    if under.is_none()
        && let Some(layout) = drawing.near
    {
        // The first may be one not read.
        let of_hit = |f: &&Fragment| {
            f.node == hit
                && f.generated.is_none()
                && matches!(f.kind, FragmentKind::Box | FragmentKind::InlineBox)
        };
        let first = layout.iter().find(of_hit).map(key);
        drawing.unsure.set(first != boxes.first().map(|f| key(f)));
    }
    let at = under.or(boxes.first()).copied();
    match at {
        Some(f) => position_in(document, drawing, f, point, fonts),
        None => start_of(hit),
    }
}

/// The start of `node`.
fn start_of(node: NodeId) -> Caret {
    Caret::At(Boundary { node, offset: 0 })
}

/// The caret position in the text fragment `fragment` nearest the
/// point: the boundary nearest it, in the text node it is of; `None`
/// where its characters are no text node's (generated text).
fn text_caret(
    document: &Document,
    drawing: &Drawing<'_>,
    fragment: &Fragment,
    point: (f32, f32),
    fonts: &text::FontCollection,
) -> Option<Caret> {
    let bounds = drawing.bounds(fragment)?;
    let n = nearest_boundary(fragment, bounds, point.0, fonts);
    let element = fragment.node;
    let boxes = drawing.texts_of(element)?;
    let index = boxes
        .iter()
        .position(|d| std::ptr::eq(d.fragment, fragment))?;
    let count = match &fragment.kind {
        FragmentKind::Text(text) => text.chars().count(),
        _ => 0,
    };
    let matched = match_text(document, element, &boxes);
    // The unit drawn at the character after the boundary, else just
    // past the one before it.
    let find = |place: (usize, usize)| {
        document.children(element).find_map(|child| {
            let slots = matched.get(&child)?;
            let unit = slots.iter().position(|s| *s == Slot::At(place))?;
            Some((child, unit))
        })
    };
    if n < count
        && let Some((node, unit)) = find((index, n))
    {
        return Some(Caret::At(Boundary {
            node,
            offset: unit as u32,
        }));
    }
    let (node, unit) = find((index, n.checked_sub(1)?))?;
    let data = document.text(node)?;
    let width = data
        .encode_utf16()
        .nth(unit)
        .map_or(1, |u| if (0xd800..0xdc00).contains(&u) { 2 } else { 1 });
    Some(Caret::At(Boundary {
        node,
        offset: (unit + width) as u32,
    }))
}

/// Where a line item of a block container's lines is.
struct LineItem<'a> {
    fragment: &'a Fragment,
    bounds: [f32; 4],
}

/// The line items of the block container `f` drawn: its texts, and its
/// atomic inlines, inside its inline boxes too. Returns whether there
/// are any at all, drawn or not.
fn line_items<'a>(f: &'a Fragment, drawing: &Drawing<'_>, out: &mut Vec<LineItem<'a>>) -> bool {
    let mut any = false;
    for child in f.children.iter() {
        let item = match &child.kind {
            FragmentKind::Text(_) => true,
            FragmentKind::InlineBox => {
                any |= line_items(child, drawing, out);
                false
            }
            FragmentKind::Box => child.style.display.is_atomic_inline(),
            _ => false,
        };
        any |= item;
        if item && let Some(bounds) = drawing.bounds(child) {
            out.push(LineItem {
                fragment: child,
                bounds,
            });
        }
    }
    any
}

/// Whether a child box is one the point can be placed in by the block
/// direction (the reference browser's hit test candidates), if it is of
/// some height: in flow, not floating, and visible.
fn candidate(f: &Fragment) -> bool {
    matches!(f.kind, FragmentKind::Box)
        && !f.style.position.is_out_of_flow()
        && f.style.float == style::computed::Float::None
        && f.style.visibility == Visibility::Visible
        && !matches!(f.style.position, Position::Fixed)
}

/// The caret position in the box `f` nearest the point.
fn position_in(
    document: &Document,
    drawing: &Drawing<'_>,
    f: &Fragment,
    point: (f32, f32),
    fonts: &text::FontCollection,
) -> Caret {
    let node = f.node;
    // An element whose box is replaced is a point before or after it,
    // but for a canvas, which is its own.
    if let Some(caret) = replaced(document, drawing, f, point) {
        return caret;
    }
    if forms::is_text_control(document, node) {
        return Caret::Control(node, control_offset(document, drawing, node, point, fonts));
    }
    // The contents a box skips, or a box drawn as its own and none of
    // it known, are its start.
    if f.style.skips_contents() {
        return start_of(node);
    }
    // Its lines: the one the point is across, else the nearest, and on
    // it the item nearest.
    let mut items = Vec::new();
    if line_items(f, drawing, &mut items) && items.is_empty() {
        drawing.guessed();
    }
    if !items.is_empty() {
        let line_of = |item: &LineItem<'_>| {
            let [_, y, _, h] = item.bounds;
            if point.1 < y {
                y - point.1
            } else if point.1 >= y + h {
                point.1 - (y + h)
            } else {
                0.0
            }
        };
        let nearest = items
            .iter()
            .min_by(|a, b| {
                line_of(a)
                    .total_cmp(&line_of(b))
                    .then(distance(a.bounds, point).total_cmp(&distance(b.bounds, point)))
            })
            .expect("not empty");
        drawing.nearest_is(line_of(nearest));
        return match nearest.fragment.kind {
            FragmentKind::Text(_) => text_caret(document, drawing, nearest.fragment, point, fonts)
                .unwrap_or_else(|| start_of(node)),
            _ if holds(nearest.bounds, point) => {
                position_in(document, drawing, nearest.fragment, point, fonts)
            }
            // Beside an atomic inline: before it or after it.
            _ => beside(document, nearest.fragment.node, nearest.bounds, point),
        };
    }
    let children = drawing.candidates(f);
    let Some(&(last, last_bounds)) = children.last() else {
        return start_of(node);
    };
    // One that was not read is known to be the one, or may be.
    let unread = || {
        drawing.guessed();
        start_of(node)
    };
    let into = |child: &Fragment| match drawing.bounds(child) {
        Some(_) => position_in(document, drawing, child, point, fonts),
        None => unread(),
    };
    // A flex or grid container's child nearest the point.
    if f.style.display.has_items() {
        let nearest = children
            .iter()
            .filter_map(|(child, bounds)| Some((child, distance((*bounds)?, point))))
            .min_by(|a, b| a.1.total_cmp(&b.1));
        let anywhere = children.iter().any(|(_, bounds)| bounds.is_none());
        return match nearest {
            Some((child, far)) if !anywhere || far.sqrt() < drawing.reach => into(child),
            _ => unread(),
        };
    }
    // A block container's child the point is in or after, the first
    // below it when it is above them all.
    let Some(last_bounds) = last_bounds else {
        return unread();
    };
    if point.1 >= last_bounds[1] {
        return into(last);
    }
    for (child, bounds) in children {
        match bounds {
            Some(b) if point.1 < b[1] + b[3] => return into(child),
            Some(_) => {}
            None => return unread(),
        }
    }
    into(last)
}

/// The caret position at a replaced box `f`, if it is one: a canvas's
/// start; for an image, a medium, a frame or an outer `<svg>`, the point
/// before it in its parent where the point is over its left half, else
/// after it.
fn replaced(
    document: &Document,
    drawing: &Drawing<'_>,
    f: &Fragment,
    point: (f32, f32),
) -> Option<Caret> {
    let node = f.node;
    match document.local_name(node)? {
        "canvas" => Some(start_of(node)),
        "img" | "video" | "audio" | "iframe" | "embed" | "object" => {
            let bounds = drawing.bounds(f)?;
            Some(beside(document, node, bounds, point))
        }
        "svg" if document.svg_tag(node).is_some() => {
            let bounds = drawing.bounds(f)?;
            Some(beside(document, node, bounds, point))
        }
        _ => None,
    }
}

/// The point before `node` in its parent where the point is left of
/// its middle, else the point after it.
fn beside(document: &Document, node: NodeId, bounds: [f32; 4], point: (f32, f32)) -> Caret {
    let Some(parent) = document.parent(node) else {
        return start_of(node);
    };
    let index = document.index_of(node);
    let after = point.0 > bounds[0] + bounds[2] / 2.0;
    Caret::At(Boundary {
        node: parent,
        offset: index + u32::from(after),
    })
}

/// The place in the text control `control`'s value nearest the point:
/// on the line of its text the point is across, or nearest, the
/// boundary nearest it, its character matched to the value's.
fn control_offset(
    document: &Document,
    drawing: &Drawing<'_>,
    control: NodeId,
    point: (f32, f32),
    fonts: &text::FontCollection,
) -> u32 {
    let value = forms::value(document, control);
    if value.is_empty() {
        return 0;
    }
    let Some(boxes) = drawing.texts.get(&control) else {
        return 0;
    };
    let nearest = boxes
        .iter()
        .enumerate()
        .filter_map(|(i, d)| drawing.bounds(d.fragment).map(|b| (i, d, b)))
        .min_by(|a, b| distance(a.2, point).total_cmp(&distance(b.2, point)));
    let Some((index, drawn, bounds)) = nearest else {
        return 0;
    };
    let n = nearest_boundary(drawn.fragment, bounds, point.0, fonts);
    // A password's bullets stand one for each character.
    let shown: String = if document.local_name(control) == Some("input")
        && forms::input_type(document, control) == "password"
    {
        value.chars().map(|_| '\u{2022}').collect()
    } else {
        value.clone()
    };
    let slots = match_data(&shown, &drawn_chars(boxes), &mut 0, &mut false);
    let unit = |place| slots.iter().position(|s| *s == Slot::At(place));
    if let Some(at) = unit((index, n)) {
        return at as u32;
    }
    match n.checked_sub(1).and_then(|before| unit((index, before))) {
        Some(at) => at as u32 + 1,
        None => value.encode_utf16().count() as u32,
    }
}

/// The boxes of the units `start` to `end` of the text control
/// `control`'s value, those on a line together one, in viewport
/// coordinates (an `OpaqueRange`'s, gap batch H); none when the control
/// shows no text.
pub(super) fn control_rects(
    document: &Document,
    layout: &DocumentLayout,
    (viewport, offsets): (Viewport, &dyn ScrollOffsets),
    fonts: &text::FontCollection,
    control: NodeId,
    (start, end): (u32, u32),
) -> Vec<[f32; 4]> {
    let drawing = Drawing::whole(layout, viewport, offsets);
    let Some(boxes) = drawing.texts.get(&control) else {
        return Vec::new();
    };
    let value = forms::value(document, control);
    let slots = match_data(&value, &drawn_chars(boxes), &mut 0, &mut false);
    super::range_rects::text_rects(boxes, &slots, start, end, fonts)
}

/// The caret's box of a text control's place `offset`: a line of no
/// width at the boundary of its text there, in viewport coordinates;
/// `None` when the control shows no text.
pub(super) fn control_caret(
    document: &Document,
    layout: &DocumentLayout,
    (viewport, offsets): (Viewport, &dyn ScrollOffsets),
    fonts: &text::FontCollection,
    control: NodeId,
    offset: u32,
) -> Option<[f32; 4]> {
    let drawing = Drawing::whole(layout, viewport, offsets);
    let boxes = drawing.texts.get(&control)?;
    let value = forms::value(document, control);
    let slots = match_data(&value, &drawn_chars(boxes), &mut 0, &mut false);
    let offset = (offset as usize).min(slots.len());
    // The character drawn at or after the place, else the end of the
    // one before it.
    let (place, end) = match slots[offset..].iter().find_map(|s| match *s {
        Slot::At(place) => Some(place),
        _ => None,
    }) {
        Some(place) => (place, false),
        None => match slots[..offset].iter().rev().find_map(|s| match *s {
            Slot::At(place) => Some(place),
            _ => None,
        }) {
            Some(place) => (place, true),
            // An empty value: the start of its line.
            None => ((0, 0), false),
        },
    };
    let drawn = boxes.get(place.0)?;
    let x = advance(drawn.fragment, place.1 + usize::from(end), fonts);
    let r = drawn.rect;
    Some(map(
        &drawn.matrix,
        Rect {
            x: r.x + x,
            y: r.y,
            w: 0.0,
            h: r.h,
        },
    ))
}
