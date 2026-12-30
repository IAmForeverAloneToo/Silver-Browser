//! The paint order near the viewport, kept while it stands: a viewport's
//! height around the viewport, as a frame is painted. The pointer's hit
//! test, each of the mouse events of a move and the frame after it all
//! read the same one, and working it out walks all the page's boxes. The
//! place the pointer selects to is looked for in another, which has what
//! is beside the viewport too: the nearest line may be there. Each is
//! kept by the ways to the fragments in the layout's tree, not by the
//! fragments themselves, which are found again by those ways when it is
//! read.

use std::collections::{HashMap, HashSet};

use dom::NodeId;
use layout::{DocumentLayout, Fragment, FragmentKind};
use paint::{Rect, Step, StepOf, Viewport, padding_box};
use style::transform::Matrix;

use crate::{DrawnAt, Engine};

/// What the order was worked out from: the layouts run, those written
/// into since, and the viewport and the scroll offsets as drawn.
#[derive(Debug, Clone, PartialEq)]
struct Key {
    layouts: (u64, u64),
    at: DrawnAt,
}

/// The way to a fragment from the one around it: that one's number among
/// the ways, `None` for the layout's roots, and which of its children.
type Way = (Option<u32>, u32);

/// A fragment of a step: the number of the way to it; and for a box of
/// an element's own, the element and its padding box.
#[derive(Debug, Clone, Copy)]
struct At {
    way: u32,
    own: Option<(NodeId, Rect)>,
}

/// The paint order near the viewport as last worked out.
pub(crate) struct Near {
    key: Key,
    /// The ways to the steps' fragments, each after the one it goes on
    /// from.
    ways: Vec<Way>,
    steps: Vec<StepOf<At>>,
}

/// Which of the orders kept.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Which {
    /// As a frame is painted.
    Painted,
    /// With what is left and right of the viewport, however far.
    Beside,
}

impl Near {
    fn of(key: Key, layout: &DocumentLayout, steps: &[Step<'_>]) -> Near {
        let address = |f: &Fragment| std::ptr::from_ref(f) as usize;
        let mut wanted: HashMap<usize, u32> = HashMap::new();
        for step in steps {
            step.map(|fragment| wanted.insert(address(fragment), u32::MAX));
        }
        let mut left = wanted.len();
        let mut ways: Vec<Way> = Vec::new();
        // The way to the fragment the walk is at: each one's child, and
        // its number once there is one.
        let mut path: Vec<(u32, Option<u32>)> = Vec::new();
        let children = |list: &'_ [Fragment]| (0..list.len() as u32).rev();
        let mut stack: Vec<(&Fragment, u32, usize)> = Vec::new();
        stack.extend(children(&layout.roots).map(|i| (&layout.roots[i as usize], i, 0)));
        while let Some((fragment, child, depth)) = stack.pop() {
            if left == 0 {
                break;
            }
            path.truncate(depth);
            path.push((child, None));
            if let Some(way) = wanted.get_mut(&address(fragment)) {
                let mut from = None;
                for (child, number) in &mut path {
                    let number = *number.get_or_insert_with(|| {
                        ways.push((from, *child));
                        ways.len() as u32 - 1
                    });
                    from = Some(number);
                }
                *way = from.expect("the path ends in it");
                left -= 1;
            }
            let list = &fragment.children;
            stack.extend(children(list).map(|i| (&list[i as usize], i, depth + 1)));
        }
        let steps = steps
            .iter()
            .map(|step| {
                let rect = match step {
                    Step::Box { rect, .. } => Some(*rect),
                    _ => None,
                };
                step.map(|fragment| At {
                    way: wanted[&address(fragment)],
                    own: rect
                        .filter(|_| fragment.generated.is_none())
                        .map(|rect| (fragment.node, padding_box(fragment, rect))),
                })
            })
            .collect();
        Near { key, ways, steps }
    }

    /// The steps, their fragments those of `layout`, which they were
    /// worked out of.
    fn steps<'a>(&self, layout: &'a DocumentLayout) -> Option<Vec<Step<'a>>> {
        let mut found: Vec<&'a Fragment> = Vec::with_capacity(self.ways.len());
        for &(from, child) in &self.ways {
            let list: &'a [Fragment] = match from {
                Some(from) => &found.get(from as usize)?.children,
                None => &layout.roots,
            };
            found.push(list.get(child as usize)?);
        }
        self.steps
            .iter()
            .map(|step| step.try_map(|at| found.get(at.way as usize).copied()))
            .collect()
    }

    /// The viewport point `(x, y)` from the padding edge of `node`'s
    /// first box here, in that box's coordinates; `None` with no box.
    fn padding_offset(&self, node: NodeId, x: f32, y: f32) -> Option<(f32, f32)> {
        let mut points: Vec<(f32, f32)> = vec![(x, y)];
        let mut passed = 0u32;
        for step in &self.steps {
            if passed > 0 {
                match step {
                    StepOf::PushGroup { .. } => passed += 1,
                    StepOf::PopGroup => passed -= 1,
                    _ => {}
                }
                continue;
            }
            let (px, py) = points[points.len() - 1];
            match step {
                StepOf::Box { fragment, .. } => {
                    if let Some((_, padding)) = fragment.own.filter(|(own, _)| *own == node) {
                        return Some((px - padding.x, py - padding.y));
                    }
                }
                StepOf::PushGroup { matrix, .. } => {
                    match matrix.inverse().and_then(|inverse| inverse.project(px, py)) {
                        Some(inside) => points.push(inside),
                        None => passed = 1,
                    }
                }
                StepOf::PopGroup if points.len() > 1 => {
                    points.pop();
                }
                _ => {}
            }
        }
        None
    }
}

