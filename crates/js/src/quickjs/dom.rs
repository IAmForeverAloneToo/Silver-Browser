//! The DOM's natives (M25): the functions the bootstrap's classes call,
//! each turning its arguments into a [`Call`] of the host and the host's
//! [`Answer`] into a value, and charging the work the host reports to
//! the run's budget. Only the bootstrap's closure holds them.

use std::cell::Cell;
use std::rc::Rc;

use rquickjs::function::Rest;
use rquickjs::{Array, CaughtError, Coerced, Ctx, Exception, Function, Object, Value};

use super::modules::{self, Referrer};

use super::{Entries, Slot, evaluate, report, thrown, with_host};
use crate::{
    Answer, Call, CustomCall, DomError, ErrorKind, Handle, MAX_HANDLE, RealmKind, ScriptError,
    ScriptingHost, WORK_PER_STEP,
};

/// The bindings, run in each new realm before any page's script.
pub(super) const BOOTSTRAP: &str = include_str!("bootstrap.js");
/// The name the bootstrap's frames carry in a stack, as its URL.
pub(super) const BOOTSTRAP_NAME: &str = "bootstrap";
/// The binding chunks (D64), each read into a realm at its first use: a
/// function of the bootstrap's names it uses. By the name the bootstrap
/// asks for it by (`native.chunk`), the name its frames carry in a stack,
/// and its source: WebGPU and WebGL's (M41), `Intl`, IndexedDB and
/// `navigator.storage`, Web Audio, WebAssembly, the 2D canvas and
/// `OffscreenCanvas`, and the Web Animations API (D75).
pub(super) const CHUNKS: [(&str, &str, &str); 7] = [
    ("gpu", "bootstrap-gpu", include_str!("bootstrap_gpu.js")),
    ("intl", "bootstrap-intl", include_str!("bootstrap_intl.js")),
    ("idb", "bootstrap-idb", include_str!("bootstrap_idb.js")),
    (
        "audio",
        "bootstrap-audio",
        include_str!("bootstrap_audio.js"),
    ),
    ("wasm", "bootstrap-wasm", include_str!("bootstrap_wasm.js")),
    (
        "canvas",
        "bootstrap-canvas",
        include_str!("bootstrap_canvas.js"),
    ),
    (
        "animations",
        "bootstrap-animations",
        include_str!("bootstrap_animations.js"),
    ),
];

/// Whether `url` names the bootstrap or one of its chunks, whose frames
/// a stack leaves out and which no page may import.
pub(super) fn is_bindings(url: &str) -> bool {
    url == BOOTSTRAP_NAME || CHUNKS.iter().any(|&(_, name, _)| name == url)
}

/// What the natives charge the work they report to: the run's steps,
/// the work not yet a whole step, and the budget's end.
#[derive(Clone)]
pub(super) struct Budget {
    pub(super) steps: Rc<Cell<u32>>,
    pub(super) work: Rc<Cell<u64>>,
    pub(super) exhausted: Rc<Cell<bool>>,
    pub(super) limit: u32,
}

impl Budget {
    /// Adds `units` of work, a step for each [`WORK_PER_STEP`]; past the
    /// budget the run is spent, which the interrupt handler ends at its
    /// next check, and no further native does anything meanwhile.
    pub(super) fn charge(&self, units: u64) {
        let work = self.work.get().saturating_add(units);
        let steps = u32::try_from(work / WORK_PER_STEP).unwrap_or(u32::MAX);
        self.work.set(work % WORK_PER_STEP);
        let total = self.steps.get().saturating_add(steps);
        self.steps.set(total);
        if total > self.limit {
            self.exhausted.set(true);
        }
    }
}

/// A native's arguments, read as the call it makes needs them.
struct Args<'a, 'js> {
    ctx: &'a Ctx<'js>,
    values: &'a [Value<'js>],
    /// The realm's copied bytes, which [`Args::bytes`] takes by token.
    stash: Option<&'a super::bytes_in::Stashed>,
}

impl<'js> Args<'_, 'js> {
    fn value(&self, i: usize) -> Value<'js> {
        self.values
            .get(i)
            .cloned()
            .unwrap_or_else(|| Value::new_undefined(self.ctx.clone()))
    }

    /// A node's handle: a whole number no greater than [`MAX_HANDLE`].
    fn handle(&self, i: usize) -> rquickjs::Result<Handle> {
        let number = self.value(i).as_number().unwrap_or(f64::NAN);
        if number.fract() != 0.0 || !(0.0..=MAX_HANDLE as f64).contains(&number) {
            return Err(Exception::throw_type(self.ctx, "not a node"));
        }
        Ok(Handle(number as u64))
    }

    /// A handle, or `None` for `null` or `undefined`.
    fn maybe_handle(&self, i: usize) -> rquickjs::Result<Option<Handle>> {
        if self.value(i).is_null() || self.value(i).is_undefined() {
            return Ok(None);
        }
        self.handle(i).map(Some)
    }

    fn bool(&self, i: usize) -> bool {
        self.value(i).as_bool().unwrap_or(false)
    }

    /// A whole number the bootstrap has already converted as Web IDL
    /// says (a `long`, or a timer's id); anything else is 0.
    fn integer(&self, i: usize) -> f64 {
        let number = self.value(i).as_number().unwrap_or(0.0);
        if number.is_finite() {
            number.trunc()
        } else {
            0.0
        }
    }

    /// A number the bootstrap has already converted; anything else is 0.
    fn number(&self, i: usize) -> f64 {
        self.value(i).as_number().unwrap_or(0.0)
    }

    /// A list of numbers, as an array of them; anything else in it 0.
    fn numbers(&self, i: usize) -> rquickjs::Result<Vec<f64>> {
        let Some(array) = self.value(i).into_array() else {
            return Err(Exception::throw_type(self.ctx, "not an array"));
        };
        array
            .iter::<Value<'_>>()
            .map(|value| value.map(|value| value.as_number().unwrap_or(0.0)))
            .collect()
    }

    /// A list of nodes' handles, as an array of them.
    fn handles(&self, i: usize) -> rquickjs::Result<Vec<Handle>> {
        self.numbers(i)?
            .into_iter()
            .map(|number| {
                if number.fract() != 0.0 || !(0.0..=MAX_HANDLE as f64).contains(&number) {
                    return Err(Exception::throw_type(self.ctx, "not a node"));
                }
                Ok(Handle(number as u64))
            })
            .collect()
    }

    /// A list of strings, as an array of them.
    fn strings(&self, i: usize) -> rquickjs::Result<Vec<String>> {
        let Some(array) = self.value(i).into_array() else {
            return Err(Exception::throw_type(self.ctx, "not an array"));
        };
        array.iter::<String>().collect()
    }

    /// Bytes, as the bindings pass them: a token of the bytes the
    /// binding copied (`bytesStash`, G255 step 7a), taken once, or a
    /// string of code units 0 to 255; `None` for `null`. A token the
    /// realm does not hold is an internal error, never a read.
    fn bytes(&self, i: usize) -> rquickjs::Result<Option<Vec<u8>>> {
        let value = self.value(i);
        if value.is_null() {
            return Ok(None);
        }
        if let Some(number) = value.as_number() {
            return super::bytes_in::token_of(number)
                .and_then(|token| self.stash.and_then(|stash| stash.borrow_mut().take(token)))
                .map(Some)
                .ok_or_else(|| Exception::throw_internal(self.ctx, "no such bytes"));
        }
        let text = self.string(i)?;
        text.chars()
            .map(|c| u8::try_from(c).map_err(|_| Exception::throw_type(self.ctx, "not bytes")))
            .collect::<rquickjs::Result<Vec<u8>>>()
            .map(Some)
    }

    /// A canvas's call: the operation's name first, then its pixels as
    /// base64 when `bytes` holds them, then its arguments, each a number
    /// or a string (a boolean as 0 or 1).
    fn canvas(&self, bytes: Option<Vec<u8>>) -> rquickjs::Result<Call> {
        let op = self.string(0)?;
        let mut numbers = Vec::new();
        let mut strings = Vec::new();
        let first = if bytes.is_some() { 2 } else { 1 };
        for value in self.values.iter().skip(first) {
            if let Some(number) = value.as_number() {
                numbers.push(number);
            } else if let Some(flag) = value.as_bool() {
                numbers.push(f64::from(u8::from(flag)));
            } else if let Some(text) = value.as_string() {
                strings.push(text.to_string()?);
            } else {
                return Err(Exception::throw_type(self.ctx, "not a canvas argument"));
            }
        }
        Ok(Call::Canvas(Box::new(crate::dom::CanvasCall {
            op,
            numbers,
            strings,
            bytes,
        })))
    }

    /// A string, or `None` for `null` or `undefined`.
    fn maybe_string(&self, i: usize) -> rquickjs::Result<Option<String>> {
        if self.value(i).is_null() || self.value(i).is_undefined() {
            return Ok(None);
        }
        self.string(i).map(Some)
    }

    /// A string, which the bootstrap has made well formed.
    fn string(&self, i: usize) -> rquickjs::Result<String> {
        match self.value(i).as_string() {
            Some(text) => text.to_string(),
            None => Err(Exception::throw_type(self.ctx, "not a string")),
        }
    }
}

/// A native that makes `call` of the host from its arguments.
type Decode = fn(&Args<'_, '_>) -> rquickjs::Result<Call>;

/// A WebSocket's call (G74) as the host is asked it.
fn socket(call: crate::dom::SocketCall) -> Call {
    Call::Socket(Box::new(call))
}

/// An EventSource's call (G74) as the host is asked it.
fn source(call: crate::dom::SourceCall) -> Call {
    Call::Source(Box::new(call))
}

/// A custom element call (D70) as the host is asked it.
fn custom(call: CustomCall) -> Call {
    Call::Custom(Box::new(call))
}

/// The natives whose calls may make scripts ready to run at once: those
/// that insert nodes (a script made by a script runs when it is
/// connected, or given children) or set attributes (or a `src`), and
/// `document.write`.
const RUN_SCRIPTS: &[&str] = &[
    "insert",
    "replace",
    "replaceAll",
    "setTextContent",
    "setAttribute",
    "setAttributeNS",
    "setInnerHTML",
    "setOuterHTML",
    "insertAdjacentHTML",
    "write",
];

