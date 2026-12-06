//! COMMISSION ("CUDA Optimized Massive Mushroom Island Standalone Search Including Only
//! Necessities": github.com/MinecraftAtHome/COMMISSION at d5a0179f, src/gpu.cu), Minecraft@Home's
//! GPU search for the biggest mushroom islands, on CPU threads: the same stages, thresholds and
//! float arithmetic, run depth-first per seed and keeping exactly the seeds and places the GPU's
//! stages keep, so the two compare on one algorithm (docs/seedfind.md#commission). The AVX-512
//! parts (`simd`) are tuned for the CPU (early exits, byte prefilters with proven bounds, byte
//! lookups instead of gathers, samples summed by lattice columns within a proven bound of the
//! scalar ones and counted the scalar way where that bound is too close to call) and tested lane
//! for lane against the scalar code. Its two learned lattice kernels are in `kernels`.
//!
//! Per seed, in noise coordinates (blocks / 4), "A" and "B" the continentalness' two sums:
//! 1. `filter_seeds`: octaves -9, -8 and -7's fractional y offsets, from the random's draws alone
//!    (no table built); kept when 0.35, 0.11 and 0.04 times their distances to 0.5, both sums, add
//!    up to less than 0.038 (1 in 6,287 seeds). The slice y = 0 then cuts each octave's lattice
//!    half way between two layers of gradients.
//! 2. `filter_gradvecs_1`: every 6 x 6 window of octave -9 A's 256 x 256 lattice, scored by a
//!    learned kernel from its 72 corner gradients (two y layers). The gradient at lattice
//!    (X, Y, Z) is p[c_Y(X) + Z] & 15, so a seed's six-corner column sums for each of the 256
//!    offsets come first, then 4 lookups a window (its centre) and 12 for those past -12.
//! 3. `filter_2_01a`: 16 x 16 samples 128 apart of octaves -9 and -8 A around each window; 27
//!    below -0.55.
//! 4. `filter_gradvecs_2`: octave -9 B's window at each of the 115 x 115 places where A's lattice
//!    repeats within the border (the same kernel scoring).
//! 5. `filter_2_01b`: step 3 for B; 20 below -0.55.
//! 6. `filter_2a`..`filter_2d`: samples of both sums' first 6, 7, 8 and 9 octaves on grids of
//!    16, 32, 64 and 128 a side (128, 64, 40 and 20 apart), at least 24, 110, 340 and 1,540 below
//!    -1.05 (the first two re-centred on what passed).
//!
//! COMMISSION's CPU threads then measure what passes with cubiomes; `mushroom commission` floods
//! it exactly instead.

use crate::{name_hash, smooth, GRAD, K};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

const SILVER: u64 = 0x6A09_E667_F3BC_C909;
const GOLDEN: u64 = 0x9E37_79B9_7F4A_7C15;

fn mix13(mut z: u64) -> u64 {
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}

/// Xoroshiro128++'s output for a state.
#[inline(always)]
fn out(s: (u64, u64)) -> u64 {
    s.0.wrapping_add(s.1).rotate_left(17).wrapping_add(s.0)
}

/// Its state step: xors, shifts and rotations, so linear: step(a ^ b) = step(a) ^ step(b).
#[inline(always)]
fn step(s: (u64, u64)) -> (u64, u64) {
    let h = s.1 ^ s.0;
    (s.0.rotate_left(49) ^ h ^ (h << 21), h.rotate_left(28))
}

/// `XrsrRandom` (src/Random.h), as `init_noise` draws from it.
struct Rng((u64, u64));

impl Rng {
    fn long(&mut self) -> u64 {
        let r = out(self.0);
        self.0 = step(self.0);
        r
    }

    fn float(&mut self) -> f32 {
        (self.long() >> 40) as f32 * 5.960_464_5e-8
    }

    /// `nextInt(bound)`: Lemire's method on the low 32 bits.
    fn int(&mut self, bound: u32) -> u32 {
        let b = bound as u64;
        let mut m = (self.long() as u32 as u64) * b;
        if (m & 0xFFFF_FFFF) < b {
            let t = (bound.wrapping_neg() % bound) as u64;
            while (m & 0xFFFF_FFFF) < t {
                m = (self.long() as u32 as u64) * b;
            }
        }
        (m >> 32) as u32
    }
}

/// `filter_seeds`' cut.
pub const MAX_SCORE: f32 = 0.038;

/// The names' hashes and the octaves' factors (`make_normal_noise_config`: first octave -9,
/// amplitudes 1 1 2 2 2 1 1 1 1).
pub struct Config {
    cont: (u64, u64),
    /// `octave_-9` .. `octave_-1`.
    oct: [(u64, u64); 9],
    /// The first three stepped once (`octave_yo_fork_hash`).
    yo: [(u64, u64); 3],
    /// Per octave: A's input factor, B's, the value factor (floats, as the kernels use them).
    pub f: [[f32; 3]; 9],
    /// The first term is below `MAX_SCORE` exactly when its y offset's 24 bits are within this
    /// of 2^23 (the term grows with their distance; `the_first_term_is_an_interval`).
    span: u64,
}

/// The first term at 24 bits `j` from 2^23, as `Config::score` computes it.
fn first_term(j: u32) -> f32 {
    0.35 * (j as f32 * 5.960_464_5e-8)
}

impl Default for Config {
    fn default() -> Config {
        let oct: [(u64, u64); 9] = std::array::from_fn(|i| name_hash(&format!("octave_{}", i as i32 - 9)));
        let amps = [1.0, 1.0, 2.0, 2.0, 2.0, 1.0, 1.0, 1.0, 1.0];
        let root = 0.16666666666666666 / (0.1 * (1.0 + 1.0 / 9.0));
        let (mut input, mut value) = (1.0 / 512.0, 256.0 / 511.0 * root);
        let mut f = [[0.0f32; 3]; 9];
        for (fi, a) in f.iter_mut().zip(amps) {
            *fi = [input as f32, (input * K) as f32, (value * a) as f32];
            input *= 2.0;
            value *= 0.5;
        }
        let yo = std::array::from_fn(|i| step(oct[i]));
        // the least distance whose first term fails (the term never falls as the distance grows)
        let (mut lo, mut hi) = (0u32, 1 << 23);
        while lo < hi {
            let mid = (lo + hi) / 2;
            if first_term(mid) >= MAX_SCORE {
                hi = mid;
            } else {
                lo = mid + 1;
            }
        }
        Config { cont: name_hash("minecraft:continentalness"), oct, yo, f, span: lo as u64 }
    }
}

impl Config {
    /// The constants `gpu`'s kernels take: the continentalness name hash, the first three
    /// octaves' stepped hashes, `span`.
    pub(crate) fn keys(&self) -> ((u64, u64), [(u64, u64); 3], u64) {
        (self.cont, self.yo, self.span)
    }

    /// The octaves' name hashes (`gpu`'s table kernels take them).
    pub(crate) fn oct(&self) -> [(u64, u64); 9] {
        self.oct
    }

    /// The world's continentalness random (`XrsrRandom_seed_fork`, `from`), before its forks.
    #[inline(always)]
    fn noise(&self, seed: i64) -> Rng {
        let lo = seed as u64 ^ SILVER;
        let mut w = Rng((mix13(lo), mix13(lo.wrapping_add(GOLDEN))));
        let world = (w.long(), w.long());
        Rng((world.0 ^ self.cont.0, world.1 ^ self.cont.1))
    }

    /// The world's continentalness forks, A's and B's (`XrsrRandom_double_fork`).
    #[inline(always)]
    pub fn forks(&self, seed: i64) -> [(u64, u64); 2] {
        let mut n = self.noise(seed);
        [(n.long(), n.long()), (n.long(), n.long())]
    }

    /// Octave i's term of the score without its weight, `f` a fork stepped once: the distance of
    /// its y offset's fraction to 0.5. The offset is the random's second draw, so the state that
    /// draws it is the stepped fork xor the stepped name hash; the fraction is bits 32 to 55 of
    /// the draw.
    #[inline(always)]
    fn dist(&self, f: (u64, u64), i: usize) -> f32 {
        ((((out((f.0 ^ self.yo[i].0, f.1 ^ self.yo[i].1)) >> 32) & 0xFF_FFFF) as f32 * 5.960_464_5e-8) - 0.5).abs()
    }

    /// The score's first term alone (from fork A only). The score only grows from it (its other
    /// terms are fused multiply-adds of non-negative products), so a seed whose first term is
    /// past `MAX_SCORE` fails: 78% of them.
    #[inline(always)]
    pub fn first(&self, seed: i64) -> f32 {
        let mut n = self.noise(seed);
        0.35 * self.dist(step((n.long(), n.long())), 0)
    }

    /// `filter_seeds`' score.
    #[inline(always)]
    pub fn score(&self, seed: i64) -> f32 {
        let [a, b] = self.forks(seed);
        let (a, b) = (step(a), step(b));
        let mut s = 0.35 * self.dist(a, 0);
        s = 0.35f32.mul_add(self.dist(b, 0), s);
        s = 0.11f32.mul_add(self.dist(a, 1), s);
        s = 0.11f32.mul_add(self.dist(b, 1), s);
        s = 0.04f32.mul_add(self.dist(a, 2), s);
        0.04f32.mul_add(self.dist(b, 2), s)
    }
}

/// One octave's `ImprovedNoise` as `init_noise` builds it (offsets from `nextFloat`).
#[derive(Clone, Copy)]
pub struct Tab {
    pub p: [u8; 256],
    pub o: [f32; 3],
}

impl Default for Tab {
    fn default() -> Tab {
        Tab { p: [0; 256], o: [0.0; 3] }
    }
}

impl Tab {
    /// `init_noise(noise, fork.from(name))`.
    pub fn new(fork: (u64, u64), name: (u64, u64)) -> Tab {
        Tab::many(fork, [name])[0]
    }

    /// `new` for several names of one fork, their randoms' chains interleaved (each draw waits on
    /// the one before it: alone, the shuffle is latency-bound).
    pub fn many<const N: usize>(fork: (u64, u64), names: [(u64, u64); N]) -> [Tab; N] {
        let mut r = names.map(|name| Rng((fork.0 ^ name.0, fork.1 ^ name.1)));
        let o: [[f32; 3]; N] = std::array::from_fn(|k| {
            let r = &mut r[k];
            [r.float() * 256.0, r.float() * 256.0, r.float() * 256.0]
        });
        let mut p: [[u8; 256]; N] = [std::array::from_fn(|i| i as u8); N];
        for i in 0..256 {
            for (r, p) in r.iter_mut().zip(p.iter_mut()) {
                let j = r.int(256 - i as u32) as usize;
                p.swap(i, i + j);
            }
        }
        std::array::from_fn(|k| Tab { p: p[k], o: o[k] })
    }

    #[inline(always)]
    fn perm(&self, i: i32) -> i32 {
        self.p[(i & 255) as usize] as i32
    }

    /// The gradient hashes of lattice cell (x, y, z)'s corners 000 100 010 110 001 101 011 111
    /// (`compute_cell`).
    #[inline(always)]
    fn cell(&self, x: i32, y: i32, z: i32) -> [u8; 8] {
        let (p0, p1) = (self.perm(x), self.perm(x + 1));
        let (p00, p01, p10, p11) = (self.perm(p0 + y), self.perm(p0 + y + 1), self.perm(p1 + y), self.perm(p1 + y + 1));
        [p00 + z, p10 + z, p01 + z, p11 + z, p00 + z + 1, p10 + z + 1, p01 + z + 1, p11 + z + 1].map(|i| self.p[(i & 255) as usize])
    }

    /// `sample_noise`: the noise at (x, y, z), its offsets not yet added.
    #[inline(always)]
    pub fn sample(&self, x: f32, y: f32, z: f32) -> f32 {
        let (x, y, z) = (x + self.o[0], y + self.o[1], z + self.o[2]);
        let (ix, iy, iz) = (x.floor() as i32, y.floor() as i32, z.floor() as i32);
        interp(&self.cell(ix, iy, iz), x - ix as f32, y - iy as f32, z - iz as f32)
    }
}

/// `gradDot`.
#[inline(always)]
fn grad(h: u8, x: f32, y: f32, z: f32) -> f32 {
    let g = GRAD[(h & 15) as usize];
    x.mul_add(g[0], y.mul_add(g[1], z * g[2]))
}

/// `lerp1`.
#[inline(always)]
fn lerp(t: f32, a: f32, b: f32) -> f32 {
    t.mul_add(b - a, a)
}

/// The noise in a cell from its corners' hashes and the position in it (`lerp3` of the eight
/// `gradDot`s).
#[inline(always)]
fn interp(c: &[u8; 8], fx: f32, fy: f32, fz: f32) -> f32 {
    let (gx, gy, gz) = (fx - 1.0, fy - 1.0, fz - 1.0);
    let n = [grad(c[0], fx, fy, fz), grad(c[1], gx, fy, fz), grad(c[2], fx, gy, fz), grad(c[3], gx, gy, fz), grad(c[4], fx, fy, gz), grad(c[5], gx, fy, gz), grad(c[6], fx, gy, gz), grad(c[7], gx, gy, gz)];
    let (sx, sy, sz) = (smooth(fx), smooth(fy), smooth(fz));
    lerp(sz, lerp(sy, lerp(sx, n[0], n[1]), lerp(sx, n[2], n[3])), lerp(sy, lerp(sx, n[4], n[5]), lerp(sx, n[6], n[7])))
}

/// A learned 6 x 6 lattice kernel: the score of a corner gradient hash, by y layer, x and z in
/// the window (`host_kernel_0A`'s [y][x][z][V]).
pub type Kernel = [[[[f32; 16]; 6]; 6]; 2];

pub mod kernels;

/// A seed's kernel column sums, [y layer][x in the window][w]: the six corners p[w..w + 6]
/// (`conv_z0`, `conv_z1`). w < 512, the 256 offsets twice, so an offset plus a z needs no wrap;
/// w runs fastest, so a window row's 256 z read four contiguous runs. Then, for the AVX-512
/// prefilters, the centre's sums in ninths and all 12 in sixths, as bytes (`simd::NINTHS`,
/// `simd::SIXTHS`).
#[cfg_attr(not(all(target_arch = "x86_64", target_feature = "avx512f", target_feature = "avx512bw", target_feature = "avx512dq", target_feature = "avx512vl", target_feature = "avx512vbmi")), allow(dead_code))]
pub struct Conv(Box<[[[f32; 512]; 6]; 2]>, Box<[[[i8; 512]; 2]; 2]>, Box<[[[i8; 512]; 6]; 2]>);

impl Default for Conv {
    fn default() -> Conv {
        Conv(Box::new([[[0.0; 512]; 6]; 2]), Box::new([[[0; 512]; 2]; 2]), Box::new([[[0; 512]; 6]; 2]))
    }
}

impl Conv {
    fn set(&mut self, t: &Tab, k: &Kernel) {
        #[cfg(all(target_arch = "x86_64", target_feature = "avx512f", target_feature = "avx512bw", target_feature = "avx512dq", target_feature = "avx512vl", target_feature = "avx512vbmi"))]
        simd::conv(&mut self.0, &mut self.1, &mut self.2, t, k);
        #[cfg(not(all(target_arch = "x86_64", target_feature = "avx512f", target_feature = "avx512bw", target_feature = "avx512dq", target_feature = "avx512vl", target_feature = "avx512vbmi")))]
        self.set_scalar(t, k);
    }

    /// `set` one offset at a time (the reference the AVX-512 one is tested against).
    #[cfg_attr(all(target_arch = "x86_64", target_feature = "avx512f", target_feature = "avx512bw", target_feature = "avx512dq", target_feature = "avx512vl", target_feature = "avx512vbmi", not(test)), allow(dead_code))]
    fn set_scalar(&mut self, t: &Tab, k: &Kernel) {
        for w in 0..256 {
            let pz: [usize; 6] = std::array::from_fn(|d| (t.p[(w + d) & 255] & 15) as usize);
            for (ky, cy) in k.iter().zip(self.0.iter_mut()) {
                for (kx, cx) in ky.iter().zip(cy.iter_mut()) {
                    let mut s = 0.0f32;
                    for (kz, &g) in kx.iter().zip(&pz) {
                        s += kz[g];
                    }
                    cx[w] = s;
                    cx[w + 256] = s;
                }
            }
        }
    }
}

/// The window's centre 2 x 2 (`score_center_2x2`) and all 12 column sums (`score_full_12`), the
/// columns' offsets `i0` (lower y layer) and `i1`.
#[inline(always)]
fn scores(c: &[[[f32; 512]; 6]; 2], i0: &[usize; 6], i1: &[usize; 6]) -> f32 {
    let mut s = 0.0f32;
    for x in 0..6 {
        s += c[0][x][i0[x]];
        s += c[1][x][i1[x]];
    }
    s
}

/// Octave -9 A's lattice cells, in noise coordinates.
const CELL: i32 = 512;

