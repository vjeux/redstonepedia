//! `net.minecraft.util.Interval`: the value ranges the density function compiler reads (the
//! min/max pruning and the `MinSampler`/`MaxSampler` short cuts).

use crate::mth::{jmax, jmin, square};

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Interval {
    pub min: f32,
    pub max: f32,
    /// `Interval.NaI` (Java compares it by identity).
    pub nai: bool,
}

pub const NAI: Interval = Interval { min: f32::NAN, max: f32::NAN, nai: true };
pub const INFINITE: Interval = Interval { min: f32::NEG_INFINITY, max: f32::INFINITY, nai: false };

impl Interval {
    pub fn of(min: f32, max: f32) -> Interval {
        assert!(!(max < min), "max ({max}) < min ({min})");
        assert!(!min.is_nan() && !max.is_nan(), "Bounds cannot include NaN [{min}; {max}]");
        Interval { min, max, nai: false }
    }

    pub fn of_symmetric(range: f32) -> Interval {
        Interval::of(-range, range)
    }

    pub fn exact(value: f32) -> Interval {
        Interval::of(value, value)
    }

    pub fn contains(&self, value: f32) -> bool {
        value >= self.min && value <= self.max
    }

    pub fn encapsulating_list(intervals: &[Interval]) -> Interval {
        assert!(!intervals.is_empty());
        let mut min = f32::INFINITY;
        let mut max = f32::NEG_INFINITY;
        for i in intervals {
            if !i.nai {
                min = jmin(i.min, min);
                max = jmax(i.max, max);
            }
        }
        if max < min { NAI } else { Interval::of(min, max) }
    }

    pub fn encapsulating2(first: f32, second: f32) -> Interval {
        if first.is_nan() && second.is_nan() {
            NAI
        } else if first.is_nan() {
            Interval::exact(second)
        } else if second.is_nan() {
            Interval::exact(first)
        } else {
            Interval::of(jmin(first, second), jmax(first, second))
        }
    }

    pub fn add(l: Interval, r: Interval) -> Interval {
        let min = l.min + r.min;
        let max = l.max + r.max;
        if !min.is_nan() && !max.is_nan() { Interval::of(min, max) } else { NAI }
    }

    pub fn sub(l: Interval, r: Interval) -> Interval {
        let min = l.min - r.max;
        let max = l.max - r.min;
        if !min.is_nan() && !max.is_nan() { Interval::of(min, max) } else { NAI }
    }

    fn mul_bound(l: f32, r: f32) -> f32 {
        if l != 0.0 && r != 0.0 { l * r } else { 0.0 }
    }

    pub fn mul(l: Interval, r: Interval) -> Interval {
        if l.nai || r.nai {
            return NAI;
        }
        let a = Self::mul_bound(l.min, r.min);
        let b = Self::mul_bound(l.min, r.max);
        let c = Self::mul_bound(l.max, r.min);
        let d = Self::mul_bound(l.max, r.max);
        Interval::of(jmin(jmin(a, b), jmin(c, d)), jmax(jmax(a, b), jmax(c, d)))
    }

    pub fn reciprocal(i: Interval) -> Interval {
        if i.nai || (i.min == 0.0 && i.max == 0.0) {
            NAI
        } else if !i.contains(0.0) {
            Interval::of(1.0 / i.max, 1.0 / i.min)
        } else if i.max == 0.0 {
            Interval::of(f32::NEG_INFINITY, 1.0 / i.min)
        } else if i.min == 0.0 {
            Interval::of(1.0 / i.max, f32::INFINITY)
        } else {
            INFINITE
        }
    }

    pub fn div(l: Interval, r: Interval) -> Interval {
        Interval::mul(l, Interval::reciprocal(r))
    }

    pub fn min(l: Interval, r: Interval) -> Interval {
        if l.nai || r.nai { NAI } else { Interval::of(jmin(l.min, r.min), jmin(l.max, r.max)) }
    }

    pub fn max(l: Interval, r: Interval) -> Interval {
        if l.nai || r.nai { NAI } else { Interval::of(jmax(l.min, r.min), jmax(l.max, r.max)) }
    }

    pub fn clamp(i: Interval, min: f32, max: f32) -> Interval {
        assert!(!(min > max));
        if i.nai {
            NAI
        } else if i.min >= max {
            Interval::of(max, max)
        } else if i.max <= min {
            Interval::of(min, min)
        } else {
            Interval::of(jmax(i.min, min), jmin(i.max, max))
        }
    }

