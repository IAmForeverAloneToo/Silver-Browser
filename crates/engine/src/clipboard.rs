//! The user's copy, cut and paste in a page (Clipboard API and events
//! section 5): each fires its event first, whose listener may refuse the
//! page's own and, for a copy or a cut, give other text. Only the user's
//! key gets here: the browser process hands a paste's text over for it,
//! and takes one text for each copy it asked for; a script has no way to
//! ask for either (`docs/design/writing.md`).

use dom::NodeId;

use crate::{Engine, Key, scripts};

impl Engine {
    /// Where a clipboard event goes: in what is edited, where the caret
    /// is; else the element focused, or the one selected in, or the body.
    fn clipboard_target(&self) -> Option<NodeId> {
        let document = &self.shown.document;
        let selected = document.selection().and_then(|(_, at)| {
            std::iter::once(at.node)
                .chain(document.ancestors(at.node))
                .find(|&n| document.is_element(n))
        });
        let focused = document.focused();
        selected
            .filter(|&n| focused.is_none_or(|focused| document.is_inclusive_ancestor(focused, n)))
            .or(focused)
            .or_else(|| {
                let root = document.document_element()?;
                document
                    .children(root)
                    .find(|&child| document.tag(child) == Some("body"))
                    .or(Some(root))
            })
    }

    /// Fires `kind`, with `pasted` for a paste. Whether a listener refused
    /// the page's own.
    fn clipboard_event(&mut self, kind: &'static str, pasted: Option<&str>) -> bool {
        let Some(target) = self.clipboard_target() else {
            return false;
        };
        let mut event = js::EventInit::new("ClipboardEvent", kind)
            .with("bubbles", js::Field::Bool(true))
            .with("cancelable", js::Field::Bool(true))
            .with("composed", js::Field::Bool(true));
        if let Some(text) = pasted {
            event = event.with("pasted", js::Field::String(text.to_owned()));
        }
        self.fire(js::Target::Node(scripts::handle(target)), event) == Some(true)
    }

    /// Whether `key` is the user's copy, cut or paste, which come after
    /// its `keydown` ([`Engine::copy_asked`], [`Engine::paste`]) unless a
    /// listener refused that.
    pub(crate) fn is_clipboard_key(&self, key: &Key) -> bool {
        let m = self.modifiers;
        let mac = cfg!(target_os = "macos");
        let command = if mac { m.meta } else { m.ctrl };
        match key.key.as_str() {
            "c" | "C" | "x" | "X" | "v" | "V" => command && !m.alt,
            "Insert" => !mac && (m.ctrl != m.shift),
            "Delete" => !mac && m.shift && !m.ctrl && !m.alt,
            _ => false,
        }
    }

    /// The text to put on the clipboard for the user's copy, or for the
    /// first half of a cut, whose second is [`Engine::cut`]: what the page
    /// wrote where it refused, else what is selected.
    pub fn copy_asked(&mut self, cut: bool) -> Option<String> {
        if let Some(node) = self.focused_frame() {
            return self.with_frame(node, |child| child.copy_asked(cut))?;
        }
        self.shown.cut_refused = false;
        if std::mem::take(&mut self.shown.clipboard_refused) {
            return None;
        }
        self.shown.scripts.take_clipboard_written();
        let kind = if cut { "cut" } else { "copy" };
        if self.clipboard_event(kind, None) {
            // The page took it on itself: a cut takes nothing out.
            self.shown.cut_refused = cut;
            let written = self.shown.scripts.take_clipboard_written();
            return written.filter(|text| !text.is_empty());
        }
        match cut {
            true => self.copy_to_cut(),
            false => self.copy(),
        }
    }

    /// Whether the page leaves the user's paste of `text` to the engine.
    pub(crate) fn may_paste(&mut self, text: &str) -> bool {
        !std::mem::take(&mut self.shown.clipboard_refused)
            && !self.clipboard_event("paste", Some(text))
    }
}
