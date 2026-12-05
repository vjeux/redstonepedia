//! The biggest mushroom island of Minecraft 26.3 worlds, with nothing but std.
//!
//! A biome cell (4 x 4 blocks) is mushroom fields where the continentalness is below -1.05, so
//! an island's size is its 4-connected mushroom cells times 16 (how the published records count
//! it). The continentalness' lowest octave repeats every P = 524,288 blocks, so a world's field
//! is (to 0.17, with its lowest 4 octaves and no shift) t1(x mod P) + t2(k x mod P): two tori, the
//! second read at k = 1.018 times the coordinate. Deep places of a world are where a low region
//! (basin) of the first torus lands on one of the second. Per world:
//!
//! 1. Both tori on a 512-block grid (`Opts::coarse`; or 128 blocks), row by row: there every
//!    sample of an octave sits at one of a few fixed spots of its lattice cell, so a corner's
//!    weighted term is a 16-entry table read by its gradient hash (`Cls`: AVX-512, 16 samples an
//!    instruction; octaves 2 and 3 from their 256- and 128-row period tiles; other grids strip by
//!    strip from octave tiles), their basins (8-connected, below -0.6) found by a streaming pass
//!    over runs of cells.
//! 2. Every pair of basins whose minima sum below -1.7 (-1.8 on the fine grid, whose minima are
//!    deeper), placed where the world realizes it (per axis, X = u + m P with k X within 2,000
//!    blocks of the second basin: a table of D m mod P).
//! 3. A place is kept when the field is below -1.35 at one of the basins or their midpoint, once
//!    per 1,024-block cell, and scored by its 512-grid cells below the bound.
//! 4. The 100 best are flooded on the 128-block grid (8-connected); the 3 largest estimated at
//!    6M+ blocks are measured exactly (the game's own continentalness, bit for bit).
//!
//! Nothing is allocated per world once a thread's buffers have grown.

pub mod commission;
pub mod gpu;
mod noise;
pub use noise::{is_mushroom, name_hash, smooth, Noise, Perlin, World, Xoro, GRAD, K, MUSHROOM_MAX};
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
    /// A pair's place is kept when the field is below this at one of its basins or their midpoint
    /// (-1.4 lost seed 404107302's 6.579m island, off its basins' line; -1.35 keeps it for 1%
    /// more time; -1.3 costs 5% and its extra places crowd out a 6m+ island).
    pub center_below: f32,
    /// The places (by window count) whose coarse islands get a rough flood. 150: of the 91 known
    /// 7.3m+ worlds, 2761570128 (7.523m) has its island's place at a rank of 91 to 95 and
    /// 8282389272 (7.304m) at 86 to 90 (100, the value before Dec 3 11:00, kept both with 5 ranks
    /// to spare); 150 costs ~1%.
    pub keep: usize,
    pub measure: usize,
    /// Islands are measured exactly when their rough flood says this many blocks or more: with
    /// every core busy, measuring those of 4-5M took a quarter of the time (35,200 random
    /// worlds: 3.60 s against 2.69). The 8-connected rough floods (`flood8`) say 0.986 to 1.052
    /// of the exact area of every 6.5m+ island (4-connected ones 0.67 to 1.04: one 6.643m
    /// island split at a neck said 4.456m), so 6M measures every island a record could be.
    pub est_min: u64,
    pub cap: u64,
    /// The basins from the 512-block grid (the tori computed only there: 16 times fewer samples)
    /// instead of the 128-block one.
    pub coarse: bool,
    /// Window counts on the 512-block grid only for the best this many places by their
    /// 1,024-block count (0: all), ties to the lower probe (bin50: at random before, which lost a
    /// big island's place in ~1 of 30 of the moved 8.4m+ islands' worlds).
    pub prescore: usize,
    /// A world is skipped unless each torus has a basin of at least this many 512-block cells
    /// (the first torus is tested before the second is computed). 10, the minimum of the 91 known
    /// 7.3m+ worlds (3271019370, 7.497m, has 10 in its first torus; the 8m+ ones have 12 or more
    /// in both tori). 11, set by the 16 7.5m+ worlds known then (Dec 2), lost that 7.497m world
    /// and left an 8.040m one (14494097947: 12) one cell from the cutoff; 10 costs ~4%.
    pub region_min: u32,
    /// The two-torus test (0: off): a world is skipped unless the levels at which each torus's
    /// largest low region first reaches `phi_area` 512-block cells sum to at most `phi_max`, each
    /// at most `phi_cap` (`level_at`). Calibrated on the islands a record could be: with the
    /// record at 8.07m, the worlds with a 7.3m+ island reach -1.069 at most and each torus
    /// -0.506 (7.5m+: -1.090, -0.520), so -1.065 and -0.50 keep all 32 known 7.3m+ worlds and
    /// pass 0.24% of random worlds against 0.67% at -1.05/-0.47 (`mushroom lcurve --min-island`;
    /// at 7.89m the 7m+ worlds reached -1.052 and -0.489).
    pub phi_area: u32,
    pub phi_max: f32,
    pub phi_cap: f32,
    /// A second two-torus test (0: off), once both tori are stored, on a larger area. At 36 cells
    /// the 114 known 7.3m+ worlds' sum reached -0.900 at most and each torus -0.387 / -0.431, so
    /// -0.895 and -0.38 kept them all (100,000 random worlds: ~30% of those past the first test
    /// stopped; `mushroom lcurve --joint 23`), each ~29 ms in the pairs and window counts after it.
    /// With the record past 9m (Dec 3) the bound is set by the islands a record could be: the 37
    /// known 8m+ worlds reach -0.948 at most (each torus -0.438 / -0.439; the 176 7.5m+ ones
    /// -0.915), so -0.93 keeps them all with 0.018 to spare and of 1,392,000 random worlds lets
    /// 865 past the filters instead of 1,997 (4.86 s against 4.59 s on 174 threads); it loses
    /// one known 7.5m+ world, 52506618864 (7.685m).
    pub phi_area2: u32,
    pub phi_max2: f32,
    pub phi_cap2: f32,
    /// A pair needs one basin of at least this many cells below `basin_below` (0: every pair):
    /// a pair of two small basins seldom lands a probe on a big island. Of the 122 known 7.3m+
    /// worlds, the island of 18290789837 (7.689m) is found through no pair whose larger basin has
    /// more than 5 cells, 940152864 (7.822m) 6, 14494097947 (8.040m) and 3257057270 (7.511m) 7:
    /// 5 keeps them all, the 8m+ ones with 2 cells to spare, and pairs a third as much (an idle
    /// core 0.284 ms a world against 0.303).
    pub basin_min: u32,
    /// The coarse pre-test (0: off): a world is skipped unless its first torus, on the
    /// 1,024-block grid from octaves 0 and 1 alone, has a basin of `pre_area` cells below
    /// `pre_below` (`pretest`). Calibrated on the islands a record could be: the 80 known 7.3m+
    /// worlds (seeds 1 to 10.2B) have 8 or more cells below -0.45 there (the 38 7.5m+ ones too),
    /// and 8 stops 75% of random worlds (`mushroom coarse --octaves 2`, which measures the same
    /// field in f32; 7, the 7m+ ones' minimum, 64%). Bounds set by the first 35 7.5m+ worlds
    /// alone (6 cells below -0.5) lost the first new one: 10081419073, 7.563m, has 5 there.
    pub pre_area: u32,
    pub pre_below: f32,
    /// The second torus's coarse pre-test (0: off), right after the first's and before either
    /// torus's 512-block pass (the tori are independent noise: it stops as many of the worlds the
    /// first lets through). The 80 known 7.3m+ worlds have a second-torus basin of 8 or more
    /// cells below -0.45 there, and 8 stops 75% of random worlds (`mushroom coarse --octaves 2
    /// --torus 2`); its 8 cells below -0.45 are also where the coarse two-torus test looks for
    /// this torus's level.
    pub pre_area2: u32,
    /// The second torus's pre-test bound (`pre_below` is the first's).
    pub pre_below2: f32,
    /// The coarse two-torus test after the pre-tests (`coarse_two_tori`; 0: none): the levels at
    /// which the two tori's fields on the 1,024-block grid from octaves 0 and 1 first hold a
    /// basin of `cphi_area` cells sum to at most `cphi_max` (a cell counts up to GUARD steps early
    /// on each torus, so the bound in effect is up to 0.006 higher). At 8 cells (-0.95 from 9:30 to
    /// 10:46 Dec 3) more stop, but the 8.040m island of 14494097947 sits at -0.951 there; at 7 cells
    /// -0.979 kept the 91 known 7.3m+ islands of then (worst -0.984, 4271620683, 7.354m). With the
    /// record past 9m (Dec 3) the bound is set by the islands a record could be: at 7 cells the 37
    /// known 8m+ islands' worst sum is -1.011 (37788458951, 8.237m; the 8.4m+ ones' -1.041, the
    /// 9.29m record 49281598598 -1.106), so -1.00 keeps them all with 0.011 to spare (0.017 with
    /// the guard). Of the worlds past both pre-tests a bound at that worst stops 80%, 0.01 above
    /// it 72% and 0.02 above it 62% (`mushroom coarse-phi`); 1,392,000 random worlds take 4.93 s
    /// on 174 threads against 5.64 s at -0.979. It loses 8 of the 176 known 7.5m+ islands, all
    /// under 7.93m (54057908866, 7.915m, at -0.974, passed -0.979 only through the guard).
    pub cphi_area: u32,
    pub cphi_max: f32,
    /// The rough floods 8-connected (a neck narrower than their 128-block cells splits a
    /// 4-connected flood).
    pub flood8: bool,
    /// Pairs of big basins (both of `big_area` cells or more below `basin_below`; 0: none) are
    /// also realized with the wider tolerance `big_tol` (blocks between their lowest cells, per
    /// axis) and kept when a probe is below `big_center`: a record-size island's two basins can
    /// have their lowest cells farther apart than `tol`, and its probes above `center_below`.
    /// Measured with the islands moved against the scan's grids (`mushroom shifted`: each world
    /// moved by 16 random offsets of up to 1,024 blocks), the scan found the 42 known 8m+ islands
    /// in only 71.1% of the moves; 8 cells, 5,000 blocks and -1.2 find 84.4% (6 cells 85.6%, 10
    /// cells 83.2%; `tol` 4,000 for every pair 82.4% but 15% slower) for ~2% more time (three
    /// interleaved runs of 1,392,000 random worlds on 174 threads: 4.80-4.93 s against
    /// 4.73-4.82), and at their own place every known 7.5m+ island the same (214 of 223).
    pub big_area: u32,
    pub big_tol: f64,
    pub big_center: f32,
    /// The sum of a big pair's basins' lowest values must be below this (`pair_below` for the
    /// others). -1.6 finds 86.6% of the moved 8m+ islands against 84.8% for ~2% more time: a
    /// wash (docs/seedfind.md), so it is `pair_below`'s.
    pub big_pair: f32,
    /// A world whose second two-torus sum is above `phi_max2` but at most this goes on with its
    /// big pairs alone (no others: those cost the ~29 ms a world past the filters), so the big
    /// islands just outside the bound are still looked for. -0.895 finds 89.9% of the moved
    /// 8.4m+ islands against 85.8% (8m+: 85.7% against 83.9%; -0.88 and -0.85 the same) at no
    /// measurable cost with `big_keep` 10 (four interleaved runs of 1,392,000 random worlds:
    /// 4.90-5.14 s against 4.87-5.13), and finds one more of the 223 known 7.5m+ islands at its
    /// own place (215).
    pub big_phi_max2: f32,
    /// The rough floods of a world that goes on with its big pairs alone (`big_phi_max2`;
    /// `keep` for the others): 150 made the margin's worlds' floods cost ~1.5% (0.006 ms a world
    /// against 0.003); 20 finds the same, 8 one move fewer of the 8m+ islands' 1,344, 3 four.
    pub big_keep: usize,
    /// The best this many places by their window counts are ranked again by their counts in a
    /// window of ±`rerank_w` blocks (0: none), before the rough floods take the best `keep`: the
    /// first window (±1,024 blocks, 16 cells on the 512-block grid) is full for every island of
    /// ~4m or more, so a world's big island tied with its middling ones and could miss the 150
    /// floods (with 100,000+ places). 600 places in ±3,328 find 91.4% of the 8.45m+ islands'
    /// moves against 89.8% (8m+: 87.0% against 86.2%; 4,000 places the same at ~1% of the time,
    /// 150 more rough floods the same at ~4%) for ~0.4% more time (window counts 0.005 ms a
    /// world against 0.004 on an idle core).
    pub rerank: usize,
    pub rerank_w: i64,
    /// `big_phi_max2`'s margin for the first two-torus test (`phi_max`'s: none). -1.05 finds
    /// 90.3% of the moved 8.4m+ islands against 90.0% for ~4% more time (its cap is what binds:
    /// docs/seedfind.md), so none.
    pub big_phi_max: f32,
}

