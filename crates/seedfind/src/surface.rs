//! Surface lava lakes (26.3 `lake_lava_surface`): rarity 1/200 per chunk, `in_square`, the
//! WORLD_SURFACE_WG heightmap, every surface biome (only deep_dark lacks it). One lake holds a
//! few hundred lava blocks; the big ones are several lakes of neighboring chunks at one height,
//! whose lava unions (`cluster`).
//!
//! Stage A (`band_clusters`): the lake chunks of a world, found by the rarity filter's first
//! float alone (`lake_bit`, one Xoroshiro output per chunk: the decoration seed of the chunk,
//! + 1 + 10000 for the LAKES step's second feature). Even rows are scanned whole; an odd row is
//! read only beside the lakes of its even neighbors (and along its own lakes), so only the
//! clusters lying in a single odd row are missed. Clusters of `k_min` or more 8-connected lake
//! chunks are scored by the largest union of their lakes' lava at one height (`potential`).
//!
//! Stage B (`simulate`): the exact noise fill (`worldgen26`) gives the heightmap at each lake's
//! position and the blocks its border check reads (`LakeFeature.place`); the lakes are placed in
//! chunk order and the largest 6-connected body of their lava is the estimate.
//!
//! Stage C (`official_surface`): the official server generates the area; the largest lava body
//! above y -10 that reaches the sky (its top block is the column's highest non-air block).

use crate::cluster::{components, PlacedLake};
use crate::coarse::{accumulate_plane, octave_terms, OctaveTerm};
use crate::lake::{lake_shape, surface_attempt, World, IDX_LAKE_LAVA_SURFACE, STEP_LAKES};
use crate::noise::NormalNoise;
use crate::rng::mix_stafford13;
use std::collections::HashMap;

/// The overworld's continentalness noise, `minecraft:continentalness` read at (x/4, 0, z/4) (the
/// game adds a coordinate shift of a few blocks, left out): the oceans are its low values.
pub fn continents_noise(seed: u64) -> NormalNoise {
    crate::sea::make_noise(
        seed,
        &crate::sea::NoiseSpec {
            name: "minecraft:continentalness".into(),
            first_octave: -9,
            amplitudes: vec![1.0, 1.0, 2.0, 2.0, 2.0, 1.0, 1.0, 1.0, 1.0],
            xz_scale: 0.25,
            y_scale: 0.0,
        },
    )
}

/// The overworld's erosion noise, `minecraft:erosion` read at (x/4, 0, z/4): flat land is its
/// high values, mountains its low ones.
pub fn erosion_noise(seed: u64) -> NormalNoise {
    crate::sea::make_noise(
        seed,
        &crate::sea::NoiseSpec { name: "minecraft:erosion".into(), first_octave: -9, amplitudes: vec![1.0, 1.0, 0.0, 1.0, 1.0], xz_scale: 0.25, y_scale: 0.0 },
    )
}

/// Bins of the region filter's table: 0.1 wide over [-1.5, 1.5).
pub const RBIN: f32 = 0.1;
pub const RBINS: usize = 30;

pub fn rbin(v: f32) -> usize {
    (((v + 1.5) / RBIN).floor().max(0.0) as usize).min(RBINS - 1)
}

/// Stage A's region filter: coarse maps of the continentalness and erosion noises (their lowest
/// `octaves` per Perlin sum) every `step` blocks; a map cell is scanned only when the bin of its
/// corners' mean continentalness and erosion is kept (`keep[c_bin * RBINS + e_bin]`): oceans,
/// mountains and hills, where lakes rarely or never place, are not tested at all. A filter that
/// drops real lakes on purpose: the table comes from `surface-terrain`, which measures where
/// lakes place (stage B) and keeps the bins that give the most merged lakes per chunk tested.
pub struct RegionFilter<'a> {
    pub cont: Vec<OctaveTerm<'a>>,
    pub eros: Vec<OctaveTerm<'a>>,
    pub step: i32,
    pub keep: Vec<bool>,
}

impl<'a> RegionFilter<'a> {
    pub fn new(c: &'a NormalNoise, e: &'a NormalNoise, octaves: usize, step: i32, keep: Vec<bool>) -> Self {
        Self { cont: octave_terms(c, 0.25, 0.0, octaves), eros: octave_terms(e, 0.25, 0.0, octaves), step, keep }
    }

    /// Both maps at blocks (x0 + step i, z0 + step k), i < nx, k < nz (`[k nx + i]`).
    pub fn maps(&self, x0: i32, z0: i32, nx: usize, nz: usize, mc: &mut Vec<f32>, me: &mut Vec<f32>) {
        for (terms, out) in [(&self.cont, &mut *mc), (&self.eros, &mut *me)] {
            out.clear();
            out.resize(nx * nz, 0.0);
            for t in terms.iter() {
                accumulate_plane(t, 0, x0, z0, self.step, nx, nz, out);
            }
        }
    }

    /// The mean continentalness and erosion of the 4 corners of the cell holding block (x, z).
    pub fn cell_means(&self, x: i32, z: i32) -> (f32, f32) {
        let (cx, cz) = (x.div_euclid(self.step) * self.step, z.div_euclid(self.step) * self.step);
        let (mut mc, mut me) = (Vec::new(), Vec::new());
        self.maps(cx, cz, 2, 2, &mut mc, &mut me);
        (mc.iter().sum::<f32>() / 4.0, me.iter().sum::<f32>() / 4.0)
    }

    pub fn keeps(&self, c: f32, e: f32) -> bool {
        self.keep[rbin(c) * RBINS + rbin(e)]
    }

    /// The table from a file of `c_bin e_bin` lines (the kept bins).
    pub fn read_keep(path: &str) -> anyhow::Result<Vec<bool>> {
        let mut keep = vec![false; RBINS * RBINS];
        for l in std::fs::read_to_string(path)?.lines() {
            let f: Vec<usize> = l.split_whitespace().filter_map(|v| v.parse().ok()).collect();
            if let [c, e] = f[..] {
                keep[c.min(RBINS - 1) * RBINS + e.min(RBINS - 1)] = true;
            }
        }
        Ok(keep)
    }
}

/// Grid columns tested and skipped by the region filter (stage A's counters).
pub static SKIP_COLS: [std::sync::atomic::AtomicU64; 2] = [const { std::sync::atomic::AtomicU64::new(0) }; 2];

/// Chunk coordinates of the world inside the border (blocks -29,999,984..29,999,983).
pub const CHUNK_MIN: i32 = -1_875_000;
pub const CHUNK_MAX: i32 = 1_874_999;

const SILVER: u64 = 0x6A09_E667_F3BC_C909;
const GOLDEN: u64 = 0x9E37_79B9_7F4A_7C15;
/// `nextFloat() < 1/200F` <=> the first output's top 24 bits < 83887 (`lake::rarity_k(200)`).
const K200: u64 = 83887;
const FEATURE_ADD: u64 = IDX_LAKE_LAVA_SURFACE + 10000 * STEP_LAKES;

/// The lake test of the chunk whose `x * a + z * b` (blocks) is `l`.
#[inline(always)]
fn lake_bit(seed: u64, l: u64) -> bool {
    let f = (l ^ seed).wrapping_add(FEATURE_ADD);
    let lo = f ^ SILVER;
    let hi = lo.wrapping_add(GOLDEN);
    let s0 = mix_stafford13(lo);
    let s1 = mix_stafford13(hi);
    (s0.wrapping_add(s1).rotate_left(17).wrapping_add(s0) >> 40) < K200
}

#[inline(always)]
fn lin(w: &World, cx: i32, cz: i32) -> u64 {
    ((cx as i64 * 16) as u64).wrapping_mul(w.a).wrapping_add(((cz as i64 * 16) as u64).wrapping_mul(w.b))
}

/// Whether chunk (cx, cz) draws a surface lava lake (= `lake::surface_attempt(..).is_some()`).
pub fn has_lake(w: &World, cx: i32, cz: i32) -> bool {
    lake_bit(w.seed, lin(w, cx, cz))
}

/// The lake chunks of row `cz` over cx in [x0, x1), ascending, appended to `out` (AVX-512: 8
/// chunks per vector, 64 per step into a mask buffer; else the scalar test).
pub fn row_lakes(w: &World, cz: i32, x0: i32, x1: i32, out: &mut Vec<i32>) {
    if x1 <= x0 {
        return;
    }
    #[cfg(target_arch = "x86_64")]
    if std::arch::is_x86_feature_detected!("avx512dq") {
        // 4,096 chunks at a time: the masks stay in L1 (a whole row's masks, 469 KB, did not)
        let n = (x1 - x0) as usize;
        let step = 16u64.wrapping_mul(w.a);
        let mut m = [0u64; 64];
        let mut done = 0usize;
        while done < n {
            let words = (n - done).div_ceil(64).min(64);
            let l0 = lin(w, x0, cz).wrapping_add(step.wrapping_mul(done as u64));
            // SAFETY: the CPU has AVX-512 F and DQ (checked above)
            unsafe {
                match KERNEL.load(std::sync::atomic::Ordering::Relaxed) {
                    4 => simd::row_masks_hybrid::<4>(w.seed, l0, step, &mut m[..words]),
                    5 => simd::row_masks_hybrid::<5>(w.seed, l0, step, &mut m[..words]),
                    6 => simd::row_masks_hybrid::<6>(w.seed, l0, step, &mut m[..words]),
                    7 => simd::row_masks_hybrid::<7>(w.seed, l0, step, &mut m[..words]),
                    _ => simd::row_masks(w.seed, l0, step, &mut m[..words]),
                }
            };
            for (i, &word) in m[..words].iter().enumerate() {
                let mut b = word;
                while b != 0 {
                    let j = done + i * 64 + b.trailing_zeros() as usize;
                    if j < n {
                        out.push(x0 + j as i32);
                    }
                    b &= b - 1;
                }
            }
            done += words * 64;
        }
        return;
    }
    let step = 16u64.wrapping_mul(w.a);
    let mut l = lin(w, x0, cz);
    for cx in x0..x1 {
        if lake_bit(w.seed, l) {
            out.push(cx);
        }
        l = l.wrapping_add(step);
    }
}

