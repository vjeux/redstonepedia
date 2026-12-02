//! Stage A of the cave-lava search: per world, find where the bottom lava sea (every open
//! block below y = -54 is lava) can be huge, using the period trick (`torus`).
//!
//! Proxy (the deep branch of the overworld's `final_density`): at the y = -56 cell corner the
//! density is open when `g < -0.234375` (bottom slide: `0.078125 + g / 3 < 0`) with
//! `g ~ caverns = 4 L^2 + clamp(0.27 + C, -1, 1)` (C = `cave_cheese`, L = `cave_layer`; the
//! sloped-cheese clamp is 0 that deep; entrances/spaghetti/noodles only open more, pillars
//! close a little: stage B evaluates everything exactly).
//!
//! Positive control: the "biggest lava sea" of the 1.18 video (seed -6927795221712720884 at
//! 9230406 / 9121965, 411,513 lava blocks) is where both cheese tori sit at their near-global
//! minima at the 256-512 block scale; its window proxy reads ~421k.

use crate::coarse::{accumulate_plane, octave_terms};
use crate::noise::NormalNoise;
use crate::rng::Xoroshiro;
use crate::torus::{NoiseTori, Torus};

#[derive(Clone, Debug)]
pub struct NoiseSpec {
    pub name: String,
    pub first_octave: i32,
    pub amplitudes: Vec<f64>,
    pub xz_scale: f64,
    pub y_scale: f64,
}

#[derive(Clone, Debug)]
pub struct SeaParams {
    pub cheese: NoiseSpec,
    pub layer: NoiseSpec,
    /// corner level sampled (-56: the corner that decides the sea)
    pub y: i32,
    /// open when the proxy g < thr
    pub thr: f64,
    /// torus sample spacing (blocks) for pair finding
    pub pair_step: i32,
    /// > 0: pair on per-octave cell means with this cell size (blocks) instead of the grid
    pub pair_cell: i64,
    /// rank pairs by the proxy with the layer at the blob centers
    pub layer_rank: bool,
    /// lowest octaves per Perlin sum used for pairing / windows
    pub pair_octaves: usize,
    pub win_octaves: usize,
    /// box-filter widths (torus samples) for blob finding
    pub scales: Vec<usize>,
    /// blobs kept per torus per scale
    pub blobs: usize,
    /// pairs evaluated in the world
    pub pairs: usize,
    /// realized alignments tried per axis per pair
    pub alts: usize,
    /// window sample spacing (blocks) and half-size (samples)
    pub win_step: i32,
    pub half: usize,
    /// world half-width (blocks)
    pub limit: f64,
    /// v2: pairs kept after the smoothed-sum ranking, coarse window half-size (cells),
    /// windows evaluated exactly
    pub prune: usize,
    pub coarse_half: usize,
    pub exact_top: usize,
    /// v3 coarse window spacing (blocks)
    pub coarse_step: f64,
    /// v3: skip a pair whose aligned centers' proxy is >= thr + this
    pub center_margin: f64,
    /// v3: find blobs on the 2 x 2 means of the cheese tori (scales halved)
    pub blob_down: bool,
    /// v5: octaves of each cheese sum the streamed blob finder uses (the patches use pair_octaves)
    pub blob_octaves: usize,
    /// v5: with blob_octaves < pair_octaves, stream blobs * blob_over candidates and re-rank
    /// them with the remaining octaves (computed at the candidates only)
    pub blob_over: usize,
    /// v5: spacing (blocks) of the refinement's box means (<= pair_step)
    pub refine_step: i32,
    /// lake mode: cheese octaves (per sum) of the lake score's open masks (the high octaves
    /// are pure noise at 32-block spacing and cost most: every sample its own lattice cell)
    pub lake_mask_octaves: usize,
    /// v5: return the coarse windows' caverns without the exact 81 x 81 windows (lake mode:
    /// the lake score reads each cavern again)
    pub coarse_only: bool,
}

impl SeaParams {
    /// 1.18-1.21 values; replaced from the 26.3 datapack when loaded.
    pub fn vanilla_guess() -> Self {
        Self {
            cheese: NoiseSpec {
                name: "minecraft:cave_cheese".into(),
                first_octave: -8,
                amplitudes: vec![0.5, 1.0, 2.0, 1.0, 2.0, 1.0, 0.0, 2.0, 0.0],
                xz_scale: 1.0,
                y_scale: 0.6666666666666666,
            },
            layer: NoiseSpec {
                name: "minecraft:cave_layer".into(),
                first_octave: -8,
                amplitudes: vec![1.0],
                xz_scale: 1.0,
                y_scale: 8.0,
            },
            y: -56,
            thr: -0.234375,
            pair_step: 32,
            pair_cell: 0,
            layer_rank: false,
            pair_octaves: 3,
            win_octaves: 4,
            scales: vec![8, 16],
            // the fleet config (v5): 64 blobs per scale, one realization per axis, 15 x 15
            // coarse windows gated on their center, blobs streamed from 2 octaves (4x
            // candidates) and re-ranked with the third
            blobs: 64,
            pairs: 40,
            alts: 1,
            win_step: 16,
            half: 40,
            limit: 29_999_000.0,
            prune: 300,
            coarse_half: 7,
            exact_top: 24,
            coarse_step: 64.0,
            center_margin: 0.15,
            blob_down: false,
            blob_octaves: 2,
            blob_over: 4,
            refine_step: 32,
            lake_mask_octaves: 3,
            coarse_only: false,
        }
    }
}

pub fn make_noise(seed: u64, s: &NoiseSpec) -> NormalNoise {
    let pos = Xoroshiro::from_seed(seed).fork_positional();
    NormalNoise::new(&mut pos.from_hash_of(&s.name), s.first_octave, &s.amplitudes)
}

/// Lava layers (y -63..=-55) of a column whose deep proxy is `g` at both the -56 and -48
/// corners (y-interpolation only).
#[inline]
pub fn lava_depth(g: f64) -> u32 {
    let v64 = 0.1171875;
    let v56 = 0.078125 + g / 3.0;
    let v48 = 0.0390625 + 2.0 * g / 3.0;
    let mut d = 0;
    for k in 1..=8 {
        if v64 + (k as f64 / 8.0) * (v56 - v64) < 0.0 {
            d += 1;
        }
    }
    if 0.875 * v56 + 0.125 * v48 < 0.0 {
        d += 1;
    }
    d
}

#[inline]
pub fn proxy_g(c: f64, l: f64) -> f64 {
    4.0 * l * l + (0.27 + c).clamp(-1.0, 1.0)
}

#[derive(Clone, Debug)]
pub struct Candidate {
    pub seed: u64,
    /// world block coords of the component's sample nearest its centroid
    pub x: i64,
    pub z: i64,
    /// estimated lava blocks (depth x step^2 over the connected component)
    pub volume: f64,
    /// estimated open columns
    pub area: f64,
    pub touches_edge: bool,
}

#[derive(Clone, Copy, Debug)]
struct Blob {
    v: f32,
    ix: usize,
    iz: usize,
}

/// Box-filtered (wrapping, width `w` samples) copy of a torus (a pooled buffer: hand it back
/// with `give_buf`).
pub fn smoothed(t: &Torus, w: usize) -> Vec<f32> {
    use crate::torus::{give_buf, take_buf};
    let n = t.n;
    let h = w / 2;
    // horizontal running sums on padded rows (no modulo in the loop)
    let mut tmp = take_buf(n * n);
    let mut pad = vec![0f32; n + w];
    for iz in 0..n {
        let row = &t.vals[iz * n..(iz + 1) * n];
        pad[..h].copy_from_slice(&row[n - h..]);
        pad[h..h + n].copy_from_slice(row);
        pad[h + n..].copy_from_slice(&row[..w - h]);
        let mut s: f32 = pad[..w].iter().sum();
        let out = &mut tmp[iz * n..(iz + 1) * n];
        for ix in 0..n {
            out[ix] = s;
            s += pad[ix + w] - pad[ix];
        }
    }
    // vertical running sums, a whole row at a time (contiguous, vectorizes)
    let inv = 1.0 / (w * w) as f32;
    let mut acc = vec![0f32; n];
    for i in 0..w {
        let r = (i + n - h) % n;
        for (a, v) in acc.iter_mut().zip(&tmp[r * n..(r + 1) * n]) {
            *a += v;
        }
    }
    let mut sm = take_buf(n * n);
    for iz in 0..n {
        for (o, a) in sm[iz * n..(iz + 1) * n].iter_mut().zip(&acc) {
            *o = a * inv;
        }
        let add = (iz + w - h) % n;
        let sub = (iz + n - h) % n;
        let (ra, rs) = (&tmp[add * n..(add + 1) * n], &tmp[sub * n..(sub + 1) * n]);
        for i in 0..n {
            acc[i] += ra[i] - rs[i];
        }
    }
    give_buf(tmp);
    sm
}

