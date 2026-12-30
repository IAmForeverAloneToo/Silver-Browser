//! A document's faces (CSS Fonts 4 sections 4 and 5, gap batch D, D54):
//! the `@font-face` rules and the `FontFace`s a page made, laid over the
//! system's fonts. A family the document names is matched among its own
//! faces first; a face matched before its data has come is asked for,
//! and the next family stands in for it meanwhile (`font-display:
//! swap`, which `auto` is in the reference browser for most of a load).

use std::sync::{Arc, Mutex};

use super::axes::{Axis, Values};
use super::faces::{self, FaceId, FaceSlant, Family, Font, FontRequest, Link, Slant};
use super::{Fallback, FontError, FontStore};

/// The most faces a document may have.
pub const MAX_FONT_FACES: usize = 256;

/// The most bytes a face's data may have, as fetched or decoded.
pub const MAX_FONT_BYTES: usize = 32 << 20;

/// The most values of its axes one file's faces are kept at: more than
/// the weights and slants a page uses, less than an animated weight asks
/// for, whose text then goes by steps.
pub const MAX_VALUES: usize = 64;

/// The most such faces a document has, of all its files.
pub const MAX_VALUES_OF_ALL: usize = 1024;

/// What a face is said to be (its descriptors): the family it is of, and
/// the weights, slant and widths it covers.
#[derive(Debug, Clone, PartialEq)]
pub struct FaceRule {
    pub family: String,
    /// The weights, the least and the most, 1 to 1000.
    pub weight: (u16, u16),
    pub slant: FaceSlant,
    /// The widths, the least and the most, as percentages.
    pub stretch: (f32, f32),
    /// The code points it is for (`unicode-range`), each range's first
    /// and last; none for all of them.
    pub ranges: Vec<(u32, u32)>,
    /// Which of the weight, the slant and the width it leaves to the
    /// file (`auto`, or no descriptor): matched as normal, and set along
    /// the file's axis as far as that goes.
    pub auto: Auto,
    /// The axes it sets itself (`font-variation-settings`): each one's
    /// tag and value.
    pub variations: Vec<([u8; 4], f32)>,
}

/// The descriptors a rule leaves to its file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Auto {
    pub weight: bool,
    pub slant: bool,
    pub stretch: bool,
}

impl Auto {
    /// A rule that gives all three.
    pub const NONE: Auto = Auto {
        weight: false,
        slant: false,
        stretch: false,
    };
}

impl Default for Auto {
    /// A rule that gives none.
    fn default() -> Self {
        Auto {
            weight: true,
            slant: true,
            stretch: true,
        }
    }
}

impl Default for FaceRule {
    fn default() -> Self {
        FaceRule {
            family: String::new(),
            weight: (400, 400),
            slant: FaceSlant::NORMAL,
            stretch: (100.0, 100.0),
            ranges: Vec::new(),
            auto: Auto::default(),
            variations: Vec::new(),
        }
    }
}

impl FaceRule {
    /// Whether it has the same weights, slant and widths as `other`: a
    /// face of the same composite, which `unicode-range` parts.
    fn same_style(&self, other: &FaceRule) -> bool {
        self.weight == other.weight && self.slant == other.slant && self.stretch == other.stretch
    }

    /// What a file with `axes` is set to for `request` (CSS Fonts 4
    /// section 7.2): the weight, the width and the slant asked for, each
    /// within what the rule says it covers, then the rule's own settings,
    /// then the element's.
    fn values(&self, axes: &[Axis], request: &FontRequest<'_>) -> Values {
        if axes.is_empty() {
            return Values::default();
        }
        let within = |value: f32, (least, most): (f32, f32), auto: bool| match auto {
            true => value,
            false => value.max(least).min(most),
        };
        let covered = (f32::from(self.weight.0), f32::from(self.weight.1));
        let angle = match self.slant {
            // An italic face is one whatever is asked of it.
            FaceSlant::Italic => ITALIC_ANGLE,
            FaceSlant::Oblique(least, most) => {
                within(angle_of(request.slant), (least, most), self.auto.slant)
            }
        };
        let mut wanted = vec![
            (
                *b"wght",
                within(f32::from(request.weight), covered, self.auto.weight),
            ),
            (
                *b"wdth",
                within(request.stretch, self.stretch, self.auto.stretch),
            ),
            // The axis leans the other way than CSS's angle.
            (*b"slnt", -angle),
            (*b"ital", f32::from(u8::from(angle >= SLANTED))),
        ];
        wanted.extend(&self.variations);
        wanted.extend(request.variations);
        Values::of(axes, &wanted)
    }

    /// The font `id`, one of its file's faces, for `request`, with what
    /// drawing makes up: neither what the rule says the file has nor what
    /// an axis gave it.
    fn font_of(&self, id: FaceId, axes: &[Axis], request: &FontRequest<'_>) -> Font {
        let most = |tag: &[u8; 4]| axes.iter().find(|axis| axis.tag == *tag).map(|a| a.max);
        let weight = most(b"wght").filter(|_| self.auto.weight);
        let weight = weight.map_or(self.weight.1, |most| most as u16);
        let leans = axes.iter().any(|a| matches!(&a.tag, b"slnt" | b"ital"));
        let slanted = match self.slant {
            FaceSlant::Italic => true,
            FaceSlant::Oblique(_, most) => most >= SLANTED || (self.auto.slant && leans),
        };
        let font = faces::synthesized(id, request, weight, slanted);
        Font {
            slanted: font.slanted && angle_of(request.slant) >= SLANTED,
            ..font
        }
    }
}

/// The angle `slant` asks for, in degrees.
fn angle_of(slant: Slant) -> f32 {
    match slant {
        Slant::Normal => 0.0,
        Slant::Italic => ITALIC_ANGLE,
        Slant::Oblique(angle) => angle,
    }
}

/// Where a face's data is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FaceState {
    /// Not asked for.
    Unloaded,
    /// Asked for by matching, not yet fetched: [`DocumentFaces::wanted`]
    /// hands it out.
    Wanted,
    Loading,
    Loaded,
    /// Its data could not be had or is no font.
    Failed,
}

/// One face of a document's.
struct WebFace {
    rule: FaceRule,
    state: FaceState,
    /// The face once its data came, as its file has it.
    data: Option<Lent>,
    /// The same file at other values of its axes, as they were asked for.
    others: Vec<(Values, Lent)>,
}

impl WebFace {
    fn new(rule: FaceRule) -> Self {
        WebFace {
            rule,
            state: FaceState::Unloaded,
            data: None,
            others: Vec::new(),
        }
    }

    /// Its file's face for `request`, when its data has come: at the
    /// values of its axes the request asks for, made and lent by `faces`
    /// when first asked for. Of a file asked for at more values than
    /// [`MAX_VALUES`], and in a document past `room`, the nearest of
    /// those there are.
    fn font(
        &mut self,
        request: &FontRequest<'_>,
        faces: &faces::Faces,
        room: &mut usize,
    ) -> Option<Font> {
        let (face, id) = self.data.as_ref()?;
        let store = face.font()?;
        let axes = store.axes().clone();
        let values = self.rule.values(&axes, request);
        if values.is_default() {
            return Some(self.rule.font_of(*id, &axes, request));
        }
        let known = self.others.iter().find(|(at, _)| *at == values);
        let id = match known {
            Some((_, (_, id))) => *id,
            None if self.others.len() < MAX_VALUES && *room > 0 => match store.at(values.clone()) {
                Ok(store) => {
                    *room -= 1;
                    let lent = lend(faces, store);
                    let id = lent.1;
                    self.others.push((values, lent));
                    id
                }
                Err(_) => *id,
            },
            None => {
                let far = |at: &Values| at.distance(&values, &axes);
                let nearest = self
                    .others
                    .iter()
                    .map(|(at, (_, id))| (far(at), *id))
                    .chain([(far(&Values::default()), *id)])
                    .min_by(|a, b| a.0.total_cmp(&b.0));
                nearest.map_or(*id, |(_, id)| id)
            }
        };
        Some(self.rule.font_of(id, &axes, request))
    }
}

