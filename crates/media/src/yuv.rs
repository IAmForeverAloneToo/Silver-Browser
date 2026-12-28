//! Pictures' YUV planes to RGBA: the stream's matrix (ITU-T H.273's
//! matrix coefficients) and range, chroma taken from its nearest sample.
//! 8-bit samples by a matrix are converted in integers, a row at a time:
//! a 1080p picture in floats took 76 ms, more than two pictures last
//! (2026-12-24). The rest is in floats, a pixel at a time.

use std::sync::Arc;

/// How chroma is subsampled.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Layout {
    /// Luma alone.
    I400,
    I420,
    I422,
    I444,
}

impl Layout {
    /// The chroma planes' size for a picture of `width` by `height`.
    pub(crate) fn chroma_size(self, width: u32, height: u32) -> (u32, u32) {
        match self {
            Layout::I400 => (0, 0),
            Layout::I420 => (width.div_ceil(2), height.div_ceil(2)),
            Layout::I422 => (width.div_ceil(2), height),
            Layout::I444 => (width, height),
        }
    }

    fn shifts(self) -> (u32, u32) {
        match self {
            Layout::I420 => (1, 1),
            Layout::I422 => (1, 0),
            Layout::I400 | Layout::I444 => (0, 0),
        }
    }
}

/// The samples' range.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Range {
    /// Luma from 16 to 235, chroma 16 to 240 (scaled for more bits).
    Limited,
    Full,
}

/// A matrix's luma weights of red and blue; `Identity` for planes that
/// are G, B and R themselves.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum Matrix {
    Weights { kr: f32, kb: f32 },
    Identity,
}

impl Matrix {
    /// H.273's matrix coefficients `code`; an unspecified or unknown one
    /// is BT.709's, as the reference reads AV1's.
    pub(crate) fn of(code: u32) -> Matrix {
        let (kr, kb) = match code {
            0 => return Matrix::Identity,
            4 => (0.30, 0.11),
            5 | 6 => (0.299, 0.114),
            7 => (0.212, 0.087),
            9 | 10 => (0.2627, 0.0593),
            _ => (0.2126, 0.0722),
        };
        Matrix::Weights { kr, kb }
    }
}

/// A picture's planes: 8-bit samples a byte each, more bits two bytes
/// each, little-endian.
pub(crate) struct Planes<'a> {
    pub width: u32,
    pub height: u32,
    pub layout: Layout,
    pub bits: u32,
    pub y: &'a [u8],
    pub u: &'a [u8],
    pub v: &'a [u8],
    pub y_stride: usize,
    pub c_stride: usize,
}

impl Planes<'_> {
    fn sample(&self, plane: &[u8], stride: usize, x: usize, y: usize) -> f32 {
        if self.bits > 8 {
            let at = y * stride + x * 2;
            f32::from(u16::from_le_bytes([plane[at], plane[at + 1]]))
        } else {
            f32::from(plane[y * stride + x])
        }
    }
}

/// `planes` as opaque RGBA, 8 bits a channel.
pub(crate) fn to_rgba(planes: &Planes<'_>, matrix: Matrix, range: Range) -> Arc<[u8]> {
    let len = planes.width as usize * planes.height as usize * 4;
    let mut rgba: Arc<[u8]> = std::iter::repeat_n(255, len).collect();
    if let Some(out) = Arc::get_mut(&mut rgba) {
        match matrix {
            Matrix::Weights { kr, kb } if planes.bits <= 8 => {
                by_rows(planes, &Fixed::of(kr, kb, range), out);
            }
            _ => by_pixels(planes, matrix, range, out),
        }
    }
    rgba
}

