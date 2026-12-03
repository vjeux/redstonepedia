//! The biggest mushroom island of Minecraft 26.3 worlds, with nothing but std.
//!
//! A biome cell (4 x 4 blocks) is mushroom fields where the continentalness is below -1.05, so
//! an island's size is its 4-connected mushroom cells times 16 (how the published records count
//! it). The continentalness' lowest octave repeats every P = 524,288 blocks, so a world's field
//! is (to 0.17, with its lowest 4 octaves and no shift) t1(x mod P) + t2(k x mod P): two tori, the
//! second read at k = 1.018 times the coordinate. Deep places of a world are where a low region
//! (basin) of the first torus lands on one of the second. Per world:
//!
//! 1. Both tori on a 512-block grid (`Opts::coarse`; or 128 blocks), strip by strip (octaves
//!    1-3 repeat every P/2, P/4, P/8 and are tiled from one period; octave 0 one lattice row at a
//!    time), their basins (8-connected, below -0.6) found by a streaming pass over runs of cells.
//! 2. Every pair of basins whose minima sum below -1.7 (-1.8 on the fine grid, whose minima are
//!    deeper), placed where the world realizes it (per axis, X = u + m P with k X within 2,000
//!    blocks of the second basin: a table of D m mod P).
//! 3. A place is kept when the field is below -1.4 at one of the basins or their midpoint, once
//!    per 1,024-block cell, and scored by its 512-grid cells below the bound.
//! 4. The 100 best are flooded on the 128-block grid; the 3 largest estimated at 4M+ blocks are
//!    measured exactly (the game's own continentalness, bit for bit).
//!
//! Nothing is allocated per world once a thread's buffers have grown.

mod noise;
pub use noise::{is_mushroom, name_hash, Noise, Perlin, World, Xoro, K, MUSHROOM_MAX};
use noise::{smooth, GRAD};
use std::collections::{HashSet, VecDeque};

pub const P: i64 = 524_288;
const PF: f64 = P as f64;
/// The fine grid: 128 blocks, 4096 x 4096 (`Opts::coarse`: 512 blocks, 1024 x 1024).
const S: i64 = 128;
const LS: u32 = 7;
const N: usize = 4096;
/// The kept decimation: 512 blocks, 1024 x 1024.
const DS: i64 = 512;
const LDS: u32 = 9;
const DN: usize = 1024;
const LDN: u32 = 10;
/// A place's window and dedup cell (blocks).
const W: i64 = 1024;
const LW: u32 = 10;
pub const BORDER: i64 = 29_999_984;
const INV_K: f64 = 1.0 / K;
const HALF_INV_K: f64 = 0.5 / K;

/// The search's settings.
#[derive(Clone, Debug)]
pub struct Opts {
    pub basin_below: f32,
    pub pair_below: f32,
    pub tol: f64,
    pub center_below: f32,
    pub keep: usize,
    pub measure: usize,
    pub est_min: u64,
    pub cap: u64,
    /// The basins from the 512-block grid (the tori computed only there: 16 times fewer samples)
    /// instead of the 128-block one.
    pub coarse: bool,
    /// Window counts on the 512-block grid only for the best this many places by their
    /// 1,024-block count (0: all).
    pub prescore: usize,
    /// A world is skipped unless each torus has a basin of at least this many 512-block cells
    /// (the first torus is tested before the second is computed).
    pub region_min: u32,
}

impl Default for Opts {
    /// What the scan runs: of 20 worlds with a 6m+ island, 19 keep it, 0.025 s a world on an idle
    /// core (all window counts on the 512-block grid: 0.029 s, the same 19; a 2,000 prescore:
    /// 0.0246 s but 18; the fine grid with pairs below -1.9: 14 of the first 15, 0.064 s). The
    /// basin areas: the 132 worlds with a 6m+ island this scan finds have a first-torus basin of
    /// 10 cells or more, a second of 11 or more (the 6.8m+ ones 11 and more); a 10-cell minimum
    /// skips 64% of random worlds after the first torus, 87% after the second (`lcurve`).
    fn default() -> Self {
        Opts { basin_below: -0.6, pair_below: -1.7, tol: 2000.0, center_below: -1.4, keep: 100, measure: 3, est_min: 4_000_000, cap: 50_000_000, coarse: true, prescore: 4000, region_min: 10 }
    }
}

/// One island: its biome cells, the chunks they touch, its lowest continentalness and where,
/// its box (blocks).
#[derive(Clone, Debug, Default)]
pub struct Island {
    pub cells: u64,
    pub chunks: u64,
    pub min: f32,
    pub at: [i32; 2],
    pub bbox: [i32; 4],
    pub capped: bool,
}

impl Island {
    pub fn area(&self) -> u64 {
        self.cells * 16
    }
}

/// A fast hasher for small integer keys.
#[derive(Default, Clone, Copy)]
pub struct Fx(u64);