/// The even-row kernel: 0 = 8 vectors per 64 chunks, V in 1..=7 = V vectors and 64 - 8 V scalar
/// tests (`simd::row_masks_hybrid`). Measured: no faster than 0; nor is running scalar threads
/// on the SMT siblings of vector threads (8.2e10 chunks/s per box against 1.06e11 for 174
/// vector threads: the scalar thread slows its sibling more than it adds).
pub static KERNEL: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);

/// The lake chunks among x0 + s j (j < n) of row `cz`, ascending, appended to `out` (s = 1: a
/// whole row; s > 1: a row of the sparse grid).
pub fn row_lakes_stride(w: &World, cz: i32, x0: i32, n: usize, s: i32, out: &mut Vec<i32>) {
    if n == 0 {
        return;
    }
    let step = ((s as i64 * 16) as u64).wrapping_mul(w.a);
    let l00 = lin(w, x0, cz);
    #[cfg(target_arch = "x86_64")]
    if std::arch::is_x86_feature_detected!("avx512dq") {
        let mut m = [0u64; 64];
        let mut done = 0usize;
        while done < n {
            let words = (n - done).div_ceil(64).min(64);
            let l0 = l00.wrapping_add(step.wrapping_mul(done as u64));
            // SAFETY: the CPU has AVX-512 F and DQ (checked above)
            unsafe { simd::row_masks(w.seed, l0, step, &mut m[..words]) };
            for (i, &word) in m[..words].iter().enumerate() {
                let mut b = word;
                while b != 0 {
                    let j = done + i * 64 + b.trailing_zeros() as usize;
                    if j < n {
                        out.push(x0 + s * j as i32);
                    }
                    b &= b - 1;
                }
            }
            done += words * 64;
        }
        return;
    }
    let mut l = l00;
    for j in 0..n {
        if lake_bit(w.seed, l) {
            out.push(x0 + s * j as i32);
        }
        l = l.wrapping_add(step);
    }
}

/// A chunk's 8 neighbors, in the bit order of `Neighbors::mask`.
pub const NEIGHBORS: [(i32, i32); 8] = [(-1, -1), (0, -1), (1, -1), (-1, 0), (1, 0), (-1, 1), (0, 1), (1, 1)];

/// The lake test of a chunk's 8 neighbors at once (one AVX-512 vector).
pub struct Neighbors {
    offs: [u64; 8],
    simd: bool,
}

impl Neighbors {
    pub fn new(w: &World) -> Self {
        let mut offs = [0u64; 8];
        // lin is linear in (cx, cz) modulo 2^64: a neighbor's value is the chunk's plus its offset's
        for (o, &(dx, dz)) in offs.iter_mut().zip(NEIGHBORS.iter()) {
            *o = lin(w, dx, dz);
        }
        #[cfg(target_arch = "x86_64")]
        let simd = std::arch::is_x86_feature_detected!("avx512dq");
        #[cfg(not(target_arch = "x86_64"))]
        let simd = false;
        Self { offs, simd }
    }

    /// `mask` of every chunk (x, z) of `xs` at once (one target-feature call for the row).
    pub fn masks(&self, w: &World, z: i32, xs: &[i32], out: &mut Vec<u8>) {
        out.clear();
        if self.simd {
            #[cfg(target_arch = "x86_64")]
            // SAFETY: the CPU has AVX-512 F and DQ (checked in new)
            unsafe {
                simd::neighbors_many(w.seed, w.a, lin(w, 0, z), &self.offs, xs, out)
            };
        } else {
            out.extend(xs.iter().map(|&x| self.mask(w, x, z)));
            return;
        }
        // the world's edges drop the neighbors outside
        let edge_row = z <= CHUNK_MIN || z >= CHUNK_MAX;
        for (o, &x) in out.iter_mut().zip(xs) {
            if edge_row || x <= CHUNK_MIN || x >= CHUNK_MAX {
                *o = self.mask(w, x, z);
            }
        }
    }

    /// Bit i set when neighbor `NEIGHBORS[i]` of chunk (x, z) is inside the world and draws a lake.
    pub fn mask(&self, w: &World, x: i32, z: i32) -> u8 {
        let lc = lin(w, x, z);
        let mut m = 0u8;
        if self.simd {
            #[cfg(target_arch = "x86_64")]
            // SAFETY: the CPU has AVX-512 F and DQ (checked in new)
            unsafe {
                m = simd::neighbors(w.seed, lc, &self.offs)
            };
        } else {
            for (i, o) in self.offs.iter().enumerate() {
                m |= (lake_bit(w.seed, lc.wrapping_add(*o)) as u8) << i;
            }
        }
        if x <= CHUNK_MIN || x >= CHUNK_MAX || z <= CHUNK_MIN || z >= CHUNK_MAX {
            for (i, &(dx, dz)) in NEIGHBORS.iter().enumerate() {
                let (a, b) = (x + dx, z + dz);
                if a < CHUNK_MIN || a > CHUNK_MAX || b < CHUNK_MIN || b > CHUNK_MAX {
                    m &= !(1u8 << i);
                }
            }
        }
        m
    }
}

/// A sparse grid of chunks: every `s`-th chunk of every `s`-th row of [x0, x1) x [z0, z1).
#[derive(Clone, Copy, Debug)]
pub struct Grid {
    pub s: i32,
    pub x0: i32,
    pub x1: i32,
    pub z0: i32,
    pub z1: i32,
}

impl Grid {
    /// The grid over the whole world.
    pub fn world(s: i32) -> Self {
        Self { s, x0: CHUNK_MIN, x1: CHUNK_MAX + 1, z0: CHUNK_MIN, z1: CHUNK_MAX + 1 }
    }

    pub fn columns(&self) -> usize {
        ((self.x1 - self.x0 + self.s - 1) / self.s) as usize
    }

    pub fn rows(&self) -> i32 {
        (self.z1 - self.z0 + self.s - 1) / self.s
    }

    pub fn on(&self, x: i32, z: i32) -> bool {
        x >= self.x0 && x < self.x1 && z >= self.z0 && z < self.z1 && (x - self.x0) % self.s == 0 && (z - self.z0) % self.s == 0
    }
}

/// Stage A's ocean filter. The continentalness noise is, at y 0, the sum of two period tori:
/// every octave of its first Perlin sum repeats every 524,288 blocks, the second sum is read at
/// k = 1.0181 times the input (`torus`), so the world's field is first(x, z) + second(kx, kz).
/// Both tori are sampled once per world (every `step` blocks, the lowest `octaves` octaves per
/// sum), the field is read on a coarse lattice (`dx` x `dz` blocks) one lattice row at a time (the
/// two torus rows it needs blended first: the reads along the row are then two 1D lerps), and a
/// lattice cell whose 4 corners are all below `thr` is ocean: its chunks are not tested. No big
/// lake (stage B >= 450) has been found below continentalness -0.2 (`surface-where`): 38% of the
/// world's area.
pub struct OceanFilter {
    pub first: crate::torus::Torus,
    pub second: crate::torus::Torus,
    pub thr: f32,
    pub dx: i32,
    pub dz: i32,
}

/// A Perlin sum of the continentalness noise over its whole period, sampled on `threads`.
fn cont_torus(p: &crate::noise::PerlinNoise, vf: f64, step: i32, octaves: usize, threads: usize) -> crate::torus::Torus {
    let per = crate::torus::period(p, 0.25) as i64;
    assert!(per % step as i64 == 0, "period {per} step {step}");
    let n = (per / step as i64) as usize;
    let mut vals = vec![0f32; n * n];
    let terms: Vec<OctaveTerm> = crate::torus::perlin_terms(p, vf, 0.25, 0.0).into_iter().take(octaves).collect();
    let rows_per = n.div_ceil(threads.max(1));
    std::thread::scope(|sc| {
        for (si, strip) in vals.chunks_mut(rows_per * n).enumerate() {
            let terms = &terms;
            sc.spawn(move || {
                let rows = strip.len() / n;
                for t in terms {
                    accumulate_plane(t, 0, 0, (si * rows_per) as i32 * step, step, n, rows, strip);
                }
            });
        }
    });
    crate::torus::Torus { period: per, step, n, vals }
}

impl OceanFilter {
    pub fn new(seed: u64, step: i32, octaves: usize, thr: f32, dx: i32, dz: i32, threads: usize) -> Self {
        let nn = continents_noise(seed);
        let first = cont_torus(&nn.first, nn.value_factor, step, octaves, threads);
        let second = cont_torus(&nn.second, nn.value_factor, step, octaves, threads);
        Self { first, second, thr, dx, dz }
    }

    /// The field at block (x, z) (bilinear in both tori).
    pub fn value(&self, x: i32, z: i32) -> f32 {
        let k = crate::noise::NORMAL_INPUT_FACTOR;
        self.first.at(x as f64, z as f64) + self.second.at(k * x as f64, k * z as f64)
    }