/// The natives, by the name the bootstrap calls them by.
const NATIVES: &[(&str, Decode)] = &[
    ("document", |_| Ok(Call::Document)),
    ("wrap", |a| Ok(Call::Wrap(a.handle(0)?))),
    ("takePins", |_| Ok(Call::TakePins)),
    ("kind", |a| Ok(Call::Kind(a.handle(0)?))),
    ("tag", |a| Ok(Call::Tag(a.handle(0)?))),
    ("parent", |a| Ok(Call::Parent(a.handle(0)?))),
    ("firstChild", |a| Ok(Call::FirstChild(a.handle(0)?))),
    ("lastChild", |a| Ok(Call::LastChild(a.handle(0)?))),
    ("previousSibling", |a| {
        Ok(Call::PreviousSibling(a.handle(0)?))
    }),
    ("nextSibling", |a| Ok(Call::NextSibling(a.handle(0)?))),
    ("children", |a| Ok(Call::Children(a.handle(0)?))),
    ("elementChildren", |a| {
        Ok(Call::ElementChildren(a.handle(0)?))
    }),
    ("version", |_| Ok(Call::Version)),
    ("connected", |a| Ok(Call::Connected(a.handle(0)?))),
    ("contains", |a| {
        Ok(Call::Contains {
            node: a.handle(0)?,
            other: a.handle(1)?,
        })
    }),
    ("data", |a| Ok(Call::Data(a.handle(0)?))),
    ("setData", |a| Ok(Call::SetData(a.handle(0)?, a.string(1)?))),
    ("textContent", |a| Ok(Call::TextContent(a.handle(0)?))),
    ("setTextContent", |a| {
        Ok(Call::SetTextContent(a.handle(0)?, a.string(1)?))
    }),
    ("attribute", |a| {
        Ok(Call::Attribute(a.handle(0)?, a.string(1)?))
    }),
    ("setAttribute", |a| {
        Ok(Call::SetAttribute(a.handle(0)?, a.string(1)?, a.string(2)?))
    }),
    ("removeAttribute", |a| {
        Ok(Call::RemoveAttribute(a.handle(0)?, a.string(1)?))
    }),
    ("attributeNames", |a| Ok(Call::AttributeNames(a.handle(0)?))),
    ("createElement", |a| {
        Ok(Call::CreateElement(a.string(0)?, a.maybe_handle(1)?))
    }),
    ("createElementNS", |a| {
        let ns = a.string(0)?;
        Ok(Call::CreateElementNs(
            (!ns.is_empty()).then_some(ns),
            a.string(1)?,
            a.maybe_handle(2)?,
        ))
    }),
    ("byTagNS", |a| {
        let ns = a.string(1)?;
        Ok(Call::ElementsByTagNameNs(
            a.handle(0)?,
            (!ns.is_empty()).then_some(ns),
            a.string(2)?,
        ))
    }),
    ("createText", |a| {
        Ok(Call::CreateText(a.string(0)?, a.maybe_handle(1)?))
    }),
    ("createComment", |a| {
        Ok(Call::CreateComment(a.string(0)?, a.maybe_handle(1)?))
    }),
    ("createCDATASection", |a| {
        Ok(Call::CreateCdata(a.string(0)?, a.maybe_handle(1)?))
    }),
    ("createProcessingInstruction", |a| {
        Ok(Call::CreateProcessingInstruction(
            a.string(0)?,
            a.string(1)?,
            a.maybe_handle(2)?,
        ))
    }),
    ("createFragment", |a| {
        Ok(Call::CreateFragment(a.maybe_handle(0)?))
    }),
    ("createDoctype", |a| {
        Ok(Call::CreateDoctype(
            a.string(0)?,
            a.string(1)?,
            a.string(2)?,
            a.maybe_handle(3)?,
        ))
    }),
    ("doctypeIds", |a| Ok(Call::DoctypeIds(a.handle(0)?))),
    ("templateContent", |a| {
        Ok(Call::TemplateContent(a.handle(0)?))
    }),
    ("attachShadow", |a| {
        Ok(Call::AttachShadow {
            host: a.handle(0)?,
            mode: a.string(1)?,
            delegates_focus: a.bool(2),
            slot_assignment: a.string(3)?,
            clonable: a.bool(4),
            serializable: a.bool(5),
            reference_target: a.maybe_string(6)?,
        })
    }),
    ("setReferenceTarget", |a| {
        Ok(Call::SetReferenceTarget(a.handle(0)?, a.maybe_string(1)?))
    }),
    ("shadowRoot", |a| Ok(Call::ShadowRoot(a.handle(0)?))),
    ("shadowInfo", |a| Ok(Call::ShadowInfo(a.handle(0)?))),
    ("shadowHost", |a| Ok(Call::ShadowHost(a.handle(0)?))),
    ("rootNode", |a| Ok(Call::RootNode(a.handle(0)?, a.bool(1)))),
    ("assignedSlot", |a| Ok(Call::AssignedSlot(a.handle(0)?))),
    ("assignedNodes", |a| {
        Ok(Call::AssignedNodes(a.handle(0)?, a.bool(1)))
    }),
    ("assignSlot", |a| {
        Ok(Call::AssignSlot(a.handle(0)?, a.handles(1)?))
    }),
    ("takeSlotChanges", |_| Ok(Call::TakeSlotChanges)),
    ("takeDetailsToggles", |_| Ok(Call::TakeDetailsToggles)),
    ("eventPath", |a| {
        Ok(Call::EventPath {
            target: a.handle(0)?,
            related: a.maybe_handle(1)?,
            composed: a.bool(2),
        })
    }),
    ("retarget", |a| {
        Ok(Call::Retarget(a.handle(0)?, a.handle(1)?))
    }),
    ("focusDelegate", |a| Ok(Call::FocusDelegate(a.handle(0)?))),
    ("getHTML", |a| {
        Ok(Call::GetHtml {
            node: a.handle(0)?,
            serializable: a.bool(1),
            roots: a.handles(2)?,
        })
    }),
    ("doctype", |a| Ok(Call::Doctype(a.maybe_handle(0)?))),
    ("ownerDocument", |a| Ok(Call::OwnerDocument(a.handle(0)?))),
    ("createDocument", |a| {
        Ok(Call::CreateDocument {
            kind: a.string(0)?,
            content_type: a.string(1)?,
        })
    }),
    ("parseDocument", |a| {
        Ok(Call::ParseDocument {
            markup: a.string(0)?,
            mime: a.string(1)?,
            declarative: a.bool(2),
        })
    }),
    ("parseResponse", |a| {
        Ok(Call::ParseResponse {
            body: a.bytes(0)?.unwrap_or_default(),
            html: a.bool(1),
            content_type: a.string(2)?,
            charset: a.maybe_string(3)?,
            url: a.string(4)?,
        })
    }),
    ("serializeXml", |a| Ok(Call::SerializeXml(a.handle(0)?))),
    ("serializeDocument", |a| {
        Ok(Call::SerializeDocument(a.handle(0)?))
    }),
    ("adopt", |a| {
        Ok(Call::Adopt {
            node: a.handle(0)?,
            document: a.handle(1)?,
        })
    }),
    ("inHtmlDocument", |a| Ok(Call::InHtmlDocument(a.handle(0)?))),
    ("attributeNS", |a| {
        Ok(Call::AttributeNs(
            a.handle(0)?,
            a.maybe_string(1)?,
            a.string(2)?,
        ))
    }),
    ("setAttributeNS", |a| {
        Ok(Call::SetAttributeNs(
            a.handle(0)?,
            a.maybe_string(1)?,
            a.string(2)?,
            a.string(3)?,
        ))
    }),
    ("removeAttributeNS", |a| {
        Ok(Call::RemoveAttributeNs(
            a.handle(0)?,
            a.maybe_string(1)?,
            a.string(2)?,
        ))
    }),
    ("attributeNamespaces", |a| {
        Ok(Call::AttributeNamespaces(a.handle(0)?))
    }),
    ("documentTitle", |a| {
        Ok(Call::DocumentTitle(a.maybe_handle(0)?))
    }),
    ("setDocumentTitle", |a| {
        Ok(Call::SetDocumentTitle(a.handle(0)?, a.string(1)?))
    }),
    ("moveBefore", |a| {
        Ok(Call::MoveBefore {
            parent: a.handle(0)?,
            node: a.handle(1)?,
            before: a.maybe_handle(2)?,
        })
    }),
    ("documentOpen", |_| Ok(Call::DocumentOpen)),
    ("geometry", |a| {
        Ok(Call::Geometry {
            node: a.handle(0)?,
            scrolled: a.bool(1),
        })
    }),
    ("offsetParent", |a| Ok(Call::OffsetParent(a.handle(0)?))),
    ("scrollOffset", |a| {
        Ok(Call::ScrollOffset(a.maybe_handle(0)?))
    }),
    ("scrollTo", |a| {
        Ok(Call::ScrollTo(
            a.maybe_handle(0)?,
            a.number(1),
            a.number(2),
            a.bool(3),
            a.bool(4),
        ))
    }),
    ("scrollIntoView", |a| {
        Ok(Call::ScrollIntoView(
            a.handle(0)?,
            a.string(1)?,
            a.string(2)?,
            a.string(3)?,
        ))
    }),
    ("elementsFromPoint", |a| {
        Ok(Call::ElementsFromPoint {
            x: a.number(0),
            y: a.number(1),
            all: a.bool(2),
        })
    }),
    ("caretFromPoint", |a| {
        Ok(Call::CaretFromPoint {
            x: a.number(0),
            y: a.number(1),
        })
    }),
    ("controlCaret", |a| {
        Ok(Call::ControlCaret(a.handle(0)?, a.integer(1) as u32))
    }),
    ("controlRects", |a| {
        Ok(Call::ControlRects(
            a.handle(0)?,
            a.integer(1) as u32,
            a.integer(2) as u32,
        ))
    }),
    ("checkVisibility", |a| {
        Ok(Call::CheckVisibility(a.handle(0)?, a.integer(1) as u32))
    }),
    ("setHighlights", |a| {
        Ok(Call::SetHighlights {
            names: a.strings(0)?,
            numbers: a.numbers(1)?,
        })
    }),
    ("selectionChanged", |a| {
        Ok(Call::SelectionChanged(a.number(0)))
    }),
    ("innerText", |a| Ok(Call::InnerText(a.handle(0)?))),
    ("selectedText", |a| {
        Ok(Call::SelectedText(
            a.handle(0)?,
            a.integer(1) as u32,
            a.handle(2)?,
            a.integer(3) as u32,
        ))
    }),
    ("rangeRects", |a| {
        Ok(Call::RangeRects(
            a.handle(0)?,
            a.integer(1) as u32,
            a.handle(2)?,
            a.integer(3) as u32,
        ))
    }),
    ("cssom", |a| {
        Ok(Call::Cssom {
            op: a.string(0)?,
            owner: a.maybe_handle(1)?,
            path: a.numbers(2)?,
            text: a.string(3)?,
            index: a.number(4),
        })
    }),
    ("documentClose", |_| Ok(Call::DocumentClose)),
    ("comparePosition", |a| {
        Ok(Call::ComparePosition(a.handle(0)?, a.handle(1)?))
    }),
    ("isEqualNode", |a| {
        Ok(Call::IsEqualNode(a.handle(0)?, a.handle(1)?))
    }),
    ("normalize", |a| Ok(Call::Normalize(a.handle(0)?))),
    ("replaceData", |a| {
        Ok(Call::ReplaceData(
            a.handle(0)?,
            a.integer(1) as u32,
            a.integer(2) as u32,
            a.string(3)?,
        ))
    }),
    ("splitText", |a| {
        Ok(Call::SplitText(a.handle(0)?, a.integer(1) as u32))
    }),
    ("nodeLength", |a| Ok(Call::NodeLength(a.handle(0)?))),
    ("indexOf", |a| Ok(Call::IndexOf(a.handle(0)?))),
    ("createRange", |a| Ok(Call::CreateRange(a.handle(0)?))),
    ("dropRange", |a| Ok(Call::DropRange(a.integer(0) as u32))),
    ("rangeOf", |a| Ok(Call::RangeOf(a.integer(0) as u32))),
    ("setRange", |a| {
        Ok(Call::SetRange(
            a.integer(0) as u32,
            a.handle(1)?,
            a.integer(2) as u32,
            a.handle(3)?,
            a.integer(4) as u32,
        ))
    }),
    ("compareBoundaries", |a| {
        Ok(Call::CompareBoundaries(
            a.handle(0)?,
            a.integer(1) as u32,
            a.handle(2)?,
            a.integer(3) as u32,
        ))
    }),
    ("createIterator", |a| Ok(Call::CreateIterator(a.handle(0)?))),
    ("dropIterator", |a| {
        Ok(Call::DropIterator(a.integer(0) as u32))
    }),
    ("iteratorOf", |a| Ok(Call::IteratorOf(a.integer(0) as u32))),
    ("setIterator", |a| {
        Ok(Call::SetIterator(
            a.integer(0) as u32,
            a.handle(1)?,
            a.bool(2),
        ))
    }),
    ("insert", |a| {
        Ok(Call::Insert {
            parent: a.handle(0)?,
            node: a.handle(1)?,
            before: a.maybe_handle(2)?,
        })
    }),
    ("remove", |a| {
        Ok(Call::Remove {
            parent: a.handle(0)?,
            node: a.handle(1)?,
        })
    }),
    ("replace", |a| {
        Ok(Call::Replace {
            parent: a.handle(0)?,
            node: a.handle(1)?,
            child: a.handle(2)?,
        })
    }),
    ("replaceAll", |a| {
        Ok(Call::ReplaceAll {
            parent: a.handle(0)?,
            node: a.maybe_handle(1)?,
        })
    }),
    ("clone", |a| {
        Ok(Call::Clone {
            node: a.handle(0)?,
            deep: a.bool(1),
            into: match a.value(2).is_null() || a.value(2).is_undefined() {
                true => None,
                false => Some(a.handle(2)?),
            },
            fallback: match a.value(3).is_null() || a.value(3).is_undefined() {
                true => None,
                false => Some(a.integer(3) as u32),
            },
        })
    }),
    ("elementReference", |a| {
        Ok(Call::ElementReference {
            op: a.string(0)?,
            element: a.handle(1)?,
            attribute: a.string(2)?,
            elements: if a.value(3).is_undefined() {
                Vec::new()
            } else {
                a.handles(3)?
            },
        })
    }),
    ("topLayer", |a| {
        Ok(Call::TopLayer {
            op: a.string(0)?,
            nodes: [
                a.maybe_handle(1)?,
                a.maybe_handle(2)?,
                a.maybe_handle(3)?,
                a.maybe_handle(4)?,
            ],
            word: a.maybe_string(5)?.unwrap_or_default(),
        })
    }),
    ("elementById", |a| {
        Ok(Call::ElementById(a.handle(0)?, a.string(1)?))
    }),
    ("query", |a| {
        Ok(Call::Query {
            root: a.handle(0)?,
            selectors: a.string(1)?,
            all: a.bool(2),
        })
    }),
    ("matches", |a| Ok(Call::Matches(a.handle(0)?, a.string(1)?))),
    ("closest", |a| Ok(Call::Closest(a.handle(0)?, a.string(1)?))),
    ("byTag", |a| {
        Ok(Call::ElementsByTagName(a.handle(0)?, a.string(1)?))
    }),
    ("byClass", |a| {
        Ok(Call::ElementsByClassName(a.handle(0)?, a.string(1)?))
    }),
    ("innerHTML", |a| Ok(Call::InnerHtml(a.handle(0)?))),
    ("outerHTML", |a| Ok(Call::OuterHtml(a.handle(0)?))),
    ("setInnerHTML", |a| {
        Ok(Call::SetInnerHtml(a.handle(0)?, a.string(1)?))
    }),
    ("setOuterHTML", |a| {
        Ok(Call::SetOuterHtml(a.handle(0)?, a.string(1)?))
    }),
    ("contextualFragment", |a| {
        Ok(Call::ContextualFragment(a.handle(0)?, a.string(1)?))
    }),
    ("parseHtmlFragment", |a| {
        Ok(Call::ParseHtmlFragment(a.handle(0)?, a.string(1)?))
    }),
    ("insertAdjacentHTML", |a| {
        Ok(Call::InsertAdjacentHtml {
            node: a.handle(0)?,
            position: a.string(1)?,
            markup: a.string(2)?,
        })
    }),
    ("write", |a| Ok(Call::Write(a.string(0)?))),
    ("currentScript", |_| Ok(Call::CurrentScript)),
    ("readyState", |_| Ok(Call::ReadyState)),
    ("childText", |a| Ok(Call::ChildText(a.handle(0)?))),
    ("forceAsync", |a| Ok(Call::ForceAsync(a.handle(0)?))),
    ("setForceAsync", |a| {
        Ok(Call::SetForceAsync(a.handle(0)?, a.bool(1)))
    }),
    ("parseDeclarations", |a| {
        Ok(Call::ParseDeclarations(a.string(0)?))
    }),
    ("parsePageDescriptors", |a| {
        Ok(Call::ParsePageDescriptors(a.string(0)?))
    }),
    ("cssCanonical", |a| Ok(Call::CssCanonical(a.string(0)?))),
    ("cssValid", |a| {
        Ok(Call::CssValid(a.string(0)?, a.string(1)?))
    }),
    ("cssShorthand", |a| {
        Ok(Call::CssShorthand(a.string(0)?, a.strings(1)?))
    }),
    ("cssLonghands", |a| Ok(Call::CssLonghands(a.string(0)?))),
    ("cssBlockText", |a| Ok(Call::CssBlockText(a.strings(0)?))),
    ("resolveUrl", |a| Ok(Call::ResolveUrl(a.string(0)?))),
    ("resolveUrlUtf8", |a| Ok(Call::ResolveUrlUtf8(a.string(0)?))),
    ("resolveUrlFromDocument", |a| {
        Ok(Call::ResolveUrlFromDocument(a.string(0)?))
    }),
    ("documentUrl", |_| Ok(Call::DocumentUrl)),
    ("location", |_| Ok(Call::Location)),
    ("origin", |_| Ok(Call::Origin)),
    ("secureContext", |_| Ok(Call::SecureContext)),
    ("fetch", |a| {
        Ok(Call::Fetch(Box::new(crate::dom::FetchCall {
            id: a.integer(0) as u32,
            method: a.string(1)?,
            url: a.string(2)?,
            headers: a.strings(3)?,
            body: a.bytes(4)?,
            mode: a.string(5)?,
            credentials: a.string(6)?,
            redirect: a.string(7)?,
            preflight: a.bool(8),
            cache: a.string(9)?,
            referrer: a.string(10)?,
            referrer_policy: a.string(11)?,
            target_address_space: a.string(12)?,
            // Absent from an XHR's call and a script's fetch(): none.
            // (A string's error, dropped, would leave its exception for
            // whatever ran next to throw.)
            integrity: a.maybe_string(13)?.unwrap_or_default(),
            destination: a.maybe_string(14)?.unwrap_or_default(),
        })))
    }),
    ("fetchNow", |a| {
        Ok(Call::FetchNow(Box::new(crate::dom::FetchCall {
            id: 0,
            method: a.string(0)?,
            url: a.string(1)?,
            headers: a.strings(2)?,
            body: a.bytes(3)?,
            mode: a.string(4)?,
            credentials: a.string(5)?,
            redirect: a.string(6)?,
            preflight: a.bool(7),
            cache: "default".to_owned(),
            referrer: "about:client".to_owned(),
            referrer_policy: String::new(),
            target_address_space: String::new(),
            integrity: String::new(),
            destination: String::new(),
        })))
    }),
    ("decode", |a| {
        Ok(Call::Decode(a.bytes(0)?.unwrap_or_default(), a.string(1)?))
    }),
    ("abortFetch", |a| Ok(Call::AbortFetch(a.integer(0) as u32))),
    ("textDecoderName", |a| {
        Ok(Call::TextDecoderName(a.string(0)?))
    }),
    ("textDecode", |a| {
        Ok(Call::TextDecode {
            id: a.integer(0) as u32,
            encoding: a.string(1)?,
            bytes: a.bytes(2)?.unwrap_or_default(),
            fatal: a.bool(3),
            stream: a.bool(4),
        })
    }),
    ("mimeCharset", |a| Ok(Call::MimeCharset(a.string(0)?))),
    ("mutationObserve", |a| {
        let filter = match a.value(3).is_array() {
            true => Some(a.strings(3)?),
            false => None,
        };
        Ok(Call::MutationObserve {
            observer: a.integer(0) as u32,
            node: a.handle(1)?,
            flags: a.integer(2) as u32,
            filter,
        })
    }),
    ("mutationDisconnect", |a| {
        Ok(Call::MutationDisconnect(a.integer(0) as u32))
    }),
    ("mutationTake", |a| {
        Ok(Call::MutationTake(a.integer(0) as u32))
    }),
    ("mutationScope", |a| Ok(Call::MutationScope(a.bool(0)))),
    ("mutationNotify", |_| Ok(Call::MutationNotify)),
    ("namedItems", |a| Ok(Call::NamedItems(a.string(0)?))),
    ("baseUrl", |_| Ok(Call::BaseUrl)),
    ("broadcastId", |_| Ok(Call::BroadcastId)),
    ("broadcastPost", |a| {
        Ok(Call::BroadcastPost {
            name: a.string(0)?,
            data: a.string(1)?,
            sender: a.number(2) as u64,
        })
    }),
    ("resizeObserve", |a| {
        Ok(Call::ResizeObserve {
            observer: a.integer(0) as u32,
            node: a.handle(1)?,
            observed: a.integer(2) as u32,
        })
    }),
    ("resizeUnobserve", |a| {
        Ok(Call::ResizeUnobserve {
            observer: a.integer(0) as u32,
            node: a.maybe_handle(1)?,
        })
    }),
    ("intersectionObserve", |a| {
        Ok(Call::IntersectionObserve {
            observer: a.integer(0) as u32,
            node: a.handle(1)?,
            root: a.maybe_handle(2)?,
            margin: a.numbers(3)?,
            thresholds: a.numbers(4)?,
        })
    }),
    ("intersectionUnobserve", |a| {
        Ok(Call::IntersectionUnobserve {
            observer: a.integer(0) as u32,
            node: a.maybe_handle(1)?,
        })
    }),
    ("matchMedia", |a| Ok(Call::MatchMedia(a.string(0)?))),
    ("mediaMatches", |a| {
        Ok(Call::MediaMatches(a.integer(0) as u32))
    }),
    ("mediaForget", |a| {
        Ok(Call::MediaForget(a.integer(0) as u32))
    }),
    ("idleDeadline", |_| Ok(Call::IdleDeadline)),
    ("cssSupports", |a| {
        // A value only when one is given, as a string.
        let value = match a.value(1).is_string() {
            true => Some(a.string(1)?),
            false => None,
        };
        Ok(Call::CssSupports(a.string(0)?, value))
    }),
    ("blobUrlCreate", |a| {
        Ok(Call::BlobUrlCreate(
            a.bytes(0)?.unwrap_or_default(),
            a.string(1)?,
        ))
    }),
    ("blobUrlRevoke", |a| Ok(Call::BlobUrlRevoke(a.string(0)?))),
    ("urlParse", |a| {
        // A base only when one is given, as a string.
        let base = match a.value(1).is_string() {
            true => Some(a.string(1)?),
            false => None,
        };
        Ok(Call::UrlParse(a.string(0)?, base))
    }),
    ("urlSet", |a| {
        Ok(Call::UrlSet {
            href: a.string(0)?,
            part: a.string(1)?,
            value: a.string(2)?,
        })
    }),
    ("urlHasCredentials", |a| {
        Ok(Call::UrlHasCredentials(a.string(0)?))
    }),
    ("sameOriginUrl", |a| Ok(Call::SameOriginUrl(a.string(0)?))),
    ("targetOrigin", |a| Ok(Call::TargetOrigin(a.string(0)?))),
    ("frameSelf", |_| Ok(Call::FrameSelf)),
    ("frameParent", |a| {
        Ok(Call::FrameParent(a.integer(0) as u32))
    }),
    ("frameTop", |a| Ok(Call::FrameTop(a.integer(0) as u32))),
    ("frameLength", |a| {
        Ok(Call::FrameLength(a.integer(0) as u32))
    }),
    ("frameChild", |a| {
        Ok(Call::FrameChild(a.integer(0) as u32, a.integer(1) as u32))
    }),
    ("frameNamed", |a| {
        Ok(Call::FrameNamed(a.integer(0) as u32, a.string(1)?))
    }),
    ("frameClosed", |a| {
        Ok(Call::FrameClosed(a.integer(0) as u32))
    }),
    ("frameOf", |a| Ok(Call::FrameOf(a.handle(0)?))),
    ("frameElement", |a| {
        Ok(Call::FrameElement(a.integer(0) as u32))
    }),
    ("frameSweep", |a| {
        Ok(Call::FrameSweep(a.integer(0) as u32, a.integer(1) as u32))
    }),
    ("framePost", |a| {
        Ok(Call::FramePost {
            frame: a.integer(0) as u32,
            target_origin: a.string(1)?,
            data: a.string(2)?,
        })
    }),
    ("frameNavigate", |a| {
        Ok(Call::FrameNavigate {
            frame: a.integer(0) as u32,
            url: a.string(1)?,
            replace: a.bool(2),
        })
    }),
    ("windowName", |_| Ok(Call::WindowName)),
    ("setWindowName", |a| Ok(Call::SetWindowName(a.string(0)?))),
    ("workerStart", |a| {
        Ok(Call::WorkerStart {
            url: a.string(0)?,
            name: a.string(1)?,
            module: a.bool(2),
            credentials: a.string(3)?,
        })
    }),
    ("workerPost", |a| {
        Ok(Call::WorkerPost {
            worker: a.integer(0) as u32,
            data: a.string(1)?,
        })
    }),
    ("workerTerminate", |a| {
        Ok(Call::WorkerTerminate(a.integer(0) as u32))
    }),
    ("postToOwner", |a| Ok(Call::PostToOwner(a.string(0)?))),
    ("closeWorker", |_| Ok(Call::CloseWorker)),
    ("portChannel", |_| Ok(Call::PortChannel)),
    ("portPost", |a| {
        Ok(Call::PortPost {
            port: a.integer(0) as u32,
            data: a.string(1)?,
        })
    }),
    ("portStart", |a| Ok(Call::PortStart(a.integer(0) as u32))),
    ("portClose", |a| Ok(Call::PortClose(a.integer(0) as u32))),
    ("portAway", |a| Ok(Call::PortAway(a.integer(0) as u32))),
    ("portAdopt", |a| Ok(Call::PortAdopt(a.integer(0) as u32))),
    ("importScript", |a| Ok(Call::ImportScript(a.string(0)?))),
    ("postMessage", |a| {
        Ok(Call::PostMessage {
            target_origin: a.string(0)?,
            data: a.string(1)?,
        })
    }),
    ("formEntries", |a| {
        Ok(Call::FormEntries {
            form: a.handle(0)?,
            submitter: a.maybe_handle(1)?,
        })
    }),
    ("platformNewline", |_| Ok(Call::PlatformNewline)),
    ("nodeAcross", |a| Ok(Call::NodeAcross(a.string(0)?))),
    ("cookie", |_| Ok(Call::Cookie)),
    ("setCookie", |a| Ok(Call::SetCookie(a.string(0)?))),
    ("documentDomain", |_| Ok(Call::DocumentDomain)),
    ("setDocumentDomain", |a| {
        Ok(Call::SetDocumentDomain(a.string(0)?))
    }),
    ("storageOpen", |a| Ok(Call::StorageOpen(a.bool(0)))),
    ("storageLength", |a| Ok(Call::StorageLength(a.bool(0)))),
    ("storageKey", |a| {
        Ok(Call::StorageKey(a.bool(0), a.integer(1) as u32))
    }),
    ("storageKeys", |a| Ok(Call::StorageKeys(a.bool(0)))),
    ("storageGet", |a| {
        Ok(Call::StorageGet(a.bool(0), a.string(1)?))
    }),
    ("storageSet", |a| {
        Ok(Call::StorageSet(a.bool(0), a.string(1)?, a.string(2)?))
    }),
    ("storageRemove", |a| {
        Ok(Call::StorageRemove(a.bool(0), a.string(1)?))
    }),
    ("storageClear", |a| Ok(Call::StorageClear(a.bool(0)))),
    ("devtoolsSend", |a| Ok(Call::DevToolsSend(a.string(0)?))),
    ("devtoolsAnswer", |a| Ok(Call::DevToolsAnswer(a.string(0)?))),
    ("idb", |a| Ok(Call::Idb(a.string(0)?))),
    ("serviceWorker", |a| Ok(Call::ServiceWorker(a.string(0)?))),
    ("serviceWorkerRespond", |a| {
        Ok(Call::ServiceWorkerRespond(
            a.string(0)?,
            a.bytes(1)?.unwrap_or_default(),
        ))
    }),
    ("caches", |a| {
        Ok(Call::Caches(a.string(0)?, a.bytes(1)?.unwrap_or_default()))
    }),
    ("idbWake", |_| Ok(Call::IdbWake)),
    ("media", |a| Ok(Call::Media(a.string(0)?))),
    ("animation", |a| Ok(Call::Animation(a.string(0)?))),
    ("audio", |a| {
        Ok(Call::Audio(a.string(0)?, a.bytes(1)?.unwrap_or_default()))
    }),
    // A WebSocket's calls (G74): its number first but for `socketOpen`.
    ("socketOpen", |a| {
        Ok(socket(crate::dom::SocketCall::Open {
            url: a.string(0)?,
            protocols: a.strings(1)?,
        }))
    }),
    ("socketSend", |a| {
        let binary = a.bool(1);
        let data = match binary {
            true => a.bytes(2)?.unwrap_or_default(),
            false => a.string(2)?.into_bytes(),
        };
        Ok(socket(crate::dom::SocketCall::Send {
            id: a.integer(0) as u32,
            binary,
            data,
        }))
    }),
    ("socketClose", |a| {
        Ok(socket(crate::dom::SocketCall::Close {
            id: a.integer(0) as u32,
            code: a.bool(1).then(|| a.number(2)),
            reason: a.maybe_string(3)?,
        }))
    }),
    ("socketGet", |a| {
        Ok(socket(crate::dom::SocketCall::Get {
            id: a.integer(0) as u32,
            name: a.string(1)?,
        }))
    }),
    ("socketSetBinaryType", |a| {
        Ok(socket(crate::dom::SocketCall::SetBinaryType {
            id: a.integer(0) as u32,
            value: a.string(1)?,
        }))
    }),
    // An EventSource's calls (G74): its number first but for
    // `sourceOpen`.
    ("sourceOpen", |a| {
        Ok(source(crate::dom::SourceCall::Open {
            url: a.string(0)?,
            with_credentials: a.bool(1),
        }))
    }),
    ("sourceClose", |a| {
        Ok(source(crate::dom::SourceCall::Close {
            id: a.integer(0) as u32,
        }))
    }),
    // Web Crypto's calls (G255).
    ("cryptoMembers", |a| {
        Ok(Call::Crypto(Box::new(crate::dom::CryptoCall::Members {
            op: a.string(0)?,
            name: a.string(1)?,
        })))
    }),
    ("cryptoSerialize", |a| {
        Ok(Call::Crypto(Box::new(crate::dom::CryptoCall::Serialize {
            id: a.integer(0) as u32,
        })))
    }),
    ("cryptoDeserialize", |a| {
        Ok(Call::Crypto(Box::new(
            crate::dom::CryptoCall::Deserialize {
                record: a.bytes(0)?.unwrap_or_default(),
            },
        )))
    }),
    ("cryptoSupports", |a| {
        let mut buffers = Vec::new();
        // Up to four buffers follow; the first missing ends them.
        for i in 1..5 {
            if a.value(i).is_undefined() {
                break;
            }
            match a.bytes(i)? {
                Some(bytes) => buffers.push(bytes),
                None => break,
            }
        }
        Ok(Call::Crypto(Box::new(crate::dom::CryptoCall::Supports {
            json: a.string(0)?,
            buffers,
        })))
    }),
    ("cryptoCall", |a| {
        let mut buffers = Vec::new();
        // Up to four buffers follow; the first missing ends them.
        for i in 2..6 {
            if a.value(i).is_undefined() {
                break;
            }
            match a.bytes(i)? {
                Some(bytes) => buffers.push(bytes),
                None => break,
            }
        }
        Ok(Call::Crypto(Box::new(crate::dom::CryptoCall::Run {
            id: a.integer(0) as u32,
            json: a.string(1)?,
            buffers,
        })))
    }),
    ("sourceSettle", |a| {
        Ok(source(crate::dom::SourceCall::Settle {
            id: a.integer(0) as u32,
            state: a.integer(1) as u8,
        }))
    }),
    ("sourceReconnect", |a| {
        Ok(source(crate::dom::SourceCall::Reconnect {
            id: a.integer(0) as u32,
        }))
    }),
    ("sourceGet", |a| {
        Ok(source(crate::dom::SourceCall::Get {
            id: a.integer(0) as u32,
            name: a.string(1)?,
        }))
    }),
    ("gpu", |a| {
        Ok(Call::Gpu(a.string(0)?, a.bytes(1)?.unwrap_or_default()))
    }),
    // WebGL's calls: the operation, then numbers and strings; the data
    // variant's bytes, a binary string, second.
    ("webgl", |a| match a.canvas(None)? {
        Call::Canvas(call) => Ok(Call::WebGl(call)),
        other => Ok(other),
    }),
    ("webglData", |a| {
        let bytes = a.bytes(1)?.unwrap_or_default();
        match a.canvas(Some(bytes))? {
            Call::Canvas(call) => Ok(Call::WebGl(call)),
            other => Ok(other),
        }
    }),
    ("storageUsage", |_| Ok(Call::StorageUsage)),
    ("navigate", |a| {
        Ok(Call::Navigate {
            url: a.string(0)?,
            replace: a.bool(1),
        })
    }),
    ("reload", |_| Ok(Call::Reload)),
    ("historyLength", |_| Ok(Call::HistoryLength)),
    ("historyState", |_| Ok(Call::HistoryState)),
    ("historyScroll", |a| {
        let set = a.value(0);
        Ok(Call::HistoryScroll(
            (!set.is_undefined()).then(|| set.as_bool().unwrap_or(false)),
        ))
    }),
    ("historyPush", |a| {
        Ok(Call::HistoryPush {
            state: a.string(0)?,
            url: a.maybe_string(1)?,
            replace: a.bool(2),
        })
    }),
    ("historyGo", |a| Ok(Call::HistoryGo(a.integer(0) as i32))),
    ("openWindow", |a| {
        Ok(Call::OpenWindow {
            url: a.string(0)?,
            target: a.string(1)?,
        })
    }),
    ("closeWindow", |_| Ok(Call::CloseWindow)),
    ("navigator", |_| Ok(Call::NavigatorInfo)),
    ("userAgentData", |_| Ok(Call::UserAgentData)),
    ("connection", |_| Ok(Call::Connection)),
    ("userActivation", |_| Ok(Call::UserActivation)),
    ("deviceMemory", |_| Ok(Call::DeviceMemory)),
    ("viewport", |_| Ok(Call::Viewport)),
    ("documentInfo", |a| {
        Ok(Call::DocumentInfo(a.maybe_handle(0)?))
    }),
    ("computedValue", |a| {
        Ok(Call::ComputedValue {
            node: a.handle(0)?,
            pseudo: a.string(1)?,
            property: a.string(2)?,
        })
    }),
    ("computedProperties", |_| Ok(Call::ComputedProperties)),
    ("svgQuery", |a| {
        Ok(Call::SvgQuery {
            node: a.handle(0)?,
            query: a.string(1)?,
            args: vec![a.number(2), a.number(3)],
        })
    }),
    ("released", |a| Ok(Call::Released(a.handle(0)?))),
    ("setTimer", |a| {
        Ok(Call::SetTimer {
            id: a.integer(0) as u32,
            delay: a.integer(1) as i32,
        })
    }),
    ("clearTimer", |a| Ok(Call::ClearTimer(a.integer(0) as u32))),
    ("now", |_| Ok(Call::Now)),
    ("timeOrigin", |_| Ok(Call::TimeOrigin)),
    ("navigationTiming", |_| Ok(Call::NavigationTiming)),
    ("randomBytes", |a| {
        Ok(Call::RandomBytes(a.integer(0).clamp(0.0, 65_536.0) as u32))
    }),
    ("ancestors", |a| Ok(Call::Ancestors(a.handle(0)?))),
    ("activator", |a| Ok(Call::Activator(a.handle(0)?))),
    ("activate", |a| Ok(Call::Activate(a.handle(0)?))),
    ("disabled", |a| Ok(Call::Disabled(a.handle(0)?))),
    ("formOwner", |a| Ok(Call::FormOwner(a.handle(0)?))),
    ("wantFrame", |_| Ok(Call::WantFrame)),
    ("focusable", |a| Ok(Call::Focusable(a.handle(0)?))),
    ("tabbable", |a| Ok(Call::Tabbable(a.handle(0)?))),
    ("focused", |_| Ok(Call::Focused)),
    ("setFocus", |a| {
        Ok(Call::SetFocus {
            node: a.maybe_handle(0)?,
            prevent_scroll: a.bool(1),
            visible: match a.integer(2) as i32 {
                1 => Some(true),
                2 => Some(false),
                _ => None,
            },
        })
    }),
    ("blurToward", |a| Ok(Call::BlurToward(a.handle(0)?))),
    ("hasFocus", |_| Ok(Call::HasFocus)),
    ("controlValue", |a| Ok(Call::ControlValue(a.handle(0)?))),
    ("valueMode", |a| Ok(Call::ValueMode(a.handle(0)?))),
    ("setControlValue", |a| {
        Ok(Call::SetControlValue {
            node: a.handle(0)?,
            value: a.string(1)?,
        })
    }),
    ("inputType", |a| Ok(Call::InputType(a.handle(0)?))),
    ("checkedness", |a| Ok(Call::Checkedness(a.handle(0)?))),
    ("setCheckedness", |a| {
        Ok(Call::SetCheckedness {
            node: a.handle(0)?,
            checked: a.bool(1),
        })
    }),
    ("indeterminate", |a| Ok(Call::Indeterminate(a.handle(0)?))),
    ("setIndeterminate", |a| {
        Ok(Call::SetIndeterminate {
            node: a.handle(0)?,
            indeterminate: a.bool(1),
        })
    }),
    ("selectedness", |a| Ok(Call::Selectedness(a.handle(0)?))),
    ("setSelectedness", |a| {
        Ok(Call::SetSelectedness {
            node: a.handle(0)?,
            selected: a.bool(1),
        })
    }),
    ("options", |a| Ok(Call::Options(a.handle(0)?))),
    ("ownerSelect", |a| Ok(Call::OwnerSelect(a.handle(0)?))),
    ("selectedIndex", |a| Ok(Call::SelectedIndex(a.handle(0)?))),
    ("optionText", |a| Ok(Call::OptionText(a.handle(0)?))),
    ("textSelection", |a| Ok(Call::TextSelection(a.handle(0)?))),
    ("setTextSelection", |a| {
        let unit = |n: f64| n.clamp(0.0, f64::from(u32::MAX)) as u32;
        Ok(Call::SetTextSelection {
            node: a.handle(0)?,
            start: unit(a.integer(1)),
            end: unit(a.integer(2)),
            direction: a.integer(3).clamp(0.0, 2.0) as u8,
        })
    }),
    ("formControls", |a| Ok(Call::FormControls(a.handle(0)?))),
    ("labeledControl", |a| Ok(Call::LabeledControl(a.handle(0)?))),
    ("labels", |a| Ok(Call::Labels(a.handle(0)?))),
    ("commitEdit", |a| Ok(Call::CommitEdit(a.handle(0)?))),
    ("radioGroup", |a| Ok(Call::RadioGroup(a.handle(0)?))),
    ("submitForm", |a| {
        Ok(Call::SubmitForm {
            form: a.handle(0)?,
            submitter: a.maybe_handle(1)?,
        })
    }),
    ("resetForm", |a| Ok(Call::ResetForm(a.handle(0)?))),
    ("validity", |a| Ok(Call::Validity(a.handle(0)?))),
    ("willValidate", |a| Ok(Call::WillValidate(a.handle(0)?))),
    ("validationMessage", |a| {
        Ok(Call::ValidationMessage(a.handle(0)?))
    }),
    ("setCustomValidity", |a| {
        Ok(Call::SetCustomValidity {
            node: a.handle(0)?,
            message: a.string(1)?,
        })
    }),
    ("invalidControls", |a| {
        Ok(Call::InvalidControls(a.handle(0)?))
    }),
    ("markSubmitted", |a| Ok(Call::MarkSubmitted(a.handle(0)?))),
    ("setUserValidity", |a| {
        Ok(Call::SetUserValidity(a.handle(0)?))
    }),
    ("reportInvalid", |a| Ok(Call::ReportInvalid(a.handle(0)?))),
    ("hidden", |_| Ok(Call::Hidden)),
    ("fonts", |a| {
        Ok(Call::Fonts(a.string(0)?, a.bytes(1)?.unwrap_or_default()))
    }),
    ("canvas", |a| a.canvas(None)),
    // `putImageData`'s pixels, as base64 (`toBase64` makes it at the
    // speed of C; `rquickjs` lends no buffer's bytes safely).
    ("canvasData", |a| {
        let bytes = super::wasm::from_base64(&a.string(1)?)
            .ok_or_else(|| Exception::throw_type(a.ctx, "not base64"))?;
        a.canvas(Some(bytes))
    }),
    ("dialog", |a| {
        Ok(Call::Dialog {
            kind: a.string(0)?,
            message: a.string(1)?,
            default: a.string(2)?,
        })
    }),
    ("codeAllowed", |a| {
        let element = match a.integer(2) {
            n if n >= 0.0 => Some(a.handle(2)?),
            _ => None,
        };
        let at = |i: usize| a.integer(i).clamp(0.0, f64::from(u32::MAX)) as u32;
        Ok(Call::CodeAllowed {
            kind: a.string(0)?,
            source: a.string(1)?,
            element,
            position: (at(3), at(4)),
        })
    }),
    ("nonce", |a| Ok(Call::Nonce(a.handle(0)?))),
    // Custom elements (D70).
    ("ceDefine", |a| {
        Ok(custom(CustomCall::Define {
            registry: a.integer(0) as u32,
            name: a.string(1)?,
            local_name: a.string(2)?,
            observed: a.strings(3)?,
            callbacks: a.integer(4) as u8,
            form_associated: a.bool(5),
            disable_shadow: a.bool(6),
        }))
    }),
    ("ceCandidates", |a| {
        Ok(custom(CustomCall::Candidates(a.integer(0) as u32)))
    }),
    ("ceState", |a| Ok(custom(CustomCall::State(a.handle(0)?)))),
    ("ceSetState", |a| {
        Ok(custom(CustomCall::SetState {
            element: a.handle(0)?,
            state: a.integer(1) as u8,
            definition: a.integer(2) as u32,
        }))
    }),
    ("ceSetIs", |a| {
        Ok(custom(CustomCall::SetIs(a.handle(0)?, a.maybe_string(1)?)))
    }),
    ("ceReactions", |_| Ok(custom(CustomCall::TakeReactions))),
    ("ceRegistry", |a| {
        Ok(custom(CustomCall::Registry(a.handle(0)?)))
    }),
    ("ceSetRegistry", |a| {
        let registry = match a.value(1).is_null() {
            true => None,
            false => Some(a.integer(1) as u32),
        };
        Ok(custom(CustomCall::SetRegistry(a.handle(0)?, registry)))
    }),
    ("ceCustomState", |a| {
        Ok(custom(CustomCall::SetCustomState {
            element: a.handle(0)?,
            name: a.string(1)?,
            on: a.bool(2),
        }))
    }),
    ("parserElement", |a| {
        Ok(custom(CustomCall::ParserElement(a.handle(0)?)))
    }),
    ("ceIs", |a| Ok(custom(CustomCall::Is(a.handle(0)?)))),
    ("ceUpgradable", |a| {
        Ok(custom(CustomCall::Upgradable(
            a.handle(0)?,
            a.integer(1) as u32,
        )))
    }),
    ("ceKept", |a| Ok(custom(CustomCall::Kept(a.handles(0)?)))),
    ("ceSetPrefix", |a| {
        Ok(custom(CustomCall::SetPrefix(a.handle(0)?, a.string(1)?)))
    }),
    ("ceFormValue", |a| {
        Ok(custom(CustomCall::SetFormValue {
            element: a.handle(0)?,
            kind: a.integer(1) as u8,
            strings: a.strings(2)?,
            files: a.numbers(3)?.into_iter().map(|n| n != 0.0).collect(),
        }))
    }),
    ("ceInitialize", |a| {
        Ok(custom(CustomCall::Initialize {
            root: a.handle(0)?,
            registry: a.integer(1) as u32,
        }))
    }),
    ("ceFormValidity", |a| {
        Ok(custom(CustomCall::SetFormValidity {
            element: a.handle(0)?,
            flags: a.integer(1) as u32,
            message: a.string(2)?,
        }))
    }),
    ("cssomStyled", |a| Ok(Call::CssomStyled(a.handle(0)?))),
    ("styleAllowed", |a| Ok(Call::StyleAllowed(a.handle(0)?))),
    ("setNonce", |a| {
        Ok(Call::SetNonce(a.handle(0)?, a.string(1)?))
    }),
];