/// A face of a document's, and the number it was lent.
type Lent = (Arc<Fallback>, FaceId);

/// `store` as a face `faces` lends a number.
fn lend(faces: &faces::Faces, store: FontStore) -> Lent {
    let face = Arc::new(Fallback {
        path: std::path::PathBuf::new(),
        index: 0,
        font: std::sync::OnceLock::from(Some(store)),
    });
    let id = faces.lend(&face);
    (face, id)
}

/// A document's faces, in the order the document gave them.
pub struct DocumentFaces {
    faces: Mutex<Vec<WebFace>>,
    /// The fonts chosen, by what they were asked for; forgotten when a
    /// face comes or goes.
    chosen: faces::Choices,
}

impl DocumentFaces {
    /// The faces `rules` say, none loaded; past [`MAX_FONT_FACES`] the
    /// rest are left out.
    pub fn new(rules: Vec<FaceRule>) -> Self {
        DocumentFaces {
            faces: Mutex::new(
                rules
                    .into_iter()
                    .take(MAX_FONT_FACES)
                    .map(WebFace::new)
                    .collect(),
            ),
            chosen: faces::Choices::new(),
        }
    }

    /// How many faces it has.
    pub fn len(&self) -> usize {
        self.lock().len()
    }

    /// Whether it has none.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Adds a face, its data to come; its number, or `None` past
    /// [`MAX_FONT_FACES`].
    pub fn push(&self, rule: FaceRule) -> Option<usize> {
        let mut faces = self.lock();
        if faces.len() >= MAX_FONT_FACES {
            return None;
        }
        faces.push(WebFace::new(rule));
        self.forget();
        Some(faces.len() - 1)
    }

    /// Face `index`'s state.
    pub fn state(&self, index: usize) -> Option<FaceState> {
        self.lock().get(index).map(|face| face.state)
    }

    /// Face `index`'s descriptors.
    pub fn rule(&self, index: usize) -> Option<FaceRule> {
        self.lock().get(index).map(|face| face.rule.clone())
    }

    /// How many faces it has, and how many of them came or failed: what
    /// changes the fonts matching chooses.
    pub fn settled(&self) -> (usize, usize) {
        let faces = self.lock();
        let settled = faces
            .iter()
            .filter(|face| matches!(face.state, FaceState::Loaded | FaceState::Failed))
            .count();
        (faces.len(), settled)
    }

    /// Whether a face is asked for or loading.
    pub fn is_loading(&self) -> bool {
        self.lock()
            .iter()
            .any(|face| matches!(face.state, FaceState::Wanted | FaceState::Loading))
    }

    /// The faces matching asked for since last asked, now loading.
    pub fn wanted(&self) -> Vec<usize> {
        let mut faces = self.lock();
        let mut out = Vec::new();
        for (n, face) in faces.iter_mut().enumerate() {
            if face.state == FaceState::Wanted {
                face.state = FaceState::Loading;
                out.push(n);
            }
        }
        out
    }

    /// Marks face `index` as loading, a script having asked for it.
    pub fn loading(&self, index: usize) {
        if let Some(face) = self.lock().get_mut(index)
            && matches!(face.state, FaceState::Unloaded | FaceState::Wanted)
        {
            face.state = FaceState::Loading;
        }
    }