    /// The field at blocks (x0 + dx i, z), i < n, into `out` (`r1`, `r2`: scratch).
    pub fn row(&self, z: i32, x0: i32, n: usize, out: &mut Vec<f32>, r1: &mut Vec<f32>, r2: &mut Vec<f32>) {
        let k = crate::noise::NORMAL_INPUT_FACTOR;
        // the torus row each sum needs at this z, blended
        for (t, zz, r) in [(&self.first, z as f64, &mut *r1), (&self.second, k * z as f64, &mut *r2)] {
            let zs = zz.rem_euclid(t.period as f64) / t.step as f64;
            let (iz, fz) = (zs.floor() as usize % t.n, (zs - zs.floor()) as f32);
            let (a, b) = (&t.vals[iz * t.n..(iz + 1) * t.n], &t.vals[((iz + 1) % t.n) * t.n..((iz + 1) % t.n + 1) * t.n]);
            r.clear();
            r.extend(a.iter().zip(b).map(|(&a, &b)| a + fz * (b - a)));
        }
        // along the row: both reads advance by a constant, wrapped at the torus size
        let (n1, n2) = (self.first.n as f64, self.second.n as f64);
        let mut u = (x0 as f64).rem_euclid(self.first.period as f64) / self.first.step as f64;
        let mut v = (k * x0 as f64).rem_euclid(self.second.period as f64) / self.second.step as f64;
        let (du, dv) = (self.dx as f64 / self.first.step as f64, k * self.dx as f64 / self.second.step as f64);
        out.clear();
        for _ in 0..n {
            let (iu, iv) = (u as usize, v as usize);
            let (fu, fv) = ((u - iu as f64) as f32, (v - iv as f64) as f32);
            let (ju, jv) = (if iu + 1 == r1.len() { 0 } else { iu + 1 }, if iv + 1 == r2.len() { 0 } else { iv + 1 });
            out.push(r1[iu] + fu * (r1[ju] - r1[iu]) + r2[iv] + fv * (r2[jv] - r2[iv]));
            u += du;
            if u >= n1 {
                u -= n1;
            }
            v += dv;
            if v >= n2 {
                v -= n2;
            }
        }
    }

    /// Whether the lattice cell holding block (x, z) is skipped (its 4 corners below thr).
    pub fn skips(&self, x: i32, z: i32) -> bool {
        let (cx, cz) = (x.div_euclid(self.dx) * self.dx, z.div_euclid(self.dz) * self.dz);
        [(cx, cz), (cx + self.dx, cz), (cx, cz + self.dz), (cx + self.dx, cz + self.dz)].iter().all(|&(a, b)| self.value(a, b) < self.thr)
    }
}

/// A stage-A thread's ocean rows: the two lattice rows around the current grid row, the scratch
/// of `OceanFilter::row`, and the open runs of grid columns.
#[derive(Default)]
struct OceanRows {
    row0: Vec<f32>,
    row1: Vec<f32>,
    r1: Vec<f32>,
    r2: Vec<f32>,
    runs: Vec<(i32, i32)>,
}

/// Stage A on a sparse grid (its rows j0..j1): the lake test on the grid's chunks only, each lake
/// found with a lake among its 8 neighbors grown into its whole 8-connected cluster of lake
/// chunks. A cluster of k chunks holds a grid chunk with probability ~k / s^2, so per chunk tested
/// this finds k/2 times more k-clusters than scanning whole rows (which reads half the chunks of
/// the world to find each cluster once). Each cluster of `k_min` or more is reported once: from
/// its first grid chunk (by z, then x). With `ocean`, the grid chunks of ocean cells are not tested.
pub fn grid_clusters(w: &World, g: &Grid, j0: i32, j1: i32, k_min: usize, ocean: Option<&OceanFilter>) -> Vec<Vec<(i32, i32)>> {
    thread_local! {
        static ROWS: std::cell::RefCell<OceanRows> = std::cell::RefCell::new(OceanRows::default());
    }
    let nb = Neighbors::new(w);
    let cols = g.columns();
    let mut hits: Vec<i32> = Vec::with_capacity(cols / 150 + 64);
    let mut hmasks: Vec<u8> = Vec::with_capacity(cols / 150 + 64);
    let mut members: Vec<(i32, i32)> = Vec::with_capacity(16);
    let mut stack: Vec<(i32, i32, u8)> = Vec::with_capacity(16);
    let mut out = Vec::new();
    let j1 = j1.min(g.rows());
    if j0 >= j1 {
        return out;
    }
    ROWS.with(|rb| {
    let OceanRows { row0, row1, r1, r2, runs } = &mut *rb.borrow_mut();
    let mut band = i32::MIN;
    for j in j0..j1 {
        let z = g.z0 + g.s * j;
        let t = std::time::Instant::now();
        hits.clear();
        match ocean {
            None => row_lakes_stride(w, z, g.x0, cols, g.s, &mut hits),
            Some(of) => {
                let (dx, dz) = (of.dx, of.dz);
                let mx0 = (16 * g.x0).div_euclid(dx) * dx;
                let nxm = ((16 * g.x1 - mx0) / dx + 2) as usize;
                let k = (16 * z).div_euclid(dz);
                if k != band {
                    let tm = std::time::Instant::now();
                    // the lattice rows k and k + 1 (row k + 1 of the band above is reused)
                    if k == band + 1 {
                        std::mem::swap(row0, row1);
                    } else {
                        of.row(k * dz, mx0, nxm, row0, r1, r2);
                    }
                    of.row((k + 1) * dz, mx0, nxm, row1, r1, r2);
                    band = k;
                    // the runs of open cells, as grid column ranges
                    runs.clear();
                    let open = |i: usize| row0[i].max(row0[i + 1]).max(row1[i]).max(row1[i + 1]) >= of.thr;
                    let mut i = 0;
                    while i + 1 < nxm {
                        if !open(i) {
                            i += 1;
                            continue;
                        }
                        let ia = i;
                        while i + 1 < nxm && open(i) {
                            i += 1;
                        }
                        // cells [ia, i): blocks [mx0 + ia dx, mx0 + i dx), chunks / 16 (exact: dx and
                        // mx0 are multiples of 16), then the grid columns inside
                        let (cxa, cxb) = ((mx0 + ia as i32 * dx) / 16, (mx0 + i as i32 * dx) / 16);
                        let ja = ((cxa - g.x0).max(0) + g.s - 1) / g.s;
                        let jb = (((cxb - g.x0).max(0) + g.s - 1) / g.s).min(cols as i32);
                        if jb > ja {
                            runs.push((ja, jb));
                        }
                    }
                    add_ns(2, tm);
                }
                let mut tested = 0u64;
                for &(ja, jb) in runs.iter() {
                    row_lakes_stride(w, z, g.x0 + g.s * ja, (jb - ja) as usize, g.s, &mut hits);
                    tested += (jb - ja) as u64;
                }
                SKIP_COLS[0].fetch_add(tested, std::sync::atomic::Ordering::Relaxed);
                SKIP_COLS[1].fetch_add(cols as u64 - tested, std::sync::atomic::Ordering::Relaxed);
            }
        }
        add_ns(0, t);
        let t = std::time::Instant::now();
        nb.masks(w, z, &hits, &mut hmasks);
        for (&x, &m) in hits.iter().zip(hmasks.iter()) {
            if m == 0 {
                continue;
            }
            members.clear();
            members.push((x, z));
            stack.clear();
            stack.push((x, z, m));
            while let Some((cx, cz, m)) = stack.pop() {
                for (b, &(dx, dz)) in NEIGHBORS.iter().enumerate() {
                    if m >> b & 1 == 0 {
                        continue;
                    }
                    let p = (cx + dx, cz + dz);
                    if members.contains(&p) {
                        continue;
                    }
                    members.push(p);
                    stack.push((p.0, p.1, nb.mask(w, p.0, p.1)));
                }
            }
            if members.len() < k_min {
                continue;
            }
            let first = members.iter().filter(|&&(a, b)| g.on(a, b)).min_by_key(|&&(a, b)| (b, a));
            if first != Some(&(x, z)) {
                continue;
            }
            let mut c = members.clone();
            c.sort_by_key(|&(a, b)| (b, a));
            out.push(c);
        }
        add_ns(1, t);
    }
    });
    out
}

/// `row_lakes` with the first kernel (32 chunks per step, pushing as it goes): kept to compare.
pub fn row_lakes_v1(w: &World, cz: i32, x0: i32, x1: i32, out: &mut Vec<i32>) {
    #[cfg(target_arch = "x86_64")]
    if x1 > x0 && std::arch::is_x86_feature_detected!("avx512dq") {
        // SAFETY: the CPU has AVX-512 F and DQ (checked above)
        unsafe { simd::row(w.seed, lin(w, x0, cz), 16u64.wrapping_mul(w.a), x0, (x1 - x0) as usize, out) };
    }
}

/// The lake test of chunks `xs` of row `cz`.
pub fn lakes_at(w: &World, cz: i32, xs: &[i32]) -> Vec<bool> {
    #[cfg(target_arch = "x86_64")]
    if std::arch::is_x86_feature_detected!("avx512dq") {
        let mut out = Vec::with_capacity(xs.len());
        // SAFETY: the CPU has AVX-512 F and DQ (checked above)
        unsafe { simd::at(w.seed, w.a, lin(w, 0, cz), xs, &mut out) };
        return out;
    }
    xs.iter().map(|&x| has_lake(w, x, cz)).collect()
}

#[cfg(target_arch = "x86_64")]
mod simd {
    use super::{FEATURE_ADD, GOLDEN, K200, SILVER};
    use crate::rng::{STAFFORD_1, STAFFORD_2};
    use std::arch::x86_64::*;

    #[target_feature(enable = "avx512f,avx512dq")]
    #[inline]
    fn mix(z: __m512i) -> __m512i {
        let z = _mm512_mullo_epi64(_mm512_xor_si512(z, _mm512_srli_epi64::<30>(z)), _mm512_set1_epi64(STAFFORD_1 as i64));
        let z = _mm512_mullo_epi64(_mm512_xor_si512(z, _mm512_srli_epi64::<27>(z)), _mm512_set1_epi64(STAFFORD_2 as i64));
        _mm512_xor_si512(z, _mm512_srli_epi64::<31>(z))
    }

    /// `lake_bit` of 8 linear values: bit j set when lane j draws a lake.
    #[target_feature(enable = "avx512f,avx512dq")]
    #[inline]
    fn mask8(seed: __m512i, l: __m512i) -> u8 {
        let f = _mm512_add_epi64(_mm512_xor_si512(l, seed), _mm512_set1_epi64(FEATURE_ADD as i64));
        let lo = _mm512_xor_si512(f, _mm512_set1_epi64(SILVER as i64));
        let hi = _mm512_add_epi64(lo, _mm512_set1_epi64(GOLDEN as i64));
        let s0 = mix(lo);
        let s1 = mix(hi);
        let out = _mm512_add_epi64(_mm512_rol_epi64::<17>(_mm512_add_epi64(s0, s1)), s0);
        // (out >> 40) < K <=> out < K << 40 (unsigned)
        _mm512_cmplt_epu64_mask(out, _mm512_set1_epi64((K200 << 40) as i64))
    }