impl Default for Opts {
    /// What the scan runs: of 20 worlds with a 6m+ island, 19 keep it, 0.025 s a world on an idle
    /// core (all window counts on the 512-block grid: 0.029 s, the same 19; a 2,000 prescore:
    /// 0.0246 s but 18; the fine grid with pairs below -1.9: 14 of the first 15, 0.064 s). The
    /// basin areas: the 132 worlds with a 6m+ island this scan finds have a first-torus basin of
    /// 10 cells or more, a second of 11 or more (the 6.8m+ ones 11 and more); a 10-cell minimum
    /// skips 64% of random worlds after the first torus, 87% after the second (`lcurve`).
    fn default() -> Self {
        Opts {
            basin_below: -0.6,
            pair_below: -1.7,
            tol: 2000.0,
            center_below: -1.35,
            keep: 150,
            measure: 3,
            est_min: 6_000_000,
            cap: 50_000_000,
            coarse: true,
            prescore: 4000,
            region_min: 10,
            phi_area: 23,
            phi_max: -1.065,
            phi_cap: -0.50,
            phi_area2: 36,
            phi_max2: -0.93,
            phi_cap2: -0.38,
            basin_min: 5,
            pre_area: 8,
            pre_below: -0.45,
            pre_area2: 8,
            pre_below2: -0.45,
            cphi_area: 7,
            cphi_max: -1.0,
            flood8: true,
            big_area: 8,
            big_tol: 5000.0,
            big_center: -1.2,
            big_pair: -1.7,
            big_phi_max2: -0.895,
            big_keep: 10,
            rerank: 600,
            rerank_w: 3328,
            big_phi_max: -1.065,
        }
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
    /// The coarse flood's estimate that led to it (blocks).
    pub est: u64,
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
/// The parts `Scratch::prof` times.
pub const PROF: [&str; 14] = ["octave tables", "octave tiles", "strips", "torus store", "runs", "basins", "seeding", "two-torus test", "pairs", "window counts", "rough floods", "exact", "pre-test", "coarse two-torus test"];

#[cfg(all(target_arch = "x86_64", target_feature = "avx512vbmi"))]
use core::arch::x86_64::*;

/// One octave of a torus on the 512-block grid, by lattice-cell classes. There an octave has
/// m = 4, 2, 1 samples per lattice unit (octaves 0, 1, 2; octave 3 one every two units), so
/// every sample sits at one of m spots per axis of its cell, the same spots in every cell: with
/// the offsets to the corners fixed, a corner's weighted term is a 16-entry table read by the
/// corner's gradient hash (one `vpermps` for 16 samples), and the hashes
/// perm(perm(perm(cell + dx) + iy + dy) + iz + dz) of 64 cells take three `vpermi2b`s.
// without VBMI the classes are prepared but the octaves go strip by strip (`torus`'s `fast`)
#[cfg_attr(not(all(target_arch = "x86_64", target_feature = "avx512vbmi")), allow(dead_code))]
struct Cls {
    /// classes per axis (m); cells a period row reads (256, octave 3: 128); lattice units per
    /// grid step and the z offset (grid row z is in lattice row floor(z zm + zo))
    m: usize,
    cells: usize,
    zm: f64,
    zo: f64,
    /// the permutation, as four 64-byte tables
    p: Vec<u8>,
    /// per corner (dx, dy) and cell t of a period row (+ an x class's carry), the hash prefix
    /// perm(perm(cell + dx) + iy + dy); stride 320
    q: Vec<u8>,
    /// the x classes' carries: class k's samples m j + k sit in cell j + carry_k
    carry: [usize; 4],
    /// octaves 2 and 3 (one class): per corner dx + 2 dy + 4 dz its weighted term by gradient
    tab: Vec<[f32; 16]>,
    /// the lattice row `h` holds, and its corner hashes per cell (u32: `vpermps` reads the low 4
    /// bits); stride 320
    iz: i32,
    h: Vec<u32>,
    /// corner c's hashes sit at (c ^ hz) 320 in `h`: a lattice row right after the previous one
    /// takes that row's dz = 1 hashes as its dz = 0 by flipping hz, and hashes only the others
    hz: usize,
    /// the period row (m cells samples)
    buf: Vec<f32>,
    /// octave 0 (m = 4), per x class and dz = 0 corner: the (constant, fz) terms' tables, per z
    /// class the row's coefficients of A0, B0, A0', B0' (`band0`), and a band's 4 rows by x class
    ktab: Vec<[f32; 16]>,
    gtab: Vec<[f32; 16]>,
    coef: [[f32; 4]; 4],
    cbuf: Vec<f32>,
    /// octave 0: the dz = 0 corners' hashes of one lattice row (stride 320), and per torus half
    /// the next lattice row's A0, B0 by x class and cell and which row they are
    h4: Vec<u32>,
    ab: Vec<f32>,
    ab_iz: [i32; 2],
    /// the fixed-point copies (`FX` steps a unit; the passes for the areas alone, `band0w`):
    /// tables of 32 (`vpermw` reads 5 bits: the 16 gradients twice), the coefficients in Q15,
    /// the hashes as u16, the lattice rows' A0, B0 (as `ab`) and the period row
    tabw: Vec<[i16; 32]>,
    ktw: Vec<[i16; 32]>,
    gtw: Vec<[i16; 32]>,
    coefw: [[i16; 4]; 4],
    hw: Vec<u16>,
    h4w: Vec<u16>,
    abw: Vec<i16>,
    abw_iz: [i32; 2],
    bufw: Vec<i16>,
}

impl Default for Cls {
    fn default() -> Self {
        Cls {
            m: 1,
            cells: 256,
            zm: 1.0,
            zo: 0.0,
            p: vec![0; 256],
            q: vec![0; 4 * 320],
            carry: [0; 4],
            tab: Vec::new(),
            iz: i32::MIN,
            h: vec![0; 8 * 320],
            hz: 0,
            buf: Vec::new(),
            ktab: Vec::new(),
            gtab: Vec::new(),
            coef: [[0.0; 4]; 4],
            cbuf: vec![0.0; 16 * 256],
            h4: vec![0; 4 * 320],
            ab: vec![0.0; 2 * 2048],
            ab_iz: [i32::MIN; 2],
            tabw: Vec::new(),
            ktw: Vec::new(),
            gtw: Vec::new(),
            coefw: [[0; 4]; 4],
            hw: vec![0; 8 * 320],
            h4w: vec![0; 4 * 320],
            abw: vec![0; 2 * 2048],
            abw_iz: [i32::MIN; 2],
            bufw: Vec::new(),
        }
    }
}

impl Cls {
    /// `layer` at `freq` per noise unit (x/4 blocks) with weight `w`, on the 512-block grid.
    fn prepare(&mut self, layer: &Perlin, freq: f64, w: f32) {
        let um = 512.0 * 0.25 * freq;
        let (m, stride) = if um < 1.0 { ((1.0 / um).round() as usize, 1) } else { (1, um.round() as i32) };
        (self.m, self.cells, self.zm, self.zo) = (m, 256 / stride as usize, um, layer.o[2]);
        self.p.copy_from_slice(&layer.p);
        let perm = |i: i32| layer.p[(i & 255) as usize] as i32;
        let iy = layer.o[1].floor() as i32;
        let fy = (layer.o[1] - iy as f64) as f32;
        let x0 = layer.o[0].floor() as i32;
        let (mut fx, mut fz) = ([0f32; 4], [0f32; 4]);
        for k in 0..m {
            let t = k as f64 * um + (layer.o[0] - x0 as f64);
            self.carry[k] = t.floor() as usize;
            fx[k] = (t - t.floor()) as f32;
            let v = k as f64 * um + layer.o[2];
            fz[k] = (v - v.floor()) as f32;
        }
        for t in 0..320 {
            let cell = stride * t as i32 + x0;
            let (i, j) = (perm(cell), perm(cell + 1));
            for (c, v) in [perm(i + iy), perm(j + iy), perm(i + iy + 1), perm(j + iy + 1)].into_iter().enumerate() {
                self.q[c * 320 + t] = v as u8;
            }
        }
        self.tab.clear();
        let sy = smooth(fy);
        // octaves 2 and 3 (`row`, one class): each corner's whole weighted term
        if m == 1 {
            let (sz, sx) = (smooth(fz[0]), smooth(fx[0]));
            for corner in 0..8 {
                let (dx, dy, dz) = ((corner & 1) as f32, ((corner >> 1) & 1) as f32, (corner >> 2) as f32);
                let wt = w * (if dx == 0.0 { 1.0 - sx } else { sx }) * (if dy == 0.0 { 1.0 - sy } else { sy }) * (if dz == 0.0 { 1.0 - sz } else { sz });
                self.tab.push(std::array::from_fn(|g| wt * (GRAD[g][0] * (fx[0] - dx) + GRAD[g][1] * (fy - dy) + GRAD[g][2] * (fz[0] - dz))));
            }
        }
        // octave 0's factored tables: a sample is the sum over dz of wz (A_dz + B_dz fz), A_dz
        // and B_dz the corners' constant and fz terms weighted in x and y; only the dz = 0
        // corners' tables (`band0` and `row_ab` read dz = 1 as the next lattice row's dz = 0:
        // A1 = A0' - B0', B1 = B0', so the coefficients of A0', B0' are sz and sz fz - sz);
        // octaves 0 and 1 (m = 4, 2)
        if m >= 2 {
            self.ktab.clear();
            self.gtab.clear();
            for &fx in &fx[..m] {
                let sx = smooth(fx);
                for corner in 0..4 {
                    let (dx, dy) = ((corner & 1) as f32, ((corner >> 1) & 1) as f32);
                    let wt = w * (if dx == 0.0 { 1.0 - sx } else { sx }) * (if dy == 0.0 { 1.0 - sy } else { sy });
                    self.ktab.push(std::array::from_fn(|g| wt * (GRAD[g][0] * (fx - dx) + GRAD[g][1] * (fy - dy))));
                    self.gtab.push(std::array::from_fn(|g| wt * GRAD[g][2]));
                }
            }
            for (k, &fz) in fz[..m].iter().enumerate() {
                let sz = smooth(fz);
                self.coef[k] = [1.0 - sz, (1.0 - sz) * fz, sz, sz * fz - sz];
            }
        }
        // the fixed-point copies: each entry rounded (twice over: `vpermw` reads 5 bits), the
        // coefficients in Q15 (1 just below it)
        let fix = |t: &[f32; 16]| -> [i16; 32] { std::array::from_fn(|i| (t[i & 15] * FX).round() as i16) };
        self.tabw.clear();
        self.tabw.extend(self.tab.iter().map(fix));
        self.ktw.clear();
        self.ktw.extend(self.ktab.iter().map(fix));
        self.gtw.clear();
        self.gtw.extend(self.gtab.iter().map(fix));
        self.coefw = self.coef.map(|c| c.map(|x| (x * 32768.0).round().clamp(-32768.0, 32767.0) as i16));
        self.bufw.resize(m * self.cells, 0);
        self.abw_iz = [i32::MIN; 2];
        self.buf.resize(m * self.cells, 0.0);
        self.iz = i32::MIN;
        self.ab_iz = [i32::MIN; 2];
    }

    /// The corner hashes of lattice row `iz` (0..256) for every cell a period row reads (`WD`:
    /// as u16, into `hw`).
    #[cfg(all(target_arch = "x86_64", target_feature = "avx512vbmi"))]
    fn hash_row<const WD: bool>(&mut self, iz: i32) {
        // the row right after the previous one: its dz = 0 corners are that row's dz = 1
        let next = self.iz >= 0 && ((self.iz + 1) & 255) == iz;
        if next {
            self.hz ^= 4;
        }
        // SAFETY: every load and store is within its Vec (q, h, hw: 320 per corner; p: 256)
        unsafe {
            let p = [0, 1, 2, 3].map(|k| _mm512_loadu_si512(self.p.as_ptr().add(64 * k) as *const _));
            for c in 0..4 {
                for dz in next as i32..2 {
                    let add = _mm512_set1_epi8((iz + dz) as u8 as i8);
                    let slot = ((c + 4 * dz as usize) ^ self.hz) * 320;
                    for b in 0..self.cells.div_ceil(64) + 1 {
                        let idx = _mm512_add_epi8(_mm512_loadu_si512(self.q.as_ptr().add(c * 320 + 64 * b) as *const _), add);
                        let (lo, hi) = (_mm512_permutex2var_epi8(p[0], idx, p[1]), _mm512_permutex2var_epi8(p[2], idx, p[3]));
                        let v = _mm512_mask_blend_epi8(_mm512_movepi8_mask(idx), lo, hi);
                        if WD {
                            let o = self.hw.as_mut_ptr().add(slot + 64 * b);
                            _mm512_storeu_si512(o as *mut _, _mm512_cvtepu8_epi16(_mm512_castsi512_si256(v)));
                            _mm512_storeu_si512(o.add(32) as *mut _, _mm512_cvtepu8_epi16(_mm512_extracti64x4_epi64::<1>(v)));
                            continue;
                        }
                        let o = self.h.as_mut_ptr().add(slot + 64 * b);
                        _mm512_storeu_si512(o as *mut _, _mm512_cvtepu8_epi32(_mm512_extracti32x4_epi32::<0>(v)));
                        _mm512_storeu_si512(o.add(16) as *mut _, _mm512_cvtepu8_epi32(_mm512_extracti32x4_epi32::<1>(v)));
                        _mm512_storeu_si512(o.add(32) as *mut _, _mm512_cvtepu8_epi32(_mm512_extracti32x4_epi32::<2>(v)));
                        _mm512_storeu_si512(o.add(48) as *mut _, _mm512_cvtepu8_epi32(_mm512_extracti32x4_epi32::<3>(v)));
                    }
                }
            }
        }
        self.iz = iz;
    }

    /// The x class `kx` of z class `kz` at the 16 cells from `t`: the sum of the 8 corners' terms.
    #[cfg(all(target_arch = "x86_64", target_feature = "avx512vbmi"))]
    #[inline(always)]
    fn cells16(&self, tab: &[__m512; 8], kx: usize, t: usize) -> __m512 {
        // SAFETY: t + carry + 16 <= cells + 17 <= 320 per corner
        unsafe {
            let h = self.h.as_ptr().add(t + self.carry[kx]);
            let term = |c: usize| _mm512_permutexvar_ps(_mm512_loadu_si512(h.add((c ^ self.hz) * 320) as *const _), tab[c]);
            _mm512_add_ps(_mm512_add_ps(_mm512_add_ps(term(0), term(1)), _mm512_add_ps(term(2), term(3))), _mm512_add_ps(_mm512_add_ps(term(4), term(5)), _mm512_add_ps(term(6), term(7))))
        }
    }

    /// The period row of grid row `z` into `buf` (octaves 2 and 3: one class, a sample a cell).
    #[cfg(all(target_arch = "x86_64", target_feature = "avx512vbmi"))]
    fn row(&mut self, z: usize) {
        let v = z as f64 * self.zm + self.zo;
        let iz = (v.floor() as i64 & 255) as i32;
        if iz != self.iz {
            self.hash_row::<false>(iz);
        }
        debug_assert_eq!(self.m, 1);
        // SAFETY: tab holds 8 tables; buf cells floats, written 16 at a time
        unsafe {
            let tabs: [__m512; 8] = std::array::from_fn(|c| _mm512_loadu_ps(self.tab[c].as_ptr()));
            let out = self.buf.as_mut_ptr();
            for t in (0..self.cells).step_by(16) {
                _mm512_storeu_ps(out.add(t), self.cells16(&tabs, 0, t));
            }
        }
    }
}

#[cfg(all(target_arch = "x86_64", target_feature = "avx512vbmi"))]
impl Cls {
    /// The hashes of lattice row `iz`'s dz = 0 corners for every cell a period row reads, into
    /// `h4` (stride 320; `WD`: as u16, into `h4w`).
    fn hash4<const WD: bool>(&mut self, iz: i32) {
        // SAFETY: every load and store is within its Vec (q, h4, h4w: 320 per corner; p: 256)
        unsafe {
            let p = [0, 1, 2, 3].map(|k| _mm512_loadu_si512(self.p.as_ptr().add(64 * k) as *const _));
            let add = _mm512_set1_epi8(iz as u8 as i8);
            for c in 0..4 {
                for b in 0..self.cells.div_ceil(64) + 1 {
                    let idx = _mm512_add_epi8(_mm512_loadu_si512(self.q.as_ptr().add(c * 320 + 64 * b) as *const _), add);
                    let (lo, hi) = (_mm512_permutex2var_epi8(p[0], idx, p[1]), _mm512_permutex2var_epi8(p[2], idx, p[3]));
                    let v = _mm512_mask_blend_epi8(_mm512_movepi8_mask(idx), lo, hi);
                    if WD {
                        let o = self.h4w.as_mut_ptr().add(c * 320 + 64 * b);
                        _mm512_storeu_si512(o as *mut _, _mm512_cvtepu8_epi16(_mm512_castsi512_si256(v)));
                        _mm512_storeu_si512(o.add(32) as *mut _, _mm512_cvtepu8_epi16(_mm512_extracti64x4_epi64::<1>(v)));
                        continue;
                    }
                    let o = self.h4.as_mut_ptr().add(c * 320 + 64 * b);
                    _mm512_storeu_si512(o as *mut _, _mm512_cvtepu8_epi32(_mm512_extracti32x4_epi32::<0>(v)));
                    _mm512_storeu_si512(o.add(16) as *mut _, _mm512_cvtepu8_epi32(_mm512_extracti32x4_epi32::<1>(v)));
                    _mm512_storeu_si512(o.add(32) as *mut _, _mm512_cvtepu8_epi32(_mm512_extracti32x4_epi32::<2>(v)));
                    _mm512_storeu_si512(o.add(48) as *mut _, _mm512_cvtepu8_epi32(_mm512_extracti32x4_epi32::<3>(v)));
                }
            }
        }
    }

    /// `ab16` in fixed point (`h4w`, the tables `ktw`, `gtw`) at the 32 cells from `t`.
    #[inline(always)]
    fn ab32(&self, kt: &[__m512i; 4], gt: &[__m512i; 4], kx: usize, t: usize) -> (__m512i, __m512i) {
        // SAFETY: t + carry + 32 <= 260 <= 320 per corner
        unsafe {
            let h = self.h4w.as_ptr().add(t + self.carry[kx]);
            let hv: [__m512i; 4] = std::array::from_fn(|c| _mm512_loadu_si512(h.add(c * 320) as *const _));
            let sum = |tab: &[__m512i; 4]| {
                let p = |c: usize| _mm512_permutexvar_epi16(hv[c], tab[c]);
                _mm512_add_epi16(_mm512_add_epi16(p(0), p(1)), _mm512_add_epi16(p(2), p(3)))
            };
            (sum(kt), sum(gt))
        }
    }

    /// The fixed-point tables of x class `kx` (`ktw`, `gtw`).
    #[inline(always)]
    fn tabsw(&self, kx: usize) -> ([__m512i; 4], [__m512i; 4]) {
        // SAFETY: ktw, gtw hold 4 tables of 32 a class
        unsafe { (std::array::from_fn(|c| _mm512_loadu_si512(self.ktw[kx * 4 + c].as_ptr() as *const _)), std::array::from_fn(|c| _mm512_loadu_si512(self.gtw[kx * 4 + c].as_ptr() as *const _))) }
    }

    /// `band0::<true>` in fixed point (`FX` steps a unit): the band's 4 rows plus `rest` (the 4
    /// rows' other octaves by x class, `restcw`) as below-`below` bits (`below` in steps, the
    /// guard added: `GUARD`), from the lattice rows' sums `abw` (as `ab`).
    fn band0w(&mut self, iz: i32, zs: [usize; 4], half: usize, rest: &[i16], below: i16, bits: &mut [[u64; 16]; 4]) {
        assert!(rest.len() == 4 * 512);
        let base = half * 2048;
        if self.abw_iz[half] != iz {
            // A0, B0 of this lattice row (the half's first band)
            self.hash4::<true>(iz);
            for kx in 0..4 {
                let (kt, gt) = self.tabsw(kx);
                for t in (0..256).step_by(32) {
                    let (a, b) = self.ab32(&kt, &gt, kx, t);
                    // SAFETY: abw holds 2 halves of 4 classes of (A, B) by 256 cells
                    unsafe {
                        _mm512_storeu_si512(self.abw.as_mut_ptr().add(base + kx * 512 + t) as *mut _, a);
                        _mm512_storeu_si512(self.abw.as_mut_ptr().add(base + kx * 512 + 256 + t) as *mut _, b);
                    }
                }
            }
        }
        let next = (iz + 1) & 255;
        self.hash4::<true>(next);
        *bits = [[0; 16]; 4];
        // SAFETY: abw as above; rest holds 4 rows of 4 classes by 128 cells (period 128)
        unsafe {
            let lim = _mm512_set1_epi16(below);
            for kx in 0..4 {
                let (kt, gt) = self.tabsw(kx);
                let co = zs.map(|z| self.coefw[z % 4].map(|x| _mm512_set1_epi16(x)));
                let dep = 0x1111_1111_1111_1111u64 << kx;
                for t in (0..256).step_by(32) {
                    let (pa, pb) = (self.abw.as_mut_ptr().add(base + kx * 512 + t), self.abw.as_mut_ptr().add(base + kx * 512 + 256 + t));
                    let (a0, b0) = (_mm512_loadu_si512(pa as *const _), _mm512_loadu_si512(pb as *const _));
                    let (a1, b1) = self.ab32(&kt, &gt, kx, t);
                    for (r, c) in co.iter().enumerate() {
                        let v = _mm512_add_epi16(_mm512_add_epi16(_mm512_mulhrs_epi16(c[0], a0), _mm512_mulhrs_epi16(c[1], b0)), _mm512_add_epi16(_mm512_mulhrs_epi16(c[2], a1), _mm512_mulhrs_epi16(c[3], b1)));
                        let s = _mm512_add_epi16(v, _mm512_loadu_si512(rest.as_ptr().add(r * 512 + kx * 128 + (t & 127)) as *const _));
                        let m = _mm512_cmplt_epi16_mask(s, lim) as u64;
                        bits[r][t / 16] |= _pdep_u64(m & 0xFFFF, dep);
                        bits[r][t / 16 + 1] |= _pdep_u64(m >> 16, dep);
                    }
                    _mm512_storeu_si512(pa as *mut _, a1);
                    _mm512_storeu_si512(pb as *mut _, b1);
                }
            }
        }
        self.abw_iz[half] = next;
    }

    /// `row_ab::<true>` in fixed point: octave 1's period row of grid row `z` by octave 0's x
    /// classes into `bufw`.
    fn row_abw(&mut self, z: usize) {
        let iz = ((z as f64 * self.zm + self.zo).floor() as i64 & 255) as i32;
        let next = (iz + 1) & 255;
        let fill = |s: &mut Self, slot: usize, row: i32| {
            s.hash4::<true>(row);
            for kx in 0..2 {
                let (kt, gt) = s.tabsw(kx);
                for t in (0..256).step_by(32) {
                    let (a, b) = s.ab32(&kt, &gt, kx, t);
                    // SAFETY: abw holds 2 slots of 4 classes of (A, B) by 256 cells
                    unsafe {
                        _mm512_storeu_si512(s.abw.as_mut_ptr().add(slot * 2048 + kx * 512 + t) as *mut _, a);
                        _mm512_storeu_si512(s.abw.as_mut_ptr().add(slot * 2048 + kx * 512 + 256 + t) as *mut _, b);
                    }
                }
            }
            s.abw_iz[slot] = row;
        };
        let cur = if self.abw_iz[0] == iz {
            0
        } else if self.abw_iz[1] == iz {
            1
        } else {
            fill(self, 0, iz);
            0
        };
        if self.abw_iz[1 - cur] != next {
            fill(self, 1 - cur, next);
        }
        let c = self.coefw[z % 2].map(|x| {
            // SAFETY: no preconditions
            unsafe { _mm512_set1_epi16(x) }
        });
        // SAFETY: abw as above; bufw holds 4 classes of 128 cells
        unsafe {
            let (p0, p1) = (self.abw.as_ptr().add(cur * 2048), self.abw.as_ptr().add((1 - cur) * 2048));
            let ld = |p: *const i16| _mm512_loadu_si512(p as *const _);
            let class = |kx: usize, t: usize| {
                let (a0, b0, a1, b1) = (ld(p0.add(kx * 512 + t)), ld(p0.add(kx * 512 + 256 + t)), ld(p1.add(kx * 512 + t)), ld(p1.add(kx * 512 + 256 + t)));
                _mm512_add_epi16(_mm512_add_epi16(_mm512_mulhrs_epi16(c[0], a0), _mm512_mulhrs_epi16(c[1], b0)), _mm512_add_epi16(_mm512_mulhrs_epi16(c[2], a1), _mm512_mulhrs_epi16(c[3], b1)))
            };
            let (ev, od) = (_mm512_loadu_si512(EVEN16.as_ptr() as *const _), _mm512_loadu_si512(ODD16.as_ptr() as *const _));
            let out = self.bufw.as_mut_ptr();
            for kx in 0..2 {
                for t in (0..256).step_by(64) {
                    let (a, b) = (class(kx, t), class(kx, t + 32));
                    _mm512_storeu_si512(out.add(kx * 128 + t / 2) as *mut _, _mm512_permutex2var_epi16(a, ev, b));
                    _mm512_storeu_si512(out.add((kx + 2) * 128 + t / 2) as *mut _, _mm512_permutex2var_epi16(a, od, b));
                }
            }
        }
    }

    /// `band0w` on the 1,024-block grid (`pretest`): octave 0's x classes 0 and 2 (the even
    /// samples) of lattice row `iz`'s grid rows `zs` (two of its 4, both even), plus `rest`
    /// (octave 1 alone at those classes: 2 rows of 2 classes by 128 cells, `row_abw1`), as
    /// below-`below` bits of the 512-cell rows (8 words; class 2 k at cell j is coarse cell
    /// 2 j + k), for the torus half `half` (`abw`'s slots, classes 0 and 2 only).
    fn band0c(&mut self, iz: i32, zs: [usize; 2], half: usize, rest: &[i16], below: i16, bits: &mut [[u64; 8]; 2]) {
        assert!(rest.len() == 2 * 256);
        let base = half * 2048;
        if self.abw_iz[half] != iz {
            self.hash4::<true>(iz);
            for kx in [0, 2] {
                let (kt, gt) = self.tabsw(kx);
                for t in (0..256).step_by(32) {
                    let (a, b) = self.ab32(&kt, &gt, kx, t);
                    // SAFETY: abw holds 2 halves of 4 classes of (A, B) by 256 cells
                    unsafe {
                        _mm512_storeu_si512(self.abw.as_mut_ptr().add(base + kx * 512 + t) as *mut _, a);
                        _mm512_storeu_si512(self.abw.as_mut_ptr().add(base + kx * 512 + 256 + t) as *mut _, b);
                    }
                }
            }
        }
        let next = (iz + 1) & 255;
        self.hash4::<true>(next);
        *bits = [[0; 8]; 2];
        // SAFETY: abw as above; rest holds 2 rows of 2 classes by 128 cells (period 128)
        unsafe {
            let lim = _mm512_set1_epi16(below);
            for (ci, kx) in [0usize, 2].into_iter().enumerate() {
                let (kt, gt) = self.tabsw(kx);
                let co = zs.map(|z| self.coefw[z % 4].map(|x| _mm512_set1_epi16(x)));
                let dep = 0x5555_5555_5555_5555u64 << ci;
                for t in (0..256).step_by(32) {
                    let (pa, pb) = (self.abw.as_mut_ptr().add(base + kx * 512 + t), self.abw.as_mut_ptr().add(base + kx * 512 + 256 + t));
                    let (a0, b0) = (_mm512_loadu_si512(pa as *const _), _mm512_loadu_si512(pb as *const _));
                    let (a1, b1) = self.ab32(&kt, &gt, kx, t);
                    for (r, c) in co.iter().enumerate() {
                        let v = _mm512_add_epi16(_mm512_add_epi16(_mm512_mulhrs_epi16(c[0], a0), _mm512_mulhrs_epi16(c[1], b0)), _mm512_add_epi16(_mm512_mulhrs_epi16(c[2], a1), _mm512_mulhrs_epi16(c[3], b1)));
                        let s = _mm512_add_epi16(v, _mm512_loadu_si512(rest.as_ptr().add(r * 256 + ci * 128 + (t & 127)) as *const _));
                        bits[r][t / 32] |= _pdep_u64(_mm512_cmplt_epi16_mask(s, lim) as u64, dep);
                    }
                    _mm512_storeu_si512(pa as *mut _, a1);
                    _mm512_storeu_si512(pb as *mut _, b1);
                }
            }
        }
        self.abw_iz[half] = next;
    }

    /// `band0c`'s samples as values (fixed point, FX steps a unit; the guard is the caller's) into
    /// `rows` (its 2 rows, the coarse cells in order: class 2 k at cell j is coarse cell 2 j + k;
    /// `coarse_store`).
    fn band0cv(&mut self, iz: i32, zs: [usize; 2], half: usize, rest: &[i16], rows: &mut [[i16; 512]; 2]) {
        assert!(rest.len() == 2 * 256);
        let base = half * 2048;
        if self.abw_iz[half] != iz {
            self.hash4::<true>(iz);
            for kx in [0, 2] {
                let (kt, gt) = self.tabsw(kx);
                for t in (0..256).step_by(32) {
                    let (a, b) = self.ab32(&kt, &gt, kx, t);
                    // SAFETY: abw holds 2 halves of 4 classes of (A, B) by 256 cells
                    unsafe {
                        _mm512_storeu_si512(self.abw.as_mut_ptr().add(base + kx * 512 + t) as *mut _, a);
                        _mm512_storeu_si512(self.abw.as_mut_ptr().add(base + kx * 512 + 256 + t) as *mut _, b);
                    }
                }
            }
        }
        let next = (iz + 1) & 255;
        self.hash4::<true>(next);
        // SAFETY: abw as above; rest holds 2 rows of 2 classes by 128 cells (period 128); each row
        // of `rows` is written 64 at a time from 2 t
        unsafe {
            let (lo, hi) = (_mm512_loadu_si512(INTER_LO16.as_ptr() as *const _), _mm512_loadu_si512(INTER_HI16.as_ptr() as *const _));
            let tabs = [self.tabsw(0), self.tabsw(2)];
            let co = zs.map(|z| self.coefw[z % 4].map(|x| _mm512_set1_epi16(x)));
            for t in (0..256).step_by(32) {
                let mut s = [[_mm512_setzero_si512(); 2]; 2];
                for (ci, kx) in [0usize, 2].into_iter().enumerate() {
                    let (kt, gt) = &tabs[ci];
                    let (pa, pb) = (self.abw.as_mut_ptr().add(base + kx * 512 + t), self.abw.as_mut_ptr().add(base + kx * 512 + 256 + t));
                    let (a0, b0) = (_mm512_loadu_si512(pa as *const _), _mm512_loadu_si512(pb as *const _));
                    let (a1, b1) = self.ab32(kt, gt, kx, t);
                    for (r, c) in co.iter().enumerate() {
                        let v = _mm512_add_epi16(_mm512_add_epi16(_mm512_mulhrs_epi16(c[0], a0), _mm512_mulhrs_epi16(c[1], b0)), _mm512_add_epi16(_mm512_mulhrs_epi16(c[2], a1), _mm512_mulhrs_epi16(c[3], b1)));
                        s[r][ci] = _mm512_add_epi16(v, _mm512_loadu_si512(rest.as_ptr().add(r * 256 + ci * 128 + (t & 127)) as *const _));
                    }
                    _mm512_storeu_si512(pa as *mut _, a1);
                    _mm512_storeu_si512(pb as *mut _, b1);
                }
                for (r, row) in rows.iter_mut().enumerate() {
                    let p = row.as_mut_ptr().add(2 * t);
                    _mm512_storeu_si512(p as *mut _, _mm512_permutex2var_epi16(s[r][0], lo, s[r][1]));
                    _mm512_storeu_si512(p.add(32) as *mut _, _mm512_permutex2var_epi16(s[r][0], hi, s[r][1]));
                }
            }
        }
        self.abw_iz[half] = next;
    }

    /// Octave 1's row of an even grid row `z` on the 1,024-block grid (`pretest`): its x class 0
    /// alone (the even samples), split into even and odd cells (octave 0's classes 0 and 2) into
    /// `out` (2 classes by 128 cells); its slots hold class 0 only.
    fn row_abw1(&mut self, z: usize, out: &mut [i16]) {
        assert!(out.len() == 256);
        let iz = ((z as f64 * self.zm + self.zo).floor() as i64 & 255) as i32;
        let next = (iz + 1) & 255;
        let fill = |s: &mut Self, slot: usize, row: i32| {
            s.hash4::<true>(row);
            let (kt, gt) = s.tabsw(0);
            for t in (0..256).step_by(32) {
                let (a, b) = s.ab32(&kt, &gt, 0, t);
                // SAFETY: abw holds 2 slots of 4 classes of (A, B) by 256 cells
                unsafe {
                    _mm512_storeu_si512(s.abw.as_mut_ptr().add(slot * 2048 + t) as *mut _, a);
                    _mm512_storeu_si512(s.abw.as_mut_ptr().add(slot * 2048 + 256 + t) as *mut _, b);
                }
            }
            s.abw_iz[slot] = row;
        };
        let cur = if self.abw_iz[0] == iz {
            0
        } else if self.abw_iz[1] == iz {
            1
        } else {
            fill(self, 0, iz);
            0
        };
        if self.abw_iz[1 - cur] != next {
            fill(self, 1 - cur, next);
        }
        let c = self.coefw[z % 2].map(|x| {
            // SAFETY: no preconditions
            unsafe { _mm512_set1_epi16(x) }
        });
        // SAFETY: abw as above; out holds 2 classes of 128 cells
        unsafe {
            let (p0, p1) = (self.abw.as_ptr().add(cur * 2048), self.abw.as_ptr().add((1 - cur) * 2048));
            let ld = |p: *const i16| _mm512_loadu_si512(p as *const _);
            let class = |t: usize| _mm512_add_epi16(_mm512_add_epi16(_mm512_mulhrs_epi16(c[0], ld(p0.add(t))), _mm512_mulhrs_epi16(c[1], ld(p0.add(256 + t)))), _mm512_add_epi16(_mm512_mulhrs_epi16(c[2], ld(p1.add(t))), _mm512_mulhrs_epi16(c[3], ld(p1.add(256 + t)))));
            let (ev, od) = (_mm512_loadu_si512(EVEN16.as_ptr() as *const _), _mm512_loadu_si512(ODD16.as_ptr() as *const _));
            for t in (0..256).step_by(64) {
                let (a, b) = (class(t), class(t + 32));
                _mm512_storeu_si512(out.as_mut_ptr().add(t / 2) as *mut _, _mm512_permutex2var_epi16(a, ev, b));
                _mm512_storeu_si512(out.as_mut_ptr().add(128 + t / 2) as *mut _, _mm512_permutex2var_epi16(a, od, b));
            }
        }
    }

    /// `row` in fixed point (`hw`, `tabw`): octave 2 or 3's period row of grid row `z` into
    /// `bufw`.
    fn roww(&mut self, z: usize) {
        let v = z as f64 * self.zm + self.zo;
        let iz = (v.floor() as i64 & 255) as i32;
        if iz != self.iz {
            self.hash_row::<true>(iz);
        }
        // SAFETY: tabw holds 8 tables of 32; hw 8 corners of 320; bufw cells, written 32 at a time
        unsafe {
            let tab: [__m512i; 8] = std::array::from_fn(|c| _mm512_loadu_si512(self.tabw[c].as_ptr() as *const _));
            let h = self.hw.as_ptr().add(self.carry[0]);
            let out = self.bufw.as_mut_ptr();
            for t in (0..self.cells).step_by(32) {
                let term = |c: usize| _mm512_permutexvar_epi16(_mm512_loadu_si512(h.add((c ^ self.hz) * 320 + t) as *const _), tab[c]);
                let v = _mm512_add_epi16(_mm512_add_epi16(_mm512_add_epi16(term(0), term(1)), _mm512_add_epi16(term(2), term(3))), _mm512_add_epi16(_mm512_add_epi16(term(4), term(5)), _mm512_add_epi16(term(6), term(7))));
                _mm512_storeu_si512(out.add(t) as *mut _, v);
            }
        }
    }

    /// The sums A, B of x class `kx` at the 16 cells from `t` over `h4`'s dz = 0 corners: their
    /// constant and fz terms.
    #[inline(always)]
    fn ab16(&self, kt: &[__m512; 4], gt: &[__m512; 4], kx: usize, t: usize) -> (__m512, __m512) {
        // SAFETY: t + carry + 16 <= 257 <= 320 per corner
        unsafe {
            let h = self.h4.as_ptr().add(t + self.carry[kx]);
            let hv: [__m512i; 4] = std::array::from_fn(|c| _mm512_loadu_si512(h.add(c * 320) as *const _));
            let sum = |tab: &[__m512; 4]| {
                let p = |c: usize| _mm512_permutexvar_ps(hv[c], tab[c]);
                _mm512_add_ps(_mm512_add_ps(p(0), p(1)), _mm512_add_ps(p(2), p(3)))
            };
            (sum(kt), sum(gt))
        }
    }

    /// Octave 0's 4 grid rows `zs` of lattice row `iz`, for the torus half `half`: into `cbuf`
    /// (row r, x class k: 256 cells at (4 r + k) 256), or with `BITS` plus `rest` (the 4 rows'
    /// other octaves by x class, `restc_row`) as below-`below` bits alone (`bits`: a row's 16
    /// words, sample 4 j + k at bit 4 j + k of word j / 16): the sums and compares of
    /// `band_row` in the same order, with no interleave and no row kept (the first torus's main
    /// pass, `ccl_row::<false>`). A sample is c0 A0 + c1 B0 + c2 A1 + c3 B1,
    /// the sums of the dz = 0 and dz = 1 corners' constant and fz terms; a lattice row's dz = 1
    /// corners are the next one's dz = 0 corners with the same tables, the constant ones less
    /// the fz ones (A1 = A0' - B0', B1 = B0'), so a band makes only the next row's A0', B0'
    /// (`ab`, kept for the half's next band) and reads them with c2 and c3 - c2.
    #[allow(clippy::too_many_arguments)]
    fn band0<const BITS: bool>(&mut self, iz: i32, zs: [usize; 4], half: usize, rest: &[f32], below: f32, bits: &mut [[u64; 16]; 4]) {
        let base = half * 2048;
        let tabs = |s: &Self, kx: usize| -> ([__m512; 4], [__m512; 4]) {
            // SAFETY: ktab, gtab hold 4 tables a class
            unsafe { (std::array::from_fn(|c| _mm512_loadu_ps(s.ktab[kx * 4 + c].as_ptr())), std::array::from_fn(|c| _mm512_loadu_ps(s.gtab[kx * 4 + c].as_ptr()))) }
        };
        if self.ab_iz[half] != iz {
            // A0, B0 of this lattice row (the half's first band)
            self.hash4::<false>(iz);
            for kx in 0..4 {
                let (kt, gt) = tabs(self, kx);
                for t in (0..256).step_by(16) {
                    let (a, b) = self.ab16(&kt, &gt, kx, t);
                    // SAFETY: ab holds 2 halves of 4 classes of (A, B) by 256 cells
                    unsafe {
                        _mm512_storeu_ps(self.ab.as_mut_ptr().add(base + kx * 512 + t), a);
                        _mm512_storeu_ps(self.ab.as_mut_ptr().add(base + kx * 512 + 256 + t), b);
                    }
                }
            }
        }
        let next = (iz + 1) & 255;
        self.hash4::<false>(next);
        if BITS {
            assert!(rest.len() == 4 * 512);
            *bits = [[0; 16]; 4];
        }
        // SAFETY: ab as above; cbuf holds 16 rows of 256; rest (BITS) 4 rows of 4 classes by 128
        // cells (period 128: octave 0's cell j + 128 is 512 samples on)
        unsafe {
            let lim = _mm512_set1_ps(below);
            for kx in 0..4 {
                let (kt, gt) = tabs(self, kx);
                let co = zs.map(|z| self.coef[z % 4]);
                let dep = 0x1111_1111_1111_1111u64 << kx;
                for t in (0..256).step_by(16) {
                    let (pa, pb) = (self.ab.as_mut_ptr().add(base + kx * 512 + t), self.ab.as_mut_ptr().add(base + kx * 512 + 256 + t));
                    let (a0, b0) = (_mm512_loadu_ps(pa), _mm512_loadu_ps(pb));
                    let (a1, b1) = self.ab16(&kt, &gt, kx, t);
                    for (r, c) in co.iter().enumerate() {
                        let v = _mm512_mul_ps(_mm512_set1_ps(c[0]), a0);
                        let v = _mm512_fmadd_ps(_mm512_set1_ps(c[1]), b0, v);
                        let v = _mm512_fmadd_ps(_mm512_set1_ps(c[2]), a1, v);
                        let v = _mm512_fmadd_ps(_mm512_set1_ps(c[3]), b1, v);
                        if BITS {
                            let s = _mm512_add_ps(v, _mm512_loadu_ps(rest.as_ptr().add(r * 512 + kx * 128 + (t & 127))));
                            bits[r][t / 16] |= _pdep_u64(_mm512_cmp_ps_mask::<_CMP_LT_OQ>(s, lim) as u64, dep);
                        } else {
                            _mm512_storeu_ps(self.cbuf.as_mut_ptr().add((r * 4 + kx) * 256 + t), v);
                        }
                    }
                    _mm512_storeu_ps(pa, a1);
                    _mm512_storeu_ps(pb, b1);
                }
            }
        }
        self.ab_iz[half] = next;
    }

    /// Octave 1's (m = 2) period row of grid row `z` into `buf` (sample 2 j + k: class k at cell
    /// j; with `CLS` by octave 0's x classes, sample 4 j + k at k 128 + j: octave 1's class k & 1
    /// at cell 2 j + (k >> 1), its even and odd cells) as `band0` makes octave 0's: the sum of
    /// c0 A0, c1 B0, c2 A0' and c3 B0' from the sums of the row's lattice row and the next, kept
    /// in two slots of `ab` (rows `ab_iz`) as z steps.
    fn row_ab<const CLS: bool>(&mut self, z: usize) {
        let iz = ((z as f64 * self.zm + self.zo).floor() as i64 & 255) as i32;
        let next = (iz + 1) & 255;
        let fill = |s: &mut Self, slot: usize, row: i32| {
            s.hash4::<false>(row);
            for kx in 0..2 {
                // SAFETY: ktab, gtab hold 4 tables a class; ab holds 2 slots of 4 classes of
                // (A, B) by 256 cells
                unsafe {
                    let kt: [__m512; 4] = std::array::from_fn(|c| _mm512_loadu_ps(s.ktab[kx * 4 + c].as_ptr()));
                    let gt: [__m512; 4] = std::array::from_fn(|c| _mm512_loadu_ps(s.gtab[kx * 4 + c].as_ptr()));
                    for t in (0..256).step_by(16) {
                        let (a, b) = s.ab16(&kt, &gt, kx, t);
                        _mm512_storeu_ps(s.ab.as_mut_ptr().add(slot * 2048 + kx * 512 + t), a);
                        _mm512_storeu_ps(s.ab.as_mut_ptr().add(slot * 2048 + kx * 512 + 256 + t), b);
                    }
                }
            }
            s.ab_iz[slot] = row;
        };
        let cur = match self.ab_iz {
            [r, _] if r == iz => 0,
            [_, r] if r == iz => 1,
            _ => {
                fill(self, 0, iz);
                0
            }
        };
        if self.ab_iz[1 - cur] != next {
            fill(self, 1 - cur, next);
        }
        let c = self.coef[z % 2];
        // SAFETY: ab as above; buf holds 2 cells floats (256 cells), written 32 at a time
        unsafe {
            let i2 = (_mm512_setr_epi32(0, 16, 1, 17, 2, 18, 3, 19, 4, 20, 5, 21, 6, 22, 7, 23), _mm512_setr_epi32(8, 24, 9, 25, 10, 26, 11, 27, 12, 28, 13, 29, 14, 30, 15, 31));
            let (p0, p1) = (self.ab.as_ptr().add(cur * 2048), self.ab.as_ptr().add((1 - cur) * 2048));
            let cv = c.map(|x| _mm512_set1_ps(x));
            let class = |kx: usize, t: usize| {
                let v = _mm512_mul_ps(cv[0], _mm512_loadu_ps(p0.add(kx * 512 + t)));
                let v = _mm512_fmadd_ps(cv[1], _mm512_loadu_ps(p0.add(kx * 512 + 256 + t)), v);
                let v = _mm512_fmadd_ps(cv[2], _mm512_loadu_ps(p1.add(kx * 512 + t)), v);
                _mm512_fmadd_ps(cv[3], _mm512_loadu_ps(p1.add(kx * 512 + 256 + t)), v)
            };
            let out = self.buf.as_mut_ptr();
            if CLS {
                let (ev, od) = (_mm512_setr_epi32(0, 2, 4, 6, 8, 10, 12, 14, 16, 18, 20, 22, 24, 26, 28, 30), _mm512_setr_epi32(1, 3, 5, 7, 9, 11, 13, 15, 17, 19, 21, 23, 25, 27, 29, 31));
                for kx in 0..2 {
                    for t in (0..256).step_by(32) {
                        let (a, b) = (class(kx, t), class(kx, t + 16));
                        _mm512_storeu_ps(out.add(kx * 128 + t / 2), _mm512_permutex2var_ps(a, ev, b));
                        _mm512_storeu_ps(out.add((kx + 2) * 128 + t / 2), _mm512_permutex2var_ps(a, od, b));
                    }
                }
                return;
            }
            for t in (0..256).step_by(16) {
                let (a, b) = (class(0, t), class(1, t));
                _mm512_storeu_ps(out.add(2 * t), _mm512_permutex2var_ps(a, i2.0, b));
                _mm512_storeu_ps(out.add(2 * t + 16), _mm512_permutex2var_ps(a, i2.1, b));
            }
        }
    }
}

/// `src` (whole steps of 64 samples) by octave 0's x classes into `dst`: sample 4 j + k to
/// `dst[k n / 4 + j]` (the octave tiles of the first torus's main pass, `restc_row`).
#[cfg(all(target_arch = "x86_64", target_feature = "avx512vbmi"))]
fn deint4(src: &[f32], dst: &mut [f32]) {
    let n = src.len();
    assert!(n.is_multiple_of(64) && dst.len() == n);
    // SAFETY: the lengths above
    unsafe {
        let (ev, od) = (_mm512_setr_epi32(0, 2, 4, 6, 8, 10, 12, 14, 16, 18, 20, 22, 24, 26, 28, 30), _mm512_setr_epi32(1, 3, 5, 7, 9, 11, 13, 15, 17, 19, 21, 23, 25, 27, 29, 31));
        for c in (0..n).step_by(64) {
            let [v0, v1, v2, v3] = [0, 1, 2, 3].map(|i| _mm512_loadu_ps(src.as_ptr().add(c + 16 * i)));
            let (e01, o01, e23, o23) = (_mm512_permutex2var_ps(v0, ev, v1), _mm512_permutex2var_ps(v0, od, v1), _mm512_permutex2var_ps(v2, ev, v3), _mm512_permutex2var_ps(v2, od, v3));
            let (q, j, p) = (n / 4, c / 4, dst.as_mut_ptr());
            _mm512_storeu_ps(p.add(j), _mm512_permutex2var_ps(e01, ev, e23));
            _mm512_storeu_ps(p.add(q + j), _mm512_permutex2var_ps(o01, ev, o23));
            _mm512_storeu_ps(p.add(2 * q + j), _mm512_permutex2var_ps(e01, od, e23));
            _mm512_storeu_ps(p.add(3 * q + j), _mm512_permutex2var_ps(o01, od, o23));
        }
    }
}

/// `rest_row` by octave 0's x classes: octave 1's row (`row_ab::<true>`) plus octaves 2 and 3's
/// tile rows (`deint4`: 4 classes of 64 and 32 cells) into `rest` (4 classes of 128 cells, the
/// samples' period 512), the same sums in the same order.
#[cfg(all(target_arch = "x86_64", target_feature = "avx512vbmi"))]
fn restc_row(o1: &[f32], t2: &[f32], t3: &[f32], rest: &mut [f32]) {
    assert!(o1.len() == 512 && t2.len() == 256 && t3.len() == 128 && rest.len() == 512);
    // SAFETY: the lengths above; every index below is masked into its class
    unsafe {
        for k in 0..4 {
            for j in (0..128).step_by(16) {
                let v = _mm512_add_ps(_mm512_loadu_ps(o1.as_ptr().add(k * 128 + j)), _mm512_add_ps(_mm512_loadu_ps(t2.as_ptr().add(k * 64 + (j & 63))), _mm512_loadu_ps(t3.as_ptr().add(k * 32 + (j & 31)))));
                _mm512_storeu_ps(rest.as_mut_ptr().add(k * 128 + j), v);
            }
        }
    }
}

/// The even and odd lanes of two vectors of 32 (`_mm512_permutex2var_epi16`).
#[cfg(all(target_arch = "x86_64", target_feature = "avx512vbmi"))]
static EVEN16: [u16; 32] = {
    let mut a = [0; 32];
    let mut i = 0;
    while i < 32 {
        a[i] = 2 * i as u16;
        i += 1;
    }
    a
};
#[cfg(all(target_arch = "x86_64", target_feature = "avx512vbmi"))]
static ODD16: [u16; 32] = {
    let mut a = [0; 32];
    let mut i = 0;
    while i < 32 {
        a[i] = 2 * i as u16 + 1;
        i += 1;
    }
    a
};

/// Two vectors of 32 interleaved (`_mm512_permutex2var_epi16`: lane 2 m of the low half is the
/// first's lane m, lane 2 m + 1 the second's; the high half from lane 16).
#[cfg(all(target_arch = "x86_64", target_feature = "avx512vbmi"))]
static INTER_LO16: [u16; 32] = {
    let mut a = [0; 32];
    let mut i = 0;
    while i < 16 {
        a[2 * i] = i as u16;
        a[2 * i + 1] = 32 + i as u16;
        i += 1;
    }
    a
};
#[cfg(all(target_arch = "x86_64", target_feature = "avx512vbmi"))]
static INTER_HI16: [u16; 32] = {
    let mut a = [0; 32];
    let mut i = 0;
    while i < 16 {
        a[2 * i] = 16 + i as u16;
        a[2 * i + 1] = 48 + i as u16;
        i += 1;
    }
    a
};

/// `deint4` in fixed point: `src` (whole steps of 128 samples) by octave 0's x classes into
/// `dst` (sample 4 j + k to `dst[k n / 4 + j]`).
#[cfg(all(target_arch = "x86_64", target_feature = "avx512vbmi"))]
fn deint4w(src: &[i16], dst: &mut [i16]) {
    let n = src.len();
    assert!(n.is_multiple_of(128) && dst.len() == n);
    // SAFETY: the lengths above
    unsafe {
        let (ev, od) = (_mm512_loadu_si512(EVEN16.as_ptr() as *const _), _mm512_loadu_si512(ODD16.as_ptr() as *const _));
        for c in (0..n).step_by(128) {
            let [v0, v1, v2, v3] = [0, 1, 2, 3].map(|i| _mm512_loadu_si512(src.as_ptr().add(c + 32 * i) as *const _));
            let (e01, o01, e23, o23) = (_mm512_permutex2var_epi16(v0, ev, v1), _mm512_permutex2var_epi16(v0, od, v1), _mm512_permutex2var_epi16(v2, ev, v3), _mm512_permutex2var_epi16(v2, od, v3));
            let (q, j, p) = (n / 4, c / 4, dst.as_mut_ptr());
            _mm512_storeu_si512(p.add(j) as *mut _, _mm512_permutex2var_epi16(e01, ev, e23));
            _mm512_storeu_si512(p.add(q + j) as *mut _, _mm512_permutex2var_epi16(o01, ev, o23));
            _mm512_storeu_si512(p.add(2 * q + j) as *mut _, _mm512_permutex2var_epi16(e01, od, e23));
            _mm512_storeu_si512(p.add(3 * q + j) as *mut _, _mm512_permutex2var_epi16(o01, od, o23));
        }
    }
}

/// `restc_row` in fixed point.
#[cfg(all(target_arch = "x86_64", target_feature = "avx512vbmi"))]
fn restcw(o1: &[i16], t2: &[i16], t3: &[i16], rest: &mut [i16]) {
    assert!(o1.len() == 512 && t2.len() == 256 && t3.len() == 128 && rest.len() == 512);
    // SAFETY: the lengths above; every index below is masked into its class
    unsafe {
        let ld = |p: *const i16| _mm512_loadu_si512(p as *const _);
        for k in 0..4 {
            for j in (0..128).step_by(32) {
                let v = _mm512_add_epi16(ld(o1.as_ptr().add(k * 128 + j)), _mm512_add_epi16(ld(t2.as_ptr().add(k * 64 + (j & 63))), ld(t3.as_ptr().add(k * 32))));
                _mm512_storeu_si512(rest.as_mut_ptr().add(k * 128 + j) as *mut _, v);
            }
        }
    }
}

/// Row r of octave 0's band (`cbuf`, its x classes interleaved: sample 4 j + k is class k at
/// cell j) plus `rest`, the other octaves' sum (period 512), into `row`, its fixed-point store
/// (streamed into the 32-byte aligned `d`) and its below-`below` bits (`bits`: each step of 16
/// cells makes one 64-bit word), so the row is not read back for either.
#[cfg(all(target_arch = "x86_64", target_feature = "avx512vbmi"))]
fn band_row<const STORE: bool>(cbuf: &[f32], r: usize, rest: &[f32], row: &mut [f32], below: f32, bits: &mut [u64], d: &mut [i16]) {
    assert!(cbuf.len() >= 16 * 256 && rest.len() == 512 && row.len() == 1024 && bits.len() == 16 && d.len() == 1024 && (d.as_ptr() as usize).is_multiple_of(32));
    // SAFETY: the lengths and alignment above; every index below is masked into its row
    unsafe {
        let i2 = (_mm512_setr_epi32(0, 16, 1, 17, 2, 18, 3, 19, 4, 20, 5, 21, 6, 22, 7, 23), _mm512_setr_epi32(8, 24, 9, 25, 10, 26, 11, 27, 12, 28, 13, 29, 14, 30, 15, 31));
        let i4 = (_mm512_setr_epi64(0, 8, 1, 9, 2, 10, 3, 11), _mm512_setr_epi64(4, 12, 5, 13, 6, 14, 7, 15));
        let (lim, q) = (_mm512_set1_ps(below), _mm512_set1_ps(Q));
        let c = cbuf.as_ptr().add(r * 4 * 256);
        for t in (0..256).step_by(16) {
            let [a, b, cc, dd] = [0, 1, 2, 3].map(|k| _mm512_loadu_ps(c.add(k * 256 + t)));
            let (ab0, ab1) = (_mm512_castps_pd(_mm512_permutex2var_ps(a, i2.0, b)), _mm512_castps_pd(_mm512_permutex2var_ps(a, i2.1, b)));
            let (cd0, cd1) = (_mm512_castps_pd(_mm512_permutex2var_ps(cc, i2.0, dd)), _mm512_castps_pd(_mm512_permutex2var_ps(cc, i2.1, dd)));
            let v = [
                _mm512_permutex2var_pd(ab0, i4.0, cd0),
                _mm512_permutex2var_pd(ab0, i4.1, cd0),
                _mm512_permutex2var_pd(ab1, i4.0, cd1),
                _mm512_permutex2var_pd(ab1, i4.1, cd1),
            ];
            let mut m = 0u64;
            for (j, v) in v.into_iter().enumerate() {
                let x = 4 * t + 16 * j;
                let s = _mm512_add_ps(_mm512_castpd_ps(v), _mm512_loadu_ps(rest.as_ptr().add(x & 511)));
                _mm512_storeu_ps(row.as_mut_ptr().add(x), s);
                m |= (_mm512_cmp_ps_mask::<_CMP_LT_OQ>(s, lim) as u64) << (16 * j);
                if STORE {
                    _mm256_stream_si256(d.as_mut_ptr().add(x) as *mut _, _mm512_cvtsepi32_epi16(_mm512_cvtps_epi32(_mm512_mul_ps(s, q))));
                }
            }
            bits[t / 16] = m;
        }
    }
}

/// Octave 1's period row (512) plus octaves 2 and 3's tile rows (256, 128) into `rest`.
#[cfg(all(target_arch = "x86_64", target_feature = "avx512vbmi"))]
fn rest_row(o1: &[f32], t2: &[f32], t3: &[f32], rest: &mut [f32]) {
    assert!(o1.len() == 512 && t2.len() == 256 && t3.len() == 128 && rest.len() == 512);
    // SAFETY: the lengths above; every index below is masked into its row
    unsafe {
        for x in (0..512).step_by(16) {
            let v = _mm512_add_ps(_mm512_loadu_ps(o1.as_ptr().add(x)), _mm512_add_ps(_mm512_loadu_ps(t2.as_ptr().add(x & 255)), _mm512_loadu_ps(t3.as_ptr().add(x & 127))));
            _mm512_storeu_ps(rest.as_mut_ptr().add(x), v);
        }
    }
}

/// The time stamp counter.
#[inline(always)]
pub fn tick() -> u64 {
    // SAFETY: rdtsc has no preconditions
    unsafe { core::arch::x86_64::_rdtsc() }
}

/// The stored tori are fixed point, Q steps a unit (`q`, `dq`): half the bytes of f32 for a
/// precision of 1.2e-4, far below every bound the scan compares with.
const Q: f32 = 8192.0;

/// The fixed-point noise of the passes for the basins' areas alone (`Cls::band0w`): FX steps a
/// unit (a torus is at most 1.8 in size, so no sum leaves i16), and GUARD steps more than a
/// sample's fixed-point value can sit above its f32 value: a table entry 1/2 step, a sum of 4
/// entries 2, a Q15 product c A at most 2 |c| + 0.9 (A's error, the coefficient's rounding 0.4,
/// the product's 1/2), a row's 4 products 7.5 (the 4 coefficients' sizes sum to at most 2),
/// octave 1's the same, octaves 2 and 3's 8 entries 4 each: 23 in all. A pass compares with its
/// bound GUARD steps up, so its below-bound cells hold every one of f32's (at 0 the tests' worlds
/// already miss some; at 8 none do).
const FX: f32 = 8192.0;
const GUARD: i32 = 24;

fn q(x: f32) -> i16 {
    (x * Q).round() as i16
}

fn dq(x: i16) -> f32 {
    x as f32 * (1.0 / Q)
}

/// The fixed-point bound for `below_bits16`: q(v) < qbound(b) exactly when dq(q(v)) < b.
fn qbound(b: f32) -> i16 {
    (b * Q).ceil() as i16
}

/// A stored torus (fixed point, `Q` steps a unit), its rows 64-byte aligned for streaming
/// stores (`band_row`: a store is read later, if at all, from memory, so caching it would only
/// evict the noise's tables and cost a read first).
#[derive(Default)]
struct Tor {
    buf: Vec<i16>,
    off: usize,
}

impl Tor {
    fn alloc(&mut self) {
        if self.buf.len() < DN * DN + 32 {
            self.buf = vec![0; DN * DN + 32];
            self.off = ((64 - (self.buf.as_ptr() as usize & 63)) & 63) / 2;
        }
    }
}

impl std::ops::Deref for Tor {
    type Target = [i16];
    fn deref(&self) -> &[i16] {
        &self.buf[self.off..self.off + DN * DN]
    }
}

impl std::ops::DerefMut for Tor {
    fn deref_mut(&mut self) -> &mut [i16] {
        let o = self.off;
        &mut self.buf[o..o + DN * DN]
    }
}

/// The cells of 64 fixed-point values below `t` as bits.
fn below_bits16(chunk: &[i16; 64], t: i16) -> u64 {
    #[cfg(all(target_arch = "x86_64", target_feature = "avx512bw"))]
    // SAFETY: AVX-512BW is enabled; the two loads read chunk[0..64]
    unsafe {
        use std::arch::x86_64::*;
        let (tv, p) = (_mm512_set1_epi16(t), chunk.as_ptr());
        let a = _mm512_cmplt_epi16_mask(_mm512_loadu_si512(p as *const _), tv) as u64;
        let b = _mm512_cmplt_epi16_mask(_mm512_loadu_si512(p.add(32) as *const _), tv) as u64;
        a | (b << 32)
    }
    #[cfg(not(all(target_arch = "x86_64", target_feature = "avx512bw")))]
    chunk.iter().enumerate().fold(0u64, |m, (i, &x)| m | (((x < t) as u64) << i))
}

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
/// wrapping around), the regions' areas merged into their roots (`union_area`).
fn join_area(a: &[Run], b: &[Run], parent: &mut [u32], area: &mut [u32], n: u32) {
    let mut j = 0;
    for r in a {
        while j < b.len() && b[j].e < r.s {
            j += 1;
        }
        for q in b[j..].iter().take_while(|q| q.s <= r.e) {
            union_area(parent, area, r.l, q.l);
        }
    }
    if let (Some(fa), Some(lb)) = (a.first(), b.last())
        && fa.s == 0
        && lb.e == n
    {
        union_area(parent, area, fa.l, lb.l);
    }
    if let (Some(la), Some(fb)) = (a.last(), b.first())
        && la.e == n
        && fb.s == 0
    {
        union_area(parent, area, la.l, fb.l);
    }
}

/// Union of the regions of labels `a` and `b`, the higher root's area added to the lower's (its
/// own then 0); returns the root.
fn union_area(parent: &mut [u32], area: &mut [u32], a: u32, b: u32) -> u32 {
    let (ra, rb) = (find(parent, a), find(parent, b));
    if ra == rb {
        return ra;
    }
    let (lo, hi) = (ra.min(rb), ra.max(rb));
    parent[hi as usize] = lo;
    area[lo as usize] += area[hi as usize];
    area[hi as usize] = 0;
    lo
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
    if let (Some(fa), Some(lb)) = (a.first(), b.last())
        && fa.s == 0
        && lb.e == n
    {
        union(parent, fa.l, lb.l);
    }
    if let (Some(la), Some(fb)) = (a.last(), b.first())
        && la.e == n
        && fb.s == 0
    {
        union(parent, la.l, fb.l);
    }
}

/// A basin: its lowest value and place (torus blocks).
#[derive(Clone, Copy, Debug, Default)]
pub struct Basin {
    pub m: f32,
    pub x: i64,
    pub z: i64,
    /// Its cells (of the basin grid).
    pub area: u32,
}

/// A thread's buffers.
#[derive(Default)]
pub struct Scratch {
    pub world: World,
    /// How far the last world got: 1 the first torus, 2 the second, 3 the two-torus test, 4 past
    /// every filter.
    pub stage: u8,
    /// Time stamp counts spent in each part (`PROF`), over all worlds so far.
    pub prof: [u64; 14],
    /// The 512-block tori strip by strip as on other grids (the tests compare the two).
    pub slow: bool,
    /// The passes for the basins' areas alone in f32, not fixed point (the tests compare them).
    pub float_bits: bool,
    /// The strip passes' octaves (0: all four; `mushroom coarse`).
    pub coarse_octaves: usize,
    cls: Vec<Cls>,
    octs: Vec<Oct>,
    abef: Vec<f32>,
    strip: Vec<f32>,
    tiles: [Vec<f32>; 3],
    tilesw: [Vec<i16>; 3],
    d1: Tor,
    d2: Tor,
    runs: [Vec<Run>; 3],
    runs2: [Vec<Run>; 3],
    o1b: Vec<f32>,
    o1bw: Vec<i16>,
    /// The coarse two-torus test's field (`coarse_store`)
    #[cfg_attr(not(all(target_arch = "x86_64", target_feature = "avx512vbmi")), allow(dead_code))]
    cd: Vec<i16>,
    /// The pre-tests' labels' areas (`ccl_area_row`)
    #[cfg_attr(not(all(target_arch = "x86_64", target_feature = "avx512vbmi")), allow(dead_code))]
    parea: Vec<u32>,
    /// The second basins' places by axis (`realize8`)
    bvx: Vec<f64>,
    bvz: Vec<f64>,
    /// The second basins of `Opts::basin_min` cells or more, and their places (for the first
    /// basins smaller than that)
    b2s_big: Vec<(f32, f32, f64, f64)>,
    bvx_big: Vec<f64>,
    bvz_big: Vec<f64>,
    /// The rough floods' field (`Coarse8`)
    coarse8: Coarse8,
    parent: Vec<u32>,
    lmin: Vec<(f32, u32, u32)>,
    lc: LCurve,
    b1: Vec<Basin>,
    b2: Vec<Basin>,
    b2s: Vec<(f32, f32, f64, f64)>,
    probes: Vec<Probe>,
    tab: Option<Box<RealTab>>,
    /// The realizations with `Opts::big_tol`, and the second basins of `big_area` cells or more
    tab_big: Option<Box<RealTab>>,
    b2s_huge: Vec<(f32, f32, f64, f64)>,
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

/// One grid row's runs of cells below the bound (read off the row's `bits`, each run with its
/// lowest cell, `MIN`; else its first) joined to the previous row's (`runs` = [previous,
/// current, first row's]). A run touching the previous row joins its component, its area and
/// minimum merged into the root at once; only a run that starts a component takes a label.
/// Returns the largest area so far of the components the row's runs joined (the row's wrap
/// aside: a lower bound of their areas).
fn ccl_row<const MIN: bool>(row: &[f32], bits: &[u64], z: usize, first_row: bool, runs: &mut [Vec<Run>; 3], parent: &mut Vec<u32>, lmin: &mut Vec<(f32, u32, u32)>) -> u32 {
    let n = row.len();
    let [prev, cur, first] = runs;
    let words = n / 64;
    assert!(bits.len() == words);
    cur.clear();
    let (mut c, mut j, mut top) = (0, 0, 0);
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
        let mut mi = s0;
        if MIN {
            for i in s0 + 1..c {
                if row[i] < row[mi] {
                    mi = i;
                }
            }
        }
        let (mv, at, len) = (row[mi], (z * n + mi) as u32, (c - s0) as u32);
        // the previous row's runs this one touches (8-connected: columns s0 - 1 ..= c)
        let mut lab = u32::MAX;
        if !first_row {
            while j < prev.len() && prev[j].e < s0 as u32 {
                j += 1;
            }
            for q in prev[j..].iter().take_while(|q| q.s <= c as u32) {
                let r = find(parent, q.l);
                lab = if lab == u32::MAX { r } else { union_merge(parent, lmin, lab, r) };
            }
        }
        if lab == u32::MAX {
            lab = parent.len() as u32;
            parent.push(lab);
            lmin.push((mv, at, len));
            top = top.max(len);
        } else {
            let e = &mut lmin[lab as usize];
            e.2 += len;
            top = top.max(e.2);
            if mv < e.0 {
                (e.0, e.1) = (mv, at);
            }
        }
        cur.push(Run { s: s0 as u32, e: c as u32, l: lab });
    }
    if let (Some(&a), Some(&b)) = (cur.first(), cur.last()) {
        // the row wraps around; so do its diagonals to the previous row
        if a.s == 0 && b.e == n as u32 {
            union_merge(parent, lmin, a.l, b.l);
        }
        if !first_row {
            if let Some(&pb) = prev.last()
                && a.s == 0
                && pb.e == n as u32
            {
                union_merge(parent, lmin, a.l, pb.l);
            }
            if let Some(&pa) = prev.first()
                && b.e == n as u32
                && pa.s == 0
            {
                union_merge(parent, lmin, b.l, pa.l);
            }
        }
    }
    if first_row {
        first.clone_from(cur);
    }
    std::mem::swap(prev, cur);
    top
}

/// `ccl_row` for the areas alone (`pretest`): each label's area in `area` (a root holds its
/// component's, `union_area`), no row values or minima read. Returns the largest area so far of
/// the components the row's runs joined, as `ccl_row`.
#[cfg_attr(not(all(target_arch = "x86_64", target_feature = "avx512vbmi")), allow(dead_code))]
fn ccl_area_row(bits: &[u64], n: usize, first_row: bool, runs: &mut [Vec<Run>; 3], parent: &mut Vec<u32>, area: &mut Vec<u32>) -> u32 {
    let [prev, cur, first] = runs;
    let words = n / 64;
    assert!(bits.len() == words);
    cur.clear();
    let (mut c, mut j, mut top) = (0, 0, 0);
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
        let len = (c - s0) as u32;
        // the previous row's runs this one touches (8-connected: columns s0 - 1 ..= c)
        let mut lab = u32::MAX;
        if !first_row {
            while j < prev.len() && prev[j].e < s0 as u32 {
                j += 1;
            }
            for q in prev[j..].iter().take_while(|q| q.s <= c as u32) {
                let r = find(parent, q.l);
                lab = if lab == u32::MAX { r } else { union_area(parent, area, lab, r) };
            }
        }
        if lab == u32::MAX {
            lab = parent.len() as u32;
            parent.push(lab);
            area.push(len);
            top = top.max(len);
        } else {
            let a = &mut area[lab as usize];
            *a += len;
            top = top.max(*a);
        }
        cur.push(Run { s: s0 as u32, e: c as u32, l: lab });
    }
    if let (Some(&a), Some(&b)) = (cur.first(), cur.last()) {
        // the row wraps around; so do its diagonals to the previous row
        if a.s == 0 && b.e == n as u32 {
            union_area(parent, area, a.l, b.l);
        }
        if !first_row {
            if let Some(&pb) = prev.last()
                && a.s == 0
                && pb.e == n as u32
            {
                union_area(parent, area, a.l, pb.l);
            }
            if let Some(&pa) = prev.first()
                && b.e == n as u32
                && pa.s == 0
            {
                union_area(parent, area, b.l, pa.l);
            }
        }
    }
    if first_row {
        first.clone_from(cur);
    }
    std::mem::swap(prev, cur);
    top
}

#[cfg(test)]
thread_local! {
    /// Each row's below-bound bits of the last pass for the areas alone (tests: fixed point
    /// against f32).
    static ROWS: std::cell::RefCell<Vec<[u64; 16]>> = std::cell::RefCell::new(vec![[0; 16]; 1024]);
}

/// Union of the components of labels `a` and `b`, the higher root's area and minimum merged
/// into the lower (its own area then 0, so the final pass adds nothing twice); returns the root.
fn union_merge(parent: &mut [u32], lmin: &mut [(f32, u32, u32)], a: u32, b: u32) -> u32 {
    let (ra, rb) = (find(parent, a), find(parent, b));
    if ra == rb {
        return ra;
    }
    let (lo, hi) = (ra.min(rb), ra.max(rb));
    parent[hi as usize] = lo;
    let h = lmin[hi as usize];
    let l = &mut lmin[lo as usize];
    l.2 += h.2;
    if h.0 < l.0 {
        (l.0, l.1) = (h.0, h.1);
    }
    lmin[hi as usize].2 = 0;
    lo
}

/// One torus (`second`: the continentalness' second Perlin sum, read at k x) on a 2^LS-block
/// grid: its 512-block decimation into `d` (`store`), its basins below `below` into `out`
/// (`basins`; their lowest cells only with `minima`, else their areas alone are right); returns
/// the largest basin's area (cells of the grid; 0 without `basins`). On the 512-block grid the
/// octaves come by lattice-cell classes (`Cls`, AVX-512 VBMI), otherwise strip by strip (which
/// always stores and labels, with minima). A pass for the areas alone (no store, no minima)
/// stops once a component has `stop` cells, returning u32::MAX (its basins are then unfinished).
// without VBMI the class path (and what only it reads) is compiled out
#[cfg_attr(not(all(target_arch = "x86_64", target_feature = "avx512vbmi")), allow(unused_variables))]
fn torus<const LS: u32>(sc: &mut Scratch, second: bool, below: f32, store: bool, basins: bool, minima: bool, stop: u32) -> u32 {
    let Scratch { world, octs, cls, abef, strip, tiles, tilesw, d1, d2, runs, runs2, o1b, o1bw, parent, lmin, b1, b2, prof, slow, float_bits, coarse_octaves, .. } = sc;
    let t0 = tick();
    let (d, out) = if second { (d2, b2) } else { (d1, b1) };
    let (s, n) = (1i64 << LS, (P >> LS) as usize);
    // a strip is one of octave 0's lattice rows (2,048 blocks); every dec-th sample is decimated
    let (band, dec) = ((2048 >> LS) as usize, (DS >> LS) as usize);
    strip.resize(band * n, 0.0);
    d.alloc();
    parent.clear();
    lmin.clear();
    // the torus's sum's first 4 octaves (`World::seed_lazy`)
    world.need(0x55 << second as u32);
    let fast = LS == 9 && !*slow && cfg!(all(target_arch = "x86_64", target_feature = "avx512vbmi"));
    if basins || !fast {
        out.clear();
    }
    if fast {
        cls.resize_with(4, Cls::default);
        for (i, c) in cls.iter_mut().enumerate() {
            let (a, b, f, w) = world.cont.octave(i);
            c.prepare(if second { b } else { a }, f, w);
        }
        let t1 = tick();
        prof[0] += t1 - t0;
        // octaves 2 and 3 repeat every 256 and 128 rows: their period tiles (by octave 0's x
        // classes for a pass that keeps only the basins' areas: `restc_row`; in fixed point
        // unless `float_bits`: `band0w`)
        let bits_only = basins && !store && !minima;
        let fixed = bits_only && !*float_bits;
        let below16 = ((below * FX).floor() as i32 + GUARD).clamp(i16::MIN as i32, i16::MAX as i32) as i16;
        if fixed {
            tilesw[1].resize(256 * 256, 0);
            tilesw[2].resize(128 * 128, 0);
        } else {
            tiles[1].resize(256 * 256, 0.0);
            tiles[2].resize(128 * 128, 0.0);
        }
        #[cfg(all(target_arch = "x86_64", target_feature = "avx512vbmi"))]
        for (k, rows) in [(2, 256), (3, 128)] {
            for z in 0..rows {
                if fixed {
                    cls[k].roww(z);
                    deint4w(&cls[k].bufw, &mut tilesw[k - 1][z * rows..][..rows]);
                    continue;
                }
                cls[k].row(z);
                if bits_only {
                    deint4(&cls[k].buf, &mut tiles[k - 1][z * rows..][..rows]);
                } else {
                    tiles[k - 1][z * rows..][..rows].copy_from_slice(&cls[k].buf);
                }
            }
        }
        prof[1] += tick() - t1;
        #[cfg(all(target_arch = "x86_64", target_feature = "avx512vbmi"))]
        {
            // bands of octave 0's lattice rows (4 grid rows from r0), the two halves of the torus
            // side by side: octave 1 repeats every 512 rows, so one of its period rows serves both
            let (zm, zo) = (cls[0].zm, cls[0].zo);
            let zz = |z: usize| z as f64 * zm + zo;
            let r0 = (0..4).find(|&r| zz(r).floor() != zz(0).floor()).unwrap_or(0);
            strip.resize(8 * n, 0.0);
            o1b.resize(4 * 512, 0.0);
            o1bw.resize(4 * 512, 0);
            let mut wb = [[0u64; 16]; 4];
            for b in 0..n / 8 {
                let t2 = tick();
                let za = r0 + 4 * b;
                for r in 0..4 {
                    let z = (za + r) & (n - 1);
                    // half B's row z + 512 has the same octave 1, 2 and 3 rows
                    if fixed {
                        cls[1].row_abw(z);
                        restcw(&cls[1].bufw, &tilesw[1][(z & 255) * 256..][..256], &tilesw[2][(z & 127) * 128..][..128], &mut o1bw[r * 512..][..512]);
                        continue;
                    }
                    let (t2r, t3r) = (&tiles[1][(z & 255) * 256..][..256], &tiles[2][(z & 127) * 128..][..128]);
                    if bits_only {
                        cls[1].row_ab::<true>(z);
                        restc_row(&cls[1].buf, t2r, t3r, &mut o1b[r * 512..][..512]);
                    } else {
                        cls[1].row_ab::<false>(z);
                        rest_row(&cls[1].buf, t2r, t3r, &mut o1b[r * 512..][..512]);
                    }
                }
                prof[2] += tick() - t2;
                // each row's basin pass right after the row is made: one row's buffer, in L1
                for h in 0..2 {
                    let z0 = (za + h * 512) & (n - 1);
                    let zs = [0, 1, 2, 3].map(|r| (z0 + r) & (n - 1));
                    let iz = (zz(z0).floor() as i64 & 255) as i32;
                    let t3 = tick();
                    if bits_only {
                        // the band's 4 rows as bits alone, then their runs
                        if fixed {
                            cls[0].band0w(iz, zs, h, o1bw, below16, &mut wb);
                        } else {
                            cls[0].band0::<true>(iz, zs, h, o1b, below, &mut wb);
                        }
                        let t5 = tick();
                        prof[2] += t5 - t3;
                        let runs = if h == 0 { &mut *runs } else { &mut *runs2 };
                        let mut top = 0;
                        for (r, rb) in wb.iter().enumerate() {
                            #[cfg(test)]
                            ROWS.with(|v| v.borrow_mut()[zs[r]] = *rb);
                            top = top.max(ccl_row::<false>(&strip[..n], rb, zs[r], b == 0 && r == 0, runs, parent, lmin));
                        }
                        prof[4] += tick() - t5;
                        if top >= stop {
                            return u32::MAX;
                        }
                        continue;
                    }
                    cls[0].band0::<false>(iz, zs, h, &[], below, &mut wb);
                    prof[2] += tick() - t3;
                    for r in 0..4 {
                        let t4 = tick();
                        let mut rb = [0u64; 16];
                        let (cb, rest, row, d) = (&cls[0].cbuf, &o1b[r * 512..][..512], &mut strip[..n], &mut d[zs[r] << LDN..][..DN]);
                        if store {
                            band_row::<true>(cb, r, rest, row, below, &mut rb, d);
                        } else {
                            band_row::<false>(cb, r, rest, row, below, &mut rb, d);
                        }
                        let t5 = tick();
                        prof[2] += t5 - t4;
                        if basins {
                            let (row, runs) = (&strip[..n], if h == 0 { &mut *runs } else { &mut *runs2 });
                            if minima {
                                ccl_row::<true>(row, &rb, zs[r], b == 0 && r == 0, runs, parent, lmin);
                            } else {
                                ccl_row::<false>(row, &rb, zs[r], b == 0 && r == 0, runs, parent, lmin);
                            }
                            prof[4] += tick() - t5;
                        }
                    }
                }
            }
            if store {
                // SAFETY: sfence has no preconditions; it orders the streaming stores before reads
                unsafe { _mm_sfence() };
            }
            if !basins {
                return 0;
            }
            // the halves meet: rows r0 + 511 | r0 + 512 and r0 + 1023 | r0
            join_rows(&runs2[2], &runs[0], parent, n as u32);
            join_rows(&runs[2], &runs2[0], parent, n as u32);
        }
    } else {
        octs.resize_with(4, Oct::default);
        abef.resize(4 * n, 0.0);
        for (i, o) in octs.iter_mut().enumerate() {
            let (a, b, f, w) = world.cont.octave(i);
            o.prepare(if second { b } else { a }, f, w * (*coarse_octaves == 0 || i < *coarse_octaves) as u8 as f32, s, n >> i);
        }
        let t1 = tick();
        prof[0] += t1 - t0;
        // octaves 1, 2, 3 on one period each (n/2, n/4, n/8 samples)
        for i in 1..4 {
            let tn = n >> i;
            tiles[i - 1].resize(tn * tn, 0.0);
            octs[i].rows(0, tn, tn, &mut tiles[i - 1], abef, None, n);
        }
        prof[1] += tick() - t1;
        // the first row of one of octave 0's lattice rows
        let o0 = &octs[0];
        let zz = |r: usize| (r as i64 * s) as f64 * o0.f + o0.zo;
        let r0 = (0..band).find(|&r| zz(r).floor() != zz(0).floor()).unwrap_or(0);
        for b in 0..n / band {
            let rs = r0 + b * band;
            let t2 = tick();
            o0.rows(rs, band, n, strip, abef, Some(&*tiles), n);
            prof[2] += tick() - t2;
            for r in 0..band {
                let z = (rs + r) & (n - 1);
                let row = &strip[r * n..(r + 1) * n];
                let t4 = tick();
                // (a grid coarser than the store's has none: `coarse_basins`)
                if dec > 0 && z % dec == 0 {
                    for (c, v) in d[(z / dec) << LDN..][..DN].iter_mut().enumerate() {
                        *v = q(row[c * dec]);
                    }
                }
                let t5 = tick();
                prof[3] += t5 - t4;
                let mut bits = [0u64; N / 64];
                for (w, chunk) in row.as_chunks::<64>().0.iter().enumerate() {
                    bits[w] = below_bits(chunk, below);
                }
                ccl_row::<true>(row, &bits[..n / 64], z, b + r == 0, runs, parent, lmin);
                prof[4] += tick() - t5;
            }
        }
        let [prev, _, first] = runs;
        join_rows(prev, first, parent, n as u32);
    }
    let t6 = tick();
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
            out.push(Basin { m, x: (i as usize % n) as i64 * s, z: (i as usize / n) as i64 * s, area: a });
        }
    }
    // (sorted by depth only for a world that gets to its pairs: `scan`)
    prof[5] += tick() - t6;
    largest
}