    /// Face `index` could not be had.
    pub fn failed(&self, index: usize) {
        if let Some(face) = self.lock().get_mut(index) {
            face.state = FaceState::Failed;
            face.data = None;
            face.others.clear();
        }
        self.forget();
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Vec<WebFace>> {
        self.faces
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn forget(&self) {
        self.chosen.forget();
    }

    /// Face `index` is needed for a code point its range covers: it is
    /// asked for, if not yet.
    pub fn want(&self, index: usize) {
        if let Some(face) = self.lock().get_mut(index)
            && face.state == FaceState::Unloaded
        {
            face.state = FaceState::Wanted;
        }
    }

    /// The document's face of `family` for `request`: `Some(Some(font))`
    /// for a face had that covers every code point, `Some(None)` when
    /// the family is the document's but has no such face had (one not
    /// had yet is asked for), `None` for a family the document has no
    /// face of. The faces of the family's best match that cover some
    /// code points (`unicode-range`) are added to `links`, the later
    /// rules' first (CSS Fonts 4 section 5.2's composite faces), down to
    /// one that covers all.
    fn family_font(
        &self,
        family: &str,
        request: &FontRequest<'_>,
        registry: &faces::Faces,
        spare: bool,
        links: &mut Vec<Link>,
    ) -> Option<Option<Font>> {
        let mut faces = self.lock();
        let made: usize = faces.iter().map(|face| face.others.len()).sum();
        let mut room = MAX_VALUES_OF_ALL.saturating_sub(made);
        let of_family: Vec<usize> = (0..faces.len())
            .filter(|&n| {
                faces[n].state != FaceState::Failed
                    && faces[n].rule.family.eq_ignore_ascii_case(family)
            })
            .collect();
        if of_family.is_empty() {
            return None;
        }
        let best = best_match(&of_family, |n| &faces[n].rule, request)?;
        let best_rule = faces[best].rule.clone();
        for &n in of_family.iter().rev() {
            if !faces[n].rule.same_style(&best_rule) {
                continue;
            }
            let face = &mut faces[n];
            let font = face.font(request, registry, &mut room);
            let ranges = match face.rule.ranges.is_empty() {
                // One that may not be needed is asked for by the text
                // that needs it.
                true if spare => Arc::from([(0, u32::MAX)]),
                true => {
                    if font.is_none() && face.state == FaceState::Unloaded {
                        face.state = FaceState::Wanted;
                    }
                    return Some(font);
                }
                false => face.rule.ranges.clone().into(),
            };
            links.push(Link {
                font,
                spare,
                pending: n,
                ranges,
            });
        }
        Some(None)
    }
}

/// The best of `candidates` for `request` by CSS Fonts 4's matching
/// (section 5.2, step 4): the width, then the slant, then the weight.
fn best_match<'r>(
    candidates: &[usize],
    rule: impl Fn(usize) -> &'r FaceRule,
    request: &FontRequest<'_>,
) -> Option<usize> {
    let stretch = |n: usize| {
        let (lo, hi) = rule(n).stretch;
        distance(request.stretch, lo, hi, request.stretch <= 100.0)
    };
    let best_stretch = candidates
        .iter()
        .map(|&n| stretch(n))
        .fold(f32::INFINITY, f32::min);
    let left: Vec<usize> = candidates
        .iter()
        .copied()
        .filter(|&n| stretch(n) == best_stretch)
        .collect();
    let best_slant = left
        .iter()
        .map(|&n| slant_distance(request.slant, rule(n).slant))
        .min_by(|a, b| a.0.cmp(&b.0).then(a.1.total_cmp(&b.1)))?;
    let left: Vec<usize> = left
        .into_iter()
        .filter(|&n| slant_distance(request.slant, rule(n).slant) == best_slant)
        .collect();
    let w = f32::from(request.weight);
    let weight = |n: usize| {
        let (lo, hi) = rule(n).weight;
        let (lo, hi) = (f32::from(lo), f32::from(hi));
        if (lo..=hi).contains(&w) {
            return 0.0;
        }
        // CSS Fonts 4: from 400 to 500, heavier up to 500 first, then
        // lighter, then heavier; under 400 lighter first; over 500
        // heavier first.
        if (400.0..=500.0).contains(&w) {
            if lo > w && lo <= 500.0 {
                lo - w
            } else if hi < w {
                1000.0 + (w - hi)
            } else {
                2000.0 + (lo - w)
            }
        } else {
            distance(w, lo, hi, w < 400.0)
        }
    };
    left.iter()
        .copied()
        .min_by(|&a, &b| weight(a).total_cmp(&weight(b)))
}

/// Those of `rules` that `text` in the font `request` asks for is drawn
/// with, by their numbers: of each family listed, the faces of the style
/// that matches best whose ranges hold any of the text (CSS Font Loading
/// 3's "find the matching font faces").
pub fn matching_faces(rules: &[FaceRule], request: &FontRequest<'_>, text: &str) -> Vec<usize> {
    let mut out = Vec::new();
    for family in faces::families(request.families) {
        let Family::Name(name) = &family else {
            continue;
        };
        let of_family: Vec<usize> = (0..rules.len())
            .filter(|&n| rules[n].family.eq_ignore_ascii_case(name))
            .collect();
        let Some(best) = best_match(&of_family, |n| &rules[n], request) else {
            continue;
        };
        out.extend(of_family.into_iter().filter(|&n| {
            let rule = &rules[n];
            let holds = |c: char| {
                let c = u32::from(c);
                rule.ranges.iter().any(|&(lo, hi)| (lo..=hi).contains(&c))
            };
            let any = match rule.ranges.is_empty() {
                true => !text.is_empty(),
                false => text.chars().any(holds),
            };
            any && rule.same_style(&rules[best])
        }));
    }
    out.sort_unstable();
    out.dedup();
    out
}

/// The angle from which a slant is asked for or had, for what drawing
/// makes up and the `ital` axis: the reference browser's, `oblique`'s own.
const SLANTED: f32 = 14.0;

/// The angle from which an oblique slant is steep: CSS Fonts 4's 11
/// degrees.
const STEEP: f32 = 11.0;

/// The slant an italic request takes obliques as: the reference
/// browser's italic, 20 degrees.
const ITALIC_ANGLE: f32 = 20.0;

/// How far a face's slant is from the one asked for (CSS Fonts 4
/// section 5.2, step 4b, as the reference browser orders them): a group,
/// the lesser first, and a distance within it. Italic asks for italic
/// faces first, then for obliques as 20 degrees; normal is 0 degrees.
/// From a steep angle, the steeper are taken first, nearest first, then
/// the rest by how near; from a shallow one, those between it and
/// upright, then the steeper, then the rest. An italic face comes last
/// for anything but italic.
fn slant_distance(request: Slant, face: FaceSlant) -> (u8, f32) {
    let (r, base) = match request {
        Slant::Italic => (ITALIC_ANGLE, 1),
        Slant::Normal => (0.0, 0),
        Slant::Oblique(a) => (a, 0),
    };
    let (lo, hi) = match face {
        FaceSlant::Italic => return if base == 1 { (0, 0.0) } else { (9, 0.0) },
        FaceSlant::Oblique(lo, hi) => (lo.min(hi), lo.max(hi)),
    };
    if (lo..=hi).contains(&r) {
        return (base, 0.0);
    }
    let (group, distance) = if r >= STEEP {
        if lo > r { (1, lo - r) } else { (2, r - hi) }
    } else if r <= -STEEP {
        if hi < r { (1, r - hi) } else { (2, lo - r) }
    } else if r >= 0.0 {
        let p = if hi < r { hi } else { lo };
        if p > 0.0 && p < r {
            (1, r - p)
        } else if p > r {
            (2, p - r)
        } else {
            (3, r - p)
        }
    } else {
        let p = if lo > r { lo } else { hi };
        if p < 0.0 && p > r {
            (1, p - r)
        } else if p < r {
            (2, r - p)
        } else {
            (3, p - r)
        }
    };
    (base + group, distance)
}

/// How far `value` is from the range `lo` to `hi`, those below it first
/// when `below_first`, then those above.
fn distance(value: f32, lo: f32, hi: f32, below_first: bool) -> f32 {
    if (lo..=hi).contains(&value) {
        0.0
    } else if hi < value {
        (value - hi) + if below_first { 0.0 } else { 100_000.0 }
    } else {
        (lo - value) + if below_first { 100_000.0 } else { 0.0 }
    }
}

/// The face at `index` of a page's font file.
fn taken(data: Vec<u8>, index: u32) -> Result<FontStore, FontError> {
    let data = super::woff::sfnt(data)?;
    if !super::woff::map_fits(&data, index) {
        return Err(FontError::InvalidFont);
    }
    FontStore::from_bytes(data, index)
}

/// Whether `data` is a font file this crate reads: an sfnt, or WOFF 1.
pub fn is_font(data: &[u8]) -> bool {
    taken(data.to_vec(), 0).is_ok()
}

impl super::FontCollection {
    /// This collection with `document`'s faces over the system's: what
    /// a document's layout measures with and its display list is drawn
    /// in. Shares everything else with this collection.
    pub fn with_document(&self, document: Arc<DocumentFaces>) -> Self {
        let mut fonts = self.clone();
        fonts.document = Some(document);
        fonts
    }

    /// The document's faces, when it has its own.
    pub fn document(&self) -> Option<&Arc<DocumentFaces>> {
        self.document.as_ref()
    }

    /// Face `index` of the document's has come: `data`, a font file, or
    /// a WOFF 1 one. Says whether it is a font; a face that is not is
    /// failed.
    pub fn face_arrived(&self, index: usize, data: Vec<u8>) -> Result<(), FontError> {
        self.face_arrived_at(index, data, 0)
    }

    /// [`FontCollection::face_arrived`] with the face at `face_index` of
    /// a collection file.
    pub fn face_arrived_at(
        &self,
        index: usize,
        data: Vec<u8>,
        face_index: u32,
    ) -> Result<(), FontError> {
        let Some(document) = &self.document else {
            return Err(FontError::NoFontFound);
        };
        let store = match taken(data, face_index) {
            Ok(store) => store,
            Err(error) => {
                document.failed(index);
                return Err(error);
            }
        };
        let lent = lend(&self.faces, store);
        if let Some(web) = document.lock().get_mut(index) {
            web.state = FaceState::Loaded;
            web.data = Some(lent);
            web.others.clear();
        }
        document.forget();
        Ok(())
    }