/// An NV12 picture, luma and then the two chromas interleaved with no
/// padding, as opaque RGBA; none if `data` is not of its size.
pub(crate) fn nv12_to_rgba(
    width: u32,
    height: u32,
    data: &[u8],
    matrix: Matrix,
    range: Range,
) -> Option<Arc<[u8]>> {
    let (w, h) = (width as usize, height as usize);
    let luma = w.checked_mul(h)?;
    let chroma_w = w.div_ceil(2) * 2;
    let len = luma.checked_add(chroma_w.checked_mul(h.div_ceil(2))?)?;
    if luma == 0 || data.len() != len {
        return None;
    }
    let Matrix::Weights { kr, kb } = matrix else {
        return None;
    };
    let matrix = Fixed::of(kr, kb, range);
    let (ys, chromas) = data.split_at(luma);
    let mut rgba: Arc<[u8]> = std::iter::repeat_n(255, luma.checked_mul(4)?).collect();
    let out = Arc::get_mut(&mut rgba)?;
    for (row, line) in out.chunks_exact_mut(w * 4).enumerate() {
        let ys = &ys[row * w..][..w];
        let (pairs, _) = chromas[row / 2 * chroma_w..][..chroma_w].as_chunks::<2>();
        let (pixels, _) = line.as_chunks_mut::<4>();
        // An odd width's last pixel has a chroma of its own.
        for ((two, ys), [u, v]) in pixels.chunks_mut(2).zip(ys.chunks(2)).zip(pairs) {
            let chroma = matrix.chroma(*u, *v);
            for (pixel, &y) in two.iter_mut().zip(ys) {
                matrix.put(pixel, y, chroma);
            }
        }
    }
    Some(rgba)
}

/// A matrix for 8-bit samples, its products in 65536ths.
struct Fixed {
    black: i32,
    luma: i32,
    r_cr: i32,
    g_cb: i32,
    g_cr: i32,
    b_cb: i32,
}

impl Fixed {
    fn of(kr: f32, kb: f32, range: Range) -> Fixed {
        let (kr, kb) = (f64::from(kr), f64::from(kb));
        let kg = 1.0 - kr - kb;
        let (black, y_span, c_span) = match range {
            Range::Limited => (16, 219.0, 224.0),
            Range::Full => (0, 255.0, 255.0),
        };
        let parts = |v: f64, span: f64| (v * 255.0 / span * 65536.0).round() as i32;
        Fixed {
            black,
            luma: parts(1.0, y_span),
            r_cr: parts(2.0 * (1.0 - kr), c_span),
            g_cb: parts(2.0 * kb * (1.0 - kb) / kg, c_span),
            g_cr: parts(2.0 * kr * (1.0 - kr) / kg, c_span),
            b_cb: parts(2.0 * (1.0 - kb), c_span),
        }
    }

    /// What one chroma sample adds to red, green and blue, and the half
    /// that rounds them.
    #[inline(always)]
    fn chroma(&self, cb: u8, cr: u8) -> [i32; 3] {
        let (cb, cr) = (i32::from(cb) - 128, i32::from(cr) - 128);
        [
            self.r_cr * cr + 32768,
            32768 - self.g_cb * cb - self.g_cr * cr,
            self.b_cb * cb + 32768,
        ]
    }

    #[inline(always)]
    fn put(&self, pixel: &mut [u8; 4], y: u8, [r, g, b]: [i32; 3]) {
        let luma = (i32::from(y) - self.black) * self.luma;
        let part = |n: i32| (n >> 16).clamp(0, 255) as u8;
        pixel[0] = part(luma + r);
        pixel[1] = part(luma + g);
        pixel[2] = part(luma + b);
    }
}

fn by_rows(planes: &Planes<'_>, matrix: &Fixed, out: &mut [u8]) {
    let w = planes.width as usize;
    let (sx, sy) = planes.layout.shifts();
    let chroma_w = planes.layout.chroma_size(planes.width, planes.height).0 as usize;
    for (row, line) in out.chunks_exact_mut(w * 4).enumerate() {
        let ys = &planes.y[row * planes.y_stride..][..w];
        let (pixels, _) = line.as_chunks_mut::<4>();
        if planes.layout == Layout::I400 {
            let gray = matrix.chroma(128, 128);
            for (pixel, &y) in pixels.iter_mut().zip(ys) {
                matrix.put(pixel, y, gray);
            }
            continue;
        }
        let at = (row >> sy) * planes.c_stride;
        let us = &planes.u[at..][..chroma_w];
        let vs = &planes.v[at..][..chroma_w];
        if sx == 0 {
            for (((pixel, &y), &u), &v) in pixels.iter_mut().zip(ys).zip(us).zip(vs) {
                matrix.put(pixel, y, matrix.chroma(u, v));
            }
            continue;
        }
        let (two_ys, _) = ys.as_chunks::<2>();
        let (twos, last) = pixels.as_chunks_mut::<2>();
        let pairs = twos.iter_mut().zip(two_ys);
        for (((two, ys), &u), &v) in pairs.zip(us).zip(vs) {
            let chroma = matrix.chroma(u, v);
            for (pixel, &y) in two.iter_mut().zip(ys) {
                matrix.put(pixel, y, chroma);
            }
        }
        // An odd width's last pixel has a chroma sample of its own.
        if let [pixel] = last {
            let chroma = matrix.chroma(us[chroma_w - 1], vs[chroma_w - 1]);
            matrix.put(pixel, ys[w - 1], chroma);
        }
    }
}