/// Runs the bootstrap with the natives, which nothing else then holds;
/// gives its entry points, the functions the realm's tasks call (M26),
/// which a nested script's error reaches through `entries`; the module
/// loader's `state` gives the active script.
pub(super) fn install<'js, H: ScriptingHost>(
    ctx: &Ctx<'js>,
    kind: &RealmKind,
    secure: bool,
    (host, budget): (&Slot<H>, &Budget),
    entries: &Entries,
    (state, realms, entry, reach): (
        &Rc<modules::State>,
        &super::Realms<H>,
        &super::Entry,
        &Rc<super::Reach<H>>,
    ),
    console: Function<'js>,
) -> rquickjs::Result<Object<'js>> {
    let natives = Object::new(ctx.clone())?;
    natives.set("consoleMessage", console)?;
    // Whether the realm is a secure context's (M39).
    natives.set("secure", secure)?;
    // A sweep build's diagnosis of a page's null (`dump-scripts`), when
    // its process is asked for it (`SILVER_TRACE_NULLS`).
    #[cfg(feature = "dump-scripts")]
    if std::env::var_os("SILVER_TRACE_NULLS").is_some() {
        natives.set("traceNulls", true)?;
    }
    // The kind of global the bootstrap makes (M31).
    match kind {
        RealmKind::Window => natives.set("realmKind", "window")?,
        RealmKind::DevTools => natives.set("realmKind", "devtools")?,
        RealmKind::ServiceWorker => natives.set("realmKind", "serviceworker")?,
        RealmKind::DedicatedWorker { name } => {
            natives.set("realmKind", "worker")?;
            natives.set("workerName", name.as_str())?;
        }
    }
    // The nodes let go of while the realm's document is not lent (G90).
    let released = super::links_of(realms, ctx).map(|links| links.released);
    // The bytes its bindings copy for its natives (G255 step 7a).
    let stash = super::links_of(realms, ctx).map(|links| links.stash);
    if let Some(stash) = &stash {
        super::bytes_in::install(ctx, &natives, stash)?;
    }
    for &(name, decode) in NATIVES {
        let (host, budget, entries) = (host.clone(), budget.clone(), entries.clone());
        let released = released.clone();
        let stash = stash.clone();
        let state = state.clone();
        let runs_scripts = RUN_SCRIPTS.contains(&name);
        let native = Function::new(
            ctx.clone(),
            move |ctx: Ctx<'js>, args: Rest<Value<'js>>| -> rquickjs::Result<Value<'js>> {
                if budget.exhausted.get() {
                    return Err(Exception::throw_internal(&ctx, "interrupted"));
                }
                let call = decode(&Args {
                    ctx: &ctx,
                    values: &args.0,
                    stash: stash.as_ref(),
                })?;
                // No document lent: a call that needs none is answered all
                // the same, and one of a realm dropped answers as a
                // detached window's does (G90).
                if host.try_borrow().is_ok_and(|slot| slot.is_none()) {
                    if let Some(answer) = H::pure(&call) {
                        return answer.map_or_else(
                            |error| Err(throw(&ctx, &error)),
                            |answer| value(&ctx, answer),
                        );
                    }
                    if super::realm_gone(&ctx) {
                        return gone(&ctx, name);
                    }
                }
                // An object of this realm's collected in a run of another
                // realm of its agent, whose finalizer runs there while
                // this document is not lent (G90): its node is released
                // to the host when it next is, as HTML runs a registry's
                // cleanup as a task of its own realm.
                if let (Call::Released(handle), Some(released)) = (&call, &released)
                    && host.try_borrow().is_ok_and(|slot| slot.is_none())
                {
                    released.borrow_mut().push(*handle);
                    return Ok(Value::new_undefined(ctx));
                }
                let (answer, work, mutated, reacted) = with_host(&ctx, &host, |host| {
                    let answer = host.dom(call);
                    let work = host.take_work();
                    (
                        answer,
                        work,
                        host.take_mutation_wake(),
                        host.take_reaction_wake(),
                    )
                })?;
                budget.charge(work);
                sync_named(&ctx, &host, &entries)?;
                // Records were queued for mutation observers: the realm
                // queues its microtask to tell them (gap batch A).
                if mutated && let Some(entries) = entries.borrow().clone() {
                    entries
                        .restore(&ctx)?
                        .get::<_, Function<'_>>("mutationsQueued")?
                        .call::<_, ()>(())?;
                }
                // The custom element reactions the call queued are the
                // element queue of its `[CEReactions]` (D70): taken now,
                // run when it returns, after the scripts it made ready.
                if reacted {
                    reactions(&ctx, &entries, true)?;
                }
                let answer = match answer {
                    Ok(answer) => answer,
                    Err(error) => {
                        if reacted {
                            reactions(&ctx, &entries, false)?;
                        }
                        return Err(throw(&ctx, &error));
                    }
                };
                // A `write()` that opened the document implicitly erases the
                // window's and the opened nodes' listeners now, before the
                // scripts it wrote run: theirs are the new document's.
                let answer = match (name, answer) {
                    ("write", Answer::Nodes(erased)) if !erased.is_empty() => {
                        erase_opened(&ctx, &entries, &erased)?;
                        Answer::Nodes(Vec::new())
                    }
                    (_, answer) => answer,
                };
                if runs_scripts {
                    run_nested(&ctx, &host, &budget, &entries, &state)?;
                }
                if reacted {
                    reactions(&ctx, &entries, false)?;
                }
                value(&ctx, answer)
            },
        )?
        .with_name(name)?;
        natives.set(name, native)?;
    }
    // A frame of this realm's agent, its global object; `null` for one of
    // another agent (G90 phase 2), which only the cross-origin window
    // reaches. A document of the agent with no realm yet has one made
    // now, as this run first reaches it (G90 phase 3 (b)).
    let agent = realms.clone();
    let reaching = Rc::clone(reach);
    natives.set(
        "frameWindow",
        Function::new(
            ctx.clone(),
            move |ctx: Ctx<'js>, frame: f64| -> rquickjs::Result<Value<'js>> {
                if !(frame >= 0.0 && frame <= f64::from(u32::MAX)) {
                    return Ok(Value::new_null(ctx));
                }
                let frame = frame as u32;
                let found = match super::frame_global(&agent, &ctx, frame)? {
                    Some(global) => Some(global),
                    None => super::reach_frame(&reaching, &ctx, frame)?,
                };
                Ok(found.map_or_else(|| Value::new_null(ctx.clone()), Object::into_value))
            },
        )?,
    )?;
    // The frame of the realm whose run is under way, -1 for none named
    // (G90): a window's `postMessage` called from another realm of the
    // agent is that realm's post, HTML's incumbent's.
    let entered = Rc::clone(entry);
    natives.set(
        "entryFrame",
        Function::new(ctx.clone(), move || -> f64 {
            entered.get().map_or(-1.0, f64::from)
        })?,
    )?;
    // Whether a value is a node of another realm of the agent (G90).
    let others = realms.clone();
    natives.set(
        "nodeOfAgent",
        Function::new(
            ctx.clone(),
            move |ctx: Ctx<'js>, value: Value<'js>| -> rquickjs::Result<bool> {
                super::node_of_other_realm(&others, &ctx, &value)
            },
        )?,
    )?;
    // The element of frame `parent`'s document that shows frame `child`,
    // as `parent`'s realm wraps it, when `parent` is of this realm's
    // agent (G90): `frameElement`; null otherwise.
    let parents = realms.clone();
    natives.set(
        "parentFrameElement",
        Function::new(
            ctx.clone(),
            move |ctx: Ctx<'js>, parent: f64, child: f64| -> rquickjs::Result<Value<'js>> {
                if !(parent >= 0.0 && parent <= f64::from(u32::MAX)) {
                    return Ok(Value::new_null(ctx));
                }
                let Some(entries) = super::frame_entries(&parents, &ctx, parent as u32)? else {
                    return Ok(Value::new_null(ctx));
                };
                let element: Function<'js> = entries.get("frameElement")?;
                element.call((child,))
            },
        )?,
    )?;
    // Posts `args`, a `postMessage` call's arguments, to frame `frame` as
    // the realm whose run is under way posts to a frame: its window the
    // source, its objects serialized and transferred by it.
    let (entered, agent) = (Rc::clone(entry), realms.clone());
    natives.set(
        "postAsEntry",
        Function::new(
            ctx.clone(),
            move |ctx: Ctx<'js>, frame: f64, args: Value<'js>| -> rquickjs::Result<()> {
                let Some(entry) = entered.get() else {
                    return Ok(());
                };
                let Some(entries) = super::frame_entries(&agent, &ctx, entry)? else {
                    return Ok(());
                };
                let post: Function<'js> = entries.get("postToFrame")?;
                post.call::<_, Value<'js>>((frame, args))?;
                Ok(())
            },
        )?,
    )?;
    // `document.title` keeps M24's two methods of the host.
    let read = host.clone();
    natives.set(
        "title",
        Function::new(
            ctx.clone(),
            move |ctx: Ctx<'js>| -> rquickjs::Result<String> {
                with_host(&ctx, &read, |host| host.title())
            },
        )?,
    )?;
    let write = host.clone();
    natives.set(
        "setTitle",
        Function::new(
            ctx.clone(),
            move |ctx: Ctx<'js>, title: Coerced<String>| -> rquickjs::Result<()> {
                with_host(&ctx, &write, |host| host.set_title(title.0))
            },
        )?,
    )?;
    install_errors(ctx, host, state, &natives)?;
    // The active script (HTML's GetActiveScriptOrModule), whose name a
    // timer's string is compiled with: empty for none.
    let active = state.clone();
    natives.set(
        "activeScript",
        Function::new(ctx.clone(), move |ctx: Ctx<'js>| -> String {
            modules::active(&ctx, 0).unwrap_or_else(|| active.current())
        })?,
    )?;
    super::wasm::install(ctx, &natives, budget)?;
    // ECMA-402's computations (D63), which never reach the host.
    super::intl::install(ctx, &natives)?;
    // `Date.now()`: the system's precise clock in whole milliseconds since
    // the Unix epoch, which never reaches the host.
    natives.set(
        "wallClock",
        Function::new(ctx.clone(), || -> f64 {
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0.0, |since| since.as_millis() as f64)
        })?,
    )?;
    // A binding chunk's function (D64), read when first asked for.
    natives.set(
        "chunk",
        Function::new(
            ctx.clone(),
            |ctx: Ctx<'js>, name: String| -> rquickjs::Result<Function<'js>> {
                super::bytecode::chunk(&ctx, &name)
            },
        )?,
    )?;
    #[cfg(debug_assertions)]
    guard_natives(ctx, &natives)?;
    let bootstrap: Function<'js> = super::bytecode::bootstrap(ctx)?;
    bootstrap.call::<_, Object<'js>>((natives, ctx.globals()))
}