    /// The font for `request` with the document's faces first.
    pub(crate) fn document_font(
        &self,
        document: &DocumentFaces,
        request: &FontRequest<'_>,
    ) -> Font {
        if let Some(font) = document.chosen.get(request) {
            return font;
        }
        let mut font = None;
        let mut links = Vec::new();
        for family in faces::families(request.families) {
            let own = font.is_some();
            // A generic family is never a document's: only a name, the
            // generic's keyword quoted among them, is.
            let found = match &family {
                Family::Name(name) => {
                    document.family_font(name, request, &self.faces, own, &mut links)
                }
                Family::Generic(_) => None,
            };
            if own {
                if found.is_none()
                    && let Some(next) = self.faces.family_font(&family, request)
                {
                    links.push(Link {
                        font: Some(next),
                        pending: 0,
                        ranges: Arc::from([(0, u32::MAX)]),
                        spare: true,
                    });
                }
                continue;
            }
            match found {
                // The page's own: the families after it are for what it
                // lacks.
                Some(Some(found)) => font = Some(found),
                // Not had yet, or for some code points only: the next
                // family stands in.
                Some(None) => {}
                None => {
                    font = self.faces.family_font(&family, request);
                    if font.is_some() {
                        break;
                    }
                }
            }
        }
        let mut font = font.unwrap_or_else(|| self.faces.fallback_font(request));
        if !links.is_empty() {
            font.chain = self.faces.chain(links.into(), 0);
        }
        document.chosen.keep(request, font);
        font
    }

    /// The data of the system's face whose full name or PostScript name
    /// is `name` (any case), and its index in its file: what `local()`
    /// names (CSS Fonts 4 section 4.3). `None` for a name no face has.
    pub fn local_face(&self, name: &str) -> Option<(Vec<u8>, u32)> {
        let db = self.faces.database()?;
        let wanted = name.to_lowercase();
        // A face's full name starts with its family's name, its
        // PostScript name with that name without spaces; its names are
        // read only for those that could be it.
        let candidates = db.faces().filter(|face| {
            face.post_script_name.to_lowercase() == wanted
                || face.families.iter().any(|(family, _)| {
                    let family = family.to_lowercase();
                    wanted.starts_with(&family) || wanted.starts_with(&family.replace(' ', ""))
                })
        });
        for face in candidates {
            let found = db.with_face_data(face.id, |data, index| {
                let parsed = ttf_parser::Face::parse(data, index).ok()?;
                let named = parsed.names().into_iter().any(|entry| {
                    matches!(
                        entry.name_id,
                        ttf_parser::name_id::FULL_NAME | ttf_parser::name_id::POST_SCRIPT_NAME
                    ) && entry
                        .to_string()
                        .is_some_and(|text| text.to_lowercase() == wanted)
                });
                named.then(|| (data.to_vec(), index))
            });
            if let Some(Some(found)) = found {
                return Some(found);
            }
        }
        None
    }