impl std::hash::Hasher for Fx {
    fn finish(&self) -> u64 {
        self.0
    }
    fn write(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.write_u64(b as u64);
        }
    }
    fn write_u64(&mut self, v: u64) {
        self.0 = (self.0.rotate_left(5) ^ v).wrapping_mul(0x51_7c_c1_b7_27_22_0a_95);
    }
    fn write_i64(&mut self, v: i64) {
        self.write_u64(v as u64);
    }
    fn write_i32(&mut self, v: i32) {
        self.write_u64(v as u32 as u64);
    }
}

type Set<T> = HashSet<T, std::hash::BuildHasherDefault<Fx>>;

/// The exact flood's buffers.
#[derive(Default)]
pub struct Flood {
    seen: Set<(i32, i32)>,
    chunks: Set<(i32, i32)>,
    queue: VecDeque<(i32, i32)>,
    owned: Set<(i32, i32)>,
    mine: Vec<(i32, i32)>,
}

impl Flood {
    /// A cell of an island flooded so far.
    pub fn holds(&self, qx: i32, qz: i32) -> bool {
        self.owned.contains(&(qx, qz))
    }
}

/// The island holding block (x, z) (its cell, or the nearest mushroom cell within `search`
/// cells), flooded over the exact cells, at most `cap` cells; None when the flood reaches an
/// island already measured (`f.owned`).
pub fn island(w: &World, x: i32, z: i32, search: i32, cap: u64, f: &mut Flood) -> Option<Island> {
    let (q0x, q0z) = (x.div_euclid(4), z.div_euclid(4));
    let start = (0..=search).find_map(|r| {
        (-r..=r).flat_map(|dz| (-r..=r).map(move |dx| (dx, dz))).filter(|&(dx, dz)| dx.abs() == r || dz.abs() == r).map(|(dx, dz)| (q0x + dx, q0z + dz)).find(|&(a, b)| is_mushroom(w.cell(a, b)))
    })?;
    if f.owned.contains(&start) {
        return None;
    }
    f.seen.clear();
    f.chunks.clear();
    f.queue.clear();
    f.mine.clear();
    f.seen.insert(start);
    f.queue.push_back(start);
    let mut isl = Island { min: f32::MAX, bbox: [i32::MAX, i32::MAX, i32::MIN, i32::MIN], ..Default::default() };
    while let Some((qx, qz)) = f.queue.pop_front() {
        if f.owned.contains(&(qx, qz)) {
            return None;
        }
        let v = w.cell(qx, qz);
        if !is_mushroom(v) {
            continue;
        }
        isl.cells += 1;
        f.mine.push((qx, qz));
        f.chunks.insert((qx.div_euclid(4), qz.div_euclid(4)));
        if v < isl.min {
            (isl.min, isl.at) = (v, [qx * 4 + 2, qz * 4 + 2]);
        }
        isl.bbox = [isl.bbox[0].min(qx * 4), isl.bbox[1].min(qz * 4), isl.bbox[2].max(qx * 4 + 3), isl.bbox[3].max(qz * 4 + 3)];
        if isl.cells >= cap {
            isl.capped = true;
            break;
        }
        for nb in [(qx + 1, qz), (qx - 1, qz), (qx, qz + 1), (qx, qz - 1)] {
            if f.seen.insert(nb) {
                f.queue.push_back(nb);
            }
        }
    }
    f.owned.extend(f.mine.iter().copied());
    isl.chunks = f.chunks.len() as u64;
    Some(isl)
}

/// One octave of a torus on the grid at y = 0, prepared per world: per lattice column the hash
/// pairs perm(perm(ix + dx) + iy + dy), per (y = 0, y = 1) gradient pair and (dx, dz) the corner's
/// (constant, x, z) terms folded in y, per x sample its lattice column and weights. A lattice
/// cell then costs eight hash reads and four table reads.
struct Oct {
    p: [u8; 256],
    q: [[i32; 4]; 256],
    fold: [[[[f32; 3]; 4]; 16]; 16],
    ix: Vec<i32>,
    fx: Vec<f32>,
    sx: Vec<f32>,
    f: f64,
    zo: f64,
    w: f32,
    step: i64,
}

impl Default for Oct {
    fn default() -> Self {
        Oct { p: [0; 256], q: [[0; 4]; 256], fold: [[[[0.0; 3]; 4]; 16]; 16], ix: Vec::new(), fx: Vec::new(), sx: Vec::new(), f: 0.0, zo: 0.0, w: 0.0, step: S }
    }
}

