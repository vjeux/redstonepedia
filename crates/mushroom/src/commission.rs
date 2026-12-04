//! COMMISSION ("CUDA Optimized Massive Mushroom Island Standalone Search Including Only
//! Necessities": github.com/MinecraftAtHome/COMMISSION at d5a0179f, src/gpu.cu), Minecraft@Home's
//! GPU search for the biggest mushroom islands, on CPU threads: the same stages, thresholds and
//! float arithmetic, run depth-first per seed (AVX-512 for the column sums, the window scores and
//! the 16 x 16 samples, lane for lane the scalar arithmetic), so the two compare on one algorithm
//! (docs/seedfind.md#commission). Its repository has no license, so its two learned lattice
//! kernels (src/kernel_0A.h, src/kernel_0B.h) are read from a checkout at run time
//! (`Kernels::load`), not copied here.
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
        Config { cont: name_hash("minecraft:continentalness"), oct, yo, f }
    }
}

impl Config {
    /// The world's continentalness forks, A's and B's (`XrsrRandom_seed_fork`, `from`,
    /// `XrsrRandom_double_fork`).
    #[inline(always)]
    pub fn forks(&self, seed: i64) -> [(u64, u64); 2] {
        let lo = seed as u64 ^ SILVER;
        let mut w = Rng((mix13(lo), mix13(lo.wrapping_add(GOLDEN))));
        let world = (w.long(), w.long());
        let mut n = Rng((world.0 ^ self.cont.0, world.1 ^ self.cont.1));
        [(n.long(), n.long()), (n.long(), n.long())]
    }

    /// `filter_seeds`' score. An octave's y offset is its random's second draw, so the state that
    /// draws it is the stepped fork xor the stepped name hash; the offset's fraction is bits 32 to
    /// 55 of the draw.
    #[inline(always)]
    pub fn score(&self, seed: i64) -> f32 {
        let [a, b] = self.forks(seed);
        let (a, b) = (step(a), step(b));
        let d = |f: (u64, u64), i: usize| ((((out((f.0 ^ self.yo[i].0, f.1 ^ self.yo[i].1)) >> 32) & 0xFF_FFFF) as f32 * 5.960_464_5e-8) - 0.5).abs();
        let mut s = 0.35 * d(a, 0);
        s = 0.35f32.mul_add(d(b, 0), s);
        s = 0.11f32.mul_add(d(a, 1), s);
        s = 0.11f32.mul_add(d(b, 1), s);
        s = 0.04f32.mul_add(d(a, 2), s);
        0.04f32.mul_add(d(b, 2), s)
    }
}

/// One octave's `ImprovedNoise` as `init_noise` builds it (offsets from `nextFloat`).
#[derive(Clone, Copy)]
pub struct Tab {
    pub p: [u8; 256],
    /// p widened, for the AVX-512 gathers
    q: [i32; 256],
    pub o: [f32; 3],
}

impl Default for Tab {
    fn default() -> Tab {
        Tab { p: [0; 256], q: [0; 256], o: [0.0; 3] }
    }
}

