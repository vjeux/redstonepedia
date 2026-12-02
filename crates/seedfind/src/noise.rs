//! Minecraft's noise generators (1.18+ "new initialization", Xoroshiro-seeded), bit-exact.
//!
//! `ImprovedNoise` (Perlin with Minecraft's offsets and 16-gradient table), `PerlinNoise`
//! (octave sums, octaves seeded by `fromHashOf("octave_<n>")`), `NormalNoise` (two Perlin sums,
//! the second at input x 1.0181268882175227), and the positional random factories.

use crate::md5::seed_from_hash_of;
use crate::rng::{double_multiplier, Xoroshiro, FLOAT_MULTIPLIER};

// ---- XoroshiroRandomSource API (NOT the WorldgenRandom/BitRandomSource one) ----

impl Xoroshiro {
    /// `XoroshiroRandomSource.nextInt()`: the LOW 32 bits.
    #[inline(always)]
    pub fn xs_next_int(&mut self) -> i32 {
        self.next_u64() as i32
    }

    /// `XoroshiroRandomSource.nextInt(bound)`: Lemire's method on the low 32 bits.
    #[inline]
    pub fn xs_next_int_bound(&mut self, bound: i32) -> i32 {
        debug_assert!(bound > 0);
        let b = bound as u64;
        let mut j = (self.next_u64() as u32 as u64) * b;
        let mut k = j & 0xFFFF_FFFF;
        if k < b {
            let l = ((bound as u32).wrapping_neg() % bound as u32) as u64;
            while k < l {
                j = (self.next_u64() as u32 as u64) * b;
                k = j & 0xFFFF_FFFF;
            }
        }
        (j >> 32) as i32
    }

    /// `XoroshiroRandomSource.nextDouble()`: top 53 bits.
    #[inline(always)]
    pub fn xs_next_double(&mut self) -> f64 {
        (self.next_u64() >> 11) as f64 * double_multiplier()
    }

    #[inline(always)]
    pub fn xs_next_float(&mut self) -> f32 {
        (self.next_u64() >> 40) as f32 * FLOAT_MULTIPLIER
    }

    #[inline(always)]
    pub fn xs_next_boolean(&mut self) -> bool {
        self.next_u64() & 1 != 0
    }

    /// `XoroshiroRandomSource.forkPositional()`.
    pub fn fork_positional(&mut self) -> PosFactory {
        let lo = self.next_u64();
        let hi = self.next_u64();
        PosFactory { lo, hi }
    }
}

/// `XoroshiroPositionalRandomFactory`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PosFactory {
    pub lo: u64,
    pub hi: u64,
}

impl PosFactory {
    /// `at(x, y, z)` = `new XoroshiroRandomSource(Mth.getSeed(x, y, z) ^ lo, hi)` (unmixed).
    #[inline(always)]
    pub fn at(&self, x: i32, y: i32, z: i32) -> Xoroshiro {
        Xoroshiro::from_parts(get_seed(x, y, z) as u64 ^ self.lo, self.hi)
    }

    /// `fromHashOf(name)` = MD5(name) xor (lo, hi), unmixed.
    pub fn from_hash_of(&self, name: &str) -> Xoroshiro {
        let (a, b) = seed_from_hash_of(name);
        Xoroshiro::from_parts(a ^ self.lo, b ^ self.hi)
    }

    pub fn from_seed(&self, seed: u64) -> Xoroshiro {
        Xoroshiro::from_parts(seed ^ self.lo, seed ^ self.hi)
    }
}

/// `Mth.getSeed(x, y, z)`.
#[inline(always)]
pub fn get_seed(x: i32, y: i32, z: i32) -> i64 {
    let mut i = (x.wrapping_mul(3_129_871) as i64) ^ (z as i64).wrapping_mul(116_129_781) ^ y as i64;
    i = i.wrapping_mul(i).wrapping_mul(42_317_861).wrapping_add(i.wrapping_mul(11));
    i >> 16
}

/// `Mth.floor(double)`.
#[inline(always)]
pub fn mth_floor(d: f64) -> i32 {
    let i = d as i32;
    if d < i as f64 {
        i - 1
    } else {
        i
    }
}

/// `Mth.lfloor(double)`.
#[inline(always)]
pub fn mth_lfloor(d: f64) -> i64 {
    let i = d as i64;
    if d < i as f64 {
        i - 1
    } else {
        i
    }
}

#[inline(always)]
pub fn smoothstep(x: f64) -> f64 {
    x * x * x * (x * (x * 6.0 - 15.0) + 10.0)
}

#[inline(always)]
pub fn lerp(t: f64, a: f64, b: f64) -> f64 {
    a + t * (b - a)
}

#[inline(always)]
#[allow(clippy::too_many_arguments)]
pub fn lerp2(t1: f64, t2: f64, a: f64, b: f64, c: f64, d: f64) -> f64 {
    lerp(t2, lerp(t1, a, b), lerp(t1, c, d))
}

