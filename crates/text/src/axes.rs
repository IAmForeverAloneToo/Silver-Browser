//! The axes of a font file that holds a family's weights, widths and
//! slants in one (OpenType's `fvar`; CSS Fonts 4 section 7): what they
//! are, what a face is set to for a request, and the outlines at that.
//! A face at other values is a [`super::FontStore`] of its own, with a
//! number of its own, so that what measures, shapes and draws it, and
//! what each of them keeps, cannot take one for another. The bytes are
//! shared.

use std::sync::Arc;

use ab_glyph::VariableFont as _;

use super::FontError;

/// The most axes a file may have to be set: past it, as with an `avar`
/// that is not one, the file is drawn as it is. The library's own bound
/// is one more.
const MAX_AXES: usize = 63;

/// One axis.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Axis {
    pub(crate) tag: [u8; 4],
    pub(crate) min: f32,
    pub(crate) default: f32,
    pub(crate) max: f32,
}

/// The axes `face` can be set along, each tag once; none for a file of
/// one face.
pub(crate) fn axes_of(face: &ttf_parser::Face<'_>) -> Arc<[Axis]> {
    let count = usize::from(face.variation_axes().len());
    let avar = face
        .raw_face()
        .table(ttf_parser::Tag::from_bytes(b"avar"))
        .is_none_or(|table| maps_whole(table, count));
    if count > MAX_AXES || !avar {
        return Arc::from([]);
    }
    let mut axes: Vec<Axis> = Vec::new();
    for axis in face.variation_axes() {
        let tag = axis.tag.to_bytes();
        if axes.iter().all(|known| known.tag != tag) {
            axes.push(Axis {
                tag,
                min: axis.min_value,
                default: axis.def_value,
                max: axis.max_value,
            });
        }
    }
    axes.into()
}

/// Whether an `avar` table maps each of `count` axes from -1 to 1 onto
/// the same, rising, as OpenType has it. The library adds and takes away
/// in 16 bits by the maps as they are, which any other could overflow.
fn maps_whole(table: &[u8], count: usize) -> bool {
    const ONE: i16 = 1 << 14;
    let word = |at: usize| -> Option<i16> {
        Some(i16::from_be_bytes(table.get(at..at + 2)?.try_into().ok()?))
    };
    let read = || -> Option<bool> {
        if (word(0)?, word(2)?) != (1, 0) || usize::from(word(6)? as u16) != count {
            return Some(false);
        }
        let mut at = 8;
        for _ in 0..count {
            let pairs = usize::from(word(at)? as u16);
            at += 2;
            let mut last: Option<(i16, i16)> = None;
            for n in 0..pairs {
                let (from, to) = (word(at)?, word(at + 2)?);
                at += 4;
                let whole = match last {
                    None => (from, to) == (-ONE, -ONE),
                    Some((f, t)) => from > f && to >= t,
                };
                if !whole || (n + 1 == pairs && (from, to) != (ONE, ONE)) {
                    return Some(false);
                }
                last = Some((from, to));
            }
        }
        Some(true)
    };
    read().unwrap_or(false)
}

/// What a face's axes are set to: those not at their default, in the
/// file's order, each value one of the axis's. The bits of the numbers,
/// so that it can be a key.
#[derive(Debug, Clone, Default, PartialEq, Eq, Hash)]
pub(crate) struct Values(Vec<([u8; 4], u32)>);

impl Values {
    /// `axes` set as `wanted` says, a later setting of a tag over an
    /// earlier one; a tag no axis has and a value that is no number are
    /// passed over.
    pub(crate) fn of(axes: &[Axis], wanted: &[([u8; 4], f32)]) -> Values {
        let set = |axis: &Axis| {
            let (_, value) = wanted
                .iter()
                .rev()
                .find(|(tag, value)| *tag == axis.tag && value.is_finite())?;
            // The least is no more than the most: `fvar` is read so.
            let value = value.max(axis.min).min(axis.max);
            (value != axis.default).then_some((axis.tag, value.to_bits()))
        };
        Values(axes.iter().filter_map(set).collect())
    }

    /// Whether the face is as its file has it.
    pub(crate) fn is_default(&self) -> bool {
        self.0.is_empty()
    }