/// Debug builds: every native the bootstrap is given, wrapped so that one
/// that returns, not throwing, with an exception left pending panics,
/// naming it. An error thrown and then dropped (`unwrap_or_default` on a
/// conversion that throws) leaves its exception for whatever runs next
/// to throw, far from its cause: the fetch native's "not a string" on
/// MDN, 2026-11-18.
/// The guard is given its native as a bound argument
/// (`Function.prototype.bind`), so that the native is held in the realm's
/// heap like any value, collected with it, and called through the guard
/// after the realm drops as before: a function of a realm dropped that
/// another realm holds runs the same native as in a release build (G90).
#[cfg(debug_assertions)]
fn guard_natives<'js>(ctx: &Ctx<'js>, natives: &Object<'js>) -> rquickjs::Result<()> {
    use rquickjs::function::This;
    let names = natives
        .keys::<String>()
        .collect::<rquickjs::Result<Vec<String>>>()?;
    let bind: Function<'js> = ctx
        .globals()
        .get::<_, Object<'js>>("Function")?
        .get::<_, Object<'js>>("prototype")?
        .get("bind")?;
    for name in names {
        let Ok(native) = natives.get::<_, Function<'js>>(name.as_str()) else {
            continue;
        };
        let named = name.clone();
        let guard = Function::new(
            ctx.clone(),
            move |ctx: Ctx<'js>, native: Function<'js>, args: Rest<Value<'js>>| {
                // One pending before the call is not this native's: the
                // stale one QuickJS-ng's parser can leave ([`clear_stale`]).
                super::clear_stale(&ctx, super::Stale::Native);
                let result = native.call::<_, Value<'js>>((Rest(args.0),));
                if result.is_ok() && ctx.has_exception() {
                    let pending = ctx.catch();
                    panic!("the native {named} returned with an exception pending: {pending:?}");
                }
                result
            },
        )?
        .with_name(name.as_str())?;
        let guarded: Function<'js> =
            bind.call((This(guard), Value::new_undefined(ctx.clone()), native))?;
        natives.set(name.as_str(), guarded)?;
    }
    Ok(())
}