    pub fn abs(i: Interval) -> Interval {
        if i.nai {
            return NAI;
        }
        let max = jmax(i.min.abs(), i.max.abs());
        if i.contains(0.0) { Interval::of(0.0, max) } else { Interval::of(jmin(i.min.abs(), i.max.abs()), max) }
    }

    pub fn square(i: Interval) -> Interval {
        if i.nai {
            return NAI;
        }
        let max = jmax(square(i.min), square(i.max));
        if i.contains(0.0) { Interval::of(0.0, max) } else { Interval::of(jmin(square(i.min), square(i.max)), max) }
    }

    /// `Interval.mapMonotonic`.
    pub fn map_monotonic(i: Interval, op: impl Fn(f32) -> f32) -> Interval {
        if i.nai {
            return NAI;
        }
        let a = op(i.min);
        let b = op(i.max);
        assert!(!a.is_nan() && !b.is_nan(), "Monotonic operator should not produce NaN");
        Interval::of(jmin(a, b), jmax(a, b))
    }

    pub fn lerp(alpha: Interval, first: Interval, second: Interval) -> Interval {
        if alpha.nai || first.nai || second.nai {
            return NAI;
        }
        Interval::encapsulating_list(&[
            Self::lerp_bounds(alpha, first.min, second.min),
            Self::lerp_bounds(alpha, first.max, second.min),
            Self::lerp_bounds(alpha, first.min, second.max),
            Self::lerp_bounds(alpha, first.max, second.max),
        ])
    }

    fn lerp_bounds(alpha: Interval, first: f32, second: f32) -> Interval {
        if alpha.nai || first.is_nan() || second.is_nan() {
            NAI
        } else if first.is_finite() && second.is_finite() {
            Interval::encapsulating2(first + Self::mul_bound(alpha.min, second - first), first + Self::mul_bound(alpha.max, second - first))
        } else if first == second {
            Interval::exact(first)
        } else {
            let a = Self::lerp_infinite_bound(alpha.min, first, second);
            let b = Self::lerp_infinite_bound(alpha.max, first, second);
            if !a.is_nan() && !b.is_nan() { Interval::encapsulating2(a, b) } else { NAI }
        }
    }

    fn lerp_infinite_bound(alpha: f32, first: f32, second: f32) -> f32 {
        let first_part = Self::mul_bound(1.0 - alpha, first);
        let second_part = Self::mul_bound(alpha, second);
        if !first_part.is_infinite() || !second_part.is_infinite() {
            first_part + second_part
        } else if alpha <= 0.0 {
            if second > first { f32::NEG_INFINITY } else { f32::INFINITY }
        } else if alpha >= 1.0 {
            if second > first { f32::INFINITY } else { f32::NEG_INFINITY }
        } else {
            f32::NAN
        }
    }

    /// `Interval.pow(base, exponent)` for an exact exponent (all `pow` uses here: `sqrt`).
    pub fn pow_exact(base: Interval, exponent: f32) -> Interval {
        if base.nai {
            return NAI;
        }
        let p = |b: f32| -> Interval {
            let v = (b as f64).powf(exponent as f64) as f32;
            if v.is_nan() { NAI } else { Interval::exact(v) }
        };
        if base.min == base.max {
            return p(base.min);
        }
        let enc = |a: Interval, b: Interval| -> Interval {
            if a.nai && b.nai {
                NAI
            } else if a.nai {
                b
            } else if b.nai {
                a
            } else {
                Interval::encapsulating_list(&[a, b])
            }
        };
        let mut result = enc(p(base.min), p(base.max));
        if base.contains(0.0) {
            if base.max > 0.0 {
                result = enc(result, p(0.0));
            }
            if base.min < 0.0 {
                result = enc(result, p(-0.0));
            }
        }
        result
    }

    pub fn sign(i: Interval) -> Interval {
        if i.nai {
            NAI
        } else if i.min == i.max {
            Interval::exact(crate::mth::signum(i.min))
        } else if i.contains(0.0) {
            if i.min == 0.0 {
                Interval::of(0.0, 1.0)
            } else if i.max == 0.0 {
                Interval::of(-1.0, 0.0)
            } else {
                Interval::of(-1.0, 1.0)
            }
        } else {
            Interval::exact(if i.min > 0.0 { 1.0 } else { -1.0 })
        }
    }

    pub fn log(i: Interval) -> Interval {
        if i.max < 0.0 {
            return NAI;
        }
        let clipped = Interval::max(i, Interval::exact(0.0));
        Interval::map_monotonic(clipped, |x| (x as f64).ln() as f32)
    }
}
