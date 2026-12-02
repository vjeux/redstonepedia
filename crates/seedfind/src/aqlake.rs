//! Aquifer lava lakes (y -50..-11). Partially flooded aquifer cells of a lava macro cell fill a
//! cavern up to their level (about -20 for the cells located in y -40..-1), so a big cavern at
//! y ~ -30 becomes a lava lake where the aquifer says so. The cavern (cheese + layer) is the same in
//! every copy of a pair alignment (every 331 period blocks); the aquifer noises are not: each copy
//! is a separate draw. A cheap score per copy: the cavern's open points at y -30 that sit in a
//! lava macro cell (|aquifer_lava| > 0.3 at (x/64, y/40, z/64): `Aquifer.computeFluidType`) with a
//! partially flooded floodedness ((0.4, 0.8] at the point: `computeSurfaceLevel` below land).

use crate::noise::NormalNoise;
use crate::sea::{NoiseSpec, SeaParams, make_noise, proxy_g};

pub struct AqNoises {
    pub lava: NormalNoise,
    pub flood: NormalNoise,
    pub spread: NormalNoise,
}

impl AqNoises {
    pub fn new(seed: u64) -> Self {
        let lava = make_noise(
            seed,
            &NoiseSpec { name: "minecraft:aquifer_lava".into(), first_octave: -1, amplitudes: vec![1.0], xz_scale: 1.0, y_scale: 1.0 },
        );
        let flood = make_noise(
            seed,
            &NoiseSpec {
                name: "minecraft:aquifer_fluid_level_floodedness".into(),
                first_octave: -7,
                amplitudes: vec![1.0],
                xz_scale: 1.0,
                y_scale: 0.67,
            },
        );
        let spread = make_noise(
            seed,
            &NoiseSpec {
                name: "minecraft:aquifer_fluid_level_spread".into(),
                first_octave: -5,
                amplitudes: vec![1.0],
                xz_scale: 1.0,
                y_scale: 0.7142857142857143,
            },
        );
        Self { lava, flood, spread }
    }

    /// The randomized fluid level of a partially flooded aquifer cell near (x, y, z)
    /// (`computeRandomizedFluidSurfaceLevel`, the surface far above): the 16 x 40 x 16 spread
    /// cell's middle (y/40 * 40 + 20) plus the spread noise x 10 quantized by 3 (-12..9).
    pub fn level_at(&self, x: i64, y: i64, z: i64) -> i64 {
        let (cx, cy, cz) = (x.div_euclid(16), y.div_euclid(40), z.div_euclid(16));
        let s = self.spread.get_value(cx as f64, cy as f64 * 0.7142857142857143, cz as f64) * 10.0;
        cy * 40 + 20 + ((s / 3.0).floor() as i64) * 3
    }

    /// The macro cell (64 x 40 x 64) of (x, y, z) picks lava.
    pub fn lava_at(&self, x: i64, y: i64, z: i64) -> bool {
        let (mx, my, mz) = (x.div_euclid(64), y.div_euclid(40), z.div_euclid(64));
        self.lava.get_value(mx as f64, my as f64, mz as f64).abs() > 0.3
    }

    /// The floodedness at (x, y, z) is in the partially flooded band (below land).
    pub fn partial_at(&self, x: i64, y: i64, z: i64) -> bool {
        let v = self.flood.get_value(x as f64, y as f64 * 0.67, z as f64).clamp(-1.0, 1.0);
        v > 0.4 && v <= 0.8
    }
}

/// The open points (offsets from (x, z), at `step`) of the cavern around (x, z) at height `y`:
/// the cheese + layer proxy (all cheese octaves) below 0, no bottom slide.
pub fn open_mask(seed: u64, p: &SeaParams, x: i64, z: i64, half: i64, step: i64, y: i32) -> Vec<(i64, i64)> {
    let cheese = make_noise(seed, &p.cheese);
    let layer = make_noise(seed, &p.layer);
    open_mask_with(&cheese, &layer, p, x, z, half, step, y)
}