/// The natives the bootstrap reports exceptions and compiles code with
/// (M26): `describe`, a thrown value's report as the console words it
/// (its message, URL, line and column); `reportError`, such a report
/// given to the host; and `evaluate`, a string run as a classic script
/// naming a URL, what it throws thrown on (a timer's string, an event
/// handler's text, a script `importScripts` took), with the base URL its
/// `import()`s resolve against when it is not the URL.
fn install_errors<'js, H: ScriptingHost>(
    ctx: &Ctx<'js>,
    host: &Slot<H>,
    state: &Rc<modules::State>,
    natives: &Object<'js>,
) -> rquickjs::Result<()> {
    // What a structured clone cannot tell of an object by script (M31):
    // 1 a function, 2 a proxy, 3 a promise, 4 an error, else 0.
    natives.set(
        "cloneKind",
        Function::new(ctx.clone(), |value: Value<'js>| -> i32 {
            if value.is_proxy() {
                2
            } else if value.is_function() {
                1
            } else if value.is_promise() {
                3
            } else if value.is_error() {
                4
            } else {
                0
            }
        })?,
    )?;
    natives.set(
        "describe",
        Function::new(
            ctx.clone(),
            |ctx: Ctx<'js>, value: Value<'js>| -> rquickjs::Result<Array<'js>> {
                let error = thrown(&ctx, value, "", false);
                let report = Array::new(ctx.clone())?;
                report.set(0, error.message)?;
                report.set(1, error.url)?;
                report.set(2, error.line)?;
                report.set(3, error.column)?;
                Ok(report)
            },
        )?,
    )?;
    // A rejection `unhandledrejection` did not cancel (HTML 8.1.5.7): to
    // the console as the tracker saw it, its stack's frames each
    // `[function, url, line, column]`.
    let rejecting = host.clone();
    natives.set(
        "reportRejection",
        Function::new(
            ctx.clone(),
            move |ctx: Ctx<'js>,
                  message: String,
                  url: String,
                  line: f64,
                  column: f64,
                  frames: Array<'js>|
                  -> rquickjs::Result<()> {
                let mut stack = Vec::new();
                for frame in frames.iter::<Array<'js>>() {
                    let frame = frame?;
                    stack.push(crate::StackFrame {
                        function: frame.get(0)?,
                        url: frame.get(1)?,
                        line: frame.get::<f64>(2)? as u32,
                        column: frame.get::<f64>(3)? as u32,
                    });
                }
                with_host(&ctx, &rejecting, |host| {
                    host.report(ScriptError {
                        kind: ErrorKind::Rejection,
                        message,
                        url,
                        line: line as u32,
                        column: column as u32,
                        stack,
                    });
                })
            },
        )?,
    )?;
    let reporting = host.clone();
    natives.set(
        "reportError",
        Function::new(
            ctx.clone(),
            move |ctx: Ctx<'js>,
                  message: String,
                  url: String,
                  line: f64,
                  column: f64|
                  -> rquickjs::Result<()> {
                with_host(&ctx, &reporting, |host| {
                    host.report(ScriptError {
                        kind: ErrorKind::Exception,
                        message,
                        url,
                        line: line as u32,
                        column: column as u32,
                        stack: Vec::new(),
                    });
                })
            },
        )?,
    )?;
    let state = state.clone();
    natives.set(
        "evaluate",
        Function::new(
            ctx.clone(),
            move |ctx: Ctx<'js>,
                  source: String,
                  url: String,
                  base: rquickjs::function::Opt<String>|
                  -> rquickjs::Result<Value<'js>> {
                let Some(base) = base.0 else {
                    return evaluate(&ctx, &source, &url, 1)
                        .map_err(|caught| rethrow(&ctx, caught));
                };
                let outer = state.current();
                let replaced = state.note(&url, Referrer { base, options: 0 });
                state.ran(&url);
                let result = evaluate(&ctx, &source, &url, 1);
                state.ran(&outer);
                if let Some(replaced) = replaced {
                    state.note(&url, replaced);
                }
                result.map_err(|caught| rethrow(&ctx, caught))
            },
        )?,
    )?;
    Ok(())
}