impl Tab {
    /// `init_noise(noise, fork.from(name))`.
    pub fn new(fork: (u64, u64), name: (u64, u64)) -> Tab {
        let mut r = Rng((fork.0 ^ name.0, fork.1 ^ name.1));
        let o = [r.float() * 256.0, r.float() * 256.0, r.float() * 256.0];
        let mut p: [u8; 256] = std::array::from_fn(|i| i as u8);
        for i in 0..256 {
            let j = r.int(256 - i as u32) as usize;
            p.swap(i, i + j);
        }
        Tab { p, q: p.map(|v| v as i32), o }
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

/// COMMISSION's two kernels (octave -9 A, B).
pub struct Kernels {
    pub a: Box<Kernel>,
    pub b: Box<Kernel>,
}

impl Kernels {
    /// From a COMMISSION checkout `dir` (its src/kernel_0A.h and src/kernel_0B.h: the 1,152 float
    /// literals of each array, in order).
    pub fn load(dir: &std::path::Path) -> Result<Kernels, String> {
        let read = |name: &str| -> Result<Box<Kernel>, String> {
            let path = dir.join("src").join(name);
            let text = std::fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?;
            let v: Vec<f32> = text.split(|c: char| c.is_whitespace() || ",{};=".contains(c)).filter_map(|t| t.strip_suffix('f')?.parse().ok()).collect();
            if v.len() != 2 * 6 * 6 * 16 {
                return Err(format!("{}: {} numbers, not 1,152", path.display(), v.len()));
            }
            let mut k = Box::new([[[[0.0f32; 16]; 6]; 6]; 2]);
            for (i, x) in v.into_iter().enumerate() {
                k[i / 576][i / 96 % 6][i / 16 % 6][i % 16] = x;
            }
            Ok(k)
        };
        Ok(Kernels { a: read("kernel_0A.h")?, b: read("kernel_0B.h")? })
    }
}

/// A seed's kernel column sums, [y layer][x in the window][w]: the six corners p[w..w + 6]
/// (`conv_z0`, `conv_z1`). w < 512, the 256 offsets twice, so an offset plus a z needs no wrap;
/// w runs fastest, so a window row's 256 z read four contiguous runs.
pub struct Conv(Box<[[[f32; 512]; 6]; 2]>);

impl Default for Conv {
    fn default() -> Conv {
        Conv(Box::new([[[0.0; 512]; 6]; 2]))
    }
}

impl Conv {
    fn set(&mut self, t: &Tab, k: &Kernel) {
        #[cfg(all(target_arch = "x86_64", target_feature = "avx512f"))]
        simd::conv(&mut self.0, t, k);
        #[cfg(not(all(target_arch = "x86_64", target_feature = "avx512f")))]
        self.set_scalar(t, k);
    }

    /// `set` one offset at a time (the reference the AVX-512 one is tested against).
    #[cfg_attr(all(target_arch = "x86_64", target_feature = "avx512f", not(test)), allow(dead_code))]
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
    #[cfg(all(target_arch = "x86_64", target_feature = "avx512f"))]
    simd::gradvecs1(t, cv, out);
    #[cfg(not(all(target_arch = "x86_64", target_feature = "avx512f")))]
    gradvecs1_scalar(t, cv, out);
}

/// `gradvecs1` one window at a time (the reference the AVX-512 one is tested against).
#[cfg_attr(all(target_arch = "x86_64", target_feature = "avx512f", not(test)), allow(dead_code))]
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
    #[cfg(all(target_arch = "x86_64", target_feature = "avx512f"))]
    return simd::count_01(t0, t1, f0, f1, x, z) >= min;
    #[cfg(not(all(target_arch = "x86_64", target_feature = "avx512f")))]
    return count_01(t0, t1, f0, f1, x, z) >= min;
}

/// How many of `filter_01`'s samples are below -0.55, one at a time (the reference the AVX-512
/// rows are tested against; the search's own without AVX-512).
#[cfg_attr(all(target_arch = "x86_64", target_feature = "avx512f", not(test)), allow(dead_code))]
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

/// `count_01`, `Conv::set` and `gradvecs1` 16 lanes at a time (AVX-512: the corners' hashes by
/// gathers, 16-entry tables by `vpermps`), the same arithmetic lane by lane
/// (`its_vectors_are_its_scalars`, `its_vector_windows_are_its_scalar_ones`).
#[cfg(all(target_arch = "x86_64", target_feature = "avx512f"))]
mod simd {
    use super::{lattice, Conv, Kernel, Tab, CELL};
    use crate::{smooth, GRAD};
    use core::arch::x86_64::*;

    /// `Conv::set` 16 offsets at a time: a corner's kernel row is a 16-entry table read by its
    /// gradient hash (`vpermps` reads the low 4 bits), summed over the six z corners in
    /// `set_scalar`'s order.
    pub fn conv(c: &mut [[[f32; 512]; 6]; 2], t: &Tab, k: &Kernel) {
        // p twice, so p[w + d] needs no wrap
        let mut pp = [0u8; 512];
        pp[..256].copy_from_slice(&t.p);
        pp[256..].copy_from_slice(&t.p);
        for w0 in (0..256).step_by(16) {
            unsafe {
                let h: [__m512i; 6] = std::array::from_fn(|d| _mm512_cvtepu8_epi32(_mm_loadu_si128(pp[w0 + d..].as_ptr() as *const _)));
                for (ky, cy) in k.iter().zip(c.iter_mut()) {
                    for (kx, cx) in ky.iter().zip(cy.iter_mut()) {
                        let mut s = _mm512_setzero_ps();
                        for (kz, &h) in kx.iter().zip(&h) {
                            s = _mm512_add_ps(s, _mm512_permutexvar_ps(h, _mm512_loadu_ps(kz.as_ptr())));
                        }
                        _mm512_storeu_ps(cx[w0..].as_mut_ptr(), s);
                        _mm512_storeu_ps(cx[w0 + 256..].as_mut_ptr(), s);
                    }
                }
            }
        }
    }