/// The centre of its window (0, 0), and its lattice columns' two y layers' offsets into p:
/// c_Y(X) = p[p[X] + Y], X up to 261 (windows wrap).
fn lattice(t: &Tab) -> (i32, i32, [[usize; 262]; 2]) {
    let (xc, zc) = (((2.5f32 - t.o[0]) * CELL as f32) as i32, ((2.5f32 - t.o[2]) * CELL as f32) as i32);
    let ny = t.o[1] as i32;
    let mut cxy = [[0usize; 262]; 2];
    let [c0, c1] = &mut cxy;
    for (x, (a, b)) in c0.iter_mut().zip(c1.iter_mut()).enumerate() {
        let px = t.p[x & 255] as i32;
        (*a, *b) = (t.perm(px + ny) as usize, t.perm(px + ny + 1) as usize);
    }
    (xc, zc, cxy)
}

/// `filter_gradvecs_1`: the windows of octave -9 A's lattice whose centre scores at least -12 and
/// whole at more than -18.5, their centres into `out`.
fn gradvecs1(t: &Tab, cv: &Conv, out: &mut Vec<(i32, i32)>) {
    #[cfg(all(target_arch = "x86_64", target_feature = "avx512f", target_feature = "avx512bw", target_feature = "avx512dq", target_feature = "avx512vl", target_feature = "avx512vbmi"))]
    simd::gradvecs1(t, cv, out);
    #[cfg(not(all(target_arch = "x86_64", target_feature = "avx512f", target_feature = "avx512bw", target_feature = "avx512dq", target_feature = "avx512vl", target_feature = "avx512vbmi")))]
    gradvecs1_scalar(t, cv, out);
}

/// The seed's `filter_gradvecs_1` windows, from its fork A to the windows (what `gpu` checks its
/// kernels against).
pub(crate) fn seed_gradvecs1(c: &Config, seed: i64, cv: &mut Conv, out: &mut Vec<(i32, i32)>) {
    let t = Tab::new(c.forks(seed)[0], c.oct[0]);
    cv.set(&t, &kernels::A);
    gradvecs1(&t, cv, out);
}

/// Octave -9 A's table of a seed (`gpu`'s check of its `tabs` kernel).
pub(crate) fn seed_tab(c: &Config, seed: i64) -> Tab {
    Tab::new(c.forks(seed)[0], c.oct[0])
}

/// The seed's `filter_2_01a` survivors among its `filter_gradvecs_1` windows `a` (`gpu`'s check).
pub(crate) fn seed_01a(c: &Config, seed: i64, a: &mut Vec<(i32, i32)>) {
    let [t0, t1] = Tab::many(c.forks(seed)[0], [c.oct[0], c.oct[1]]);
    a.retain(|&(x, z)| filter_01(&t0, &t1, [c.f[0][0], c.f[0][2]], [c.f[1][0], c.f[1][2]], x, z, 27));
}

/// `Worker::stages` after `filter_2_01b` for one seed (`gpu`'s search runs the stages before it
/// on the GPU): `b` its windows past 2_01b; the stages' counts into `st` (`STAGES`' order) and
/// what passes every stage into `found`, as `stages` counts and finds them.
pub(crate) fn tail(c: &Config, seed: i64, b: &mut Vec<(i32, i32)>, st: &mut [[u64; 3]; 14], found: &mut Vec<(i64, i32, i32)>) {
    let f = c.forks(seed);
    let mut tabs: [Tab; 18] = std::array::from_fn(|_| Tab::default());
    [tabs[0], tabs[2]] = Tab::many(f[0], [c.oct[0], c.oct[1]]);
    [tabs[1], tabs[3]] = Tab::many(f[1], [c.oct[0], c.oct[1]]);
    for (g, (grid, (lo, hi))) in GRIDS.iter().zip([(2, 6), (6, 7), (7, 8), (8, 9)]).enumerate() {
        if b.is_empty() {
            return;
        }
        for i in lo..hi {
            tabs[2 * i] = Tab::new(f[0], c.oct[i]);
            tabs[2 * i + 1] = Tab::new(f[1], c.oct[i]);
        }
        st[6 + 2 * g][0] += 1;
        st[6 + 2 * g][1] += 1;
        let n = b.len();
        b.retain_mut(|p| match filter_2(&tabs, &c.f, grid, p.0, p.1) {
            Some(q) => {
                *p = q;
                true
            }
            None => false,
        });
        st[7 + 2 * g][0] += n as u64;
        st[7 + 2 * g][1] += b.len() as u64;
    }
    found.extend(b.iter().map(|&(x, z)| (seed, x * 4, z * 4)));
}

/// `gradvecs1` one window at a time (the reference the AVX-512 one is tested against).
#[cfg_attr(all(target_arch = "x86_64", target_feature = "avx512f", target_feature = "avx512bw", target_feature = "avx512dq", target_feature = "avx512vl", target_feature = "avx512vbmi", not(test)), allow(dead_code))]
fn gradvecs1_scalar(t: &Tab, cv: &Conv, out: &mut Vec<(i32, i32)>) {
    let (xc, zc, cxy) = lattice(t);
    let c = &*cv.0;
    let mut gate = [0.0f32; 256];
    for nx in 0..256 {
        let (a, b) = (&c[0][2][cxy[0][nx + 2]..][..256], &c[0][3][cxy[0][nx + 3]..][..256]);
        let (d, e) = (&c[1][2][cxy[1][nx + 2]..][..256], &c[1][3][cxy[1][nx + 3]..][..256]);
        for (k, g) in gate.iter_mut().enumerate() {
            *g = a[k] + b[k] + d[k] + e[k];
        }
        for (nz, &g) in gate.iter().enumerate() {
            if g >= -12.0 {
                let i0: [usize; 6] = std::array::from_fn(|x| cxy[0][nx + x] + nz);
                let i1: [usize; 6] = std::array::from_fn(|x| cxy[1][nx + x] + nz);
                if scores(c, &i0, &i1) > -18.5 {
                    out.push((xc + nx as i32 * CELL, zc + nz as i32 * CELL));
                }
            }
        }
    }
}

/// `filter_gradvecs_2`: octave -9 B's window at each of the 115 x 115 places where A's lattice
/// (256 cells of 512) repeats around (x, z) within the border, `ifb` B's input factor; those
/// whose centre scores at least -13.5 and whole more than -20 into `out`.
fn gradvecs2(t: &Tab, cv: &Conv, ifb: f32, x: i32, z: i32, out: &mut Vec<(i32, i32)>) {
    #[cfg(all(target_arch = "x86_64", target_feature = "avx512f", target_feature = "avx512bw", target_feature = "avx512dq", target_feature = "avx512vl", target_feature = "avx512vbmi"))]
    simd::gradvecs2(t, cv, ifb, x, z, out);
    #[cfg(not(all(target_arch = "x86_64", target_feature = "avx512f", target_feature = "avx512bw", target_feature = "avx512dq", target_feature = "avx512vl", target_feature = "avx512vbmi")))]
    gradvecs2_scalar(t, cv, ifb, x, z, out);
}

/// `gradvecs2` one place at a time (the reference the AVX-512 one is tested against).
#[cfg_attr(all(target_arch = "x86_64", target_feature = "avx512f", target_feature = "avx512bw", target_feature = "avx512dq", target_feature = "avx512vl", target_feature = "avx512vbmi", not(test)), allow(dead_code))]
fn gradvecs2_scalar(t: &Tab, cv: &Conv, ifb: f32, x: i32, z: i32, out: &mut Vec<(i32, i32)>) {
    const W: i32 = 115;
    const HALF: i32 = 57;
    const PERIOD: i32 = 512 * 256;
    let ny = t.o[1] as i32;
    let c = &*cv.0;
    for tx in 0..W {
        let xx = x + (tx - HALF) * PERIOD;
        let nx = ((xx as f32).mul_add(ifb, t.o[0]) - 2.0).floor() as i32;
        let h: [[usize; 6]; 2] = std::array::from_fn(|y| std::array::from_fn(|i| t.perm(t.perm(nx + i as i32) + ny + y as i32) as usize));
        for tz in 0..W {
            let zz = z + (tz - HALF) * PERIOD;
            let nz = (((zz as f32).mul_add(ifb, t.o[2]) - 2.0).floor() as i32 & 255) as usize;
            let gate = c[0][2][h[0][2] + nz] + c[0][3][h[0][3] + nz] + c[1][2][h[1][2] + nz] + c[1][3][h[1][3] + nz];
            if gate >= -13.5 {
                let i0: [usize; 6] = std::array::from_fn(|i| h[0][i] + nz);
                let i1: [usize; 6] = std::array::from_fn(|i| h[1][i] + nz);
                if scores(c, &i0, &i1) > -20.0 {
                    out.push((xx, zz));
                }
            }
        }
    }
}

/// `filter_2_01a` / `filter_2_01b`: 16 x 16 samples 128 apart around (x, z) of one sum's octaves
/// -9 and -8 (`t0`, `t1`, each [input factor, value factor]); at least `min` below -0.55.
fn filter_01(t0: &Tab, t1: &Tab, f0: [f32; 2], f1: [f32; 2], x: i32, z: i32, min: u32) -> bool {
    #[cfg(all(target_arch = "x86_64", target_feature = "avx512f", target_feature = "avx512bw", target_feature = "avx512dq", target_feature = "avx512vl", target_feature = "avx512vbmi"))]
    return simd::passes_01(t0, t1, f0, f1, x, z, min);
    #[cfg(not(all(target_arch = "x86_64", target_feature = "avx512f", target_feature = "avx512bw", target_feature = "avx512dq", target_feature = "avx512vl", target_feature = "avx512vbmi")))]
    return count_01(t0, t1, f0, f1, x, z) >= min;
}

/// How many of `filter_01`'s samples are below -0.55, one at a time (the reference the AVX-512
/// rows are tested against; the search's own without AVX-512).
#[cfg_attr(all(target_arch = "x86_64", target_feature = "avx512f", target_feature = "avx512bw", target_feature = "avx512dq", target_feature = "avx512vl", target_feature = "avx512vbmi", not(test)), allow(dead_code))]
fn count_01(t0: &Tab, t1: &Tab, f0: [f32; 2], f1: [f32; 2], x: i32, z: i32) -> u32 {
    let (iy0, iy1) = (t0.o[1].floor() as i32, t1.o[1].floor() as i32);
    let (ry0, ry1) = (t0.o[1] - iy0 as f32, t1.o[1] - iy1 as f32);
    let mut n = 0;
    for j in 0..16 {
        let zw = (z + j * 128 - 960) as f32;
        let (z0, z1) = (zw.mul_add(f0[0], t0.o[2]), zw.mul_add(f1[0], t1.o[2]));
        let (iz0, iz1) = (z0.floor() as i32, z1.floor() as i32);
        let (rz0, rz1) = (z0 - iz0 as f32, z1 - iz1 as f32);
        // a lattice cell's corners serve the samples that share it (`compute_cell` per change)
        let (mut c0, mut c1) = ((i32::MIN, [0u8; 8]), (i32::MIN, [0u8; 8]));
        for i in 0..16 {
            let xw = (x + i * 128 - 960) as f32;
            let (x0, x1) = (xw.mul_add(f0[0], t0.o[0]), xw.mul_add(f1[0], t1.o[0]));
            let (ix0, ix1) = (x0.floor() as i32, x1.floor() as i32);
            if ix0 != c0.0 {
                c0 = (ix0, t0.cell(ix0, iy0, iz0));
            }
            if ix1 != c1.0 {
                c1 = (ix1, t1.cell(ix1, iy1, iz1));
            }
            let (n0, n1) = (interp(&c0.1, x0 - ix0 as f32, ry0, rz0), interp(&c1.1, x1 - ix1 as f32, ry1, rz1));
            if n1.mul_add(f1[1], n0 * f0[1]) < -0.55 {
                n += 1;
            }
        }
    }
    n
}

/// The seed filter on AVX-512 (`filter_seeds`, 8 seeds a vector; no byte lookups, so no VBMI: the
/// A100 box's Xeon runs it too): the same seeds as the scalar code
/// (`its_vector_seeds_are_its_scalar_ones`, `its_aligned_first_terms_are_its_scalar_ones`).
#[cfg(all(target_arch = "x86_64", target_feature = "avx512f", target_feature = "avx512bw", target_feature = "avx512dq", target_feature = "avx512vl"))]
mod sf {
    use super::{Config, MAX_SCORE};
    use core::arch::x86_64::*;

    /// `Config`'s constants as vectors, for 8 seeds (u64 lanes) at a time.
    pub struct Keys {
        silver: __m512i,
        golden: __m512i,
        m1: __m512i,
        m2: __m512i,
        cont: [__m512i; 2],
        yo: [[__m512i; 2]; 3],
        low24: __m512i,
        /// The first term's pass as an unsigned range of its draw shifted left 8 (the 24 bits on
        /// top): from `lo1`, `span1` wide.
        lo1: __m512i,
        span1: __m512i,
        /// `yo[0]` folded into the step before it (`term_passes`): step(f) ^ yo[0] is
        /// (rol49(f.0) ^ h ^ (h << 21), rol28(h) ^ yk[1]) for h = f.1 ^ f.0 ^ yk[0], where
        /// yk[0] ^ (yk[0] << 21) = yo[0].0 and yk[1] = rol28(yk[0]) ^ yo[0].1 (`Keys::new`).
        yk: [__m512i; 2],
    }

    impl Keys {
        pub fn new(c: &Config) -> Keys {
            unsafe {
                let v = |x: u64| _mm512_set1_epi64(x as i64);
                Keys {
                    silver: v(super::SILVER),
                    golden: v(super::GOLDEN),
                    m1: v(0xBF58_476D_1CE4_E5B9),
                    m2: v(0x94D0_49BB_1331_11EB),
                    cont: [v(c.cont.0), v(c.cont.1)],
                    yo: c.yo.map(|y| [v(y.0), v(y.1)]),
                    low24: v(0xFF_FFFF),
                    lo1: v(((1 << 23) - c.span + 1) << 40),
                    span1: v((2 * c.span - 1) << 40),
                    yk: {
                        let (ya, yb) = c.yo[0];
                        // (I + shl21)^-1 = I + shl21 + shl42 + shl63 (shl21 to the 4th is 0)
                        let k0 = ya ^ (ya << 21) ^ (ya << 42) ^ (ya << 63);
                        [v(k0), v(k0.rotate_left(28) ^ yb)]
                    },
                }
            }
        }

        /// `mix13`.
        #[inline(always)]
        fn mix(&self, z: __m512i) -> __m512i {
            unsafe { self.mix_tail(_mm512_mullo_epi64(_mm512_xor_si512(z, _mm512_srli_epi64::<30>(z)), self.m1)) }
        }

        /// `mix13` after its first product.
        #[inline(always)]
        fn mix_tail(&self, z: __m512i) -> __m512i {
            unsafe {
                let z = _mm512_mullo_epi64(_mm512_xor_si512(z, _mm512_srli_epi64::<27>(z)), self.m2);
                _mm512_xor_si512(z, _mm512_srli_epi64::<31>(z))
            }
        }

        /// `Config::noise` from the state of the world's random (the two `mix13`s).
        #[inline(always)]
        fn noise_of(&self, w: (__m512i, __m512i)) -> (__m512i, __m512i) {
            unsafe {
                let r1 = out(w);
                let r2 = out(step(w));
                (_mm512_xor_si512(r1, self.cont[0]), _mm512_xor_si512(r2, self.cont[1]))
            }
        }

        /// `noise` of the seeds of candidates e = (seed ^ SILVER) + GOLDEN (`dec`): e is the
        /// second `mix13`'s input.
        #[inline(always)]
        fn noise_e(&self, e: __m512i) -> (__m512i, __m512i) {
            unsafe { self.noise_of((self.mix(_mm512_sub_epi64(e, self.golden)), self.mix(e))) }
        }

        /// `Config::noise`: the continentalness random of 8 seeds (`simd::tabs8`'s; without VBMI,
        /// the tests' only).
        #[cfg_attr(not(any(test, target_feature = "avx512vbmi")), allow(dead_code))]
        #[inline(always)]
        pub fn noise(&self, s: __m512i) -> (__m512i, __m512i) {
            unsafe {
                let lo = _mm512_xor_si512(s, self.silver);
                self.noise_of((self.mix(lo), self.mix(_mm512_add_epi64(lo, self.golden))))
            }
        }

        /// `Config::dist`.
        #[inline(always)]
        fn dist(&self, f: (__m512i, __m512i), i: usize) -> __m256 {
            unsafe {
                let r = out((_mm512_xor_si512(f.0, self.yo[i][0]), _mm512_xor_si512(f.1, self.yo[i][1])));
                let v = _mm512_cvtepi64_ps(_mm512_and_si512(_mm512_srli_epi64::<32>(r), self.low24));
                _mm256_andnot_ps(_mm256_set1_ps(-0.0), _mm256_sub_ps(_mm256_mul_ps(v, _mm256_set1_ps(5.960_464_5e-8)), _mm256_set1_ps(0.5)))
            }
        }