/// The `k` lowest per-block (w x w samples) minima of the smoothed torus.
fn blobs(t: &Torus, w: usize, k: usize) -> Vec<Blob> {
    let n = t.n;
    let sm = smoothed(t, w);
    let nb = n / w;
    let mut out = Vec::with_capacity(nb * nb);
    for bz in 0..nb {
        for bx in 0..nb {
            let mut best = Blob { v: f32::MAX, ix: 0, iz: 0 };
            for iz in bz * w..(bz + 1) * w {
                let row = &sm[iz * n + bx * w..iz * n + (bx + 1) * w];
                for (j, &v) in row.iter().enumerate() {
                    if v < best.v {
                        best = Blob { v, ix: bx * w + j, iz };
                    }
                }
            }
            out.push(best);
        }
    }
    crate::torus::give_buf(sm);
    let k = k.min(out.len());
    if k < out.len() {
        out.select_nth_unstable_by(k, |a, b| a.v.partial_cmp(&b.v).unwrap());
        out.truncate(k);
    }
    out.sort_by(|a, b| a.v.partial_cmp(&b.v).unwrap());
    out
}

/// The `n` world coordinates (one axis) with first-sum input `u` (mod P) whose second-sum
/// input `k X` lands closest to `v` (mod P).
pub fn realize_alts(u: f64, v: f64, period: f64, limit: f64, n: usize) -> Vec<f64> {
    let k = crate::noise::NORMAL_INPUT_FACTOR;
    let m_max = ((limit - u.abs()) / period).floor() as i64;
    let mut all: Vec<(f64, f64)> = (-m_max..=m_max)
        .map(|m| {
            let x = u + period * m as f64;
            let d = (k * x - v).rem_euclid(period);
            (d.min(period - d), x)
        })
        .filter(|(_, x)| x.abs() < limit)
        .collect();
    all.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap());
    all.into_iter().take(n).map(|(_, x)| x).collect()
}

/// The two cheese tori used for pairing: cell means (`pair_cell` > 0) or a plain sample grid.
fn pair_tori(cheese: &NormalNoise, p: &SeaParams) -> (Torus, Torus, f64) {
    let k = crate::noise::NORMAL_INPUT_FACTOR;
    if p.pair_cell > 0 {
        let a = Torus::cell_means(&cheese.first, cheese.value_factor, p.cheese.xz_scale, p.cheese.y_scale, 1.0, p.y, p.pair_octaves, p.pair_cell);
        let b = Torus::cell_means(&cheese.second, cheese.value_factor, p.cheese.xz_scale, p.cheese.y_scale, k, p.y, p.pair_octaves, p.pair_cell);
        (a, b, p.pair_cell as f64 * 0.5)
    } else {
        let c = NoiseTori::new(cheese, p.cheese.xz_scale, p.cheese.y_scale, p.y, p.pair_step, p.pair_octaves);
        (c.first, c.second, 0.0)
    }
}

/// Stage A for one world: candidate sea locations, best first.
pub fn scan_world(seed: u64, p: &SeaParams) -> Vec<Candidate> {
    let cheese = make_noise(seed, &p.cheese);
    let layer = make_noise(seed, &p.layer);
    let (t1, t2, off) = pair_tori(&cheese, p);
    let per = t1.period as f64;
    let st = t1.step as f64;
    // the layer on the same grid (its value at a blob joins the pair ranking)
    let lt = if p.layer_rank {
        let k = crate::noise::NORMAL_INPUT_FACTOR;
        let ls = &p.layer;
        Some(if p.pair_cell > 0 {
            (
                Torus::cell_means(&layer.first, layer.value_factor, ls.xz_scale, ls.y_scale, 1.0, p.y, 1, p.pair_cell),
                Torus::cell_means(&layer.second, layer.value_factor, ls.xz_scale, ls.y_scale, k, p.y, 1, p.pair_cell),
            )
        } else {
            (
                Torus::sample(&layer.first, layer.value_factor, ls.xz_scale, ls.y_scale, 1.0, p.y, p.pair_step, 1),
                Torus::sample(&layer.second, layer.value_factor, ls.xz_scale, ls.y_scale, k, p.y, p.pair_step, 1),
            )
        })
    } else {
        None
    };
    // candidate pairs over all scales, by smoothed sum (or by the proxy with the layer)
    let mut pairs: Vec<(f32, f64, f64, f64, f64)> = Vec::new();
    for &w in &p.scales {
        let a = blobs(&t1, w, p.blobs);
        let b = blobs(&t2, w, p.blobs);
        for ba in &a {
            for bb in &b {
                let score = match &lt {
                    Some((l1, l2)) => {
                        let l = l1.grid(ba.ix, ba.iz) + l2.grid(bb.ix, bb.iz);
                        4.0 * l * l + (0.27 + ba.v + bb.v).clamp(-1.0, 1.0)
                    }
                    None => ba.v + bb.v,
                };
                pairs.push((
                    score,
                    ba.ix as f64 * st + off,
                    ba.iz as f64 * st + off,
                    bb.ix as f64 * st + off,
                    bb.iz as f64 * st + off,
                ));
            }
        }
    }
    pairs.sort_by(|x, y| x.0.partial_cmp(&y.0).unwrap());
    let mut chosen: Vec<(f64, f64, f64, f64)> = Vec::new();
    for &(_, ua, va, ub, vb) in &pairs {
        if chosen.len() >= p.pairs {
            break;
        }
        let near = |a: f64, b: f64| (a - b).abs() < 256.0 || (a - b).abs() > per - 256.0;
        if chosen.iter().any(|q| near(q.0, ua) && near(q.1, va) && near(q.2, ub) && near(q.3, vb)) {
            continue;
        }
        chosen.push((ua, va, ub, vb));
    }
    let mut out: Vec<Candidate> = Vec::new();
    for &(ua, va, ub, vb) in &chosen {
        for &x in &realize_alts(ua, ub, per, p.limit, p.alts) {
            for &z in &realize_alts(va, vb, per, p.limit, p.alts) {
                if let Some(cand) = evaluate_window(seed, &cheese, &layer, x as i64, z as i64, p) {
                    out.push(cand);
                }
            }
        }
    }
    out.sort_by(|x, y| y.volume.partial_cmp(&x.volume).unwrap());
    let mut kept: Vec<Candidate> = Vec::new();
    for cnd in out {
        if !kept.iter().any(|k| (k.x - cnd.x).abs() < 1024 && (k.z - cnd.z).abs() < 1024) {
            kept.push(cnd);
        }
    }
    kept
}