    /// The links of `font`'s chain, when it has one.
    pub(crate) fn chain_of(&self, font: Font) -> Option<Arc<[Link]>> {
        if font.chain == 0 {
            return None;
        }
        self.faces.links(font.chain)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::FontCollection;

    fn rule(family: &str, weight: (u16, u16), slant: Slant) -> FaceRule {
        FaceRule {
            family: family.into(),
            weight,
            slant: match slant {
                Slant::Normal => FaceSlant::NORMAL,
                Slant::Italic => FaceSlant::Italic,
                Slant::Oblique(a) => FaceSlant::Oblique(a, a),
            },
            auto: Auto::NONE,
            ..FaceRule::default()
        }
    }

    /// Weights from 100 to 900, 400 its default, and slants from -10 to
    /// 0; the glyphs of "slant" alone.
    const VARIABLE: &[u8] = include_bytes!(
        "../../engine/tests/wpt/css/css-fonts/variations/resources/Inter.var.subset.ttf"
    );
    /// The same without axes.
    const FLAT: &[u8] = include_bytes!(
        "../../engine/tests/wpt/css/css-fonts/variations/resources/Inter.no-var.subset.ttf"
    );

    /// A page's fonts with `rule`'s face, whose file is `file`.
    fn page(file: &[u8], rule: FaceRule) -> FontCollection {
        let fonts = FontCollection::from_bytes(crate::TEST_FONT.to_vec(), 0).expect("parses");
        let document = Arc::new(DocumentFaces::new(vec![rule]));
        let fonts = fonts.with_document(document);
        fonts.face_arrived(0, file.to_vec()).expect("a font");
        fonts
    }

    /// [`FLAT`] with boxes of 60000 units, more than 16 bits count, no
    /// `GPOS`, and a map of "slant", a space and U+0301; behind the 24
    /// bytes the fuzz target asks for it by.
    const HEIGHT_WRAPS: &[u8] = include_bytes!("../../../fuzz/seeds/fonts/height-wraps");

    #[test]
    fn marks_on_a_box_taller_than_16_bits_have_a_place() {
        let fonts = page(&HEIGHT_WRAPS[24..], rule("V", (400, 400), Slant::Normal));
        let font = fonts.font(&request("V", 400, Slant::Normal));
        for text in ["slant \u{301}", "s\u{301}l\u{301}ant"] {
            assert!(fonts.measure_in(font, text, 16.0).is_finite());
            let glyphs = fonts.shape_in(font, text, 16.0);
            assert_eq!(glyphs.len(), text.chars().count());
            for (_, glyph) in glyphs {
                assert!(glyph.x.is_finite() && glyph.y.is_finite());
            }
        }
    }

    /// The width of "slant" at 200 pixels in `font`, before hinting, and
    /// the darkness of its letters.
    fn drawn(fonts: &FontCollection, font: Font) -> (f32, u64) {
        let face = fonts.face(font.face);
        let width = |c| face.unhinted_advance(c, 200.0).expect("a glyph");
        let ink = |glyph: crate::ShapedGlyph| {
            let mask = crate::rasterize_glyph(face.glyph_font(), glyph.glyph_id, 200.0);
            mask.coverage.iter().map(|&a| u64::from(a)).sum::<u64>() / 255
        };
        (
            "slant".chars().map(width).sum(),
            face.shape("slant", 200.0).into_iter().map(ink).sum(),
        )
    }

    fn near(a: f32, b: f32) -> bool {
        (a - b).abs() < 1.0
    }

    #[test]
    fn one_file_gives_every_weight_it_has() {
        let any = FaceRule {
            auto: Auto::default(),
            ..rule("V", (400, 400), Slant::Normal)
        };
        // The widths and darknesses the reference browser gives.
        let known = [
            (100, 433.25, 0),
            (400, 454.55, 19_071),
            (700, 484.88, 0),
            (900, 505.13, 38_857),
        ];
        for rule in [any, rule("V", (100, 900), Slant::Normal)] {
            let fonts = page(VARIABLE, rule);
            let mut faces = Vec::new();
            let mut last = 0;
            for (weight, width, ink) in known {
                let font = fonts.font(&request("V", weight, Slant::Normal));
                assert!(!font.bold, "{weight} is the file's own");
                assert!(!faces.contains(&font.face), "{weight} is a face of its own");
                faces.push(font.face);
                let (w, dark) = drawn(&fonts, font);
                assert!(near(w, width), "{weight}: {w}, not {width}");
                assert!(dark > last, "{weight} is darker than the lighter");
                assert!(
                    ink == 0 || dark.abs_diff(ink) < ink / 20,
                    "{weight}: {dark}"
                );
                last = dark;
                // The same again is the same face.
                assert_eq!(fonts.font(&request("V", weight, Slant::Normal)), font);
            }
        }
    }

    #[test]
    fn a_weight_stays_within_the_rule_and_drawing_makes_up_the_rest() {
        let at = |rule: FaceRule, weight| {
            let fonts = page(VARIABLE, rule);
            let font = fonts.font(&request("V", weight, Slant::Normal));
            (drawn(&fonts, font).0, font.bold)
        };
        let narrow = || rule("V", (300, 500), Slant::Normal);
        let five = at(narrow(), 500);
        assert!(!five.1);
        assert_eq!(at(narrow(), 900), (five.0, true));
        assert_eq!(at(narrow(), 100), at(narrow(), 300));
        // One weight is that one, whatever is asked for.
        let seven = || rule("V", (700, 700), Slant::Normal);
        let (width, bold) = at(seven(), 400);
        assert!(near(width, 484.88) && !bold);
        assert_eq!(at(seven(), 900), (width, false));
        // A file of one weight: as its rule says it is.
        let flat = |rule: FaceRule| {
            let fonts = page(FLAT, rule);
            fonts.font(&request("V", 900, Slant::Normal)).bold
        };
        assert!(!flat(rule("V", (100, 900), Slant::Normal)));
        assert!(flat(rule("V", (400, 400), Slant::Normal)));
        assert!(flat(FaceRule {
            auto: Auto::default(),
            ..rule("V", (400, 400), Slant::Normal)
        }));
    }

    #[test]
    fn settings_beat_the_weight_and_the_elements_beat_the_rules() {
        let heavy = FaceRule {
            variations: vec![(*b"wght", 900.0)],
            ..rule("V", (100, 900), Slant::Normal)
        };
        let fonts = page(VARIABLE, heavy);
        let width = |variations: &[([u8; 4], f32)]| {
            let request = FontRequest {
                variations,
                ..request("V", 400, Slant::Normal)
            };
            drawn(&fonts, fonts.font(&request)).0
        };
        assert!(near(width(&[]), 505.13));
        assert!(near(width(&[(*b"wght", 100.0)]), 433.25));
        // Kept on the axis; one the file lacks is nothing.
        assert!(near(width(&[(*b"wght", -5.0)]), 433.25));
        assert!(near(width(&[(*b"abcd", 5.0)]), 505.13));
    }

    #[test]
    fn a_slant_is_the_axiss_and_past_the_rules_is_drawn() {
        /// How far the top of the "l" is to the right of its foot.
        fn lean(fonts: &FontCollection, font: Font) -> f32 {
            let face = fonts.face(font.face);
            let id = face.shape("l", 200.0)[0].glyph_id;
            let curves = crate::glyph_outline(face.glyph_font(), id, 200.0).expect("an outline");
            let mut points: Vec<(f32, f32)> = Vec::new();
            for curve in curves {
                match curve {
                    crate::Curve::Line(a, b) => points.extend([a, b]),
                    _ => panic!("the l is straight"),
                }
            }
            let left = |top: bool| {
                let level = points.iter().map(|p| p.1).fold(0.0, f32::min);
                let at = |p: &&(f32, f32)| (p.1 < level / 2.0) == top;
                points
                    .iter()
                    .filter(at)
                    .map(|p| p.0)
                    .fold(f32::MAX, f32::min)
            };
            left(true) - left(false)
        }
        let given = |slant: FaceSlant, auto: bool, asked: Slant| {
            let fonts = page(
                VARIABLE,
                FaceRule {
                    slant,
                    auto: Auto {
                        slant: auto,
                        ..Auto::NONE
                    },
                    ..rule("V", (100, 900), Slant::Normal)
                },
            );
            let font = fonts.font(&request("V", 400, asked));
            (lean(&fonts, font), font.slanted)
        };
        let upright = FaceSlant::NORMAL;
        let (full, made_up) = given(upright, true, Slant::Italic);
        assert!(full > 15.0 && !made_up, "{full}");
        assert_eq!(given(upright, true, Slant::Normal), (0.0, false));
        let (half, _) = given(upright, true, Slant::Oblique(5.0));
        assert!(half > full * 0.4 && half < full * 0.6, "{half} of {full}");
        assert_eq!(given(upright, true, Slant::Oblique(-20.0)), (0.0, false));
        // A rule that says it is upright: drawing slants it, from 14
        // degrees on.
        assert_eq!(given(upright, false, Slant::Italic), (0.0, true));
        assert_eq!(given(upright, false, Slant::Oblique(13.0)), (0.0, false));
        assert_eq!(given(upright, false, Slant::Oblique(14.0)), (0.0, true));
        // A rule that covers less than is asked for: both.
        let some = FaceSlant::Oblique(0.0, 10.0);
        assert_eq!(given(some, false, Slant::Oblique(10.0)), (full, false));
        assert_eq!(given(some, false, Slant::Oblique(20.0)), (full, true));
        // An italic face is one for upright text too.
        assert_eq!(
            given(FaceSlant::Italic, false, Slant::Normal),
            (full, false)
        );
    }

    #[test]
    fn a_text_needs_the_faces_of_its_style_that_hold_any_of_it() {
        let latin = vec![(0, 0x7F)];
        let cyrillic = vec![(0x400, 0x4FF)];
        let face = |family, weight, slant, ranges: &Vec<_>| FaceRule {
            ranges: ranges.clone(),
            ..rule(family, (weight, weight), slant)
        };
        let rules = [
            face("r", 400, Slant::Normal, &latin),
            face("r", 400, Slant::Normal, &cyrillic),
            face("r", 700, Slant::Normal, &latin),
            face("r", 700, Slant::Normal, &cyrillic),
            face("r", 400, Slant::Italic, &latin),
            face("q", 400, Slant::Normal, &Vec::new()),
            face("q", 400, Slant::Normal, &Vec::new()),
        ];
        let of = |families, weight, slant, text| {
            matching_faces(&rules, &request(families, weight, slant), text)
        };
        let plain = |families, text| of(families, 400, Slant::Normal, text);
        // As the reference browser's `document.fonts.load()` answers.
        assert_eq!(plain("r", " "), [0]);
        assert_eq!(plain("r", "\u{416}"), [1]);
        assert_eq!(plain("r", "a\u{416}"), [0, 1]);
        assert_eq!(plain("r", ""), []);
        assert_eq!(plain("q", ""), []);
        assert_eq!(plain("r", "\u{4E00}"), []);
        assert_eq!(of("r", 600, Slant::Normal, "a"), [2]);
        assert_eq!(of("r", 500, Slant::Normal, "a"), [0]);
        assert_eq!(of("r", 400, Slant::Italic, "a"), [4]);
        assert_eq!(of("r", 400, Slant::Oblique(5.0), "a"), [0]);
        assert_eq!(plain("q", "a"), [5, 6]);
        assert_eq!(plain("nothing, R, q", "a"), [0, 5, 6]);
        assert_eq!(plain("serif", "a"), []);
    }

    #[test]
    fn what_a_web_font_lacks_is_drawn_in_the_next_that_has_it() {
        let mono = || rule("Mono", (400, 400), Slant::Normal);
        let base = FontCollection::from_bytes(crate::TEST_FONT.to_vec(), 0).expect("parses");
        let document = Arc::new(DocumentFaces::new(vec![
            rule("V", (100, 900), Slant::Normal),
            mono(),
        ]));
        let fonts = base.with_document(document.clone());
        fonts.face_arrived(0, FLAT.to_vec()).expect("a font");
        let faces = |families: &str, text: &str| {
            let font = fonts.font(&request(families, 400, Slant::Normal));
            let mut runs = Vec::new();
            fonts.for_each_face_run(font, text, |range, id, _| runs.push((range, id)));
            (font.face, runs)
        };
        let first = FaceId(0);
        // The primary font has the arrow, the "o" and the capital; a
        // space and a mark stay with what they follow.
        let (v, runs) = faces("V", "slant\u{2192} o\u{301}sX");
        assert_ne!(v, first);
        assert_eq!(
            runs,
            [(0..5, v), (5..12, first), (12..13, v), (13..14, first)]
        );
        let (_, runs) = faces("V", "sl\u{301}ant");
        assert_eq!(runs, [(0..7, v)]);
        // A private code point means nothing in another font.
        let (_, runs) = faces("V", "s\u{E000}l");
        assert_eq!(runs, [(0..1, v), (1..4, v), (4..5, v)]);
        // The family listed next comes first, asked for only by a text
        // that needs it.
        assert_eq!(document.wanted(), Vec::<usize>::new());
        assert_eq!(faces("V, Mono", "slant").1, [(0..5, v)]);
        assert_eq!(document.wanted(), Vec::<usize>::new());
        assert_eq!(faces("V, Mono", "so").1, [(0..1, v), (1..2, first)]);
        assert_eq!(document.wanted(), [1]);
        fonts
            .face_arrived(1, crate::TEST_MONO_FONT.to_vec())
            .expect("a font");
        let (_, runs) = faces("V, Mono", "so");
        assert_eq!(runs[0], (0..1, v));
        assert!(runs[1].1 != first && runs[1].1 != v, "{runs:?}");
    }

    #[test]
    fn a_files_faces_are_bounded_and_the_nearest_stands_in() {
        let fonts = page(VARIABLE, rule("V", (100, 900), Slant::Normal));
        let at = |n: usize| {
            let axes = [(*b"wght", 100.0 + n as f32)];
            fonts.font(&FontRequest {
                variations: &axes,
                ..request("V", 400, Slant::Normal)
            })
        };
        let made: Vec<Font> = (0..MAX_VALUES).map(at).collect();
        let mut faces: Vec<FaceId> = made.iter().map(|font| font.face).collect();
        faces.sort_by_key(|id| id.0);
        faces.dedup();
        assert_eq!(faces.len(), MAX_VALUES);
        // Past the bound: the nearest there is, the file's own among them.
        assert_eq!(at(MAX_VALUES + 5).face, made[MAX_VALUES - 1].face);
        let own = fonts.font(&request("V", 400, Slant::Normal)).face;
        assert_eq!(at(299).face, own);
        assert_eq!(at(3).face, made[3].face);
    }

    /// Where the table `tag` of [`VARIABLE`] lies.
    fn table(tag: &[u8; 4]) -> std::ops::Range<usize> {
        let count = usize::from(u16::from_be_bytes([VARIABLE[4], VARIABLE[5]]));
        let record = (0..count)
            .map(|n| 12 + n * 16)
            .find(|&at| &VARIABLE[at..at + 4] == tag)
            .expect("the table");
        let word =
            |at: usize| u32::from_be_bytes(VARIABLE[at..at + 4].try_into().expect("four")) as usize;
        word(record + 8)..word(record + 8) + word(record + 12)
    }

    #[test]
    fn a_character_map_that_counts_more_than_it_holds_is_no_font() {
        // As the reference browser has it. Found by the fuzz target
        // fonts: format 13 with 2^32 - 1 groups.
        let whole = table(b"cmap");
        let with = |map: &[u8]| {
            let mut file = VARIABLE.to_vec();
            file[whole.start..whole.start + map.len()].copy_from_slice(map);
            file[whole.start + map.len()..whole.end].fill(0);
            is_font(&file)
        };
        let head =
            |encoding: u8, format: u8| vec![0, 0, 0, 1, 0, 3, 0, encoding, 0, 0, 0, 12, 0, format];
        let room = whole.len() - 12;
        for format in [12, 13] {
            let groups = |count: u32| {
                let mut map = head(10, format);
                map.extend([0; 10]);
                map.extend(count.to_be_bytes());
                with(&map)
            };
            let most = (room as u32 - 16) / 12;
            assert!(groups(0) && groups(most), "{format}");
            assert!(!groups(most + 1) && !groups(u32::MAX), "{format}");
        }
        // Variation sequences: the records, then each list one names.
        let sequences = |count: u32, usual: u32, own: u32| {
            let mut map = head(5, 14);
            map.extend([0; 4]);
            map.extend(count.to_be_bytes());
            map.extend([0, 0xFE, 0]);
            map.extend(usual.to_be_bytes());
            map.extend(own.to_be_bytes());
            // At 21, a list of two.
            map.extend(2u32.to_be_bytes());
            with(&map)
        };
        assert!(sequences(0, 0, 0) && sequences(1, 0, 0) && sequences(1, 21, 21));
        assert!(!sequences(u32::MAX, 0, 0));
        // The list's count is read from the selector itself, 0x00FE00..,
        // and past the table's end.
        assert!(!sequences(1, 9, 0) && !sequences(1, 0, 10));
        assert!(!sequences(1, room as u32, 0) && !sequences(1, 0, u32::MAX));
        assert!(is_font(VARIABLE));
    }

    #[test]
    fn a_font_with_a_broken_axis_table_is_drawn_as_it_is() {
        // Each byte of the tables the axes are read from made another:
        // whatever comes of it is a font or none.
        for tag in [b"fvar", b"HVAR"] {
            for at in table(tag) {
                for byte in [0, 0x7F, 0x80, 0xFF] {
                    let mut file = VARIABLE.to_vec();
                    file[at] = byte;
                    let base =
                        FontCollection::from_bytes(crate::TEST_FONT.to_vec(), 0).expect("parses");
                    let rules = vec![rule("V", (100, 900), Slant::Normal)];
                    let fonts = base.with_document(Arc::new(DocumentFaces::new(rules)));
                    if fonts.face_arrived(0, file).is_err() {
                        continue;
                    }
                    let font = fonts.font(&request("V", 650, Slant::Oblique(7.0)));
                    assert!(fonts.measure_in(font, "slant", 16.0).is_finite());
                }
            }
        }
        // No axis at all: the weight is made up by drawing no more than
        // the rule asks for.
        let mut file = VARIABLE.to_vec();
        let start = table(b"fvar").start;
        file[start] = 9;
        let fonts = page(&file, rule("V", (100, 900), Slant::Normal));
        let (width, _) = drawn(&fonts, fonts.font(&request("V", 900, Slant::Normal)));
        assert!(near(width, 454.55), "{width}");
    }

    fn request(families: &str, weight: u16, slant: Slant) -> FontRequest<'_> {
        FontRequest {
            families,
            weight,
            slant,
            ..FontRequest::default()
        }
    }