        /// `Config::first` of 8 seeds.
        #[cfg(test)]
        #[inline(always)]
        pub fn first(&self, s: __m512i) -> __m256 {
            let (a, _) = fork(self.noise(s));
            unsafe { _mm256_mul_ps(_mm256_set1_ps(0.35), self.dist(step(a), 0)) }
        }

        /// A seed's term from its first draw's y offset (octave -9's in fork `f`, unstepped) below
        /// `MAX_SCORE`: its 24 bits within `Config::span` of 2^23, by integers. The step's xor with
        /// `yo[0]` folds into it (`yk`): one operation fewer.
        #[inline(always)]
        fn term_passes(&self, f: (__m512i, __m512i)) -> __mmask8 {
            unsafe {
                let h = _mm512_ternarylogic_epi64::<0x96>(f.1, f.0, self.yk[0]);
                let a = _mm512_ternarylogic_epi64::<0x96>(_mm512_rol_epi64::<49>(f.0), h, _mm512_slli_epi64::<21>(h));
                let r = out((a, _mm512_xor_si512(_mm512_rol_epi64::<28>(h), self.yk[1])));
                _mm512_cmplt_epu64_mask(_mm512_sub_epi64(_mm512_slli_epi64::<8>(r), self.lo1), self.span1)
            }
        }

        /// `term_passes` as it was before the fold, for the test of the fold.
        #[cfg(test)]
        pub fn term_passes_unfolded(&self, f: (__m512i, __m512i)) -> __mmask8 {
            let f = step(f);
            unsafe {
                let r = out((_mm512_xor_si512(f.0, self.yo[0][0]), _mm512_xor_si512(f.1, self.yo[0][1])));
                _mm512_cmplt_epu64_mask(_mm512_sub_epi64(_mm512_slli_epi64::<8>(r), self.lo1), self.span1)
            }
        }

        /// `term_passes` (folded), for the test of the fold.
        #[cfg(test)]
        pub fn term_passes_pub(&self, f: (__m512i, __m512i)) -> __mmask8 {
            self.term_passes(f)
        }

        /// `Config::first` below `MAX_SCORE`, 8 seeds (the search takes it with the random after
        /// it, `first_and_state`).
        #[cfg(test)]
        #[inline(always)]
        pub fn first_passes(&self, s: __m512i) -> __mmask8 {
            self.term_passes(fork(self.noise(s)).0)
        }

        /// The second term (fork B's octave -9) alone below `MAX_SCORE`, 8 seeds: the score is at
        /// least it (a fused multiply-add of non-negative terms), so a seed it fails fails (the
        /// search takes it from the first's random, `second_from`).
        #[cfg(test)]
        #[inline(always)]
        pub fn second_passes(&self, s: __m512i) -> __mmask8 {
            self.term_passes(fork(fork(self.noise(s)).1).0)
        }

        /// `first_passes` of 8 seeds' noise `n`, and the noise's random after its first draw
        /// (`step(n)`), from which `second_from` goes on.
        #[inline(always)]
        pub fn first_and_state(&self, n: (__m512i, __m512i)) -> (__mmask8, (__m512i, __m512i)) {
            let s1 = step(n);
            (self.term_passes((out(n), out(s1))), s1)
        }

        /// `second_passes` from `first_and_state`'s random: fork A's random after it is its step.
        #[inline(always)]
        pub fn second_from(&self, s1: (__m512i, __m512i)) -> __mmask8 {
            self.term_passes(fork(step(s1)).0)
        }

        /// `Config::score` of 8 seeds.
        #[cfg(test)]
        #[inline(always)]
        pub fn score(&self, s: __m512i) -> __m256 {
            self.score_n(self.noise(s))
        }

        /// `score` of the seeds of candidates `e` (`dec`).
        #[inline(always)]
        pub fn score_e(&self, e: __m512i) -> __m256 {
            self.score_n(self.noise_e(e))
        }

        /// `Config::score` from 8 seeds' noise.
        #[inline(always)]
        fn score_n(&self, n: (__m512i, __m512i)) -> __m256 {
            let (a, n) = fork(n);
            let (b, _) = fork(n);
            let (a, b) = (step(a), step(b));
            unsafe {
                let w = |x: f32| _mm256_set1_ps(x);
                let mut t = _mm256_mul_ps(w(0.35), self.dist(a, 0));
                t = _mm256_fmadd_ps(w(0.35), self.dist(b, 0), t);
                t = _mm256_fmadd_ps(w(0.11), self.dist(a, 1), t);
                t = _mm256_fmadd_ps(w(0.11), self.dist(b, 1), t);
                t = _mm256_fmadd_ps(w(0.04), self.dist(a, 2), t);
                _mm256_fmadd_ps(w(0.04), self.dist(b, 2), t)
            }
        }
    }

    /// Xoroshiro128++'s output, 8 states at a time.
    #[inline(always)]
    pub fn out(s: (__m512i, __m512i)) -> __m512i {
        unsafe { _mm512_add_epi64(_mm512_rol_epi64::<17>(_mm512_add_epi64(s.0, s.1)), s.0) }
    }

    /// Its state step.
    #[inline(always)]
    pub fn step(s: (__m512i, __m512i)) -> (__m512i, __m512i) {
        unsafe {
            let h = _mm512_xor_si512(s.1, s.0);
            (_mm512_xor_si512(_mm512_xor_si512(_mm512_rol_epi64::<49>(s.0), h), _mm512_slli_epi64::<21>(h)), _mm512_rol_epi64::<28>(h))
        }
    }

    /// A fork (two draws) from a random, and the random after them.
    #[inline(always)]
    pub fn fork(s: (__m512i, __m512i)) -> ((__m512i, __m512i), (__m512i, __m512i)) {
        let a1 = out(s);
        let s = step(s);
        let a2 = out(s);
        ((a1, a2), step(s))
    }

    /// The seed of a candidate e = (seed ^ SILVER) + GOLDEN, as `first_aligned` and
    /// `Filter::run` keep them (e is the second `mix13`'s input).
    #[inline(always)]
    pub fn dec(e: i64) -> i64 {
        e.wrapping_sub(super::GOLDEN as i64) ^ super::SILVER as i64
    }

    /// 8 q M1 for q below 32 (`first_aligned`).
    const T8M1: [u64; 32] = {
        let mut t = [0u64; 32];
        let mut q = 0;
        while q < 32 {
            t[q] = (8 * q as u64).wrapping_mul(0xBF58_476D_1CE4_E5B9);
            q += 1;
        }
        t
    };

    /// `first_aligned`'s products for the second `mix13` input's low byte: lane l of step g holds
    /// (((GOLDEN + 8 g + l) mod 256) ^ k) M1 for k the low byte of the runs' shift term, which
    /// changes once in 2^22 runs (`for_shift` rebuilds them then).
    #[repr(C, align(64))]
    pub struct Tt2 {
        t: [[u64; 8]; 32],
        k: u64,
    }

    impl Default for Tt2 {
        fn default() -> Tt2 {
            Tt2 { t: [[0; 8]; 32], k: u64::MAX }
        }
    }

    impl Tt2 {
        #[inline(always)]
        fn for_shift(&mut self, k: u64) {
            if self.k != k {
                for (g, row) in self.t.iter_mut().enumerate() {
                    for (l, x) in row.iter_mut().enumerate() {
                        let lo = super::GOLDEN.wrapping_add(8 * g as u64 + l as u64) & 255;
                        *x = (lo ^ k).wrapping_mul(0xBF58_476D_1CE4_E5B9);
                    }
                }
                self.k = k;
            }
        }
    }

    /// The first terms of the 256 seeds from `s` (a multiple of 256), in the order of the low
    /// byte v of lo = seed ^ SILVER (lane l of step m: v = 8 m + l). Within them `mix13`'s first
    /// shift, lo >> 30, is one constant K, so the first `mix13`'s input lo ^ K is Z + (v ^ K's low
    /// byte) for Z = (lo less its low byte) ^ (K less its own), and its product by M1 is
    /// R + 8 (m ^ k) M1 for R = (Z + (l ^ K % 8)) M1 (a vector a run) and k = K's low byte / 8: one
    /// addition of a `T8M1` entry. The second's input, e = lo + GOLDEN, runs over 256 consecutive
    /// values, and its first shift is one constant K2 too unless they cross a multiple of 2^30
    /// (then `None`): e ^ K2 is (E ^ K2's high part) + (e's low byte ^ K2's), E = e less its low
    /// byte (z0 = lh + GOLDEN's, or that plus 256 for the lanes past the carry out of the low
    /// byte), so its product by M1 is one of two constants a run plus an entry of `Tt2` (for K2's
    /// low byte): one addition, not an xor and a product. The candidates e of the seeds that pass
    /// (`dec`) into `cand`, with the randoms the second term starts from (`first_and_state`) in
    /// `ca` and `cb`; their count.
    pub fn first_aligned(k: &Keys, tt: &mut Tt2, s: i64, cand: &mut [i64; 256 + 8], ca: &mut [i64; 256 + 8], cb: &mut [i64; 256 + 8]) -> Option<usize> {
        const M1: u64 = 0xBF58_476D_1CE4_E5B9;
        let lh = (s as u64 ^ super::SILVER) & !255;
        let kk = lh >> 30;
        let z0 = lh.wrapping_add(super::GOLDEN);
        if z0 >> 30 != z0.wrapping_add(255) >> 30 {
            return None;
        }
        let k2 = z0 >> 30;
        tt.for_shift(k2 & 255);
        let tt = &*tt;
        let zh = z0 & !255;
        let (a0, a1) = ((zh ^ (k2 & !255)).wrapping_mul(M1), (zh.wrapping_add(256) ^ (k2 & !255)).wrapping_mul(M1));
        // the lanes 8 g + l at or past gc carry into E (e's low byte past 255)
        let gc = (256 - (super::GOLDEN & 255)) as usize;
        let mut nc = 0;
        unsafe {
            let v = |x: u64| _mm512_set1_epi64(x as i64);
            let lanes = _mm512_setr_epi64(0, 1, 2, 3, 4, 5, 6, 7);
            let r = _mm512_mullo_epi64(_mm512_add_epi64(v(lh ^ (kk & !255)), _mm512_xor_si512(lanes, v(kk & 7))), k.m1);
            let kq = (kk as usize & 255) >> 3;
            let mut e = _mm512_add_epi64(v(z0), lanes);
            let (b0, b1) = (v(a0), v(a1));
            let mut step = |g: usize, base: __m512i| {
                let y = _mm512_add_epi64(r, _mm512_set1_epi64(T8M1[(g ^ kq) & 31] as i64));
                let y2 = _mm512_add_epi64(base, _mm512_load_si512(tt.t[g].as_ptr() as *const _));
                let (m, s1) = k.first_and_state(k.noise_of((k.mix_tail(y), k.mix_tail(y2))));
                _mm512_storeu_si512(cand[nc..].as_mut_ptr() as *mut _, _mm512_maskz_compress_epi64(m, e));
                _mm512_storeu_si512(ca[nc..].as_mut_ptr() as *mut _, _mm512_maskz_compress_epi64(m, s1.0));
                _mm512_storeu_si512(cb[nc..].as_mut_ptr() as *mut _, _mm512_maskz_compress_epi64(m, s1.1));
                nc += m.count_ones() as usize;
                e = _mm512_add_epi64(e, v(8));
            };
            for g in 0..gc / 8 {
                step(g, b0);
            }
            for g in gc / 8..32 {
                let carry: __mmask8 = if 8 * g >= gc { 0xFF } else { 0xFFu8 << (gc - 8 * g) };
                step(g, _mm512_mask_blend_epi64(carry, b0, b1));
            }
        }
        Some(nc)
    }

    /// The lanes of group j (8 entries from j) below a count n.
    #[inline(always)]
    fn live(n: usize, j: usize) -> __mmask8 {
        if n - j >= 8 { 0xFF } else { (1u8 << (n - j)) - 1 }
    }

    /// `filter_seeds`'s work space for one thread: the keys and the passes' candidates (the
    /// first's, as e = (seed ^ SILVER) + GOLDEN (`dec`), with the randoms the second starts from;
    /// the second's), kept from call to call: a pass reads entries past its count only in lanes
    /// its masks drop.
    pub struct Filter {
        k: Keys,
        tt2: Tt2,
        cand: [i64; 256 + 8],
        ca: [i64; 256 + 8],
        cb: [i64; 256 + 8],
        cand2: [i64; 256 + 8],
    }

    impl Filter {
        pub fn new(c: &Config) -> Box<Filter> {
            Box::new(Filter { k: Keys::new(c), tt2: Tt2::default(), cand: [0; 264], ca: [0; 264], cb: [0; 264], cand2: [0; 264] })
        }

        /// `filter_seeds_scalar` 8 seeds at a time: the first terms (`first_aligned` for 256 seeds
        /// from a multiple of 256), the seeds left packed (`vpcompressq`, as their second
        /// `mix13` inputs e, `dec`) with their randoms after fork A's first draw, the second terms
        /// alone from those (a necessary condition), the seeds left packed again, their whole
        /// scores; the same seeds, in the same order unless `first_aligned` took them.
        pub fn run(&mut self, s: i64, n: usize, kept: &mut Vec<i64>) {
            let Filter { k, tt2, cand, ca, cb, cand2 } = self;
            let aligned = if n == 256 && s & 255 == 0 { first_aligned(k, tt2, s, cand, ca, cb) } else { None };
            let nc = aligned.unwrap_or_else(|| {
                let mut nc = 0;
                unsafe {
                    let lanes = _mm512_setr_epi64(0, 1, 2, 3, 4, 5, 6, 7);
                    for j in (0..n).step_by(8) {
                        let seeds = _mm512_add_epi64(_mm512_set1_epi64(s.wrapping_add(j as i64)), lanes);
                        let lo = _mm512_xor_si512(seeds, k.silver);
                        let e = _mm512_add_epi64(lo, k.golden);
                        let (m, s1) = k.first_and_state(k.noise_of((k.mix(lo), k.mix(e))));
                        let m = m & live(n, j);
                        _mm512_storeu_si512(cand[nc..].as_mut_ptr() as *mut _, _mm512_maskz_compress_epi64(m, e));
                        _mm512_storeu_si512(ca[nc..].as_mut_ptr() as *mut _, _mm512_maskz_compress_epi64(m, s1.0));
                        _mm512_storeu_si512(cb[nc..].as_mut_ptr() as *mut _, _mm512_maskz_compress_epi64(m, s1.1));
                        nc += m.count_ones() as usize;
                    }
                }
                nc
            });
            let mut nc2 = 0;
            for j in (0..nc.div_ceil(8) * 8).step_by(8) {
                unsafe {
                    let e = _mm512_loadu_si512(cand[j..].as_ptr() as *const _);
                    let s1 = (_mm512_loadu_si512(ca[j..].as_ptr() as *const _), _mm512_loadu_si512(cb[j..].as_ptr() as *const _));
                    let m = live(nc, j) & k.second_from(s1);
                    _mm512_storeu_si512(cand2[nc2..].as_mut_ptr() as *mut _, _mm512_maskz_compress_epi64(m, e));
                    nc2 += m.count_ones() as usize;
                }
            }
            for j in (0..nc2.div_ceil(8) * 8).step_by(8) {
                let mut m = live(nc2, j) & unsafe { _mm256_cmp_ps_mask::<_CMP_LT_OQ>(k.score_e(_mm512_loadu_si512(cand2[j..].as_ptr() as *const _)), _mm256_set1_ps(MAX_SCORE)) };
                while m != 0 {
                    kept.push(dec(cand2[j + m.trailing_zeros() as usize]));
                    m &= m - 1;
                }
            }
        }
    }
}

/// The rest on AVX-512 with VBMI (for the byte lookups): the seeds' tables, `Conv::set`, both
/// window scorings and `count_01`, the same tables, windows and counts as the scalar code, lane by
/// lane (`its_vector_tables_are_its_scalar_ones`, `its_vectors_are_its_scalars`, the window tests).
#[cfg(all(target_arch = "x86_64", target_feature = "avx512f", target_feature = "avx512bw", target_feature = "avx512dq", target_feature = "avx512vl", target_feature = "avx512vbmi"))]
mod simd {
    pub use super::sf::Keys;
    use super::sf::{fork, out, step};
    use super::{scores, Config, Conv, Kernel, Tab, CELL};
    use crate::{smooth, GRAD};
    use core::arch::x86_64::*;

    /// `tabs8`'s result: per seed its forks (A, B) and its octave -9 and -8 A tables.
    pub type Tabs8 = ([[(u64, u64); 2]; 8], [[Tab; 2]; 8]);

