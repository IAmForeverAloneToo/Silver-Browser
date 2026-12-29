//! Where a page or a scroll container is scrolled to, on the display's
//! pixels (2026-12-29).
//!
//! A scroll position is kept on whole device pixels, as the reference
//! browser keeps it: a script reads back 3.2 at a scale of 1.25 where it
//! scrolled to 3, the drawing moves by whole device pixels, and what is
//! drawn is as sharp as it was unscrolled. It is rounded once, where it
//! is kept ([`Along`]), and so are the ends of the way
//! ([`Pixels::end`]); all that reads a position reads that one.

use layout::{DocumentLayout, Fragment};

/// The display's pixels at a scale: how many of them a CSS pixel takes.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Pixels(pub(crate) f32);

impl Pixels {
    /// The position nearest `at`, a finite one in CSS px, that is on a
    /// whole device pixel: itself when it is on one.
    pub(crate) fn on(self, at: f32) -> f32 {
        let scale = f64::from(self.0);
        let device = f64::from(at) * scale;
        // Half-way between two it is the further one, as in the reference
        // browser, also where a sum of single precision falls short of
        // the half: 3 px from 10/3 are 9.5 pixels at 1.5.
        let short = (device * f64::from(f32::EPSILON) * 2.0).clamp(-MOST_SHORT, MOST_SHORT);
        // Never -0, which a script could tell from 0.
        ((device + short).round() / scale) as f32 + 0.0
    }

    /// The furthest a scroll may go whose content reaches `max` px past
    /// its port: the device pixel nearest it, at most half a one short of
    /// it or past it, as the reference browser has it. At a scale below 1
    /// that may be more than a page's usual question of the end allows
    /// (`scrollTop + clientHeight >= scrollHeight - 1`), the next pixel
    /// then.
    pub(crate) fn end(self, max: f32) -> f32 {
        let max = max.max(0.0);
        let end = self.on(max);
        match end < max.round() - 1.0 {
            true => self.on(end + 1.0 / self.0),
            false => end,
        }
    }

    /// The furthest a viewport of `size` scrolls across and down in
    /// `layout`.
    pub(crate) fn viewport_ends(
        self,
        layout: &DocumentLayout,
        (width, height): (f32, f32),
    ) -> (f32, f32) {
        (
            self.end(crate::geometry::document_width(layout) - width),
            self.end(crate::geometry::document_height(layout) - height),
        )
    }

    /// The furthest the scroll container `f` scrolls down.
    pub(crate) fn end_down(self, f: &Fragment) -> f32 {
        self.end(f.max_scroll())
    }

    /// The least and the most the scroll container `f` scrolls across
    /// ([`crate::geometry::scroll_range_x`]).
    pub(crate) fn range_across(self, f: &Fragment) -> (f32, f32) {
        let (min, max) = crate::geometry::scroll_range_x(f);
        (0.0 - self.end(-min), self.end(max))
    }
}

/// The most, in device pixels, that [`Pixels::on`] takes a position to be
/// short of the half by its precision.
const MOST_SHORT: f64 = 1.0 / 64.0;

/// How far from its target an animation of a scroll ends on it, in px.
const LANDS_WITHIN: f32 = 0.5;

/// No range: the frame's layout keeps a position within its own.
pub(crate) const ANYWHERE: (f32, f32) = (f32::MIN, f32::MAX);

/// Where a page or a scroll container is in one axis.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub(crate) struct Along {
    /// The position shown, and the one being approached, each on a whole
    /// device pixel.
    pub(crate) at: f32,
    pub(crate) target: f32,
    /// How far an animation is past `at`: its steps may be shorter than
    /// a device pixel.
    rest: f32,
    /// How far the user's moves would have gone past `target`, less than
    /// a device pixel: the next one starts there, so that a touchpad's
    /// small moves add up. A script's do not, nor in the reference
    /// browser, and any other scroll forgets it.
    left: f32,
}

/// A page's or a scroll container's place, across and down.
pub(crate) type Place = [Along; 2];

impl Along {
    /// Makes `to` its target, within `range`, whose ends are on pixels.
    pub(crate) fn go(&mut self, to: f32, (min, max): (f32, f32), pixels: Pixels) {
        // Here, not at the next frame alone (`keep_within`): a position
        // that is restored, at another zoom than it was left at, is read
        // by its page's `popstate` before that, and is set in the frame
        // after it, just before that is drawn; and what a user's move
        // leaves is counted from it. Clamped first, as `to` may be
        // infinite.
        self.target = pixels.on(to.clamp(min, max)).clamp(min, max);
        self.left = 0.0;
    }

    /// Moves its target by a move of the user's, `by`, and what the last
    /// ones left. Whether it took any of it: not at the end of its range.
    pub(crate) fn move_by(&mut self, by: f32, (min, max): (f32, f32), pixels: Pixels) -> bool {
        let before = (self.target, self.left);
        let wanted = (self.target + self.left + by).clamp(min, max);
        self.go(wanted, (min, max), pixels);
        self.left = wanted - self.target;
        (self.target, self.left) != before
    }

    /// Puts what is shown on the target. Whether that moved it.
    pub(crate) fn arrive(&mut self) -> bool {
        let moved = self.at != self.target;
        self.at = self.target;
        self.rest = 0.0;
        moved
    }

    /// Shows `at`, its target staying what it is.
    pub(crate) fn show(&mut self, at: f32, pixels: Pixels) {
        self.at = pixels.on(at);
        self.rest = 0.0;
    }

    /// Whether it is on its way to its target.
    pub(crate) fn moving(&self) -> bool {
        self.at != self.target
    }

