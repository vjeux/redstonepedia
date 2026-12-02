//! The lava lake placed features of the overworld's LAKES decoration step.
//!
//! Per chunk (`ChunkGenerator.applyBiomeDecoration`): `WorldgenRandom` over Xoroshiro,
//! `setDecorationSeed(worldSeed, 16cx, 16cz)` then `setFeatureSeed(decorationSeed, index, step)`.
//! `lake_lava_surface` = rarity_filter(200), in_square, heightmap WORLD_SURFACE_WG, biome;
//! the `lake` feature then draws its ellipsoids from the same random.

use crate::rng::{next_long_j, XRand, Xoroshiro, FLOAT_MULTIPLIER};

/// `GenerationStep.Decoration.LAKES.ordinal()`.
pub const STEP_LAKES: u64 = 1;
/// Indices of the two lakes in the overworld's sorted LAKES step (FeatureSorter).
pub const IDX_LAKE_LAVA_UNDERGROUND: u64 = 0;
pub const IDX_LAKE_LAVA_SURFACE: u64 = 1;
pub const SURFACE_CHANCE: u32 = 200;
pub const UNDERGROUND_CHANCE: u32 = 9;

/// Per-world constants of `setDecorationSeed`.
#[derive(Clone, Copy, Debug)]
pub struct World {
    pub seed: u64,
    /// `nextLong() | 1` twice from `XoroshiroRandomSource(seed)`.
    pub a: u64,
    pub b: u64,
}

impl World {
    pub fn new(seed: u64) -> Self {
        let mut x = Xoroshiro::from_seed(seed);
        let a = next_long_j(&mut x) | 1;
        let b = next_long_j(&mut x) | 1;
        Self { seed, a, b }
    }

    /// `setDecorationSeed(seed, 16cx, 16cz)` = `(x * a + z * b) ^ seed`.
    #[inline(always)]
    pub fn decoration_seed(&self, cx: i32, cz: i32) -> u64 {
        let x = (cx as i64 * 16) as u64;
        let z = (cz as i64 * 16) as u64;
        x.wrapping_mul(self.a).wrapping_add(z.wrapping_mul(self.b)) ^ self.seed
    }

    /// `setFeatureSeed(decorationSeed, index, step)` = `decorationSeed + index + 10000 * step`.
    #[inline(always)]
    pub fn feature_seed(&self, cx: i32, cz: i32, index: u64, step: u64) -> u64 {
        self.decoration_seed(cx, cz).wrapping_add(index + 10000 * step)
    }
}

/// `random.nextFloat() < 1.0F / chance` <=> `(out >>> 40) < rarity_k(chance)` for the first
/// Xoroshiro output (both sides are exact in float: k * 2^-24).
pub fn rarity_k(chance: u32) -> u64 {
    let p = 1.0f32 / chance as f32;
    let mut k = (p as f64 * (1u64 << 24) as f64) as u64;
    while k > 0 && !((k - 1) as f32 * FLOAT_MULTIPLIER < p) {
        k -= 1;
    }
    while (k as f32) * FLOAT_MULTIPLIER < p {
        k += 1;
    }
    k
}

/// A lake whose placement passed the rarity filter: box origin (before `below(4)`) at
/// block (16cx + ox, ?, 16cz + oz); `rng` is positioned at the lake feature's first draw.
#[derive(Clone, Copy, Debug)]
pub struct Attempt {
    pub cx: i32,
    pub cz: i32,
    pub ox: u8,
    pub oz: u8,
    pub rng: XRand,
}

impl Attempt {
    pub fn block_x(&self) -> i32 {
        self.cx * 16 + self.ox as i32
    }
    pub fn block_z(&self) -> i32 {
        self.cz * 16 + self.oz as i32
    }
}