/// Proxy on a (2 half + 1)^2 sample window centered at world block (x, z), evaluated from the
/// noises directly (coherent f32 planes): the largest open component's estimated volume.
pub fn evaluate_window(seed: u64, cheese: &NormalNoise, layer: &NormalNoise, x: i64, z: i64, p: &SeaParams) -> Option<Candidate> {
    let st = p.win_step;
    let w = 2 * p.half + 1;
    let x0 = (x - p.half as i64 * st as i64) as i32;
    let z0 = (z - p.half as i64 * st as i64) as i32;
    let mut cv = vec![0f32; w * w];
    let mut lv = vec![0f32; w * w];
    for t in octave_terms(cheese, p.cheese.xz_scale, p.cheese.y_scale, p.win_octaves) {
        accumulate_plane(&t, p.y, x0, z0, st, w, w, &mut cv);
    }
    for t in octave_terms(layer, p.layer.xz_scale, p.layer.y_scale, p.win_octaves) {
        accumulate_plane(&t, p.y, x0, z0, st, w, w, &mut lv);
    }
    let mut depth = vec![0u8; w * w];
    for i in 0..w * w {
        let g = proxy_g(cv[i] as f64, lv[i] as f64);
        if g < p.thr {
            depth[i] = lava_depth(g) as u8;
        }
    }
    let (vol, area, edge, cell) = largest_component(&depth, w)?;
    let (cx, cz) = (cell % w, cell / w);
    let stf = st as f64;
    Some(Candidate {
        seed,
        x: x0 as i64 + (cx as i64) * st as i64,
        z: z0 as i64 + (cz as i64) * st as i64,
        volume: vol as f64 * stf * stf,
        area: area as f64 * stf * stf,
        touches_edge: edge,
    })
}

/// Largest (by summed depth) 4-connected component of `depth > 0` on a w x w grid:
/// (volume units, area cells, touches edge, a cell near its centroid).
pub fn largest_component(depth: &[u8], w: usize) -> Option<(u64, u64, bool, usize)> {
    thread_local! {
        static SCRATCH: std::cell::RefCell<(Vec<bool>, Vec<usize>, Vec<usize>)> = const { std::cell::RefCell::new((Vec::new(), Vec::new(), Vec::new())) };
    }
    SCRATCH.with(|s| {
        let mut s = s.borrow_mut();
        let (seen, stack, members) = &mut *s;
        seen.clear();
        seen.resize(w * w, false);
        stack.clear();
        largest_component_in(depth, w, seen, stack, members)
    })
}

fn largest_component_in(depth: &[u8], w: usize, seen: &mut [bool], stack: &mut Vec<usize>, members: &mut Vec<usize>) -> Option<(u64, u64, bool, usize)> {
    let mut best: Option<(u64, u64, bool, usize)> = None;
    for s in 0..w * w {
        if depth[s] == 0 || seen[s] {
            continue;
        }
        let (mut vol, mut area, mut edge) = (0u64, 0u64, false);
        let (mut sx, mut sz) = (0u64, 0u64);
        members.clear();
        seen[s] = true;
        stack.push(s);
        while let Some(q) = stack.pop() {
            vol += depth[q] as u64;
            area += 1;
            members.push(q);
            let (qx, qz) = (q % w, q / w);
            sx += qx as u64;
            sz += qz as u64;
            if qx == 0 || qz == 0 || qx == w - 1 || qz == w - 1 {
                edge = true;
            }
            let mut push = |r: usize| {
                if depth[r] > 0 && !seen[r] {
                    seen[r] = true;
                    stack.push(r);
                }
            };
            if qx > 0 {
                push(q - 1);
            }
            if qx + 1 < w {
                push(q + 1);
            }
            if qz > 0 {
                push(q - w);
            }
            if qz + 1 < w {
                push(q + w);
            }
        }
        if best.map_or(true, |b| vol > b.0) {
            let (mx, mz) = ((sx / area) as i64, (sz / area) as i64);
            let cell = *members
                .iter()
                .min_by_key(|&&q| {
                    let (qx, qz) = ((q % w) as i64, (q / w) as i64);
                    (qx - mx).pow(2) + (qz - mz).pow(2)
                })
                .unwrap();
            best = Some((vol, area, edge, cell));
        }
    }
    best
}

/// The four tori of a world for stage A v2 (cell means): cheese first/second, layer
/// first/second. Values sit at cell centers.
pub struct WorldTori {
    pub c1: Torus,
    pub c2: Torus,
    pub l1: Torus,
    pub l2: Torus,
    pub cell: f64,
}

impl WorldTori {
    pub fn new(cheese: &NormalNoise, layer: &NormalNoise, p: &SeaParams, cell: i64) -> Self {
        let k = crate::noise::NORMAL_INPUT_FACTOR;
        let cs = &p.cheese;
        let ls = &p.layer;
        Self {
            c1: Torus::cell_means(&cheese.first, cheese.value_factor, cs.xz_scale, cs.y_scale, 1.0, p.y, p.pair_octaves, cell),
            c2: Torus::cell_means(&cheese.second, cheese.value_factor, cs.xz_scale, cs.y_scale, k, p.y, p.pair_octaves, cell),
            l1: Torus::cell_means(&layer.first, layer.value_factor, ls.xz_scale, ls.y_scale, 1.0, p.y, 1, cell),
            l2: Torus::cell_means(&layer.second, layer.value_factor, ls.xz_scale, ls.y_scale, k, p.y, 1, cell),
            cell: cell as f64,
        }
    }

    /// (cheese, layer) at world block (x, z) from the tori (bilinear between cell centers).
    #[inline]
    pub fn at(&self, x: f64, z: f64) -> (f64, f64) {
        let k = crate::noise::NORMAL_INPUT_FACTOR;
        let h = self.cell * 0.5;
        let (x1, z1) = (x - h, z - h);
        let (x2, z2) = (k * x - h, k * z - h);
        (
            self.c1.at(x1, z1) as f64 + self.c2.at(x2, z2) as f64,
            self.l1.at(x1, z1) as f64 + self.l2.at(x2, z2) as f64,
        )
    }

    /// Coarse window (one sample per cell): largest component's (volume, x, z).
    pub fn coarse(&self, x: f64, z: f64, half: usize, thr: f64) -> (f64, f64, f64) {
        let w = 2 * half + 1;
        let mut depth = vec![0u8; w * w];
        for iz in 0..w {
            for ix in 0..w {
                let bx = x + (ix as f64 - half as f64) * self.cell;
                let bz = z + (iz as f64 - half as f64) * self.cell;
                let (c, l) = self.at(bx, bz);
                let g = proxy_g(c, l);
                if g < thr {
                    depth[iz * w + ix] = lava_depth(g) as u8;
                }
            }
        }
        match largest_component(&depth, w) {
            Some((vol, _, _, cell)) => {
                let (cx, cz) = (cell % w, cell / w);
                (
                    vol as f64 * self.cell * self.cell,
                    x + (cx as f64 - half as f64) * self.cell,
                    z + (cz as f64 - half as f64) * self.cell,
                )
            }
            None => (0.0, x, z),
        }
    }
}

/// Stage A v2: blob pairs ranked by smoothed sum, every pair's realized alignments scored on
/// a coarse window read from the tori, then the best few evaluated from the noises.
pub fn scan_world_v2(seed: u64, p: &SeaParams) -> Vec<Candidate> {
    let cheese = make_noise(seed, &p.cheese);
    let layer = make_noise(seed, &p.layer);
    let cell = if p.pair_cell > 0 { p.pair_cell } else { 64 };
    let wt = WorldTori::new(&cheese, &layer, p, cell);
    let per = wt.c1.period as f64;
    let st = wt.c1.step as f64;
    let off = st * 0.5;
    let mut pairs: Vec<(f32, f64, f64, f64, f64)> = Vec::new();
    for &w in &p.scales {
        let a = blobs(&wt.c1, w, p.blobs);
        let b = blobs(&wt.c2, w, p.blobs);
        for ba in &a {
            for bb in &b {
                pairs.push((
                    ba.v + bb.v,
                    ba.ix as f64 * st + off,
                    ba.iz as f64 * st + off,
                    bb.ix as f64 * st + off,
                    bb.iz as f64 * st + off,
                ));
            }
        }
    }
    pairs.sort_by(|x, y| x.0.partial_cmp(&y.0).unwrap());
    let mut chosen: Vec<(f64, f64, f64, f64)> = Vec::new();
    for &(_, ua, va, ub, vb) in &pairs {
        if chosen.len() >= p.prune {
            break;
        }
        let near = |a: f64, b: f64| (a - b).abs() < 192.0 || (a - b).abs() > per - 192.0;
        if chosen.iter().any(|q| near(q.0, ua) && near(q.1, va) && near(q.2, ub) && near(q.3, vb)) {
            continue;
        }
        chosen.push((ua, va, ub, vb));
    }
    // coarse scores of every realized alignment
    let mut coarse: Vec<(f64, f64, f64)> = Vec::new();
    for &(ua, va, ub, vb) in &chosen {
        let xs = realize_alts(ua, ub, per, p.limit, p.alts);
        let zs = realize_alts(va, vb, per, p.limit, p.alts);
        for &x in &xs {
            for &z in &zs {
                let (v, cx, cz) = wt.coarse(x, z, p.coarse_half, p.thr);
                if v > 0.0 {
                    coarse.push((v, cx, cz));
                }
            }
        }
    }
    coarse.sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap());
    let mut picked: Vec<(f64, f64)> = Vec::new();
    for &(_, x, z) in &coarse {
        if picked.len() >= p.exact_top {
            break;
        }
        if picked.iter().any(|q| (q.0 - x).abs() < 512.0 && (q.1 - z).abs() < 512.0) {
            continue;
        }
        picked.push((x, z));
    }
    let mut out: Vec<Candidate> = picked
        .iter()
        .filter_map(|&(x, z)| evaluate_window(seed, &cheese, &layer, x as i64, z as i64, p))
        .collect();
    out.sort_by(|x, y| y.volume.partial_cmp(&x.volume).unwrap());
    let mut kept: Vec<Candidate> = Vec::new();
    for cnd in out {
        if !kept.iter().any(|k| (k.x - cnd.x).abs() < 1024 && (k.z - cnd.z).abs() < 1024) {
            kept.push(cnd);
        }
    }
    kept
}

