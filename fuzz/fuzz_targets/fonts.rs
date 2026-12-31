//! A page's fonts (D54): any bytes as a font file, asked for at any
//! weight, width and slant and with any axes set, by the rule and by the
//! element, in and out of the file's range, and a line drawn in each.
//! Nothing panics; every width and every glyph's place is a number; the
//! same asked for again is the same face, as wide as it was; and a file's
//! faces stay within their bound.
//!
//! A letter larger than [`LARGE`] is painted at one weight of the four,
//! which the input says, and its line drawn at that one: painting it is
//! all in its pixels, up to 4096 on a side, each of which the fuzzer
//! counts, and a kept corpus fills with such letters (push run
//! 53030026854: 41 runs a second with 2,079 inputs, where 41 inputs had
//! 516). What is left out is the same painting at the other three; the
//! font, its measures, its places and its outlines are asked for at each.

#![no_main]
#![forbid(unsafe_code)]

use std::sync::Arc;

use libfuzzer_sys::fuzz_target;
use paint::{DisplayItem, DisplayList, Rgba8};
use render::{RenderBackend, SoftwareBackend};
use text::{
    Auto, Curve, DocumentFaces, FaceRule, FaceSlant, FontCollection, FontRequest, MAX_MASK_PIXELS,
    Slant, TEST_FONT, glyph_outline, rasterize_glyph,
};

/// The bytes that say how the font is asked for, ahead of its file.
const ASKED: usize = 24;

const TAGS: [[u8; 4]; 8] = [
    *b"wght", *b"wdth", *b"slnt", *b"ital", *b"opsz", *b"UPWD", *b"FVTT", *b"    ",
];

const TEXT: &str = "slant AVfi \u{301}\u{4E00}";

/// The frame a line is drawn in.
const FRAME: (u32, u32) = (96, 32);

/// The pixels of the box of the largest letter painted at every weight.
const LARGE: f32 = 512.0 * 512.0;

/// The weights a font is asked for at.
const WEIGHTS: [u16; 4] = [1, 400, 650, 1000];

/// The pixels of the box around an outline's points.
fn boxed(curves: &[Curve]) -> f32 {
    let (mut low, mut high) = ((f32::MAX, f32::MAX), (f32::MIN, f32::MIN));
    let mut hold = |points: &[(f32, f32)]| {
        for &(x, y) in points {
            low = (low.0.min(x), low.1.min(y));
            high = (high.0.max(x), high.1.max(y));
        }
    };
    for curve in curves {
        match *curve {
            Curve::Line(a, b) => hold(&[a, b]),
            Curve::Quad(a, b, c) => hold(&[a, b, c]),
            Curve::Cubic(a, b, c, d) => hold(&[a, b, c, d]),
        }
    }
    (high.0 - low.0).max(0.0) * (high.1 - low.1).max(0.0)
}

thread_local! {
    static FONTS: FontCollection =
        FontCollection::from_bytes(TEST_FONT.to_vec(), 0).expect("the test font");
}

fuzz_target!(|data: &[u8]| {
    let Some((asked, file)) = data.split_at_checked(ASKED) else {
        return;
    };
    let short = |at: usize| i16::from_be_bytes([asked[at], asked[at + 1]]);
    let axis = |at: usize| {
        let bits = [asked[at + 1], asked[at + 2], asked[at + 3], asked[at + 4]];
        (
            TAGS[usize::from(asked[at]) % TAGS.len()],
            f32::from_be_bytes(bits),
        )
    };
    let flags = asked[0];
    let weight = |at: usize| short(at).unsigned_abs().clamp(1, 1000);
    let (a, b) = (weight(1), weight(3));
    let angle = f32::from(asked[5] as i8);
    let rule = FaceRule {
        family: "F".into(),
        weight: (a.min(b), a.max(b)),
        slant: match flags & 1 {
            0 => FaceSlant::Oblique(0.0, angle.max(0.0)),
            _ => FaceSlant::Italic,
        },
        stretch: (75.0, 125.0),
        ranges: Vec::new(),
        auto: Auto {
            weight: flags & 2 != 0,
            slant: flags & 4 != 0,
            stretch: flags & 8 != 0,
        },
        variations: vec![axis(6)],
    };
    let settings = [axis(11), axis(16)];
    let request = |weight: u16| FontRequest {
        families: "F",
        weight,
        slant: Slant::Oblique(angle),
        stretch: f32::from(asked[21]),
        variations: &settings[..usize::from(asked[22] % 3)],
        ..FontRequest::default()
    };
    FONTS.with(|fonts| {
        let document = Arc::new(DocumentFaces::new(vec![rule]));
        let fonts = fonts.with_document(document);
        if fonts.face_arrived(0, file.to_vec()).is_err() {
            return;
        }
        // The weight a letter larger than [`LARGE`] is painted at.
        let large = WEIGHTS[usize::from(asked[23]) % WEIGHTS.len()];
        for weight in WEIGHTS {
            let font = fonts.font(&request(weight));
            let width = fonts.measure_in(font, TEXT, 16.0);
            assert!(width.is_finite());
            let _ = fonts.metrics_in(font, TEXT, 16.0);
            let face = fonts.face(font.face);
            let mut painted = true;
            for glyph in face.shape(TEXT, 16.0) {
                assert!(glyph.x.is_finite() && glyph.y.is_finite());
                let outline = glyph_outline(face.glyph_font(), glyph.glyph_id, 16.0);
                if weight != large && outline.is_some_and(|curves| boxed(&curves) > LARGE) {
                    painted = false;
                    continue;
                }
                let mask = rasterize_glyph(face.glyph_font(), glyph.glyph_id, 16.0);
                let pixels = u64::from(mask.width) * u64::from(mask.height);
                assert!(pixels <= MAX_MASK_PIXELS && mask.coverage.len() as u64 == pixels);
            }
            assert_eq!(fonts.font(&request(weight)), font);
            assert_eq!(fonts.measure_in(font, TEXT, 16.0), width);
            drop(face);
            if !painted {
                continue;
            }
            // The line as a page draws it, each glyph where shaping put it.
            let line = DisplayList {
                items: vec![DisplayItem::Text {
                    text: TEXT.into(),
                    x: 4.0,
                    y: 24.0,
                    size: 16.0,
                    color: Rgba8 {
                        r: 0,
                        g: 0,
                        b: 0,
                        a: 255,
                    },
                    font,
                }],
            };
            let mut screen = SoftwareBackend::with_fonts(fonts.clone());
            let frame = screen.rasterize(&line, FRAME.0, FRAME.1);
            assert_eq!(frame.len(), (FRAME.0 * FRAME.1 * 4) as usize);
        }
    });
});
