//! Motion a host injects: how long a move and a fade take and the easing curve, as plain numbers.
//! The default animates nothing (what both native apps draw), and `reduced` moves nothing.
//!
//! What moves: an item a new plan puts in another lane or at another time glides from where it
//! was; one that appears fades in and one that leaves fades out; a cancelled drag glides back,
//! and a drop held for the host's answer settles from where it was let go; a zoom step glides
//! between the levels. What an input starts (a cancel's glide back, a zoom step) counts from the
//! first frame after it, the clock the engine holds being the host's last frame. While something
//! moves, [`crate::Timeline::next_build_in`] answers 0; with nothing moving the engine wakes as
//! it did.

use crate::time::Ms;

/// A CSS `cubic-bezier(x1, y1, x2, y2)`: from (0, 0) to (1, 1), its x control points in 0–1.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Ease {
    pub x1: f64,
    pub y1: f64,
    pub x2: f64,
    pub y2: f64,
}

impl Ease {
    /// `linear`.
    pub const LINEAR: Ease = Ease {
        x1: 0.0,
        y1: 0.0,
        x2: 1.0,
        y2: 1.0,
    };

    /// A curve, refused unless every point is finite and both x lie in 0–1 (CSS's own rule).
    pub fn new(x1: f64, y1: f64, x2: f64, y2: f64) -> Option<Ease> {
        let ok = [x1, y1, x2, y2].iter().all(|v| v.is_finite())
            && (0.0..=1.0).contains(&x1)
            && (0.0..=1.0).contains(&x2);
        ok.then_some(Ease { x1, y1, x2, y2 })
    }

    /// The eased progress at `p` (0–1): the curve's y where its x is `p`.
    pub fn at(&self, p: f64) -> f64 {
        let p = p.clamp(0.0, 1.0);
        if p == 0.0 || p == 1.0 {
            return p;
        }
        let bez = |a: f64, b: f64, s: f64| {
            let u = 1.0 - s;
            3.0 * u * u * s * a + 3.0 * u * s * s * b + s * s * s
        };
        // x(s) climbs from 0 to 1 when both x lie in 0–1: bisect for the s whose x is p.
        let (mut lo, mut hi) = (0.0, 1.0);
        for _ in 0..40 {
            let mid = (lo + hi) / 2.0;
            if bez(self.x1, self.x2, mid) < p {
                lo = mid;
            } else {
                hi = mid;
            }
        }
        bez(self.y1, self.y2, (lo + hi) / 2.0)
    }
}

/// How a timeline moves.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Motion {
    /// A move's length, ms: an item to its new lane or time, a drag's settle and cancel, a zoom
    /// step.
    pub glide: Ms,
    /// An item appearing or leaving, ms.
    pub fade: Ms,
    pub ease: Ease,
    /// The viewer asked for reduced motion: nothing moves. A drop is still held where it was let
    /// go, standing still, until the host's next plan or [`crate::timeline::HOLD_MS`].
    pub reduced: bool,
}

impl Motion {
    /// Nothing animates: the default.
    pub const NONE: Motion = Motion {
        glide: 0.0,
        fade: 0.0,
        ease: Ease::LINEAR,
        reduced: false,
    };

    /// How long a move takes (0: it jumps).
    pub fn glide(&self) -> Ms {
        if self.reduced || self.glide.is_nan() || self.glide <= 0.0 {
            0.0
        } else {
            self.glide
        }
    }

    /// How long a fade takes (0: it cuts).
    pub fn fade(&self) -> Ms {
        if self.reduced || self.fade.is_nan() || self.fade <= 0.0 {
            0.0
        } else {
            self.fade
        }
    }
}

impl Default for Motion {
    fn default() -> Self {
        Motion::NONE
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_curve_starts_and_ends_where_css_does() {
        let ease = Ease::new(0.2, 0.0, 0.0, 1.0).expect("a curve");
        assert_eq!(ease.at(0.0), 0.0);
        assert_eq!(ease.at(1.0), 1.0);
        assert!(ease.at(0.5) > 0.5, "ease-out runs ahead: {}", ease.at(0.5));
        assert!((Ease::LINEAR.at(0.3) - 0.3).abs() < 1e-6);
        assert_eq!(Ease::new(1.5, 0.0, 0.5, 1.0), None, "x beyond 0–1");
    }

    #[test]
    fn reduced_motion_moves_nothing() {
        let m = Motion {
            glide: 200.0,
            fade: 120.0,
            ease: Ease::LINEAR,
            reduced: true,
        };
        assert_eq!((m.glide(), m.fade()), (0.0, 0.0));
        assert_eq!(Motion::default().glide(), 0.0);
    }
}