    /// `row_masks` with the integer units working beside the vector ones: per 64 chunks, `V`
    /// vectors of 8 and 64 - 8 V scalar tests.
    #[target_feature(enable = "avx512f,avx512dq")]
    pub fn row_masks_hybrid<const V: usize>(seed: u64, l0: u64, step: u64, masks: &mut [u64]) {
        let sv = _mm512_set1_epi64(seed as i64);
        let s = |k: u64| step.wrapping_mul(k) as i64;
        let lanes = _mm512_set_epi64(s(7), s(6), s(5), s(4), s(3), s(2), s(1), 0);
        let s8 = _mm512_set1_epi64(s(8));
        let mut offs = [0u64; 64];
        for (j, o) in offs.iter_mut().enumerate() {
            *o = step.wrapping_mul(j as u64);
        }
        let block = step.wrapping_mul(64);
        let mut lb = l0;
        for m in masks.iter_mut() {
            let mut l = _mm512_add_epi64(_mm512_set1_epi64(lb as i64), lanes);
            let mut bits = 0u64;
            for v in 0..V {
                bits |= (mask8(sv, l) as u64) << (8 * v);
                l = _mm512_add_epi64(l, s8);
            }
            for j in 8 * V..64 {
                bits |= (super::lake_bit(seed, lb.wrapping_add(offs[j])) as u64) << j;
            }
            *m = bits;
            lb = lb.wrapping_add(block);
        }
    }

    /// The lake masks of 64 n consecutive chunks from linear value l0 (`step` per chunk): bit j of
    /// masks[i] is chunk 64 i + j. No calls in the loop (nothing spills): 8 vectors per step.
    #[target_feature(enable = "avx512f,avx512dq")]
    pub fn row_masks(seed: u64, l0: u64, step: u64, masks: &mut [u64]) {
        let sv = _mm512_set1_epi64(seed as i64);
        let s = |k: u64| step.wrapping_mul(k) as i64;
        let mut l = _mm512_add_epi64(_mm512_set1_epi64(l0 as i64), _mm512_set_epi64(s(7), s(6), s(5), s(4), s(3), s(2), s(1), 0));
        let s8 = _mm512_set1_epi64(s(8));
        for m in masks.iter_mut() {
            let l1 = _mm512_add_epi64(l, s8);
            let l2 = _mm512_add_epi64(l1, s8);
            let l3 = _mm512_add_epi64(l2, s8);
            let l4 = _mm512_add_epi64(l3, s8);
            let l5 = _mm512_add_epi64(l4, s8);
            let l6 = _mm512_add_epi64(l5, s8);
            let l7 = _mm512_add_epi64(l6, s8);
            *m = mask8(sv, l) as u64
                | (mask8(sv, l1) as u64) << 8
                | (mask8(sv, l2) as u64) << 16
                | (mask8(sv, l3) as u64) << 24
                | (mask8(sv, l4) as u64) << 32
                | (mask8(sv, l5) as u64) << 40
                | (mask8(sv, l6) as u64) << 48
                | (mask8(sv, l7) as u64) << 56;
            l = _mm512_add_epi64(l7, s8);
        }
    }

    /// The lakes of `n` consecutive chunks from x0 (linear value l0, `step` per chunk).
    #[target_feature(enable = "avx512f,avx512dq")]
    pub fn row(seed: u64, l0: u64, step: u64, x0: i32, n: usize, out: &mut Vec<i32>) {
        let sv = _mm512_set1_epi64(seed as i64);
        let s = |k: u64| step.wrapping_mul(k) as i64;
        let mut l = _mm512_add_epi64(_mm512_set1_epi64(l0 as i64), _mm512_set_epi64(s(7), s(6), s(5), s(4), s(3), s(2), s(1), 0));
        let s8 = _mm512_set1_epi64(s(8));
        let mut i = 0usize;
        while i + 32 <= n {
            let l1 = _mm512_add_epi64(l, s8);
            let l2 = _mm512_add_epi64(l1, s8);
            let l3 = _mm512_add_epi64(l2, s8);
            let mut m = mask8(sv, l) as u32 | (mask8(sv, l1) as u32) << 8 | (mask8(sv, l2) as u32) << 16 | (mask8(sv, l3) as u32) << 24;
            while m != 0 {
                out.push(x0 + (i as u32 + m.trailing_zeros()) as i32);
                m &= m - 1;
            }
            l = _mm512_add_epi64(l3, s8);
            i += 32;
        }
        while i < n {
            let mut m = mask8(sv, l) as u32;
            if n - i < 8 {
                m &= (1u32 << (n - i)) - 1;
            }
            while m != 0 {
                out.push(x0 + (i as u32 + m.trailing_zeros()) as i32);
                m &= m - 1;
            }
            l = _mm512_add_epi64(l, s8);
            i += 8;
        }
    }

    /// `neighbors` of every chunk x of `xs` in a row whose `16 cz b` is `lz` (a = the world's x
    /// scale), appended to `out`.
    #[target_feature(enable = "avx512f,avx512dq")]
    pub fn neighbors_many(seed: u64, a: u64, lz: u64, offs: &[u64; 8], xs: &[i32], out: &mut Vec<u8>) {
        let sv = _mm512_set1_epi64(seed as i64);
        let o = _mm512_set_epi64(offs[7] as i64, offs[6] as i64, offs[5] as i64, offs[4] as i64, offs[3] as i64, offs[2] as i64, offs[1] as i64, offs[0] as i64);
        for &x in xs {
            let lc = ((x as i64 * 16) as u64).wrapping_mul(a).wrapping_add(lz);
            out.push(mask8(sv, _mm512_add_epi64(_mm512_set1_epi64(lc as i64), o)));
        }
    }

    /// The lake test of 8 linear values lc + offs[i] (a chunk's neighbors).
    #[target_feature(enable = "avx512f,avx512dq")]
    pub fn neighbors(seed: u64, lc: u64, offs: &[u64; 8]) -> u8 {
        let o = _mm512_set_epi64(offs[7] as i64, offs[6] as i64, offs[5] as i64, offs[4] as i64, offs[3] as i64, offs[2] as i64, offs[1] as i64, offs[0] as i64);
        mask8(_mm512_set1_epi64(seed as i64), _mm512_add_epi64(_mm512_set1_epi64(lc as i64), o))
    }

    /// The lake masks of chunks `xs` (a multiple of 8 long) of a row whose `16 cz b` is `lz`:
    /// bit j of masks[k] is xs[8 k + j].
    #[target_feature(enable = "avx512f,avx512dq")]
    pub fn at_masks(seed: u64, a: u64, lz: u64, xs: &[i32], masks: &mut [u8]) {
        let sv = _mm512_set1_epi64(seed as i64);
        let av = _mm512_set1_epi64(a as i64);
        let zv = _mm512_set1_epi64(lz as i64);
        for (c, m) in xs.chunks_exact(8).zip(masks.iter_mut()) {
            // SAFETY: c holds 8 i32 (32 bytes); loadu has no alignment need
            let x = _mm512_cvtepi32_epi64(unsafe { _mm256_loadu_si256(c.as_ptr() as *const __m256i) });
            let l = _mm512_add_epi64(_mm512_mullo_epi64(_mm512_slli_epi64::<4>(x), av), zv);
            *m = mask8(sv, l);
        }
    }

    /// The lake test of chunks `xs` of a row whose `16 cz b` is `lz`.
    #[target_feature(enable = "avx512f,avx512dq")]
    pub fn at(seed: u64, a: u64, lz: u64, xs: &[i32], out: &mut Vec<bool>) {
        let sv = _mm512_set1_epi64(seed as i64);
        let av = _mm512_set1_epi64(a as i64);
        let zv = _mm512_set1_epi64(lz as i64);
        for c in xs.chunks(8) {
            let mut v = [0i64; 8];
            for (d, &x) in v.iter_mut().zip(c) {
                *d = x as i64 * 16;
            }
            let l = _mm512_add_epi64(_mm512_mullo_epi64(_mm512_set_epi64(v[7], v[6], v[5], v[4], v[3], v[2], v[1], v[0]), av), zv);
            let m = mask8(sv, l);
            for j in 0..c.len() {
                out.push(m >> j & 1 != 0);
            }
        }
    }
}