fn by_pixels(planes: &Planes<'_>, matrix: Matrix, range: Range, out: &mut [u8]) {
    let (w, h) = (planes.width as usize, planes.height as usize);
    let bits = planes.bits.clamp(8, 16);
    let max = ((1u32 << bits) - 1) as f32;
    let scale = (1u32 << (bits - 8)) as f32;
    let (y_off, y_span, c_span) = match range {
        Range::Limited => (16.0 * scale, 219.0 * scale, 224.0 * scale),
        Range::Full => (0.0, max, max),
    };
    let mid = 128.0 * scale;
    let (sx, sy) = planes.layout.shifts();
    let gray = planes.layout == Layout::I400;
    for row in 0..h {
        for col in 0..w {
            let luma = (planes.sample(planes.y, planes.y_stride, col, row) - y_off) / y_span;
            let (cb, cr) = if gray {
                (0.0, 0.0)
            } else {
                let (cx, cy) = (col >> sx, row >> sy);
                (
                    (planes.sample(planes.u, planes.c_stride, cx, cy) - mid) / c_span,
                    (planes.sample(planes.v, planes.c_stride, cx, cy) - mid) / c_span,
                )
            };
            let (r, g, b) = match matrix {
                Matrix::Identity => {
                    // The planes are G, B and R; their "chroma" kept with
                    // its offset taken back.
                    (cr + 0.5, luma, cb + 0.5)
                }
                Matrix::Weights { kr, kb } => {
                    let kg = 1.0 - kr - kb;
                    let r = luma + 2.0 * (1.0 - kr) * cr;
                    let b = luma + 2.0 * (1.0 - kb) * cb;
                    let g = luma
                        - (2.0 * kb * (1.0 - kb) / kg) * cb
                        - (2.0 * kr * (1.0 - kr) / kg) * cr;
                    (r, g, b)
                }
            };
            let at = (row * w + col) * 4;
            out[at] = channel(r);
            out[at + 1] = channel(g);
            out[at + 2] = channel(b);
        }
    }
}

