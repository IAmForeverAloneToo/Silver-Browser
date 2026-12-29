//! `Selection.modify()`: what a script moves or extends the selection by,
//! over the same places the user's keys go by (`crate::caret`).

use dom::{Boundary, Document};
use layout::DocumentLayout;
use paint::{ScrollOffsets, Viewport};
use style::Styles;

use crate::caret::{By, Places};

/// One step: to where, and whether the selection grows to there.
#[derive(Debug, Clone, Copy)]
pub(super) struct Step {
    extend: bool,
    forward: bool,
    /// A unit, or none for the paragraph's own end.
    by: Option<By>,
}

impl Step {
    /// The step a script named; none where a word is not known, or names
    /// the sentences, which are not told apart here.
    pub(super) fn of(extend: bool, direction: &str, by: &str) -> Option<Step> {
        let forward = match direction {
            "forward" | "right" => true,
            "backward" | "left" => false,
            _ => return None,
        };
        let by = match by {
            "character" => Some(By::Character),
            "word" => Some(By::Word),
            // No line is to the left, as the reference browser has it.
            "line" if direction == "left" => return None,
            "line" => Some(By::Line),
            "lineboundary" => Some(By::LineEdge),
            "paragraph" => Some(By::Paragraph),
            "paragraphboundary" => None,
            "documentboundary" => Some(By::Document),
            _ => return None,
        };
        Some(Step {
            extend,
            forward,
            by,
        })
    }

    /// The selection's anchor and focus after it, inside what is edited
    /// if the focus is there.
    pub(super) fn taken(
        self,
        document: &Document,
        styles: &Styles,
        layout: &DocumentLayout,
        shown: (Viewport, &dyn ScrollOffsets),
        fonts: &text::FontCollection,
        (anchor, focus): (Boundary, Boundary),
    ) -> Option<(Boundary, Boundary)> {
        let host = std::iter::once(focus.node)
            .chain(document.ancestors(focus.node))
            .find(|&n| crate::focus::is_editing_host(document, n));
        let places = Places::of(document, styles, layout, shown, fonts, None, host);
        let (from, to) = (
            places.nearest(document, anchor)?,
            places.nearest(document, focus)?,
        );
        // One that is moved goes on from its end that way.
        let at = match (self.extend, self.forward) {
            (true, _) => to,
            (false, true) => from.max(to),
            (false, false) => from.min(to),
        };
        let collapses = !self.extend && anchor != focus && matches!(self.by, Some(By::Character));
        let reached = match self.by {
            _ if collapses => at,
            Some(by) => places.moved(at, by, self.forward, &mut None),
            None => places.paragraph_edge(at, self.forward),
        };
        if reached == at && !collapses && (self.extend || anchor == focus) {
            return None;
        }
        let focus = places.boundary(document, reached, self.extend && reached > from);
        Some((if self.extend { anchor } else { focus }, focus))
    }
}