impl Oct {
    /// `layer` at `freq` per noise unit (x/4 blocks) with weight `w`, sampled every `step` blocks,
    /// `nx` samples wide from x = 0.
    fn prepare(&mut self, layer: &Perlin, freq: f64, w: f32, step: i64, nx: usize) {
        self.p = layer.p;
        let perm = |i: i32| layer.p[(i & 255) as usize] as i32;
        let iy = layer.o[1].floor() as i32;
        let fy = (layer.o[1] - iy as f64) as f32;
        let sy = smooth(fy);
        for ix in 0..256i32 {
            let (i, j) = (perm(ix), perm(ix + 1));
            self.q[ix as usize] = [perm(i + iy), perm(j + iy), perm(i + iy + 1), perm(j + iy + 1)];
        }
        for g0 in 0..16 {
            for g1 in 0..16 {
                for (c, (dx, dz)) in [(0.0f32, 0.0f32), (1.0, 0.0), (0.0, 1.0), (1.0, 1.0)].into_iter().enumerate() {
                    let corner = |g: usize, dy: f32| (-GRAD[g][0] * dx + GRAD[g][1] * (fy - dy) - GRAD[g][2] * dz, GRAD[g][0], GRAD[g][2]);
                    let ((k0, x0, z0), (k1, x1, z1)) = (corner(g0, 0.0), corner(g1, 1.0));
                    self.fold[g0][g1][c] = [k0 + sy * (k1 - k0), x0 + sy * (x1 - x0), z0 + sy * (z1 - z0)];
                }
            }
        }
        (self.f, self.zo, self.w, self.step) = (0.25 * freq, layer.o[2], w, step);
        self.ix.clear();
        self.fx.clear();
        self.sx.clear();
        for k in 0..nx {
            let xx = (k as i64 * step) as f64 * self.f + layer.o[0];
            let ix = xx.floor() as i32;
            let fx = (xx - ix as f64) as f32;
            self.ix.push(ix);
            self.fx.push(fx);
            self.sx.push(smooth(fx));
        }
    }

    /// The x-dependent terms (a, b, e, f) of lattice row iz: a sample's value at row fraction
    /// fz is a + b fz + smooth(fz) (e + f fz).
    fn row_terms(&self, iz: i32, nx: usize, abef: &mut [f32]) {
        let (a_, rest) = abef.split_at_mut(nx);
        let (b_, rest) = rest.split_at_mut(nx);
        let (e_, f_) = rest.split_at_mut(nx);
        let mut k = 0;
        while k < nx {
            let ix = self.ix[k];
            let end = (k + 1..nx).find(|&e| self.ix[e] != ix).unwrap_or(nx);
            let q = &self.q[(ix & 255) as usize];
            let h = |c: usize, dz: i32| self.p[((q[c] + iz + dz) & 255) as usize] as usize & 15;
            let [kp0, xp0, zp0] = self.fold[h(0, 0)][h(2, 0)][0];
            let [kp1, xp1, zp1] = self.fold[h(1, 0)][h(3, 0)][1];
            let [kq0, xq0, zq0] = self.fold[h(0, 1)][h(2, 1)][2];
            let [kq1, xq1, zq1] = self.fold[h(1, 1)][h(3, 1)][3];
            for s in k..end {
                let (fx, sx) = (self.fx[s], self.sx[s]);
                let a = kp0 + xp0 * fx + sx * ((kp1 - kp0) + (xp1 - xp0) * fx);
                let b = zp0 + sx * (zp1 - zp0);
                let c = kq0 + xq0 * fx + sx * ((kq1 - kq0) + (xq1 - xq0) * fx);
                let d = zq0 + sx * (zq1 - zq0);
                (a_[s], b_[s], e_[s], f_[s]) = (a, b, c - a, d - b);
            }
            k = end;
        }
    }

    /// Grid rows z0 .. z0 + nz, nx wide: this octave, plus (`tiles`: octaves 1, 2, 3 on their
    /// periods n/2, n/4, n/8, for the rows of an n-wide torus) the tiles' sum, written row by row.
    #[allow(clippy::too_many_arguments)]
    fn rows(&self, z0: usize, nz: usize, nx: usize, out: &mut [f32], abef: &mut [f32], tiles: Option<&[Vec<f32>; 3]>, n: usize) {
        let zz = |r: usize| ((z0 + r) as i64 * self.step) as f64 * self.f + self.zo;
        let (t1n, t2n, t3n) = (n / 2, n / 4, n / 8);
        let mut r = 0;
        while r < nz {
            let iz = zz(r).floor() as i32;
            self.row_terms(iz, nx, abef);
            let (a, rest) = abef.split_at(nx);
            let (b, rest) = rest.split_at(nx);
            let (e, f) = rest.split_at(nx);
            while r < nz && zz(r).floor() as i32 == iz {
                let fz64 = zz(r) - iz as f64;
                let (fz, sz) = (fz64 as f32, smooth(fz64 as f32));
                let row = &mut out[r * nx..(r + 1) * nx];
                let w = self.w;
                match tiles {
                    None => {
                        for s in 0..nx {
                            row[s] = w * ((a[s] + b[s] * fz) + sz * (e[s] + f[s] * fz));
                        }
                    }
                    Some([t1, t2, t3]) => {
                        let z = (z0 + r) & (n - 1);
                        let (r1, r2, r3) = (&t1[(z & (t1n - 1)) * t1n..][..t1n], &t2[(z & (t2n - 1)) * t2n..][..t2n], &t3[(z & (t3n - 1)) * t3n..][..t3n]);
                        for c0 in (0..nx).step_by(t3n) {
                            let (p1, p2) = (&r1[c0 & (t1n - 1)..][..t3n], &r2[c0 & (t2n - 1)..][..t3n]);
                            let (a, b, e, f, o) = (&a[c0..][..t3n], &b[c0..][..t3n], &e[c0..][..t3n], &f[c0..][..t3n], &mut row[c0..][..t3n]);
                            for i in 0..t3n {
                                o[i] = (p1[i] + p2[i] + r3[i]) + w * ((a[i] + b[i] * fz) + sz * (e[i] + f[i] * fz));
                            }
                        }
                    }
                }
                r += 1;
            }
        }
    }
}