    #[test]
    fn a_face_is_asked_for_when_matched_and_stood_in_for_until_it_comes() {
        let fonts = FontCollection::from_bytes(crate::TEST_FONT.to_vec(), 0).expect("parses");
        let document = Arc::new(DocumentFaces::new(vec![
            rule("Web", (400, 400), Slant::Normal),
            rule("Web", (700, 700), Slant::Normal),
        ]));
        let fonts = fonts.with_document(document.clone());
        let regular = request("Web, serif", 400, Slant::Normal);
        assert_eq!(fonts.font(&regular), Font::default());
        assert_eq!(document.wanted(), [0]);
        assert_eq!(document.wanted(), Vec::<usize>::new(), "handed out once");
        assert_eq!(document.state(0), Some(FaceState::Loading));
        fonts
            .face_arrived(0, crate::TEST_FONT.to_vec())
            .expect("a font");
        // The choice made while it was away is made again.
        let web = fonts.font(&regular);
        assert_ne!(web.face, FaceId(0));
        assert_eq!(fonts.font(&request("web, serif", 400, Slant::Normal)), web);
        assert!(fonts.face(web.face).measure("a", 16.0) > 0.0);
        // Bold asks for the other face; not yet had, the regular one is
        // not taken in its stead: the next family is.
        let bold = fonts.font(&request("Web, serif", 700, Slant::Normal));
        assert_eq!(bold.face, FaceId(0));
        assert_eq!(document.wanted(), [1]);
        // What is no font fails, and is passed over.
        assert!(fonts.face_arrived(1, b"not a font".to_vec()).is_err());
        assert_eq!(document.state(1), Some(FaceState::Failed));
        let bold = fonts.font(&request("Web", 700, Slant::Normal));
        assert_eq!((bold.face, bold.bold), (web.face, true));
        // The registry lends the face: gone with the document.
        let id = web.face;
        drop(fonts);
        drop(document);
        let base = FontCollection::from_bytes(crate::TEST_FONT.to_vec(), 0).expect("parses");
        assert!(base.faces.loaded(id).is_none());
    }