/// Cheap world score for the cascade: the lowest smoothed value of each cheese torus (cell
/// means), summed, at each of `scales` (cells). Lower = more promising.
pub fn world_score(seed: u64, p: &SeaParams, cell: i64, scales: &[usize]) -> Vec<f32> {
    let cheese = make_noise(seed, &p.cheese);
    let k = crate::noise::NORMAL_INPUT_FACTOR;
    let cs = &p.cheese;
    let t1 = Torus::cell_means(&cheese.first, cheese.value_factor, cs.xz_scale, cs.y_scale, 1.0, p.y, p.pair_octaves, cell);
    let t2 = Torus::cell_means(&cheese.second, cheese.value_factor, cs.xz_scale, cs.y_scale, k, p.y, p.pair_octaves, cell);
    scales
        .iter()
        .map(|&w| {
            let a = smoothed(&t1, w).into_iter().fold(f32::MAX, f32::min);
            let b = smoothed(&t2, w).into_iter().fold(f32::MAX, f32::min);
            a + b
        })
        .collect()
}

/// Per axis, the world's period blocks sorted by the offset they give the second sum:
/// `X = u + P m` reads the second sum at `k X = k u + D m (mod P)` with `D = (k - 1) P`.
pub struct Realizer {
    period: f64,
    limit: f64,
    /// (D m mod P, m), sorted
    offs: Vec<(f64, i64)>,
}

impl Realizer {
    pub fn new(period: f64, limit: f64) -> Self {
        let k = crate::noise::NORMAL_INPUT_FACTOR;
        let d = (k - 1.0) * period;
        let m_max = (limit / period).floor() as i64 + 1;
        let mut offs: Vec<(f64, i64)> = (-m_max..=m_max).map(|m| ((d * m as f64).rem_euclid(period), m)).collect();
        offs.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap());
        Self { period, limit, offs }
    }

    /// The world coordinate X = u + P m inside the world whose second-sum input lands closest
    /// to `v`, with its error (no allocation: the hot path of the pair loops).
    pub fn best1(&self, u: f64, v: f64) -> Option<(f64, f64)> {
        let k = crate::noise::NORMAL_INPUT_FACTOR;
        let p = self.period;
        let t = (v - k * u).rem_euclid(p);
        let i = self.offs.partition_point(|e| e.0 < t);
        let len = self.offs.len();
        let mut best: Option<(f64, f64)> = None;
        for j in 0..8 {
            for idx in [(i + j) % len, (i + len - 1 - j % len) % len] {
                let (o, m) = self.offs[idx];
                let x = u + p * m as f64;
                if x.abs() >= self.limit {
                    continue;
                }
                let d = (o - t).rem_euclid(p);
                let e = d.min(p - d);
                if best.is_none_or(|b| e < b.1) {
                    best = Some((x, e));
                }
            }
        }
        best
    }

    /// The `n` world coordinates X = u + P m inside the world whose second-sum input lands
    /// closest to `v`, best first, with their error (second-sum units).
    pub fn best(&self, u: f64, v: f64, n: usize) -> Vec<(f64, f64)> {
        if n == 1 {
            return self.best1(u, v).into_iter().collect();
        }
        let k = crate::noise::NORMAL_INPUT_FACTOR;
        let p = self.period;
        let t = (v - k * u).rem_euclid(p);
        let i = self.offs.partition_point(|e| e.0 < t);
        let len = self.offs.len();
        let mut cands: Vec<(f64, f64)> = Vec::new();
        let span = (4 * n).max(8);
        for j in 0..span {
            for idx in [(i + j) % len, (i + len - 1 - j % len) % len] {
                let (o, m) = self.offs[idx];
                let x = u + p * m as f64;
                if x.abs() >= self.limit {
                    continue;
                }
                let d = (o - t).rem_euclid(p);
                cands.push((d.min(p - d), x));
            }
        }
        cands.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap());
        cands.dedup_by(|a, b| a.1 == b.1);
        cands.into_iter().take(n).map(|(e, x)| (x, e)).collect()
    }
}

/// Stage A v3: every pair of the top blobs (cheese, two scales) is realized in the world and
/// scored on a coarse window read from the tori, layer included; the best few are evaluated
/// from the noises.
pub fn scan_world_v3(seed: u64, p: &SeaParams) -> Vec<Candidate> {
    let timing = std::env::var_os("SEEDFIND_TIMING").is_some();
    let t0 = std::time::Instant::now();
    let lap = |what: &str| {
        if timing {
            eprintln!("  {what}: {:.1} ms", t0.elapsed().as_secs_f64() * 1e3);
        }
    };
    let k = crate::noise::NORMAL_INPUT_FACTOR;
    let cheese = make_noise(seed, &p.cheese);
    let layer = make_noise(seed, &p.layer);
    lap("noises");
    let cs = &p.cheese;
    let ls = &p.layer;
    let st = p.pair_step;
    let wt = WorldTori {
        c1: Torus::sample(&cheese.first, cheese.value_factor, cs.xz_scale, cs.y_scale, 1.0, p.y, st, p.pair_octaves),
        c2: Torus::sample(&cheese.second, cheese.value_factor, cs.xz_scale, cs.y_scale, k, p.y, st, p.pair_octaves),
        l1: Torus::sample(&layer.first, layer.value_factor, ls.xz_scale, ls.y_scale, 1.0, p.y, st, 1),
        l2: Torus::sample(&layer.second, layer.value_factor, ls.xz_scale, ls.y_scale, k, p.y, st, 1),
        // grid samples sit on the grid, not at cell centers: `at` subtracts cell/2
        cell: 0.0,
    };
    lap("tori");
    let per = wt.c1.period as f64;
    let realizer = Realizer::new(per, p.limit);
    let mut coarse: Vec<(f64, f64, f64)> = Vec::new();
    let mut windows = 0;
    // blobs on the 2 x 2 means (a quarter of the memory traffic): sample i of the half-res
    // torus is the block 2 st i .. 2 st (i + 1); an even box of w puts its center half a cell
    // before i
    let (d1, d2) = if p.blob_down { (Some(wt.c1.down2()), Some(wt.c2.down2())) } else { (None, None) };
    let (bt1, bt2) = (d1.as_ref().unwrap_or(&wt.c1), d2.as_ref().unwrap_or(&wt.c2));
    let bst = bt1.step as f64;
    let boff = if p.blob_down { -0.25 * bst } else { 0.0 };
    for &w0 in &p.scales {
        let w = if p.blob_down { (w0 / 2).max(1) } else { w0 };
        let a = blobs(bt1, w, p.blobs);
        let b = blobs(bt2, w, p.blobs);
        lap("blobs");
        for ba in &a {
            for bb in &b {
                let (ua, va) = (ba.ix as f64 * bst + boff, ba.iz as f64 * bst + boff);
                let (ub, vb) = (bb.ix as f64 * bst + boff, bb.iz as f64 * bst + boff);
                for &(x, _) in &realizer.best(ua, ub, p.alts) {
                    for &(z, _) in &realizer.best(va, vb, p.alts) {
                        // cheap gate: the aligned centers must (nearly) be open
                        let (c0, l0) = wt.at(x, z);
                        if proxy_g(c0, l0) >= p.thr + p.center_margin {
                            continue;
                        }
                        windows += 1;
                        let (v, cx, cz) = coarse_window(&wt, x, z, p.coarse_half, p.coarse_step, p.thr);
                        if v > 0.0 {
                            coarse.push((v, cx, cz));
                        }
                    }
                }
            }
        }
        lap(&format!("pairs (scale {w}, {windows} windows so far)"));
    }
    coarse.sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap());
    let mut picked: Vec<(f64, f64)> = Vec::new();
    for &(_, x, z) in &coarse {
        if picked.len() >= p.exact_top {
            break;
        }
        if picked.iter().any(|q| (q.0 - x).abs() < 512.0 && (q.1 - z).abs() < 512.0) {
            continue;
        }
        picked.push((x, z));
    }
    let mut out: Vec<Candidate> = picked
        .iter()
        .filter_map(|&(x, z)| evaluate_window(seed, &cheese, &layer, x as i64, z as i64, p))
        .collect();
    lap("exact windows");
    out.sort_by(|x, y| y.volume.partial_cmp(&x.volume).unwrap());
    let mut kept: Vec<Candidate> = Vec::new();
    for cnd in out {
        if !kept.iter().any(|k| (k.x - cnd.x).abs() < 1024 && (k.z - cnd.z).abs() < 1024) {
            kept.push(cnd);
        }
    }
    kept
}

