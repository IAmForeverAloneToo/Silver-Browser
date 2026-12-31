//! A document at its host's zoom (G281): the engine's scale is the
//! window's times the zoom, so that all that reads the scale - layout's
//! viewport, `devicePixelRatio`, the `resolution` media feature, the
//! glyphs and images drawn - is as at a display of that scale.
//!
//! The window's part of the browser knows nothing of it: the positions it
//! gives and is given are in its own CSS pixels, turned here into the
//! page's and back. A frame's engine has no zoom of its own: it is drawn
//! at the scale its page draws it at.

use std::sync::{Arc, Mutex, PoisonError};

use net::Url;
use style::Media;

use crate::ipc::{Input, ViewState};
use crate::zoom::{Zoom, Zooms, key_of};
use crate::{Engine, Incoming, Navigation, Scrollbar, ScrollbarAcross, scripts};

/// What an engine zooms its documents by.
pub(crate) struct PageZoom {
    /// The window's own scale; the engine's has the zoom in it.
    window: f32,
    /// The zooms of the hosts, a context's, or those the browser told a
    /// renderer.
    zooms: Arc<Mutex<Zooms>>,
    /// The window's size in device pixels, once given: a page zoomed has
    /// its viewport from it.
    device: Option<(f32, f32)>,
    /// How far the wheel turned with Ctrl held that no script canceled,
    /// in the page's CSS pixels, until the browser is told.
    wheel_left: f32,
}

impl Default for PageZoom {
    fn default() -> PageZoom {
        PageZoom {
            window: 1.0,
            zooms: Arc::default(),
            device: None,
            wheel_left: 0.0,
        }
    }
}

impl Engine {
    /// Zooms its documents by `zooms` from now on.
    pub(crate) fn share_zooms(&mut self, zooms: Arc<Mutex<Zooms>>) {
        self.page_zoom.zooms = zooms;
        self.follow_zoom();
    }

    /// The window's scale is `scale`, above 0.
    pub(crate) fn set_window_scale(&mut self, scale: f32) {
        let scale = Zoom::ACTUAL.on(scale);
        if self.page_zoom.window != scale {
            self.page_zoom.window = scale;
            // Its size, given in the scale before, is given anew.
            self.page_zoom.device = None;
        }
        let scale = self.scale_of(self.shown.page.url());
        if scale != self.scale {
            self.scale = scale;
            self.changed = true;
        }
    }

    /// Its document is drawn for the window `other` is in and at the
    /// zoom `other` has now, whatever its host's.
    pub(crate) fn zoom_as(&mut self, other: &Engine) {
        self.page_zoom.window = other.page_zoom.window;
        self.page_zoom.device = other.page_zoom.device;
        self.scale = other.scale;
        self.viewport = other.viewport;
        self.changed = true;
    }

    /// The window's own scale, whatever the page's zoom.
    pub(crate) fn window_scale(&self) -> f32 {
        self.page_zoom.window
    }

    /// The window is `width` by `height` of its CSS pixels.
    pub(crate) fn set_window_size(&mut self, width: u32, height: u32) {
        let window = self.page_zoom.window;
        self.set_device_size(width as f32 * window, height as f32 * window);
        if self.scale == window {
            self.viewport = (width as f32, height as f32);
        }
    }

    /// The page is drawn `width` by `height` device pixels large, whose
    /// CSS pixels are its viewport.
    pub(crate) fn set_device_size(&mut self, width: f32, height: f32) {
        self.page_zoom.device = Some((width, height));
        self.viewport = self.viewport_at(self.scale);
    }

    /// The device pixels a CSS pixel of the document at `url` takes.
    fn scale_of(&self, url: Option<&Url>) -> f32 {
        let zoom = match url {
            Some(url) if !self.frame.is_frame() => self
                .page_zoom
                .zooms
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .get(&key_of(url)),
            _ => Zoom::ACTUAL,
        };
        zoom.on(self.page_zoom.window)
    }

    /// The viewport of a document drawn at `scale`.
    fn viewport_at(&self, scale: f32) -> (f32, f32) {
        let Some((width, height)) = self.page_zoom.device else {
            return self.viewport;
        };
        (width / scale, height / scale)
    }

    /// A zoom changed: the document shown is at its host's as it is now.
    pub(crate) fn follow_zoom(&mut self) {
        if self.scale_of(self.shown.page.url()) != self.scale {
            self.keep_size_read();
        }
        self.take_zoom();
    }

    /// Before the window's size changes: scripts of the document shown may
    /// have read it before its first rendering, which then compares with
    /// it as it was and tells them by a `resize`. A frame of another
    /// site's gets its size from its page's renderer, after its first
    /// script when that one had not drawn the frame's box yet.
    pub(crate) fn keep_size_read(&mut self) {
        let shown = &mut self.shown;
        if shown.scripts.has_realm() && shown.rendered.is_none() && !shown.made {
            shown.rendered = Some(shown.rendered_now(self.viewport));
        }
    }

    /// Shows the document at its host's zoom: another was shown, or a zoom
    /// changed.
    pub(crate) fn take_zoom(&mut self) {
        let scale = self.scale_of(self.shown.page.url());
        if scale == self.scale {
            return;
        }
        // The pointer stays where it is in the window.
        let moved = self.scale / scale;
        self.pointer = self.pointer.map(|(x, y)| (x * moved, y * moved));
        self.zoom_press(moved);
        self.scale = scale;
        self.viewport = self.viewport_at(scale);
        self.changed = true;
    }