/// Throws again what was caught, as it was: an exception the budget's
/// stop made goes on uncatchable.
fn rethrow<'js>(ctx: &Ctx<'js>, caught: CaughtError<'js>) -> rquickjs::Error {
    match caught {
        CaughtError::Exception(exception) => ctx.throw(exception.into_value()),
        CaughtError::Value(value) => ctx.throw(value),
        CaughtError::Error(error) => error,
    }
}

/// Runs the scripts the host has ready to run now, each nested in the
/// running script (HTML: before the call that made it ready returns),
/// its errors the page's, reported as a script's are (M26). A run past
/// its budget is stopped whole.
/// Gives the bootstrap the window's named properties that came or went
/// (gap batch A, D44), if any did: `namedSync(reset, [name, came, ...])`.
pub(super) fn sync_named<'js, H: ScriptingHost>(
    ctx: &Ctx<'js>,
    host: &Slot<H>,
    entries: &Entries,
) -> rquickjs::Result<()> {
    // Not before the bootstrap has made its entry points.
    let Some(entries) = entries.borrow().clone() else {
        return Ok(());
    };
    let Some((reset, changes)) = with_host(ctx, host, |host| host.take_named_changes())? else {
        return Ok(());
    };
    let list = Array::new(ctx.clone())?;
    for (i, (name, came)) in changes.iter().enumerate() {
        list.set(2 * i, rquickjs::String::from_str(ctx.clone(), name)?)?;
        list.set(2 * i + 1, *came)?;
    }
    entries
        .restore(ctx)?
        .get::<_, Function<'_>>("namedSync")?
        .call::<_, ()>((reset, list))
}