    /// Eight seeds' forks (`Config::forks`) and octave -9 and -8 A tables
    /// (`Tab::many(forks[0], [oct[0], oct[1]])`) at once: the 16 shuffles' draws 8 at a time in
    /// vectors, each lane its own random (`Rng::long` as `out` then `step`, `Rng::int`'s product of
    /// the low 32 bits by `vpmuludq`), the swaps one by one. `Rng::int` draws again only where the
    /// product's low 32 bits are below the bound (about 1 seed in 60,000 reaches that test): such a
    /// seed's lane is dropped and its tables built by `Tab::many`, so every table is that of
    /// `Tab::many`.
    pub fn tabs8(c: &Config, k: &Keys, seeds: &[i64; 8]) -> Tabs8 {
        unsafe {
            let s = _mm512_loadu_si512(seeds.as_ptr() as *const _);
            let (a, n) = fork(k.noise(s));
            let (b, _) = fork(n);
            let mut fk = [[0u64; 8]; 4];
            for (f, v) in fk.iter_mut().zip([a.0, a.1, b.0, b.1]) {
                _mm512_storeu_si512(f.as_mut_ptr() as *mut _, v);
            }
            let forks: [[(u64, u64); 2]; 8] = std::array::from_fn(|l| [(fk[0][l], fk[1][l]), (fk[2][l], fk[3][l])]);
            let v = |x: u64| _mm512_set1_epi64(x as i64);
            let mut rs: [(__m512i, __m512i); 2] = std::array::from_fn(|o| (_mm512_xor_si512(a.0, v(c.oct[o].0)), _mm512_xor_si512(a.1, v(c.oct[o].1))));
            // the offsets: 3 floats each, (long >> 40) 2^-24 then 256 as `Rng::float` and `many`
            let mut o = [[[0f32; 8]; 3]; 2];
            for (r, oo) in rs.iter_mut().zip(o.iter_mut()) {
                for d in oo.iter_mut() {
                    let l = out(*r);
                    *r = step(*r);
                    let f = _mm256_mul_ps(_mm512_cvtepi64_ps(_mm512_srli_epi64::<40>(l)), _mm256_set1_ps(5.960_464_5e-8));
                    _mm256_storeu_ps(d.as_mut_ptr(), _mm256_mul_ps(f, _mm256_set1_ps(256.0)));
                }
            }
            // tables 0..8 the seeds' octave -9, 8..16 their octave -8
            let mut p = [[0u8; 256]; 16];
            for t in p.iter_mut() {
                *t = std::array::from_fn(|i| i as u8);
            }
            let (lo32, mut bad) = (v(0xFFFF_FFFF), 0u8);
            let mut js = [0u64; 16];
            for i in 0..256usize {
                let bound = v((256 - i) as u64);
                for (r, j) in rs.iter_mut().zip(js.as_chunks_mut::<8>().0) {
                    let m = _mm512_mul_epu32(out(*r), bound);
                    *r = step(*r);
                    bad |= _mm512_cmplt_epu64_mask(_mm512_and_si512(m, lo32), bound);
                    _mm512_storeu_si512(j.as_mut_ptr() as *mut _, _mm512_srli_epi64::<32>(m));
                }
                for (t, &j) in p.iter_mut().zip(&js) {
                    // i + j < 256 (j < 256 - i): the mask only tells the compiler
                    t.swap(i, (i + j as usize) & 255);
                }
            }
            let mut tabs: [[Tab; 2]; 8] = std::array::from_fn(|l| [Tab { p: p[l], o: [o[0][0][l], o[0][1][l], o[0][2][l]] }, Tab { p: p[8 + l], o: [o[1][0][l], o[1][1][l], o[1][2][l]] }]);
            while bad != 0 {
                let l = bad.trailing_zeros() as usize;
                bad &= bad - 1;
                tabs[l] = Tab::many(forks[l][0], [c.oct[0], c.oct[1]]);
            }
            (forks, tabs)
        }
    }

    /// The centre's column sums in ninths, as bytes (`conv`): prefilters that keep every window
    /// whose float centre passes. The kernels' entries are all at most 0 (`kernels_are_penalties`),
    /// so each column sum is too, down to -12.01; each byte is within 0.5 of nine times its float
    /// (the product's rounding adds 4e-6), and the float centre's own rounding is under 1e-5. So
    /// where the float centre is at least -12 (`gradvecs1`) the bytes' sum is at least -110.01, and
    /// where it is at least -13.5 (`gradvecs2`) at least -123.51: -111 and -124 keep them all, and
    /// the saturating adds stop at -128 only for sums below both.
    const NINTHS: f32 = 9.0;
    const KEEP1: i8 = -111;
    const KEEP2: i8 = -124;

    /// All 12 column sums of a window in sixths, as bytes (`conv`): a prefilter that keeps every
    /// window whose float sum passes. Each sum is within [-12.01, 0], so its byte within [-73, 0]
    /// and within 0.5 + 5e-6 of six times the float; the float sum of the 12 is within 1e-4 of
    /// their exact sum. So where it is more than -18.5 (`gradvecs1`) the bytes' sum is more than
    /// 6 (-18.5 - 1e-4) - 12 (0.5 + 5e-6) > -117.001, at least -117, and the saturating adds stop
    /// at -128 only below it.
    const SIXTHS: f32 = 6.0;
    const KEEP_ALL: i8 = -117;

    /// p-like: a 256-byte table `t` (its four 64-byte quarters) at 64 byte indices (`vpermi2b`,
    /// bit 7 of an index choosing the upper half).
    #[inline(always)]
    fn look64(t: &[__m512i; 4], i: __m512i) -> __m512i {
        unsafe { _mm512_mask_blend_epi8(_mm512_movepi8_mask(i), _mm512_permutex2var_epi8(t[0], i, t[1]), _mm512_permutex2var_epi8(t[2], i, t[3])) }
    }

    /// `gradvecs2_scalar` 64 places (z) at a time on the centre's bytes (`KEEP2`), then one at a
    /// time in floats where the bytes pass, in its order.
    pub fn gradvecs2(t: &Tab, cv: &Conv, ifb: f32, x: i32, z: i32, out: &mut Vec<(i32, i32)>) {
        const W: i32 = 115;
        const HALF: i32 = 57;
        const PERIOD: i32 = 512 * 256;
        let ny = t.o[1] as i32;
        let (c, q) = (&*cv.0, &*cv.1);
        // the centre columns' bytes as 256-entry tables (the arrays hold the offsets twice)
        let qt: [[__m512i; 4]; 4] = std::array::from_fn(|k| std::array::from_fn(|j| unsafe { _mm512_loadu_si512(q[k / 2][k % 2][64 * j..].as_ptr() as *const _) }));
        // each place's lattice row, the same in every column of places
        let mut nzb = [0u8; 128];
        for (tz, b) in nzb[..W as usize].iter_mut().enumerate() {
            let zz = z + (tz as i32 - HALF) * PERIOD;
            *b = (((zz as f32).mul_add(ifb, t.o[2]) - 2.0).floor() as i32 & 255) as u8;
        }
        let nzv: [__m512i; 2] = std::array::from_fn(|j| unsafe { _mm512_loadu_si512(nzb[64 * j..].as_ptr() as *const _) });
        for tx in 0..W {
            let xx = x + (tx - HALF) * PERIOD;
            let nx = ((xx as f32).mul_add(ifb, t.o[0]) - 2.0).floor() as i32;
            let h: [[usize; 6]; 2] = std::array::from_fn(|y| std::array::from_fn(|i| t.perm(t.perm(nx + i as i32) + ny + y as i32) as usize));
            let hk = [h[0][2], h[0][3], h[1][2], h[1][3]];
            for (j, &nz) in nzv.iter().enumerate() {
                let mut m = unsafe {
                    let ld = |k: usize| look64(&qt[k], _mm512_add_epi8(nz, _mm512_set1_epi8(hk[k] as u8 as i8)));
                    let s = _mm512_adds_epi8(_mm512_adds_epi8(_mm512_adds_epi8(ld(0), ld(1)), ld(2)), ld(3));
                    _mm512_cmpgt_epi8_mask(s, _mm512_set1_epi8(KEEP2 - 1))
                };
                if j == 1 {
                    // the second 64 hold the last 51 places
                    m &= (1u64 << (W as usize - 64)) - 1;
                }
                while m != 0 {
                    let tz = 64 * j + m.trailing_zeros() as usize;
                    m &= m - 1;
                    let nz = nzb[tz] as usize;
                    let gate = c[0][2][h[0][2] + nz] + c[0][3][h[0][3] + nz] + c[1][2][h[1][2] + nz] + c[1][3][h[1][3] + nz];
                    if gate >= -13.5 {
                        let i0: [usize; 6] = std::array::from_fn(|i| h[0][i] + nz);
                        let i1: [usize; 6] = std::array::from_fn(|i| h[1][i] + nz);
                        if scores(c, &i0, &i1) > -20.0 {
                            out.push((xx, z + (tz as i32 - HALF) * PERIOD));
                        }
                    }
                }
            }
        }
    }

    /// `Conv::set` 16 offsets at a time: a corner's kernel row is a 16-entry table read by its
    /// gradient hash (`vpermps` reads the low 4 bits), summed over the six z corners in
    /// `set_scalar`'s order; the centre's columns (x 2 and 3) also into `q` (`NINTHS`), every
    /// column into `q6` (`SIXTHS`).
    pub fn conv(c: &mut [[[f32; 512]; 6]; 2], q: &mut [[[i8; 512]; 2]; 2], q6: &mut [[[i8; 512]; 6]; 2], t: &Tab, k: &Kernel) {
        // p twice, so p[w + d] needs no wrap
        let mut pp = [0u8; 512];
        pp[..256].copy_from_slice(&t.p);
        pp[256..].copy_from_slice(&t.p);
        for w0 in (0..256).step_by(16) {
            unsafe {
                let h: [__m512i; 6] = std::array::from_fn(|d| _mm512_cvtepu8_epi32(_mm_loadu_si128(pp[w0 + d..].as_ptr() as *const _)));
                for (y, (ky, cy)) in k.iter().zip(c.iter_mut()).enumerate() {
                    for (x, (kx, cx)) in ky.iter().zip(cy.iter_mut()).enumerate() {
                        let mut s = _mm512_setzero_ps();
                        for (kz, &h) in kx.iter().zip(&h) {
                            s = _mm512_add_ps(s, _mm512_permutexvar_ps(h, _mm512_loadu_ps(kz.as_ptr())));
                        }
                        _mm512_storeu_ps(cx[w0..].as_mut_ptr(), s);
                        _mm512_storeu_ps(cx[w0 + 256..].as_mut_ptr(), s);
                        let bytes = |scale: f32| _mm512_cvtsepi32_epi8(_mm512_cvtps_epi32(_mm512_mul_ps(s, _mm512_set1_ps(scale))));
                        if x == 2 || x == 3 {
                            let b = bytes(NINTHS);
                            _mm_storeu_si128(q[y][x - 2][w0..].as_mut_ptr() as *mut _, b);
                            _mm_storeu_si128(q[y][x - 2][w0 + 256..].as_mut_ptr() as *mut _, b);
                        }
                        let b = bytes(SIXTHS);
                        _mm_storeu_si128(q6[y][x][w0..].as_mut_ptr() as *mut _, b);
                        _mm_storeu_si128(q6[y][x][w0 + 256..].as_mut_ptr() as *mut _, b);
                    }
                }
            }
        }
    }

    /// `gradvecs1_scalar` in three passes: the centre's bytes 64 windows at a time (`KEEP1`), the
    /// groups where any passes listed without a branch; there the whole window's bytes
    /// (`KEEP_ALL`); then floats one window at a time where both pass, in its order.
    /// `lattice` (the scalar one is the reference): p[p[x] + ny] and p[p[x] + ny + 1] for 64
    /// lattice columns x at a time, by `vpermi2b` over p's four 64-byte quarters (byte indices wrap
    /// at 256 as the scalar `& 255` does; p[x] for x below 256 is p itself), widened to the table.
    #[inline(always)]
    pub fn lattice(t: &Tab) -> (i32, i32, [[usize; 262]; 2]) {
        use std::mem::MaybeUninit;
        let (xc, zc) = (((2.5f32 - t.o[0]) * super::CELL as f32) as i32, ((2.5f32 - t.o[2]) * super::CELL as f32) as i32);
        let ny = t.o[1] as i32;
        let mut cxy = [[MaybeUninit::<usize>::uninit(); 262]; 2];
        unsafe {
            let pt: [__m512i; 4] = std::array::from_fn(|k| _mm512_loadu_si512(t.p[64 * k..].as_ptr() as *const _));
            let look = |i: __m512i| _mm512_mask_blend_epi8(_mm512_movepi8_mask(i), _mm512_permutex2var_epi8(pt[0], i, pt[1]), _mm512_permutex2var_epi8(pt[2], i, pt[3]));
            for (y, row) in cxy.iter_mut().enumerate() {
                let dy = _mm512_set1_epi8((ny + y as i32) as i8);
                for (q, &px) in pt.iter().enumerate() {
                    let mut b = [0u8; 64];
                    _mm512_storeu_si512(b.as_mut_ptr() as *mut _, look(_mm512_add_epi8(px, dy)));
                    for j in 0..8 {
                        _mm512_storeu_si512(row[64 * q + 8 * j..].as_mut_ptr() as *mut _, _mm512_cvtepu8_epi64(_mm_loadl_epi64(b[8 * j..].as_ptr() as *const _)));
                    }
                }
                // columns 256.. wrap to 0..
                for x in 256..262 {
                    row[x] = row[x - 256];
                }
            }
            // SAFETY: every entry was written above
            (xc, zc, std::mem::transmute::<[[MaybeUninit<usize>; 262]; 2], [[usize; 262]; 2]>(cxy))
        }
    }

    pub fn gradvecs1(t: &Tab, cv: &Conv, out: &mut Vec<(i32, i32)>) {
        use std::mem::MaybeUninit;
        let (xc, zc, cxy) = lattice(t);
        let (c, q, q6) = (&*cv.0, &*cv.1, &*cv.2);
        let qp = [q[0][0].as_ptr(), q[0][1].as_ptr(), q[1][0].as_ptr(), q[1][1].as_ptr()];
        // the listed groups, written before read (not zeroed: 10 KB a seed)
        let (mut at, mut masks, mut n) = ([MaybeUninit::<u16>::uninit(); 1024], [MaybeUninit::<u64>::uninit(); 1024], 0);
        for nx in 0..256 {
            // the centre's four columns' offsets (below 256: each run of 256 z ends within its 512)
            let off = [cxy[0][nx + 2], cxy[0][nx + 3], cxy[1][nx + 2], cxy[1][nx + 3]];
            for g in 0..4 {
                let m = unsafe {
                    let ld = |k: usize| _mm512_loadu_si512(qp[k].add(off[k] + 64 * g) as *const _);
                    let s = _mm512_adds_epi8(_mm512_adds_epi8(_mm512_adds_epi8(ld(0), ld(1)), ld(2)), ld(3));
                    _mm512_cmpgt_epi8_mask(s, _mm512_set1_epi8(KEEP1 - 1))
                };
                // SAFETY: n is at most 4 nx + g, below 1024
                unsafe {
                    at.get_unchecked_mut(n).write((4 * nx + g) as u16);
                    masks.get_unchecked_mut(n).write(m);
                }
                n += (m != 0) as usize;
            }
        }
        for (a, m) in at[..n].iter().zip(&masks[..n]) {
            // SAFETY: entries below n were written above
            let (a, m) = unsafe { (a.assume_init(), m.assume_init()) };
            let (nx, z0) = (a as usize / 4 % 256, a as usize % 4 * 64);
            // the saturating sum of non-positive bytes is max(sum, -128) in any order: a tree
            let mut m = m & unsafe {
                // the 12 columns from one base (column (y, x) 512 (6 y + x) bytes on), so their
                // offsets fold into the loads' displacements rather than 12 pointers to keep
                let zb = (q6.as_ptr() as *const i8).add(z0);
                let ld = |y: usize, x: usize| _mm512_loadu_si512(zb.add((6 * y + x) * 512 + cxy[y][nx + x]) as *const _);
                let col = |x: usize| _mm512_adds_epi8(ld(0, x), ld(1, x));
                let s = _mm512_adds_epi8(_mm512_adds_epi8(_mm512_adds_epi8(col(0), col(1)), _mm512_adds_epi8(col(2), col(3))), _mm512_adds_epi8(col(4), col(5)));
                _mm512_cmpgt_epi8_mask(s, _mm512_set1_epi8(KEEP_ALL - 1))
            };
            while m != 0 {
                let nz = z0 + m.trailing_zeros() as usize;
                m &= m - 1;
                // both tests, then one branch (offsets below 512: the masks only tell the compiler)
                let i0: [usize; 6] = std::array::from_fn(|x| (cxy[0][nx + x] + nz) & 511);
                let i1: [usize; 6] = std::array::from_fn(|x| (cxy[1][nx + x] + nz) & 511);
                let gate = c[0][2][i0[2]] + c[0][3][i0[3]] + c[1][2][i1[2]] + c[1][3][i1[3]];
                if (gate >= -12.0) & (scores(c, &i0, &i1) > -18.5) {
                    out.push((xc + nx as i32 * CELL, zc + nz as i32 * CELL));
                }
            }
        }
    }

