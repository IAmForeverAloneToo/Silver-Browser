//! Page zoom (G281): how large the user wants the pages of a host, kept
//! for each in the profile. A page is laid out and drawn at the display's
//! scale times its zoom, as at a display of that scale, so that its
//! viewport is that much smaller, `devicePixelRatio` says it and its
//! text is as sharp.
//!
//! The list names the hosts whose pages the user zoomed: no page is told
//! it, nor is the settings page, and a renderer hears the zoom of a host
//! alone whose page it is given.

use devtools::Json;
use net::Url;

/// The zooms there are, in hundredths as they are shown and kept, the
/// least first; 33 and 67 stand for a third and two thirds.
const STEPS: [u16; 17] = [
    25, 33, 50, 67, 75, 80, 90, 100, 110, 125, 150, 175, 200, 250, 300, 400, 500,
];
/// The most hosts whose zoom is kept: past it, the one changed longest
/// ago goes.
pub const MAX_ZOOMS: usize = 1000;
/// The longest a host, or what stands for one, may be.
pub const MAX_KEY_BYTES: usize = 1024;
/// The longest a record of the profile is read: what [`MAX_ZOOMS`] of the
/// longest keys take, each byte escaped at its longest.
const MAX_RECORD_BYTES: usize = MAX_ZOOMS * (MAX_KEY_BYTES * 6 + 16);

/// A page's zoom, one of the steps there are.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Zoom(u16);

/// The least and the most device pixels a CSS pixel of a page takes.
const SCALES: (f32, f32) = (0.25, 16.0);

/// A change of zoom the user asks for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ZoomChange {
    In,
    Out,
    /// Back to the size the page was made for.
    Reset,
}

impl Zoom {
    /// No zoom: a page at the display's scale.
    pub const ACTUAL: Zoom = Zoom(100);

    /// The zoom shown as `percent`, if there is one.
    pub fn of(percent: u16) -> Option<Zoom> {
        STEPS.contains(&percent).then_some(Zoom(percent))
    }

    /// In hundredths, as it is shown.
    pub fn percent(self) -> u16 {
        self.0
    }

    /// What the page's sizes are multiplied by.
    pub fn factor(self) -> f32 {
        match self.0 {
            33 => 1.0 / 3.0,
            67 => 2.0 / 3.0,
            percent => f32::from(percent) / 100.0,
        }
    }

    /// How many device pixels a CSS pixel of a page at this zoom takes in
    /// a window of `scale`: kept within what a page is drawn at, so that
    /// a display's scale and the zoom together pass neither end.
    pub(crate) fn on(self, scale: f32) -> f32 {
        (scale * self.factor()).clamp(SCALES.0, SCALES.1)
    }

    /// The zoom `change` makes of this one: the last step stays itself.
    pub fn changed(self, change: ZoomChange) -> Zoom {
        let step = |s: Option<&u16>| s.map_or(self, |&s| Zoom(s));
        match change {
            ZoomChange::In => step(STEPS.iter().find(|&&s| s > self.0)),
            ZoomChange::Out => step(STEPS.iter().rev().find(|&&s| s < self.0)),
            ZoomChange::Reset => Zoom::ACTUAL,
        }
    }
}

/// Whose the zoom of the page at `url` is: its host's, whatever the
/// scheme and the port; for a page of no host, its URL's without the
/// query and the fragment, or its scheme's where the URL holds the page
/// itself or is past [`MAX_KEY_BYTES`]. A host or a scheme past it has
/// none: its key is empty, which no list keeps, so that such pages are at
/// [`Zoom::ACTUAL`] and don't share a zoom.
pub fn key_of(url: &Url) -> String {
    let key = name_of(url);
    if key.len() > MAX_KEY_BYTES {
        return String::new();
    }
    key
}

/// What [`key_of`] keeps to its longest.
fn name_of(url: &Url) -> String {
    let scheme = || format!("{}:", url.scheme());
    if let ("http" | "https", Some(host)) = (url.scheme(), url.host()) {
        return host.to_string();
    }
    if matches!(url.scheme(), "data" | "blob") {
        return scheme();
    }
    let whole = url.without_fragment();
    let whole = match url.query() {
        Some(query) => &whole[..whole.len() - query.len() - 1],
        None => whole,
    };
    if whole.len() > MAX_KEY_BYTES {
        return scheme();
    }
    whole.to_owned()
}

/// The zooms of a profile's hosts, but those at [`Zoom::ACTUAL`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Zooms {
    /// The one changed last at the end.
    kept: Vec<(String, Zoom)>,
}

impl Zooms {
    /// The zoom of `key`'s pages.
    pub fn get(&self, key: &str) -> Zoom {
        self.kept
            .iter()
            .find(|(kept, _)| kept == key)
            .map_or(Zoom::ACTUAL, |&(_, zoom)| zoom)
    }

    /// `key`'s pages are shown at `zoom` from now on.
    pub fn set(&mut self, key: &str, zoom: Zoom) {
        self.kept.retain(|(kept, _)| kept != key);
        if zoom == Zoom::ACTUAL || key.is_empty() || key.len() > MAX_KEY_BYTES {
            return;
        }
        if self.kept.len() >= MAX_ZOOMS {
            self.kept.remove(0);
        }
        self.kept.push((key.to_owned(), zoom));
    }

    /// How many are kept.
    pub fn len(&self) -> usize {
        self.kept.len()
    }

    /// Whether none is.
    pub fn is_empty(&self) -> bool {
        self.kept.is_empty()
    }

    /// The zooms `bytes` hold, as [`Zooms::to_bytes`] wrote them; one not
    /// understood is left out, and all of a record that is no list.
    pub fn from_bytes(bytes: &[u8]) -> Zooms {
        let mut zooms = Zooms::default();
        if bytes.len() > MAX_RECORD_BYTES {
            return zooms;
        }
        let list = std::str::from_utf8(bytes)
            .ok()
            .and_then(|text| Json::parse(text).ok());
        let Some(list) = list.as_ref().and_then(Json::as_array) else {
            return zooms;
        };
        // The last `MAX_ZOOMS` alone, so that no record makes more work.
        for entry in &list[list.len().saturating_sub(MAX_ZOOMS)..] {
            let Some([key, percent]) = entry.as_array() else {
                continue;
            };
            let zoom = percent
                .as_u64()
                .and_then(|percent| u16::try_from(percent).ok())
                .and_then(Zoom::of);
            if let (Some(key), Some(zoom)) = (key.as_str(), zoom) {
                zooms.set(key, zoom);
            }
        }
        zooms
    }

    /// The zooms as the profile keeps them: a JSON list of pairs, the one
    /// changed last at the end.
    pub fn to_bytes(&self) -> Vec<u8> {
        let pair = |(key, zoom): &(String, Zoom)| {
            Json::Array(vec![
                Json::from(key.as_str()),
                Json::from(u32::from(zoom.percent())),
            ])
        };
        Json::Array(self.kept.iter().map(pair).collect())
            .write()
            .into_bytes()
    }
}
