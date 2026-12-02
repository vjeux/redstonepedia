//! Minecraft's random number generators, bit-exact with the Java code.
//!
//! * `Xoroshiro`: `Xoroshiro128PlusPlus` seeded like `XoroshiroRandomSource.setSeed(long)`
//!   (`RandomSupport.upgradeSeedTo128bit`: unmixed (seed ^ SILVER, +GOLDEN), then Stafford13).
//! * `XRand`: `WorldgenRandom` wrapping a Xoroshiro source. Every `next(bits)` draws ONE 64-bit
//!   output and keeps its top `bits`; `nextInt/nextLong/nextFloat/nextDouble` are the
//!   `BitRandomSource` defaults built on `next(bits)` (so `nextDouble` costs two outputs).
//! * `JavaRandom`: the 48-bit LCG (`LegacyRandomSource`, `java.util.Random`).

pub const GOLDEN_RATIO_64: u64 = 0x9E37_79B9_7F4A_7C15; // -7046029254386353131L
pub const SILVER_RATIO_64: u64 = 0x6A09_E667_F3BC_C909; //  7640891576956012809L
pub const STAFFORD_1: u64 = 0xBF58_476D_1CE4_E5B9; // -4658895280553007687L
pub const STAFFORD_2: u64 = 0x94D0_49BB_1331_11EB; // -7723592293110705685L

/// `BitRandomSource.FLOAT_MULTIPLIER` = 5.9604645E-8F (exactly 2^-24).
pub const FLOAT_MULTIPLIER: f32 = 5.960_464_5E-8_f32;

/// `BitRandomSource.DOUBLE_MULTIPLIER` = `(double)1.110223E-16F`: a FLOAT literal widened to
/// double. It rounds to exactly 2^-53 (see the test); kept as the f32 literal so the value is
/// derived the same way javac derives it (both parse with correct rounding).
#[inline(always)]
pub fn double_multiplier() -> f64 {
    1.110_223E-16_f32 as f64
}

#[inline(always)]
pub fn mix_stafford13(mut z: u64) -> u64 {
    z = (z ^ (z >> 30)).wrapping_mul(STAFFORD_1);
    z = (z ^ (z >> 27)).wrapping_mul(STAFFORD_2);
    z ^ (z >> 31)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Xoroshiro {
    pub lo: u64,
    pub hi: u64,
}

impl Xoroshiro {
    /// `new XoroshiroRandomSource(seed)` / `setSeed(seed)`.
    #[inline(always)]
    pub fn from_seed(seed: u64) -> Self {
        let lo = seed ^ SILVER_RATIO_64;
        let hi = lo.wrapping_add(GOLDEN_RATIO_64);
        Self::from_parts(mix_stafford13(lo), mix_stafford13(hi))
    }

    /// `new Xoroshiro128PlusPlus(lo, hi)` (an all-zero state is replaced, as in Java).
    #[inline(always)]
    pub fn from_parts(lo: u64, hi: u64) -> Self {
        if lo | hi == 0 {
            Self { lo: GOLDEN_RATIO_64, hi: SILVER_RATIO_64 }
        } else {
            Self { lo, hi }
        }
    }

    #[inline(always)]
    pub fn next_u64(&mut self) -> u64 {
        let l = self.lo;
        let mut h = self.hi;
        let n = l.wrapping_add(h).rotate_left(17).wrapping_add(l);
        h ^= l;
        self.lo = l.rotate_left(49) ^ h ^ (h << 21);
        self.hi = h.rotate_left(28);
        n
    }

    /// `XoroshiroRandomSource.nextLong()` is the raw output.
    #[inline(always)]
    pub fn next_long(&mut self) -> i64 {
        self.next_u64() as i64
    }
}

/// `WorldgenRandom(new XoroshiroRandomSource(..))`: the `BitRandomSource` API over Xoroshiro.
#[derive(Clone, Copy, Debug)]
pub struct XRand {
    pub x: Xoroshiro,
}

impl XRand {
    #[inline(always)]
    pub fn new(seed: u64) -> Self {
        Self { x: Xoroshiro::from_seed(seed) }
    }

    /// `WorldgenRandom.next(bits)`: `(int)(source.nextLong() >>> 64 - bits)`.
    #[inline(always)]
    pub fn next_bits(&mut self, bits: u32) -> i32 {
        (self.x.next_u64() >> (64 - bits)) as i32
    }

    #[inline(always)]
    pub fn next_int(&mut self) -> i32 {
        self.next_bits(32)
    }

    /// `BitRandomSource.nextInt(bound)`.
    #[inline(always)]
    pub fn next_int_bound(&mut self, bound: i32) -> i32 {
        debug_assert!(bound > 0);
        if bound & (bound - 1) == 0 {
            ((bound as i64 * self.next_bits(31) as i64) >> 31) as i32
        } else {
            loop {
                let i = self.next_bits(31);
                let j = i % bound;
                if i.wrapping_sub(j).wrapping_add(bound - 1) >= 0 {
                    return j;
                }
            }
        }
    }

    /// `BitRandomSource.nextLong()`: two `next(32)`; the low int is SIGN-extended.
    #[inline(always)]
    pub fn next_long(&mut self) -> i64 {
        let i = self.next_bits(32);
        let j = self.next_bits(32);
        ((i as i64) << 32).wrapping_add(j as i64)
    }

    #[inline(always)]
    pub fn next_boolean(&mut self) -> bool {
        self.next_bits(1) != 0
    }

    #[inline(always)]
    pub fn next_float(&mut self) -> f32 {
        self.next_bits(24) as f32 * FLOAT_MULTIPLIER
    }

    #[inline(always)]
    pub fn next_double(&mut self) -> f64 {
        let i = self.next_bits(26);
        let j = self.next_bits(27);
        let k = ((i as i64) << 27) + j as i64;
        k as f64 * double_multiplier()
    }
}

/// `java.util.Random` / `LegacyRandomSource` (48-bit LCG).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct JavaRandom {
    pub seed: u64,
}