/// `open_mask` with the noises given: the cheese and layer planes come from the coherent plane
/// evaluator (`accumulate_plane`, f32: ~0.7 ns per sample and octave, 50x the point sampler).
#[allow(clippy::too_many_arguments)]
pub fn open_mask_with(cheese: &NormalNoise, layer: &NormalNoise, p: &SeaParams, x: i64, z: i64, half: i64, step: i64, y: i32) -> Vec<(i64, i64)> {
    use crate::coarse::{accumulate_plane, octave_terms};
    let n = (2 * half / step + 1) as usize;
    let (x0, z0) = ((x - half) as i32, (z - half) as i32);
    let mut c = vec![0f32; n * n];
    let mut l = vec![0f32; n * n];
    for t in octave_terms(cheese, p.cheese.xz_scale, p.cheese.y_scale, p.lake_mask_octaves) {
        accumulate_plane(&t, y, x0, z0, step as i32, n, n, &mut c);
    }
    for t in octave_terms(layer, p.layer.xz_scale, p.layer.y_scale, 99) {
        accumulate_plane(&t, y, x0, z0, step as i32, n, n, &mut l);
    }
    let mut out = Vec::new();
    for iz in 0..n {
        for ix in 0..n {
            let i = iz * n + ix;
            if proxy_g(c[i] as f64, l[i] as f64) < 0.0 {
                out.push((ix as i64 * step - half, iz as i64 * step - half));
            }
        }
    }
    out
}

/// How many of the mask's points around (x, z) are lava-aquifer points at height `y`.
pub fn lake_score(aq: &AqNoises, mask: &[(i64, i64)], x: i64, z: i64, y: i64) -> usize {
    mask.iter().filter(|&&(dx, dz)| aq.lava_at(x + dx, y, z + dz) && aq.partial_at(x + dx, y, z + dz)).count()
}

/// `lake_score` that also asks the point to sit below its cell's fluid level (a partially
/// flooded cell fills only up to its randomized level: at y -22 about half the cells).
pub fn lake_score_level(aq: &AqNoises, mask: &[(i64, i64)], x: i64, z: i64, y: i64) -> usize {
    mask.iter()
        .filter(|&&(dx, dz)| {
            let (px, pz) = (x + dx, z + dz);
            aq.lava_at(px, y, pz) && aq.partial_at(px, y, pz) && y < aq.level_at(px, y, pz)
        })
        .count()
}

/// Stage A for lakes: the sea search's caverns at y = `p.y` (the caller sets it to ~-30 with a
/// threshold of 0: no bottom slide up there), each scored by its aquifer-lava area: the open
/// points (16-block grid, all cheese octaves) whose macro cell picks lava and whose floodedness
/// is partial. The candidates' `volume` is that area in blocks (`area` the cavern's).
/// The slices a lake candidate is scored on (the lake spans y -51..-11; one slice at -30 alone
/// barely ranks candidates: rank correlation with the exact lake 0.29 for these three vs 0.0
/// within a band of the -30 score).
pub const LAKE_YS: [i32; 3] = [-38, -30, -22];

pub fn scan_world_lake(seed: u64, p: &SeaParams, step: i64, caverns_scored: usize) -> Vec<crate::sea::Candidate> {
    let caverns = crate::sea::scan_world_v5(seed, p);
    let t = std::time::Instant::now();
    let aq = AqNoises::new(seed);
    let cheese = make_noise(seed, &p.cheese);
    let layer = make_noise(seed, &p.layer);
    let mut out: Vec<crate::sea::Candidate> = caverns
        .into_iter()
        .take(caverns_scored)
        .map(|mut c| {
            // each slice stands for 8 levels: the score reads as lake blocks
            let s: usize = LAKE_YS
                .iter()
                .map(|&y| {
                    let mask = open_mask_with(&cheese, &layer, p, c.x, c.z, 448, step, y);
                    lake_score(&aq, &mask, c.x, c.z, y as i64)
                })
                .sum();
            c.volume = (s as i64 * step * step * 8) as f64;
            c
        })
        .collect();
    out.sort_by(|a, b| b.volume.partial_cmp(&a.volume).unwrap());
    crate::sea::PHASE_NS[3].fetch_add(t.elapsed().as_nanos() as u64, std::sync::atomic::Ordering::Relaxed);
    out
}