    /// The tags and values.
    pub(crate) fn iter(&self) -> impl Iterator<Item = ([u8; 4], f32)> + '_ {
        self.0
            .iter()
            .map(|&(tag, bits)| (tag, f32::from_bits(bits)))
    }

    /// How far it is from `other` along `axes`, each axis's length 1.
    pub(crate) fn distance(&self, other: &Values, axes: &[Axis]) -> f32 {
        let at = |values: &Values, axis: &Axis| {
            values
                .iter()
                .find(|(tag, _)| *tag == axis.tag)
                .map_or(axis.default, |(_, value)| value)
        };
        axes.iter()
            .filter(|axis| axis.max > axis.min)
            .map(|axis| (at(self, axis) - at(other, axis)).abs() / (axis.max - axis.min))
            .sum()
    }
}

/// The face the glyphs are outlined with, borrowing the bytes.
type Outlines<'a> = ab_glyph::FontRef<'a>;

self_cell::self_cell!(
    /// A font's bytes, shared with its shaping face, and the face its
    /// glyphs are outlined with.
    struct SharedOutlines {
        owner: Arc<Vec<u8>>,
        #[covariant]
        dependent: Outlines,
    }
);

/// The outlines of the face at `index` of `bytes`, its axes set to
/// `values`.
pub(crate) fn outlines(
    bytes: &Arc<Vec<u8>>,
    index: u32,
    values: &Values,
) -> Result<ab_glyph::FontArc, FontError> {
    let shared = SharedOutlines::try_new(bytes.clone(), |bytes| {
        let mut font = ab_glyph::FontRef::try_from_slice_and_index(bytes, index)
            .map_err(|_| FontError::InvalidFont)?;
        for (tag, value) in values.iter() {
            font.set_variation(&tag, value);
        }
        Ok(font)
    })?;
    Ok(ab_glyph::FontArc::new(shared))
}

/// Each asked of the face that borrows the bytes.
impl ab_glyph::Font for SharedOutlines {
    fn units_per_em(&self) -> Option<f32> {
        self.borrow_dependent().units_per_em()
    }

    fn ascent_unscaled(&self) -> f32 {
        self.borrow_dependent().ascent_unscaled()
    }

    fn descent_unscaled(&self) -> f32 {
        self.borrow_dependent().descent_unscaled()
    }

    fn line_gap_unscaled(&self) -> f32 {
        self.borrow_dependent().line_gap_unscaled()
    }

    fn italic_angle(&self) -> f32 {
        self.borrow_dependent().italic_angle()
    }

    fn glyph_id(&self, c: char) -> ab_glyph::GlyphId {
        self.borrow_dependent().glyph_id(c)
    }

    fn h_advance_unscaled(&self, id: ab_glyph::GlyphId) -> f32 {
        self.borrow_dependent().h_advance_unscaled(id)
    }

    fn h_side_bearing_unscaled(&self, id: ab_glyph::GlyphId) -> f32 {
        self.borrow_dependent().h_side_bearing_unscaled(id)
    }

    fn v_advance_unscaled(&self, id: ab_glyph::GlyphId) -> f32 {
        self.borrow_dependent().v_advance_unscaled(id)
    }

    fn v_side_bearing_unscaled(&self, id: ab_glyph::GlyphId) -> f32 {
        self.borrow_dependent().v_side_bearing_unscaled(id)
    }

    fn kern_unscaled(&self, first: ab_glyph::GlyphId, second: ab_glyph::GlyphId) -> f32 {
        self.borrow_dependent().kern_unscaled(first, second)
    }

    fn outline(&self, id: ab_glyph::GlyphId) -> Option<ab_glyph::Outline> {
        self.borrow_dependent().outline(id)
    }

    fn glyph_count(&self) -> usize {
        self.borrow_dependent().glyph_count()
    }