#[inline(always)]
#[allow(clippy::too_many_arguments)]
pub fn lerp3(t1: f64, t2: f64, t3: f64, a: f64, b: f64, c: f64, d: f64, e: f64, f: f64, g: f64, h: f64) -> f64 {
    lerp(t3, lerp2(t1, t2, a, b, c, d), lerp2(t1, t2, e, f, g, h))
}

/// `SimplexNoise.GRADIENT`.
pub const GRADIENT: [[f64; 3]; 16] = [
    [1.0, 1.0, 0.0],
    [-1.0, 1.0, 0.0],
    [1.0, -1.0, 0.0],
    [-1.0, -1.0, 0.0],
    [1.0, 0.0, 1.0],
    [-1.0, 0.0, 1.0],
    [1.0, 0.0, -1.0],
    [-1.0, 0.0, -1.0],
    [0.0, 1.0, 1.0],
    [0.0, -1.0, 1.0],
    [0.0, 1.0, -1.0],
    [0.0, -1.0, -1.0],
    [1.0, 1.0, 0.0],
    [0.0, -1.0, 1.0],
    [-1.0, 1.0, 0.0],
    [0.0, -1.0, -1.0],
];

#[inline(always)]
fn grad_dot(hash: i32, x: f64, y: f64, z: f64) -> f64 {
    let g = &GRADIENT[(hash & 15) as usize];
    g[0] * x + g[1] * y + g[2] * z
}

#[derive(Clone, Debug)]
pub struct ImprovedNoise {
    pub xo: f64,
    pub yo: f64,
    pub zo: f64,
    pub p: [u8; 256],
}

impl ImprovedNoise {
    pub fn new(r: &mut Xoroshiro) -> Self {
        let xo = r.xs_next_double() * 256.0;
        let yo = r.xs_next_double() * 256.0;
        let zo = r.xs_next_double() * 256.0;
        let mut p = [0u8; 256];
        for (i, v) in p.iter_mut().enumerate() {
            *v = i as u8;
        }
        for k in 0..256usize {
            let j = r.xs_next_int_bound(256 - k as i32) as usize;
            p.swap(k, k + j);
        }
        Self { xo, yo, zo, p }
    }

    #[inline(always)]
    fn perm(&self, i: i32) -> i32 {
        self.p[(i & 255) as usize] as i32
    }

    #[inline]
    pub fn noise(&self, x: f64, y: f64, z: f64) -> f64 {
        let d0 = x + self.xo;
        let d1 = y + self.yo;
        let d2 = z + self.zo;
        let i = mth_floor(d0);
        let j = mth_floor(d1);
        let k = mth_floor(d2);
        let d3 = d0 - i as f64;
        let d4 = d1 - j as f64;
        let d5 = d2 - k as f64;
        self.sample_and_lerp(i, j, k, d3, d4, d5, d4)
    }

    /// The deprecated `noise(x, y, z, yScale, yMax)` (used by `BlendedNoise`).
    pub fn noise_scaled(&self, x: f64, y: f64, z: f64, y_scale: f64, y_max: f64) -> f64 {
        let d0 = x + self.xo;
        let d1 = y + self.yo;
        let d2 = z + self.zo;
        let i = mth_floor(d0);
        let j = mth_floor(d1);
        let k = mth_floor(d2);
        let d3 = d0 - i as f64;
        let d4 = d1 - j as f64;
        let d5 = d2 - k as f64;
        let d6 = if y_scale != 0.0 {
            let d7 = if y_max >= 0.0 && y_max < d4 { y_max } else { d4 };
            mth_floor(d7 / y_scale + 1.0E-7_f32 as f64) as f64 * y_scale
        } else {
            0.0
        };
        self.sample_and_lerp(i, j, k, d3, d4 - d6, d5, d4)
    }

    #[inline(always)]
    #[allow(clippy::too_many_arguments)]
    fn sample_and_lerp(&self, x: i32, y: i32, z: i32, fx: f64, fy: f64, fz: f64, fy_orig: f64) -> f64 {
        let i = self.perm(x);
        let j = self.perm(x + 1);
        let k = self.perm(i + y);
        let l = self.perm(i + y + 1);
        let i1 = self.perm(j + y);
        let j1 = self.perm(j + y + 1);
        let d0 = grad_dot(self.perm(k + z), fx, fy, fz);
        let d1 = grad_dot(self.perm(i1 + z), fx - 1.0, fy, fz);
        let d2 = grad_dot(self.perm(l + z), fx, fy - 1.0, fz);
        let d3 = grad_dot(self.perm(j1 + z), fx - 1.0, fy - 1.0, fz);
        let d4 = grad_dot(self.perm(k + z + 1), fx, fy, fz - 1.0);
        let d5 = grad_dot(self.perm(i1 + z + 1), fx - 1.0, fy, fz - 1.0);
        let d6 = grad_dot(self.perm(l + z + 1), fx, fy - 1.0, fz - 1.0);
        let d7 = grad_dot(self.perm(j1 + z + 1), fx - 1.0, fy - 1.0, fz - 1.0);
        let d8 = smoothstep(fx);
        let d9 = smoothstep(fy_orig);
        let d10 = smoothstep(fz);
        lerp3(d8, d9, d10, d0, d1, d2, d3, d4, d5, d6, d7)
    }
}