/// One cavern's open grids at the lake slices (`LAKE_YS`), copy-independent: the cheese and layer
/// sums repeat at every copy of a cavern. `open[s][iz * n + ix]` at block (x0 + step ix,
/// z0 + step iz).
pub struct CavernMask {
    pub x0: i64,
    pub z0: i64,
    pub n: usize,
    pub step: i64,
    pub open: Vec<Vec<bool>>,
    pub count: usize,
}

/// The open grids of the cavern around (x, z) (`open_mask_with`'s proxy, on a grid).
#[allow(clippy::too_many_arguments)]
pub fn cavern_mask(cheese: &NormalNoise, layer: &NormalNoise, p: &SeaParams, x: i64, z: i64, half: i64, step: i64) -> CavernMask {
    use crate::coarse::{accumulate_plane, octave_terms};
    let n = (2 * half / step + 1) as usize;
    let (x0, z0) = (x - half, z - half);
    let mut open = Vec::with_capacity(LAKE_YS.len());
    let mut count = 0;
    let mut c = vec![0f32; n * n];
    let mut l = vec![0f32; n * n];
    for &y in &LAKE_YS {
        c.iter_mut().for_each(|v| *v = 0.0);
        l.iter_mut().for_each(|v| *v = 0.0);
        for t in octave_terms(cheese, p.cheese.xz_scale, p.cheese.y_scale, p.lake_mask_octaves) {
            accumulate_plane(&t, y, x0 as i32, z0 as i32, step as i32, n, n, &mut c);
        }
        for t in octave_terms(layer, p.layer.xz_scale, p.layer.y_scale, 99) {
            accumulate_plane(&t, y, x0 as i32, z0 as i32, step as i32, n, n, &mut l);
        }
        let o: Vec<bool> = c.iter().zip(&l).map(|(&c, &l)| proxy_g(c as f64, l as f64) < 0.0).collect();
        count += o.iter().filter(|&&b| b).count();
        open.push(o);
    }
    CavernMask { x0, z0, n, step, open, count }
}

/// The level-aware aquifer-lava score of a cavern at one of its copies (the mask shifted by
/// (sx, sz)): its open points whose lava macro cell picks lava, whose floodedness is partial and
/// that sit below their spread cell's fluid level. The aquifer noises are read on grids by the
/// plane evaluator (the lava macro cells, the 16-block spread cells, the floodedness per slice).
pub fn copy_score(aq: &AqNoises, m: &CavernMask, sx: i64, sz: i64) -> usize {
    use crate::coarse::{accumulate_plane, octave_terms};
    let n = m.n;
    let (x0, z0) = (m.x0 + sx, m.z0 + sz);
    let step = m.step;
    debug_assert!(step % 16 == 0);
    // lava: one value per 64 x 40 x 64 macro cell (every slice is in the macro row y -40..-1)
    let (mx0, mz0) = (x0.div_euclid(64), z0.div_euclid(64));
    let nm = ((x0 + step * (n as i64 - 1)).div_euclid(64) - mx0 + 1) as usize;
    let nmz = ((z0 + step * (n as i64 - 1)).div_euclid(64) - mz0 + 1) as usize;
    let mut lava = vec![0f32; nm * nmz];
    for t in octave_terms(&aq.lava, 1.0, 1.0, 99) {
        accumulate_plane(&t, -1, mx0 as i32, mz0 as i32, 1, nm, nmz, &mut lava);
    }
    // spread: one value per 16-block cell (row y -40..-1): the fluid level -20 + q
    let (cx0, cz0) = (x0.div_euclid(16), z0.div_euclid(16));
    let mut spread = vec![0f32; n * n];
    for t in octave_terms(&aq.spread, 1.0, 0.7142857142857143, 99) {
        accumulate_plane(&t, -1, cx0 as i32, cz0 as i32, (step / 16) as i32, n, n, &mut spread);
    }
    let mut flood = vec![0f32; n * n];
    let mut score = 0;
    for (s, &y) in LAKE_YS.iter().enumerate() {
        flood.iter_mut().for_each(|v| *v = 0.0);
        for t in octave_terms(&aq.flood, 1.0, 0.67, 99) {
            accumulate_plane(&t, y, x0 as i32, z0 as i32, step as i32, n, n, &mut flood);
        }
        let open = &m.open[s];
        for iz in 0..n {
            let mz = ((z0 + step * iz as i64).div_euclid(64) - mz0) as usize;
            for ix in 0..n {
                let i = iz * n + ix;
                if !open[i] {
                    continue;
                }
                let mx = ((x0 + step * ix as i64).div_euclid(64) - mx0) as usize;
                if lava[mz * nm + mx].abs() <= 0.3 {
                    continue;
                }
                let f = flood[i].clamp(-1.0, 1.0);
                if f <= 0.4 || f > 0.8 {
                    continue;
                }
                let level = -20 + ((spread[i] as f64 * 10.0 / 3.0).floor() as i64) * 3;
                if (y as i64) < level {
                    score += 1;
                }
            }
        }
    }
    score
}