    #[test]
    fn a_choice_asked_for_again_is_still_its_documents() {
        // Asked for twice, a choice is the thread's last; what changes
        // after is still seen.
        let base = FontCollection::from_bytes(crate::TEST_FONT.to_vec(), 0).expect("parses");
        let faces = || {
            Arc::new(DocumentFaces::new(vec![rule(
                "Web",
                (400, 400),
                Slant::Normal,
            )]))
        };
        let (one, two) = (base.with_document(faces()), base.with_document(faces()));
        let regular = request("Web, serif", 400, Slant::Normal);
        let twice = |fonts: &FontCollection| {
            fonts.font(&regular);
            fonts.font(&regular)
        };
        assert_eq!(twice(&one), Font::default());
        for fonts in [&one, &two] {
            fonts
                .face_arrived(0, crate::TEST_FONT.to_vec())
                .expect("a font");
        }
        let web = twice(&one);
        assert_ne!(web.face, FaceId(0));
        // Another document's face, asked for alike.
        assert_ne!(two.font(&regular).face, web.face);
        // Asked for in italic, or for another family as long.
        twice(&one);
        assert!(one.font(&request("Web, serif", 400, Slant::Italic)).slanted);
        twice(&one);
        assert_eq!(
            one.font(&request("Wex, serif", 400, Slant::Normal)),
            Font::default()
        );
    }

    #[test]
    fn a_family_of_the_documents_hides_the_systems_while_its_face_comes() {
        let path = concat!(env!("CARGO_MANIFEST_DIR"), "/fonts/DejaVuSans.ttf");
        let files = crate::FontFiles {
            primary: (path.to_owned(), 0),
            fallbacks: Vec::new(),
            faces: vec![crate::FaceRecord {
                families: vec!["Shared".into()],
                path: "elsewhere.ttf".into(),
                index: 0,
                weight: 400,
                style: 0,
                stretch: 5,
            }],
        };
        let system = FontCollection::from_files(&files).expect("read");
        assert_ne!(
            system.font(&request("Shared", 400, Slant::Normal)).face,
            FaceId(0)
        );
        let document = Arc::new(DocumentFaces::new(vec![rule(
            "Shared",
            (400, 400),
            Slant::Normal,
        )]));
        let fonts = system.with_document(document);
        assert_eq!(
            fonts.font(&request("Shared", 400, Slant::Normal)).face,
            FaceId(0)
        );
    }

    #[test]
    fn a_ranged_face_draws_only_the_code_points_it_covers() {
        let fonts = FontCollection::from_bytes(crate::TEST_FONT.to_vec(), 0).expect("parses");
        let ranged = |ranges: Vec<(u32, u32)>| FaceRule {
            ranges,
            ..rule("Web", (400, 400), Slant::Normal)
        };
        let document = Arc::new(DocumentFaces::new(vec![
            ranged(vec![(0x41, 0x41)]),
            ranged(vec![(0x42, 0x42)]),
        ]));
        let fonts = fonts.with_document(document.clone());
        let regular = request("Web, serif", 400, Slant::Normal);
        let font = fonts.font(&regular);
        assert_ne!(font.chain, 0, "the faces are a chain before the fallback");
        assert_eq!(font.face, FaceId(0));
        // Nothing is asked for until a text needs it: "B" asks for the
        // second face alone.
        assert_eq!(document.wanted(), Vec::<usize>::new());
        // Nor by a line's height, whatever it is measured by.
        assert!(fonts.metrics_in(font, "AB", 16.0).ascent > 0.0);
        assert_eq!(document.wanted(), Vec::<usize>::new());
        assert!(fonts.measure_in(font, "xB", 16.0) > 0.0);
        assert_eq!(document.wanted(), [1]);
        fonts
            .face_arrived(1, crate::TEST_FONT.to_vec())
            .expect("a font");
        let font = fonts.font(&regular);
        let faces: Vec<FaceId> = fonts
            .shape_in(font, "aBc", 16.0)
            .into_iter()
            .map(|(face, _)| face)
            .collect();
        assert_eq!(faces[0], FaceId(0));
        assert_ne!(faces[1], FaceId(0), "B is in the web face");
        assert_eq!(faces[2], FaceId(0));
        // The stops and the width are the runs', in order.
        let stops = fonts.caret_stops_in(font, "aBc", 16.0);
        assert_eq!(stops.len(), 4);
        assert!((stops[3] - fonts.measure_in(font, "aBc", 16.0)).abs() < 0.01);
        // A face for every code point ends the chain: what comes after
        // it in the family is not reached.
        let document = Arc::new(DocumentFaces::new(vec![
            ranged(vec![(0x41, 0x41)]),
            rule("Web", (400, 400), Slant::Normal),
        ]));
        let fonts = fonts.with_document(document);
        fonts
            .face_arrived(1, crate::TEST_FONT.to_vec())
            .expect("a font");
        let font = fonts.font(&regular);
        assert_eq!(font.chain, 0);
        assert_ne!(font.face, FaceId(0));
    }

    #[test]
    fn a_generic_family_is_never_the_documents_but_its_name_quoted_is() {
        let fonts = FontCollection::from_bytes(crate::TEST_FONT.to_vec(), 0).expect("parses");
        let document = Arc::new(DocumentFaces::new(vec![rule(
            "serif",
            (400, 400),
            Slant::Normal,
        )]));
        let fonts = fonts.with_document(document.clone());
        fonts
            .face_arrived(0, crate::TEST_FONT.to_vec())
            .expect("a font");
        assert_eq!(
            fonts.font(&request("serif", 400, Slant::Normal)).face,
            FaceId(0)
        );
        assert_ne!(
            fonts.font(&request("\"serif\"", 400, Slant::Normal)).face,
            FaceId(0)
        );
        let names: Vec<faces::Family<'_>> =
            faces::families("\"a\\\"b\", Times New Roman, MONOSPACE, \"x\\a y\"").collect();
        assert_eq!(
            names,
            [
                Family::Name("a\"b".into()),
                Family::Name("Times New Roman".into()),
                Family::Generic("monospace"),
                Family::Name("x\ny".into()),
            ]
        );
    }