/// The lakes of odd row `o` next to the lakes of rows `o - 1` and `o + 1` (sorted), and along
/// the odd row's own lakes found that way.
fn odd_row(w: &World, o: i32, above: &[i32], below: &[i32], x0: i32, x1: i32, found: &mut Vec<i32>) {
    #[cfg(target_arch = "x86_64")]
    let simd = std::arch::is_x86_feature_detected!("avx512dq");
    #[cfg(not(target_arch = "x86_64"))]
    let simd = false;
    let lz = lin(w, 0, o);
    found.clear();
    // x - 1, x, x + 1 for every lake of the two even rows (a chunk next to two lakes is read
    // twice: cheaper than merging), 64 lakes (192 chunks) at a time: the buffers stay in L1
    let mut cand = [0i32; 192];
    let mut masks = [0u8; 24];
    let lakes: Vec<&[i32]> = vec![above, below];
    for part in lakes {
        for blk in part.chunks(64) {
            let n = 3 * blk.len();
            for (i, &x) in blk.iter().enumerate() {
                cand[3 * i] = x - 1;
                cand[3 * i + 1] = x;
                cand[3 * i + 2] = x + 1;
            }
            let padded = n.div_ceil(8) * 8;
            for c in &mut cand[n..padded] {
                *c = x0 - 1;
            }
            if simd {
                #[cfg(target_arch = "x86_64")]
                // SAFETY: the CPU has AVX-512 F and DQ (checked above)
                unsafe {
                    simd::at_masks(w.seed, w.a, lz, &cand[..padded], &mut masks[..padded / 8])
                };
            } else {
                for (k, m) in masks[..padded / 8].iter_mut().enumerate() {
                    *m = (0..8).fold(0u8, |acc, j| acc | (has_lake(w, cand[8 * k + j], o) as u8) << j);
                }
            }
            for (k, &m) in masks[..padded / 8].iter().enumerate() {
                let mut m = m;
                while m != 0 {
                    let x = cand[8 * k + m.trailing_zeros() as usize];
                    if x >= x0 && x < x1 {
                        found.push(x);
                    }
                    m &= m - 1;
                }
            }
        }
    }
    found.sort_unstable();
    found.dedup();
    // along the odd row past them (a run of lakes in the odd row itself)
    let mut extra = Vec::new();
    for &x in found.iter() {
        for dir in [-1, 1] {
            let mut y = x + dir;
            while y >= x0 && y < x1 && found.binary_search(&y).is_err() && !extra.contains(&y) && has_lake(w, y, o) {
                extra.push(y);
                y += dir;
            }
        }
    }
    found.extend(extra);
    found.sort_unstable();
    found.dedup();
}

/// Union-find over a band's non-isolated lakes.
#[derive(Default)]
struct Uf {
    parent: Vec<u32>,
    size: Vec<u32>,
}

impl Uf {
    fn find(&mut self, mut i: u32) -> u32 {
        while self.parent[i as usize] != i {
            let p = self.parent[i as usize];
            self.parent[i as usize] = self.parent[p as usize];
            i = p;
        }
        i
    }

    fn union(&mut self, a: u32, b: u32) {
        let (ra, rb) = (self.find(a), self.find(b));
        if ra == rb {
            return;
        }
        let (big, small) = if self.size[ra as usize] >= self.size[rb as usize] { (ra, rb) } else { (rb, ra) };
        self.parent[small as usize] = big;
        self.size[big as usize] += self.size[small as usize];
    }
}

/// Stage A over a band: the clusters (8-connected lake chunks, at least `k_min`) whose first
/// row is in [z0, z1), over cx in [x0, x1); each as its chunks.
/// Stage A's time by part (ns, summed over threads): even rows, odd rows, neighbor checks, the
/// clusters' flood.
pub static BAND_NS: [std::sync::atomic::AtomicU64; 4] = [const { std::sync::atomic::AtomicU64::new(0) }; 4];

fn add_ns(i: usize, t: std::time::Instant) {
    BAND_NS[i].fetch_add(t.elapsed().as_nanos() as u64, std::sync::atomic::Ordering::Relaxed);
}

pub fn band_clusters(w: &World, x0: i32, x1: i32, z0: i32, z1: i32, k_min: usize) -> Vec<Vec<(i32, i32)>> {
    // rows z0 - 2 .. z1 + 16: a cluster starting in the band is seen whole (none is 16 rows tall)
    let (ra, rb) = ((z0 - 2).max(CHUNK_MIN), (z1 + 16).min(CHUNK_MAX + 1));
    // every buffer is the thread's own and reused: fresh 75 KB rows per row made 170 threads
    // fight over page faults
    thread_local! {
        static SCRATCH: std::cell::RefCell<Scratch> = std::cell::RefCell::new(Scratch::default());
    }
    SCRATCH.with(|s| {
        let s = &mut *s.borrow_mut();
        let Scratch { pool, uf, pos, prev, curn } = s;
        uf.parent.clear();
        uf.size.clear();
        pos.clear();
        prev.clear();
        curn.clear();
        let mut rows: HashMap<i32, Vec<i32>> = HashMap::new();
        let take = |pool: &mut Vec<Vec<i32>>| {
            let mut v = pool.pop().unwrap_or_else(|| Vec::with_capacity(32 * 1024));
            v.clear();
            v
        };
        for r in ra..rb {
            // rows r - 1, r, r + 1 must exist; odd rows need their even neighbors
            for q in [r - 2, r - 1, r, r + 1, r + 2] {
                if q.rem_euclid(2) == 0 && q >= CHUNK_MIN && q <= CHUNK_MAX && !rows.contains_key(&q) {
                    let t = std::time::Instant::now();
                    let mut v = take(pool);
                    row_lakes(w, q, x0, x1, &mut v);
                    rows.insert(q, v);
                    add_ns(0, t);
                }
            }
            for q in [r - 1, r, r + 1] {
                if q.rem_euclid(2) == 1 && q >= CHUNK_MIN && q <= CHUNK_MAX && !rows.contains_key(&q) {
                    let t = std::time::Instant::now();
                    let e = Vec::new();
                    let mut v = take(pool);
                    odd_row(w, q, rows.get(&(q - 1)).unwrap_or(&e), rows.get(&(q + 1)).unwrap_or(&e), x0, x1, &mut v);
                    rows.insert(q, v);
                    add_ns(1, t);
                }
            }
            let t = std::time::Instant::now();
            let e = Vec::new();
            let (up, cur, down) = (rows.get(&(r - 1)).unwrap_or(&e), rows.get(&r).unwrap_or(&e), rows.get(&(r + 1)).unwrap_or(&e));
            let (mut iu, mut id, mut ip) = (0, 0, 0);
            curn.clear();
            for (i, &cx) in cur.iter().enumerate() {
                while iu < up.len() && up[iu] < cx - 1 {
                    iu += 1;
                }
                while id < down.len() && down[id] < cx - 1 {
                    id += 1;
                }
                let side = (i > 0 && cur[i - 1] == cx - 1) || (i + 1 < cur.len() && cur[i + 1] == cx + 1);
                if !(side || (iu < up.len() && up[iu] <= cx + 1) || (id < down.len() && down[id] <= cx + 1)) {
                    continue;
                }
                // a node: joined to its neighbors in this row (to the left) and the row above
                let n = uf.parent.len() as u32;
                uf.parent.push(n);
                uf.size.push(1);
                pos.push((cx, r));
                if let Some(&(px, pn)) = curn.last() {
                    if px == cx - 1 {
                        uf.union(n, pn);
                    }
                }
                while ip < prev.len() && prev[ip].0 < cx - 1 {
                    ip += 1;
                }
                let mut k = ip;
                while k < prev.len() && prev[k].0 <= cx + 1 {
                    uf.union(n, prev[k].1);
                    k += 1;
                }
                curn.push((cx, n));
            }
            std::mem::swap(prev, curn);
            let old: Vec<i32> = rows.keys().copied().filter(|&q| q < r - 2).collect();
            for q in old {
                if let Some(v) = rows.remove(&q) {
                    pool.push(v);
                }
            }
            add_ns(2, t);
        }
        pool.extend(rows.into_values());
        let t = std::time::Instant::now();
        // the clusters of k_min or more whose first row is in the band
        let mut groups: HashMap<u32, Vec<(i32, i32)>> = HashMap::new();
        for i in 0..pos.len() as u32 {
            let root = uf.find(i);
            if uf.size[root as usize] as usize >= k_min {
                groups.entry(root).or_default().push(pos[i as usize]);
            }
        }
        let mut out = Vec::new();
        for (_, mut members) in groups {
            let top = members.iter().map(|m| m.1).min().unwrap();
            if top >= z0 && top < z1 && top > ra {
                members.sort_by_key(|&(x, z)| (z, x));
                out.push(members);
            }
        }
        out.sort();
        add_ns(3, t);
        out
    })
}

/// A stage-A thread's reused buffers.
#[derive(Default)]
struct Scratch {
    pool: Vec<Vec<i32>>,
    uf: Uf,
    pos: Vec<(i32, i32)>,
    prev: Vec<(i32, u32)>,
    curn: Vec<(i32, u32)>,
}

/// The lakes of a cluster's chunks (the placement draws and the lake's grid).
pub fn cluster_lakes(w: &World, chunks: &[(i32, i32)]) -> Vec<PlacedLake> {
    chunks
        .iter()
        .filter_map(|&(cx, cz)| {
            let mut a = surface_attempt(w, cx, cz)?;
            let shape = lake_shape(&mut a.rng);
            Some(PlacedLake { cx, cz, ox: a.ox, oz: a.oz, shape })
        })
        .collect()
}

/// `cluster_lakes` with only the lava half of each grid (stage A: twice as fast).
pub fn cluster_lakes_lava(w: &World, chunks: &[(i32, i32)]) -> Vec<PlacedLake> {
    chunks
        .iter()
        .filter_map(|&(cx, cz)| {
            let mut a = surface_attempt(w, cx, cz)?;
            let shape = crate::lake::lake_lava_shape(&mut a.rng);
            Some(PlacedLake { cx, cz, ox: a.ox, oz: a.oz, shape })
        })
        .collect()
}

/// Stage A's score of a cluster: the largest union of its lakes' lava at one height (lava
/// blocks), with that union's lake count and center (blocks).
pub fn potential(lakes: &[PlacedLake]) -> (u32, usize, i32, i32) {
    let comps = components(lakes);
    match comps.iter().max_by_key(|c| (c.volume, c.lakes.len())) {
        // components() works on the placement positions; the lake box starts 8 blocks before
        Some(c) => (c.volume, c.lakes.len(), (c.min_x + c.max_x) / 2 - 8, (c.min_z + c.max_z) / 2 - 8),
        None => (0, 0, 0, 0),
    }
}

