//! The highest naturally generated block of the overworld.
//!
//! The terrain fades to air between y 240 and 256 (`overworld/final_density` lerps the terrain
//! density to -0.078125 there), so no terrain block stands above y 255. What can stand higher is
//! a pillager outpost on a peak: `#is_mountain` (jagged, frozen and stony peaks among them) is in
//! `#has_structure/pillager_outpost`, the outpost's base plate goes on the terrain at its centre
//! (`project_start_to_heightmap: WORLD_SURFACE_WG`) and its watchtower rises above it. This module
//! finds the outposts whose centre column is highest: their placement (`random_spread` 32/8 with
//! the legacy frequency reducer and the villages' 10-chunk exclusion zone), their centre
//! (`JigsawPlacement.addPieces`) and the terrain there (worldgen26).

use std::sync::Mutex;
use std::sync::atomic::{AtomicI32, AtomicU64, AtomicUsize, Ordering};

/// `LegacyRandomSource`: java.util.Random's generator.
#[derive(Clone, Copy)]
pub struct JavaRandom(u64);

const MULT: u64 = 0x5DEECE66D;
const MASK: u64 = (1 << 48) - 1;

impl JavaRandom {
    pub fn new(seed: i64) -> JavaRandom {
        JavaRandom((seed as u64 ^ MULT) & MASK)
    }

    pub fn set_seed(&mut self, seed: i64) {
        self.0 = (seed as u64 ^ MULT) & MASK;
    }

    #[inline(always)]
    fn next(&mut self, bits: u32) -> i32 {
        self.0 = self.0.wrapping_mul(MULT).wrapping_add(0xB) & MASK;
        (self.0 >> (48 - bits)) as u32 as i32
    }

    pub fn next_int(&mut self) -> i32 {
        self.next(32)
    }

    pub fn next_int_bound(&mut self, bound: i32) -> i32 {
        if bound & (bound - 1) == 0 {
            return ((bound as i64 * self.next(31) as i64) >> 31) as i32;
        }
        loop {
            let s = self.next(31);
            let m = s % bound;
            if s.wrapping_sub(m).wrapping_add(bound - 1) >= 0 {
                return m;
            }
        }
    }

    pub fn next_long(&mut self) -> i64 {
        let hi = self.next(32) as i64;
        let lo = self.next(32) as i64;
        (hi << 32).wrapping_add(lo)
    }

    /// `WorldgenRandom.setLargeFeatureWithSalt`.
    pub fn set_large_feature_with_salt(&mut self, seed: i64, x: i32, z: i32, salt: i32) {
        self.set_seed((x as i64).wrapping_mul(341873128712).wrapping_add((z as i64).wrapping_mul(132897987541)).wrapping_add(seed).wrapping_add(salt as i64));
    }

    /// `WorldgenRandom.setLargeFeatureSeed`.
    pub fn set_large_feature_seed(&mut self, seed: i64, cx: i32, cz: i32) {
        self.set_seed(seed);
        let (a, b) = (self.next_long(), self.next_long());
        self.set_seed((cx as i64).wrapping_mul(a) ^ (cz as i64).wrapping_mul(b) ^ seed);
    }
}

pub const OUTPOST_SALT: i32 = 165745296;
pub const VILLAGE_SALT: i32 = 10387312;

/// `RandomSpreadStructurePlacement.getPotentialStructureChunk` (linear spread) of grid cell
/// (gx, gz).
pub fn spread_chunk(seed: i64, gx: i32, gz: i32, spacing: i32, separation: i32, salt: i32) -> (i32, i32) {
    let mut r = JavaRandom::new(0);
    r.set_large_feature_with_salt(seed, gx, gz, salt);
    let lim = spacing - separation;
    let dx = r.next_int_bound(lim);
    let dz = r.next_int_bound(lim);
    (gx * spacing + dx, gz * spacing + dz)
}

/// `legacyPillagerOutpostReducer` at the outposts' frequency 0.2: one placement in five.
pub fn outpost_survives(seed: i64, cx: i32, cz: i32) -> bool {
    let (a, b) = (cx >> 4, cz >> 4);
    let mut r = JavaRandom::new(((a ^ b.wrapping_shl(4)) as i64) ^ seed);
    r.next_int();
    r.next_int_bound(5) == 0
}