/// The custom element reactions a call queued (D70): taken into an
/// element queue of their own (`start`), or that queue run.
fn reactions<'js>(ctx: &Ctx<'js>, entries: &Entries, start: bool) -> rquickjs::Result<()> {
    if let Some(entries) = entries.borrow().clone() {
        entries
            .restore(ctx)?
            .get::<_, Function<'_>>("reactionsQueued")?
            .call::<_, ()>((start,))?;
    }
    Ok(())
}

/// The bootstrap's erasing of what `document.write()`'s implicit open
/// opened (HTML 8.4.2.1): the window's listeners and those of `erased`,
/// as `document.open()` erases them, before the written scripts run.
fn erase_opened(ctx: &Ctx<'_>, entries: &Entries, erased: &[Handle]) -> rquickjs::Result<()> {
    let Some(entries) = entries.borrow().clone() else {
        return Ok(());
    };
    let handles = Array::new(ctx.clone())?;
    for (at, handle) in erased.iter().enumerate() {
        handles.set(at, handle.0 as f64)?;
    }
    entries
        .restore(ctx)?
        .get::<_, Function<'_>>("eraseOpened")?
        .call::<_, ()>((handles,))
}

fn run_nested<'js, H: ScriptingHost>(
    ctx: &Ctx<'js>,
    host: &Slot<H>,
    budget: &Budget,
    entries: &Entries,
    state: &modules::State,
) -> rquickjs::Result<()> {
    loop {
        let Some(script) = with_host(ctx, host, |host| host.take_script())? else {
            // What a write put in may stop for a custom element its
            // definition constructs, or for the reactions its insertion
            // queued (D70), before it parses on.
            let (construct, reacted) = with_host(ctx, host, |host| {
                (host.take_construct(), host.take_reaction_wake())
            })?;
            if let Some((name, is)) = construct {
                if let Some(entries) = entries.borrow().clone() {
                    entries
                        .restore(ctx)?
                        .get::<_, Function<'_>>("constructNested")?
                        .call::<_, ()>((name, is))?;
                }
                continue;
            }
            if reacted {
                reactions(ctx, entries, true)?;
                reactions(ctx, entries, false)?;
                continue;
            }
            return Ok(());
        };
        // The script it runs in is the active one again after it, an
        // inline one's record with it.
        let outer = state.current();
        let base = match script.base.is_empty() {
            true => script.url.clone(),
            false => script.base.clone(),
        };
        let options = script.options;
        let replaced = state.note(&script.url, Referrer { base, options });
        state.ran(&script.url);
        let result = evaluate(ctx, &script.source, &script.url, script.line);
        state.ran(&outer);
        if let Some(replaced) = replaced {
            state.note(&script.url, replaced);
        }
        let caught = match result {
            Ok(_) => None,
            // A script stopped by the budget is no error of its own: the
            // stop, uncatchable, goes on up through the script it is
            // nested in, which is stopped too.
            Err(caught) if budget.exhausted.get() => {
                with_host(ctx, host, |host| host.script_ran())?;
                return Err(rethrow(ctx, caught));
            }
            Err(caught) => Some(report(
                ctx,
                entries,
                &budget.exhausted,
                caught,
                &script.url,
                false,
            )),
        };
        with_host(ctx, host, |host| {
            if let Some(error) = caught {
                host.report(error);
            }
            host.script_ran();
        })?;
    }
}