/// The lake placement draws (rarity, in_square) for chunk (cx, cz) and feature `index`.
#[inline]
pub fn attempt(world: &World, cx: i32, cz: i32, index: u64, chance: u32) -> Option<Attempt> {
    let mut rng = XRand::new(world.feature_seed(cx, cz, index, STEP_LAKES));
    if !(rng.next_float() < 1.0f32 / chance as f32) {
        return None;
    }
    let ox = rng.next_int_bound(16) as u8;
    let oz = rng.next_int_bound(16) as u8;
    Some(Attempt { cx, cz, ox, oz, rng })
}

pub fn surface_attempt(world: &World, cx: i32, cz: i32) -> Option<Attempt> {
    attempt(world, cx, cz, IDX_LAKE_LAVA_SURFACE, SURFACE_CHANCE)
}

/// The lake's 16x8x16 grid: `layers[y][x]` bit `z`. Lava at y 1..=3, cave air at y 4..=6.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LakeShape {
    pub layers: [[u16; 16]; 8],
    pub ellipsoids: u8,
}

pub const LAVA_TOP: usize = 3;

impl LakeShape {
    #[inline]
    pub fn get(&self, x: usize, y: usize, z: usize) -> bool {
        self.layers[y][x] >> z & 1 != 0
    }

    /// Lava blocks (y < 4).
    pub fn lava_volume(&self) -> u32 {
        (1..4).map(|y| self.layers[y].iter().map(|r| r.count_ones()).sum::<u32>()).sum()
    }

    /// Columns with lava: the top lava layer contains the lower ones (every ellipsoid's
    /// center is at y >= 3, so its cross-section shrinks downward), so this is layer 3.
    pub fn top_area(&self) -> u32 {
        self.layers[LAVA_TOP].iter().map(|r| r.count_ones()).sum()
    }
}

/// `LakeFeature.place`'s grid: `nextInt(4) + 4` ellipsoids, 6 `nextDouble`s each.
pub fn lake_shape(rng: &mut XRand) -> LakeShape {
    lake_shape_ys(rng, 1..7)
}

/// The grid's lava half only (y 1..=3; the same draws): enough to count or union a lake's lava.
/// Each (x, y) line of an ellipsoid is one z interval (|z - zp| < hz sqrt(1 - dx^2 - dy^2)) set as
/// a bit range: ~14x fewer evaluations than the cell loop; a cell exactly on an ellipsoid's
/// boundary may round the other way (stage A's estimate only: stage B uses `lake_shape`).
pub fn lake_lava_shape(rng: &mut XRand) -> LakeShape {
    let mut layers = [[0u16; 16]; 8];
    let count = rng.next_int_bound(4) + 4;
    for _ in 0..count {
        let sx = rng.next_double() * 6.0 + 3.0;
        let sy = rng.next_double() * 4.0 + 2.0;
        let sz = rng.next_double() * 6.0 + 3.0;
        let px = rng.next_double() * (16.0 - sx - 2.0) + 1.0 + sx / 2.0;
        let py = rng.next_double() * (8.0 - sy - 4.0) + 2.0 + sy / 2.0;
        let pz = rng.next_double() * (16.0 - sz - 2.0) + 1.0 + sz / 2.0;
        let (hx, hy, hz) = (sx / 2.0, sy / 2.0, sz / 2.0);
        for (y, layer) in layers.iter_mut().enumerate().take(4).skip(1) {
            let dy = (y as f64 - py) / hy;
            let ry = 1.0 - dy * dy;
            if ry <= 0.0 {
                continue;
            }
            for (x, row) in layer.iter_mut().enumerate().take(15).skip(1) {
                let dx = (x as f64 - px) / hx;
                let r = ry - dx * dx;
                if r <= 0.0 {
                    continue;
                }
                let wz = hz * r.sqrt();
                let lo = ((pz - wz).floor() as i32 + 1).max(1);
                let hi = ((pz + wz).ceil() as i32 - 1).min(14);
                if lo <= hi {
                    *row |= ((1u32 << (hi + 1)) - (1u32 << lo)) as u16;
                }
            }
        }
    }
    LakeShape { layers, ellipsoids: count as u8 }
}