/// Stage B's result for a cluster.
#[derive(Clone, Debug, Default)]
pub struct SimResult {
    /// The largest 6-connected body of the placed lakes' lava (blocks).
    pub volume: u32,
    /// Lakes in that body.
    pub lakes: usize,
    /// Lakes placed (their border check passed) and attempted.
    pub placed: usize,
    pub tried: usize,
    /// A lava block of the body (its top layer) for /tp.
    pub at: [i32; 3],
    /// Each lake's WORLD_SURFACE_WG height (y of the lake's position) from the noise fill.
    pub heights: Vec<i32>,
    /// Each refused lake: its index, the border check that failed and the block it read.
    pub refusals: Vec<(usize, &'static str, [i32; 3])>,
}

/// The WORLD_SURFACE_WG height at (x, z) (one above the column's highest non-air block) from the
/// noise fill of its chunk: y 48..143 first, the rest of the column only when the surface is
/// outside that range.
pub fn wg_height_at(wg: &worldgen26::WorldGen, x: i32, z: i32) -> i32 {
    let (cx, cz) = (x.div_euclid(16), z.div_euclid(16));
    let (lx, lz) = (x - cx * 16, z - cz * 16);
    let top = |f: &worldgen26::ChunkFill| (f.min_y..=f.max_y).rev().find(|&y| f.blocks[f.index(lx, y, lz)] != 0);
    let f = wg.fill_chunk(cx, cz, 48, 143);
    match top(&f) {
        Some(y) if y < 143 => y + 1,
        Some(_) => top(&wg.fill_chunk(cx, cz, 144, 319)).map_or(144, |y| y + 1),
        None => top(&wg.fill_chunk(cx, cz, -64, 47)).map_or(-64, |y| y + 1),
    }
}

/// Stage B: the lakes placed on the exact noise fill (`LakeFeature.place`'s border check: a
/// liquid next to the cave-air half fails, anything but a solid block or the same lava next to
/// the lava half fails), in chunk order; the largest body of their lava. Only the lakes within 7
/// blocks (height) of the height whose lakes union best are placed: the others' boxes cannot
/// reach theirs.
pub fn simulate(wg: &worldgen26::WorldGen, lakes: &[PlacedLake], threads: usize) -> SimResult {
    use worldgen26::{Block, BlockBox};
    let mut res = SimResult { tried: lakes.len(), ..Default::default() };
    if lakes.is_empty() {
        return res;
    }
    // 1. the heightmap at each lake's position
    let heights: Vec<i32> = lakes.iter().map(|l| wg_height_at(wg, l.x0(), l.z0())).collect();
    res.heights = heights.clone();
    let mut best_h = (0u32, heights[0]);
    let mut hs = heights.clone();
    hs.sort_unstable();
    hs.dedup();
    for &h in &hs {
        let grp: Vec<PlacedLake> = lakes.iter().zip(&heights).filter(|&(_, &g)| g == h).map(|(l, _)| *l).collect();
        let v = components(&grp).iter().map(|c| c.volume).max().unwrap_or(0);
        if v > best_h.0 {
            best_h = (v, h);
        }
    }
    let sel: Vec<usize> = (0..lakes.len()).filter(|&i| (heights[i] - best_h.1).abs() < 8).collect();
    // 2. the box every selected lake's grid reads (x0 - 8 .. x0 + 7, h - 4 .. h + 3)
    let bx0 = sel.iter().map(|&i| lakes[i].x0() - 8).min().unwrap();
    let bx1 = sel.iter().map(|&i| lakes[i].x0() + 7).max().unwrap();
    let bz0 = sel.iter().map(|&i| lakes[i].z0() - 8).min().unwrap();
    let bz1 = sel.iter().map(|&i| lakes[i].z0() + 7).max().unwrap();
    let by0 = sel.iter().map(|&i| heights[i] - 4).min().unwrap().max(-64);
    let by1 = sel.iter().map(|&i| heights[i] + 3).max().unwrap().min(319);
    let bbox = BlockBox::new(bx0, by0, bz0, bx1, by1, bz1);
    let mut g = wg.fill(bbox, false, threads).blocks;
    let (sx, sy, sz) = (bbox.size_x(), bbox.size_y(), bbox.size_z());
    let at = |x: i32, y: i32, z: i32| -> Option<usize> {
        if x < bx0 || x > bx1 || y < by0 || y > by1 || z < bz0 || z > bz1 {
            None
        } else {
            Some((((y - by0) as usize) * sz + (z - bz0) as usize) * sx + (x - bx0) as usize)
        }
    };
    const LAVA_PLACED: u8 = 4;
    let mut placed = vec![false; lakes.len()];
    // 3. place in chunk order (the order the game decorates them in is not fixed; lakes at one
    // height union whatever the order)
    let mut order: Vec<usize> = sel.clone();
    order.sort_by_key(|&i| (lakes[i].cz, lakes[i].cx));
    for &i in &order {
        let l = &lakes[i];
        let h = heights[i];
        if h <= -64 + 4 {
            continue;
        }
        let (ox, oy, oz) = (l.x0() - 8, h - 4, l.z0() - 8);
        let grid = |x: i32, y: i32, z: i32| -> bool { (0..16).contains(&x) && (0..8).contains(&y) && (0..16).contains(&z) && l.shape.get(x as usize, y as usize, z as usize) };
        let mut ok = true;
        'check: for x in 0..16 {
            for z in 0..16 {
                for y in 0..8 {
                    if grid(x, y, z) {
                        continue;
                    }
                    let border = grid(x + 1, y, z) || grid(x - 1, y, z) || grid(x, y, z + 1) || grid(x, y, z - 1) || grid(x, y + 1, z) || grid(x, y - 1, z);
                    if !border {
                        continue;
                    }
                    let b = at(ox + x, oy + y, oz + z).map(|k| g[k]).unwrap_or(Block::Solid as u8);
                    let liquid = b == Block::Water as u8 || b == Block::Lava as u8 || b == LAVA_PLACED;
                    let lava = b == Block::Lava as u8 || b == LAVA_PLACED;
                    if y >= 4 && liquid {
                        ok = false;
                        res.refusals.push((i, if b == Block::Water as u8 { "water by the air half" } else { "lava by the air half" }, [ox + x, oy + y, oz + z]));
                        break 'check;
                    }
                    if y < 4 && b != Block::Solid as u8 && !lava {
                        ok = false;
                        res.refusals.push((i, if b == Block::Water as u8 { "water by the lava half" } else { "air by the lava half" }, [ox + x, oy + y, oz + z]));
                        break 'check;
                    }
                }
            }
        }
        if !ok {
            continue;
        }
        res.placed += 1;
        placed[i] = true;
        for x in 0..16 {
            for z in 0..16 {
                for y in 1..7 {
                    if grid(x, y, z) {
                        if let Some(k) = at(ox + x, oy + y, oz + z) {
                            g[k] = if y >= 4 { Block::Air as u8 } else { LAVA_PLACED };
                        }
                    }
                }
            }
        }
    }
    // 4. the largest 6-connected body of placed lava, and which lakes it holds
    let mut seen = vec![false; g.len()];
    let mut stack = Vec::new();
    for s in 0..g.len() {
        if g[s] != LAVA_PLACED || seen[s] {
            continue;
        }
        seen[s] = true;
        stack.push(s);
        let (mut n, mut top) = (0u32, (i32::MIN, 0usize));
        let mut cells = Vec::new();
        while let Some(k) = stack.pop() {
            n += 1;
            cells.push(k);
            let x = k % sx;
            let z = (k / sx) % sz;
            let y = k / (sx * sz);
            if y as i32 > top.0 {
                top = (y as i32, k);
            }
            let mut push = |k2: usize| {
                if g[k2] == LAVA_PLACED && !seen[k2] {
                    seen[k2] = true;
                    stack.push(k2);
                }
            };
            if x > 0 {
                push(k - 1);
            }
            if x + 1 < sx {
                push(k + 1);
            }
            if z > 0 {
                push(k - sx);
            }
            if z + 1 < sz {
                push(k + sx);
            }
            if y > 0 {
                push(k - sx * sz);
            }
            if y + 1 < sy {
                push(k + sx * sz);
            }
        }
        if n > res.volume {
            res.volume = n;
            let k = top.1;
            res.at = [bx0 + (k % sx) as i32, by0 + (k / (sx * sz)) as i32, bz0 + ((k / sx) % sz) as i32];
            // the lakes whose lava grid reaches the body
            let set: std::collections::HashSet<usize> = cells.into_iter().collect();
            res.lakes = lakes
                .iter()
                .zip(&heights)
                .zip(&placed)
                .filter(|((l, h), p)| {
                    let (ox, oy, oz) = (l.x0() - 8, **h - 4, l.z0() - 8);
                    **p && (0..16).any(|x| (0..16).any(|z| (1..4).any(|y| l.shape.get(x, y, z) && at(ox + x as i32, oy + y as i32, oz + z as i32).is_some_and(|k| set.contains(&k)))))
                })
                .count();
        }
    }
    res
}

/// A saved world's blocks by class (0 air, 1 other, 2 water, 3 lava), chunk by chunk.
pub struct SavedWorld {
    dim: std::path::PathBuf,
    cache: HashMap<(i32, i32), Vec<u8>>,
    chunks: HashMap<(i32, i32), Option<terrain::region::Chunk>>,
}

impl SavedWorld {
    pub fn new(dim: &std::path::Path) -> Self {
        Self { dim: dim.to_path_buf(), cache: HashMap::new(), chunks: HashMap::new() }
    }

    /// The chunk's status ("" when not saved).
    pub fn status(&mut self, cx: i32, cz: i32) -> String {
        self.chunk(cx, cz).map(|c| c.status.clone()).unwrap_or_default()
    }

    fn chunk(&mut self, cx: i32, cz: i32) -> Option<&terrain::region::Chunk> {
        if !self.chunks.contains_key(&(cx, cz)) {
            let c = terrain::region::read_chunk(&self.dim, cx, cz, &mut self.cache, crate::verify::HEIGHT).ok().flatten();
            self.chunks.insert((cx, cz), c);
        }
        self.chunks.get(&(cx, cz)).and_then(|c| c.as_ref())
    }