/// Bit i set when chunk[i] < below, for 64 values.
fn below_bits(chunk: &[f32], below: f32) -> u64 {
    #[cfg(all(target_arch = "x86_64", target_feature = "avx512f"))]
    // SAFETY: AVX-512F is enabled; the four loads read chunk[0..64].
    unsafe {
        use std::arch::x86_64::*;
        assert!(chunk.len() >= 64);
        let (t, p) = (_mm512_set1_ps(below), chunk.as_ptr());
        let m = |o: usize| _mm512_cmp_ps_mask::<_CMP_LT_OQ>(_mm512_loadu_ps(p.add(o)), t) as u64;
        m(0) | (m(16) << 16) | (m(32) << 32) | (m(48) << 48)
    }
    #[cfg(not(all(target_arch = "x86_64", target_feature = "avx512f")))]
    chunk[..64].iter().enumerate().fold(0u64, |m, (i, &v)| m | (((v < below) as u64) << i))
}

/// A run of cells below the bound in one row, [s, e), with its label.
#[derive(Clone, Copy, Default)]
struct Run {
    s: u32,
    e: u32,
    l: u32,
}

fn find(parent: &mut [u32], mut i: u32) -> u32 {
    while parent[i as usize] != i {
        let g = parent[parent[i as usize] as usize];
        parent[i as usize] = g;
        i = g;
    }
    i
}

fn union(parent: &mut [u32], a: u32, b: u32) {
    let (ra, rb) = (find(parent, a), find(parent, b));
    if ra != rb {
        parent[ra.max(rb) as usize] = ra.min(rb);
    }
}

/// Union every run of `a` with the runs of the adjacent row `b` it touches (8-connected, the row
/// wrapping around).
fn join_rows(a: &[Run], b: &[Run], parent: &mut [u32], n: u32) {
    let mut j = 0;
    for r in a {
        while j < b.len() && b[j].e < r.s {
            j += 1;
        }
        for q in b[j..].iter().take_while(|q| q.s <= r.e) {
            union(parent, r.l, q.l);
        }
    }
    if let (Some(fa), Some(lb)) = (a.first(), b.last()) {
        if fa.s == 0 && lb.e == n {
            union(parent, fa.l, lb.l);
        }
    }
    if let (Some(la), Some(fb)) = (a.last(), b.first()) {
        if la.e == n && fb.s == 0 {
            union(parent, la.l, fb.l);
        }
    }
}

/// A basin: its lowest value and place (torus blocks).
#[derive(Clone, Copy, Debug, Default)]
pub struct Basin {
    pub m: f32,
    pub x: i64,
    pub z: i64,
}

/// A thread's buffers.
#[derive(Default)]
pub struct Scratch {
    pub world: World,
    octs: Vec<Oct>,
    abef: Vec<f32>,
    strip: Vec<f32>,
    tiles: [Vec<f32>; 3],
    d1: Vec<f32>,
    d2: Vec<f32>,
    runs: [Vec<Run>; 3],
    parent: Vec<u32>,
    lmin: Vec<(f32, u32, u32)>,
    b1: Vec<Basin>,
    b2: Vec<Basin>,
    b2s: Vec<(f32, f32, f64, f64)>,
    tab: Option<Box<RealTab>>,
    keys: Set<(i64, i64)>,
    pre: Vec<(u32, f32, i64, i64, i64, i64)>,
    cand: Vec<(u32, f32, i64, i64)>,
    claimed: Set<(i64, i64)>,
    local: Set<(i64, i64)>,
    stack: Vec<(i64, i64)>,
    flood: Flood,
    /// The world's measured islands, largest first.
    pub islands: Vec<Island>,
}