    const fn column(k: usize) -> [f32; 16] {
        let mut a = [0.0; 16];
        let mut i = 0;
        while i < 16 {
            a[i] = GRAD[i][k];
            i += 1;
        }
        a
    }

    /// `GRAD`'s x, y and z components.
    const G: [[f32; 16]; 3] = [column(0), column(1), column(2)];

    /// One octave across a row's 16 x samples: what depends on x alone (the lattice fractions,
    /// their smoothstep, the corners' hash prefixes p[p[X] + Y]), and the corner hashes of the
    /// lattice row last read (consecutive sample rows share it; a row's dz = 1 corners are the
    /// next row's dz = 0 ones).
    pub struct Oct {
        fx: __m512,
        gx: __m512,
        sx: __m512,
        /// the permutation's four 64-byte quarters
        pt: [__m512i; 4],
        /// p[p[X] + iy], p[p[X] + iy + 1], p[p[X + 1] + iy], p[p[X + 1] + iy + 1] (bytes)
        pre: [__m128i; 4],
        ry: f32,
        sy: f32,
        iz: i32,
        /// corners 000 100 010 110 001 101 011 111 of lattice row `iz`
        c: [__m512i; 8],
        g: [__m512; 3],
    }

    impl Oct {
        /// p at 16 byte indices: `vpermi2b` over its four 64-byte quarters (`pt`), bit 7 of an
        /// index choosing the upper half.
        #[inline(always)]
        fn look(pt: &[__m512i; 4], i: __m128i) -> __m128i {
            unsafe {
                let z = _mm512_castsi128_si512(i);
                let (lo, hi) = (_mm512_permutex2var_epi8(pt[0], z, pt[1]), _mm512_permutex2var_epi8(pt[2], z, pt[3]));
                _mm512_castsi512_si128(_mm512_mask_blend_epi8(_mm512_movepi8_mask(z), lo, hi))
            }
        }

        /// `xw` the samples' x (noise coordinates), `f` [input factor, value factor]; `FUSED`: the
        /// lattice coordinate as one fused multiply-add (`filter_01`'s), else a product then a sum
        /// (`Tab::sample`'s).
        #[inline(always)]
        pub fn new<const FUSED: bool>(t: &Tab, f: [f32; 2], xw: __m512) -> Oct {
            let iy = t.o[1].floor() as i32;
            let ry = t.o[1] - iy as f32;
            unsafe {
                let pt: [__m512i; 4] = std::array::from_fn(|k| _mm512_loadu_si512(t.p[64 * k..].as_ptr() as *const _));
                let xv = if FUSED { _mm512_fmadd_ps(xw, _mm512_set1_ps(f[0]), _mm512_set1_ps(t.o[0])) } else { _mm512_add_ps(_mm512_mul_ps(xw, _mm512_set1_ps(f[0])), _mm512_set1_ps(t.o[0])) };
                let xf = _mm512_roundscale_ps::<{ _MM_FROUND_TO_NEG_INF | _MM_FROUND_NO_EXC }>(xv);
                let (ix, fx) = (_mm512_cvttps_epi32(xf), _mm512_sub_ps(xv, xf));
                // the hashes in bytes (indices wrap at 256 as bytes do)
                let add = |a: __m128i, b: i32| _mm_add_epi8(a, _mm_set1_epi8(b as i8));
                let ix = _mm512_cvtepi32_epi8(ix);
                let (p0, p1) = (Oct::look(&pt, ix), Oct::look(&pt, add(ix, 1)));
                let pre = [Oct::look(&pt, add(p0, iy)), Oct::look(&pt, add(p0, iy + 1)), Oct::look(&pt, add(p1, iy)), Oct::look(&pt, add(p1, iy + 1))];
                // `smooth`: x x x (x (6 x - 15) + 10), unfused as there
                let x3 = _mm512_mul_ps(_mm512_mul_ps(fx, fx), fx);
                let sx = _mm512_mul_ps(x3, _mm512_add_ps(_mm512_mul_ps(fx, _mm512_sub_ps(_mm512_mul_ps(fx, _mm512_set1_ps(6.0)), _mm512_set1_ps(15.0))), _mm512_set1_ps(10.0)));
                let gx = _mm512_sub_ps(fx, _mm512_set1_ps(1.0));
                Oct { fx, gx, sx, pt, pre, ry, sy: smooth(ry), iz: i32::MIN, c: [_mm512_setzero_si512(); 8], g: G.map(|k| _mm512_loadu_ps(k.as_ptr())) }
            }
        }

        /// The noise at the row `zw` (noise coordinates; rows in increasing z); `FUSED` as `new`.
        #[inline(always)]
        pub fn row<const FUSED: bool>(&mut self, t: &Tab, f: [f32; 2], zw: f32) -> __m512 {
            let zc = if FUSED { zw.mul_add(f[0], t.o[2]) } else { zw * f[0] + t.o[2] };
            let iz = zc.floor() as i32;
            let rz = zc - iz as f32;
            let (ry, gy, gz) = (self.ry, self.ry - 1.0, rz - 1.0);
            unsafe {
                if iz != self.iz {
                    let (pt, [p00, p01, p10, p11]) = (&self.pt, self.pre);
                    let at = |p: __m128i, z: i32| _mm512_cvtepu8_epi32(Oct::look(pt, _mm_add_epi8(p, _mm_set1_epi8(z as i8))));
                    let low = if iz == self.iz + 1 { [self.c[4], self.c[5], self.c[6], self.c[7]] } else { [p00, p10, p01, p11].map(|p| at(p, iz)) };
                    let up = [p00, p10, p01, p11].map(|p| at(p, iz + 1));
                    self.c = [low[0], low[1], low[2], low[3], up[0], up[1], up[2], up[3]];
                    self.iz = iz;
                }
                let (c, g) = (&self.c, &self.g);
                // `grad`: x g_x + (y g_y + z g_z), fused as there. The y and z part of a row comes
                // from 4 tables by gradient hash (a corner's dy + 2 dz), each entry computed as
                // `grad` computes it, read by `vpermps`
                let zg = [_mm512_mul_ps(_mm512_set1_ps(rz), g[2]), _mm512_mul_ps(_mm512_set1_ps(gz), g[2])];
                let (y0, y1) = (_mm512_set1_ps(ry), _mm512_set1_ps(gy));
                let yz = [_mm512_fmadd_ps(y0, g[1], zg[0]), _mm512_fmadd_ps(y1, g[1], zg[0]), _mm512_fmadd_ps(y0, g[1], zg[1]), _mm512_fmadd_ps(y1, g[1], zg[1])];
                let dot = |h: __m512i, x: __m512, k: usize| _mm512_fmadd_ps(x, _mm512_permutexvar_ps(h, g[0]), _mm512_permutexvar_ps(h, yz[k]));
                let (fx, gx) = (self.fx, self.gx);
                let n = [dot(c[0], fx, 0), dot(c[1], gx, 0), dot(c[2], fx, 1), dot(c[3], gx, 1), dot(c[4], fx, 2), dot(c[5], gx, 2), dot(c[6], fx, 3), dot(c[7], gx, 3)];
                let (sx, sy, sz) = (self.sx, _mm512_set1_ps(self.sy), _mm512_set1_ps(smooth(rz)));
                let lerp = |t: __m512, a: __m512, b: __m512| _mm512_fmadd_ps(t, _mm512_sub_ps(b, a), a);
                lerp(sz, lerp(sy, lerp(sx, n[0], n[1]), lerp(sx, n[2], n[3])), lerp(sy, lerp(sx, n[4], n[5]), lerp(sx, n[6], n[7])))
            }
        }
    }

    /// One octave's noise at a row's 16 samples (x `xw`, z `zw`).
    #[cfg(test)]
    pub fn row(t: &Tab, f: [f32; 2], xw: __m512, zw: f32) -> __m512 {
        Oct::new::<true>(t, f, xw).row::<true>(t, f, zw)
    }

    /// The 16 x positions of a row at x (`count_01`'s x + 128 i - 960), as floats.
    pub fn xs(x: i32) -> __m512 {
        unsafe { _mm512_cvtepi32_ps(_mm512_add_epi32(_mm512_set1_epi32(x - 960), _mm512_mullo_epi32(_mm512_setr_epi32(0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15), _mm512_set1_epi32(128)))) }
    }

    pub fn count_01(t0: &Tab, t1: &Tab, f0: [f32; 2], f1: [f32; 2], x: i32, z: i32) -> u32 {
        let xw = xs(x);
        let (mut a, mut b) = (Oct::new::<true>(t0, f0, xw), Oct::new::<true>(t1, f1, xw));
        let mut n = 0;
        for j in 0..16 {
            let zw = (z + j * 128 - 960) as f32;
            let (u, v) = (a.row::<true>(t0, f0, zw), b.row::<true>(t1, f1, zw));
            unsafe {
                let v = _mm512_fmadd_ps(v, _mm512_set1_ps(f1[1]), _mm512_mul_ps(u, _mm512_set1_ps(f0[1])));
                n += _mm512_cmp_ps_mask::<_CMP_LT_OQ>(v, _mm512_set1_ps(-0.55)).count_ones();
            }
        }
        n
    }

    /// One octave of `filter_01`'s samples by lattice columns. With y fixed, `interp`'s sum over
    /// a cell's corners groups by column: a sample's noise is
    /// (1 - s_x) (f_x P_X + Q_X) + s_x ((f_x - 1) P_X+1 + Q_X+1) for its cell's columns X, X + 1,
    /// where a row's P_X = sum over z, y of w_z w_y g_x and Q_X = sum of w_z w_y (g_y d_y + g_z d_z)
    /// over the column's four corners. Per row the 16 columns' P and Q cost 6 operations, then the
    /// 16 samples 4 lookups and 4 more, against 16 lookups and 28 for `Oct::row`. It rounds
    /// otherwise than `interp`; `count_01_most` bounds the difference.
    pub struct Cols {
        fx: __m512,
        gx: __m512,
        sx: __m512,
        /// each lane's column and the next (lanes of the column vectors)
        lo: __m512i,
        hi: __m512i,
        pt: [__m512i; 4],
        /// p[p[X] + iy] and p[p[X] + iy + 1] of the columns X = ix0 + l (bytes 0-15 and 16-31)
        pre: __m512i,
        sy: __m512,
        g: [__m512; 3],
        /// GRAD's y components times ry and times ry - 1 (exact: they are 0 or +-1)
        gyr: [__m512; 2],
        iz: i32,
        /// the columns at lattice rows iz and iz + 1: their sums over y of g_x, g_z and g_y d_y
        at: [[__m512; 3]; 2],
    }

    impl Cols {
        /// `xw` the row's x (noise coordinates), `f` [input factor, value factor]; `None` if the
        /// 16 samples span more than 15 columns (128 apart, octaves -9 and -8 span 3.75 and 7.5).
        #[inline(always)]
        pub fn new(t: &Tab, f: [f32; 2], xw: __m512) -> Option<Cols> {
            let iy = t.o[1].floor() as i32;
            let ry = t.o[1] - iy as f32;
            unsafe {
                let pt: [__m512i; 4] = std::array::from_fn(|k| _mm512_loadu_si512(t.p[64 * k..].as_ptr() as *const _));
                // as `Oct::new::<true>`
                let xv = _mm512_fmadd_ps(xw, _mm512_set1_ps(f[0]), _mm512_set1_ps(t.o[0]));
                let xf = _mm512_roundscale_ps::<{ _MM_FROUND_TO_NEG_INF | _MM_FROUND_NO_EXC }>(xv);
                let (ix, fx) = (_mm512_cvttps_epi32(xf), _mm512_sub_ps(xv, xf));
                let ix0 = _mm512_cvtsi512_si32(ix);
                let lo = _mm512_sub_epi32(ix, _mm512_set1_epi32(ix0));
                if _mm512_reduce_max_epi32(lo) > 14 {
                    return None;
                }
                let hi = _mm512_add_epi32(lo, _mm512_set1_epi32(1));
                let x3 = _mm512_mul_ps(_mm512_mul_ps(fx, fx), fx);
                let sx = _mm512_mul_ps(x3, _mm512_add_ps(_mm512_mul_ps(fx, _mm512_sub_ps(_mm512_mul_ps(fx, _mm512_set1_ps(6.0)), _mm512_set1_ps(15.0))), _mm512_set1_ps(10.0)));
                let gx = _mm512_sub_ps(fx, _mm512_set1_ps(1.0));
                let cols = _mm_add_epi8(_mm_set1_epi8(ix0 as i8), _mm_setr_epi8(0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15));
                let px = Oct::look(&pt, cols);
                let pre = _mm512_inserti32x4::<1>(_mm512_castsi128_si512(Oct::look(&pt, _mm_add_epi8(px, _mm_set1_epi8(iy as i8)))), Oct::look(&pt, _mm_add_epi8(px, _mm_set1_epi8((iy + 1) as i8))));
                let g = G.map(|k| _mm512_loadu_ps(k.as_ptr()));
                let gyr = [_mm512_mul_ps(g[1], _mm512_set1_ps(ry)), _mm512_mul_ps(g[1], _mm512_set1_ps(ry - 1.0))];
                Some(Cols { fx, gx, sx, lo, hi, pt, pre, sy: _mm512_set1_ps(smooth(ry)), g, gyr, iz: i32::MIN, at: [[_mm512_setzero_ps(); 3]; 2] })
            }
        }

        /// The columns at lattice row `z`: their corners' sums over y (weights 1 - s_y, s_y) of
        /// g_x, g_z and g_y d_y.
        #[inline(always)]
        fn level(&self, z: i32) -> [__m512; 3] {
            unsafe {
                // both y layers' hashes in one lookup: bytes 0-15 and 16-31
                let hb = look64(&self.pt, _mm512_add_epi8(self.pre, _mm512_set1_epi8(z as i8)));
                let (h0, h1) = (_mm512_cvtepu8_epi32(_mm512_castsi512_si128(hb)), _mm512_cvtepu8_epi32(_mm512_extracti32x4_epi32::<1>(hb)));
                let lerp = |a: __m512, b: __m512| _mm512_fmadd_ps(self.sy, _mm512_sub_ps(b, a), a);
                let by = |t0: __m512, t1: __m512| lerp(_mm512_permutexvar_ps(h0, t0), _mm512_permutexvar_ps(h1, t1));
                [by(self.g[0], self.g[0]), by(self.g[2], self.g[2]), by(self.gyr[0], self.gyr[1])]
            }
        }

        /// The noise at the row `zw` (rows in increasing z; the lattice coordinate fused as
        /// `filter_01`'s).
        #[cfg(test)]
        #[inline(always)]
        pub fn row(&mut self, t: &Tab, f: [f32; 2], zw: f32) -> __m512 {
            let zc = zw.mul_add(f[0], t.o[2]);
            let iz = zc.floor() as i32;
            let rz = zc - iz as f32;
            self.row_at(iz, rz, smooth(rz), rz - 1.0)
        }

        /// `row` from the row's lattice z, its fraction, smoothstep and fraction - 1.
        #[inline(always)]
        fn row_at(&mut self, iz: i32, rz: f32, sz: f32, gz: f32) -> __m512 {
            if iz != self.iz {
                self.at = if iz == self.iz.wrapping_add(1) { [self.at[1], self.level(iz + 1)] } else { [self.level(iz), self.level(iz + 1)] };
                self.iz = iz;
            }
            unsafe {
                let sz = _mm512_set1_ps(sz);
                let [[x0, z0, y0], [x1, z1, y1]] = self.at;
                let p = _mm512_fmadd_ps(sz, _mm512_sub_ps(x1, x0), x0);
                let q0 = _mm512_fmadd_ps(z0, _mm512_set1_ps(rz), y0);
                let q1 = _mm512_fmadd_ps(z1, _mm512_set1_ps(gz), y1);
                let q = _mm512_fmadd_ps(sz, _mm512_sub_ps(q1, q0), q0);
                let l0 = _mm512_fmadd_ps(self.fx, _mm512_permutexvar_ps(self.lo, p), _mm512_permutexvar_ps(self.lo, q));
                let l1 = _mm512_fmadd_ps(self.gx, _mm512_permutexvar_ps(self.hi, p), _mm512_permutexvar_ps(self.hi, q));
                _mm512_fmadd_ps(self.sx, _mm512_sub_ps(l1, l0), l0)
            }
        }
    }

    /// The 16 rows' z data of one octave, as `Cols::row` computes it for one (the same floats),
    /// 16 at a time: lattice z, fraction, smoothstep, fraction - 1.
    pub struct Zs {
        pub iz: [i32; 16],
        pub rz: [f32; 16],
        pub sz: [f32; 16],
        pub gz: [f32; 16],
    }