    pub fn class(&mut self, x: i32, y: i32, z: i32) -> u8 {
        let Some(c) = self.chunk(x.div_euclid(16), z.div_euclid(16)) else {
            return 1;
        };
        let s = c.state(x, y, z);
        if s == "minecraft:air" || s == "minecraft:cave_air" || s == "minecraft:void_air" {
            0
        } else if s.starts_with("minecraft:lava") {
            3
        } else if s.starts_with("minecraft:water") {
            2
        } else {
            1
        }
    }
}

/// Where a predicted lake sits in a saved world: the height (the lake's position y) at which most
/// of its lava cells are lava, with the matching and total cell counts.
pub fn find_in_world(world: &mut SavedWorld, l: &PlacedLake) -> Option<(i32, u32, u32)> {
    let cells: Vec<(i32, i32, i32)> = (0..16)
        .flat_map(|x| (0..16).flat_map(move |z| (1..4).map(move |y| (x, y, z))))
        .filter(|&(x, y, z)| l.shape.get(x as usize, y as usize, z as usize))
        .collect();
    let &(fx, _, fz) = cells.iter().find(|c| c.1 == 3)?;
    let (bx, bz) = (l.x0() - 8 + fx, l.z0() - 8 + fz);
    let mut best: Option<(i32, u32, u32)> = None;
    // surface lakes only: the bottom sea and the aquifer lakes (y < -10) match any shape
    for y in -9..320 {
        if world.class(bx, y, bz) != 3 {
            continue;
        }
        for gy in 1..4 {
            // the column's cell at grid y `gy` is block y: h = y + 4 - gy
            let h = y + 4 - gy;
            let m = cells.iter().filter(|&&(x, cy, z)| world.class(l.x0() - 8 + x, h - 4 + cy, l.z0() - 8 + z) == 3).count() as u32;
            if best.is_none_or(|b| m > b.1) {
                best = Some((h, m, cells.len() as u32));
            }
        }
    }
    best
}

/// One lava body of a saved world's box.
#[derive(Clone, Debug, Default)]
pub struct SurfaceBody {
    pub sources: u32,
    pub flowing: u32,
    /// Its blocks that are their column's highest non-air block (open to the sky).
    pub exposed: u32,
    pub min: [i32; 3],
    pub max: [i32; 3],
    /// Its highest exposed block (or highest block).
    pub at: [i32; 3],
}

/// Stage C's reading: the 6-connected lava bodies in a saved world's box (y0..=y1), largest by
/// sources first, with how many of their blocks are open to the sky (`y_top` the scan's top).
pub fn surface_bodies(dim: &std::path::Path, x0: i32, x1: i32, y0: i32, y1: i32, z0: i32, z1: i32) -> anyhow::Result<Vec<SurfaceBody>> {
    use terrain::region;
    let (nx, ny, nz) = ((x1 - x0 + 1) as usize, (y1 - y0 + 1) as usize, (z1 - z0 + 1) as usize);
    // 0 none, 1 flowing, 2 source; +4 when open to the sky
    let mut cell = vec![0u8; nx * ny * nz];
    let idx = |x: usize, y: usize, z: usize| (x * nz + z) * ny + y;
    let mut cache = HashMap::new();
    for cx in x0.div_euclid(16)..=x1.div_euclid(16) {
        for cz in z0.div_euclid(16)..=z1.div_euclid(16) {
            let Some(ch) = region::read_chunk(dim, cx, cz, &mut cache, crate::verify::HEIGHT)? else {
                anyhow::bail!("chunk {cx} {cz} is not generated in {}", dim.display());
            };
            for bx in (cx * 16).max(x0)..=(cx * 16 + 15).min(x1) {
                for bz in (cz * 16).max(z0)..=(cz * 16 + 15).min(z1) {
                    let mut open = true;
                    for by in (y0..=319).rev() {
                        let s = ch.state(bx, by, bz);
                        let air = s == "minecraft:air" || s == "minecraft:cave_air" || s == "minecraft:void_air";
                        if let Some(rest) = s.strip_prefix("minecraft:lava") {
                            if by <= y1 {
                                let v = if rest.is_empty() || rest.contains("level=0]") || rest.contains("level=0,") { 2 } else { 1 };
                                cell[idx((bx - x0) as usize, (by - y0) as usize, (bz - z0) as usize)] = v + if open { 4 } else { 0 };
                            }
                        }
                        if !air {
                            open = false;
                        }
                    }
                }
            }
        }
    }
    let mut seen = vec![false; cell.len()];
    let mut out = Vec::new();
    let mut stack = Vec::new();
    for s in 0..cell.len() {
        if cell[s] == 0 || seen[s] {
            continue;
        }
        seen[s] = true;
        stack.push(s);
        let mut b = SurfaceBody { min: [i32::MAX; 3], max: [i32::MIN; 3], at: [0, i32::MIN, 0], ..Default::default() };
        let mut best_open = false;
        while let Some(k) = stack.pop() {
            let y = k % ny;
            let z = (k / ny) % nz;
            let x = k / (ny * nz);
            let c = cell[k];
            if c & 3 == 2 {
                b.sources += 1;
            } else {
                b.flowing += 1;
            }
            let p = [x0 + x as i32, y0 + y as i32, z0 + z as i32];
            let open = c & 4 != 0;
            if open {
                b.exposed += 1;
            }
            if (open && !best_open) || (open == best_open && p[1] > b.at[1]) {
                b.at = p;
                best_open = open;
            }
            for i in 0..3 {
                b.min[i] = b.min[i].min(p[i]);
                b.max[i] = b.max[i].max(p[i]);
            }
            let mut push = |k2: usize| {
                if cell[k2] != 0 && !seen[k2] {
                    seen[k2] = true;
                    stack.push(k2);
                }
            };
            if y > 0 {
                push(k - 1);
            }
            if y + 1 < ny {
                push(k + 1);
            }
            if z > 0 {
                push(k - ny);
            }
            if z + 1 < nz {
                push(k + ny);
            }
            if x > 0 {
                push(k - ny * nz);
            }
            if x + 1 < nx {
                push(k + ny * nz);
            }
        }
        out.push(b);
    }
    out.sort_by(|a, b| b.sources.cmp(&a.sources));
    Ok(out)
}

/// Lava bodies of a saved world's box grouped when they lie within `gap` blocks of one another:
/// two lakes with a one-block wall between them are two bodies, one lake to the eye. Per group:
/// its bodies' lava, the lava open to the sky (its column's highest non-air block), the lava
/// with air right above it (a lake's surface, under leaves or not) and the columns it covers.
#[derive(Clone, Debug, Default)]
pub struct LavaGroup {
    /// Each body's lava sources, largest first.
    pub parts: Vec<u32>,
    pub sources: u32,
    pub flowing: u32,
    pub exposed: u32,
    pub air_above: u32,
    pub columns: u32,
    pub min: [i32; 3],
    pub max: [i32; 3],
    /// Its highest block open to the sky (or its highest block).
    pub at: [i32; 3],
}

/// `lava_groups`' result: the groups, largest by sources first, and the group of each lava block.
pub struct LavaGroups {
    pub groups: Vec<LavaGroup>,
    label: Vec<u32>,
    origin: [i32; 3],
    n: [usize; 3],
}

impl LavaGroups {
    /// The group holding the lava block at (x, y, z).
    pub fn group_at(&self, x: i32, y: i32, z: i32) -> Option<usize> {
        let p = [x - self.origin[0], y - self.origin[1], z - self.origin[2]];
        if p.iter().zip(self.n.iter()).any(|(&v, &n)| v < 0 || v as usize >= n) {
            return None;
        }
        let l = self.label[(p[0] as usize * self.n[2] + p[2] as usize) * self.n[1] + p[1] as usize];
        (l != u32::MAX).then_some(l as usize)
    }
}

