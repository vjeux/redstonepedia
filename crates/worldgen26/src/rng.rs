//! The game's random sources for terrain, bit-exact: `Xoroshiro128PlusPlus` with the
//! `XoroshiroRandomSource` API (NOT the `WorldgenRandom` one), its positional factory
//! (`XoroshiroPositionalRandomFactory`: `at`, `fromHashOf`), `RandomSupport.seedFromHashOf` (MD5)
//! and `Mth.getSeed`.

pub const GOLDEN_RATIO_64: u64 = 0x9E37_79B9_7F4A_7C15; // -7046029254386353131L
pub const SILVER_RATIO_64: u64 = 0x6A09_E667_F3BC_C909; // 7640891576956012809L

/// `RandomSupport.mixStafford13`.
#[inline(always)]
pub fn mix_stafford13(mut z: u64) -> u64 {
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}

/// `XoroshiroRandomSource` over `Xoroshiro128PlusPlus`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Xoroshiro {
    pub lo: u64,
    pub hi: u64,
}

impl Xoroshiro {
    /// `new XoroshiroRandomSource(long seed)`: `RandomSupport.upgradeSeedTo128bit` (mixed).
    pub fn from_seed(seed: i64) -> Self {
        let lo = seed as u64 ^ SILVER_RATIO_64;
        let hi = lo.wrapping_add(GOLDEN_RATIO_64);
        Self::from_parts(mix_stafford13(lo), mix_stafford13(hi))
    }

    /// `new Xoroshiro128PlusPlus(lo, hi)`: an all-zero state is replaced.
    #[inline(always)]
    pub fn from_parts(lo: u64, hi: u64) -> Self {
        if lo | hi == 0 { Self { lo: GOLDEN_RATIO_64, hi: SILVER_RATIO_64 } } else { Self { lo, hi } }
    }

    #[inline(always)]
    pub fn next_long(&mut self) -> i64 {
        let s0 = self.lo;
        let mut s1 = self.hi;
        let result = s0.wrapping_add(s1).rotate_left(17).wrapping_add(s0);
        s1 ^= s0;
        self.lo = s0.rotate_left(49) ^ s1 ^ (s1 << 21);
        self.hi = s1.rotate_left(28);
        result as i64
    }

    /// `nextInt()`: the low 32 bits of `nextLong()`.
    #[inline(always)]
    pub fn next_int(&mut self) -> i32 {
        self.next_long() as i32
    }

    /// `XoroshiroRandomSource.nextInt(bound)` (Lemire's method on `nextInt()`).
    pub fn next_int_bound(&mut self, bound: i32) -> i32 {
        assert!(bound > 0, "Bound must be positive");
        let b = bound as i64;
        let mut random_bits = self.next_int() as u32 as i64;
        let mut multiplied = random_bits.wrapping_mul(b);
        let mut fractional = multiplied & 0xFFFF_FFFF;
        if fractional < b {
            let unbiased_start = ((!bound).wrapping_add(1) as u32 % bound as u32) as i64;
            while fractional < unbiased_start {
                random_bits = self.next_int() as u32 as i64;
                multiplied = random_bits.wrapping_mul(b);
                fractional = multiplied & 0xFFFF_FFFF;
            }
        }
        (multiplied >> 32) as i32
    }

    /// `nextDouble()`: `nextBits(53) * 1.110223E-16F` (a float literal widened: exactly 2^-53).
    #[inline(always)]
    pub fn next_double(&mut self) -> f64 {
        ((self.next_long() as u64) >> 11) as f64 * (1.110_223E-16_f32 as f64)
    }