    /// The viewport and the media the document on its way is made for,
    /// which are the shown one's unless its host's zoom is another: its
    /// first script reads them as they are once it is shown.
    pub(crate) fn incoming_media(&self) -> ((f32, f32), Media) {
        let page = match &self.navigation {
            Some(Navigation {
                incoming: Incoming::Parsing { page, .. } | Incoming::Waiting { page, .. },
                ..
            }) => page,
            _ => &self.shown.page,
        };
        let scale = self.scale_of(page.url());
        let viewport = match scale == self.scale {
            true => self.viewport,
            false => self.viewport_at(scale),
        };
        let media = Media {
            resolution: scale,
            scripting: self.scripting && !page.sandbox().has(crate::sandbox::Sandbox::SCRIPTS),
            ..self.media(viewport)
        };
        (viewport, media)
    }

    /// `window`, made for the document shown, as the one on its way has it.
    pub(crate) fn incoming_sized(&self, window: scripts::WindowEnv) -> scripts::WindowEnv {
        let (viewport, media) = self.incoming_media();
        scripts::WindowEnv {
            viewport,
            media,
            ..window
        }
    }

    /// How many of the window's CSS pixels one of the page's takes.
    fn page_ratio(&self) -> f32 {
        self.scale / self.page_zoom.window
    }

    /// The window's point `(x, y)` in the page's CSS pixels.
    pub(crate) fn page_point(&self, x: f32, y: f32) -> (f32, f32) {
        let ratio = self.page_ratio();
        (x / ratio, y / ratio)
    }

    /// The page leaves a turn of the wheel by `dy` to the browser.
    pub(crate) fn leave_wheel(&mut self, dy: f32) {
        self.page_zoom.wheel_left += dy;
    }

    /// The turns of the wheel the page left to the browser since last
    /// asked, in the window's CSS pixels.
    pub(crate) fn take_wheel_left(&mut self) -> f32 {
        std::mem::take(&mut self.page_zoom.wheel_left) * self.page_ratio()
    }

    /// How wide the viewport's scrollbars are, in the page's CSS pixels:
    /// as wide in the window whatever the zoom, as in Chrome, so that one
    /// can be taken hold of at 25 %.
    pub(crate) fn bar_width(&self) -> f32 {
        self.page_length(crate::SCROLLBAR_WIDTH)
    }

    /// [`paint::scrollbar_thumb`], the shortest thumb the window's too.
    pub(crate) fn bar_thumb(&self, track: f32, max_scroll: f32, offset: f32) -> (f32, f32) {
        let ratio = self.page_ratio();
        let (at, length) =
            paint::scrollbar_thumb(track * ratio, max_scroll * ratio, offset * ratio);
        (at / ratio, length / ratio)
    }

    /// `length` of the window's CSS pixels in the page's.
    pub(crate) fn page_length(&self, length: f32) -> f32 {
        length / self.page_ratio()
    }

    /// The page's `area` in the window's CSS pixels.
    pub(crate) fn window_area(&self, area: (f32, f32, f32, f32)) -> (f32, f32, f32, f32) {
        let ratio = self.page_ratio();
        let (x, y, w, h) = area;
        (x * ratio, y * ratio, w * ratio, h * ratio)
    }

    /// The page's scrollbar in the window's CSS pixels.
    pub(crate) fn window_scrollbar(&self, bar: Scrollbar) -> Scrollbar {
        let ratio = self.page_ratio();
        Scrollbar {
            x: bar.x * ratio,
            w: bar.w * ratio,
            h: bar.h * ratio,
            thumb_y: bar.thumb_y * ratio,
            thumb_h: bar.thumb_h * ratio,
        }
    }

    /// The page's scrollbar across in the window's CSS pixels.
    pub(crate) fn window_scrollbar_across(&self, bar: ScrollbarAcross) -> ScrollbarAcross {
        let ratio = self.page_ratio();
        ScrollbarAcross {
            y: bar.y * ratio,
            h: bar.h * ratio,
            w: bar.w * ratio,
            thumb_x: bar.thumb_x * ratio,
            thumb_w: bar.thumb_w * ratio,
        }
    }

    /// `input`, at the window's points and by its lengths, as the page
    /// takes it.
    pub(crate) fn page_input(&self, input: Input) -> Input {
        let point = |x, y| self.page_point(x, y);
        let length = |length| self.page_length(length);
        match input {
            Input::PointerMove { x, y } => {
                let (x, y) = point(x, y);
                Input::PointerMove { x, y }
            }
            Input::PointerDown {
                x,
                y,
                button,
                count,
            } => {
                let (x, y) = point(x, y);
                Input::PointerDown {
                    x,
                    y,
                    button,
                    count,
                }
            }
            Input::PointerUp {
                x,
                y,
                button,
                count,
            } => {
                let (x, y) = point(x, y);
                Input::PointerUp {
                    x,
                    y,
                    button,
                    count,
                }
            }
            Input::Wheel { x, y, dy } => {
                let ((x, y), dy) = (point(x, y), length(dy));
                Input::Wheel { x, y, dy }
            }
            Input::WheelAcross { x, y, dx } => {
                let ((x, y), dx) = (point(x, y), length(dx));
                Input::WheelAcross { x, y, dx }
            }
            Input::ScrollBy { dy } => Input::ScrollBy { dy: length(dy) },
            Input::ScrollAcrossBy { dx } => Input::ScrollAcrossBy { dx: length(dx) },
            other => other,
        }
    }

    /// What a view says of its page, its places in the window's CSS
    /// pixels.
    pub(crate) fn window_state(&self, state: ViewState) -> ViewState {
        ViewState {
            caret: state.caret.map(|area| self.window_area(area)),
            scrollbar: state.scrollbar.map(|bar| self.window_scrollbar(bar)),
            scrollbar_across: state
                .scrollbar_across
                .map(|bar| self.window_scrollbar_across(bar)),
            ..state
        }
    }
}