/// One torus (`second`: the continentalness' second Perlin sum, read at k x) on a 2^LS-block
/// grid: its 512-block decimation into `d`, its basins below `below` (lowest first) into `out`;
/// returns the largest basin's area (cells of the grid).
fn torus<const LS: u32>(sc: &mut Scratch, second: bool, below: f32) -> u32 {
    let Scratch { world, octs, abef, strip, tiles, d1, d2, runs, parent, lmin, b1, b2, .. } = sc;
    let (d, out) = if second { (d2, b2) } else { (d1, b1) };
    let (s, n) = (1i64 << LS, (P >> LS) as usize);
    // a strip is one of octave 0's lattice rows (2,048 blocks); every dec-th sample is decimated
    let (band, dec) = ((2048 >> LS) as usize, (DS >> LS) as usize);
    octs.resize_with(4, Oct::default);
    abef.resize(4 * n, 0.0);
    strip.resize(band * n, 0.0);
    d.resize(DN * DN, 0.0);
    for (i, o) in octs.iter_mut().enumerate() {
        let (a, b, f, w) = world.cont.octave(i);
        o.prepare(if second { b } else { a }, f, w, s, n >> i);
    }
    // octaves 1, 2, 3 on one period each (n/2, n/4, n/8 samples)
    for i in 1..4 {
        let tn = n >> i;
        tiles[i - 1].resize(tn * tn, 0.0);
        octs[i].rows(0, tn, tn, &mut tiles[i - 1], abef, None, n);
    }
    // the first row of one of octave 0's lattice rows
    let o0 = &octs[0];
    let zz = |r: usize| (r as i64 * s) as f64 * o0.f + o0.zo;
    let r0 = (0..band).find(|&r| zz(r).floor() != zz(0).floor()).unwrap_or(0);
    let [prev, cur, first] = runs;
    parent.clear();
    lmin.clear();
    out.clear();
    for b in 0..n / band {
        let rs = r0 + b * band;
        o0.rows(rs, band, n, strip, abef, Some(&*tiles), n);
        for r in 0..band {
            let z = (rs + r) & (n - 1);
            let row = &strip[r * n..(r + 1) * n];
            if z % dec == 0 {
                for (c, v) in d[(z / dec) << LDN..][..DN].iter_mut().enumerate() {
                    *v = row[c * dec];
                }
            }
            // the row's runs below the bound, read off its bits, each with its lowest cell
            let words = n / 64;
            let mut bits = [0u64; N / 64];
            for (w, chunk) in row.chunks_exact(64).enumerate() {
                bits[w] = below_bits(chunk, below);
            }
            cur.clear();
            let mut c = 0;
            'runs: while c < n {
                let mut w = c >> 6;
                let mut m = bits[w] & (u64::MAX << (c & 63));
                while m == 0 {
                    w += 1;
                    if w == words {
                        break 'runs;
                    }
                    m = bits[w];
                }
                let s0 = (w << 6) | m.trailing_zeros() as usize;
                let mut w2 = s0 >> 6;
                let mut zr = !bits[w2] & (u64::MAX << (s0 & 63));
                while zr == 0 && w2 + 1 < words {
                    w2 += 1;
                    zr = !bits[w2];
                }
                c = if zr == 0 { n } else { (w2 << 6) | zr.trailing_zeros() as usize };
                let mi = (s0..c).min_by(|&i, &j| row[i].partial_cmp(&row[j]).unwrap()).unwrap();
                let l = parent.len() as u32;
                parent.push(l);
                lmin.push((row[mi], (z * n + mi) as u32, (c - s0) as u32));
                cur.push(Run { s: s0 as u32, e: c as u32, l });
            }
            if b + r > 0 {
                join_rows(cur, prev, parent, n as u32);
            }
            if let (Some(a), Some(z)) = (cur.first(), cur.last()) {
                if a.s == 0 && z.e == n as u32 {
                    union(parent, a.l, z.l);
                }
            }
            if b + r == 0 {
                first.clone_from(cur);
            }
            std::mem::swap(prev, cur);
        }
    }
    join_rows(prev, first, parent, n as u32);
    for l in 0..parent.len() as u32 {
        let r = find(parent, l);
        if r != l {
            let a = lmin[l as usize];
            let b = &mut lmin[r as usize];
            b.2 += a.2;
            if a.0 < b.0 {
                (b.0, b.1) = (a.0, a.1);
            }
        }
    }
    let mut largest = 0;
    for l in 0..parent.len() as u32 {
        if parent[l as usize] == l {
            let (m, i, a) = lmin[l as usize];
            largest = largest.max(a);
            out.push(Basin { m, x: (i as usize % n) as i64 * s, z: (i as usize / n) as i64 * s });
        }
    }
    out.sort_unstable_by(|a, b| a.m.partial_cmp(&b.m).unwrap());
    largest
}

/// The decimations' cells nearest block (x, z) (first torus) and (k x, k z) (second).
fn cell1(x: i64, z: i64) -> usize {
    ((((z + DS / 2) >> LDS) as usize & (DN - 1)) << LDN) | (((x + DS / 2) >> LDS) as usize & (DN - 1))
}

fn cell2(x: i64, z: i64) -> usize {
    let j = |v: i64| (v as f64).mul_add(K / DS as f64, 0.5).floor() as i64 as usize & (DN - 1);
    (j(z) << LDN) | j(x)
}

/// The decimated field nearest block (x, z).
fn at(d1: &[f32], d2: &[f32], x: i64, z: i64) -> f32 {
    d1[cell1(x, z)] + d2[cell2(x, z)]
}