    impl Zs {
        #[inline(always)]
        pub fn new(t: &Tab, f: [f32; 2], zw: __m512) -> Zs {
            let mut z = Zs { iz: [0; 16], rz: [0.0; 16], sz: [0.0; 16], gz: [0.0; 16] };
            unsafe {
                let zc = _mm512_fmadd_ps(zw, _mm512_set1_ps(f[0]), _mm512_set1_ps(t.o[2]));
                let zf = _mm512_roundscale_ps::<{ _MM_FROUND_TO_NEG_INF | _MM_FROUND_NO_EXC }>(zc);
                let rz = _mm512_sub_ps(zc, zf);
                // `smooth`, unfused as there
                let r3 = _mm512_mul_ps(_mm512_mul_ps(rz, rz), rz);
                let sz = _mm512_mul_ps(r3, _mm512_add_ps(_mm512_mul_ps(rz, _mm512_sub_ps(_mm512_mul_ps(rz, _mm512_set1_ps(6.0)), _mm512_set1_ps(15.0))), _mm512_set1_ps(10.0)));
                _mm512_storeu_si512(z.iz.as_mut_ptr() as *mut _, _mm512_cvttps_epi32(zf));
                _mm512_storeu_ps(z.rz.as_mut_ptr(), rz);
                _mm512_storeu_ps(z.sz.as_mut_ptr(), sz);
                _mm512_storeu_ps(z.gz.as_mut_ptr(), _mm512_sub_ps(rz, _mm512_set1_ps(1.0)));
            }
            z
        }
    }

    /// At or past `MAYBE` (-0.55 + 2^-16: 256 units of 2^-24 above the float -0.55, exact), a
    /// sample's `Cols` value says `count_01`'s is not below -0.55.
    const MAYBE: f32 = -0.55 + 1.0 / 65536.0;

    /// An upper bound on `count_01` from `Cols`: its samples below `MAYBE`, stopping before the
    /// last row when even 16 more would stay under `min` (then the count so far plus 16); 256 if
    /// `Cols` declines. Why it bounds: both evaluate one real number, the corners' weighted sum N*
    /// (its inputs, the fractions, d - 1 and the smoothsteps, are the same floats in both), so they
    /// differ only in rounding, u = 2^-24 a step. Every corner term is at most 2 (two unit
    /// components of at most 1 each) and every weighted sum a convex combination, so values stay
    /// within 2. `interp`: a gradient dot is 2 roundings, within 4u; each of its 3 lerp levels
    /// fma(t, b - a, a) keeps the larger input error and adds at most 4u (b - a, at most 4) and
    /// 2u (its result): within 22u. `Cols`: a column's sums over y are within u (g_x, g_z) and 3u
    /// (g_y d_y); P within 6u, the two z ends of Q within 6u and Q within 12u; each side
    /// f_x P + Q within 6u + 12u + 2u, the lerp in x adds 6u: within 26u. So the octaves differ
    /// by at most 48u, and the weighted sum (factors 0.752 and 0.376, sums within 2.26) by at most
    /// 1.128 (22u + 26u) + 2 (1.5u + 2.3u) < 62u, under the 256u to `MAYBE`.
    pub fn count_01_most(t0: &Tab, t1: &Tab, f0: [f32; 2], f1: [f32; 2], x: i32, z: i32, min: u32) -> u32 {
        let xw = xs(x);
        let (Some(mut a), Some(mut b)) = (Cols::new(t0, f0, xw), Cols::new(t1, f1, xw)) else {
            return 256;
        };
        // the rows' z (`count_01`'s z + 128 j - 960, as `xs` puts x)
        let zw = xs(z);
        let (za, zb) = (Zs::new(t0, f0, zw), Zs::new(t1, f1, zw));
        let mut hi = 0;
        for j in 0..16 {
            if j == 15 && hi + 16 < min {
                return hi + 16;
            }
            let (u, v) = (a.row_at(za.iz[j], za.rz[j], za.sz[j], za.gz[j]), b.row_at(zb.iz[j], zb.rz[j], zb.sz[j], zb.gz[j]));
            unsafe {
                let v = _mm512_fmadd_ps(v, _mm512_set1_ps(f1[1]), _mm512_mul_ps(u, _mm512_set1_ps(f0[1])));
                hi += _mm512_cmp_ps_mask::<_CMP_LT_OQ>(v, _mm512_set1_ps(MAYBE)).count_ones();
            }
        }
        hi
    }

    /// `count_01(..) >= min`: false where `count_01_most` is under `min` (99.6% of
    /// `filter_2_01a`'s windows), else as `count_01` says.
    pub fn passes_01(t0: &Tab, t1: &Tab, f0: [f32; 2], f1: [f32; 2], x: i32, z: i32, min: u32) -> bool {
        count_01_most(t0, t1, f0, f1, x, z, min) >= min && count_01(t0, t1, f0, f1, x, z) >= min
    }

    /// `count_2_scalar` 16 samples (x) at a time: per layer an `Oct` along each 16, the layers
    /// summed in order as fused multiply-adds.
    pub fn count_2(tabs: &[Tab; 18], f: &[[f32; 3]; 9], g: &super::Grid, x: i32, z: i32) -> (u32, i32, i32) {
        let off = -(g.step * (g.side - 1) / 2);
        let (mut n, mut dx, mut dz) = (0u32, 0i32, 0i32);
        for i0 in (0..g.side).step_by(16) {
            unsafe {
                let lane = _mm512_setr_epi32(0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15);
                // the samples' offsets from x, and their x
                let ox = _mm512_add_epi32(_mm512_set1_epi32(i0 * g.step + off), _mm512_mullo_epi32(lane, _mm512_set1_epi32(g.step)));
                let xw = _mm512_cvtepi32_ps(_mm512_add_epi32(_mm512_set1_epi32(x), ox));
                let mut oct: [Oct; 18] = std::array::from_fn(|l| if l < g.layers { Oct::new::<false>(&tabs[l], [f[l / 2][l % 2], f[l / 2][2]], xw) } else { Oct::new::<false>(&tabs[0], [0.0, 0.0], xw) });
                for j in 0..g.side {
                    let zs = z + j * g.step + off;
                    let mut v = _mm512_setzero_ps();
                    for (l, o) in oct[..g.layers].iter_mut().enumerate() {
                        let fl = [f[l / 2][l % 2], f[l / 2][2]];
                        v = _mm512_fmadd_ps(o.row::<false>(&tabs[l], fl, zs as f32), _mm512_set1_ps(fl[1]), v);
                    }
                    let m = _mm512_cmp_ps_mask::<_CMP_LT_OQ>(v, _mm512_set1_ps(-1.05));
                    n += m.count_ones();
                    if g.center {
                        dx += _mm512_mask_reduce_add_epi32(m, ox);
                        dz += m.count_ones() as i32 * (zs - z);
                    }
                }
            }
        }
        (n, dx, dz)
    }
}

/// One of `filter_2a`..`filter_2d` (`KernelFilter2::Template`).
pub struct Grid {
    /// Layers sampled: 0A 0B 1A 1B ...
    pub layers: usize,
    /// Samples a side, and how far apart.
    pub side: i32,
    pub step: i32,
    /// How many must be below -1.05.
    pub min: u32,
    /// Whether what passes moves to the mean offset of those samples.
    pub center: bool,
}

pub const GRIDS: [Grid; 4] = [
    Grid { layers: 12, side: 16, step: 128, min: 24, center: true },
    Grid { layers: 14, side: 32, step: 64, min: 110, center: true },
    Grid { layers: 16, side: 64, step: 40, min: 340, center: false },
    Grid { layers: 18, side: 128, step: 20, min: 1540, center: false },
];

/// `g`'s samples around (x, z): where it passes, its place (moved for `g.center`; the mean by
/// integer division, as COMMISSION's).
fn filter_2(tabs: &[Tab; 18], f: &[[f32; 3]; 9], g: &Grid, x: i32, z: i32) -> Option<(i32, i32)> {
    #[cfg(all(target_arch = "x86_64", target_feature = "avx512f", target_feature = "avx512bw", target_feature = "avx512dq", target_feature = "avx512vl", target_feature = "avx512vbmi"))]
    let (n, dx, dz) = simd::count_2(tabs, f, g, x, z);
    #[cfg(not(all(target_arch = "x86_64", target_feature = "avx512f", target_feature = "avx512bw", target_feature = "avx512dq", target_feature = "avx512vl", target_feature = "avx512vbmi")))]
    let (n, dx, dz) = count_2_scalar(tabs, f, g, x, z);
    (n >= g.min).then(|| if g.center { (x + dx / n as i32, z + dz / n as i32) } else { (x, z) })
}

/// `g`'s samples around (x, z) below -1.05: how many, and the sums of their offsets from (x, z)
/// (`g.center` only), one at a time.
#[cfg_attr(all(target_arch = "x86_64", target_feature = "avx512f", target_feature = "avx512bw", target_feature = "avx512dq", target_feature = "avx512vl", target_feature = "avx512vbmi", not(test)), allow(dead_code))]
fn count_2_scalar(tabs: &[Tab; 18], f: &[[f32; 3]; 9], g: &Grid, x: i32, z: i32) -> (u32, i32, i32) {
    let off = -(g.step * (g.side - 1) / 2);
    let (mut n, mut dx, mut dz) = (0u32, 0i32, 0i32);
    for j in 0..g.side {
        let zs = z + j * g.step + off;
        for i in 0..g.side {
            let xs = x + i * g.step + off;
            let mut v = 0.0f32;
            for (l, t) in tabs[..g.layers].iter().enumerate() {
                let o = &f[l / 2];
                let inp = o[l % 2];
                v = t.sample(xs as f32 * inp, 0.0, zs as f32 * inp).mul_add(o[2], v);
            }
            if v < -1.05 {
                n += 1;
                if g.center {
                    dx += xs - x;
                    dz += zs - z;
                }
            }
        }
    }
    (n, dx, dz)
}

/// COMMISSION's stages, as its table names them (`init_seeds` here also holds the B tables,
/// built only for seeds past `filter_2_01a`).
pub const STAGES: [&str; 14] = [
    "filter_seeds",
    "init_seeds",
    "filter_gradvecs_1",
    "filter_2_01a",
    "filter_gradvecs_2",
    "filter_2_01b",
    "init_seeds_late_1",
    "filter_2a",
    "init_seeds_late_2",
    "filter_2b",
    "init_seeds_late_3",
    "filter_2c",
    "init_seeds_late_4",
    "filter_2d",
];

/// One thread's tables, buffers and counts.
struct Worker<'a> {
    c: &'a Config,
    /// Layer 2 i + s: octave i, sum s.
    tabs: Box<[Tab; 18]>,
    conv: Conv,
    /// Per stage: inputs, outputs, nanoseconds.
    st: [[u64; 3]; 14],
    found: Vec<(i64, i32, i32)>,
    a: Vec<(i32, i32)>,
    b: Vec<(i32, i32)>,
    t: Instant,
}

impl Worker<'_> {
    /// The time since the last lap, to stage `s`.
    fn lap(&mut self, s: usize) {
        let now = Instant::now();
        self.st[s][2] += (now - self.t).as_nanos() as u64;
        self.t = now;
    }

    fn count(&mut self, s: usize, inputs: usize, outputs: usize) {
        self.st[s][0] += inputs as u64;
        self.st[s][1] += outputs as u64;
    }

    /// A seed past `filter_seeds`, through the other stages.
    fn seed(&mut self, seed: i64) {
        self.t = Instant::now();
        let c = self.c;
        let f = c.forks(seed);
        // octave -8's table too: nearly every seed past the filter has windows to sample
        [self.tabs[0], self.tabs[2]] = Tab::many(f[0], [c.oct[0], c.oct[1]]);
        self.count(1, 1, 1);
        self.lap(1);
        let (mut a, mut b) = (std::mem::take(&mut self.a), std::mem::take(&mut self.b));
        self.stages(seed, f, &mut a, &mut b);
        (self.a, self.b) = (a, b);
    }

    /// Eight seeds (`seed`), in order, their forks and A tables built at once (`simd::tabs8`).
    #[cfg(all(target_arch = "x86_64", target_feature = "avx512f", target_feature = "avx512bw", target_feature = "avx512dq", target_feature = "avx512vl", target_feature = "avx512vbmi"))]
    fn seeds8(&mut self, k: &simd::Keys, s: &[i64; 8]) {
        self.t = Instant::now();
        let (forks, tabs) = simd::tabs8(self.c, k, s);
        self.count(1, 8, 8);
        self.lap(1);
        let (mut a, mut b) = (std::mem::take(&mut self.a), std::mem::take(&mut self.b));
        for ((&seed, f), t) in s.iter().zip(forks).zip(tabs) {
            [self.tabs[0], self.tabs[2]] = t;
            self.stages(seed, f, &mut a, &mut b);
        }
        (self.a, self.b) = (a, b);
    }

    /// A seed's stages after `init_seeds`: its forks `f`, its A tables (octaves -9, -8) in
    /// `tabs[0]` and `tabs[2]`.
    fn stages(&mut self, seed: i64, f: [(u64, u64); 2], a: &mut Vec<(i32, i32)>, b: &mut Vec<(i32, i32)>) {
        let c = self.c;
        self.conv.set(&self.tabs[0], &kernels::A);
        a.clear();
        gradvecs1(&self.tabs[0], &self.conv, a);
        self.count(2, 256 * 256, a.len());
        self.lap(2);
        if a.is_empty() {
            return;
        }
        let n = a.len();
        let (t0, t1) = (&self.tabs[0], &self.tabs[2]);
        a.retain(|&(x, z)| filter_01(t0, t1, [c.f[0][0], c.f[0][2]], [c.f[1][0], c.f[1][2]], x, z, 27));
        self.count(3, n, a.len());
        self.lap(3);
        if a.is_empty() {
            return;
        }
        [self.tabs[1], self.tabs[3]] = Tab::many(f[1], [c.oct[0], c.oct[1]]);
        self.lap(1);
        self.conv.set(&self.tabs[1], &kernels::B);
        b.clear();
        for &(x, z) in a.iter() {
            gradvecs2(&self.tabs[1], &self.conv, c.f[0][1], x, z, b);
        }
        self.count(4, a.len() * 115 * 115, b.len());
        self.lap(4);
        if b.is_empty() {
            return;
        }
        let n = b.len();
        let (t0, t1) = (&self.tabs[1], &self.tabs[3]);
        b.retain(|&(x, z)| filter_01(t0, t1, [c.f[0][1], c.f[0][2]], [c.f[1][1], c.f[1][2]], x, z, 20));
        self.count(5, n, b.len());
        self.lap(5);
        // each of filter_2a..d after the octaves it adds (init_seeds_late_1..4)
        for (g, (grid, (lo, hi))) in GRIDS.iter().zip([(2, 6), (6, 7), (7, 8), (8, 9)]).enumerate() {
            if b.is_empty() {
                return;
            }
            for i in lo..hi {
                self.tabs[2 * i] = Tab::new(f[0], c.oct[i]);
                self.tabs[2 * i + 1] = Tab::new(f[1], c.oct[i]);
            }
            self.count(6 + 2 * g, 1, 1);
            self.lap(6 + 2 * g);
            let n = b.len();
            let tabs = &self.tabs;
            b.retain_mut(|p| match filter_2(tabs, &c.f, grid, p.0, p.1) {
                Some(q) => {
                    *p = q;
                    true
                }
                None => false,
            });
            self.count(7 + 2 * g, n, b.len());
            self.lap(7 + 2 * g);
        }
        self.found.extend(b.iter().map(|&(x, z)| (seed, x * 4, z * 4)));
    }
}

/// What `search` saw.
pub struct Report {
    /// Per stage (`STAGES`): inputs, outputs, thread nanoseconds.
    pub stats: [[u64; 3]; 14],
    /// What passed every stage: seed and block x, z.
    pub found: Vec<(i64, i32, i32)>,
    pub seeds: u64,
    pub threads: usize,
    pub secs: f64,
}

/// One thread's counts and finds.
struct Part {
    st: [[u64; 3]; 14],
    found: Vec<(i64, i32, i32)>,
}

/// `filter_seeds` for one thread: AVX-512's work space (`sf::Filter`), or none.
pub(crate) struct SeedFilter {
    #[cfg(all(target_arch = "x86_64", target_feature = "avx512f", target_feature = "avx512bw", target_feature = "avx512dq", target_feature = "avx512vl"))]
    f: Box<sf::Filter>,
}

impl SeedFilter {
    pub(crate) fn new(c: &Config) -> SeedFilter {
        #[cfg(all(target_arch = "x86_64", target_feature = "avx512f", target_feature = "avx512bw", target_feature = "avx512dq", target_feature = "avx512vl"))]
        return SeedFilter { f: sf::Filter::new(c) };
        #[cfg(not(all(target_arch = "x86_64", target_feature = "avx512f", target_feature = "avx512bw", target_feature = "avx512dq", target_feature = "avx512vl")))]
        {
            let _ = c;
            SeedFilter {}
        }
    }