    /// Keeps both within `range` and on `pixels`, either of which may
    /// have changed: a target left between two pixels of a new scale would
    /// never be reached.
    pub(crate) fn keep_within(&mut self, (min, max): (f32, f32), pixels: Pixels) {
        let target = pixels.on(self.target).clamp(min, max);
        if target != self.target {
            self.target = target;
            self.left = 0.0;
        }
        let at = pixels.on(self.at).clamp(min, max);
        if at != self.at {
            self.at = at;
            self.rest = 0.0;
        }
    }

    /// One step of an animation: what is shown moves to `keep` of its
    /// distance from the target, and ends on it once it is on its pixel
    /// or as good as there. Whether it is still short of it.
    pub(crate) fn step(&mut self, keep: f32, pixels: Pixels) -> bool {
        if !self.moving() {
            return false;
        }
        let next = self.target - (self.target - (self.at + self.rest)) * keep;
        let at = pixels.on(next);
        if at == self.target || (self.target - next).abs() <= LANDS_WITHIN {
            self.arrive();
            return false;
        }
        self.at = at;
        self.rest = next - at;
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The scales a display or a zoom commonly makes, and both together;
    /// at 0.25, 0.33, 0.67 and 0.8375 the pixel nearest the end is not
    /// always one a page takes for it.
    const SCALES: [f32; 13] = [
        0.25, 0.33, 0.5, 0.67, 0.8375, 0.9, 1.0, 1.1, 1.25, 1.375, 1.5, 1.75, 2.0,
    ];

    fn whole(at: f32, scale: f32) -> bool {
        let device = f64::from(at) * f64::from(scale);
        (device - device.round()).abs() < 1e-3
    }

    #[test]
    fn a_position_is_on_a_device_pixel_and_stays_there() {
        for scale in SCALES {
            let pixels = Pixels(scale);
            for i in -4000..4000 {
                let at = pixels.on(i as f32 * 0.37);
                assert!(whole(at, scale), "{at} at {scale}");
                assert!((at - i as f32 * 0.37).abs() <= 0.5001 / scale);
                assert_eq!(pixels.on(at).to_bits(), at.to_bits());
            }
            assert_eq!(pixels.on(-0.1).to_bits(), 0.0f32.to_bits());
        }
        // Moves of 3 px at 1.5 are 4.5 pixels, so 5 from each, always.
        let mut at = 0.0;
        for i in 1..=3000 {
            at = Pixels(1.5).on(at + 3.0);
            assert_eq!((at * 1.5).round(), i as f32 * 5.0);
        }
        // What the reference browser's scripts read back.
        assert_eq!(Pixels(1.25).on(3.0), 3.2);
        assert_eq!(Pixels(1.0).on(3.3), 3.0);
        assert_eq!(Pixels(1.0).on(2.5), 3.0);
    }

    /// No further past the end than half a device pixel, but where the
    /// page's own question of it would be answered no.
    #[test]
    fn the_end_is_near_and_a_page_finds_itself_there() {
        for scale in SCALES {
            let pixels = Pixels(scale);
            for i in 0..20_000 {
                let max = i as f32 * 0.0137 + 100.0;
                let end = pixels.end(max);
                assert!(whole(end, scale), "{end} at {scale}");
                assert!((end - max).abs() <= 0.51 / scale || scale < 1.0);
                assert!((end - max).abs() <= 1.0 / scale, "{end} for {max}");
                assert!(end >= max.round() - 1.0, "{end} for {max} at {scale}");
            }
            assert_eq!(pixels.end(-3.0), 0.0);
        }
    }

    #[test]
    fn small_moves_add_up_and_stop_at_the_end() {
        for scale in SCALES {
            let pixels = Pixels(scale);
            let range = (0.0, pixels.end(100.0));
            let mut along = Along::default();
            for _ in 0..100 {
                assert!(along.move_by(0.2, range, pixels));
                assert!(whole(along.target, scale));
            }
            assert!((along.target - 20.0).abs() <= 0.51 / scale, "{scale}");
            // The way back is as long.
            for _ in 0..100 {
                along.move_by(-0.2, range, pixels);
            }
            assert!(along.target.abs() <= 0.51 / scale);
            // Nothing is kept past the end: it is not taken there, and
            // the first move back counts whole.
            along.go(f32::INFINITY, range, pixels);
            assert_eq!(along.target, range.1);
            assert!(!along.move_by(0.4, range, pixels));
            along.move_by(-1.0 / scale, range, pixels);
            assert!(along.target < range.1);
            // Another scroll forgets what was left.
            along.go(50.0, range, pixels);
            along.move_by(0.4 / scale, range, pixels);
            along.go(50.0, range, pixels);
            let at = along.target;
            along.move_by(0.4 / scale, range, pixels);
            assert_eq!(along.target, at);
        }
    }

    /// An animation whose steps are shorter than a pixel arrives, each
    /// place it shows on a pixel.
    #[test]
    fn an_animation_of_short_steps_arrives() {
        for scale in SCALES {
            let pixels = Pixels(scale);
            let mut along = Along::default();
            along.go(5.0, (0.0, 100.0), pixels);
            let mut steps = 0;
            let mut last = along.at;
            while along.step(0.98, pixels) {
                assert!(whole(along.at, scale));
                assert!(along.at >= last);
                last = along.at;
                steps += 1;
                assert!(steps < 1000, "it never arrives at {scale}");
            }
            assert_eq!(along.at, along.target);
            assert!(steps > 10, "{steps} at {scale}");
        }
    }
}