/// The 2^L-block grid cells (L = 9: the decimation's; 10: every other one) of a window below the
/// mushroom bound, and its deepest one.
fn window<const L: u32>(d1: &[f32], d2: &[f32], cx: i64, cz: i64, wx: i64, wz: i64) -> (u32, (f32, i64, i64)) {
    let (mut n, mut best) = (0u32, (f32::MAX, 0i64, 0i64));
    let mut gz = ((cz - wz) >> L) << L;
    while gz <= cz + wz {
        let mut gx = ((cx - wx) >> L) << L;
        while gx <= cx + wx {
            if gx.abs() <= BORDER && gz.abs() <= BORDER {
                let v = at(d1, d2, gx, gz);
                n += (v < MUSHROOM_MAX) as u32;
                if v < best.0 {
                    best = (v, gx, gz);
                }
            }
            gx += 1 << L;
        }
        gz += 1 << L;
    }
    (n, best)
}

/// Along one axis, X = u + m P reads the second torus at k X = k u + D m (mod P), D = (k - 1) P:
/// X realizes a pair when D m is within `tol` of the offset a = v - k u. `bins`: per 512-block bin
/// of a, the m that can be.
pub struct RealTab {
    tol: f64,
    dm: [f64; 117],
    bins: [[u8; 6]; 1024],
}

impl RealTab {
    pub fn new(tol: f64) -> RealTab {
        let mut t = RealTab { tol, dm: [0.0; 117], bins: [[u8::MAX; 6]; 1024] };
        for i in 0..117 {
            t.dm[i] = ((K - 1.0) * PF * (i as i64 - 58) as f64).rem_euclid(PF);
        }
        for (j, bin) in t.bins.iter_mut().enumerate() {
            let (lo, hi) = (j as f64 * 512.0, (j + 1) as f64 * 512.0);
            let circ = |a: f64, v: f64| {
                let d = (a - v).rem_euclid(PF);
                d.min(PF - d)
            };
            let near = (0..117).filter(|&i| (t.dm[i] >= lo && t.dm[i] < hi) || circ(lo, t.dm[i]).min(circ(hi, t.dm[i])) < tol);
            for (s, i) in near.enumerate() {
                bin[s] = i as u8;
            }
        }
        t
    }

    /// The realizations (X, error) of coordinate u at offset a in [0, P). (A branchless version,
    /// all six slots tested and kept by value, ran 6% slower a world: bins hold one or two.)
    fn realize(&self, u: i64, a: f64, out: &mut [(i64, f64); 8]) -> usize {
        let mut n = 0;
        for &i in self.bins[(a as usize >> 9) & 1023].iter().take_while(|&&i| i != u8::MAX) {
            let mut e = a - self.dm[i as usize];
            if e > PF / 2.0 {
                e -= PF;
            } else if e <= -PF / 2.0 {
                e += PF;
            }
            let x = u + (i as i64 - 58) * P;
            if e.abs() < self.tol && x.abs() <= BORDER && n < 8 {
                out[n] = (x, e);
                n += 1;
            }
        }
        n
    }
}

fn offset(v: f64, ku: f64) -> f64 {
    let a = v - ku;
    a - (a * (1.0 / PF)).floor() * PF
}

/// The coarse field at block (x, z) from the 4 octaves directly (the floods).
fn coarse_at(w: &World, x: i64, z: i64) -> f32 {
    let (x, z) = (x as f64 * 0.25, z as f64 * 0.25);
    (0..4).map(|i| w.cont.octave(i)).fold(0.0f32, |v, (a, b, f, wt)| v + wt * a.get(x * f, 0.0, z * f) + wt * b.get(x * (f * K), 0.0, z * (f * K)))
}