/// An answer as a script's value.
fn value<'js>(ctx: &Ctx<'js>, answer: Answer) -> rquickjs::Result<Value<'js>> {
    let handle = |handle: Handle| Value::new_float(ctx.clone(), handle.0 as f64);
    Ok(match answer {
        Answer::Nothing => Value::new_undefined(ctx.clone()),
        Answer::Bool(value) => Value::new_bool(ctx.clone(), value),
        Answer::Number(value) => Value::new_number(ctx.clone(), value),
        Answer::Node(Some(node)) => handle(node),
        Answer::Node(None) | Answer::MaybeString(None) => Value::new_null(ctx.clone()),
        Answer::Nodes(nodes) => {
            let array = Array::new(ctx.clone())?;
            for (i, node) in nodes.into_iter().enumerate() {
                array.set(i, handle(node))?;
            }
            array.into_value()
        }
        Answer::String(text) | Answer::MaybeString(Some(text)) => {
            rquickjs::String::from_str(ctx.clone(), &text)?.into_value()
        }
        Answer::Fetched(None) => Value::new_null(ctx.clone()),
        Answer::Fetched(Some(answer)) => crate::quickjs::answer_object(ctx, &answer)?.into_value(),
        Answer::Numbers(numbers) => {
            let array = Array::new(ctx.clone())?;
            for (i, number) in numbers.into_iter().enumerate() {
                array.set(i, number)?;
            }
            array.into_value()
        }
        Answer::Pins(pins) => {
            let array = Array::new(ctx.clone())?;
            for (i, (node, connected)) in pins.into_iter().enumerate() {
                array.set(2 * i, handle(node))?;
                array.set(2 * i + 1, connected)?;
            }
            array.into_value()
        }
        Answer::Strings(texts) => {
            let array = Array::new(ctx.clone())?;
            for (i, text) in texts.iter().enumerate() {
                array.set(i, rquickjs::String::from_str(ctx.clone(), text)?)?;
            }
            array.into_value()
        }
        Answer::Bytes(bytes) => rquickjs::ArrayBuffer::new(ctx.clone(), bytes)?.into_value(),
        Answer::Pair(text, bytes) => {
            let array = Array::new(ctx.clone())?;
            array.set(0, rquickjs::String::from_str(ctx.clone(), &text)?)?;
            array.set(1, rquickjs::ArrayBuffer::new(ctx.clone(), bytes)?)?;
            array.into_value()
        }
    })
}

/// The natives a realm dropped (its frame removed or navigated from) answers
/// with nothing: a cleanup of what went with its document, a timer that
/// never fires (the bootstrap gives the script its id, as a detached
/// window's `setTimeout` does), a report no one reads.
const GONE_NOTHING: &[&str] = &[
    "setTimer",
    "clearTimer",
    "released",
    "consoleMessage",
    "abortFetch",
    "dropRange",
    "dropIterator",
    "mutationDisconnect",
    "resizeUnobserve",
    "intersectionUnobserve",
    "mediaForget",
    "blobUrlRevoke",
    "portClose",
    "workerTerminate",
    "frameSweep",
    "devtoolsSend",
    "idbWake",
];

/// The natives a realm dropped refuses with a `TypeError`: those of
/// promise-returning calls, whose bootstrap code gives the script a
/// promise rejected with it, as a detached window's `fetch()` rejects; and
/// a URL resolved against the gone document (a request's, first).
const GONE_REJECTED: &[&str] = &[
    "resolveUrl",
    "resolveUrlUtf8",
    "resolveUrlFromDocument",
    "fetch",
    "fetchNow",
    "caches",
    "idb",
    "serviceWorker",
    "storageUsage",
    "media",
    "audio",
    "gpu",
    "importScript",
];

/// What the native `name` of a realm dropped answers (G90), its document
/// gone, its function held by another realm of its agent (an `iframe`
/// made, its window's `URL` or `fetch` taken, the `iframe` removed): as
/// a detached window's does, by kind. A call that needs no document is
/// answered before this (`ScriptingHost::pure`); a cleanup or a timer
/// does nothing ([`GONE_NOTHING`]); a promise-returning call throws a
/// `TypeError` its promise rejects with ([`GONE_REJECTED`]); the rest
/// throw `InvalidStateError`, where the reference browser's detached
/// document may still answer. Never the internal error of a document not
/// lent, which counts as an alarm (`take_unlent_calls`).
fn gone<'js>(ctx: &Ctx<'js>, name: &str) -> rquickjs::Result<Value<'js>> {
    if GONE_NOTHING.contains(&name) {
        return Ok(Value::new_undefined(ctx.clone()));
    }
    if GONE_REJECTED.contains(&name) {
        let message = match name {
            "fetch" | "fetchNow" => "Failed to fetch",
            _ => "The window's document is no longer active.",
        };
        return Err(Exception::throw_type(ctx, message));
    }
    Err(super::gone_error(ctx))
}

/// Throws the exception a failed call is: one of ECMAScript's errors,
/// or a `DOMException` of the realm's own class, whatever a page did to
/// the global one.
pub(super) fn throw(ctx: &Ctx<'_>, error: &DomError) -> rquickjs::Error {
    match error.name {
        "TypeError" => Exception::throw_type(ctx, &error.message),
        "RangeError" => Exception::throw_range(ctx, &error.message),
        name => Exception::throw_dom(ctx, name, &error.message),
    }
}

#[cfg(test)]
mod tests {
    use rquickjs::{Array, Context, Runtime, Value};

    use super::{Args, NATIVES};
    use crate::Call;

    /// Bytes by token: taken once; a token taken, never held or no whole
    /// number is an internal error, never a read; a string as before.
    #[test]
    fn bytes_by_token_are_taken_once() {
        let runtime = Runtime::new().expect("a runtime");
        let context = Context::full(&runtime).expect("a context");
        context.with(|ctx| {
            let stash = super::super::bytes_in::Stashed::default();
            let token = stash.borrow_mut().put(vec![7, 8]).expect("held");
            let number = |n: f64| Value::new_number(ctx.clone(), n);
            fn read<'js>(
                ctx: &rquickjs::Ctx<'js>,
                values: &[Value<'js>],
                stash: Option<&super::super::bytes_in::Stashed>,
            ) -> Option<Option<Vec<u8>>> {
                let args = Args { ctx, values, stash };
                let got = args.bytes(0);
                if got.is_err() {
                    assert!(ctx.has_exception());
                    let _ = ctx.catch();
                }
                got.ok()
            }
            let held = [number(f64::from(token))];
            assert_eq!(read(&ctx, &held, Some(&stash)), Some(Some(vec![7, 8])));
            assert_eq!(read(&ctx, &held, Some(&stash)), None);
            assert_eq!(read(&ctx, &[number(99.0)], Some(&stash)), None);
            assert_eq!(read(&ctx, &[number(0.5)], Some(&stash)), None);
            let other = stash.borrow_mut().put(vec![1]).expect("held");
            assert_eq!(read(&ctx, &[number(f64::from(other))], None), None);
            let text = rquickjs::String::from_str(ctx.clone(), "\u{1}\u{ff}")
                .expect("a string")
                .into_value();
            assert_eq!(read(&ctx, &[text], Some(&stash)), Some(Some(vec![1, 255])));
            assert_eq!(
                read(&ctx, &[Value::new_null(ctx.clone())], Some(&stash)),
                Some(None)
            );
        });
    }

    /// `fetch`'s native given the arguments a script's `fetch()` gives
    /// (no destination) and an XHR's `send()` gives (no integrity either):
    /// decoded, and no exception left behind (one left pending surfaced
    /// later in whatever ran next, as "not a string" on MDN and
    /// Cloudflare's consent banner).
    #[test]
    fn a_fetch_without_its_last_arguments_leaves_no_exception() {
        let runtime = Runtime::new().expect("a runtime");
        let context = Context::full(&runtime).expect("a context");
        context.with(|ctx| {
            let decode = NATIVES
                .iter()
                .find(|(name, _)| *name == "fetch")
                .expect("the fetch native")
                .1;
            let text = |s: &str| {
                rquickjs::String::from_str(ctx.clone(), s)
                    .expect("a string")
                    .into_value()
            };
            let mut values: Vec<Value<'_>> = vec![
                Value::new_int(ctx.clone(), 7),
                text("GET"),
                text("https://example.com/"),
                Array::new(ctx.clone()).expect("an array").into_value(),
                Value::new_null(ctx.clone()),
                text("cors"),
                text("same-origin"),
                text("follow"),
                Value::new_bool(ctx.clone(), false),
                text("default"),
                text("about:client"),
                text(""),
                text(""),
                text(""),
            ];
            for given in [14, 13] {
                values.truncate(given);
                let args = Args {
                    ctx: &ctx,
                    values: &values,
                    stash: None,
                };
                let Ok(Call::Fetch(call)) = decode(&args) else {
                    panic!("{given} arguments: not decoded");
                };
                assert_eq!(
                    (call.integrity.as_str(), call.destination.as_str()),
                    ("", "")
                );
                assert!(!ctx.has_exception(), "{given} arguments: an exception left");
            }
            // A destination that is there but no string is refused, as ever.
            values.push(text(""));
            values.push(Value::new_int(ctx.clone(), 1));
            let args = Args {
                ctx: &ctx,
                values: &values,
                stash: None,
            };
            assert!(decode(&args).is_err());
            assert!(ctx.has_exception());
            let _ = ctx.catch();
        });
    }
}