impl Engine {
    /// The viewport as a frame is painted, and the scroll containers'
    /// offsets.
    pub(crate) fn drawn_viewport(&self) -> (Viewport, paint::Offsets) {
        let (scroll_y, offsets) = self.drawn_offsets();
        let viewport = Viewport {
            width: self.viewport.0,
            height: self.viewport.1,
            scroll_y,
        };
        (viewport, offsets)
    }

    fn near_key(&self) -> Key {
        let (scroll_y, _) = self.drawn_offsets();
        Key {
            layouts: (self.layout_runs, self.layouts_written),
            at: self.drawn_at((0, 0), scroll_y),
        }
    }

    /// The paint order near the viewport, of the layout as it is: call
    /// [`Engine::layout`] first.
    pub(crate) fn near_steps(&self, which: Which) -> Vec<Step<'_>> {
        let Some(cached) = self.shown.layout.as_ref() else {
            return Vec::new();
        };
        let kept = self.shown.near[which as usize].as_ref();
        let known = kept.filter(|near| near.key == self.near_key());
        if let Some(steps) = known.and_then(|near| near.steps(&cached.layout)) {
            return steps;
        }
        let (viewport, offsets) = self.drawn_viewport();
        let order = match which {
            Which::Painted => paint::paint_order_in,
            Which::Beside => paint::paint_order_beside,
        };
        order(&cached.layout.roots, viewport, &offsets, viewport.height)
    }

    /// Lays out, and keeps the paint order near the viewport for those
    /// who read it next.
    pub(crate) fn keep_near(&mut self, which: Which) {
        self.layout(self.viewport.0);
        let key = self.near_key();
        let kept = self.shown.near[which as usize].as_ref();
        if kept.is_some_and(|near| near.key == key) {
            return;
        }
        self.shown.near[which as usize] = self.shown.layout.as_ref().map(|cached| {
            let steps = self.near_steps(which);
            Near::of(key, &cached.layout, &steps)
        });
        #[cfg(test)]
        {
            self.near_made += 1;
        }
    }

    /// The point `(x, y)` from `node`'s padding edge: from its first box's,
    /// in that box's coordinates, as the paint order places it, wherever
    /// it is: a script that holds the pointer hears of a box scrolled far
    /// away too. The point itself when it has none.
    pub(crate) fn padding_offset(&mut self, node: NodeId, x: f32, y: f32) -> (f32, f32) {
        if self.viewport.0 == 0.0 {
            return (x, y);
        }
        self.keep_near(Which::Painted);
        let near = self.shown.near[Which::Painted as usize].as_ref();
        if let Some(found) = near.and_then(|near| near.padding_offset(node, x, y)) {
            return found;
        }
        let Some(cached) = self.shown.layout.as_ref() else {
            return (x, y);
        };
        let is_box = |f: &Fragment| {
            f.node == node
                && f.generated.is_none()
                && matches!(f.kind, FragmentKind::Box | FragmentKind::InlineBox)
        };
        if !cached.layout.iter().any(is_box) {
            return (x, y);
        }
        let (viewport, offsets) = self.drawn_viewport();
        let steps = paint::paint_order_everywhere(&cached.layout.roots, viewport, &offsets);
        Near::of(self.near_key(), &cached.layout, &steps)
            .padding_offset(node, x, y)
            .unwrap_or((x, y))
    }
}