/// The lava bodies (6-connected) of a saved world's box, y0..=y1, grouped when blocks of two
/// bodies are at most `gap` blocks apart (Chebyshev distance `gap + 1`).
#[allow(clippy::too_many_arguments)]
pub fn lava_groups(dim: &std::path::Path, x0: i32, x1: i32, y0: i32, y1: i32, z0: i32, z1: i32, gap: i32) -> anyhow::Result<LavaGroups> {
    use terrain::region;
    let (nx, ny, nz) = ((x1 - x0 + 1) as usize, (y1 - y0 + 1) as usize, (z1 - z0 + 1) as usize);
    // 1 flowing, 2 source; +4 open to the sky; +8 air right above
    let mut cell = vec![0u8; nx * ny * nz];
    let idx = |x: usize, y: usize, z: usize| (x * nz + z) * ny + y;
    let coords = |k: usize| (k / (ny * nz), k % ny, (k / ny) % nz);
    let air = |s: &str| s == "minecraft:air" || s == "minecraft:cave_air" || s == "minecraft:void_air";
    let mut cache = HashMap::new();
    for cx in x0.div_euclid(16)..=x1.div_euclid(16) {
        for cz in z0.div_euclid(16)..=z1.div_euclid(16) {
            let Some(ch) = region::read_chunk(dim, cx, cz, &mut cache, crate::verify::HEIGHT)? else {
                anyhow::bail!("chunk {cx} {cz} is not generated in {}", dim.display());
            };
            for bx in (cx * 16).max(x0)..=(cx * 16 + 15).min(x1) {
                for bz in (cz * 16).max(z0)..=(cz * 16 + 15).min(z1) {
                    let (mut open, mut above_air) = (true, true);
                    for by in (y0..=319).rev() {
                        let s = ch.state(bx, by, bz);
                        if let Some(rest) = s.strip_prefix("minecraft:lava") {
                            if by <= y1 {
                                let v = if rest.is_empty() || rest.contains("level=0]") || rest.contains("level=0,") { 2 } else { 1 };
                                cell[idx((bx - x0) as usize, (by - y0) as usize, (bz - z0) as usize)] = v + if open { 4 } else { 0 } + if above_air { 8 } else { 0 };
                            }
                        }
                        let a = air(s);
                        if !a {
                            open = false;
                        }
                        above_air = a;
                    }
                }
            }
        }
    }
    // the bodies
    let mut body = vec![u32::MAX; cell.len()];
    let mut nbodies = 0u32;
    let mut stack = Vec::new();
    for s in 0..cell.len() {
        if cell[s] == 0 || body[s] != u32::MAX {
            continue;
        }
        body[s] = nbodies;
        stack.push(s);
        while let Some(k) = stack.pop() {
            let (x, y, z) = coords(k);
            let mut nbrs = [usize::MAX; 6];
            if x > 0 {
                nbrs[0] = idx(x - 1, y, z);
            }
            if x + 1 < nx {
                nbrs[1] = idx(x + 1, y, z);
            }
            if y > 0 {
                nbrs[2] = k - 1;
            }
            if y + 1 < ny {
                nbrs[3] = k + 1;
            }
            if z > 0 {
                nbrs[4] = idx(x, y, z - 1);
            }
            if z + 1 < nz {
                nbrs[5] = idx(x, y, z + 1);
            }
            for k2 in nbrs {
                if k2 != usize::MAX && cell[k2] != 0 && body[k2] == u32::MAX {
                    body[k2] = nbodies;
                    stack.push(k2);
                }
            }
        }
        nbodies += 1;
    }
    // bodies within the gap joined
    fn find(p: &mut [u32], mut i: u32) -> u32 {
        while p[i as usize] != i {
            p[i as usize] = p[p[i as usize] as usize];
            i = p[i as usize];
        }
        i
    }
    let mut parent: Vec<u32> = (0..nbodies).collect();
    let r = gap.max(0) + 1;
    for k in 0..cell.len() {
        if cell[k] == 0 {
            continue;
        }
        let (x, y, z) = coords(k);
        for dx in -r..=r {
            let a = x as i32 + dx;
            if a < 0 || a as usize >= nx {
                continue;
            }
            for dz in -r..=r {
                let c = z as i32 + dz;
                if c < 0 || c as usize >= nz {
                    continue;
                }
                for dy in -r..=r {
                    let b = y as i32 + dy;
                    if b < 0 || b as usize >= ny {
                        continue;
                    }
                    let k2 = idx(a as usize, b as usize, c as usize);
                    if cell[k2] != 0 && body[k2] != body[k] {
                        let (ra, rb) = (find(&mut parent, body[k]), find(&mut parent, body[k2]));
                        if ra != rb {
                            parent[ra as usize] = rb;
                        }
                    }
                }
            }
        }
    }
    // the groups
    let mut gid = vec![u32::MAX; nbodies as usize];
    let mut groups: Vec<LavaGroup> = Vec::new();
    let mut best_open: Vec<bool> = Vec::new();
    let mut body_sources = vec![0u32; nbodies as usize];
    let mut label = vec![u32::MAX; cell.len()];
    for k in 0..cell.len() {
        if cell[k] == 0 {
            continue;
        }
        let root = find(&mut parent, body[k]) as usize;
        if gid[root] == u32::MAX {
            gid[root] = groups.len() as u32;
            groups.push(LavaGroup { min: [i32::MAX; 3], max: [i32::MIN; 3], at: [0, i32::MIN, 0], ..Default::default() });
            best_open.push(false);
        }
        let g = gid[root] as usize;
        label[k] = g as u32;
        let (x, y, z) = coords(k);
        let p = [x0 + x as i32, y0 + y as i32, z0 + z as i32];
        let c = cell[k];
        let gr = &mut groups[g];
        if c & 3 == 2 {
            gr.sources += 1;
            body_sources[body[k] as usize] += 1;
        } else {
            gr.flowing += 1;
        }
        let open = c & 4 != 0;
        gr.exposed += open as u32;
        gr.air_above += (c & 8 != 0) as u32;
        if (open && !best_open[g]) || (open == best_open[g] && p[1] > gr.at[1]) {
            gr.at = p;
            best_open[g] = open;
        }
        for i in 0..3 {
            gr.min[i] = gr.min[i].min(p[i]);
            gr.max[i] = gr.max[i].max(p[i]);
        }
    }
    for b in 0..nbodies {
        let root = find(&mut parent, b) as usize;
        groups[gid[root] as usize].parts.push(body_sources[b as usize]);
    }
    for gr in groups.iter_mut() {
        gr.parts.sort_unstable_by(|a, b| b.cmp(a));
    }
    let mut present: Vec<u32> = Vec::new();
    for x in 0..nx {
        for z in 0..nz {
            present.clear();
            for y in 0..ny {
                let l = label[idx(x, y, z)];
                if l != u32::MAX && !present.contains(&l) {
                    present.push(l);
                }
            }
            for &l in &present {
                groups[l as usize].columns += 1;
            }
        }
    }
    // largest first
    let mut order: Vec<usize> = (0..groups.len()).collect();
    order.sort_by(|&a, &b| groups[b].sources.cmp(&groups[a].sources));
    let mut rank = vec![0u32; groups.len()];
    for (r, &g) in order.iter().enumerate() {
        rank[g] = r as u32;
    }
    for l in label.iter_mut() {
        if *l != u32::MAX {
            *l = rank[*l as usize];
        }
    }
    let groups = order.into_iter().map(|g| groups[g].clone()).collect();
    Ok(LavaGroups { groups, label, origin: [x0, y0, z0], n: [nx, ny, nz] })
}

/// Stage C: the official server generates the area around (x, z) (+-`half`); the largest lava
/// body in y `y0..=y1` that is open to the sky.
#[allow(clippy::too_many_arguments)]
pub fn official_surface(seed: i64, x: i32, z: i32, half: i32, y0: i32, y1: i32, keep: &std::path::Path, processors: u32) -> anyhow::Result<Option<SurfaceBody>> {
    let dim = crate::verify::generate_area("26.3", seed, x, z, half, keep, processors)?;
    let bodies = surface_bodies(&dim, x - half, x + half, y0, y1, z - half, z + half)?;
    Ok(bodies.into_iter().find(|b| b.exposed > 0))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn grid_clusters_match_a_brute_force_scan() {
        // every 8-connected cluster of >= 2 lake chunks that holds a grid chunk, each once
        let w = World::new(77);
        let g = Grid { s: 4, x0: -3000, x1: 3000, z0: -400, z1: 400 };
        let mut got = grid_clusters(&w, &g, 0, g.rows(), 2, None);
        got.sort();
        let mut lakes = std::collections::HashSet::new();
        for cz in g.z0 - 30..g.z1 + 30 {
            for cx in g.x0 - 30..g.x1 + 30 {
                if has_lake(&w, cx, cz) {
                    lakes.insert((cx, cz));
                }
            }
        }
        let mut seen = std::collections::HashSet::new();
        let mut want = Vec::new();
        for &s in &lakes {
            if !seen.insert(s) {
                continue;
            }
            let (mut comp, mut st) = (vec![], vec![s]);
            while let Some((x, z)) = st.pop() {
                comp.push((x, z));
                for (dx, dz) in NEIGHBORS {
                    let n = (x + dx, z + dz);
                    if lakes.contains(&n) && seen.insert(n) {
                        st.push(n);
                    }
                }
            }
            if comp.len() >= 2 && comp.iter().any(|&(a, b)| g.on(a, b)) {
                comp.sort_by_key(|&(x, z)| (z, x));
                want.push(comp);
            }
        }
        want.sort();
        assert!(want.len() > 20, "{} clusters", want.len());
        assert_eq!(got, want);
    }

    #[test]
    fn has_lake_matches_the_attempt() {
        let w = World::new(987654321);
        for cx in -500..500 {
            assert_eq!(has_lake(&w, cx, -42), surface_attempt(&w, cx, -42).is_some(), "cx {cx}");
        }
    }

    #[test]
    fn row_lakes_matches_has_lake() {
        let w = World::new(-5i64 as u64);
        let mut v = Vec::new();
        row_lakes(&w, 17, -1000, 1000, &mut v);
        let want: Vec<i32> = (-1000..1000).filter(|&cx| has_lake(&w, cx, 17)).collect();
        assert_eq!(v, want);
    }

    #[test]
    fn band_clusters_match_a_brute_force_scan() {
        // every cluster of >= 3 lakes in the area, except those lying in one odd row
        let w = World::new(1234);
        let (x0, x1, z0, z1) = (-3000, 3000, -400, 400);
        let got = band_clusters(&w, x0, x1, z0, z1, 3);
        let mut lakes = std::collections::HashSet::new();
        for cz in z0 - 20..z1 + 20 {
            for cx in x0..x1 {
                if has_lake(&w, cx, cz) {
                    lakes.insert((cx, cz));
                }
            }
        }
        let mut seen = std::collections::HashSet::new();
        let mut want = Vec::new();
        for &s in &lakes {
            if seen.contains(&s) {
                continue;
            }
            let mut comp = vec![];
            let mut st = vec![s];
            seen.insert(s);
            while let Some((x, z)) = st.pop() {
                comp.push((x, z));
                for dz in -1..=1 {
                    for dx in -1..=1 {
                        let n = (x + dx, z + dz);
                        if lakes.contains(&n) && seen.insert(n) {
                            st.push(n);
                        }
                    }
                }
            }
            let top = comp.iter().map(|c| c.1).min().unwrap();
            let one_odd_row = comp.iter().all(|c| c.1 == comp[0].1) && comp[0].1.rem_euclid(2) == 1;
            if comp.len() >= 3 && top >= z0 && top < z1 && !one_odd_row && comp.iter().all(|c| c.0 >= x0 && c.0 < x1) {
                comp.sort_by_key(|&(x, z)| (z, x));
                want.push(comp);
            }
        }
        want.sort();
        let mut got: Vec<_> = got.into_iter().filter(|c| c.iter().all(|p| p.0 > x0 && p.0 < x1 - 1)).collect();
        got.sort();
        want.retain(|c| c.iter().all(|p| p.0 > x0 && p.0 < x1 - 1));
        assert!(!want.is_empty());
        assert_eq!(got, want);
    }
}