    #[test]
    fn a_local_face_is_found_by_its_full_name() {
        let path = concat!(env!("CARGO_MANIFEST_DIR"), "/fonts/DejaVuSans.ttf");
        let files = crate::FontFiles {
            primary: (path.to_owned(), 0),
            fallbacks: Vec::new(),
            faces: vec![crate::FaceRecord {
                families: vec!["DejaVu Sans".into()],
                path: path.into(),
                index: 0,
                weight: 400,
                style: 0,
                stretch: 5,
            }],
        };
        let system = FontCollection::from_files(&files).expect("read");
        let (data, index) = system.local_face("dejavu sans").expect("its full name");
        assert_eq!((data.len(), index), (crate::TEST_FONT.len(), 0));
        assert!(
            system.local_face("DejaVuSans").is_some(),
            "its PostScript name"
        );
        assert!(system.local_face("DejaVu Sans Bold").is_none());
        assert!(system.local_face("Nothing").is_none());
    }

    #[test]
    fn faces_match_by_width_then_slant_then_weight() {
        let rules = [
            rule("a", (100, 100), Slant::Normal),
            rule("a", (300, 300), Slant::Normal),
            rule("a", (450, 450), Slant::Normal),
            rule("a", (600, 900), Slant::Normal),
            rule("a", (400, 400), Slant::Italic),
            rule("a", (400, 400), Slant::Oblique(10.0)),
        ];
        let pick = |weight: u16, slant: Slant| {
            let all: Vec<usize> = (0..rules.len()).collect();
            best_match(&all, |n| &rules[n], &request("a", weight, slant))
        };
        assert_eq!(pick(450, Slant::Normal), Some(2));
        assert_eq!(pick(400, Slant::Normal), Some(2), "up to 500 first");
        assert_eq!(pick(500, Slant::Normal), Some(2), "then lighter");
        assert_eq!(pick(200, Slant::Normal), Some(0), "lighter first under 400");
        assert_eq!(pick(550, Slant::Normal), Some(3), "heavier first over 500");
        assert_eq!(pick(1000, Slant::Normal), Some(3));
        assert_eq!(pick(400, Slant::Italic), Some(4));
        assert_eq!(pick(400, Slant::Oblique(5.0)), Some(5));
        let wide = [
            FaceRule {
                stretch: (50.0, 75.0),
                ..rule("a", (400, 400), Slant::Normal)
            },
            FaceRule {
                stretch: (125.0, 150.0),
                ..rule("a", (400, 400), Slant::Normal)
            },
        ];
        let width = |stretch: f32| {
            best_match(
                &[0, 1],
                |n| &wide[n],
                &FontRequest {
                    stretch,
                    ..request("a", 400, Slant::Normal)
                },
            )
        };
        assert_eq!(width(100.0), Some(0), "narrower first at normal");
        assert_eq!(width(110.0), Some(1), "wider first past normal");
    }

    #[test]
    fn slants_match_in_the_reference_browsers_order() {
        // The descriptors each style prefers, best first (WPT's
        // css-fonts/variations/at-font-face-font-matching.html).
        let face = |text: &str| -> FaceSlant {
            let angles: Vec<f32> = text
                .split(' ')
                .skip(1)
                .map(|a| a.trim_end_matches("deg").parse().unwrap())
                .collect();
            match (text, angles.as_slice()) {
                ("normal", _) => FaceSlant::NORMAL,
                ("italic", _) => FaceSlant::Italic,
                (_, [a]) => FaceSlant::Oblique(*a, *a),
                (_, [a, b]) => FaceSlant::Oblique(*a, *b),
                _ => unreachable!(),
            }
        };
        let cases: [(Slant, &[&str]); 9] = [
            (
                Slant::Normal,
                &[
                    "normal",
                    "oblique 10deg 40deg",
                    "oblique 20deg 30deg",
                    "oblique -50deg -20deg",
                    "oblique -40deg -30deg",
                ],
            ),
            (
                Slant::Italic,
                &[
                    "italic",
                    "oblique 20deg",
                    "oblique 30deg 60deg",
                    "oblique 40deg 50deg",
                    "oblique 5deg 10deg",
                    "oblique 5deg",
                    "normal",
                    "oblique -60deg -30deg",
                    "oblique -50deg -40deg",
                ],
            ),
            (
                Slant::Oblique(20.0),
                &[
                    "oblique 20deg",
                    "oblique 30deg 60deg",
                    "oblique 40deg 50deg",
                    "oblique 10deg",
                    "oblique 0deg",
                    "oblique -50deg -20deg",
                    "oblique -40deg -30deg",
                    "italic",
                ],
            ),
            (
                Slant::Oblique(21.0),
                &[
                    "oblique 21deg",
                    "oblique 30deg 60deg",
                    "oblique 40deg 50deg",
                    "oblique 20deg",
                    "oblique 10deg",
                    "oblique 0deg",
                    "oblique -50deg -20deg",
                    "oblique -40deg -30deg",
                    "italic",
                ],
            ),
            (
                Slant::Oblique(10.0),
                &[
                    "oblique 10deg",
                    "oblique 5deg",
                    "oblique 15deg 20deg",
                    "oblique 30deg 60deg",
                    "oblique 40deg 50deg",
                    "oblique 0deg",
                    "oblique -50deg -20deg",
                    "oblique -40deg -30deg",
                    "italic",
                ],
            ),
            (
                Slant::Normal,
                &[
                    "oblique 0deg",
                    "oblique 5deg",
                    "oblique 15deg 20deg",
                    "oblique 30deg 60deg",
                    "oblique 40deg 50deg",
                    "oblique -50deg -20deg",
                    "oblique -40deg -30deg",
                    "italic",
                ],
            ),
            (
                Slant::Oblique(-10.0),
                &[
                    "oblique -10deg",
                    "oblique -5deg",
                    "oblique -1deg 0deg",
                    "oblique -20deg -15deg",
                    "oblique -60deg -30deg",
                    "oblique -50deg -40deg",
                    "oblique 0deg 10deg",
                    "oblique 40deg 50deg",
                    "italic",
                ],
            ),
            (
                Slant::Oblique(-20.0),
                &[
                    "oblique -20deg",
                    "oblique -60deg -40deg",
                    "oblique -10deg",
                    "oblique 0deg",
                    "oblique 30deg 60deg",
                    "oblique 40deg 50deg",
                    "italic",
                ],
            ),
            (
                Slant::Oblique(-21.0),
                &[
                    "oblique -21deg",
                    "oblique -60deg -40deg",
                    "oblique -10deg",
                    "oblique 0deg",
                    "oblique 30deg 60deg",
                    "oblique 40deg 50deg",
                    "italic",
                ],
            ),
        ];
        for (asked, order) in cases {
            for pair in order.windows(2) {
                let rules = [
                    FaceRule {
                        slant: face(pair[0]),
                        ..FaceRule::default()
                    },
                    FaceRule {
                        slant: face(pair[1]),
                        ..FaceRule::default()
                    },
                ];
                let request = FontRequest {
                    slant: asked,
                    ..FontRequest::default()
                };
                for candidates in [[0, 1], [1, 0]] {
                    assert_eq!(
                        best_match(&candidates, |n| &rules[n], &request),
                        Some(0),
                        "{asked:?} prefers {} over {}",
                        pair[0],
                        pair[1]
                    );
                }
            }
        }
    }
}