/// The bounds in viewport coordinates of the first box of `node` in
/// `steps`, `[x, y, width, height]`.
pub(crate) fn bounds_of(steps: &[Step<'_>], node: NodeId) -> Option<[f32; 4]> {
    first_box(steps, node, |kind| matches!(kind, FragmentKind::Box))
}

/// The bounds of the first box of each of `nodes`, in one pass.
pub(crate) fn first_boxes(
    steps: &[Step<'_>],
    nodes: &HashSet<NodeId>,
) -> HashMap<NodeId, [f32; 4]> {
    let mut found = HashMap::new();
    if nodes.is_empty() {
        return found;
    }
    let mut matrices = vec![Matrix::IDENTITY];
    for step in steps {
        let matrix = *matrices.last().expect("the viewport's");
        match step {
            Step::PushGroup { matrix: inner, .. } => matrices.push(matrix.then(inner)),
            Step::PopGroup if matrices.len() > 1 => {
                matrices.pop();
            }
            Step::Box { fragment, rect, .. }
                if nodes.contains(&fragment.node)
                    && fragment.generated.is_none()
                    && matches!(fragment.kind, FragmentKind::Box | FragmentKind::InlineBox) =>
            {
                found
                    .entry(fragment.node)
                    .or_insert_with(|| crate::scripts::map(&matrix, *rect));
            }
            _ => {}
        }
    }
    found
}

/// The bounds of the first box of `node` that is one `of` says.
pub(crate) fn first_box(
    steps: &[Step<'_>],
    node: NodeId,
    of: impl Fn(&FragmentKind) -> bool,
) -> Option<[f32; 4]> {
    let mut matrices = vec![Matrix::IDENTITY];
    for step in steps {
        let matrix = *matrices.last().expect("the viewport's");
        match step {
            Step::PushGroup { matrix: inner, .. } => matrices.push(matrix.then(inner)),
            Step::PopGroup if matrices.len() > 1 => {
                matrices.pop();
            }
            Step::Box { fragment, rect, .. }
                if fragment.node == node && fragment.generated.is_none() && of(&fragment.kind) =>
            {
                return Some(crate::scripts::map(&matrix, *rect));
            }
            _ => {}
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Button, ColorScheme, Preferences};

    fn engine() -> Engine {
        let font = text::FontCollection::from_bytes(text::TEST_FONT.to_vec(), 0);
        let mut engine = Engine::with_fonts(font.expect("the test font"));
        engine.set_scripting(true);
        engine
    }

    /// What the steps kept say, next to those worked out anew.
    fn same(engine: &mut Engine) -> bool {
        [Which::Painted, Which::Beside].into_iter().all(|which| {
            engine.keep_near(which);
            let kept = format!("{:?}", engine.near_steps(which));
            let near = engine.shown.near[which as usize].take().expect("kept");
            let anew = format!("{:?}", engine.near_steps(which));
            engine.shown.near[which as usize] = Some(near);
            kept == anew
        })
    }

    #[test]
    fn the_order_kept_goes_with_whatever_it_was_worked_out_from() {
        let mut engine = engine();
        engine.set_preferences(Preferences {
            color_scheme: ColorScheme::Light,
            reduced_motion: true,
        });
        engine.load_document(
            "<!doctype html><style>body { margin: 0 } .t { transform: translateX(0px) }
             .s { height: 60px; overflow: auto } p { height: 40px; margin: 0 }</style>
             <div class=t id=t style='width: 50px; height: 50px'>one</div>
             <div class=s id=s><p>two</p><p>three</p><p>four</p></div>
             <p style='position: sticky; top: 0'>five</p><div style='height: 3000px'>six</div>",
        );
        engine.frame(300, 200);
        let run = crate::differential::run_script;
        let t = engine.hit_test(10.0, 10.0);
        assert!(t.is_some() && same(&mut engine));
        // Written into the layout.
        let (runs, written) = (engine.layout_runs(), engine.layouts_written);
        run(&mut engine, "t.style.transform = 'translateX(100px)'");
        assert_eq!(engine.hit_test(110.0, 10.0), t);
        assert_ne!(engine.hit_test(10.0, 10.0), t);
        assert_eq!(engine.layout_runs(), runs, "with no layout");
        assert!(engine.layouts_written > written && same(&mut engine));
        // Laid out again.
        run(&mut engine, "t.style.width = '150px'");
        assert_eq!(engine.hit_test(240.0, 10.0), t);
        assert!(same(&mut engine));
        // A scroll container's scroll, the page's, and the viewport.
        let before = engine.hit_test(10.0, 80.0);
        engine.wheel(10.0, 80.0, 45.0);
        assert_ne!(engine.hit_test(10.0, 80.0), before);
        assert!(same(&mut engine));
        engine.scroll_to(1000.0);
        assert_ne!(engine.hit_test(110.0, 10.0), t);
        assert!(same(&mut engine));
        engine.frame(200, 150);
        assert!(same(&mut engine));
    }

    #[test]
    fn a_box_is_measured_from_wherever_it_is() {
        let mut engine = engine();
        engine.set_preferences(Preferences {
            color_scheme: ColorScheme::Light,
            reduced_motion: true,
        });
        engine.load_document(
            "<!doctype html><style>body { margin: 0 } div { height: 50px }</style>
             <div id=top style='border: 3px solid; margin: 10px'>one</div>
             <div style='width: 9000px'><div id=side style='margin-left: 8000px'>two</div></div>
             <h1 id=stays style='position: sticky; top: 5px; margin: 0; height: 30px'>three</h1>
             <div id=none style='display: none'></div><div style='height: 20000px'></div>
             <div id=turned style='width: 100px; transform: translate(7px, 0) scale(2)'>four</div>",
        );
        let run = crate::differential::run_script;
        engine.frame(300, 200);
        let at = |engine: &mut Engine, id: &str| {
            let document = &engine.shown.document;
            let is = |&n: &NodeId| document.attr(n, "id") == Some(id);
            let node = document.subtree(document.root()).find(is).expect("it");
            engine.padding_offset(node, 100.0, 60.0)
        };
        // Beside the viewport, and twenty thousand pixels below it.
        assert_eq!(at(&mut engine, "side"), (100.0 - 8000.0, 60.0 - 76.0));
        let (x, y) = at(&mut engine, "turned");
        assert_eq!(x, (100.0 - 7.0 + 50.0) / 2.0);
        assert!((-10_200.0..-10_000.0).contains(&y), "{y}");
        assert_eq!(at(&mut engine, "none"), (100.0, 60.0));
        // Above it, the page scrolled on.
        engine.scroll_to(6000.0);
        engine.frame(300, 200);
        assert_eq!(at(&mut engine, "top"), (100.0 - 13.0, 60.0 + 6000.0 - 13.0));
        // One that stays is where it is drawn, by a script's measure too.
        assert_eq!(at(&mut engine, "stays"), (100.0, 55.0));
        run(
            &mut engine,
            "document.title = stays.getBoundingClientRect().top",
        );
        assert_eq!(engine.title(), "5");
    }

    #[test]
    fn a_pointer_moved_over_a_page_lays_nothing_out_and_walks_it_once() {
        let mut engine = engine();
        let rows = "<p>some <b>words</b> here</p>".repeat(200);
        engine.load_document(&format!("<!doctype html><body>{rows}"));
        engine.frame(300, 200);
        engine.pointer_down(20.0, 20.0, Button::Primary, 1);
        engine.pointer_move(30.0, 30.0);
        engine.frame(300, 200);
        let (runs, made) = (engine.layout_runs(), engine.near_made);
        for i in 0..20 {
            engine.pointer_move(25.0 + (i * 7) as f32, 15.0 + (i * 9) as f32);
            engine.frame(300, 200);
        }
        assert_eq!(engine.layout_runs(), runs);
        assert_eq!(engine.near_made, made);
        assert!(
            engine
                .shown
                .document
                .selection()
                .is_some_and(|(a, b)| a != b)
        );
    }
}