/// Coarse window (spacing `step` blocks) from grid tori: largest component's (volume, x, z).
pub fn coarse_window(wt: &WorldTori, x: f64, z: f64, half: usize, step: f64, thr: f64) -> (f64, f64, f64) {
    let w = 2 * half + 1;
    let mut depth = vec![0u8; w * w];
    for iz in 0..w {
        for ix in 0..w {
            let bx = x + (ix as f64 - half as f64) * step;
            let bz = z + (iz as f64 - half as f64) * step;
            let (c, l) = wt.at(bx, bz);
            let g = proxy_g(c, l);
            if g < thr {
                depth[iz * w + ix] = lava_depth(g) as u8;
            }
        }
    }
    match largest_component(&depth, w) {
        Some((vol, _, _, cell)) => {
            let (cx, cz) = (cell % w, cell / w);
            (vol as f64 * step * step, x + (cx as f64 - half as f64) * step, z + (cz as f64 - half as f64) * step)
        }
        None => (0.0, x, z),
    }
}

/// Streaming blob finder for one Perlin sum: the torus is produced in strips of rows, box
/// filtered on the fly (a ring of horizontally summed rows) and reduced to per-block minima,
/// so a world never holds a full torus: the working set stays ~1 MB per thread and 170
/// threads stop fighting for DRAM bandwidth. Returns, per scale, the `k` lowest blobs.
#[allow(clippy::too_many_arguments)]
pub fn stream_blobs(p: &crate::noise::PerlinNoise, value_factor: f64, xz_scale: f64, y_scale: f64, y_mult: f64, y: i32, step: i32, octaves: usize, scales: &[usize], k: usize) -> Vec<Vec<(f32, usize, usize)>> {
    use crate::torus::{period, perlin_terms};
    let per = period(p, xz_scale) as i64;
    let n = (per / step as i64) as usize;
    let terms: Vec<crate::coarse::OctaveTerm> = perlin_terms(p, value_factor, xz_scale, y_scale)
        .into_iter()
        .take(octaves)
        .map(|mut t| {
            t.fy *= y_mult;
            t
        })
        .collect();
    let hmax = scales.iter().copied().max().unwrap_or(1) / 2;
    // per scale: ring of horizontally summed rows, column accumulator, block minima of the
    // current block row, best list
    struct Sc {
        w: usize,
        ring: Vec<Vec<f32>>,
        acc: Vec<f32>,
        filled: usize,
        colmin: Vec<f32>,
        colrow: Vec<u32>,
        best: Vec<(f32, usize, usize)>,
    }
    let mut sc: Vec<Sc> = scales
        .iter()
        .map(|&w| Sc { w, ring: vec![vec![0f32; n]; w], acc: vec![0f32; n], filled: 0, colmin: vec![f32::MAX; n], colrow: vec![0u32; n], best: Vec::new() })
        .collect();
    const STRIP: usize = 16;
    let mut strip = vec![0f32; n * STRIP];
    // doubling buffers for the horizontal box sums: widths 1, 2, 4, ..., the largest scale
    assert!(scales.iter().all(|w| w.is_power_of_two()), "stream_blobs: scales must be powers of two");
    let levels = scales.iter().map(|w| w.trailing_zeros() as usize).max().unwrap_or(0) + 1;
    let mut dbl: Vec<Vec<f32>> = (0..levels).map(|_| vec![0f32; n + 2 * hmax]).collect();
    // rows in production order: n - hmax .. n - 1, 0 .. n - 1, 0 .. hmax - 1 (wrap)
    let total = n + 2 * hmax;
    let mut produced = 0usize;
    while produced < total {
        let rows = STRIP.min(total - produced);
        // the strip's torus rows (they may wrap: produce row by row ranges)
        let tq = std::time::Instant::now();
        strip[..n * rows].iter_mut().for_each(|v| *v = 0.0);
        let first = (produced + n - hmax) % n;
        let mut r = 0;
        while r < rows {
            let start = (first + r) % n;
            let len = (rows - r).min(n - start);
            for t in &terms {
                accumulate_plane(t, y, 0, (start as i64 * step as i64) as i32, step, n, len, &mut strip[r * n..(r + len) * n]);
            }
            r += len;
        }
        PHASE_NS[4].fetch_add(tq.elapsed().as_nanos() as u64, std::sync::atomic::Ordering::Relaxed);
        let tq = std::time::Instant::now();
        for r in 0..rows {
            let iz_raw = produced + r; // position in the production sequence
            let row = &strip[r * n..(r + 1) * n];
            // horizontal box sums by doubling (all vectorizable): s[1] = the wrapped padded row,
            // s[2w][i] = s[w][i] + s[w][i + w]; a box of w starting at padded index a is s[w][a]
            let padlen = n + 2 * hmax;
            dbl[0][..hmax].copy_from_slice(&row[n - hmax..]);
            dbl[0][hmax..hmax + n].copy_from_slice(row);
            dbl[0][hmax + n..padlen].copy_from_slice(&row[..hmax]);
            let mut len = padlen;
            for lvl in 1..dbl.len() {
                let half = 1usize << (lvl - 1);
                len -= half;
                let (lo_part, hi_part) = dbl.split_at_mut(lvl);
                let src = &lo_part[lvl - 1];
                let dst = &mut hi_part[0];
                for ((d, &a), &b) in dst[..len].iter_mut().zip(&src[..len]).zip(&src[half..half + len]) {
                    *d = a + b;
                }
            }
            for s in sc.iter_mut() {
                let w = s.w;
                let h = w / 2;
                // the box sums of this row: hs[ix] = sum of row[ix - h .. ix - h + w) (wrapping)
                let lo = hmax - h;
                let lvl = w.trailing_zeros() as usize;
                let hs = &dbl[lvl][lo..lo + n];
                // vertical: add this row, drop the row w back (fused)
                let slot = iz_raw % w;
                let ring = &mut s.ring[slot];
                if s.filled >= w {
                    for ((a, o), &v) in s.acc.iter_mut().zip(ring.iter_mut()).zip(hs.iter()) {
                        *a += v - *o;
                        *o = v;
                    }
                } else {
                    for ((a, o), &v) in s.acc.iter_mut().zip(ring.iter_mut()).zip(hs.iter()) {
                        *a += v;
                        *o = v;
                    }
                }
                s.filled += 1;
                if s.filled < w {
                    continue;
                }
                // the window holds production rows iz_raw - w + 1 ..= iz_raw: centered (like
                // `smoothed`: rows c - h .. c - h + w - 1) on c = iz_raw - w + 1 + h, a torus row
                let c_prod = iz_raw + 1 + h - w;
                if c_prod < hmax || c_prod >= hmax + n {
                    continue;
                }
                let cz = c_prod - hmax; // torus row (production started at n - hmax)
                // per-column minima over the current block row (elementwise: vectorizes)
                let czu = cz as u32;
                for ((m, r), &a) in s.colmin.iter_mut().zip(s.colrow.iter_mut()).zip(s.acc.iter()) {
                    let better = a < *m;
                    *m = if better { a } else { *m };
                    *r = if better { czu } else { *r };
                }
                if (cz + 1) % w == 0 {
                    // a block row is complete: its blocks' minima join the best
                    let inv = 1.0 / (w * w) as f32;
                    for (bx, seg) in s.colmin.chunks_exact(w).enumerate() {
                        let mut j = 0;
                        for (i, &v) in seg.iter().enumerate() {
                            if v < seg[j] {
                                j = i;
                            }
                        }
                        let ix = bx * w + j;
                        s.best.push((seg[j] * inv, ix, s.colrow[ix] as usize));
                    }
                    s.colmin.iter_mut().for_each(|m| *m = f32::MAX);
                    if s.best.len() > 4 * k {
                        s.best.select_nth_unstable_by(k, |a, b| a.0.partial_cmp(&b.0).unwrap());
                        s.best.truncate(k);
                    }
                }
            }
        }
        PHASE_NS[5].fetch_add(tq.elapsed().as_nanos() as u64, std::sync::atomic::Ordering::Relaxed);
        produced += rows;
    }
    sc.into_iter()
        .map(|mut s| {
            s.best.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap());
            s.best.truncate(k);
            s.best
        })
        .collect()
}

