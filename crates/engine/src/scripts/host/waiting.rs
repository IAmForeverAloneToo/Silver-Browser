//! The elements with an answer to come that a page need not hold: an
//! image, a script or a media element whose load is under way. HTML keeps
//! each from being collected until its events were fired (sections 4.8.4,
//! 4.8.11.18), whether or not a script holds it, in the document or out
//! of it. The bindings hold the objects of those this module names, and
//! the host their nodes; both let go once nothing is to come.

use dom::{Document, NodeId};

use super::DocumentHost;
use crate::image_store;
use crate::loader::Page;
use crate::scripts::canvas::SharedDrawables;

/// Whether the `img` `node` is still to hear of the image it asks for: it
/// has one to load, and was not told of it yet. One that asks for none, or
/// lazily, or in a document that loads none, waits for nothing.
fn image_waits(
    document: &Document,
    page: Option<&Page>,
    media: &style::Media,
    drawables: Option<&SharedDrawables>,
    node: NodeId,
) -> bool {
    let now = image_store::scanned(document, node, media);
    if now.0.is_empty() || !document.has_window(node) || image_store::asks_lazy(document, node) {
        return false;
    }
    let (Some(page), Some(drawables)) = (page, drawables) else {
        return false;
    };
    let told = drawables
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .was_told(node, page.id(), &now);
    !told && page.initiator().is_some() && page.resolve(document, &now.0).is_some()
}

impl DocumentHost {
    /// Whether an event of a load is still to be fired at `node`.
    pub(super) fn waits(&self, node: NodeId) -> bool {
        self.loading.contains(&node)
            || match self.document.tag(node) {
                Some("img") => image_waits(
                    &self.document,
                    self.page.as_ref(),
                    &self.window.media,
                    self.window.own.drawables.as_ref(),
                    node,
                ),
                Some("audio" | "video") => self.media.has_events_to_come(node, &self.document),
                _ => false,
            }
    }

    /// The load of `element`, a script or a link, began: its `load` or
    /// `error` is to come.
    pub(crate) fn load_began(&mut self, element: NodeId) {
        self.loading.insert(element);
    }

    /// `element` is told how its load went now, or is never to be.
    pub(crate) fn load_told(&mut self, element: NodeId) {
        self.loading.remove(&element);
    }
}