    /// `filter_seeds` over seeds s..s + n (n at most 256), those that pass into `kept` in order.
    pub(crate) fn run(&mut self, c: &Config, s: i64, n: usize, kept: &mut Vec<i64>) {
        #[cfg(all(target_arch = "x86_64", target_feature = "avx512f", target_feature = "avx512bw", target_feature = "avx512dq", target_feature = "avx512vl"))]
        {
            let _ = c;
            self.f.run(s, n, kept);
        }
        #[cfg(not(all(target_arch = "x86_64", target_feature = "avx512f", target_feature = "avx512bw", target_feature = "avx512dq", target_feature = "avx512vl")))]
        filter_seeds_scalar(c, s, n, kept);
    }
}

/// `filter_seeds` over seeds s..s + n (n at most 256), those that pass into `kept` in order (a
/// `SeedFilter` of its own: for checks; a search keeps one a thread).
pub(crate) fn filter_seeds(c: &Config, s: i64, n: usize, kept: &mut Vec<i64>) {
    SeedFilter::new(c).run(c, s, n, kept);
}

/// `filter_seeds` without AVX-512 (and the reference it is tested against): the first terms (no
/// branch, so the compiler vectorizes them), then the whole score of the ~22% left.
#[cfg_attr(all(target_arch = "x86_64", target_feature = "avx512f", target_feature = "avx512bw", target_feature = "avx512dq", target_feature = "avx512vl", not(test)), allow(dead_code))]
fn filter_seeds_scalar(c: &Config, s: i64, n: usize, kept: &mut Vec<i64>) {
    let (mut pass, mut cand, mut sc) = ([false; 256], [0i64; 256], [0.0f32; 256]);
    for (j, p) in pass[..n].iter_mut().enumerate() {
        *p = c.first(s.wrapping_add(j as i64)) < MAX_SCORE;
    }
    let mut k = 0;
    for (j, &p) in pass[..n].iter().enumerate() {
        cand[k] = s.wrapping_add(j as i64);
        k += p as usize;
    }
    for (v, &x) in sc[..k].iter_mut().zip(&cand[..k]) {
        *v = c.score(x);
    }
    for (&v, &x) in sc[..k].iter().zip(&cand[..k]) {
        if v < MAX_SCORE {
            kept.push(x);
        }
    }
}

/// COMMISSION over seeds base..base + n on `threads` threads (blocks of 2^20 seeds).
pub fn search(base: i64, n: u64, threads: usize) -> Report {
    const BLOCK: u64 = 1 << 20;
    let c = Config::default();
    let next = AtomicU64::new(0);
    let t0 = Instant::now();
    let parts: Vec<Part> = std::thread::scope(|s| {
        let hs: Vec<_> = (0..threads)
            .map(|_| {
                s.spawn(|| {
                    let mut w = Worker { c: &c, tabs: Box::new([Tab::default(); 18]), conv: Conv::default(), st: [[0; 3]; 14], found: Vec::new(), a: Vec::new(), b: Vec::new(), t: Instant::now() };
                    let mut kept = Vec::new();
                    let mut sf = SeedFilter::new(&c);
                    #[cfg(all(target_arch = "x86_64", target_feature = "avx512f", target_feature = "avx512bw", target_feature = "avx512dq", target_feature = "avx512vl", target_feature = "avx512vbmi"))]
                    let keys = simd::Keys::new(&c);
                    loop {
                        let lo = next.fetch_add(1, Ordering::Relaxed) * BLOCK;
                        if lo >= n {
                            break;
                        }
                        let hi = (lo + BLOCK).min(n);
                        let t = Instant::now();
                        kept.clear();
                        // in runs of 256 seeds from multiples of 256 (`simd::first_aligned`)
                        let mut s0 = lo;
                        while s0 < hi {
                            let seed = base.wrapping_add(s0 as i64);
                            let len = (256 - (seed as u64 & 255)).min(hi - s0);
                            sf.run(&c, seed, len as usize, &mut kept);
                            s0 += len;
                        }
                        w.st[0][0] += hi - lo;
                        w.st[0][1] += kept.len() as u64;
                        w.st[0][2] += t.elapsed().as_nanos() as u64;
                        // eight at a time (`Worker::seeds8`), in order; the rest one by one
                        #[cfg(all(target_arch = "x86_64", target_feature = "avx512f", target_feature = "avx512bw", target_feature = "avx512dq", target_feature = "avx512vl", target_feature = "avx512vbmi"))]
                        let rest = {
                            let (groups, rest) = kept.as_chunks::<8>();
                            for s in groups {
                                w.seeds8(&keys, s);
                            }
                            rest
                        };
                        #[cfg(not(all(target_arch = "x86_64", target_feature = "avx512f", target_feature = "avx512bw", target_feature = "avx512dq", target_feature = "avx512vl", target_feature = "avx512vbmi")))]
                        let rest = &kept[..];
                        for &seed in rest {
                            w.seed(seed);
                        }
                    }
                    Part { st: w.st, found: w.found }
                })
            })
            .collect();
        hs.into_iter().map(|h| h.join().unwrap()).collect()
    });
    let mut r = Report { stats: [[0; 3]; 14], found: Vec::new(), seeds: n, threads, secs: t0.elapsed().as_secs_f64() };
    for p in parts {
        for (a, b) in r.stats.iter_mut().zip(p.st) {
            for (x, y) in a.iter_mut().zip(b) {
                *x += y;
            }
        }
        r.found.extend(p.found);
    }
    r.found.sort();
    r
}

fn si(v: f64) -> String {
    for (s, u) in [(1e12, 'T'), (1e9, 'G'), (1e6, 'M'), (1e3, 'k')] {
        if v >= s {
            return format!("{:7.3} {u}", v / s);
        }
    }
    format!("{v:7.3}  ")
}

impl Report {
    /// COMMISSION's table: per stage its time on the whole machine (its thread time over the
    /// threads), its share, inputs -> outputs, their ratio, inputs a second; then the totals.
    pub fn table(&self) -> String {
        let busy: u64 = self.stats.iter().map(|s| s[2]).sum();
        let mut t = String::new();
        for (name, s) in STAGES.iter().zip(&self.stats) {
            let secs = s[2] as f64 * 1e-9 / self.threads as f64;
            t += &format!(
                "{name:<20} - {:>10.3} ms | {:>7.3} % | {:>16} -> {:>12} | 1 in {:>11.3} | {}ips | {}ops\n",
                secs * 1e3,
                100.0 * s[2] as f64 / busy as f64,
                s[0],
                s[1],
                s[0] as f64 / s[1] as f64,
                si(s[0] as f64 / secs),
                si(s[1] as f64 / secs)
            );
        }
        let busy = busy as f64 * 1e-9 / self.threads as f64;
        t += &format!(
            "{:<20} - {:>10.3} ms | {:>7.3} % | {:>16} -> {:>12} |                  | {}ips | {}ops\n",
            "total",
            self.secs * 1e3,
            100.0 * busy / self.secs,
            self.seeds,
            self.found.len(),
            si(self.seeds as f64 / self.secs),
            si(self.found.len() as f64 / self.secs)
        );
        t
    }
}

#[cfg(test)]
mod tests {
    /// Whether `Tab::many(forks(seed)[0], [oct[0], oct[1]])`'s shuffles reach `Rng::int`'s
    /// rejection test (a product's low 32 bits below the bound).
    #[cfg(all(target_arch = "x86_64", target_feature = "avx512f", target_feature = "avx512bw", target_feature = "avx512dq", target_feature = "avx512vl", target_feature = "avx512vbmi"))]
    fn reaches_int_test(c: &Config, seed: i64) -> bool {
        let f = c.forks(seed)[0];
        [c.oct[0], c.oct[1]].iter().any(|name| {
            let mut r = Rng((f.0 ^ name.0, f.1 ^ name.1));
            for _ in 0..3 {
                r.long();
            }
            (0..256u64).any(|i| {
                let b = 256 - i;
                ((r.long() as u32 as u64) * b) & 0xFFFF_FFFF < b
            })
        })
    }

    /// `simd::tabs8` gives `Config::forks`'s forks and `Tab::many`'s tables: 8,000 seeds' (groups
    /// of 8 from 4 bases), and groups holding the first seeds from 135,200,000,001 whose shuffles
    /// reach `Rng::int`'s rejection test (their lanes are rebuilt by `Tab::many`).
    #[cfg(all(target_arch = "x86_64", target_feature = "avx512f", target_feature = "avx512bw", target_feature = "avx512dq", target_feature = "avx512vl", target_feature = "avx512vbmi"))]
    #[test]
    fn its_vector_tables_are_its_scalar_ones() {
        let c = Config::default();
        let k = simd::Keys::new(&c);
        let check = |s: [i64; 8]| {
            let (forks, tabs) = simd::tabs8(&c, &k, &s);
            for l in 0..8 {
                let f = c.forks(s[l]);
                assert_eq!(forks[l], f, "seed {}", s[l]);
                let t = Tab::many(f[0], [c.oct[0], c.oct[1]]);
                for o in 0..2 {
                    assert!(tabs[l][o].p == t[o].p && tabs[l][o].o.map(f32::to_bits) == t[o].o.map(f32::to_bits), "seed {}, octave {}", s[l], o as i32 - 9);
                }
            }
        };
        for b in [1i64, 135200000001, -9149722601043664674, i64::MAX - 8000] {
            for g in 0..250i64 {
                check(std::array::from_fn(|l| b.wrapping_add(8 * g + l as i64)));
            }
        }
        let hits: Vec<i64> = (135200000001i64..135200000001 + 2_000_000).filter(|&s| reaches_int_test(&c, s)).take(4).collect();
        assert!(hits.len() == 4, "{hits:?}");
        for &h in &hits {
            check(std::array::from_fn(|l| if l == 3 { h } else { h + 1000 + l as i64 }));
        }
    }

    /// `simd::lattice` is the scalar `lattice`, for 2,000 seeds' octave -9 A tables.
    #[cfg(all(target_arch = "x86_64", target_feature = "avx512f", target_feature = "avx512bw", target_feature = "avx512dq", target_feature = "avx512vl", target_feature = "avx512vbmi"))]
    #[test]
    fn its_vector_lattice_is_its_scalar_one() {
        let c = Config::default();
        for s in 0..2000i64 {
            let t = Tab::new(c.forks(135200000001 + 7919 * s)[0], c.oct[0]);
            assert!(simd::lattice(&t) == lattice(&t), "seed {}", 135200000001 + 7919 * s);
        }
    }
    use super::*;
    use crate::World;

    /// The name hashes COMMISSION hard-codes (from cubiomes).
    #[test]
    fn hashes_are_commissions() {
        let c = Config::default();
        assert_eq!(c.cont, (0x83886c9d0ae3a662, 0xafa638a61b42e8ad));
        assert_eq!(c.oct[0], (0x082fe255f8be6631, 0x4e96119e22dedc81));
        assert_eq!(c.oct[8], (0xdffa22b534c5f608, 0xb9b67517d3665ca9));
    }

    /// Its tables are the game's: the same permutations, the offsets to float precision.
    #[test]
    fn tables_are_the_games() {
        let c = Config::default();
        let mut w = World::default();
        for seed in [1i64, 49281598598, 2842694665392, -9149722601043664674] {
            w.seed(seed);
            let f = c.forks(seed);
            for i in 0..9 {
                for (s, &fork) in f.iter().enumerate() {
                    let (t, g) = (Tab::new(fork, c.oct[i]), &w.cont.layers[2 * i + s]);
                    assert!(t.p == g.p, "seed {seed} octave {i} sum {s}");
                    for (a, b) in t.o.iter().zip(g.o) {
                        assert!((*a as f64 - b).abs() < 1e-4, "seed {seed} octave {i} sum {s}: {a} vs {b}");
                    }
                }
            }
        }
    }

    /// The score's draws are the tables' y offsets.
    #[test]
    fn the_score_reads_the_y_offsets() {
        let c = Config::default();
        for seed in 1..2000i64 {
            let f = c.forks(seed);
            let d = |s: usize, i: usize| {
                let y = Tab::new(f[s], c.oct[i]).o[1];
                (y - y.floor() - 0.5).abs()
            };
            let want = 0.35 * (d(0, 0) + d(1, 0)) + 0.11 * (d(0, 1) + d(1, 1)) + 0.04 * (d(0, 2) + d(1, 2));
            // the score reads each fraction to 24 bits, the float offset keeps 16 of them: up to
            // 2^-16 apart, times the weights' sum (1)
            assert!((c.score(seed) - want).abs() < 2e-5, "seed {seed}: {} vs {want}", c.score(seed));
        }
    }

    /// The first seeds from `b` that pass `filter_seeds`.
    #[cfg(all(target_arch = "x86_64", target_feature = "avx512f", target_feature = "avx512bw", target_feature = "avx512dq", target_feature = "avx512vl", target_feature = "avx512vbmi"))]
    fn passing_seeds(b: i64, n: usize) -> Vec<i64> {
        let c = Config::default();
        let mut kept = Vec::new();
        let mut s = b;
        while kept.len() < n {
            filter_seeds(&c, s, 256, &mut kept);
            s += 256;
        }
        kept.truncate(n);
        kept
    }

    /// `simd::Cols` puts every sample of `count_01` within 48 units of 2^-24 of `interp` (the
    /// bound `simd::count_01_most` proves), `count_01_most` is at least `count_01` for every
    /// `min`, and `simd::passes_01` decides as `count_01` does: both sums, at the first-sum
    /// windows of 60 seeds that pass the seed filter and at places across the world.
    #[cfg(all(target_arch = "x86_64", target_feature = "avx512f", target_feature = "avx512bw", target_feature = "avx512dq", target_feature = "avx512vl", target_feature = "avx512vbmi"))]
    #[test]
    fn its_column_rows_are_its_rows_within_the_bound() {
        use core::arch::x86_64::*;
        let c = Config::default();
        let (mut worst, mut places, mut close) = (0.0f32, 0, 0);
        for seed in passing_seeds(135200000001, 60) {
            let f = c.forks(seed);
            let tabs: Vec<Tab> = (0..4).map(|l| Tab::new(f[l % 2], c.oct[l / 2])).collect();
            let mut cv = Conv::default();
            cv.set(&tabs[0], &kernels::A);
            let mut at = Vec::new();
            gradvecs1(&tabs[0], &cv, &mut at);
            at.extend((0..40i32).map(|k| (k * 1_234_567 % 14_800_000 - 7_400_000, k * 7_654_321 % 14_800_000 - 7_400_000)));
            for &(x, z) in &at {
                for s in 0..2 {
                    let (t0, t1) = (&tabs[s], &tabs[2 + s]);
                    let (f0, f1) = ([c.f[0][s], c.f[0][2]], [c.f[1][s], c.f[1][2]]);
                    for (t, fl) in [(t0, f0), (t1, f1)] {
                        let xw = simd::xs(x);
                        let (mut a, mut b) = (simd::Oct::new::<true>(t, fl, xw), simd::Cols::new(t, fl, xw).expect("16 samples span at most 9 columns"));
                        let zs = simd::Zs::new(t, fl, simd::xs(z));
                        for j in 0..16 {
                            let zw = (z + j as i32 * 128 - 960) as f32;
                            // the rows' z data as the scalar code has it, bit for bit
                            let zc = zw.mul_add(fl[0], t.o[2]);
                            let iz = zc.floor() as i32;
                            let rz = zc - iz as f32;
                            assert_eq!((zs.iz[j], zs.rz[j].to_bits(), zs.sz[j].to_bits(), zs.gz[j].to_bits()), (iz, rz.to_bits(), smooth(rz).to_bits(), (rz - 1.0).to_bits()), "seed {seed} at {x} {z}, row {j}");
                            let (mut u, mut v) = ([0.0f32; 16], [0.0f32; 16]);
                            unsafe {
                                _mm512_storeu_ps(u.as_mut_ptr(), a.row::<true>(t, fl, zw));
                                _mm512_storeu_ps(v.as_mut_ptr(), b.row(t, fl, zw));
                            }
                            for (p, q) in u.iter().zip(&v) {
                                worst = worst.max((p - q).abs());
                            }
                        }
                    }
                    let k = count_01(t0, t1, f0, f1, x, z);
                    for min in [0, 1, 10, 20, 27, 40, 257] {
                        let most = simd::count_01_most(t0, t1, f0, f1, x, z, min);
                        assert!(k <= most, "seed {seed} sum {s} at {x} {z}, min {min}: {k} above {most}");
                        assert_eq!(simd::passes_01(t0, t1, f0, f1, x, z, min), k >= min, "seed {seed} sum {s} at {x} {z}, min {min}");
                    }
                    close += (simd::count_01_most(t0, t1, f0, f1, x, z, 0) - k) as u64;
                    places += 1;
                }
            }
        }
        assert!(places > 2000, "{places} places");
        assert!(worst <= 48.0 / 16_777_216.0, "a sample {worst} off");
        println!("{places} places: the samples at most {} units of 2^-24 apart; {close} samples near the cut", worst * 16_777_216.0);
    }