/// The proxy on a (2 half + 1)^2 grid at `step` around world (x, z), straight from the noises
/// (lowest `octaves` cheese octaves, the layer's one): largest component's (volume, x, z).
#[allow(clippy::too_many_arguments)]
pub fn noise_window(cheese: &NormalNoise, layer: &NormalNoise, p: &SeaParams, x: f64, z: f64, half: usize, step: i32, octaves: usize) -> (f64, f64, f64) {
    let w = 2 * half + 1;
    let x0 = (x as i64 - half as i64 * step as i64) as i32;
    let z0 = (z as i64 - half as i64 * step as i64) as i32;
    let mut cv = vec![0f32; w * w];
    let mut lv = vec![0f32; w * w];
    for t in octave_terms(cheese, p.cheese.xz_scale, p.cheese.y_scale, octaves) {
        accumulate_plane(&t, p.y, x0, z0, step, w, w, &mut cv);
    }
    for t in octave_terms(layer, p.layer.xz_scale, p.layer.y_scale, 1) {
        accumulate_plane(&t, p.y, x0, z0, step, w, w, &mut lv);
    }
    let mut depth = vec![0u8; w * w];
    for i in 0..w * w {
        let g = proxy_g(cv[i] as f64, lv[i] as f64);
        if g < p.thr {
            depth[i] = lava_depth(g) as u8;
        }
    }
    match largest_component(&depth, w) {
        Some((vol, _, _, cell)) => {
            let (cx, cz) = (cell % w, cell / w);
            let s = step as f64;
            (vol as f64 * s * s, x0 as f64 + cx as f64 * s, z0 as f64 + cz as f64 * s)
        }
        None => (0.0, x, z),
    }
}

/// Stage A v4: v3's search with streamed blob finding (no tori kept) and the coarse windows
/// read from the noises directly.
pub fn scan_world_v4(seed: u64, p: &SeaParams) -> Vec<Candidate> {
    let k = crate::noise::NORMAL_INPUT_FACTOR;
    let cheese = make_noise(seed, &p.cheese);
    let layer = make_noise(seed, &p.layer);
    let cs = &p.cheese;
    let st = p.pair_step;
    let b1 = stream_blobs(&cheese.first, cheese.value_factor, cs.xz_scale, cs.y_scale, 1.0, p.y, st, p.pair_octaves, &p.scales, p.blobs);
    let b2 = stream_blobs(&cheese.second, cheese.value_factor, cs.xz_scale, cs.y_scale, k, p.y, st, p.pair_octaves, &p.scales, p.blobs);
    let per = crate::torus::period(&cheese.first, cs.xz_scale);
    let realizer = Realizer::new(per, p.limit);
    let stf = st as f64;
    let mut coarse: Vec<(f64, f64, f64)> = Vec::new();
    let cstep = p.coarse_step as i32;
    for (a, b) in b1.iter().zip(&b2) {
        for &(_, ax, az) in a {
            for &(_, bx, bz) in b {
                let (ua, va) = (ax as f64 * stf, az as f64 * stf);
                let (ub, vb) = (bx as f64 * stf, bz as f64 * stf);
                for &(x, _) in &realizer.best(ua, ub, p.alts) {
                    for &(z, _) in &realizer.best(va, vb, p.alts) {
                        // gate on the aligned centers (one sample of the same octaves)
                        let yv = p.y as f64;
                        let c0: f64 = octave_terms(&cheese, cs.xz_scale, cs.y_scale, p.pair_octaves)
                            .iter()
                            .map(|t| t.weight * t.noise.noise(x * t.fx, yv * t.fy, z * t.fz))
                            .sum();
                        let l0: f64 = octave_terms(&layer, p.layer.xz_scale, p.layer.y_scale, 1)
                            .iter()
                            .map(|t| t.weight * t.noise.noise(x * t.fx, yv * t.fy, z * t.fz))
                            .sum();
                        if proxy_g(c0, l0) >= p.thr + p.center_margin {
                            continue;
                        }
                        let (v, cx, cz) = noise_window(&cheese, &layer, p, x, z, p.coarse_half, cstep, p.pair_octaves);
                        if v > 0.0 {
                            coarse.push((v, cx, cz));
                        }
                    }
                }
            }
        }
    }
    coarse.sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap());
    let mut picked: Vec<(f64, f64)> = Vec::new();
    for &(_, x, z) in &coarse {
        if picked.len() >= p.exact_top {
            break;
        }
        if picked.iter().any(|q| (q.0 - x).abs() < 512.0 && (q.1 - z).abs() < 512.0) {
            continue;
        }
        picked.push((x, z));
    }
    let mut out: Vec<Candidate> = picked
        .iter()
        .filter_map(|&(x, z)| evaluate_window(seed, &cheese, &layer, x as i64, z as i64, p))
        .collect();
    out.sort_by(|x, y| y.volume.partial_cmp(&x.volume).unwrap());
    let mut kept: Vec<Candidate> = Vec::new();
    for cnd in out {
        if !kept.iter().any(|k| (k.x - cnd.x).abs() < 1024 && (k.z - cnd.z).abs() < 1024) {
            kept.push(cnd);
        }
    }
    kept
}

/// A blob's neighbourhood on one torus: cheese and layer of ONE Perlin sum (first or second)
/// on a (2H+1)^2 grid at `step` input units around (u, v).
struct Patch {
    h: usize,
    step: f64,
    c: Vec<f32>,
    l: Vec<f32>,
}

impl Patch {
    #[allow(clippy::too_many_arguments)]
    fn new(cheese: &crate::noise::PerlinNoise, cvf: f64, layer: &crate::noise::PerlinNoise, lvf: f64, p: &SeaParams, y_mult: f64, u: f64, v: f64, h: usize, step: i32) -> Self {
        use crate::torus::perlin_terms;
        let w = 2 * h + 1;
        let x0 = (u as i64 - h as i64 * step as i64) as i32;
        let z0 = (v as i64 - h as i64 * step as i64) as i32;
        let mut c = vec![0f32; w * w];
        let mut l = vec![0f32; w * w];
        for mut t in perlin_terms(cheese, cvf, p.cheese.xz_scale, p.cheese.y_scale).into_iter().take(p.pair_octaves) {
            t.fy *= y_mult;
            accumulate_plane(&t, p.y, x0, z0, step, w, w, &mut c);
        }
        for mut t in perlin_terms(layer, lvf, p.layer.xz_scale, p.layer.y_scale).into_iter().take(1) {
            t.fy *= y_mult;
            accumulate_plane(&t, p.y, x0, z0, step, w, w, &mut l);
        }
        Self { h, step: step as f64, c, l }
    }
}