/// `unisolated` for rows of `words` words (at most 16) in arrays of 16.
fn unisolated_n(p: &[u64; 16], r: &[u64; 16], q: &[u64; 16], words: usize) -> [u64; 16] {
    let mut out = [0u64; 16];
    let v: [u64; 16] = std::array::from_fn(|i| p[i] | q[i]);
    for i in 0..words {
        let (lo, hi) = ((i + words - 1) % words, (i + 1) % words);
        // a row's cells one either way (cell c - 1 to bit c, c + 1 to bit c)
        let side = |x: &[u64; 16]| (x[i] << 1) | (x[lo] >> 63) | (x[i] >> 1) | (x[hi] << 63);
        out[i] = r[i] & (v[i] | side(&v) | side(r));
    }
    out
}

/// The cells of a 512-cell row (8 words, wrapping) with a set 8-neighbor in it or in the rows
/// `p` above and `q` below: the others are components of one cell, part of no larger one.
#[cfg_attr(not(all(target_arch = "x86_64", target_feature = "avx512vbmi")), allow(dead_code))]
fn unisolated(p: &[u64; 8], r: &[u64; 8], q: &[u64; 8]) -> [u64; 8] {
    let v: [u64; 8] = std::array::from_fn(|i| p[i] | q[i]);
    std::array::from_fn(|i| {
        let (lo, hi) = ((i + 7) & 7, (i + 1) & 7);
        // a row's cells one either way (cell c - 1 to bit c, c + 1 to bit c)
        let side = |x: &[u64; 8]| (x[i] << 1) | (x[lo] >> 63) | (x[i] >> 1) | (x[hi] << 63);
        r[i] & (v[i] | side(&v) | side(r))
    })
}