/// One world: its islands into `sc.islands`, largest first; returns (places, pairs), (0, 0) for
/// a world skipped for its basins' areas (`Opts::region_min`).
pub fn scan(seed: i64, o: &Opts, sc: &mut Scratch) -> (usize, u64) {
    sc.world.seed(seed);
    sc.islands.clear();
    // the basin area each torus needs, in cells of its grid
    let need = if o.coarse { o.region_min } else { o.region_min << (2 * (LDS - LS)) };
    let a1 = if o.coarse { torus::<9>(sc, false, o.basin_below) } else { torus::<7>(sc, false, o.basin_below) };
    if a1 < need {
        return (0, 0);
    }
    let a2 = if o.coarse { torus::<9>(sc, true, o.basin_below) } else { torus::<7>(sc, true, o.basin_below) };
    if a2 < need {
        return (0, 0);
    }
    if sc.tab.as_ref().is_none_or(|t| t.tol != o.tol) {
        sc.tab = Some(Box::new(RealTab::new(o.tol)));
    }
    let Scratch { d1, d2, b1, b2, b2s, tab, keys, pre, cand, claimed, local, stack, world, flood, islands, .. } = sc;
    let (d1, d2, tab) = (&d1[..], &d2[..], tab.as_deref().unwrap());
    b2s.clear();
    b2s.extend(b2.iter().map(|b| (b.m, d2[(((b.z + DS / 2) >> LDS) as usize & (DN - 1)) << LDN | (((b.x + DS / 2) >> LDS) as usize & (DN - 1))], b.x as f64, b.z as f64)));
    keys.clear();
    pre.clear();
    let (mut pairs, mut rx, mut rz) = (0u64, [(0i64, 0f64); 8], [(0i64, 0f64); 8]);
    for a in b1.iter() {
        // the second basins deep enough for this one: a prefix
        let cnt = b2s.partition_point(|b| b.0 < o.pair_below - a.m);
        if cnt == 0 {
            break;
        }
        pairs += cnt as u64;
        let (kux, kuz, d1a) = (K * a.x as f64, K * a.z as f64, d1[cell1(a.x, a.z)]);
        for &(_, d2b, vx, vz) in &b2s[..cnt] {
            let nx = tab.realize(a.x, offset(vx, kux), &mut rx);
            if nx == 0 {
                continue;
            }
            let nz = tab.realize(a.z, offset(vz, kuz), &mut rz);
            for &(z, ez) in &rz[..nz] {
                for &(x, ex) in &rx[..nx] {
                    // probes: the first basin's place, the second's, their midpoint
                    let (cx, cz) = (x + (ex * HALF_INV_K) as i64, z + (ez * HALF_INV_K) as i64);
                    let mut c0 = (d1a + d2[cell2(x, z)]).min(d1[cell1(x + (ex * INV_K) as i64, z + (ez * INV_K) as i64)] + d2b);
                    if c0 >= o.center_below {
                        c0 = at(d1, d2, cx, cz);
                    }
                    if c0 < o.center_below && keys.insert((cx >> LW, cz >> LW)) {
                        pre.push((0, c0, cx, cz, W + (ex.abs() * 0.5) as i64, W + (ez.abs() * 0.5) as i64));
                    }
                }
            }
        }
    }
    let places = pre.len();
    // the window counts, on the 1,024-block grid first (a quarter of the cells) when there are
    // more places than `prescore`, then on the 512-block grid for the best `prescore`
    if o.prescore > 0 && pre.len() > o.prescore {
        for p in pre.iter_mut() {
            p.0 = window::<10>(d1, d2, p.2, p.3, p.4, p.5).0;
        }
        pre.select_nth_unstable_by(o.prescore, |a, b| b.0.cmp(&a.0));
        pre.truncate(o.prescore);
    }
    for p in pre.iter_mut() {
        p.0 = window::<9>(d1, d2, p.2, p.3, p.4, p.5).0;
    }
    pre.sort_unstable_by(|a, b| b.0.cmp(&a.0).then(a.1.partial_cmp(&b.1).unwrap()));
    // the best places' coarse islands, each once
    claimed.clear();
    cand.clear();
    for &(_, _, cx, cz, wx, wz) in pre.iter() {
        if cand.len() >= o.keep {
            break;
        }
        let (v, bx, bz) = window::<9>(d1, d2, cx, cz, wx, wz).1;
        let g = (bx >> LS, bz >> LS);
        if v >= MUSHROOM_MAX || claimed.contains(&g) {
            continue;
        }
        stack.clear();
        local.clear();
        stack.push(g);
        local.insert(g);
        let (mut n, mut best) = (0u32, (f32::MAX, 0i64, 0i64));
        while let Some((gx, gz)) = stack.pop() {
            let (x, z) = (gx << LS, gz << LS);
            if x.abs() > BORDER || z.abs() > BORDER {
                continue;
            }
            let v = coarse_at(world, x, z);
            if v >= MUSHROOM_MAX {
                continue;
            }
            n += 1;
            claimed.insert((gx, gz));
            if v < best.0 {
                best = (v, x, z);
            }
            if n > 200_000 {
                break;
            }
            for q in [(gx + 1, gz), (gx - 1, gz), (gx, gz + 1), (gx, gz - 1)] {
                if local.insert(q) {
                    stack.push(q);
                }
            }
        }
        if n > 0 {
            cand.push((n, best.0, best.1, best.2));
        }
    }
    cand.sort_unstable_by(|a, b| b.0.cmp(&a.0).then(a.1.partial_cmp(&b.1).unwrap()));
    // the largest measured exactly
    islands.clear();
    flood.owned.clear();
    for c in cand.iter().filter(|c| c.0 as u64 * (S * S) as u64 >= o.est_min).take(o.measure) {
        if let Some(i) = island(world, c.2 as i32, c.3 as i32, (S / 4) as i32, o.cap, flood) {
            islands.push(i);
        }
    }
    islands.sort_unstable_by(|a, b| b.cells.cmp(&a.cells));
    (places, pairs)
}