    fn codepoint_ids(&self) -> ab_glyph::CodepointIdIter<'_> {
        self.borrow_dependent().codepoint_ids()
    }

    fn glyph_raster_image2(
        &self,
        id: ab_glyph::GlyphId,
        pixel_size: u16,
    ) -> Option<ab_glyph::v2::GlyphImage<'_>> {
        self.borrow_dependent().glyph_raster_image2(id, pixel_size)
    }

    fn glyph_svg_image(&self, id: ab_glyph::GlyphId) -> Option<ab_glyph::GlyphSvg<'_>> {
        self.borrow_dependent().glyph_svg_image(id)
    }

    fn font_data(&self) -> &[u8] {
        self.borrow_dependent().font_data()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const WGHT: Axis = Axis {
        tag: *b"wght",
        min: 100.0,
        default: 400.0,
        max: 900.0,
    };
    const SLNT: Axis = Axis {
        tag: *b"slnt",
        min: -10.0,
        default: 0.0,
        max: 0.0,
    };

    fn set(wanted: &[([u8; 4], f32)]) -> Vec<([u8; 4], f32)> {
        Values::of(&[WGHT, SLNT], wanted).iter().collect()
    }

    #[test]
    fn values_stay_on_the_axis_and_the_last_of_a_tag_counts() {
        assert_eq!(set(&[(*b"wght", 5000.0)]), [(*b"wght", 900.0)]);
        assert_eq!(set(&[(*b"wght", -5.0)]), [(*b"wght", 100.0)]);
        assert_eq!(
            set(&[(*b"slnt", -5.0), (*b"wght", 200.0), (*b"wght", 800.0)]),
            [(*b"wght", 800.0), (*b"slnt", -5.0)]
        );
        // The default is what the file has: no face of its own.
        assert_eq!(set(&[(*b"wght", 400.0), (*b"slnt", 3.0)]), []);
        // An unknown axis, and what is no number, which leaves the last
        // that is.
        assert_eq!(set(&[(*b"abcd", 1.0)]), []);
        assert_eq!(
            set(&[(*b"wght", 700.0), (*b"wght", f32::NAN)]),
            [(*b"wght", 700.0)]
        );
    }

    #[test]
    fn the_distance_counts_every_axis_as_one_long() {
        fn far(a: &[([u8; 4], f32)], b: &[([u8; 4], f32)]) -> f32 {
            let axes = [WGHT, SLNT];
            Values::of(&axes, a).distance(&Values::of(&axes, b), &axes)
        }
        assert_eq!(far(&[], &[]), 0.0);
        assert_eq!(far(&[(*b"wght", 100.0)], &[(*b"wght", 900.0)]), 1.0);
        assert_eq!(far(&[(*b"wght", 800.0)], &[(*b"slnt", -5.0)]), 1.0);
    }

    /// An `avar` of version `major`.0 with `maps`' pairs.
    fn avar(major: i16, maps: &[&[(i16, i16)]]) -> Vec<u8> {
        let mut words = vec![major, 0, 0, maps.len() as i16];
        for map in maps {
            words.push(map.len() as i16);
            words.extend(map.iter().flat_map(|&(from, to)| [from, to]));
        }
        words.iter().flat_map(|word| word.to_be_bytes()).collect()
    }

    #[test]
    fn a_map_that_is_not_whole_is_refused() {
        const ONE: i16 = 1 << 14;
        let whole: &[(i16, i16)] = &[(-ONE, -ONE), (0, 0), (ONE / 2, ONE / 4), (ONE, ONE)];
        assert!(maps_whole(&avar(1, &[whole, &[]]), 2));
        // For another number of axes, of another version, or cut short.
        assert!(!maps_whole(&avar(1, &[whole]), 2));
        assert!(!maps_whole(&avar(2, &[whole]), 1));
        let table = avar(1, &[whole]);
        for end in 0..table.len() {
            assert!(!maps_whole(&table[..end], 1), "{end}");
        }
        // Not from end to end, not rising, and past the ends.
        for map in [
            &[(0, 0), (ONE, ONE)][..],
            &[(-ONE, -ONE), (0, 0)],
            &[(-ONE, -ONE)],
            &[(-ONE, -ONE), (0, 0), (0, 5), (ONE, ONE)],
            &[(-ONE, -ONE), (0, 9), (5, 0), (ONE, ONE)],
            &[(i16::MIN, i16::MAX), (ONE, ONE)],
            &[(-ONE, -ONE), (0, 0), (ONE, i16::MAX)],
        ] {
            assert!(!maps_whole(&avar(1, &[map]), 1), "{map:?}");
        }
    }
}