/// A torus's field on the 1,024-block grid from octaves 0 and 1 (`pretest`'s samples, as values:
/// fixed point, FX steps a unit) into `sc.cd` (512 by 512, row-major) for the coarse two-torus
/// test (`coarse_two_tori`).
#[cfg(all(target_arch = "x86_64", target_feature = "avx512vbmi"))]
fn coarse_store(sc: &mut Scratch, second: bool) {
    const NC: usize = 512;
    let Scratch { world, cls, o1bw, cd, .. } = sc;
    cls.resize_with(4, Cls::default);
    world.need(0b101 << second as u32);
    for (i, c) in cls.iter_mut().enumerate().take(2) {
        let (a, b, f, w) = world.cont.octave(i);
        c.prepare(if second { b } else { a }, f, w);
    }
    let n = (P >> 9) as usize;
    let (zm, zo) = (cls[0].zm, cls[0].zo);
    let zz = |z: usize| z as f64 * zm + zo;
    // bands of octave 0's lattice rows from r0, their even grid rows (as `pretest`)
    let r0 = (0..4).find(|&r| zz(r).floor() != zz(0).floor()).unwrap_or(0);
    let e = r0 & 1;
    o1bw.resize(2 * 256, 0);
    let out = cd;
    out.resize(NC * NC, 0);
    let mut rows = [[0i16; NC]; 2];
    for b in 0..n / 8 {
        let za = r0 + 4 * b;
        let zs = [(za + e) & (n - 1), (za + e + 2) & (n - 1)];
        for (r, &z) in zs.iter().enumerate() {
            cls[1].row_abw1(z, &mut o1bw[r * 256..][..256]);
        }
        for h in 0..2 {
            let zh = zs.map(|z| (z + h * 512) & (n - 1));
            let iz = (zz((za + h * 512) & (n - 1)).floor() as i64 & 255) as i32;
            cls[0].band0cv(iz, zh, h, o1bw, &mut rows);
            for (r, row) in rows.iter().enumerate() {
                out[(zh[r] / 2) * NC..][..NC].copy_from_slice(row);
            }
        }
    }
}