/// The outposts' `exclusion_zone`: a village placement chunk (spacing 34, separation 8) within
/// `range` chunks (`hasStructureChunkInRange`: placements only, biomes are not looked at).
pub fn village_within(seed: i64, cx: i32, cz: i32, range: i32) -> bool {
    for gx in (cx - range).div_euclid(34)..=(cx + range).div_euclid(34) {
        for gz in (cz - range).div_euclid(34)..=(cz + range).div_euclid(34) {
            let (vx, vz) = spread_chunk(seed, gx, gz, 34, 8, VILLAGE_SALT);
            if (vx - cx).abs() <= range && (vz - cz).abs() <= range {
                return true;
            }
        }
    }
    false
}

/// An outpost start: its chunk, its rotation (0 none, 1 clockwise 90, 2 180, 3 counterclockwise
/// 90) and the centre column of its base plate.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Outpost {
    pub cx: i32,
    pub cz: i32,
    pub rot: u8,
    pub x: i32,
    pub z: i32,
}

/// The outpost of grid cell (gx, gz) when its placement passes the frequency and the villages'
/// exclusion zone (its biome, read at its base, is not checked). `JigsawPlacement.addPieces`:
/// `Rotation.getRandom` on the structure's random (`setLargeFeatureSeed` of its chunk), the 16 x
/// 16 base plate rotated about the chunk's corner, the centre of its box (Java's division) where
/// the heightmap is read.
pub fn outpost(seed: i64, gx: i32, gz: i32) -> Option<Outpost> {
    let (cx, cz) = spread_chunk(seed, gx, gz, 32, 8, OUTPOST_SALT);
    if !outpost_survives(seed, cx, cz) || village_within(seed, cx, cz, 10) {
        return None;
    }
    let mut r = JavaRandom::new(0);
    r.set_large_feature_seed(seed, cx, cz);
    let rot = r.next_int_bound(4) as u8;
    let (x0, z0) = (cx * 16, cz * 16);
    let (xa, xb, za, zb) = match rot {
        0 => (x0, x0 + 15, z0, z0 + 15),
        1 => (x0 - 15, x0, z0, z0 + 15),
        2 => (x0 - 15, x0, z0 - 15, z0),
        _ => (x0, x0 + 15, z0 - 15, z0),
    };
    Some(Outpost { cx, cz, rot, x: (xa + xb) / 2, z: (za + zb) / 2 })
}

/// The grid cells of the outposts whose chunks lie in the world border (+-29,999,984 blocks).
pub fn world_cells() -> (i32, i32) {
    ((-1_874_999i32).div_euclid(32), 1_874_998i32.div_euclid(32))
}

/// The overworld's `sloped_cheese` (its terrain shape, before caves and the fade at the top) at
/// single points, for one seed.
pub struct Shape {
    prog: worldgen26::sampler::Program,
    sloped: worldgen26::sampler::S,
}

impl Shape {
    pub fn new(seed: i64) -> anyhow::Result<Shape> {
        let data = worldgen26::data::WorldData::v26_3();
        let random = worldgen26::rng::Xoroshiro::from_seed(seed).fork_positional();
        let mut c = worldgen26::sampler::Compiler::new(&data.reg, random);
        let sloped = c.sampler(&worldgen26::df::Df::Ref("minecraft:overworld/sloped_cheese".into()))?;
        let prog = c.finish()?;
        Ok(Shape { prog, sloped })
    }

    pub fn context(&self) -> worldgen26::sampler::Ctx {
        worldgen26::sampler::Ctx::new(self.prog.caches.len())
    }

    pub fn at(&self, c: &mut worldgen26::sampler::Ctx, x: i32, y: i32, z: i32) -> f32 {
        self.sloped.value(&self.prog, c, x, y, z)
    }
}

/// The highest terrain block (anything but air: the WORLD_SURFACE_WG heightmap minus one) of
/// column (x, z) at or above `y0`, from the exact noise fill; `None` when it is lower.
pub fn top_at(wg: &worldgen26::WorldGen, x: i32, z: i32, y0: i32) -> Option<i32> {
    let (cx, cz) = (x.div_euclid(16), z.div_euclid(16));
    let (lx, lz) = (x - cx * 16, z - cz * 16);
    let f = wg.fill_chunk(cx, cz, y0, 319);
    (f.min_y..=f.max_y).rev().find(|&y| f.blocks[f.index(lx, y, lz)] != 0)
}