pub const LCG_MULT: u64 = 0x5_DEEC_E66D;
pub const LCG_ADD: u64 = 0xB;
pub const LCG_MASK: u64 = (1 << 48) - 1;

impl JavaRandom {
    pub fn new(seed: u64) -> Self {
        Self { seed: (seed ^ LCG_MULT) & LCG_MASK }
    }

    #[inline(always)]
    pub fn next_bits(&mut self, bits: u32) -> i32 {
        self.seed = self.seed.wrapping_mul(LCG_MULT).wrapping_add(LCG_ADD) & LCG_MASK;
        (self.seed >> (48 - bits)) as i64 as i32
    }

    #[inline(always)]
    pub fn next_int_bound(&mut self, bound: i32) -> i32 {
        if bound & (bound - 1) == 0 {
            ((bound as i64 * self.next_bits(31) as i64) >> 31) as i32
        } else {
            loop {
                let i = self.next_bits(31);
                let j = i % bound;
                if i.wrapping_sub(j).wrapping_add(bound - 1) >= 0 {
                    return j;
                }
            }
        }
    }

    #[inline(always)]
    pub fn next_long(&mut self) -> i64 {
        let i = self.next_bits(32);
        let j = self.next_bits(32);
        ((i as i64) << 32).wrapping_add(j as i64)
    }

    #[inline(always)]
    pub fn next_float(&mut self) -> f32 {
        self.next_bits(24) as f32 * FLOAT_MULTIPLIER
    }

    /// `LegacyRandomSource` uses the `BitRandomSource` nextDouble (float-literal multiplier).
    #[inline(always)]
    pub fn next_double(&mut self) -> f64 {
        let i = self.next_bits(26);
        let j = self.next_bits(27);
        let k = ((i as i64) << 27) + j as i64;
        k as f64 * double_multiplier()
    }
}

/// `nextLong()` of a `WorldgenRandom` over Xoroshiro, as used by `setDecorationSeed`.
#[inline(always)]
pub fn next_long_j(x: &mut Xoroshiro) -> u64 {
    let i = (x.next_u64() >> 32) as i32;
    let j = (x.next_u64() >> 32) as i32;
    ((i as i64) << 32).wrapping_add(j as i64) as u64
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn java_random_matches_jdk() {
        // new java.util.Random(0).nextInt() == -1155484576, nextInt() == -723955400
        let mut r = JavaRandom::new(0);
        assert_eq!(r.next_bits(32), -1155484576);
        assert_eq!(r.next_bits(32), -723955400);
        // new Random(42).nextInt(10) == 0, then 3
        let mut r = JavaRandom::new(42);
        assert_eq!(r.next_int_bound(10), 0);
        assert_eq!(r.next_int_bound(10), 3);
    }

    #[test]
    fn double_multiplier_is_the_float_literal() {
        // 1.110223E-16F rounds to exactly 2^-53 (2^-53 - 1.110223e-16 = 0.37 ulp of float),
        // so the widened literal is the exact unit.
        assert_eq!(double_multiplier(), 1.0 / (1u64 << 53) as f64);
    }

    #[test]
    fn float_multiplier_is_exact() {
        assert_eq!(FLOAT_MULTIPLIER as f64, 1.0 / (1u64 << 24) as f64);
    }
}