/// The coarse two-torus test (`Opts::cphi_area`): whether the levels at which the two coarse
/// fields' largest low regions first reach `cphi_area` cells can sum to at most `cphi_max`. The
/// second torus's level from its stored field (`coarse_store`; its fixed-point values are within
/// GUARD steps of f32's, so the level is taken GUARD steps lower), sought below the bound its
/// pre-test found such a region under (`pre_below`, for `pre_area2` >= `cphi_area` cells); the
/// first's then as a pre-test pass below the level the sum leaves (which counts each cell GUARD
/// steps lower too): never a stop where f32's sum would pass.
#[cfg(all(target_arch = "x86_64", target_feature = "avx512vbmi"))]
fn coarse_two_tori(o: &Opts, sc: &mut Scratch) -> bool {
    let g = GUARD as f32 / FX;
    coarse_store(sc, true);
    let cut2 = if o.pre_area2 >= o.cphi_area { o.pre_below2 + 2.0 * g } else { 0.5 };
    // (no level below the bound: pass, as f32 might)
    let Some(l2) = level_at_n::<9>(&sc.cd, cut2, o.cphi_area, f32::NEG_INFINITY, &mut sc.lc) else {
        return true;
    };
    pretest(sc, false, o.cphi_max - (l2 - g), o.cphi_area) >= o.cphi_area
}

