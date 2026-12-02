//! `net.minecraft.util.Mth` and `java.lang.Math` helpers with Java's exact semantics (float math
//! is IEEE single precision, evaluated left to right, never fused).

/// `Mth.floor(double)` = `(int)Math.floor(v)` (Java's cast saturates and maps NaN to 0, as Rust's).
#[inline(always)]
pub fn floor(v: f64) -> i32 {
    v.floor() as i32
}

/// `Mth.floor(float)` = `(int)Math.floor(v)`.
#[inline(always)]
pub fn floor_f(v: f32) -> i32 {
    (v as f64).floor() as i32
}

/// `Mth.lerp(float, float, float)`.
#[inline(always)]
pub fn lerp(alpha: f32, p0: f32, p1: f32) -> f32 {
    p0 + alpha * (p1 - p0)
}

/// `Mth.lerp2(float...)`.
#[inline(always)]
pub fn lerp2(a1: f32, a2: f32, x00: f32, x10: f32, x01: f32, x11: f32) -> f32 {
    lerp(a2, lerp(a1, x00, x10), lerp(a1, x01, x11))
}

/// `Mth.lerp3(float...)`.
#[inline(always)]
#[allow(clippy::too_many_arguments)]
pub fn lerp3(a1: f32, a2: f32, a3: f32, x000: f32, x100: f32, x010: f32, x110: f32, x001: f32, x101: f32, x011: f32, x111: f32) -> f32 {
    lerp(a3, lerp2(a1, a2, x000, x100, x010, x110), lerp2(a1, a2, x001, x101, x011, x111))
}

/// `Mth.lerp(double, double, double)`.
#[inline(always)]
pub fn lerp_d(alpha: f64, p0: f64, p1: f64) -> f64 {
    p0 + alpha * (p1 - p0)
}

/// `Mth.smoothstep(float)`.
#[inline(always)]
pub fn smoothstep(x: f32) -> f32 {
    x * x * x * (x * (x * 6.0 - 15.0) + 10.0)
}

/// `Math.min(float, float)` (NaN wins; -0.0 is below 0.0).
#[inline(always)]
pub fn jmin(a: f32, b: f32) -> f32 {
    if a.is_nan() {
        a
    } else if a == 0.0 && b == 0.0 && b.to_bits() == (-0.0f32).to_bits() {
        b
    } else if a <= b {
        a
    } else {
        b
    }
}

/// `Math.max(float, float)`.
#[inline(always)]
pub fn jmax(a: f32, b: f32) -> f32 {
    if a.is_nan() {
        a
    } else if a == 0.0 && b == 0.0 && a.to_bits() == (-0.0f32).to_bits() {
        b
    } else if a >= b {
        a
    } else {
        b
    }
}

/// `Math.min(double, double)`.
#[inline(always)]
pub fn jmin_d(a: f64, b: f64) -> f64 {
    if a.is_nan() {
        a
    } else if a == 0.0 && b == 0.0 && b.to_bits() == (-0.0f64).to_bits() {
        b
    } else if a <= b {
        a
    } else {
        b
    }
}

/// `Mth.clamp(float, float, float)` = `value < min ? min : Math.min(value, max)`.
#[inline(always)]
pub fn clamp(value: f32, min: f32, max: f32) -> f32 {
    if value < min { min } else { jmin(value, max) }
}

/// `Mth.clamp(double, double, double)`.
#[inline(always)]
pub fn clamp_d(value: f64, min: f64, max: f64) -> f64 {
    if value < min { min } else { jmin_d(value, max) }
}

/// `Mth.cube(float)`.
#[inline(always)]
pub fn cube(x: f32) -> f32 {
    x * x * x
}

/// `Mth.square(float)`.
#[inline(always)]
pub fn square(x: f32) -> f32 {
    x * x
}

/// `Math.signum(float)`.
#[inline(always)]
pub fn signum(x: f32) -> f32 {
    if x == 0.0 || x.is_nan() { x } else if x > 0.0 { 1.0 } else { -1.0 }
}

/// `Mth.inverseLerp(double...)`.
#[inline(always)]
pub fn inverse_lerp_d(value: f64, min: f64, max: f64) -> f64 {
    (value - min) / (max - min)
}

/// `Mth.clampedLerp(double...)`.
#[inline(always)]
pub fn clamped_lerp_d(factor: f64, min: f64, max: f64) -> f64 {
    if factor < 0.0 {
        min
    } else if factor > 1.0 {
        max
    } else {
        lerp_d(factor, min, max)
    }
}

/// `Mth.clampedMap(double...)`.
#[inline(always)]
pub fn clamped_map_d(value: f64, from_min: f64, from_max: f64, to_min: f64, to_max: f64) -> f64 {
    clamped_lerp_d(inverse_lerp_d(value, from_min, from_max), to_min, to_max)
}

/// `Mth.map(double...)`.
#[inline(always)]
pub fn map_d(value: f64, from_min: f64, from_max: f64, to_min: f64, to_max: f64) -> f64 {
    lerp_d(inverse_lerp_d(value, from_min, from_max), to_min, to_max)
}

/// `Mth.quantize(double, int)` = `floor(value / resolution) * resolution`.
#[inline(always)]
pub fn quantize(value: f64, resolution: i32) -> i32 {
    floor(value / resolution as f64).wrapping_mul(resolution)
}

/// `Mth.binarySearch(from, to, condition)`: the first index in [from, to) where the condition holds.
#[inline]
pub fn binary_search(mut from: i32, to: i32, condition: impl Fn(i32) -> bool) -> i32 {
    let mut len = to - from;
    while len > 0 {
        let half = len / 2;
        let middle = from + half;
        if condition(middle) {
            len = half;
        } else {
            from = middle + 1;
            len -= half + 1;
        }
    }
    from
}

/// `BlockPos.asLong(x, y, z)` (26 bits of x and z, 12 of y).
#[inline(always)]
pub fn block_pos_as_long(x: i32, y: i32, z: i32) -> i64 {
    const XZ_MASK: i64 = (1 << 26) - 1;
    const Y_MASK: i64 = (1 << 12) - 1;
    ((x as i64 & XZ_MASK) << 38) | (y as i64 & Y_MASK) | ((z as i64 & XZ_MASK) << 12)
}