#[allow(dead_code)]
fn lake_lava_shape_exact(rng: &mut XRand) -> LakeShape {
    lake_shape_ys(rng, 1..4)
}

fn lake_shape_ys(rng: &mut XRand, ys: std::ops::Range<usize>) -> LakeShape {
    let mut layers = [[0u16; 16]; 8];
    let count = rng.next_int_bound(4) + 4;
    for _ in 0..count {
        let sx = rng.next_double() * 6.0 + 3.0;
        let sy = rng.next_double() * 4.0 + 2.0;
        let sz = rng.next_double() * 6.0 + 3.0;
        let px = rng.next_double() * (16.0 - sx - 2.0) + 1.0 + sx / 2.0;
        let py = rng.next_double() * (8.0 - sy - 4.0) + 2.0 + sy / 2.0;
        let pz = rng.next_double() * (16.0 - sz - 2.0) + 1.0 + sz / 2.0;
        let hx = sx / 2.0;
        let hy = sy / 2.0;
        let hz = sz / 2.0;
        for x in 1..15usize {
            let dx = (x as f64 - px) / hx;
            let dx2 = dx * dx;
            for z in 1..15usize {
                let dz = (z as f64 - pz) / hz;
                let dz2 = dz * dz;
                for y in ys.clone() {
                    let dy = (y as f64 - py) / hy;
                    // Java: dx * dx + dy * dy + dz * dz, left to right.
                    let d = dx2 + dy * dy + dz2;
                    if d < 1.0 {
                        layers[y][x] |= 1 << z;
                    }
                }
            }
        }
    }
    LakeShape { layers, ellipsoids: count as u8 }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rarity_k_is_the_float_boundary() {
        let k = rarity_k(200);
        assert!(((k - 1) as f32) * FLOAT_MULTIPLIER < 1.0f32 / 200.0);
        assert!(!((k as f32) * FLOAT_MULTIPLIER < 1.0f32 / 200.0));
        assert_eq!(k, 83887);
        assert_eq!(rarity_k(9), 1864136);
    }

    #[test]
    fn attempt_matches_rarity_k() {
        let w = World::new(12345);
        let k = rarity_k(200);
        for cx in -300..300 {
            let f = w.feature_seed(cx, 7, IDX_LAKE_LAVA_SURFACE, STEP_LAKES);
            let out = Xoroshiro::from_seed(f).next_u64();
            assert_eq!(surface_attempt(&w, cx, 7).is_some(), (out >> 40) < k);
        }
    }

    #[test]
    fn lava_shape_is_the_lava_half_of_the_shape() {
        // the interval form agrees with the game's cell loop but for cells on a boundary
        let (mut cells, mut diff) = (0u32, 0u32);
        for s in 0..20000u64 {
            let seed = s.wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ 0x1234;
            let full = lake_shape(&mut XRand::new(seed));
            let lava = lake_lava_shape(&mut XRand::new(seed));
            let exact = lake_lava_shape_exact(&mut XRand::new(seed));
            assert_eq!(full.layers[1..4], exact.layers[1..4]);
            assert!(lava.layers[4..].iter().all(|l| l.iter().all(|&r| r == 0)));
            assert_eq!(lava.ellipsoids, full.ellipsoids);
            cells += full.lava_volume();
            for y in 1..4 {
                for x in 0..16 {
                    diff += (full.layers[y][x] ^ lava.layers[y][x]).count_ones();
                }
            }
        }
        assert!(diff * 10_000 <= cells, "{diff} of {cells} lava cells differ");
    }

    #[test]
    fn lower_lava_layers_are_inside_the_top_one() {
        for s in 0..2000u64 {
            let sh = lake_shape(&mut XRand::new(s.wrapping_mul(0x9E37_79B9_7F4A_7C15)));
            for x in 0..16 {
                assert_eq!(sh.layers[2][x] & !sh.layers[3][x], 0);
                assert_eq!(sh.layers[1][x] & !sh.layers[2][x], 0);
            }
        }
    }
}