/// Stage A v5: v4's streamed blobs; every pair scored from the two blobs' patches (no noise
/// evaluation per pair, no gate), the best few evaluated from the noises.
/// Phase time totals across threads (ns): streamed blobs, patches, pair scoring, exact.
pub static PHASE_NS: [std::sync::atomic::AtomicU64; 6] = [
    std::sync::atomic::AtomicU64::new(0),
    std::sync::atomic::AtomicU64::new(0),
    std::sync::atomic::AtomicU64::new(0),
    std::sync::atomic::AtomicU64::new(0),
    std::sync::atomic::AtomicU64::new(0),
    std::sync::atomic::AtomicU64::new(0),
];

fn add_phase(i: usize, t: std::time::Instant) -> std::time::Instant {
    PHASE_NS[i].fetch_add(t.elapsed().as_nanos() as u64, std::sync::atomic::Ordering::Relaxed);
    std::time::Instant::now()
}

pub fn scan_world_v5(seed: u64, p: &SeaParams) -> Vec<Candidate> {
    let mut tp = std::time::Instant::now();
    let k = crate::noise::NORMAL_INPUT_FACTOR;
    let cheese = make_noise(seed, &p.cheese);
    let layer = make_noise(seed, &p.layer);
    let cs = &p.cheese;
    let st = p.pair_step;
    let (b1, b2) = if p.blob_octaves < p.pair_octaves && p.blob_over > 1 {
        // stream the cheap octaves with more candidates, then re-rank with the rest
        let kk = p.blobs * p.blob_over;
        let s1 = stream_blobs(&cheese.first, cheese.value_factor, cs.xz_scale, cs.y_scale, 1.0, p.y, st, p.blob_octaves, &p.scales, kk);
        let s2 = stream_blobs(&cheese.second, cheese.value_factor, cs.xz_scale, cs.y_scale, k, p.y, st, p.blob_octaves, &p.scales, kk);
        (
            refine_blobs(&cheese.first, cheese.value_factor, cs.xz_scale, cs.y_scale, 1.0, p.y, st, p.refine_step, p.blob_octaves, p.pair_octaves, &p.scales, s1, p.blobs),
            refine_blobs(&cheese.second, cheese.value_factor, cs.xz_scale, cs.y_scale, k, p.y, st, p.refine_step, p.blob_octaves, p.pair_octaves, &p.scales, s2, p.blobs),
        )
    } else {
        (
            stream_blobs(&cheese.first, cheese.value_factor, cs.xz_scale, cs.y_scale, 1.0, p.y, st, p.blob_octaves, &p.scales, p.blobs),
            stream_blobs(&cheese.second, cheese.value_factor, cs.xz_scale, cs.y_scale, k, p.y, st, p.blob_octaves, &p.scales, p.blobs),
        )
    };
    tp = add_phase(0, tp);
    let per = crate::torus::period(&cheese.first, cs.xz_scale);
    let realizer = Realizer::new(per, p.limit);
    let stf = st as f64;
    let cstep = p.coarse_step as i32;
    let hw = p.coarse_half;
    let hp = hw + 3; // patch margin: realization error + the 1.8% scale of the second sum
    // patches of every distinct blob
    let mut a_list: Vec<(f64, f64)> = Vec::new();
    let mut b_list: Vec<(f64, f64)> = Vec::new();
    for (a, b) in b1.iter().zip(&b2) {
        for &(_, ax, az) in a {
            let q = (ax as f64 * stf, az as f64 * stf);
            if !a_list.contains(&q) {
                a_list.push(q);
            }
        }
        for &(_, bx, bz) in b {
            let q = (bx as f64 * stf, bz as f64 * stf);
            if !b_list.contains(&q) {
                b_list.push(q);
            }
        }
    }
    let pa: Vec<Patch> = a_list
        .iter()
        .map(|&(u, v)| Patch::new(&cheese.first, cheese.value_factor, &layer.first, layer.value_factor, p, 1.0, u, v, hp, cstep))
        .collect();
    let pb: Vec<Patch> = b_list
        .iter()
        .map(|&(u, v)| Patch::new(&cheese.second, cheese.value_factor, &layer.second, layer.value_factor, p, k, u, v, hp, cstep))
        .collect();
    tp = add_phase(1, tp);
    let w = 2 * hw + 1;
    let mut depth = vec![0u8; w * w];
    let mut coarse: Vec<(f64, f64, f64)> = Vec::new();
    let (mut xi, mut xt, mut zi, mut zt) = (vec![0usize; w], vec![0f32; w], vec![0usize; w], vec![0f32; w]);
    let thr32 = p.thr as f32;
    // lava_depth's steps: below thr, the depth is the number of these g is below
    // (v64 + t (v56 - v64) < 0 for t = k/8 <=> g < 0.1171875 - 2.8125 / k; the y = -55 corner
    // 0.875 v56 + 0.125 v48 < 0 <=> g < -0.1953125)
    let dthr: [f32; 9] = std::array::from_fn(|i| if i < 8 { (0.1171875 - 2.8125 / (i + 1) as f64) as f32 } else { -0.1953125 });
    let mut keep_thresh = 0f64;
    for (ia, &(ua, va)) in a_list.iter().enumerate() {
        for (ib, &(ub, vb)) in b_list.iter().enumerate() {
            let xs = if p.alts == 1 { realizer.best1(ua, ub).map_or([(f64::NAN, 0.0)], |r| [r]) } else { [(f64::NAN, 0.0)] };
            let zs = if p.alts == 1 { realizer.best1(va, vb).map_or([(f64::NAN, 0.0)], |r| [r]) } else { [(f64::NAN, 0.0)] };
            let (xs_v, zs_v);
            let (xs, zs): (&[(f64, f64)], &[(f64, f64)]) = if p.alts == 1 {
                (if xs[0].0.is_nan() { &[] } else { &xs[..] }, if zs[0].0.is_nan() { &[] } else { &zs[..] })
            } else {
                xs_v = realizer.best(ua, ub, p.alts);
                zs_v = realizer.best(va, vb, p.alts);
                (&xs_v[..], &zs_v[..])
            };
            for &(x, _) in xs {
                // signed error of the second sum's input at the window center (input units)
                let ex = {
                    let d = (k * x - ub).rem_euclid(per);
                    if d > per / 2.0 { d - per } else { d }
                };
                for &(z, _) in zs {
                    let ez = {
                        let d = (k * z - vb).rem_euclid(per);
                        if d > per / 2.0 { d - per } else { d }
                    };
                    let (pa_, pb_) = (&pa[ia], &pb[ib]);
                    let s = pb_.step;
                    // the second patch's grid coordinates of the window's columns and rows
                    let hp_ = pb_.h as f64;
                    let wp = 2 * pb_.h + 1;
                    for i in 0..w {
                        let di = i as f64 - hw as f64;
                        let g = ((ex + k * di * s) / s + hp_).clamp(0.0, (wp - 1) as f64 - 1e-9);
                        xi[i] = g as usize;
                        xt[i] = (g - xi[i] as f64) as f32;
                        let gz = ((ez + k * di * s) / s + hp_).clamp(0.0, (wp - 1) as f64 - 1e-9);
                        zi[i] = gz as usize;
                        zt[i] = (gz - zi[i] as f64) as f32;
                    }
                    let wa = 2 * pa_.h + 1;
                    let oa = pa_.h - hw; // the window's first sample in the first patch
                    if p.center_margin < 5.0 {
                        // cheap gate: the window's center sample must (nearly) be open
                        let (j, i) = (hw, hw);
                        let ra = (oa + j) * wa + oa;
                        let (r0, r1) = (zi[j] * wp, zi[j] * wp + wp);
                        let (i0, tx, tz) = (xi[i], xt[i], zt[j]);
                        let bil = |a: &[f32]| {
                            let top = a[r0 + i0] + tx * (a[r0 + i0 + 1] - a[r0 + i0]);
                            let bot = a[r1 + i0] + tx * (a[r1 + i0 + 1] - a[r1 + i0]);
                            top + tz * (bot - top)
                        };
                        let l = pa_.l[ra + i] + bil(&pb_.l);
                        let g = 4.0 * l * l + (0.27 + pa_.c[ra + i] + bil(&pb_.c)).clamp(-1.0, 1.0);
                        if g >= thr32 + p.center_margin as f32 {
                            continue;
                        }
                    }
                    let mut total = 0u32;
                    for j in 0..w {
                        let ra = (oa + j) * wa + oa;
                        let (r0, r1) = (zi[j] * wp, zi[j] * wp + wp);
                        let tz = zt[j];
                        for i in 0..w {
                            let (c1, l1) = (pa_.c[ra + i], pa_.l[ra + i]);
                            let (i0, tx) = (xi[i], xt[i]);
                            let bil = |a: &[f32]| {
                                let top = a[r0 + i0] + tx * (a[r0 + i0 + 1] - a[r0 + i0]);
                                let bot = a[r1 + i0] + tx * (a[r1 + i0 + 1] - a[r1 + i0]);
                                top + tz * (bot - top)
                            };
                            let (c2, l2) = (bil(&pb_.c), bil(&pb_.l));
                            let l = l1 + l2;
                            let g = 4.0 * l * l + (0.27 + c1 + c2).clamp(-1.0, 1.0);
                            let d = if g < thr32 { dthr.iter().map(|&t| (g < t) as u8).sum::<u8>() } else { 0 };
                            depth[j * w + i] = d;
                            total += d as u32;
                        }
                    }
                    let cs = cstep as f64;
                    // a component holds at most the window's whole volume: skip hopeless BFS
                    if total as f64 * cs * cs <= keep_thresh {
                        continue;
                    }
                    if let Some((vol, _, _, cell)) = largest_component(&depth, w) {
                        let (cx, cz) = (cell % w, cell / w);
                        coarse.push((vol as f64 * cs * cs, x + (cx as f64 - hw as f64) * cs, z + (cz as f64 - hw as f64) * cs));
                        if coarse.len() >= 1024 {
                            coarse.select_nth_unstable_by(255, |a, b| b.0.partial_cmp(&a.0).unwrap());
                            coarse.truncate(256);
                            keep_thresh = coarse.iter().map(|c| c.0).fold(f64::MAX, f64::min);
                        }
                    }
                }
            }
        }
    }
    let _ = add_phase(2, tp);
    coarse.sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap());
    let mut picked: Vec<(f64, f64, f64)> = Vec::new();
    for &(v, x, z) in &coarse {
        if picked.len() >= p.exact_top {
            break;
        }
        if picked.iter().any(|q| (q.1 - x).abs() < 512.0 && (q.2 - z).abs() < 512.0) {
            continue;
        }
        picked.push((v, x, z));
    }
    if p.coarse_only {
        // the coarse windows' caverns as they are (the lake score re-reads each cavern itself)
        return picked
            .iter()
            .map(|&(v, x, z)| Candidate { seed, x: x as i64, z: z as i64, volume: v, area: 0.0, touches_edge: false })
            .collect();
    }
    let mut out: Vec<Candidate> = picked
        .iter()
        .filter_map(|&(_, x, z)| evaluate_window(seed, &cheese, &layer, x as i64, z as i64, p))
        .collect();
    out.sort_by(|x, y| y.volume.partial_cmp(&x.volume).unwrap());
    let mut kept: Vec<Candidate> = Vec::new();
    for cnd in out {
        if !kept.iter().any(|k| (k.x - cnd.x).abs() < 1024 && (k.z - cnd.z).abs() < 1024) {
            kept.push(cnd);
        }
    }
    kept
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The streamed blob finder returns what the full-torus finder returns (same box filter,
    /// same per-block minima).
    #[test]
    fn stream_blobs_match_full_torus() {
        let p = SeaParams::vanilla_guess();
        let cheese = make_noise(12345, &p.cheese);
        let cs = &p.cheese;
        let k = crate::noise::NORMAL_INPUT_FACTOR;
        let streamed = stream_blobs(&cheese.second, cheese.value_factor, cs.xz_scale, cs.y_scale, k, p.y, 32, 3, &[8, 16], 24);
        let t = Torus::sample(&cheese.second, cheese.value_factor, cs.xz_scale, cs.y_scale, k, p.y, 32, 3);
        for (si, &w) in [8usize, 16].iter().enumerate() {
            let full = blobs(&t, w, 24);
            for (a, b) in streamed[si].iter().zip(&full) {
                assert_eq!((a.1, a.2), (b.ix, b.iz), "scale {w}");
                assert!((a.0 - b.v).abs() < 1e-4, "scale {w}: {} vs {}", a.0, b.v);
            }
        }
    }

    /// Positive control: the video's record sea (411,513 blocks in 1.18; the official 26.3
    /// server counts 416,702 sources at x 9230406 z 9121965) is v5's best of its world, at that
    /// spot or one of its exact copies 21,692,416 blocks away.
    #[test]
    fn v5_finds_the_known_record() {
        let mut p = SeaParams::vanilla_guess();
        p.alts = 1;
        p.coarse_half = 7;
        let c = scan_world_v5((-6927795221712720884i64) as u64, &p);
        let best = &c[0];
        assert!(best.volume > 400_000.0, "best {}", best.volume);
        let copy = 21_692_416i64;
        let near = |a: i64, b: i64| (-2..=2).any(|m| (a - b - m * copy).abs() < 600);
        assert!(near(best.x, 9230406) && near(best.z, 9121965), "at {} {}", best.x, best.z);
    }
}