/// `PerlinNoise.wrap`.
#[inline(always)]
pub fn wrap(d: f64) -> f64 {
    d - mth_lfloor(d / 3.3554432E7 + 0.5) as f64 * 3.3554432E7
}

#[derive(Clone, Debug)]
pub struct PerlinNoise {
    pub first_octave: i32,
    pub levels: Vec<Option<ImprovedNoise>>,
    pub amplitudes: Vec<f64>,
    pub lowest_freq_input_factor: f64,
    pub lowest_freq_value_factor: f64,
    pub max_value: f64,
}

impl PerlinNoise {
    /// `PerlinNoise.create(random, firstOctave, amplitudes)` (new initialization).
    pub fn new(r: &mut Xoroshiro, first_octave: i32, amplitudes: &[f64]) -> Self {
        let n = amplitudes.len();
        let pos = r.fork_positional();
        let levels = (0..n)
            .map(|k| {
                if amplitudes[k] != 0.0 {
                    Some(ImprovedNoise::new(&mut pos.from_hash_of(&format!("octave_{}", first_octave + k as i32))))
                } else {
                    None
                }
            })
            .collect();
        let lowest_freq_input_factor = 2f64.powi(first_octave);
        let lowest_freq_value_factor = 2f64.powi(n as i32 - 1) / (2f64.powi(n as i32) - 1.0);
        let mut s = Self {
            first_octave,
            levels,
            amplitudes: amplitudes.to_vec(),
            lowest_freq_input_factor,
            lowest_freq_value_factor,
            max_value: 0.0,
        };
        s.max_value = s.edge_value(2.0);
        s
    }

    pub fn edge_value(&self, d: f64) -> f64 {
        let mut sum = 0.0;
        let mut amp = self.lowest_freq_value_factor;
        for (i, l) in self.levels.iter().enumerate() {
            if l.is_some() {
                sum += self.amplitudes[i] * d * amp;
            }
            amp /= 2.0;
        }
        sum
    }

    #[inline]
    pub fn get_value(&self, x: f64, y: f64, z: f64) -> f64 {
        let mut sum = 0.0;
        let mut freq = self.lowest_freq_input_factor;
        let mut amp = self.lowest_freq_value_factor;
        for (i, l) in self.levels.iter().enumerate() {
            if let Some(nz) = l {
                let v = nz.noise(wrap(x * freq), wrap(y * freq), wrap(z * freq));
                sum += self.amplitudes[i] * v * amp;
            }
            freq *= 2.0;
            amp /= 2.0;
        }
        sum
    }

    /// The octave `i`'s ImprovedNoise (index into amplitudes).
    pub fn level(&self, i: usize) -> Option<&ImprovedNoise> {
        self.levels.get(i).and_then(|l| l.as_ref())
    }
}

pub const NORMAL_INPUT_FACTOR: f64 = 1.0181268882175227;

#[derive(Clone, Debug)]
pub struct NormalNoise {
    pub first: PerlinNoise,
    pub second: PerlinNoise,
    pub value_factor: f64,
    pub max_value: f64,
}

#[inline]
fn expected_deviation(octaves: i32) -> f64 {
    0.1 * (1.0 + 1.0 / (octaves + 1) as f64)
}

impl NormalNoise {
    /// `NormalNoise.create(random, params)`.
    pub fn new(r: &mut Xoroshiro, first_octave: i32, amplitudes: &[f64]) -> Self {
        let first = PerlinNoise::new(r, first_octave, amplitudes);
        let second = PerlinNoise::new(r, first_octave, amplitudes);
        let mut lo = i32::MAX;
        let mut hi = i32::MIN;
        for (k, a) in amplitudes.iter().enumerate() {
            if *a != 0.0 {
                lo = lo.min(k as i32);
                hi = hi.max(k as i32);
            }
        }
        let value_factor = 0.16666666666666666 / expected_deviation(hi - lo);
        let max_value = (first.max_value + second.max_value) * value_factor;
        Self { first, second, value_factor, max_value }
    }

    #[inline]
    pub fn get_value(&self, x: f64, y: f64, z: f64) -> f64 {
        let d0 = x * NORMAL_INPUT_FACTOR;
        let d1 = y * NORMAL_INPUT_FACTOR;
        let d2 = z * NORMAL_INPUT_FACTOR;
        (self.first.get_value(x, y, z) + self.second.get_value(d0, d1, d2)) * self.value_factor
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lemire_bound_in_range() {
        let mut x = Xoroshiro::from_seed(1);
        for b in 1..300 {
            let v = x.xs_next_int_bound(b);
            assert!((0..b).contains(&v));
        }
    }

    #[test]
    fn get_seed_matches_known() {
        // Mth.getSeed(0,0,0) == 0
        assert_eq!(get_seed(0, 0, 0), 0);
    }
}