    /// `gradvecs1_scalar` 16 windows (z) at a time: the centre's sums, then where any passes all
    /// 12, in its order.
    pub fn gradvecs1(t: &Tab, cv: &Conv, out: &mut Vec<(i32, i32)>) {
        let (xc, zc, cxy) = lattice(t);
        let c = &*cv.0;
        for nx in 0..256 {
            let i0: [usize; 6] = std::array::from_fn(|x| cxy[0][nx + x]);
            let i1: [usize; 6] = std::array::from_fn(|x| cxy[1][nx + x]);
            for z0 in (0..256).step_by(16) {
                unsafe {
                    let ld = |y: usize, x: usize, i: usize| _mm512_loadu_ps(c[y][x][i + z0..].as_ptr());
                    let gate = _mm512_add_ps(_mm512_add_ps(_mm512_add_ps(ld(0, 2, i0[2]), ld(0, 3, i0[3])), ld(1, 2, i1[2])), ld(1, 3, i1[3]));
                    let m = _mm512_cmp_ps_mask::<_CMP_GE_OQ>(gate, _mm512_set1_ps(-12.0));
                    if m == 0 {
                        continue;
                    }
                    let mut s = _mm512_setzero_ps();
                    for x in 0..6 {
                        s = _mm512_add_ps(s, ld(0, x, i0[x]));
                        s = _mm512_add_ps(s, ld(1, x, i1[x]));
                    }
                    let mut m = m & _mm512_cmp_ps_mask::<_CMP_GT_OQ>(s, _mm512_set1_ps(-18.5));
                    while m != 0 {
                        let nz = z0 + m.trailing_zeros() as usize;
                        m &= m - 1;
                        out.push((xc + nx as i32 * CELL, zc + nz as i32 * CELL));
                    }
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
        /// p[p[X] + iy], p[p[X] + iy + 1], p[p[X + 1] + iy], p[p[X + 1] + iy + 1]
        pre: [__m512i; 4],
        ry: f32,
        sy: f32,
        iz: i32,
        /// corners 000 100 010 110 001 101 011 111 of lattice row `iz`
        c: [__m512i; 8],
        g: [__m512; 3],
    }

    impl Oct {
        #[inline(always)]
        fn gather(t: &Tab, i: __m512i) -> __m512i {
            unsafe { _mm512_i32gather_epi32::<4>(_mm512_and_si512(i, _mm512_set1_epi32(255)), t.q.as_ptr() as *const _) }
        }

        /// `xw` the samples' x (noise coordinates), `f` [input factor, value factor].
        #[inline(always)]
        pub fn new(t: &Tab, f: [f32; 2], xw: __m512) -> Oct {
            let iy = t.o[1].floor() as i32;
            let ry = t.o[1] - iy as f32;
            unsafe {
                let xv = _mm512_fmadd_ps(xw, _mm512_set1_ps(f[0]), _mm512_set1_ps(t.o[0]));
                let xf = _mm512_roundscale_ps::<{ _MM_FROUND_TO_NEG_INF | _MM_FROUND_NO_EXC }>(xv);
                let (ix, fx) = (_mm512_cvttps_epi32(xf), _mm512_sub_ps(xv, xf));
                let add = |a: __m512i, b: i32| _mm512_add_epi32(a, _mm512_set1_epi32(b));
                let (p0, p1) = (Oct::gather(t, ix), Oct::gather(t, add(ix, 1)));
                let pre = [Oct::gather(t, add(p0, iy)), Oct::gather(t, add(p0, iy + 1)), Oct::gather(t, add(p1, iy)), Oct::gather(t, add(p1, iy + 1))];
                // `smooth`: x x x (x (6 x - 15) + 10), unfused as there
                let x3 = _mm512_mul_ps(_mm512_mul_ps(fx, fx), fx);
                let sx = _mm512_mul_ps(x3, _mm512_add_ps(_mm512_mul_ps(fx, _mm512_sub_ps(_mm512_mul_ps(fx, _mm512_set1_ps(6.0)), _mm512_set1_ps(15.0))), _mm512_set1_ps(10.0)));
                let gx = _mm512_sub_ps(fx, _mm512_set1_ps(1.0));
                Oct { fx, gx, sx, pre, ry, sy: smooth(ry), iz: i32::MIN, c: [_mm512_setzero_si512(); 8], g: G.map(|k| _mm512_loadu_ps(k.as_ptr())) }
            }
        }

        /// The noise at the row `zw` (noise coordinates; rows in increasing z).
        #[inline(always)]
        pub fn row(&mut self, t: &Tab, f: [f32; 2], zw: f32) -> __m512 {
            let zc = zw.mul_add(f[0], t.o[2]);
            let iz = zc.floor() as i32;
            let rz = zc - iz as f32;
            let (ry, gy, gz) = (self.ry, self.ry - 1.0, rz - 1.0);
            unsafe {
                if iz != self.iz {
                    let add = |a: __m512i, b: i32| _mm512_add_epi32(a, _mm512_set1_epi32(b));
                    let [p00, p01, p10, p11] = self.pre;
                    let low = if iz == self.iz + 1 { [self.c[4], self.c[5], self.c[6], self.c[7]] } else { [p00, p10, p01, p11].map(|p| Oct::gather(t, add(p, iz))) };
                    let up = [p00, p10, p01, p11].map(|p| Oct::gather(t, add(p, iz + 1)));
                    self.c = [low[0], low[1], low[2], low[3], up[0], up[1], up[2], up[3]];
                    self.iz = iz;
                }
                let (c, g) = (&self.c, &self.g);
                // `grad`: x g_x + (y g_y + z g_z), fused as there
                let dot = |h: __m512i, x: __m512, y: f32, z: f32| {
                    let yz = _mm512_fmadd_ps(_mm512_set1_ps(y), _mm512_permutexvar_ps(h, g[1]), _mm512_mul_ps(_mm512_set1_ps(z), _mm512_permutexvar_ps(h, g[2])));
                    _mm512_fmadd_ps(x, _mm512_permutexvar_ps(h, g[0]), yz)
                };
                let (fx, gx) = (self.fx, self.gx);
                let n = [dot(c[0], fx, ry, rz), dot(c[1], gx, ry, rz), dot(c[2], fx, gy, rz), dot(c[3], gx, gy, rz), dot(c[4], fx, ry, gz), dot(c[5], gx, ry, gz), dot(c[6], fx, gy, gz), dot(c[7], gx, gy, gz)];
                let (sx, sy, sz) = (self.sx, _mm512_set1_ps(self.sy), _mm512_set1_ps(smooth(rz)));
                let lerp = |t: __m512, a: __m512, b: __m512| _mm512_fmadd_ps(t, _mm512_sub_ps(b, a), a);
                lerp(sz, lerp(sy, lerp(sx, n[0], n[1]), lerp(sx, n[2], n[3])), lerp(sy, lerp(sx, n[4], n[5]), lerp(sx, n[6], n[7])))
            }
        }
    }

    /// One octave's noise at a row's 16 samples (x `xw`, z `zw`).
    #[cfg(test)]
    pub fn row(t: &Tab, f: [f32; 2], xw: __m512, zw: f32) -> __m512 {
        Oct::new(t, f, xw).row(t, f, zw)
    }

    /// The 16 x positions of a row at x (`count_01`'s x + 128 i - 960), as floats.
    pub fn xs(x: i32) -> __m512 {
        unsafe { _mm512_cvtepi32_ps(_mm512_add_epi32(_mm512_set1_epi32(x - 960), _mm512_mullo_epi32(_mm512_setr_epi32(0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15), _mm512_set1_epi32(128)))) }
    }

    pub fn count_01(t0: &Tab, t1: &Tab, f0: [f32; 2], f1: [f32; 2], x: i32, z: i32) -> u32 {
        let xw = xs(x);
        let (mut a, mut b) = (Oct::new(t0, f0, xw), Oct::new(t1, f1, xw));
        let mut n = 0;
        for j in 0..16 {
            let zw = (z + j * 128 - 960) as f32;
            let (u, v) = (a.row(t0, f0, zw), b.row(t1, f1, zw));
            unsafe {
                let v = _mm512_fmadd_ps(v, _mm512_set1_ps(f1[1]), _mm512_mul_ps(u, _mm512_set1_ps(f0[1])));
                n += _mm512_cmp_ps_mask::<_CMP_LT_OQ>(v, _mm512_set1_ps(-0.55)).count_ones();
            }
        }
        n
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
    (n >= g.min).then(|| if g.center { (x + dx / n as i32, z + dz / n as i32) } else { (x, z) })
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
    k: &'a Kernels,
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
        let (mut a, mut b) = (std::mem::take(&mut self.a), std::mem::take(&mut self.b));
        self.stages(seed, &mut a, &mut b);
        (self.a, self.b) = (a, b);
    }

    fn stages(&mut self, seed: i64, a: &mut Vec<(i32, i32)>, b: &mut Vec<(i32, i32)>) {
        let c = self.c;
        let f = c.forks(seed);
        self.tabs[0] = Tab::new(f[0], c.oct[0]);
        self.count(1, 1, 1);
        self.lap(1);
        self.conv.set(&self.tabs[0], &self.k.a);
        a.clear();
        gradvecs1(&self.tabs[0], &self.conv, a);
        self.count(2, 256 * 256, a.len());
        self.lap(2);
        if a.is_empty() {
            return;
        }
        self.tabs[2] = Tab::new(f[0], c.oct[1]);
        self.lap(1);
        let n = a.len();
        let (t0, t1) = (&self.tabs[0], &self.tabs[2]);
        a.retain(|&(x, z)| filter_01(t0, t1, [c.f[0][0], c.f[0][2]], [c.f[1][0], c.f[1][2]], x, z, 27));
        self.count(3, n, a.len());
        self.lap(3);
        if a.is_empty() {
            return;
        }
        self.tabs[1] = Tab::new(f[1], c.oct[0]);
        self.tabs[3] = Tab::new(f[1], c.oct[1]);
        self.lap(1);
        self.conv.set(&self.tabs[1], &self.k.b);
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

/// COMMISSION over seeds base..base + n on `threads` threads (blocks of 2^20 seeds).
pub fn search(base: i64, n: u64, threads: usize, k: &Kernels) -> Report {
    const BLOCK: u64 = 1 << 20;
    let c = Config::default();
    let next = AtomicU64::new(0);
    let t0 = Instant::now();
    let parts: Vec<Part> = std::thread::scope(|s| {
        let hs: Vec<_> = (0..threads)
            .map(|_| {
                s.spawn(|| {
                    let mut w = Worker { c: &c, k, tabs: Box::new([Tab::default(); 18]), conv: Conv::default(), st: [[0; 3]; 14], found: Vec::new(), a: Vec::new(), b: Vec::new(), t: Instant::now() };
                    let mut kept = Vec::new();
                    loop {
                        let lo = next.fetch_add(1, Ordering::Relaxed) * BLOCK;
                        if lo >= n {
                            break;
                        }
                        let hi = (lo + BLOCK).min(n);
                        let t = Instant::now();
                        kept.clear();
                        // 256 scores at a time (no branch: vectorized), then the few that pass
                        let mut pass = [false; 256];
                        for s0 in (lo..hi).step_by(256) {
                            let m = (hi - s0).min(256) as usize;
                            for (j, p) in pass[..m].iter_mut().enumerate() {
                                *p = c.score(base.wrapping_add((s0 + j as u64) as i64)) < MAX_SCORE;
                            }
                            for (j, &p) in pass[..m].iter().enumerate() {
                                if p {
                                    kept.push(base.wrapping_add((s0 + j as u64) as i64));
                                }
                            }
                        }
                        w.st[0][0] += hi - lo;
                        w.st[0][1] += kept.len() as u64;
                        w.st[0][2] += t.elapsed().as_nanos() as u64;
                        for &seed in &kept {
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

    /// The vector rows are the scalar samples bit for bit, and count what they count.
    #[cfg(all(target_arch = "x86_64", target_feature = "avx512f"))]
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

    /// The AVX-512 window scores are the scalar ones (on a made-up kernel: COMMISSION's is not in
    /// this repository): the same column sums, the same windows kept, in the same order.
    #[cfg(all(target_arch = "x86_64", target_feature = "avx512f"))]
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
            simd::conv(&mut a.0, &t, &k);
            b.set_scalar(&t, &k);
            assert!(a.0 == b.0, "seed {seed}: the column sums differ");
            let (mut va, mut vb) = (Vec::new(), Vec::new());
            simd::gradvecs1(&t, &a, &mut va);
            gradvecs1_scalar(&t, &b, &mut vb);
            assert!(!vb.is_empty() && vb.len() < 65536 && va == vb, "seed {seed}: {} windows vs {}", va.len(), vb.len());
        }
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