    /// The vector rows are the scalar samples bit for bit, and count what they count.
    #[cfg(all(target_arch = "x86_64", target_feature = "avx512f", target_feature = "avx512bw", target_feature = "avx512dq", target_feature = "avx512vl", target_feature = "avx512vbmi"))]
    #[test]
    fn its_vectors_are_its_scalars() {
        let c = Config::default();
        for seed in [1i64, 2842694665392, -9149722601043664674] {
            let fk = c.forks(seed);
            let tabs: Vec<Tab> = (0..4).map(|l| Tab::new(fk[l % 2], c.oct[l / 2])).collect();
            for k in 0..64i32 {
                let (x, z) = (k * 117_331 % 3_000_000 - 1_500_000, k * 77_777 % 3_000_000 - 1_500_000);
                for (l, t) in tabs.iter().enumerate() {
                    let f = [c.f[l / 2][l % 2], c.f[l / 2][2]];
                    let mut v = [0.0f32; 16];
                    unsafe { core::arch::x86_64::_mm512_storeu_ps(v.as_mut_ptr(), simd::row(t, f, simd::xs(x), z as f32)) };
                    for (i, v) in v.iter().enumerate() {
                        let xs = ((x + i as i32 * 128 - 960) as f32).mul_add(f[0], t.o[0]);
                        let zs = (z as f32).mul_add(f[0], t.o[2]);
                        let (ix, iy, iz) = (xs.floor() as i32, t.o[1].floor() as i32, zs.floor() as i32);
                        let want = interp(&t.cell(ix, iy, iz), xs - ix as f32, t.o[1] - iy as f32, zs - iz as f32);
                        assert_eq!(v.to_bits(), want.to_bits(), "seed {seed} layer {l} at {x} {z}, lane {i}");
                    }
                }
                for s in 0..2 {
                    let (f0, f1) = ([c.f[0][s], c.f[0][2]], [c.f[1][s], c.f[1][2]]);
                    assert_eq!(simd::count_01(&tabs[s], &tabs[2 + s], f0, f1, x, z), count_01(&tabs[s], &tabs[2 + s], f0, f1, x, z));
                }
            }
        }
    }

    /// The first term passes exactly on an interval of its 24 bits around 2^23 (`Config::span`),
    /// which the AVX-512 filter tests by integers: checked on all 2^24.
    #[test]
    fn the_first_term_is_an_interval() {
        let c = Config::default();
        for k in 0..1u32 << 24 {
            let t = 0.35 * ((k as f32 * 5.960_464_5e-8) - 0.5).abs();
            let j = k.abs_diff(1 << 23);
            assert_eq!(t.to_bits(), first_term(j).to_bits(), "{k}");
            assert_eq!(t < MAX_SCORE, (j as u64) < c.span, "{k}");
        }
    }

    /// The AVX-512 seed filter is the scalar one: its first terms and scores bit for bit, the same
    /// seeds kept in the same order (whole blocks and a short one).
    #[cfg(all(target_arch = "x86_64", target_feature = "avx512f", target_feature = "avx512bw", target_feature = "avx512dq", target_feature = "avx512vl"))]
    #[test]
    fn its_vector_seeds_are_its_scalar_ones() {
        use core::arch::x86_64::*;
        let c = Config::default();
        let k = sf::Keys::new(&c);
        for b in [1i64, 135200000001, -9149722601043664674, i64::MAX - 40_000] {
            for j in (0..40_000i64).step_by(8) {
                let s = b.wrapping_add(j);
                let (mut f, mut g) = ([0.0f32; 8], [0.0f32; 8]);
                let (mut sa, mut sb) = ([0i64; 8], [0i64; 8]);
                let (passes, carried, second, second_from) = unsafe {
                    let seeds = _mm512_add_epi64(_mm512_set1_epi64(s), _mm512_setr_epi64(0, 1, 2, 3, 4, 5, 6, 7));
                    _mm256_storeu_ps(f.as_mut_ptr(), k.first(seeds));
                    _mm256_storeu_ps(g.as_mut_ptr(), k.score(seeds));
                    let (m, s1) = k.first_and_state(k.noise(seeds));
                    _mm512_storeu_si512(sa.as_mut_ptr() as *mut _, s1.0);
                    _mm512_storeu_si512(sb.as_mut_ptr() as *mut _, s1.1);
                    (k.first_passes(seeds), m, k.second_passes(seeds), k.second_from(s1))
                };
                // the first pass's mask and random after fork A's first draw, and the second term
                // from that random, are the seeds' own
                assert_eq!((carried, second_from), (passes, second), "seeds from {s}");
                for l in 0..8 {
                    let x = s.wrapping_add(l as i64);
                    assert_eq!((f[l].to_bits(), g[l].to_bits()), (c.first(x).to_bits(), c.score(x).to_bits()), "seed {x}");
                    assert_eq!((passes >> l) & 1 == 1, c.first(x) < MAX_SCORE, "seed {x}");
                    let mut r = c.noise(x);
                    r.long();
                    assert_eq!(r.0, (sa[l] as u64, sb[l] as u64), "seed {x}: the random after the first draw");
                }
            }
            // one work space for every block, as a search thread keeps it
            for n in [256, 77] {
                let (mut a, mut d, mut sf) = (Vec::new(), Vec::new(), sf::Filter::new(&c));
                for blk in 0..400i64 {
                    sf.run(b.wrapping_add(256 * blk), n, &mut a);
                    filter_seeds_scalar(&c, b.wrapping_add(256 * blk), n, &mut d);
                }
                assert!(a == d, "from {b}, blocks of {n}: {} seeds vs {}", a.len(), d.len());
            }
        }
    }

    /// The first term's test with `yo[0]` folded into its step (`sf::Keys::term_passes`) passes
    /// exactly where the test after the step and the xor does, on random randoms and on ones
    /// whose output's 24 bits sit at the span's ends.
    #[cfg(all(target_arch = "x86_64", target_feature = "avx512f", target_feature = "avx512bw", target_feature = "avx512dq", target_feature = "avx512vl"))]
    #[test]
    fn the_folded_term_test_is_the_term_test() {
        use core::arch::x86_64::*;
        let c = Config::default();
        let k = sf::Keys::new(&c);
        let mut x = 0x0123_4567_89AB_CDEFu64;
        let mut next = || {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            x
        };
        let (mut passed, mut all) = (0u32, 0u32);
        for _ in 0..200_000 {
            let (a, b): ([u64; 8], [u64; 8]) = (std::array::from_fn(|_| next()), std::array::from_fn(|_| next()));
            unsafe {
                let f = (_mm512_loadu_si512(a.as_ptr() as *const _), _mm512_loadu_si512(b.as_ptr() as *const _));
                let (m0, m1) = (k.term_passes_unfolded(f), k.term_passes_pub(f));
                assert_eq!(m0, m1, "randoms {a:x?} {b:x?}");
                passed += m0.count_ones();
                all += 8;
            }
        }
        // about the first term's pass rate (22%)
        assert!(passed > all / 6 && passed < all / 3, "{passed} of {all}");
    }

    /// `sf::first_aligned` passes the same seeds as `Config::first` (in its own order), on 256
    /// seeds from multiples of 256: from 0, 135.2B, 2^40, across 0 and near i64::MAX, and around
    /// a run whose second `mix13` shift is not one constant (which it declines); and
    /// `sf::Filter` keeps the scalar filter's seeds there.
    #[cfg(all(target_arch = "x86_64", target_feature = "avx512f", target_feature = "avx512bw", target_feature = "avx512dq", target_feature = "avx512vl"))]
    #[test]
    fn its_aligned_first_terms_are_its_scalar_ones() {
        let c = Config::default();
        let k = sf::Keys::new(&c);
        // seed ^ SILVER + GOLDEN at 2^30 - 235 mod 2^30 for the run's first seed: the run crosses
        let l0 = (1u64 << 30).wrapping_sub(235).wrapping_sub(GOLDEN) & ((1 << 30) - 1);
        let edge = ((l0 ^ SILVER) & !255) as i64;
        assert!(sf::first_aligned(&k, &mut sf::Tt2::default(), edge, &mut [0; 264], &mut [0; 264], &mut [0; 264]).is_none());
        let (mut runs, mut passed) = (0, 0);
        let mut sf = sf::Filter::new(&c);
        // one table for every run, as `Filter` keeps it: rebuilt when the shift's low byte moves
        let mut tt = sf::Tt2::default();
        for b in [0i64, 135200000000, 1 << 40, -256 * 200, i64::MAX - 255 - 256 * 400, edge - 256 * 200] {
            for blk in 0..400i64 {
                let s = b.wrapping_add(256 * blk);
                let mut want: Vec<i64> = (0..256).map(|i| s.wrapping_add(i)).filter(|&x| c.first(x) < MAX_SCORE).collect();
                let (mut cand, mut ca, mut cb) = ([0i64; 264], [0i64; 264], [0i64; 264]);
                if let Some(n) = sf::first_aligned(&k, &mut tt, s, &mut cand, &mut ca, &mut cb) {
                    let mut got: Vec<i64> = cand[..n].iter().map(|&e| sf::dec(e)).collect();
                    // each with the random after its first draw
                    for (i, &x) in got.iter().enumerate() {
                        let mut r = c.noise(x);
                        r.long();
                        assert_eq!(r.0, (ca[i] as u64, cb[i] as u64), "seed {x}: the random after the first draw");
                    }
                    got.sort();
                    want.sort();
                    assert!(got == want, "from {s}: {} seeds vs {}", got.len(), want.len());
                    runs += 1;
                    passed += n;
                }
                let (mut a, mut d) = (Vec::new(), Vec::new());
                sf.run(s, 256, &mut a);
                filter_seeds_scalar(&c, s, 256, &mut d);
                a.sort();
                assert!(a == d, "from {s}: {} seeds vs {}", a.len(), d.len());
            }
        }
        assert!(runs >= 2399 && passed > 100_000, "{runs} runs, {passed} seeds");
    }

    /// COMMISSION's kernels score only penalties (no entry above 0): the window sums only fall
    /// as terms add, which the byte prefilter of `simd::gradvecs1` relies on; and a column sum
    /// (six corners, the lowest entry each) is at least -12.01, which its byte scales rely on.
    #[test]
    fn kernels_are_penalties() {
        assert!(kernels::A.iter().chain(kernels::B.iter()).flatten().flatten().flatten().all(|&v| v <= 0.0));
        for k in [&kernels::A, &kernels::B] {
            for col in k.iter().flatten() {
                let low: f32 = col.iter().map(|row| row.iter().copied().fold(0.0, f32::min)).sum();
                assert!(low >= -12.01, "a column sum can reach {low}");
            }
        }
    }

    /// The AVX-512 sample grids of `filter_2a`..`filter_2d` are the scalar ones (counts and offset
    /// sums), at the first-sum windows of 12 seeds.
    #[cfg(all(target_arch = "x86_64", target_feature = "avx512f", target_feature = "avx512bw", target_feature = "avx512dq", target_feature = "avx512vl", target_feature = "avx512vbmi"))]
    #[test]
    fn its_vector_grids_are_its_scalar_ones() {
        let c = Config::default();
        let mut hit = 0;
        for seed in 135200000001..135200000013i64 {
            let f = c.forks(seed);
            let tabs: Box<[Tab; 18]> = Box::new(std::array::from_fn(|l| Tab::new(f[l % 2], c.oct[l / 2])));
            let mut cv = Conv::default();
            cv.set(&tabs[0], &kernels::A);
            let mut first = Vec::new();
            gradvecs1(&tabs[0], &cv, &mut first);
            for &(x, z) in first.iter().take(6) {
                for g in &GRIDS {
                    let (a, b) = (simd::count_2(&tabs, &c.f, g, x, z), count_2_scalar(&tabs, &c.f, g, x, z));
                    assert_eq!(a, b, "seed {seed} at {x} {z}, {} layers", g.layers);
                    hit += (a.0 > 0) as u32;
                }
            }
        }
        assert!(hit > 10, "{hit} grids with a sample below -1.05");
    }

    /// The AVX-512 second-sum windows with COMMISSION's kernels are the scalar ones: 20 seeds,
    /// at each of their first-sum windows (13,225 places each).
    #[cfg(all(target_arch = "x86_64", target_feature = "avx512f", target_feature = "avx512bw", target_feature = "avx512dq", target_feature = "avx512vl", target_feature = "avx512vbmi"))]
    #[test]
    fn its_vector_second_windows_are_its_scalar_ones() {
        let c = Config::default();
        let (mut n, mut places) = (0, 0);
        for seed in 135200000001..135200000021i64 {
            let f = c.forks(seed);
            let (ta, tb) = (Tab::new(f[0], c.oct[0]), Tab::new(f[1], c.oct[0]));
            let mut cv = Conv::default();
            cv.set(&ta, &kernels::A);
            let mut first = Vec::new();
            gradvecs1(&ta, &cv, &mut first);
            cv.set(&tb, &kernels::B);
            for &(x, z) in &first {
                let (mut va, mut vb) = (Vec::new(), Vec::new());
                simd::gradvecs2(&tb, &cv, c.f[0][1], x, z, &mut va);
                gradvecs2_scalar(&tb, &cv, c.f[0][1], x, z, &mut vb);
                assert!(va == vb, "seed {seed} at {x} {z}: {} places vs {}", va.len(), vb.len());
                n += va.len();
                places += 1;
            }
        }
        assert!(places > 100 && n > 100, "{places} places, {n} kept");
    }

    /// The AVX-512 windows with COMMISSION's kernels are the scalar ones, over 300 seeds.
    #[cfg(all(target_arch = "x86_64", target_feature = "avx512f", target_feature = "avx512bw", target_feature = "avx512dq", target_feature = "avx512vl", target_feature = "avx512vbmi"))]
    #[test]
    fn its_vector_windows_are_its_scalar_ones_on_its_kernels() {
        let c = Config::default();
        let mut n = 0;
        for seed in 135200000001..135200000301i64 {
            let t = Tab::new(c.forks(seed)[0], c.oct[0]);
            let (mut a, mut b) = (Conv::default(), Conv::default());
            simd::conv(&mut a.0, &mut a.1, &mut a.2, &t, &kernels::A);
            b.set_scalar(&t, &kernels::A);
            let (mut va, mut vb) = (Vec::new(), Vec::new());
            simd::gradvecs1(&t, &a, &mut va);
            gradvecs1_scalar(&t, &b, &mut vb);
            assert!(va == vb, "seed {seed}: {} windows vs {}", va.len(), vb.len());
            n += va.len();
        }
        assert!(n > 100, "{n} windows");
    }

    /// The AVX-512 window scores are the scalar ones (on a made-up kernel that lets many windows
    /// through): the same column sums, the same windows kept, in the same order.
    #[cfg(all(target_arch = "x86_64", target_feature = "avx512f", target_feature = "avx512bw", target_feature = "avx512dq", target_feature = "avx512vl", target_feature = "avx512vbmi"))]
    #[test]
    fn its_vector_windows_are_its_scalar_ones() {
        let mut k = Box::new([[[[0.0f32; 16]; 6]; 6]; 2]);
        let mut r = Rng((1, 2));
        for v in k.iter_mut().flatten().flatten().flatten() {
            *v = -0.6 * r.float();
        }
        let c = Config::default();
        for seed in [1i64, 2842694665392] {
            let t = Tab::new(c.forks(seed)[0], c.oct[0]);
            let (mut a, mut b) = (Conv::default(), Conv::default());
            simd::conv(&mut a.0, &mut a.1, &mut a.2, &t, &k);
            b.set_scalar(&t, &k);
            assert!(a.0 == b.0, "seed {seed}: the column sums differ");
            let (mut va, mut vb) = (Vec::new(), Vec::new());
            simd::gradvecs1(&t, &a, &mut va);
            gradvecs1_scalar(&t, &b, &mut vb);
            assert!(!vb.is_empty() && vb.len() < 65536 && va == vb, "seed {seed}: {} windows vs {}", va.len(), vb.len());
        }
    }

    /// The A100's 9,370,288-block island (seed 2842694665392) passes every stage, at the place
    /// the AVX-512 build and the A100 run found it (blocks).
    #[test]
    fn it_finds_the_9_37m_island() {
        assert_eq!(search(2842694665392, 1, 1).found, vec![(2842694665392, 23990252, -18251016)]);
    }

    /// Its float noise is the game's continentalness (before the offset noise's shift), near the
    /// origin where floats keep the lattice fractions.
    #[test]
    fn its_noise_is_the_games() {
        let c = Config::default();
        let mut w = World::default();
        let seed = 2842694665392;
        w.seed(seed);
        let f = c.forks(seed);
        let tabs: Vec<Tab> = (0..18).map(|l| Tab::new(f[l % 2], c.oct[l / 2])).collect();
        for (x, z) in [(0, 0), (1234, -5678), (-40000, 31337), (99999, 99999)] {
            let v: f32 = tabs.iter().enumerate().map(|(l, t)| t.sample(x as f32 * c.f[l / 2][l % 2], 0.0, z as f32 * c.f[l / 2][l % 2]) * c.f[l / 2][2]).sum();
            let g = w.cont.get(x as f64, 0.0, z as f64);
            assert!((v - g).abs() < 1e-3, "{x} {z}: {v} vs {g}");
        }
    }
}