    /// `forkPositional()`.
    pub fn fork_positional(&mut self) -> PosFactory {
        let lo = self.next_long() as u64;
        let hi = self.next_long() as u64;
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
    /// `at(x, y, z)` = `new XoroshiroRandomSource(Mth.getSeed(x, y, z) ^ seedLo, seedHi)`.
    #[inline(always)]
    pub fn at(&self, x: i32, y: i32, z: i32) -> Xoroshiro {
        Xoroshiro::from_parts(get_seed(x, y, z) as u64 ^ self.lo, self.hi)
    }

    /// `fromHashOf(name)`: the MD5 of the name xor (seedLo, seedHi), unmixed.
    pub fn from_hash_of(&self, name: &str) -> Xoroshiro {
        let (a, b) = seed_from_hash_of(name);
        Xoroshiro::from_parts(a ^ self.lo, b ^ self.hi)
    }
}

/// `Mth.getSeed(x, y, z)`.
#[inline(always)]
pub fn get_seed(x: i32, y: i32, z: i32) -> i64 {
    let mut seed = (x.wrapping_mul(3_129_871) as i64) ^ (z as i64).wrapping_mul(116_129_781) ^ y as i64;
    seed = seed.wrapping_mul(seed).wrapping_mul(42_317_861).wrapping_add(seed.wrapping_mul(11));
    seed >> 16
}

/// `RandomSupport.seedFromHashOf(name)`: Guava's MD5 of the UTF-8 name as two big-endian longs.
pub fn seed_from_hash_of(name: &str) -> (u64, u64) {
    let h = md5(name.as_bytes());
    (u64::from_be_bytes(h[..8].try_into().unwrap()), u64::from_be_bytes(h[8..].try_into().unwrap()))
}

const MD5_S: [u32; 64] = [
    7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22, 5, 9, 14, 20, 5, 9, 14, 20, 5, 9, 14, 20, 5, 9, 14, 20, 4, 11, 16, 23, 4, 11, 16,
    23, 4, 11, 16, 23, 4, 11, 16, 23, 6, 10, 15, 21, 6, 10, 15, 21, 6, 10, 15, 21, 6, 10, 15, 21,
];

const MD5_K: [u32; 64] = [
    0xd76aa478, 0xe8c7b756, 0x242070db, 0xc1bdceee, 0xf57c0faf, 0x4787c62a, 0xa8304613, 0xfd469501, 0x698098d8, 0x8b44f7af, 0xffff5bb1, 0x895cd7be,
    0x6b901122, 0xfd987193, 0xa679438e, 0x49b40821, 0xf61e2562, 0xc040b340, 0x265e5a51, 0xe9b6c7aa, 0xd62f105d, 0x02441453, 0xd8a1e681, 0xe7d3fbc8,
    0x21e1cde6, 0xc33707d6, 0xf4d50d87, 0x455a14ed, 0xa9e3e905, 0xfcefa3f8, 0x676f02d9, 0x8d2a4c8a, 0xfffa3942, 0x8771f681, 0x6d9d6122, 0xfde5380c,
    0xa4beea44, 0x4bdecfa9, 0xf6bb4b60, 0xbebfbc70, 0x289b7ec6, 0xeaa127fa, 0xd4ef3085, 0x04881d05, 0xd9d4d039, 0xe6db99e5, 0x1fa27cf8, 0xc4ac5665,
    0xf4292244, 0x432aff97, 0xab9423a7, 0xfc93a039, 0x655b59c3, 0x8f0ccc92, 0xffeff47d, 0x85845dd1, 0x6fa87e4f, 0xfe2ce6e0, 0xa3014314, 0x4e0811a1,
    0xf7537e82, 0xbd3af235, 0x2ad7d2bb, 0xeb86d391,
];

/// MD5 (RFC 1321).
pub fn md5(data: &[u8]) -> [u8; 16] {
    let (mut a0, mut b0, mut c0, mut d0): (u32, u32, u32, u32) = (0x67452301, 0xefcdab89, 0x98badcfe, 0x10325476);
    let mut msg = data.to_vec();
    let bit_len = (data.len() as u64).wrapping_mul(8);
    msg.push(0x80);
    while msg.len() % 64 != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bit_len.to_le_bytes());
    for chunk in msg.chunks(64) {
        let mut m = [0u32; 16];
        for (i, w) in m.iter_mut().enumerate() {
            *w = u32::from_le_bytes([chunk[4 * i], chunk[4 * i + 1], chunk[4 * i + 2], chunk[4 * i + 3]]);
        }
        let (mut a, mut b, mut c, mut d) = (a0, b0, c0, d0);
        for i in 0..64 {
            let (f, g) = match i / 16 {
                0 => ((b & c) | (!b & d), i),
                1 => ((d & b) | (!d & c), (5 * i + 1) % 16),
                2 => (b ^ c ^ d, (3 * i + 5) % 16),
                _ => (c ^ (b | !d), (7 * i) % 16),
            };
            let f2 = f.wrapping_add(a).wrapping_add(MD5_K[i]).wrapping_add(m[g]);
            a = d;
            d = c;
            c = b;
            b = b.wrapping_add(f2.rotate_left(MD5_S[i]));
        }
        a0 = a0.wrapping_add(a);
        b0 = b0.wrapping_add(b);
        c0 = c0.wrapping_add(c);
        d0 = d0.wrapping_add(d);
    }
    let mut out = [0u8; 16];
    out[..4].copy_from_slice(&a0.to_le_bytes());
    out[4..8].copy_from_slice(&b0.to_le_bytes());
    out[8..12].copy_from_slice(&c0.to_le_bytes());
    out[12..].copy_from_slice(&d0.to_le_bytes());
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hex(b: &[u8]) -> String {
        b.iter().map(|x| format!("{x:02x}")).collect()
    }

    #[test]
    fn md5_rfc_vectors() {
        assert_eq!(hex(&md5(b"")), "d41d8cd98f00b204e9800998ecf8427e");
        assert_eq!(hex(&md5(b"abc")), "900150983cd24fb0d6963f7d28e17f72");
        assert_eq!(hex(&md5(b"The quick brown fox jumps over the lazy dog")), "9e107d9d372bb6826bd81d3542a419d6");
    }

    #[test]
    fn double_unit_is_exact() {
        assert_eq!(1.110_223E-16_f32 as f64, 1.0 / (1u64 << 53) as f64);
    }
}