/// The coarse pre-test of a torus (`Opts::pre_area`): its largest basin below `below` on the
/// 1,024-block grid, from octaves 0 and 1 alone, in cells of that grid; u32::MAX once one reaches
/// `stop` (the pass then ends). The grid's samples are the 512-block grid's even rows and
/// columns, so the passes are the fixed-point ones (`Cls::band0c`, `row_abw1`) on those samples
/// alone, the halves side by side as in `torus`, the bound GUARD steps up: never fewer cells below
/// it than in f32, so never a smaller basin than the f32 field the calibration measured
/// (`mushroom coarse --octaves 2`; the tests compare the two).
#[cfg(all(target_arch = "x86_64", target_feature = "avx512vbmi"))]
fn pretest(sc: &mut Scratch, second: bool, below: f32, stop: u32) -> u32 {
    const NC: usize = 512;
    let Scratch { world, cls, runs, runs2, o1bw, parent, parea, prof, .. } = sc;
    let t0 = tick();
    parent.clear();
    parea.clear();
    cls.resize_with(4, Cls::default);
    // its sum's octaves 0 and 1 (`World::seed_lazy`)
    world.need(0b101 << second as u32);
    for (i, c) in cls.iter_mut().enumerate().take(2) {
        let (a, b, f, w) = world.cont.octave(i);
        c.prepare(if second { b } else { a }, f, w);
    }
    let below16 = ((below * FX).floor() as i32 + GUARD).clamp(i16::MIN as i32, i16::MAX as i32) as i16;
    let n = (P >> 9) as usize;
    let (zm, zo) = (cls[0].zm, cls[0].zo);
    let zz = |z: usize| z as f64 * zm + zo;
    // bands of octave 0's lattice rows from r0 (as `torus`); their even grid rows
    let r0 = (0..4).find(|&r| zz(r).floor() != zz(0).floor()).unwrap_or(0);
    let e = r0 & 1;
    o1bw.resize(2 * 256, 0);
    let mut wb = [[0u64; 8]; 2];
    // each half's rows go to the labeling one row late, so a row's next is known: its cells with
    // no below-bound 8-neighbor (components of one cell, most of the 10 a row) are dropped
    // (`unisolated`; a half's first and last rows go in whole). `seen` rows of the half so far,
    // `prev` the row before the pending one (whole)
    let (mut seen, mut prev, mut pend) = ([0usize; 2], [[0u64; 8]; 2], [[0u64; 8]; 2]);
    for b in 0..n / 8 {
        let za = r0 + 4 * b;
        let zs = [(za + e) & (n - 1), (za + e + 2) & (n - 1)];
        // octave 1 repeats every 512 grid rows: its rows serve both halves
        for (r, &z) in zs.iter().enumerate() {
            cls[1].row_abw1(z, &mut o1bw[r * 256..][..256]);
        }
        for h in 0..2 {
            let zh = zs.map(|z| (z + h * 512) & (n - 1));
            let iz = (zz((za + h * 512) & (n - 1)).floor() as i64 & 255) as i32;
            cls[0].band0c(iz, zh, h, o1bw, below16, &mut wb);
            let runs = if h == 0 { &mut *runs } else { &mut *runs2 };
            for rb in wb.iter() {
                let row = match seen[h] {
                    0 => {
                        prev[h] = *rb;
                        Some(*rb)
                    }
                    1 => {
                        pend[h] = *rb;
                        None
                    }
                    _ => {
                        let f = unisolated(&prev[h], &pend[h], rb);
                        (prev[h], pend[h]) = (pend[h], *rb);
                        Some(f)
                    }
                };
                seen[h] += 1;
                if let Some(row) = row
                    && ccl_area_row(&row, NC, seen[h] == 1, runs, parent, parea) >= stop
                {
                    prof[12] += tick() - t0;
                    return u32::MAX;
                }
            }
        }
    }
    // each half's last row, whole
    for (h, runs) in [&mut *runs, &mut *runs2].into_iter().enumerate() {
        if ccl_area_row(&pend[h], NC, false, runs, parent, parea) >= stop {
            prof[12] += tick() - t0;
            return u32::MAX;
        }
    }
    // the halves meet (as in `torus`)
    join_rows(&runs2[2], &runs[0], parent, NC as u32);
    join_rows(&runs[2], &runs2[0], parent, NC as u32);
    for l in 0..parent.len() as u32 {
        let r = find(parent, l);
        if r != l {
            let a = parea[l as usize];
            parea[r as usize] += a;
        }
    }
    let largest = (0..parent.len()).filter(|&l| parent[l] == l as u32).map(|l| parea[l]).max().unwrap_or(0);
    prof[12] += tick() - t0;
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

/// The 2^L-block grid cells (L = 9: the decimation's; 10: every other one) of a window below the
/// mushroom bound, and its deepest one.
/// A realized place of a pair: its midpoint, offsets, the second basin's value there and its
/// probes' cells (second torus at the first basin, first at the second, both at the midpoint).
#[derive(Clone, Copy)]
struct Probe {
    cx: i64,
    cz: i64,
    ex: f64,
    ez: f64,
    d2b: f32,
    i: [usize; 4],
}

/// Asks for the cache line holding cell `i`.
#[inline(always)]
fn prefetch(d: &[i16], i: usize) {
    #[cfg(all(target_arch = "x86_64", target_feature = "sse"))]
    // SAFETY: a prefetch reads nothing; `get` keeps the address within the torus
    unsafe {
        if let Some(p) = d.get(i) {
            std::arch::x86_64::_mm_prefetch::<{ std::arch::x86_64::_MM_HINT_T0 }>(p as *const i16 as *const i8);
        }
    }
}

/// Asks for the cache lines `window` will read (the start of each of its rows in both tori).
fn prefetch_window<const L: u32>(d1: &[i16], d2: &[i16], cx: i64, cz: i64, wx: i64, wz: i64) {
    let x0 = ((cx - wx) >> L) << L;
    let mut gz = ((cz - wz) >> L) << L;
    while gz <= cz + wz {
        prefetch(d1, cell1(x0, gz));
        prefetch(d2, cell2(x0, gz));
        gz += 1 << L;
    }
}

fn window<const L: u32>(d1: &[i16], d2: &[i16], cx: i64, cz: i64, wx: i64, wz: i64) -> (u32, (f32, i64, i64)) {
    // a cell's field is the sum of two stored values, exact in f32 (Q a power of two, |a + b| <
    // 2^17): the bound and the minimum compare the integer sums. Each column's cell in either
    // store once, each row's once (`cell1`, `cell2`); the border's cells skipped as before
    let tq = (MUSHROOM_MAX * Q).ceil() as i32;
    let j2 = |v: i64| (v as f64).mul_add(K / DS as f64, 0.5).floor() as i64 as usize & (DN - 1);
    let j1 = |v: i64| ((v + DS / 2) >> LDS) as usize & (DN - 1);
    let (mut c1, mut c2, mut gxs, mut nc) = ([0usize; 16], [0usize; 16], [0i64; 16], 0);
    let mut gx = ((cx - wx) >> L) << L;
    while gx <= cx + wx {
        if gx.abs() <= BORDER {
            assert!(nc < 16, "a window of at most 16 columns");
            (c1[nc], c2[nc], gxs[nc]) = (j1(gx), j2(gx), gx);
            nc += 1;
        }
        gx += 1 << L;
    }
    let (mut n, mut best) = (0u32, (i32::MAX, 0i64, 0i64));
    let mut gz = ((cz - wz) >> L) << L;
    while gz <= cz + wz {
        if gz.abs() <= BORDER {
            let (r1, r2) = (j1(gz) << LDN, j2(gz) << LDN);
            for k in 0..nc {
                let s = d1[r1 | c1[k]] as i32 + d2[r2 | c2[k]] as i32;
                n += (s < tq) as u32;
                if s < best.0 {
                    best = (s, gxs[k], gz);
                }
            }
        }
        gz += 1 << L;
    }
    let v = if best.0 == i32::MAX { f32::MAX } else { best.0 as f32 * (1.0 / Q) };
    (n, (v, best.1, best.2))
}

/// Along one axis, X = u + m P reads the second torus at k X = k u + D m (mod P), D = (k - 1) P:
/// X realizes a pair when D m is within `tol` of the offset a = v - k u. `bins`: per 512-block bin
/// of a, the m that can be.
pub struct RealTab {
    tol: f64,
    dm: [f64; 117],
    bins: [[u8; 8]; 1024],
}

impl RealTab {
    pub fn new(tol: f64) -> RealTab {
        let mut t = RealTab { tol, dm: [0.0; 117], bins: [[u8::MAX; 8]; 1024] };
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
        debug_assert!((0.0..PF).contains(&a));
        // SAFETY: `a` is an offset in [0, PF) (`offset`): finite and within usize
        let bin = unsafe { a.to_int_unchecked::<usize>() } >> 9;
        for &i in self.bins[bin & 1023].iter().take_while(|&&i| i != u8::MAX) {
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

    /// `realize` for 8 offsets at once (AVX-512): each lane's first two bin slots tested as
    /// `realize` tests them, in slot order (X, error and whether it realizes, per slot); `more`:
    /// the lanes whose bin holds a third candidate, for `realize` itself.
    #[cfg(all(target_arch = "x86_64", target_feature = "avx512vbmi"))]
    fn realize8(&self, u: i64, a: __m512d) -> ([__m512i; 2], [__m512d; 2], [__mmask8; 2], __mmask8) {
        // SAFETY: AVX-512 F and DQ are enabled; the bin gather reads bins[bin] (bin < 1024, 8
        // bytes a bin), the dm gathers dm[i] only in the lanes whose slot holds one (i < 117)
        unsafe {
            let ff = _mm512_set1_epi64(0xFF);
            let bin = _mm512_and_si512(_mm512_srli_epi64::<9>(_mm512_cvttpd_epi64(a)), _mm512_set1_epi64(1023));
            let c = _mm512_i64gather_epi64::<8>(bin, self.bins.as_ptr() as *const i64);
            let (pf, tol, border) = (_mm512_set1_pd(PF), _mm512_set1_pd(self.tol), _mm512_set1_epi64(BORDER));
            let (mut xs, mut es, mut oks) = ([_mm512_setzero_si512(); 2], [_mm512_setzero_pd(); 2], [0; 2]);
            for s in 0..2 {
                let i = _mm512_and_si512(if s == 0 { c } else { _mm512_srli_epi64::<8>(c) }, ff);
                let valid = _mm512_cmpneq_epi64_mask(i, ff);
                let e = _mm512_sub_pd(a, _mm512_mask_i64gather_pd::<8>(_mm512_setzero_pd(), valid, i, self.dm.as_ptr()));
                let (gt, le) = (_mm512_cmp_pd_mask::<_CMP_GT_OQ>(e, _mm512_set1_pd(PF / 2.0)), _mm512_cmp_pd_mask::<_CMP_LE_OQ>(e, _mm512_set1_pd(-PF / 2.0)));
                let e = _mm512_mask_add_pd(_mm512_mask_sub_pd(e, gt, e, pf), le, e, pf);
                // X = u + (i - 58) P, P = 2^19
                let x = _mm512_add_epi64(_mm512_set1_epi64(u), _mm512_slli_epi64::<19>(_mm512_sub_epi64(i, _mm512_set1_epi64(58))));
                let near = _mm512_cmp_pd_mask::<_CMP_LT_OQ>(_mm512_abs_pd(e), tol);
                (xs[s], es[s], oks[s]) = (x, e, valid & near & _mm512_cmple_epi64_mask(_mm512_abs_epi64(x), border));
            }
            let more = _mm512_cmpneq_epi64_mask(_mm512_and_si512(_mm512_srli_epi64::<16>(c), ff), ff);
            (xs, es, oks, more)
        }
    }
}

fn offset(v: f64, ku: f64) -> f64 {
    let a = v - ku;
    a - (a * (1.0 / PF)).floor() * PF
}

/// The coarse field at block (x, z) from the 4 octaves directly (the floods without AVX-512, and
/// `Coarse8`'s reference).
#[cfg_attr(all(target_arch = "x86_64", target_feature = "avx512vbmi"), allow(dead_code))]
fn coarse_at(w: &World, x: i64, z: i64) -> f32 {
    let (x, z) = (x as f64 * 0.25, z as f64 * 0.25);
    (0..4).map(|i| w.cont.octave(i)).fold(0.0f32, |v, (a, b, f, wt)| v + wt * a.get(x * f, 0.0, z * f) + wt * b.get(x * (f * K), 0.0, z * (f * K)))
}

/// `coarse_at` with its 8 layers (4 octaves, both sums) in one vector a step (AVX-512): per
/// layer the float operations of `Perlin::get` in its order, so the same value to the bit (a
/// test). `set` once a world.
#[derive(Default)]
pub struct Coarse8 {
    /// each layer's permutation (layer l's at 256 l)
    p: Vec<i32>,
    /// per layer: frequency, x and z offsets, y's lattice cell, fraction and fade (y = 0),
    /// octave weight
    f: [f64; 8],
    ox: [f64; 8],
    oz: [f64; 8],
    fy: [i32; 8],
    ry: [f32; 8],
    ya: [f32; 8],
    wt: [f32; 8],
}

impl Coarse8 {
    pub fn set(&mut self, w: &World) {
        self.p.resize(8 * 256, 0);
        for i in 0..4 {
            let (a, b, f, wt) = w.cont.octave(i);
            for (s, (layer, freq)) in [(a, f), (b, f * K)].into_iter().enumerate() {
                let l = 2 * i + s;
                for (j, &v) in layer.p.iter().enumerate() {
                    self.p[l * 256 + j] = v as i32;
                }
                // `get`'s y: wrap(0) + o[1]
                let y = 0.0f64 + layer.o[1];
                let fy = y.floor() as i32;
                let ry = (y - fy as f64) as f32;
                (self.f[l], self.ox[l], self.oz[l], self.fy[l], self.ry[l], self.ya[l], self.wt[l]) = (freq, layer.o[0], layer.o[2], fy, ry, smooth(ry), wt);
            }
        }
    }

    #[cfg(all(target_arch = "x86_64", target_feature = "avx512vbmi"))]
    pub fn at(&self, x: i64, z: i64) -> f32 {
        // SAFETY: AVX-512 is enabled; the loads read the 8-lane arrays, the gathers the
        // permutations at 256 l + (i & 255), l < 8
        unsafe {
            let (x, z) = (x as f64 * 0.25, z as f64 * 0.25);
            let f = _mm512_loadu_pd(self.f.as_ptr());
            const H: f64 = 16_777_216.0;
            let wrap = |v: __m512d| {
                let inside = _mm512_cmp_pd_mask::<_CMP_GE_OQ>(v, _mm512_set1_pd(-H)) & _mm512_cmp_pd_mask::<_CMP_LT_OQ>(v, _mm512_set1_pd(H));
                let c = _mm512_set1_pd(3.3554432E7);
                let r = _mm512_roundscale_pd::<{ _MM_FROUND_TO_NEG_INF | _MM_FROUND_NO_EXC }>(_mm512_add_pd(_mm512_div_pd(v, c), _mm512_set1_pd(0.5)));
                _mm512_mask_blend_pd(inside, _mm512_sub_pd(v, _mm512_mul_pd(r, c)), v)
            };
            let xx = _mm512_add_pd(wrap(_mm512_mul_pd(_mm512_set1_pd(x), f)), _mm512_loadu_pd(self.ox.as_ptr()));
            let zz = _mm512_add_pd(wrap(_mm512_mul_pd(_mm512_set1_pd(z), f)), _mm512_loadu_pd(self.oz.as_ptr()));
            let floor = |v: __m512d| _mm512_roundscale_pd::<{ _MM_FROUND_TO_NEG_INF | _MM_FROUND_NO_EXC }>(v);
            let (flx, flz) = (floor(xx), floor(zz));
            let (fx, fz) = (_mm512_cvttpd_epi32(flx), _mm512_cvttpd_epi32(flz));
            let (rx, rz) = (_mm512_cvtpd_ps(_mm512_sub_pd(xx, flx)), _mm512_cvtpd_ps(_mm512_sub_pd(zz, flz)));
            let ry = _mm256_loadu_ps(self.ry.as_ptr());
            let base = _mm256_setr_epi32(0, 256, 512, 768, 1024, 1280, 1536, 1792);
            let perm = |i: __m256i| _mm256_i32gather_epi32::<4>(self.p.as_ptr(), _mm256_add_epi32(base, _mm256_and_si256(i, _mm256_set1_epi32(255))));
            let one = _mm256_set1_epi32(1);
            let fy = _mm256_loadu_si256(self.fy.as_ptr() as *const _);
            let (x0, x1) = (perm(fx), perm(_mm256_add_epi32(fx, one)));
            let (a, b) = (perm(_mm256_add_epi32(x0, fy)), perm(_mm256_add_epi32(_mm256_add_epi32(x0, fy), one)));
            let (c, d) = (perm(_mm256_add_epi32(x1, fy)), perm(_mm256_add_epi32(_mm256_add_epi32(x1, fy), one)));
            let tab = |k: usize| _mm512_setr_ps(GRAD[0][k], GRAD[1][k], GRAD[2][k], GRAD[3][k], GRAD[4][k], GRAD[5][k], GRAD[6][k], GRAD[7][k], GRAD[8][k], GRAD[9][k], GRAD[10][k], GRAD[11][k], GRAD[12][k], GRAD[13][k], GRAD[14][k], GRAD[15][k]);
            let (gx, gy, gz) = (tab(0), tab(1), tab(2));
            // a corner's term: GRAD[perm(h) & 15] . (x, y, z), as `get`'s g
            let g = |h: __m256i, x: __m256, y: __m256, z: __m256| {
                let i = _mm512_castsi256_si512(_mm256_and_si256(perm(h), _mm256_set1_epi32(15)));
                let comp = |t: __m512| _mm512_castps512_ps256(_mm512_permutexvar_ps(i, t));
                _mm256_add_ps(_mm256_add_ps(_mm256_mul_ps(comp(gx), x), _mm256_mul_ps(comp(gy), y)), _mm256_mul_ps(comp(gz), z))
            };
            let smooth8 = |t: __m256| _mm256_mul_ps(_mm256_mul_ps(_mm256_mul_ps(t, t), t), _mm256_add_ps(_mm256_mul_ps(t, _mm256_sub_ps(_mm256_mul_ps(t, _mm256_set1_ps(6.0)), _mm256_set1_ps(15.0))), _mm256_set1_ps(10.0)));
            let lerp8 = |t: __m256, p0: __m256, p1: __m256| _mm256_add_ps(p0, _mm256_mul_ps(t, _mm256_sub_ps(p1, p0)));
            let (z0, z1) = (fz, _mm256_add_epi32(fz, one));
            let (xa, ya, za) = (smooth8(rx), _mm256_loadu_ps(self.ya.as_ptr()), smooth8(rz));
            let m1 = _mm256_set1_ps(1.0);
            let (rx1, ry1, rz1) = (_mm256_sub_ps(rx, m1), _mm256_sub_ps(ry, m1), _mm256_sub_ps(rz, m1));
            let add = _mm256_add_epi32;
            let lo = lerp8(ya, lerp8(xa, g(add(a, z0), rx, ry, rz), g(add(c, z0), rx1, ry, rz)), lerp8(xa, g(add(b, z0), rx, ry1, rz), g(add(d, z0), rx1, ry1, rz)));
            let hi = lerp8(ya, lerp8(xa, g(add(a, z1), rx, ry, rz1), g(add(c, z1), rx1, ry, rz1)), lerp8(xa, g(add(b, z1), rx, ry1, rz1), g(add(d, z1), rx1, ry1, rz1)));
            let mut v8 = [0f32; 8];
            _mm256_storeu_ps(v8.as_mut_ptr(), lerp8(za, lo, hi));
            // the sum in `coarse_at`'s order
            (0..4).fold(0.0f32, |v, i| v + self.wt[2 * i] * v8[2 * i] + self.wt[2 * i + 1] * v8[2 * i + 1])
        }
    }
}

/// The two-torus test (`Opts::phi_area`), given each torus's largest -0.6 basin: whether the
/// levels at which their largest low regions reach the area sum to at most `phi_max`. The first
/// torus's level comes from its store; the second's must be at most `phi_max` less it (and the
/// cap): read from its store when it has one (`stored2`), else tested by a pass for its areas
/// alone below that cut (one store step up, past the store's rounding: never fewer worlds), which
/// stops at the first region of the area.
fn two_tori(o: &Opts, (phi_area, phi_max, phi_cap): (u32, f32, f32), a1: u32, a2: u32, stored2: bool, sc: &mut Scratch) -> Option<f32> {
    // a torus whose -0.6 basins are all smaller than the area reaches it above -0.6; a torus
    // whose pass kept no minima has no known minimum
    let floor = |a: u32| if a < phi_area { o.basin_below } else { f32::NEG_INFINITY };
    let l2_lo = if a2 < phi_area {
        o.basin_below
    } else if stored2 {
        sc.b2.iter().map(|b| b.m).fold(f32::MAX, f32::min)
    } else {
        f32::NEG_INFINITY
    };
    let t = tick();
    let l1 = level_at(&sc.d1, (phi_max - l2_lo).min(phi_cap), phi_area, floor(a1), &mut sc.lc);
    sc.prof[7] += tick() - t;
    let l1 = l1?;
    let cut = (phi_max - l1).min(phi_cap);
    if !stored2 {
        // (in f32: fixed point's guard would move the cut 0.005, beyond the calibration's margin)
        let fb = std::mem::replace(&mut sc.float_bits, true);
        let a = torus::<9>(sc, true, cut + 1.0 / Q, false, true, false, phi_area);
        sc.float_bits = fb;
        // (the sum itself unknown here)
        return (a >= phi_area).then_some(f32::NEG_INFINITY);
    }
    let t = tick();
    let l2 = level_at(&sc.d2, cut, phi_area, floor(a2), &mut sc.lc);
    sc.prof[7] += tick() - t;
    l2.map(|l2| l1 + l2).filter(|&s| s <= phi_max)
}

/// One world: its islands into `sc.islands`, largest first; returns (places, pairs), (0, 0) for
/// a world skipped for its basins' areas (`Opts::region_min`).
// without VBMI the pairs' vector tests (and what only they read) are compiled out
#[cfg_attr(not(all(target_arch = "x86_64", target_feature = "avx512vbmi")), allow(unused_variables))]
pub fn scan(seed: i64, o: &Opts, sc: &mut Scratch) -> (usize, u64) {
    let t = tick();
    // each pass seeds the noise's layers it reads (`World::need`): 2 of 24 for most worlds
    sc.world.seed_lazy(seed);
    sc.islands.clear();
    sc.prof[6] += tick() - t;
    // the basin area each torus needs, in cells of its grid
    sc.stage = 1;
    let need = if o.coarse { o.region_min } else { o.region_min << (2 * (LDS - LS)) };
    // on the fast path the tori are stored only once both tori's basins let the world through
    // (the first, for the two-torus test) or it reaches its pairs (the second): with every core
    // busy, streaming a torus's 2 MB to memory cost 17% of it, and storing it again costs only its
    // noise. Their basins' lowest cells are found only for the worlds that reach their pairs
    // (0.24%), labeling them again, and their main passes stop at the first component of `need`
    // cells (the area then unknown: u32::MAX)
    let defer = o.coarse && !sc.slow && cfg!(all(target_arch = "x86_64", target_feature = "avx512vbmi"));
    let stop = if defer && need > 0 { need } else { u32::MAX };
    // the coarse pre-tests of both tori (`Opts::pre_area`, `pre_area2`)
    #[cfg(all(target_arch = "x86_64", target_feature = "avx512vbmi"))]
    if defer {
        if o.pre_area > 0 && pretest(sc, false, o.pre_below, o.pre_area) < o.pre_area {
            return (0, 0);
        }
        if o.pre_area2 > 0 {
            sc.stage = 2;
            if pretest(sc, true, o.pre_below2, o.pre_area2) < o.pre_area2 {
                return (0, 0);
            }
            sc.stage = 1;
        }
        if o.cphi_area > 0 {
            sc.stage = 3;
            let t = tick();
            let pass = coarse_two_tori(o, sc);
            sc.prof[13] += tick() - t;
            if !pass {
                return (0, 0);
            }
            sc.stage = 1;
        }
    }
    let a1 = if o.coarse { torus::<9>(sc, false, o.basin_below, !defer, true, !defer, stop) } else { torus::<7>(sc, false, o.basin_below, true, true, true, u32::MAX) };
    if a1 < need {
        return (0, 0);
    }
    sc.stage = 2;
    let a2 = if o.coarse { torus::<9>(sc, true, o.basin_below, !defer, true, !defer, stop) } else { torus::<7>(sc, true, o.basin_below, true, true, true, u32::MAX) };
    if a2 < need {
        return (0, 0);
    }
    if defer {
        torus::<9>(sc, false, o.basin_below, true, false, false, u32::MAX);
    }
    // the two-torus test: the first torus's level is cut where even the second's lowest possible
    // level for the area could not bring the sum to `phi_max` (at least -0.6 when its -0.6 basins
    // are all smaller than the area, else at least its minimum)
    sc.stage = 3;
    // the first two-torus test; a world past `big_phi_max` but not `phi_max` goes on with its big
    // pairs alone (the tight bound asked only of the worlds past the loose one)
    let mut big_only = false;
    if o.phi_area > 0 && o.coarse {
        let loose = o.phi_max.max(o.big_phi_max);
        if two_tori(o, (o.phi_area, loose, o.phi_cap), a1, a2, !defer, sc).is_none() {
            return (0, 0);
        }
        big_only = loose > o.phi_max && two_tori(o, (o.phi_area, o.phi_max, o.phi_cap), a1, a2, !defer, sc).is_none();
    }
    if defer {
        // both tori's basins again with their lowest cells, the second torus stored
        torus::<9>(sc, false, o.basin_below, false, true, true, u32::MAX);
        torus::<9>(sc, true, o.basin_below, true, true, true, u32::MAX);
    }
    // the second two-torus test, both tori stored now (`phi_area2`); a world past
    // `big_phi_max2` but not `phi_max2` goes on to its big pairs alone
    if o.phi_area2 > 0 && o.coarse {
        match two_tori(o, (o.phi_area2, o.phi_max2.max(o.big_phi_max2), o.phi_cap2), a1, a2, true, sc) {
            None => return (0, 0),
            Some(s) => big_only |= s > o.phi_max2,
        }
    }
    sc.stage = 4;
    let t = tick();
    // every layer from here on (`World::cell`)
    sc.world.need(u64::MAX);
    sc.b1.sort_unstable_by(|a, b| a.m.total_cmp(&b.m));
    sc.b2.sort_unstable_by(|a, b| a.m.total_cmp(&b.m));
    sc.prof[5] += tick() - t;
    if sc.tab.as_ref().is_none_or(|t| t.tol != o.tol) {
        sc.tab = Some(Box::new(RealTab::new(o.tol)));
    }
    if o.big_area > 0 && sc.tab_big.as_ref().is_none_or(|t| t.tol != o.big_tol) {
        sc.tab_big = Some(Box::new(RealTab::new(o.big_tol)));
    }
    let Scratch { d1, d2, b1, b2, b2s, bvx, bvz, b2s_big, bvx_big, bvz_big, b2s_huge, coarse8, probes, tab, tab_big, keys, pre, cand, claimed, local, stack, world, flood, islands, prof, .. } = sc;
    let (d1, d2, tab) = (&d1[..], &d2[..], tab.as_deref().unwrap());
    let t8 = tick();
    b2s.clear();
    b2s.extend(b2.iter().map(|b| (b.m, dq(d2[(((b.z + DS / 2) >> LDS) as usize & (DN - 1)) << LDN | (((b.x + DS / 2) >> LDS) as usize & (DN - 1))]), b.x as f64, b.z as f64)));
    // their places by axis too, for `realize8`
    bvx.clear();
    bvx.extend(b2s.iter().map(|b| b.2));
    bvz.clear();
    bvz.extend(b2s.iter().map(|b| b.3));
    // the second basins a small first one pairs with (`basin_min`: two small basins make no pair)
    b2s_big.clear();
    bvx_big.clear();
    bvz_big.clear();
    for (b, t) in b2.iter().zip(b2s.iter()) {
        if b.area >= o.basin_min {
            b2s_big.push(*t);
            bvx_big.push(t.2);
            bvz_big.push(t.3);
        }
    }
    b2s_huge.clear();
    if o.big_area > 0 {
        b2s_huge.extend(b2.iter().zip(b2s.iter()).filter(|(b, _)| b.area >= o.big_area).map(|(_, t)| *t));
    }
    keys.clear();
    pre.clear();
    let (mut pairs, mut rx, mut rz) = (0u64, [(0i64, 0f64); 8], [(0i64, 0f64); 8]);
    // the loosest pair bound (`big_pair` holds for the big pairs only)
    let loose = if o.big_area > 0 { o.pair_below.max(o.big_pair) } else { o.pair_below };
    for a in b1.iter() {
        // the second basins deep enough for this one: a prefix
        if b2s.partition_point(|b| b.0 < loose - a.m) == 0 {
            break;
        }
        let (b2s, bvx, bvz) = if a.area >= o.basin_min { (&b2s[..], &bvx[..], &bvz[..]) } else { (&b2s_big[..], &bvx_big[..], &bvz_big[..]) };
        let cnt = if big_only { 0 } else { b2s.partition_point(|b| b.0 < o.pair_below - a.m) };
        if cnt == 0 && (o.big_area == 0 || a.area < o.big_area) {
            continue;
        }
        pairs += cnt as u64;
        let (kux, kuz, d1a) = (K * a.x as f64, K * a.z as f64, dq(d1[cell1(a.x, a.z)]));
        // the realized places first, their probes' cells asked for, then the probes read
        probes.clear();
        // a pair's probes: the first basin's place, the second's, their midpoint
        let emit = |rx: &[(i64, f64)], rz: &[(i64, f64)], d2b: f32, probes: &mut Vec<Probe>| {
            for &(z, ez) in rz {
                for &(x, ex) in rx {
                    // SAFETY: the errors are below `tol` (`realize`): finite and small
                    let t = |v: f64| unsafe { v.to_int_unchecked::<i64>() };
                    let (cx, cz) = (x + t(ex * HALF_INV_K), z + t(ez * HALF_INV_K));
                    let i = [cell2(x, z), cell1(x + t(ex * INV_K), z + t(ez * INV_K)), cell1(cx, cz), cell2(cx, cz)];
                    prefetch(d2, i[0]);
                    prefetch(d1, i[1]);
                    prefetch(d1, i[2]);
                    prefetch(d2, i[3]);
                    probes.push(Probe { cx, cz, ex, ez, d2b, i });
                }
            }
        };
        #[cfg(not(all(target_arch = "x86_64", target_feature = "avx512vbmi")))]
        for &(_, d2b, vx, vz) in &b2s[..cnt] {
            let nx = tab.realize(a.x, offset(vx, kux), &mut rx);
            if nx == 0 {
                continue;
            }
            let nz = tab.realize(a.z, offset(vz, kuz), &mut rz);
            emit(&rx[..nx], &rz[..nz], d2b, probes);
        }
        #[cfg(all(target_arch = "x86_64", target_feature = "avx512vbmi"))]
        {
            // eight second basins at a time (`RealTab::realize8`), in order; a lane whose bin holds
            // a third candidate goes to `realize` itself
            // SAFETY (all three blocks): AVX-512 is enabled; the masked loads read bvx and bvz at
            // k..cnt only, the stores fill the local arrays
            let off8 = |v: __m512d, ku: f64| unsafe {
                let a = _mm512_sub_pd(v, _mm512_set1_pd(ku));
                _mm512_sub_pd(a, _mm512_mul_pd(_mm512_roundscale_pd::<{ _MM_FROUND_TO_NEG_INF | _MM_FROUND_NO_EXC }>(_mm512_mul_pd(a, _mm512_set1_pd(1.0 / PF))), _mm512_set1_pd(PF)))
            };
            let mut k = 0;
            while k < cnt {
                let m: __mmask8 = if cnt - k >= 8 { 0xFF } else { (1u8 << (cnt - k)) - 1 };
                let (xs, es, okx, morex) = tab.realize8(a.x, off8(unsafe { _mm512_maskz_loadu_pd(m, bvx.as_ptr().add(k)) }, kux));
                let mx = (okx[0] | okx[1] | morex) & m;
                if mx != 0 {
                    let (zs, ezs, okz, morez) = tab.realize8(a.z, off8(unsafe { _mm512_maskz_loadu_pd(m, bvz.as_ptr().add(k)) }, kuz));
                    let mut lanes = mx & (okz[0] | okz[1] | morez);
                    if lanes != 0 {
                        let (mut xa, mut ea, mut za, mut eza) = ([[0i64; 8]; 2], [[0f64; 8]; 2], [[0i64; 8]; 2], [[0f64; 8]; 2]);
                        for s in 0..2 {
                            unsafe {
                                _mm512_storeu_si512(xa[s].as_mut_ptr() as *mut _, xs[s]);
                                _mm512_storeu_pd(ea[s].as_mut_ptr(), es[s]);
                                _mm512_storeu_si512(za[s].as_mut_ptr() as *mut _, zs[s]);
                                _mm512_storeu_pd(eza[s].as_mut_ptr(), ezs[s]);
                            }
                        }
                        while lanes != 0 {
                            let l = lanes.trailing_zeros() as usize;
                            lanes &= lanes - 1;
                            let (_, d2b, vx, vz) = b2s[k + l];
                            let (nx, nz) = if (morex | morez) >> l & 1 != 0 {
                                let nx = tab.realize(a.x, offset(vx, kux), &mut rx);
                                (nx, if nx > 0 { tab.realize(a.z, offset(vz, kuz), &mut rz) } else { 0 })
                            } else {
                                let (mut nx, mut nz) = (0, 0);
                                for s in 0..2 {
                                    if okx[s] >> l & 1 != 0 {
                                        rx[nx] = (xa[s][l], ea[s][l]);
                                        nx += 1;
                                    }
                                    if okz[s] >> l & 1 != 0 {
                                        rz[nz] = (za[s][l], eza[s][l]);
                                        nz += 1;
                                    }
                                }
                                (nx, nz)
                            };
                            emit(&rx[..nx], &rz[..nz], d2b, probes);
                        }
                    }
                }
                k += 8;
            }
        }
        for p in probes.iter() {
            let mut c0 = (d1a + dq(d2[p.i[0]])).min(dq(d1[p.i[1]]) + p.d2b);
            if c0 >= o.center_below {
                c0 = dq(d1[p.i[2]]) + dq(d2[p.i[3]]);
            }
            if c0 < o.center_below && keys.insert((p.cx >> LW, p.cz >> LW)) {
                pre.push((0, c0, p.cx, p.cz, W + (p.ex.abs() * 0.5) as i64, W + (p.ez.abs() * 0.5) as i64));
            }
        }
        // the big pairs (`Opts::big_area`): with `big_tol`, kept below `big_center`
        if o.big_area > 0 && a.area >= o.big_area {
            let tb = tab_big.as_deref().unwrap();
            probes.clear();
            let cnt = b2s_huge.partition_point(|b| b.0 < o.big_pair - a.m);
            for &(_, d2b, vx, vz) in &b2s_huge[..cnt] {
                let nx = tb.realize(a.x, offset(vx, kux), &mut rx);
                if nx == 0 {
                    continue;
                }
                let nz = tb.realize(a.z, offset(vz, kuz), &mut rz);
                emit(&rx[..nx], &rz[..nz], d2b, probes);
            }
            for p in probes.iter() {
                let mut c0 = (d1a + dq(d2[p.i[0]])).min(dq(d1[p.i[1]]) + p.d2b);
                if c0 >= o.big_center {
                    c0 = dq(d1[p.i[2]]) + dq(d2[p.i[3]]);
                }
                if c0 < o.big_center && keys.insert((p.cx >> LW, p.cz >> LW)) {
                    pre.push((0, c0, p.cx, p.cz, W + (p.ex.abs() * 0.5) as i64, W + (p.ez.abs() * 0.5) as i64));
                }
            }
        }
    }
    let places = pre.len();
    let t9 = tick();
    prof[8] += t9 - t8;
    // the window counts, on the 1,024-block grid first (a quarter of the cells) when there are
    // more places than `prescore`, then on the 512-block grid for the best `prescore`
    if o.prescore > 0 && pre.len() > o.prescore {
        for i in 0..pre.len() {
            if let Some(q) = pre.get(i + 4) {
                prefetch_window::<10>(d1, d2, q.2, q.3, q.4, q.5);
            }
            let p = &mut pre[i];
            p.0 = window::<10>(d1, d2, p.2, p.3, p.4, p.5).0;
        }
        pre.select_nth_unstable_by(o.prescore, |a, b| b.0.cmp(&a.0).then(a.1.partial_cmp(&b.1).unwrap()));
        pre.truncate(o.prescore);
    }
    for i in 0..pre.len() {
        if let Some(q) = pre.get(i + 4) {
            prefetch_window::<9>(d1, d2, q.2, q.3, q.4, q.5);
        }
        let p = &mut pre[i];
        p.0 = window::<9>(d1, d2, p.2, p.3, p.4, p.5).0;
    }
    pre.sort_unstable_by(|a, b| b.0.cmp(&a.0).then(a.1.partial_cmp(&b.1).unwrap()));
    // the best `rerank` places again by their counts in a window of ±`rerank_w` blocks: a big
    // island fills the first window (±1,024 blocks, 16 cells) as a 4m one does
    if o.rerank > 0 {
        let n = pre.len().min(o.rerank);
        for p in pre[..n].iter_mut() {
            p.0 = window::<9>(d1, d2, p.2, p.3, o.rerank_w, o.rerank_w).0;
        }
        pre[..n].sort_unstable_by(|a, b| b.0.cmp(&a.0).then(a.1.partial_cmp(&b.1).unwrap()));
    }
    // the best places' coarse islands, each once
    let t10 = tick();
    prof[9] += t10 - t9;
    claimed.clear();
    cand.clear();
    coarse8.set(world);
    for &(_, _, cx, cz, wx, wz) in pre.iter() {
        if cand.len() >= if big_only { o.big_keep } else { o.keep } {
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
            #[cfg(all(target_arch = "x86_64", target_feature = "avx512vbmi"))]
            let v = coarse8.at(x, z);
            #[cfg(not(all(target_arch = "x86_64", target_feature = "avx512vbmi")))]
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
            let diag = [(gx + 1, gz + 1), (gx - 1, gz + 1), (gx + 1, gz - 1), (gx - 1, gz - 1)];
            for q in [(gx + 1, gz), (gx - 1, gz), (gx, gz + 1), (gx, gz - 1)].into_iter().chain(diag.into_iter().filter(|_| o.flood8)) {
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
    let t11 = tick();
    prof[10] += t11 - t10;
    islands.clear();
    flood.owned.clear();
    for c in cand.iter().filter(|c| c.0 as u64 * (S * S) as u64 >= o.est_min).take(o.measure) {
        if let Some(mut i) = island(world, c.2 as i32, c.3 as i32, (S / 4) as i32, o.cap, flood) {
            i.est = c.0 as u64 * (S * S) as u64;
            islands.push(i);
        }
    }
    islands.sort_unstable_by_key(|i| std::cmp::Reverse(i.cells));
    prof[11] += tick() - t11;
    (places, pairs)
}

/// A torus's sublevel sets read in value order (`lcurve`, `level_at`): the buffers.
#[derive(Default)]
pub struct LCurve {
    cells: Vec<(f32, u32)>,
    parent: Vec<u32>,
    size: Vec<u32>,
    active: Vec<u64>,
    runs: Vec<Run>,
    row_start: Vec<u32>,
    rparent: Vec<u32>,
    rarea: Vec<u32>,
    slot: Vec<u32>,
    lp: Vec<u32>,
    ls: Vec<u32>,
    tmp: Vec<(f32, u32)>,
    /// `level_at`'s work so far: runs, cells gathered, cells joined, and nanoseconds in its
    /// phases (runs, gathering, sorting, joining).
    pub work: [u64; 7],
}

/// The level at which the largest low region (8-connected, wrapping) of a 512-block torus
/// (`Scratch::tori`) first reaches `area` cells, if it does below `cut` (else None); `floor` is
/// at most that level (no region below it has `area` cells: the torus pass's basins say so), or
/// minus infinity. The regions below `cut` are labeled from runs of below-`cut` bits row by row
/// (the torus pass's own method, reading the torus in order); only the cells of regions of at
/// least `area` cells are then joined, those below `floor` in any order, the others in value
/// order, stopping at the first region of `area` cells.
pub fn level_at(d: &[i16], cut: f32, area: u32, floor: f32, lc: &mut LCurve) -> Option<f32> {
    level_at_n::<LDN>(d, cut, area, floor, lc)
}

/// `level_at` on a torus 2^LN cells a side (`d` row-major; 10: the 512-block tori, 9: the coarse
/// fields of the coarse two-torus test).
fn level_at_n<const LN: u32>(d: &[i16], cut: f32, area: u32, floor: f32, lc: &mut LCurve) -> Option<f32> {
    let n = 1usize << LN;
    let words = n / 64;
    assert!(d.len() == n * n && words <= 16);
    if area == 0 {
        return None;
    }
    let LCurve { cells, runs, row_start, rparent, rarea, slot, lp, ls, tmp, work, .. } = lc;
    let t0 = std::time::Instant::now();
    runs.clear();
    row_start.clear();
    rparent.clear();
    let tq = qbound(cut);
    rarea.clear();
    // each row's below-cut bits with its cells that have no below-cut 8-neighbor dropped
    // (`unisolated`: regions of one cell, which reach no area of 2 or more; on the coarse fields
    // most runs are such cells)
    let row_bits = |z: usize| -> [u64; 16] {
        let mut bits = [0u64; 16];
        for (w, chunk) in d[z << LN..(z + 1) << LN].as_chunks::<64>().0.iter().enumerate() {
            bits[w] = below_bits16(chunk, tq);
        }
        bits
    };
    let (mut above, mut here) = (row_bits(n - 1), row_bits(0));
    for z in 0..n {
        row_start.push(runs.len() as u32);
        let next = row_bits((z + 1) & (n - 1));
        let bits = if area >= 2 { unisolated_n(&above, &here, &next, words) } else { here };
        (above, here) = (here, next);
        let p0 = if z > 0 { row_start[z - 1] as usize } else { 0 };
        let (mut c, mut j) = (0usize, p0);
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
            // a run touching the previous row's (8-connected) joins its region; only a run
            // starting a region takes a label
            let mut lab = u32::MAX;
            if z > 0 {
                let p1 = row_start[z] as usize;
                while j < p1 && runs[j].e < s0 as u32 {
                    j += 1;
                }
                let mut k = j;
                while k < p1 && runs[k].s <= c as u32 {
                    let r = find(rparent, runs[k].l);
                    lab = if lab == u32::MAX { r } else { union_area(rparent, rarea, lab, r) };
                    k += 1;
                }
            }
            if lab == u32::MAX {
                lab = rparent.len() as u32;
                rparent.push(lab);
                rarea.push((c - s0) as u32);
            } else {
                rarea[lab as usize] += (c - s0) as u32;
            }
            runs.push(Run { s: s0 as u32, e: c as u32, l: lab });
        }
        let (a, b) = (row_start[z] as usize, runs.len());
        if b > a {
            // the row wraps around; so do its diagonals to the previous row
            let (fa, la) = (runs[a], runs[b - 1]);
            if fa.s == 0 && la.e == n as u32 {
                union_area(rparent, rarea, fa.l, la.l);
            }
            if z > 0 && a > p0 {
                let (fb, lb) = (runs[p0], runs[a - 1]);
                if fa.s == 0 && lb.e == n as u32 {
                    union_area(rparent, rarea, fa.l, lb.l);
                }
                if la.e == n as u32 && fb.s == 0 {
                    union_area(rparent, rarea, la.l, fb.l);
                }
            }
        }
    }
    row_start.push(runs.len() as u32);
    // the last row meets the first
    let (f0, f1, l0, l1) = (row_start[0] as usize, row_start[1] as usize, row_start[n - 1] as usize, row_start[n] as usize);
    join_area(&runs[l0..l1], &runs[f0..f1], rparent, rarea, n as u32);
    work[0] += runs.len() as u64;
    // no region reaches `area`: nothing to gather (the roots hold the regions' areas)
    if rarea.iter().all(|&a| a < area) {
        work[3] += t0.elapsed().as_nanos() as u64;
        return None;
    }
    // the cells of the regions that can reach `area`
    let t1 = std::time::Instant::now();
    cells.clear();
    for z in 0..n {
        for &r in &runs[row_start[z] as usize..row_start[z + 1] as usize] {
            if rarea[find(rparent, r.l) as usize] >= area {
                for x in r.s as usize..r.e as usize {
                    let i = (z << LN) | x;
                    cells.push((dq(d[i]), i as u32));
                }
            }
        }
    }
    let t2 = std::time::Instant::now();
    work[1] += cells.len() as u64;
    if cells.is_empty() {
        return None;
    }
    // the cells below `floor` (at most the level: every region there is smaller than `area`)
    // first, joined in any order; the others counting-sorted into value buckets, each sorted
    // when it is reached
    let mut below = 0;
    for t in 0..cells.len() {
        if cells[t].0 < floor {
            cells.swap(below, t);
            below += 1;
        }
    }
    const NB: usize = 64;
    let mut start = [0u32; NB + 1];
    if below < cells.len() {
        let lo = cells[below..].iter().map(|c| c.0).fold(f32::MAX, f32::min);
        let scale = NB as f32 / (cut - lo).max(1e-6);
        let key = |v: f32| (((v - lo) * scale) as usize).min(NB - 1);
        for c in cells[below..].iter() {
            start[key(c.0) + 1] += 1;
        }
        for b in 0..NB {
            start[b + 1] += start[b];
        }
        tmp.clear();
        tmp.resize(cells.len() - below, (0.0, 0));
        let mut fill = start;
        for &c in cells[below..].iter() {
            let b = key(c.0);
            tmp[fill[b] as usize] = c;
            fill[b] += 1;
        }
        cells[below..].copy_from_slice(tmp);
    }
    let t3 = std::time::Instant::now();
    // (grown only: the tori of both sizes share it, and every entry is MAX between calls)
    if slot.len() < n * n {
        slot.resize(n * n, u32::MAX);
    }
    lp.clear();
    ls.clear();
    let m = n - 1;
    // a cell's region after joining it (the k-th cell, at i)
    let join = |k: usize, i: usize, slot: &mut [u32], lp: &mut Vec<u32>, ls: &mut Vec<u32>| -> u32 {
        slot[i] = k as u32;
        lp.push(k as u32);
        ls.push(1);
        let (x, z) = (i & m, i >> LN);
        let mut root = k as u32;
        for (dx, dz) in [(m, m), (0, m), (1, m), (m, 0), (1, 0), (m, 1), (0, 1), (1, 1)] {
            let j = slot[(((z + dz) & m) << LN) | ((x + dx) & m)];
            if j == u32::MAX {
                continue;
            }
            let rj = find(lp, j);
            if rj != root {
                let (big, small) = if ls[root as usize] >= ls[rj as usize] { (root, rj) } else { (rj, root) };
                lp[small as usize] = big;
                ls[big as usize] += ls[small as usize];
                root = big;
            }
        }
        ls[root as usize]
    };
    let mut largest = 0;
    for (k, c) in cells[..below].iter().enumerate() {
        largest = largest.max(join(k, c.1 as usize, slot, lp, ls));
    }
    let mut level = None;
    let mut joined = below;
    if largest < area {
        'buckets: for b in 0..NB {
            let (b0, b1) = (below + start[b] as usize, below + start[b + 1] as usize);
            cells[b0..b1].sort_unstable_by(|a, b| a.0.total_cmp(&b.0));
            for (t, c) in cells.iter().enumerate().take(b1).skip(b0) {
                joined += 1;
                if join(t, c.1 as usize, slot, lp, ls) >= area {
                    level = Some(c.0);
                    break 'buckets;
                }
            }
        }
    }
    for &(_, i) in cells.iter() {
        slot[i as usize] = u32::MAX;
    }
    let t4 = std::time::Instant::now();
    work[2] += joined as u64;
    for (k, (a, b)) in [(t0, t1), (t1, t2), (t2, t3), (t3, t4)].into_iter().enumerate() {
        work[3 + k] += (b - a).as_nanos() as u64;
    }
    if largest >= area {
        // `floor` was not below the level after all: every cell in value order
        return level_at_n::<LN>(d, cut, area, f32::NEG_INFINITY, lc);
    }
    level
}

/// The level at which the largest low region (8-connected, wrapping) of a 512-block torus
/// (`Scratch::tori` after a coarse scan) first reaches each of `areas` (cells, increasing) into
/// `out`, and the largest region's area below each of `levels` (increasing, at most `top`) into
/// `sizes`: the sublevel sets' merge tree over the cells below `top`, read in value order (an
/// area not reached below `top` reads `top`).
#[allow(clippy::too_many_arguments)]
pub fn lcurve(d: &[i16], top: f32, areas: &[u32], out: &mut [f32], levels: &[f32], sizes: &mut [u32], lc: &mut LCurve) {
    let LCurve { cells, parent, size, active, .. } = lc;
    cells.clear();
    cells.extend(d.iter().enumerate().map(|(i, &v)| (dq(v), i as u32)).filter(|&(v, _)| v < top));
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
    pub fn tori(&self) -> (&[i16], &[i16]) {
        (&self.d1, &self.d2)
    }

    /// The last world's largest basin in each torus (cells of the basin grid).
    pub fn basin_areas(&self) -> (u32, u32) {
        let max = |b: &[Basin]| b.iter().map(|b| b.area).max().unwrap_or(0);
        (max(&self.b1), max(&self.b2))
    }

    /// World `seed`'s two tori as the passes for the basins' areas alone make them (no early
    /// stop: every row; fixed point unless `float_bits`), for timing them (`mushroom tori`):
    /// each torus's largest basin below `below`.
    pub fn area_passes(&mut self, seed: i64, below: f32) -> (u32, u32) {
        self.world.seed(seed);
        (torus::<9>(self, false, below, false, true, false, u32::MAX), torus::<9>(self, true, below, false, true, false, u32::MAX))
    }

    /// World `seed`'s two tori on the 2^ls-block grid (10 or 11; strip by strip): each one's
    /// largest basin below `below`, in cells of that grid (`mushroom coarse`).
    pub fn coarse_basins(&mut self, seed: i64, below: f32, ls: u32) -> (u32, u32) {
        self.world.seed(seed);
        if ls == 11 {
            return (torus::<11>(self, false, below, true, true, true, u32::MAX), torus::<11>(self, true, below, true, true, true, u32::MAX));
        }
        (torus::<10>(self, false, below, true, true, true, u32::MAX), torus::<10>(self, true, below, true, true, true, u32::MAX))
    }

    /// World `seed`'s torus on the 1,024-block grid (`coarse_octaves`; f32 strip passes): the
    /// level, to 0.001, at which its largest basin first reaches `area` cells of that grid
    /// (`mushroom coarse-phi`).
    pub fn coarse_level(&mut self, seed: i64, second: bool, area: u32) -> f32 {
        self.world.seed(seed);
        // the largest basin below `hi` reaches the area, below `lo` it does not
        let (mut lo, mut hi) = (-1.6f32, 0.4f32);
        while hi - lo > 0.001 {
            let mid = 0.5 * (lo + hi);
            if torus::<10>(self, second, mid, true, true, true, u32::MAX) >= area {
                hi = mid;
            } else {
                lo = mid;
            }
        }
        hi
    }

    /// Whether world `seed` passes both coarse pre-tests (`Opts::pre_area`, `pre_area2`).
    #[cfg(all(target_arch = "x86_64", target_feature = "avx512vbmi"))]
    pub fn pretests(&mut self, seed: i64, o: &Opts) -> bool {
        self.world.seed_lazy(seed);
        pretest(self, true, o.pre_below2, o.pre_area2) >= o.pre_area2 && pretest(self, false, o.pre_below, o.pre_area) >= o.pre_area
    }

    /// (no pre-tests without AVX-512 VBMI)
    #[cfg(not(all(target_arch = "x86_64", target_feature = "avx512vbmi")))]
    pub fn pretests(&mut self, _seed: i64, _o: &Opts) -> bool {
        true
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
    #[cfg(all(target_arch = "x86_64", target_feature = "avx512vbmi"))]
    fn the_class_tori_match_the_strip_tori() {
        // (the passes for the areas alone in f32 here: `the_fixed_point_bits_hold_the_f32_ones`
        // checks fixed point against them)
        let (mut fast, mut slow) = (Scratch { float_bits: true, ..Scratch::default() }, Scratch { slow: true, ..Scratch::default() });
        for seed in [1, 4025, 300122200, 239916953] {
            fast.world.seed(seed);
            slow.world.seed(seed);
            for second in [false, true] {
                let (a, b) = (torus::<9>(&mut fast, second, -0.6, true, true, true, u32::MAX), torus::<9>(&mut slow, second, -0.6, true, true, true, u32::MAX));
                let (df, ds) = if second { (&fast.d2, &slow.d2) } else { (&fast.d1, &slow.d1) };
                // the stores differ by at most a step where a value sits on a rounding boundary
                let worst = df.iter().zip(ds.iter()).map(|(x, y)| (*x as i32 - *y as i32).abs()).max().unwrap();
                assert!(worst <= 1, "seed {seed}, torus {}: stored values differ by {worst} steps", second as u8 + 1);
                assert_eq!(a, b, "seed {seed}, torus {}: the largest basin", second as u8 + 1);
                // a pass for the basins' areas alone (by x classes, `band0::<true>`) labels the
                // same basins
                let areas = |sc: &Scratch| {
                    let mut v: Vec<u32> = if second { &sc.b2 } else { &sc.b1 }.iter().map(|b| b.area).collect();
                    v.sort_unstable();
                    v
                };
                let full = areas(&fast);
                assert_eq!(torus::<9>(&mut fast, second, -0.6, false, true, false, u32::MAX), a, "seed {seed}, torus {}: the areas pass's largest basin", second as u8 + 1);
                assert_eq!(areas(&fast), full, "seed {seed}, torus {}: the areas pass's basins", second as u8 + 1);
                // stopping at a component of `stop` cells: never above the largest basin's area,
                // always at 1 cell; at its area, unless it spans the halves' or the wrap's joins
                // (made after the rows)
                assert_eq!(torus::<9>(&mut fast, second, -0.6, false, true, false, a + 1), a, "seed {seed}, torus {}: no stop at {} cells", second as u8 + 1, a + 1);
                assert_eq!(torus::<9>(&mut fast, second, -0.6, false, true, false, 1), u32::MAX, "seed {seed}, torus {}: the stop at 1 cell", second as u8 + 1);
                let s = torus::<9>(&mut fast, second, -0.6, false, true, false, a);
                assert!(s == u32::MAX || s == a, "seed {seed}, torus {}: the stop at {a} cells gave {s}", second as u8 + 1);
            }
        }
    }

    #[test]
    #[cfg(all(target_arch = "x86_64", target_feature = "avx512vbmi"))]
    fn the_fixed_point_bits_hold_the_f32_ones() {
        // the passes for the areas alone in fixed point (`band0w`, the bound GUARD steps up)
        // against f32: every f32 cell below the bound is one in fixed point, so no world the f32
        // pass lets through is stopped, and the guard adds few cells
        let (mut fixed, mut float) = (Scratch::default(), Scratch { float_bits: true, ..Scratch::default() });
        let (mut extra, mut cells) = (0u64, 0u64);
        for seed in [1, 4025, 300122200, 239916953, 2653270166] {
            fixed.world.seed(seed);
            float.world.seed(seed);
            for second in [false, true] {
                for below in [-0.6f32, -0.5] {
                    let a = torus::<9>(&mut float, second, below, false, true, false, u32::MAX);
                    let f: Vec<[u64; 16]> = ROWS.with(|v| v.borrow().clone());
                    let b = torus::<9>(&mut fixed, second, below, false, true, false, u32::MAX);
                    let w: Vec<[u64; 16]> = ROWS.with(|v| v.borrow().clone());
                    for (z, (rf, rw)) in f.iter().zip(&w).enumerate() {
                        for (x, (bf, bw)) in rf.iter().zip(rw).enumerate() {
                            assert_eq!(bf & !bw, 0, "seed {seed}, torus {}, below {below}: row {z} word {x}: f32 cells fixed point misses", second as u8 + 1);
                            extra += (bw & !bf).count_ones() as u64;
                            cells += bf.count_ones() as u64;
                        }
                    }
                    assert!(b >= a, "seed {seed}, torus {}, below {below}: the fixed-point largest basin {b} under f32's {a}", second as u8 + 1);
                }
            }
        }
        assert!(cells > 0 && extra * 20 < cells, "the guard added {extra} cells to f32's {cells}");
    }

    #[test]
    #[cfg(all(target_arch = "x86_64", target_feature = "avx512vbmi"))]
    fn the_coarse_store_holds_the_f32_coarse_levels() {
        // the stored fields' levels (taken GUARD steps lower) are at most f32's and within 0.01
        let g = GUARD as f32 / FX;
        let mut sc = Scratch { coarse_octaves: 2, ..Default::default() };
        for seed in [1, 2, 3, 4025, 2653270166] {
            sc.world.seed(seed);
            for (second, area) in [(false, 8), (true, 8), (false, 4), (true, 12)] {
                coarse_store(&mut sc, second);
                let d = std::mem::take(&mut sc.cd);
                let fast = level_at_n::<9>(&d, 0.5, area, f32::NEG_INFINITY, &mut sc.lc).expect("a level") - g;
                sc.cd = d;
                let f32_level = sc.coarse_level(seed, second, area);
                assert!(fast <= f32_level && fast >= f32_level - 0.01, "seed {seed}, torus {}, area {area}: the stored field's level {fast}, f32's {f32_level}", second as u8 + 1);
                sc.world.seed(seed);
            }
        }
    }

    #[test]
    #[cfg(all(target_arch = "x86_64", target_feature = "avx512vbmi"))]
    fn realize8_holds_realize() {
        // every lane's realizations as `realize` makes them (or the lane marked for it)
        let tab = RealTab::new(2000.0);
        let (mut state, mut more) = (12345u64, 0);
        let mut next = || {
            state = state.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            state >> 11
        };
        for _ in 0..20_000 {
            let u = (next() % P as u64) as i64;
            let a: [f64; 8] = std::array::from_fn(|_| (next() % (1 << 30)) as f64 / (1 << 30) as f64 * PF);
            // SAFETY: AVX-512 is enabled; the stores fill local arrays
            let (xs, es, oks, m) = tab.realize8(u, unsafe { _mm512_loadu_pd(a.as_ptr()) });
            let (mut xa, mut ea) = ([[0i64; 8]; 2], [[0f64; 8]; 2]);
            for s in 0..2 {
                unsafe {
                    _mm512_storeu_si512(xa[s].as_mut_ptr() as *mut _, xs[s]);
                    _mm512_storeu_pd(ea[s].as_mut_ptr(), es[s]);
                }
            }
            for (l, &al) in a.iter().enumerate() {
                if m >> l & 1 != 0 {
                    more += 1;
                    continue;
                }
                let mut out = [(0i64, 0f64); 8];
                let n = tab.realize(u, al, &mut out);
                let lanes: Vec<(i64, f64)> = (0..2).filter(|&s| oks[s] >> l & 1 != 0).map(|s| (xa[s][l], ea[s][l])).collect();
                assert_eq!(lanes, out[..n].to_vec(), "u {u}, a {al}");
            }
        }
        // (1.8% of lanes: bins with three candidates sit where two copies' windows meet a third's)
        assert!(more < 20_000 * 8 / 20, "{more} lanes with a third candidate");
    }

    #[test]
    #[cfg(all(target_arch = "x86_64", target_feature = "avx512vbmi"))]
    fn coarse8_holds_coarse_at() {
        // the same value to the bit, anywhere in the world
        let (mut w, mut c8) = (World::default(), Coarse8::default());
        let mut state = 99u64;
        let mut next = || {
            state = state.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            state >> 11
        };
        for seed in [1, 4025, 2653270166, 9460184691] {
            w.seed(seed);
            c8.set(&w);
            for _ in 0..20_000 {
                let (x, z) = ((next() % 60_000_000) as i64 - 30_000_000, (next() % 60_000_000) as i64 - 30_000_000);
                assert_eq!(c8.at(x, z).to_bits(), coarse_at(&w, x, z).to_bits(), "seed {seed} at {x} {z}");
            }
        }
    }

    // `pretest` exists only with VBMI
    #[cfg(all(target_arch = "x86_64", target_feature = "avx512vbmi"))]
    #[test]
    fn the_pretest_holds_the_f32_coarse_basins() {
        // the fast pre-test (fixed point, the 512-block grid's even samples, its bound GUARD
        // steps up) against the f32 strip passes on the 1,024-block grid that calibrated it: never
        // a smaller largest basin, and a stop at that basin's area always reached
        let mut sc = Scratch::default();
        let mut strip = Scratch { coarse_octaves: 2, ..Scratch::default() };
        for seed in [1, 4025, 300122200, 239916953, 2653270166, 5191938938] {
            sc.world.seed(seed);
            strip.world.seed(seed);
            for second in [false, true] {
                for below in [-0.45f32, -0.6] {
                    let a = torus::<10>(&mut strip, second, below, true, true, true, u32::MAX);
                    let b = pretest(&mut sc, second, below, u32::MAX);
                    assert!(b >= a && b <= a + a / 4 + 2, "seed {seed}, torus {}, below {below}: the pre-test's largest basin {b}, f32's {a}", second as u8 + 1);
                    assert_eq!(pretest(&mut sc, second, below, a.max(1)), u32::MAX, "seed {seed}, torus {}, below {below}: no stop at {a} cells", second as u8 + 1);
                }
            }
        }
    }

    #[test]
    fn the_coarse_scan_finds_the_record() {
        let mut sc = Scratch::default();
        scan(300122200, &Opts::default(), &mut sc);
        assert_eq!(sc.islands[0].cells, 445_774, "seed 300122200's 7.132m island");
    }
}