/// Re-rank streamed blobs with more octaves: each candidate's box mean gets the box mean of
/// octaves `from..to` over the same w x w samples (computed only there), then the `k` lowest
/// are kept. The streamed pass can then skip the costly high octave (at 32-block spacing the
/// third cheese octave fills a lattice cell every 2 samples) and still rank like the full sum.
#[allow(clippy::too_many_arguments)]
pub fn refine_blobs(p: &crate::noise::PerlinNoise, value_factor: f64, xz_scale: f64, y_scale: f64, y_mult: f64, y: i32, step: i32, fine: i32, from: usize, to: usize, scales: &[usize], blobs: Vec<Vec<(f32, usize, usize)>>, k: usize) -> Vec<Vec<(f32, usize, usize)>> {
    use crate::torus::perlin_terms;
    let terms: Vec<crate::coarse::OctaveTerm> = perlin_terms(p, value_factor, xz_scale, y_scale)
        .into_iter()
        .skip(from)
        .take(to.saturating_sub(from))
        .map(|mut t| {
            t.fy *= y_mult;
            t
        })
        .collect();
    // the extra octaves are box-averaged at `fine` spacing over the box's span (a coarse
    // stream at 64 blocks would alias the third octave's 64-block wavelength)
    let fine = fine.clamp(1, step);
    let mut buf = Vec::new();
    blobs
        .into_iter()
        .zip(scales)
        .map(|(list, &w)| {
            let h = w / 2;
            let nf = (w as i64 * step as i64 / fine as i64) as usize;
            let mut out: Vec<(f32, usize, usize)> = list
                .into_iter()
                .map(|(v, ix, iz)| {
                    buf.clear();
                    buf.resize(nf * nf, 0f32);
                    let x0 = ((ix as i64 - h as i64) * step as i64) as i32;
                    let z0 = ((iz as i64 - h as i64) * step as i64) as i32;
                    for t in &terms {
                        accumulate_plane(t, y, x0, z0, fine, nf, nf, &mut buf);
                    }
                    let extra: f32 = buf.iter().sum::<f32>() / (nf * nf) as f32;
                    (v + extra, ix, iz)
                })
                .collect();
            out.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap());
            out.truncate(k);
            out
        })
        .collect()
}