/// A torus's sublevel sets read in value order (`lcurve`): the buffers.
#[derive(Default)]
pub struct LCurve {
    cells: Vec<(f32, u32)>,
    parent: Vec<u32>,
    size: Vec<u32>,
    active: Vec<u64>,
}

/// The level at which the largest low region (8-connected, wrapping) of a 512-block torus
/// (`Scratch::tori` after a coarse scan) first reaches each of `areas` (cells, increasing) into
/// `out`, and the largest region's area below each of `levels` (increasing, at most `top`) into
/// `sizes`: the sublevel sets' merge tree over the cells below `top`, read in value order (an
/// area not reached below `top` reads `top`).
#[allow(clippy::too_many_arguments)]
pub fn lcurve(d: &[f32], top: f32, areas: &[u32], out: &mut [f32], levels: &[f32], sizes: &mut [u32], lc: &mut LCurve) {
    let LCurve { cells, parent, size, active } = lc;
    cells.clear();
    cells.extend(d.iter().enumerate().filter(|&(_, &v)| v < top).map(|(i, &v)| (v, i as u32)));
    cells.sort_unstable_by(|a, b| a.0.total_cmp(&b.0));
    parent.resize(DN * DN, 0);
    size.resize(DN * DN, 0);
    active.clear();
    active.resize(DN * DN / 64, 0);
    out.fill(top);
    let (mut best, mut k, mut j, m) = (0u32, 0usize, 0usize, DN - 1);
    for &(v, i) in cells.iter() {
        while j < levels.len() && v >= levels[j] {
            sizes[j] = best;
            j += 1;
        }
        if k == areas.len() && j == levels.len() {
            break;
        }
        let i = i as usize;
        (parent[i], size[i]) = (i as u32, 1);
        active[i >> 6] |= 1 << (i & 63);
        let (x, z) = (i & m, i >> LDN);
        for (dx, dz) in [(m, m), (0, m), (1, m), (m, 0), (1, 0), (m, 1), (0, 1), (1, 1)] {
            let j = (((z + dz) & m) << LDN) | ((x + dx) & m);
            if (active[j >> 6] >> (j & 63)) & 1 == 0 {
                continue;
            }
            let (a, b) = (find(parent, i as u32) as usize, find(parent, j as u32) as usize);
            if a != b {
                let (big, small) = if size[a] >= size[b] { (a, b) } else { (b, a) };
                parent[small] = big as u32;
                size[big] += size[small];
            }
        }
        let s = size[find(parent, i as u32) as usize];
        if s > best {
            best = s;
            while k < areas.len() && best >= areas[k] {
                out[k] = v;
                k += 1;
            }
        }
    }
    while j < levels.len() {
        sizes[j] = best;
        j += 1;
    }
}

impl Scratch {
    /// The last world's two tori on the 512-block grid (after a coarse `scan`; after a fine one,
    /// their 512-block decimations).
    pub fn tori(&self) -> (&[f32], &[f32]) {
        (&self.d1, &self.d2)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Heap allocations made by this thread while counting is on.
    mod count {
        use std::alloc::{GlobalAlloc, Layout, System};
        use std::cell::Cell;
        thread_local!(pub static ON: Cell<bool> = const { Cell::new(false) });
        pub static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        pub struct A;
        unsafe impl GlobalAlloc for A {
            unsafe fn alloc(&self, l: Layout) -> *mut u8 {
                if ON.with(|o| o.get()) {
                    N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                }
                unsafe { System.alloc(l) }
            }
            unsafe fn dealloc(&self, p: *mut u8, l: Layout) {
                unsafe { System.dealloc(p, l) }
            }
        }
        #[global_allocator]
        static G: A = A;
    }

    #[test]
    fn md5_of_known_names() {
        // RFC 1321's "abc" = 900150983cd24fb0 d6963f7d28e17f72
        assert_eq!(name_hash("abc"), (0x900150983cd24fb0, 0xd6963f7d28e17f72));
    }

    #[test]
    fn seed_4025_has_its_5_4m_island_and_allocates_nothing_warm() {
        let o = Opts { est_min: 0, coarse: false, pair_below: -1.8, region_min: 0, ..Opts::default() };
        let mut sc = Scratch::default();
        scan(4025, &o, &mut sc);
        assert_eq!(sc.islands[0].cells, 338_490, "seed 4025's 5.416m island");
        let before = count::N.load(std::sync::atomic::Ordering::Relaxed);
        count::ON.with(|c| c.set(true));
        scan(4025, &o, &mut sc);
        count::ON.with(|c| c.set(false));
        assert_eq!(count::N.load(std::sync::atomic::Ordering::Relaxed) - before, 0, "allocations in a warm world");
        assert_eq!(sc.islands[0].cells, 338_490);
    }

    #[test]
    fn the_coarse_scan_finds_the_record() {
        let mut sc = Scratch::default();
        scan(300122200, &Opts::default(), &mut sc);
        assert_eq!(sc.islands[0].cells, 445_774, "seed 300122200's 7.132m island");
    }
}