/// An outpost with its centre's terrain shape at y 248 and its terrain top.
#[derive(Clone, Copy, Debug)]
pub struct PeakOutpost {
    pub o: Outpost,
    pub shape: f32,
    pub top: Option<i32>,
}

/// Counters of a scan: grid cells, outposts (placement, frequency and exclusion passed), outposts
/// whose shape reached the bar.
#[derive(Default)]
pub struct ScanCounts {
    pub cells: AtomicU64,
    pub outposts: AtomicU64,
    pub kept: AtomicU64,
}

/// Every outpost of grid cells [gx0, gx1] x [gz0, gz1] whose centre's terrain shape at y 248 is
/// at least `min_shape`, with its exact terrain top (from y `top_from` up), on `threads` threads.
/// A block at y 255 needs the shape near 1.17 at the column's corners at y 248 (the fade halves
/// it there and the cell's interpolation keeps an eighth of it).
#[allow(clippy::too_many_arguments)]
pub fn scan(seed: i64, gx0: i32, gx1: i32, gz0: i32, gz1: i32, min_shape: f32, top_from: i32, threads: usize, counts: &ScanCounts) -> anyhow::Result<Vec<PeakOutpost>> {
    let shape = Shape::new(seed)?;
    let found: Mutex<Vec<PeakOutpost>> = Mutex::new(Vec::new());
    let next = AtomicI32::new(gz0);
    std::thread::scope(|sc| {
        for _ in 0..threads {
            sc.spawn(|| {
                let mut c = shape.context();
                let mut local = Vec::new();
                let (mut cells, mut outs) = (0u64, 0u64);
                loop {
                    let gz = next.fetch_add(1, Ordering::Relaxed);
                    if gz > gz1 {
                        break;
                    }
                    for gx in gx0..=gx1 {
                        cells += 1;
                        let Some(o) = outpost(seed, gx, gz) else { continue };
                        outs += 1;
                        let v = shape.at(&mut c, o.x, 248, o.z);
                        if v >= min_shape {
                            local.push(PeakOutpost { o, shape: v, top: None });
                        }
                    }
                }
                counts.cells.fetch_add(cells, Ordering::Relaxed);
                counts.outposts.fetch_add(outs, Ordering::Relaxed);
                counts.kept.fetch_add(local.len() as u64, Ordering::Relaxed);
                found.lock().unwrap().extend(local);
            });
        }
    });
    let mut v = found.into_inner().unwrap();
    if v.is_empty() {
        return Ok(v);
    }
    let wg = worldgen26::WorldGen::new(seed)?;
    let next = AtomicUsize::new(0);
    let tops: Vec<AtomicI32> = (0..v.len()).map(|_| AtomicI32::new(i32::MIN)).collect();
    std::thread::scope(|sc| {
        for _ in 0..threads.min(v.len()) {
            sc.spawn(|| loop {
                let i = next.fetch_add(1, Ordering::Relaxed);
                let Some(p) = v.get(i) else { break };
                tops[i].store(top_at(&wg, p.o.x, p.o.z, top_from).unwrap_or(i32::MIN), Ordering::Relaxed);
            });
        }
    });
    for (p, t) in v.iter_mut().zip(&tops) {
        let t = t.load(Ordering::Relaxed);
        p.top = (t != i32::MIN).then_some(t);
    }
    v.sort_by(|a, b| b.top.cmp(&a.top).then(b.shape.partial_cmp(&a.shape).unwrap()));
    Ok(v)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn java_random_matches_java() {
        // new java.util.Random(0): nextInt(), nextInt(10), nextInt(24); new Random(42).nextLong()
        // (printed by jshell)
        let mut r = JavaRandom::new(0);
        assert_eq!(r.next_int(), -1155484576);
        assert_eq!(r.next_int_bound(10), 8);
        assert_eq!(r.next_int_bound(24), 13);
        let mut r = JavaRandom::new(42);
        assert_eq!(r.next_long(), -5025562857975149833);
    }

    #[test]
    fn outpost_centres_follow_the_rotation() {
        // the centre lies in the rotated plate's box, within a block of its middle
        for g in 0..200 {
            if let Some(o) = outpost(12345, g - 100, 7 - g) {
                let (x0, z0) = (o.cx * 16, o.cz * 16);
                assert!((o.x - x0).abs() <= 8 && (o.z - z0).abs() <= 8, "{o:?}");
            }
        }
    }
}