/// Stage A for lakes, level-aware and per copy: the caverns' open grids once, then every copy's
/// aquifer (lava, floodedness, the spread's fluid level), the best copy kept per cavern. Caverns
/// are taken by decreasing open size and stop when one cannot beat the best score (its open
/// count bounds its score). Candidates: the best copy's position, `volume` = score x step^2 x 8
/// (lake blocks), `area` the cavern's open count.
pub fn scan_world_lake2(seed: u64, p: &SeaParams, step: i64, caverns_scored: usize) -> Vec<crate::sea::Candidate> {
    const COPY: i64 = 331 * 65536;
    let caverns = crate::sea::scan_world_v5(seed, p);
    let t = std::time::Instant::now();
    let aq = AqNoises::new(seed);
    let cheese = make_noise(seed, &p.cheese);
    let layer = make_noise(seed, &p.layer);
    let mut masks: Vec<(crate::sea::Candidate, CavernMask)> = Vec::new();
    for c in caverns.into_iter().take(caverns_scored) {
        // v5 may pick the same cavern at two of its copies: one mask per cavern
        let same = |a: i64, b: i64| {
            let d = (a - b).rem_euclid(COPY);
            d.min(COPY - d) < 512
        };
        if masks.iter().any(|(o, _)| same(o.x, c.x) && same(o.z, c.z)) {
            continue;
        }
        let m = cavern_mask(&cheese, &layer, p, c.x, c.z, 448, step);
        masks.push((c, m));
    }
    masks.sort_by(|a, b| b.1.count.cmp(&a.1.count));
    let mut out: Vec<crate::sea::Candidate> = Vec::new();
    let mut best = 0usize;
    for (c, m) in &masks {
        if m.count <= best && out.len() >= 8 {
            break;
        }
        let mut top: Option<(usize, i64, i64)> = None;
        for kx in -2i64..=2 {
            for kz in -2i64..=2 {
                let (cx, cz) = (c.x + kx * COPY, c.z + kz * COPY);
                if cx.abs() >= 29_999_000 || cz.abs() >= 29_999_000 {
                    continue;
                }
                let s = copy_score(&aq, m, kx * COPY, kz * COPY);
                if top.is_none_or(|t| s > t.0) {
                    top = Some((s, cx, cz));
                }
            }
        }
        if let Some((s, cx, cz)) = top {
            best = best.max(s);
            out.push(crate::sea::Candidate { seed, x: cx, z: cz, volume: (s as i64 * step * step * 8) as f64, area: m.count as f64, touches_edge: false });
        }
    }
    out.sort_by(|a, b| b.volume.partial_cmp(&a.volume).unwrap());
    crate::sea::PHASE_NS[3].fetch_add(t.elapsed().as_nanos() as u64, std::sync::atomic::Ordering::Relaxed);
    out
}