fn channel(v: f32) -> u8 {
    (v.clamp(0.0, 1.0) * 255.0).round() as u8
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nv12_is_as_the_same_planes_apart() {
        for (width, height) in [(1, 1), (2, 2), (5, 3), (6, 4), (17, 9)] {
            let (w, h) = (width as usize, height as usize);
            let (cw, ch) = (w.div_ceil(2), h.div_ceil(2));
            let some =
                |n: usize, by: usize| -> Vec<u8> { (0..n).map(|i| (i * by % 251) as u8).collect() };
            let (y, u, v) = (some(w * h, 37), some(cw * ch, 91), some(cw * ch, 53));
            let mut data = y.clone();
            data.extend(u.iter().zip(&v).flat_map(|(u, v)| [*u, *v]));
            let planes = Planes {
                width,
                height,
                layout: Layout::I420,
                bits: 8,
                y: &y,
                u: &u,
                v: &v,
                y_stride: w,
                c_stride: cw,
            };
            for range in [Range::Limited, Range::Full] {
                let matrix = Matrix::of(1);
                let apart = to_rgba(&planes, matrix, range);
                let as_one = nv12_to_rgba(width, height, &data, matrix, range);
                assert_eq!(as_one, Some(apart), "{width}x{height}");
            }
            data.push(0);
            let long = nv12_to_rgba(width, height, &data, Matrix::of(1), Range::Full);
            assert_eq!(long, None);
        }
        assert_eq!(nv12_to_rgba(0, 0, &[], Matrix::of(1), Range::Full), None);
    }

    #[test]
    fn limited_bt709_white_black_and_red_come_out_as_they_went_in() {
        // BT.709 limited: red is Y 63, Cb 102, Cr 240.
        let planes = |y: u8, u: u8, v: u8| -> Vec<u8> {
            let ys = [y; 4];
            let us = [u; 1];
            let vs = [v; 1];
            let p = Planes {
                width: 2,
                height: 2,
                layout: Layout::I420,
                bits: 8,
                y: &ys,
                u: &us,
                v: &vs,
                y_stride: 2,
                c_stride: 1,
            };
            to_rgba(&p, Matrix::of(1), Range::Limited)[..4].to_vec()
        };
        assert_eq!(planes(235, 128, 128), [255, 255, 255, 255]);
        assert_eq!(planes(16, 128, 128), [0, 0, 0, 255]);
        let red = planes(63, 102, 240);
        assert!(red[0] >= 253 && red[1] <= 2 && red[2] <= 2, "{red:?}");
    }

    #[test]
    fn ten_bits_full_range_reads_two_bytes_a_sample() {
        let ys = [0xFFu8, 0x03];
        let us = [0x00u8, 0x02];
        let vs = [0x00u8, 0x02];
        let p = Planes {
            width: 1,
            height: 1,
            layout: Layout::I444,
            bits: 10,
            y: &ys,
            u: &us,
            v: &vs,
            y_stride: 2,
            c_stride: 2,
        };
        assert_eq!(
            to_rgba(&p, Matrix::of(1), Range::Full)[..],
            [255, 255, 255, 255]
        );
    }

    /// Every luma with a grid of chromas, its ends in it, by each matrix
    /// and range: the integers give what the floats give, but for one
    /// step where the exact value is halfway.
    #[test]
    fn integers_give_what_floats_give() {
        let chroma: Vec<u8> = (0..=255u8).filter(|c| c % 15 == 0 || *c == 128).collect();
        let pairs: Vec<(u8, u8)> = chroma
            .iter()
            .flat_map(|&u| chroma.iter().map(move |&v| (u, v)))
            .collect();
        let ys: Vec<u8> = pairs.iter().flat_map(|_| 0..=255u8).collect();
        let spread = |of: fn(&(u8, u8)) -> u8| -> Vec<u8> {
            pairs.iter().flat_map(|p| [of(p); 256]).collect()
        };
        let (us, vs) = (spread(|p| p.0), spread(|p| p.1));
        let planes = Planes {
            width: 256,
            height: pairs.len() as u32,
            layout: Layout::I444,
            bits: 8,
            y: &ys,
            u: &us,
            v: &vs,
            y_stride: 256,
            c_stride: 256,
        };
        for code in [1, 4, 5, 7, 9] {
            for range in [Range::Limited, Range::Full] {
                let got = to_rgba(&planes, Matrix::of(code), range);
                let mut want = vec![255; got.len()];
                by_pixels(&planes, Matrix::of(code), range, &mut want);
                let mut off = 0;
                for (got, want) in got.iter().zip(&want) {
                    assert!(got.abs_diff(*want) <= 1, "matrix {code}, {range:?}");
                    off += usize::from(got != want);
                }
                assert!(
                    off * 1000 < got.len(),
                    "matrix {code}, {range:?}: {off} of {}",
                    got.len()
                );
            }
        }
    }

    /// Each layout, at odd sizes and with strides past the width, takes
    /// each pixel's own samples: as the floats do, near enough.
    #[test]
    fn every_layout_reads_its_own_samples() {
        let bytes: Vec<u8> = (0..200u32).map(|n| (n * 37 % 251) as u8).collect();
        for layout in [Layout::I400, Layout::I420, Layout::I422, Layout::I444] {
            for (width, height) in [(1, 1), (2, 3), (5, 5), (8, 4), (9, 7)] {
                let planes = Planes {
                    width,
                    height,
                    layout,
                    bits: 8,
                    y: &bytes,
                    u: &bytes[7..],
                    v: &bytes[31..],
                    y_stride: 13,
                    c_stride: 11,
                };
                let got = to_rgba(&planes, Matrix::of(1), Range::Limited);
                let mut want = vec![255; got.len()];
                by_pixels(&planes, Matrix::of(1), Range::Limited, &mut want);
                assert!(
                    got.iter().zip(&want).all(|(a, b)| a.abs_diff(*b) <= 1),
                    "{layout:?}, {width} by {height}"
                );
            }
        }
    }
}
