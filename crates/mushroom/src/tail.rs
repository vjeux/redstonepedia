//! `mushroom tail`: the chance that a place's island reaches each size, by subset simulation
//! over the noise's own inputs (docs/seedfind.md, "The odds from the octaves").
//!
//! A place is a 2,048-block square window W. Its island is the 8-connected region below -1.05,
//! on a 64-block grid over the 16,384-block square around W, that holds W's lowest cell, and it
//! counts only if its deepest cell lies in W, so every island belongs to exactly one window.
//! Octaves 0 to 3 of both tori are drawn corner by corner (each of the 16 gradients with chance
//! 1/16, the lattice's phase and the slice's height uniform) and evaluated with the game's Perlin
//! formula; octaves 4 to 8 are a seeded world's layers. Subset simulation: level by level, the
//! best fraction `p0` of the states by score seed Markov chains that redraw one input at a time
//! and keep a move only if the score stays at the level, so each level samples the inputs given
//! an island at least that large and the chance of the next level is measured, not modeled.

use mushroom::{smooth, World, GRAD, K};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Mutex;

const R: f64 = 8192.0;
const GRID: f64 = 64.0;
const N: usize = (2.0 * R / GRID) as usize + 1;
/// Half the window, in grid cells.
const WIN: usize = (1024.0 / GRID) as usize;
/// Octaves drawn corner by corner (both tori); the rest from a seeded world.
const MODELED: usize = 5;
const LAYERS: usize = 2 * MODELED;
const BOUND: f32 = -1.05;
/// Moves redraw corners within this many blocks of the window's centre (a choice that does
/// not depend on the state, so the chains keep the conditional distribution).
const REACH: f64 = 6144.0;

/// A modeled layer: blocks per lattice cell, the octave's weight, its corners' first lattice
/// coordinate and count per axis, and its first gradient in `State::g`.
#[derive(Clone, Copy)]
struct Geo {
    l: f64,
    w: f32,
    x0: i64,
    n: usize,
    off: usize,
}

/// The inputs: every modeled layer's gradients (layer k's corner (x, y, z) at
/// `off + ((z - x0) n + x - x0) 2 + y`), lattice phases and slice heights, and the seed of the
/// other octaves; its score (`score`).
#[derive(Clone)]
struct State {
    g: Vec<u8>,
    ph: [[f64; 2]; LAYERS],
    t: [f32; LAYERS],
    fine: i64,
    score: f64,
}

/// A chain's fields: each modeled layer's weighted values on the grid, the other octaves', the
/// sum, and the flood's buffers.
struct Work {
    vals: Vec<Vec<f32>>,
    fine: Vec<f32>,
    total: Vec<f32>,
    seen: Vec<u32>,
    stamp: u32,
    queue: Vec<u32>,
    backup: Vec<f32>,
    world: World,
}

fn mix(s: &mut u64) -> u64 {
    *s = s.wrapping_add(0x9E37_79B9_7F4A_7C15);
    let mut z = *s;
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}

fn unit(s: &mut u64) -> f64 {
    (mix(s) >> 11) as f64 / (1u64 << 53) as f64
}

fn geos(world: &World) -> [Geo; LAYERS] {
    let mut off = 0;
    std::array::from_fn(|k| {
        let (_, _, f, w) = world.cont.octave(k / 2);
        // the layer reads block x at x / 4 * f (the second torus K times that)
        let l = 4.0 / f / if k % 2 == 1 { K } else { 1.0 };
        let x0 = (-R / l).floor() as i64;
        let n = ((R / l + 1.0).floor() as i64 + 2 - x0) as usize;
        let g = Geo { l, w, x0, n, off };
        off += n * n * 2;
        g
    })
}

fn grid(i: usize) -> f64 {
    -R + i as f64 * GRID
}

/// Layer `geo`'s weighted value at block (bx, bz): `ImprovedNoise.noise` on its slice, with the
/// corners' gradients from `g`.
fn value(geo: &Geo, g: &[u8], ph: [f64; 2], t: f32, bx: f64, bz: f64) -> f32 {
    let (u, w) = (bx / geo.l + ph[0], bz / geo.l + ph[1]);
    let (fx, fz) = (u.floor(), w.floor());
    let (rx, rz) = ((u - fx) as f32, (w - fz) as f32);
    let (ix, iz) = ((fx as i64 - geo.x0) as usize, (fz as i64 - geo.x0) as usize);
    let at = |dx: usize, y: usize, dz: usize| GRAD[g[geo.off + ((iz + dz) * geo.n + ix + dx) * 2 + y] as usize];
    let dot = |c: [f32; 3], x: f32, y: f32, z: f32| c[0] * x + c[1] * y + c[2] * z;
    let lerp = |a: f32, p0: f32, p1: f32| p0 + a * (p1 - p0);
    let (xa, ya, za) = (smooth(rx), smooth(t), smooth(rz));
    let lo = lerp(ya, lerp(xa, dot(at(0, 0, 0), rx, t, rz), dot(at(1, 0, 0), rx - 1.0, t, rz)), lerp(xa, dot(at(0, 1, 0), rx, t - 1.0, rz), dot(at(1, 1, 0), rx - 1.0, t - 1.0, rz)));
    let hi = lerp(
        ya,
        lerp(xa, dot(at(0, 0, 1), rx, t, rz - 1.0), dot(at(1, 0, 1), rx - 1.0, t, rz - 1.0)),
        lerp(xa, dot(at(0, 1, 1), rx, t - 1.0, rz - 1.0), dot(at(1, 1, 1), rx - 1.0, t - 1.0, rz - 1.0)),
    );
    geo.w * lerp(za, lo, hi)
}

/// The grid range (inclusive) a corner at lattice coordinate `c` of a layer with phase `ph`
/// touches: lattice (c - 1, c + 1).
fn touched(geo: &Geo, c: i64, ph: f64) -> (usize, usize) {
    let lo = (((c - 1) as f64 - ph) * geo.l + R) / GRID;
    let hi = (((c + 1) as f64 - ph) * geo.l + R) / GRID;
    (lo.ceil().max(0.0) as usize, (hi.floor().min((N - 1) as f64)).max(-1.0) as usize)
}

impl Work {
    fn new() -> Work {
        Work {
            vals: vec![vec![0.0; N * N]; LAYERS],
            fine: vec![0.0; N * N],
            total: vec![0.0; N * N],
            seen: vec![0; N * N],
            stamp: 0,
            queue: Vec::new(),
            backup: Vec::new(),
            world: World::default(),
        }
    }

    fn layer(&mut self, geo: &[Geo; LAYERS], s: &State, k: usize) {
        let v = &mut self.vals[k];
        for j in 0..N {
            for i in 0..N {
                v[j * N + i] = value(&geo[k], &s.g, s.ph[k], s.t[k], grid(i), grid(j));
            }
        }
    }

    fn fine(&mut self, seed: i64) {
        self.world.seed(seed);
        for j in 0..N {
            for i in 0..N {
                let (x, z) = (grid(i) * 0.25, grid(j) * 0.25);
                let mut v = 0f32;
                for o in MODELED..9 {
                    let (a, b, f, w) = self.world.cont.octave(o);
                    v += w * a.get(x * f, 0.0, z * f);
                    v += w * b.get(x * f * K, 0.0, z * f * K);
                }
                self.fine[j * N + i] = v;
            }
        }
    }

    fn sum(&mut self) {
        for p in 0..N * N {
            self.total[p] = self.fine[p] + self.vals.iter().map(|v| v[p]).sum::<f32>();
        }
    }

    fn load(&mut self, geo: &[Geo; LAYERS], s: &State) {
        for k in 0..LAYERS {
            self.layer(geo, s, k);
        }
        self.fine(s.fine);
        self.sum();
    }

    /// The window's island's area in blocks (it counts only if its deepest cell is in the
    /// window: else 0); with no cell below the bound in the window, minus how far its lowest is
    /// above it.
    fn score(&mut self) -> f64 {
        let c = N / 2;
        let (mut best, mut at) = (f32::MAX, 0usize);
        for j in c - WIN..c + WIN {
            for i in c - WIN..c + WIN {
                let v = self.total[j * N + i];
                if v < best {
                    (best, at) = (v, j * N + i);
                }
            }
        }
        if best >= BOUND {
            return -((best - BOUND) as f64);
        }
        self.stamp += 1;
        self.queue.clear();
        self.queue.push(at as u32);
        self.seen[at] = self.stamp;
        let (mut qi, mut low, mut low_at) = (0usize, f32::MAX, at);
        while qi < self.queue.len() {
            let p = self.queue[qi] as usize;
            qi += 1;
            if self.total[p] < low {
                (low, low_at) = (self.total[p], p);
            }
            let (i, j) = ((p % N) as i64, (p / N) as i64);
            for (di, dj) in [(-1, -1), (0, -1), (1, -1), (-1, 0), (1, 0), (-1, 1), (0, 1), (1, 1)] {
                let (ni, nj) = (i + di, j + dj);
                if ni < 0 || nj < 0 || ni >= N as i64 || nj >= N as i64 {
                    continue;
                }
                let q = nj as usize * N + ni as usize;
                if self.seen[q] != self.stamp && self.total[q] < BOUND {
                    self.seen[q] = self.stamp;
                    self.queue.push(q as u32);
                }
            }
        }
        let (li, lj) = (low_at % N, low_at / N);
        if li < c - WIN || li >= c + WIN || lj < c - WIN || lj >= c + WIN {
            return 0.0;
        }
        self.queue.len() as f64 * GRID * GRID
    }

    /// Redraws one corner's gradient of layer k (corner index `ci`), keeps it if the score
    /// stays at least `level`; the move's score, or None if undone.
    fn corner(&mut self, geo: &[Geo; LAYERS], s: &mut State, k: usize, ci: usize, gnew: u8, level: f64) -> Option<f64> {
        let gi = geo[k].off + ci;
        let old = s.g[gi];
        if old == gnew {
            return Some(s.score);
        }
        let cell = ci / 2;
        let (cx, cz) = (geo[k].x0 + (cell % geo[k].n) as i64, geo[k].x0 + (cell / geo[k].n) as i64);
        let (i0, i1) = touched(&geo[k], cx, s.ph[k][0]);
        let (j0, j1) = touched(&geo[k], cz, s.ph[k][1]);
        if i0 > i1 || j0 > j1 {
            s.g[gi] = gnew;
            return Some(s.score);
        }
        s.g[gi] = gnew;
        self.backup.clear();
        for j in j0..=j1 {
            for i in i0..=i1 {
                let p = j * N + i;
                let v = value(&geo[k], &s.g, s.ph[k], s.t[k], grid(i), grid(j));
                self.backup.push(self.vals[k][p]);
                self.total[p] += v - self.vals[k][p];
                self.vals[k][p] = v;
            }
        }
        let sc = self.score();
        if sc >= level {
            return Some(sc);
        }
        s.g[gi] = old;
        let mut b = 0;
        for j in j0..=j1 {
            for i in i0..=i1 {
                let p = j * N + i;
                self.total[p] += self.backup[b] - self.vals[k][p];
                self.vals[k][p] = self.backup[b];
                b += 1;
            }
        }
        None
    }

    /// Redraws layer k's phase and slice height (or, k = LAYERS, the other octaves' seed),
    /// kept as `corner` keeps a gradient.
    fn whole(&mut self, geo: &[Geo; LAYERS], s: &mut State, k: usize, rng: &mut u64, level: f64) -> Option<f64> {
        let (ph, t, fine) = (s.ph, s.t, s.fine);
        let saved = if k < LAYERS { self.vals[k].clone() } else { self.fine.clone() };
        if k < LAYERS {
            s.ph[k] = [unit(rng), unit(rng)];
            s.t[k] = unit(rng) as f32;
            self.layer(geo, s, k);
        } else {
            s.fine = mix(rng) as i64;
            self.fine(s.fine);
        }
        self.sum();
        let sc = self.score();
        if sc >= level {
            return Some(sc);
        }
        (s.ph, s.t, s.fine) = (ph, t, fine);
        if k < LAYERS {
            self.vals[k] = saved;
        } else {
            self.fine = saved;
        }
        self.sum();
        None
    }
}

fn fresh(geo: &[Geo; LAYERS], rng: &mut u64, wk: &mut Work) -> State {
    let len = geo.iter().map(|g| g.n * g.n * 2).sum();
    let mut s = State { g: (0..len).map(|_| (mix(rng) & 15) as u8).collect(), ph: [[0.0; 2]; LAYERS], t: [0.0; LAYERS], fine: mix(rng) as i64, score: 0.0 };
    for k in 0..LAYERS {
        s.ph[k] = [unit(rng), unit(rng)];
        s.t[k] = unit(rng) as f32;
    }
    wk.load(geo, &s);
    s.score = wk.score();
    s
}

/// One chain from `seed`: `count` states, each `moves` moves after the one before, all with a
/// score of at least `level`. A move redraws a corner's gradient of a layer picked in
/// proportion to its octave's weight, the corner among those within `REACH` of the centre; 1%
/// of moves a layer's phase and slice height, 0.2% the other octaves' seed.
fn chain(geo: &[Geo; LAYERS], seed: &State, count: usize, moves: usize, level: f64, rng: &mut u64, wk: &mut Work) -> (Vec<State>, u64, u64) {
    let total_w: f32 = geo.iter().map(|g| g.w).sum();
    // per layer: the corners' lattice range within REACH of the centre
    let span: [(i64, i64); LAYERS] = std::array::from_fn(|k| (((-REACH / geo[k].l).floor() as i64).max(geo[k].x0), ((REACH / geo[k].l).floor() as i64 + 1).min(geo[k].x0 + geo[k].n as i64 - 1)));
    let mut s = seed.clone();
    wk.load(geo, &s);
    let (mut out, mut tried, mut kept) = (Vec::with_capacity(count), 0u64, 0u64);
    for _ in 0..count {
        for _ in 0..moves {
            let r = unit(rng);
            tried += 1;
            let got = if r < 0.002 {
                wk.whole(geo, &mut s, LAYERS, rng, level)
            } else if r < 0.012 {
                let k = (mix(rng) % LAYERS as u64) as usize;
                wk.whole(geo, &mut s, k, rng, level)
            } else {
                let mut pick = unit(rng) as f32 * total_w;
                let k = (0..LAYERS).find(|&k| {
                    pick -= geo[k].w;
                    pick < 0.0
                });
                let k = k.unwrap_or(LAYERS - 1);
                let (lo, hi) = span[k];
                let wide = (hi - lo + 1) as u64;
                let (x, z) = (lo + (mix(rng) % wide) as i64, lo + (mix(rng) % wide) as i64);
                let ci = (((z - geo[k].x0) as usize * geo[k].n + (x - geo[k].x0) as usize) * 2) + (mix(rng) & 1) as usize;
                let g = (mix(rng) & 15) as u8;
                wk.corner(geo, &mut s, k, ci, g, level)
            };
            if let Some(sc) = got {
                s.score = sc;
                kept += 1;
            }
        }
        out.push(s.clone());
    }
    (out, tried, kept)
}

/// `mushroom tail [--n 4000] [--p0 0.1] [--moves 300] [--max 14000000] [--seed 1] [--threads T]
/// [--stats S1,S2]`; --stats: the pre-test statistics (`pre_stats`) of the islands of each size,
/// from the last level whose states are conditioned below it.
pub fn run(n: usize, p0: f64, moves: usize, max: f64, seed: u64, threads: usize, stats: &[f64]) {
    let geo = geos(&World::default());
    let mut printed = vec![false; stats.len()];
    let t0 = std::time::Instant::now();
    eprintln!("{n} states a level, p0 {p0}, {moves} moves a state, {threads} threads; {} inputs a state", geo.iter().map(|g| g.n * g.n * 2).sum::<usize>());
    let next = AtomicUsize::new(0);
    let states = Mutex::new(Vec::with_capacity(n));
    std::thread::scope(|sc| {
        for t in 0..threads {
            let (geo, next, states) = (&geo, &next, &states);
            sc.spawn(move || {
                let (mut wk, mut rng) = (Work::new(), seed ^ (t as u64 + 1).wrapping_mul(0xD1B5_4A32_D192_ED03));
                while next.fetch_add(1, Ordering::Relaxed) < n {
                    let s = fresh(geo, &mut rng, &mut wk);
                    states.lock().unwrap().push(s);
                }
            });
        }
    });
    let mut states = states.into_inner().unwrap();
    // per level: the chance of its threshold (the product of the levels' fractions before it)
    // and its states' scores; thresholds[k] conditions level k + 1
    let mut chance = 1.0f64;
    let (mut thresholds, mut levels): (Vec<f64>, Vec<(f64, Vec<f64>)>) = (Vec::new(), Vec::new());
    for level in 0..60 {
        states.sort_by(|a, b| b.score.total_cmp(&a.score));
        let scores: Vec<f64> = states.iter().map(|s| s.score).collect();
        levels.push((chance, scores.clone()));
        let keep = ((n as f64 * p0).round() as usize).max(1);
        let mut b = scores[keep - 1];
        let mut reach = scores.iter().filter(|&&s| s >= b).count();
        // a threshold on a crowd of equal scores: the next score up
        if reach as f64 > 2.0 * p0 * n as f64
            && let Some(up) = scores[..reach].iter().copied().filter(|&x| x > b).reduce(f64::min)
        {
            b = up;
            reach = scores.iter().filter(|&&s| s >= b).count();
        }
        let p = reach as f64 / n as f64;
        eprintln!(
            "level {level}: chance so far {chance:.3e}, best {:.3}m, threshold {} ({reach} states, {p:.3}), {:.0} s",
            scores[0] / 1e6,
            if b > 0.0 { format!("{:.3}m", b / 1e6) } else { format!("{b:.4}") },
            t0.elapsed().as_secs_f64()
        );
        // the islands of each --stats size, while this level still holds them all
        for (si, &s) in stats.iter().enumerate() {
            if printed[si] || (s >= b && b < max && level < 59) {
                continue;
            }
            printed[si] = true;
            let mut rng = seed ^ 0x0515_7A75;
            let mut world = World::default();
            let (mut pres, mut fils) = (Vec::new(), Vec::new());
            for st in states.iter().filter(|st| st.score >= s) {
                let (ox, oz) = (unit(&mut rng) * 1024.0, unit(&mut rng) * 1024.0);
                let (x0, z0) = (-7680.0 + ox, -7680.0 + oz);
                world.seed(st.fine);
                let world = &world;
                let field01 = |t: usize, bx: f64, bz: f64| (0..2).map(|o| value(&geo[2 * o + t], &st.g, st.ph[2 * o + t], st.t[2 * o + t], bx, bz)).sum::<f32>();
                pres.push(pre_stats(&field01, x0, z0));
                let field = |t: usize, full: bool, bx: f64, bz: f64| {
                    let mut v: f32 = (0..if full { MODELED } else { 2 }).map(|o| value(&geo[2 * o + t], &st.g, st.ph[2 * o + t], st.t[2 * o + t], bx, bz)).sum();
                    if full {
                        for o in MODELED..9 {
                            let (a, b, f, wt) = world.cont.octave(o);
                            let (x, z) = (bx * 0.25 * f, bz * 0.25 * f);
                            v += wt * if t == 0 { a.get(x, 0.0, z) } else { b.get(x * K, 0.0, z * K) };
                        }
                    }
                    v
                };
                fils.push(filters(&field, x0, z0));
            }
            print_pre(&format!("pre-tests of the model's {:.2}m+ islands (level {level})", s / 1e6), &pres);
            print_filters(&format!("filters of the model's {:.2}m+ islands (level {level})", s / 1e6), &fils);
        }
        if b >= max || level == 59 {
            break;
        }
        let seeds: Vec<State> = states[..reach].to_vec();
        let per = n.div_ceil(reach);
        let next = AtomicUsize::new(0);
        let out = Mutex::new((Vec::with_capacity(n), 0u64, 0u64));
        std::thread::scope(|sc| {
            for t in 0..threads {
                let (geo, next, out, seeds) = (&geo, &next, &out, &seeds);
                sc.spawn(move || {
                    let mut wk = Work::new();
                    let mut rng = seed ^ ((level as u64 + 1) << 32) ^ (t as u64 + 1).wrapping_mul(0xD1B5_4A32_D192_ED03);
                    loop {
                        let i = next.fetch_add(1, Ordering::Relaxed);
                        if i >= seeds.len() {
                            break;
                        }
                        let (v, tried, kept) = chain(geo, &seeds[i], per, moves, b, &mut rng, &mut wk);
                        let mut o = out.lock().unwrap();
                        o.0.extend(v);
                        (o.1, o.2) = (o.1 + tried, o.2 + kept);
                    }
                });
            }
        });
        let (mut v, tried, kept) = out.into_inner().unwrap();
        v.truncate(n);
        eprintln!("  moves kept {:.1}%", 100.0 * kept as f64 / tried.max(1) as f64);
        chance *= p;
        thresholds.push(b);
        states = v;
    }
    report(&thresholds, &levels);
}

/// Per size: the chance a window's island reaches it (from the highest level whose threshold
/// is at most the size), and what that makes per world.
fn report(thresholds: &[f64], levels: &[(f64, Vec<f64>)]) {
    // a world's windows: its border's square over 2,048-block squares
    let windows = (2.0 * 29_999_984.0f64).powi(2) / (2048.0 * 2048.0);
    println!("size\tchance a window\tislands a world\tone in worlds\tlevel\tstates past");
    for m in [2.0, 3.0, 4.0, 5.0, 6.0, 6.5, 7.0, 7.5, 8.0, 8.5, 9.0, 9.5, 10.0, 10.5, 11.0, 12.0, 13.0, 14.0] {
        let s = m * 1e6;
        // level k's states are conditioned on thresholds[k - 1] (level 0 on nothing)
        let k = (0..levels.len()).rev().find(|&k| k == 0 || thresholds[k - 1] <= s).unwrap_or(0);
        let (chance, ref scores) = levels[k];
        let hit = scores.iter().filter(|&&x| x >= s).count();
        if hit == 0 {
            println!("{m}m\tbeyond the last level\t\t\t{k}\t0");
            continue;
        }
        let p = chance * hit as f64 / scores.len() as f64;
        println!("{m}m\t{p:.3e}\t{:.3e}\t{:.3e}\t{k}\t{hit}", p * windows, 1.0 / (p * windows));
    }
}

/// The pre-tests' levels the statistics read (`pre_stats`).
const PRE_LEVELS: [f32; 5] = [-0.40, -0.45, -0.50, -0.55, -0.60];
/// Cells of the pre-tests' 1,024-block grid across the square around an island.
const PRE_N: usize = 15;

/// The largest 8-connected region below `level` of a PRE_N x PRE_N grid (`v`, row-major), in
/// cells.
fn largest(v: &[f32], level: f32) -> u32 {
    let mut seen = vec![false; v.len()];
    let mut best = 0u32;
    let mut queue = Vec::new();
    for start in 0..v.len() {
        if seen[start] || v[start] >= level {
            continue;
        }
        seen[start] = true;
        queue.clear();
        queue.push(start);
        let mut qi = 0;
        while qi < queue.len() {
            let p = queue[qi];
            qi += 1;
            let (i, j) = ((p % PRE_N) as i64, (p / PRE_N) as i64);
            for (di, dj) in [(-1, -1), (0, -1), (1, -1), (-1, 0), (1, 0), (-1, 1), (0, 1), (1, 1)] {
                let (ni, nj) = (i + di, j + dj);
                if ni < 0 || nj < 0 || ni >= PRE_N as i64 || nj >= PRE_N as i64 {
                    continue;
                }
                let q = nj as usize * PRE_N + ni as usize;
                if !seen[q] && v[q] < level {
                    seen[q] = true;
                    queue.push(q);
                }
            }
        }
        best = best.max(queue.len() as u32);
    }
    best
}

/// An island's pre-test statistics: for each torus and each of PRE_LEVELS, the largest region
/// below it of octaves 0 and 1 on the 1,024-block grid over the 16,384-block square around the
/// island (`field(torus, bx, bz)` the two octaves' sum at a block, `x0`/`z0` the square's first
/// cell's block).
fn pre_stats(field: &dyn Fn(usize, f64, f64) -> f32, x0: f64, z0: f64) -> [[u32; PRE_LEVELS.len()]; 2] {
    std::array::from_fn(|t| {
        let v: Vec<f32> = (0..PRE_N * PRE_N).map(|p| field(t, x0 + (p % PRE_N) as f64 * 1024.0, z0 + (p / PRE_N) as f64 * 1024.0)).collect();
        PRE_LEVELS.map(|l| largest(&v, l))
    })
}

/// Prints the pre-test statistics of a set of islands: per torus and level the least, 1st, 5th,
/// 10th, 25th and 50th percentiles, then the share of islands both tori keep at each cutoff of
/// each level.
fn print_pre(label: &str, stats: &[[[u32; PRE_LEVELS.len()]; 2]]) {
    if stats.is_empty() {
        return;
    }
    println!("{label}: {} islands", stats.len());
    for (li, l) in PRE_LEVELS.iter().enumerate() {
        for t in 0..2 {
            let mut v: Vec<u32> = stats.iter().map(|s| s[t][li]).collect();
            v.sort_unstable();
            let q = |f: f64| v[((v.len() - 1) as f64 * f).round() as usize];
            println!("  torus {} below {l:.2}: least {}, 1% {}, 5% {}, 10% {}, 25% {}, median {}", t + 1, v[0], q(0.01), q(0.05), q(0.10), q(0.25), q(0.5));
        }
        let kept: Vec<String> = (6..=20u32).map(|c| format!("{c}: {:.3}", stats.iter().filter(|s| s[0][li] >= c && s[1][li] >= c).count() as f64 / stats.len() as f64)).collect();
        println!("  both tori kept at {l:.2}: {}", kept.join(", "));
    }
}

/// The level at which the 8-connected regions below it of an n x n grid (`v`, row-major) first
/// reach `area` cells (infinity if never): the scan's `level_at`.
fn level_at(v: &[f32], n: usize, area: u32) -> f32 {
    let mut order: Vec<usize> = (0..v.len()).collect();
    order.sort_by(|&a, &b| v[a].total_cmp(&v[b]));
    let (mut parent, mut size): (Vec<usize>, Vec<u32>) = ((0..v.len()).collect(), vec![0; v.len()]);
    fn find(p: &mut [usize], mut x: usize) -> usize {
        while p[x] != x {
            p[x] = p[p[x]];
            x = p[x];
        }
        x
    }
    for &c in &order {
        size[c] = 1;
        let (i, j) = ((c % n) as i64, (c / n) as i64);
        for (di, dj) in [(-1, -1), (0, -1), (1, -1), (-1, 0), (1, 0), (-1, 1), (0, 1), (1, 1)] {
            let (ni, nj) = (i + di, j + dj);
            if ni < 0 || nj < 0 || ni >= n as i64 || nj >= n as i64 {
                continue;
            }
            let q = nj as usize * n + ni as usize;
            if size[q] > 0 {
                let (a, b) = (find(&mut parent, c), find(&mut parent, q));
                if a != b {
                    parent[b] = a;
                    size[a] += size[b];
                }
            }
        }
        if size[find(&mut parent, c)] >= area {
            return v[c];
        }
    }
    f32::INFINITY
}

/// The largest 8-connected region below `level` of an n x n grid, in cells.
fn largest_n(v: &[f32], n: usize, level: f32) -> u32 {
    let mut seen = vec![false; v.len()];
    let (mut best, mut queue) = (0u32, Vec::new());
    for start in 0..v.len() {
        if seen[start] || v[start] >= level {
            continue;
        }
        seen[start] = true;
        queue.clear();
        queue.push(start);
        let mut qi = 0;
        while qi < queue.len() {
            let p = queue[qi];
            qi += 1;
            let (i, j) = ((p % n) as i64, (p / n) as i64);
            for (di, dj) in [(-1, -1), (0, -1), (1, -1), (-1, 0), (1, 0), (-1, 1), (0, 1), (1, 1)] {
                let (ni, nj) = (i + di, j + dj);
                if ni < 0 || nj < 0 || ni >= n as i64 || nj >= n as i64 {
                    continue;
                }
                let q = nj as usize * n + ni as usize;
                if !seen[q] && v[q] < level {
                    seen[q] = true;
                    queue.push(q);
                }
            }
        }
        best = best.max(queue.len() as u32);
    }
    best
}

/// An island's statistics for each of the scan's filters, per torus, on the square around it
/// (15 x 15 cells of the 1,024-block grid, 30 x 30 of the 512-block one, from block (x0, z0)):
/// the pre-tests' largest region below -0.45 and the coarse level of 7 cells (octaves 0 and 1,
/// 1,024-block grid), the largest region below -0.6 (`region_min`) and the levels of 23 and 36
/// cells (the two-torus tests; the full field, 512-block grid).
#[derive(Clone, Copy)]
struct Filters {
    pre: [u32; 2],
    coarse: [f32; 2],
    region: [u32; 2],
    l23: [f32; 2],
    l36: [f32; 2],
}

/// `field(torus, full, bx, bz)`: a torus's octaves 0 and 1 (`full`: all) at a block.
fn filters(field: &dyn Fn(usize, bool, f64, f64) -> f32, x0: f64, z0: f64) -> Filters {
    let mut f = Filters { pre: [0; 2], coarse: [0.0; 2], region: [0; 2], l23: [0.0; 2], l36: [0.0; 2] };
    for t in 0..2 {
        let c01: Vec<f32> = (0..15 * 15).map(|p| field(t, false, x0 + (p % 15) as f64 * 1024.0, z0 + (p / 15) as f64 * 1024.0)).collect();
        let full: Vec<f32> = (0..30 * 30).map(|p| field(t, true, x0 + (p % 30) as f64 * 512.0, z0 + (p / 30) as f64 * 512.0)).collect();
        f.pre[t] = largest_n(&c01, 15, -0.45);
        f.coarse[t] = level_at(&c01, 15, 7);
        f.region[t] = largest_n(&full, 30, -0.6);
        f.l23[t] = level_at(&full, 30, 23);
        f.l36[t] = level_at(&full, 30, 36);
    }
    f
}

/// Prints the islands' filter statistics: each statistic's spread, then the share each filter
/// keeps with the scan's bounds, alone and in the scan's order (alternative bounds beside).
fn print_filters(label: &str, fs: &[Filters]) {
    if fs.is_empty() {
        return;
    }
    let n = fs.len() as f64;
    println!("{label}: {} islands", fs.len());
    let spread = |name: &str, mut v: Vec<f32>, up: bool| {
        v.sort_by(f32::total_cmp);
        if up {
            v.reverse();
        }
        let q = |f: f64| v[((v.len() - 1) as f64 * f).round() as usize];
        println!("  {name}: worst {:.3}, 1% {:.3}, 5% {:.3}, 10% {:.3}, 25% {:.3}, median {:.3}", v[0], q(0.01), q(0.05), q(0.10), q(0.25), q(0.5));
    };
    spread("pre (fewer of the two tori's cells below -0.45)", fs.iter().map(|f| f.pre[0].min(f.pre[1]) as f32).collect(), false);
    spread("coarse sum at 7 cells", fs.iter().map(|f| f.coarse[0] + f.coarse[1]).collect(), true);
    spread("region (fewer of the two tori's cells below -0.6)", fs.iter().map(|f| f.region[0].min(f.region[1]) as f32).collect(), false);
    spread("sum at 23 cells", fs.iter().map(|f| f.l23[0] + f.l23[1]).collect(), true);
    spread("larger torus level at 23 cells", fs.iter().map(|f| f.l23[0].max(f.l23[1])).collect(), true);
    spread("sum at 36 cells", fs.iter().map(|f| f.l36[0] + f.l36[1]).collect(), true);
    spread("larger torus level at 36 cells", fs.iter().map(|f| f.l36[0].max(f.l36[1])).collect(), true);
    let pre = |f: &Filters, c: u32| f.pre[0] >= c && f.pre[1] >= c;
    let coarse = |f: &Filters, b: f32| f.coarse[0] + f.coarse[1] <= b;
    let region = |f: &Filters, c: u32| f.region[0] >= c && f.region[1] >= c;
    let phi23 = |f: &Filters, b: f32| f.l23[0] + f.l23[1] <= b && f.l23[0] <= -0.50 && f.l23[1] <= -0.50;
    let phi36 = |f: &Filters, b: f32| f.l36[0] + f.l36[1] <= b && f.l36[0] <= -0.38 && f.l36[1] <= -0.38;
    let share = |keep: &dyn Fn(&Filters) -> bool| fs.iter().filter(|f| keep(f)).count() as f64 / n;
    println!(
        "  alone: pre 8 {:.3} (7 {:.3}, 6 {:.3}), coarse -1.00 {:.3} (-0.95 {:.3}), region 10 {:.3} (8 {:.3}), phi23 -1.065 {:.3} (-1.03 {:.3}), phi36 -0.93 {:.3} (-0.88 {:.3})",
        share(&|f| pre(f, 8)),
        share(&|f| pre(f, 7)),
        share(&|f| pre(f, 6)),
        share(&|f| coarse(f, -1.00)),
        share(&|f| coarse(f, -0.95)),
        share(&|f| region(f, 10)),
        share(&|f| region(f, 8)),
        share(&|f| phi23(f, -1.065)),
        share(&|f| phi23(f, -1.03)),
        share(&|f| phi36(f, -0.93)),
        share(&|f| phi36(f, -0.88))
    );
    println!(
        "  in order: pre {:.3}, + coarse {:.3}, + region {:.3}, + phi23 {:.3}, + phi36 {:.3}",
        share(&|f| pre(f, 8)),
        share(&|f| pre(f, 8) && coarse(f, -1.00)),
        share(&|f| pre(f, 8) && coarse(f, -1.00) && region(f, 10)),
        share(&|f| pre(f, 8) && coarse(f, -1.00) && region(f, 10) && phi23(f, -1.065)),
        share(&|f| pre(f, 8) && coarse(f, -1.00) && region(f, 10) && phi23(f, -1.065) && phi36(f, -0.93))
    );
}

/// `mushroom tail --calibrate F`: for each island of the ranked list F (`top --ranked 1`), its
/// area as `tail` counts it (8-connected cells below the bound on the 64-block grid, from the
/// grid cell nearest its lowest cell, the real world's noise) against its exact area; then the
/// islands' pre-test statistics (`pre_stats`, on the world's own 1,024-block grid).
pub fn calibrate(file: &str, min: u64, align: f64) {
    let text = std::fs::read_to_string(file).unwrap_or_else(|e| panic!("{file}: {e}"));
    let mut w = World::default();
    let mut ratios = Vec::new();
    let mut pres = Vec::new();
    let mut fils = Vec::new();
    println!("seed\texact\tgrid\tratio");
    for l in text.lines().skip(1) {
        let c: Vec<&str> = l.split('\t').collect();
        let (Some(seed), Some(exact), Some(tp)) = (c.get(1).and_then(|s| s.parse::<i64>().ok()), c.get(2).and_then(|s| s.parse::<u64>().ok()), c.get(10)) else { continue };
        if exact < min {
            continue;
        }
        let t: Vec<i64> = tp.split(' ').filter_map(|s| s.parse().ok()).collect();
        let (x, z) = (t[0], t[1]);
        w.seed(seed);
        let v: Vec<f32> = (0..N * N).map(|p| w.cell(((x as f64 + grid(p % N)) / 4.0).floor() as i32, ((z as f64 + grid(p / N)) / 4.0).floor() as i32)).collect();
        let (mut seen, mut queue) = (vec![false; N * N], vec![N / 2 * N + N / 2]);
        seen[queue[0]] = true;
        let mut qi = 0;
        while qi < queue.len() {
            let p = queue[qi];
            qi += 1;
            let (i, j) = ((p % N) as i64, (p / N) as i64);
            for (di, dj) in [(-1, -1), (0, -1), (1, -1), (-1, 0), (1, 0), (-1, 1), (0, 1), (1, 1)] {
                let (ni, nj) = (i + di, j + dj);
                if ni < 0 || nj < 0 || ni >= N as i64 || nj >= N as i64 {
                    continue;
                }
                let q = nj as usize * N + ni as usize;
                if !seen[q] && v[q] < BOUND {
                    seen[q] = true;
                    queue.push(q);
                }
            }
        }
        let area = queue.len() as f64 * GRID * GRID;
        ratios.push(area / exact as f64);
        println!("{seed}\t{exact}\t{area:.0}\t{:.4}", area / exact as f64);
        // the pre-tests' field: octaves 0 and 1 of a torus (the second at K times the scale)
        let field = |t: usize, bx: f64, bz: f64| {
            (0..2)
                .map(|o| {
                    let (a, b, f, wt) = w.cont.octave(o);
                    let (x, z) = (bx * 0.25 * f, bz * 0.25 * f);
                    wt * if t == 0 { a.get(x, 0.0, z) } else { b.get(x * K, 0.0, z * K) }
                })
                .sum::<f32>()
        };
        let x0 = ((x as f64 - 7680.0) / 1024.0).floor() * 1024.0 + align;
        let z0 = ((z as f64 - 7680.0) / 1024.0).floor() * 1024.0 + align;
        pres.push(pre_stats(&field, x0, z0));
        let field = |t: usize, full: bool, bx: f64, bz: f64| {
            (0..if full { 9 } else { 2 })
                .map(|o| {
                    let (a, b, f, wt) = w.cont.octave(o);
                    let (x, z) = (bx * 0.25 * f, bz * 0.25 * f);
                    wt * if t == 0 { a.get(x, 0.0, z) } else { b.get(x * K, 0.0, z * K) }
                })
                .sum::<f32>()
        };
        let fl = filters(&field, x0, z0);
        println!(
            "  {seed} {:.3}m: pre {}/{}, coarse {:.3}, region {}/{}, at 23 {:.3} ({:.3}/{:.3}), at 36 {:.3}",
            exact as f64 / 1e6,
            fl.pre[0],
            fl.pre[1],
            fl.coarse[0] + fl.coarse[1],
            fl.region[0],
            fl.region[1],
            fl.l23[0] + fl.l23[1],
            fl.l23[0],
            fl.l23[1],
            fl.l36[0] + fl.l36[1]
        );
        fils.push(fl);
    }
    ratios.sort_by(f64::total_cmp);
    let mean = ratios.iter().sum::<f64>() / ratios.len().max(1) as f64;
    println!("{} islands: ratio mean {mean:.4}, from {:.4} to {:.4}", ratios.len(), ratios.first().unwrap_or(&0.0), ratios.last().unwrap_or(&0.0));
    print_pre(&format!("pre-tests of the {min}+ islands"), &pres);
    print_filters(&format!("filters of the {min}+ islands"), &fils);
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `value` with the corners' gradients read off a seeded layer's permutation is that
    /// layer's `ImprovedNoise.noise`.
    #[test]
    fn value_is_the_games_noise() {
        let mut w = World::default();
        w.seed(12345);
        let geo = geos(&w);
        for k in [0, 3, 6, 7] {
            let layer = &w.cont.layers[k];
            let (o, p) = (layer.o, layer.p);
            let hash = |x: i64, y: i64, z: i64| {
                let h = |i: i64| p[(i & 255) as usize] as i64;
                (h(h(h(x) + y) + z) & 15) as u8
            };
            let (fx, fy, fz) = (o[0].floor() as i64, o[1].floor() as i64, o[2].floor() as i64);
            let gk = geo[k];
            let mut g = vec![0u8; geo.iter().map(|g| g.n * g.n * 2).sum()];
            for z in 0..gk.n {
                for x in 0..gk.n {
                    for y in 0..2 {
                        g[gk.off + (z * gk.n + x) * 2 + y] = hash(gk.x0 + x as i64 + fx, fy + y as i64, gk.x0 + z as i64 + fz);
                    }
                }
            }
            let (ph, t) = ([o[0] - o[0].floor(), o[2] - o[2].floor()], (o[1] - o[1].floor()) as f32);
            let mut rng = 7u64;
            for _ in 0..2000 {
                let (bx, bz) = ((unit(&mut rng) * 2.0 - 1.0) * R, (unit(&mut rng) * 2.0 - 1.0) * R);
                let ours = value(&gk, &g, ph, t, bx, bz) / gk.w;
                let game = layer.get(bx / gk.l, 0.0, bz / gk.l);
                assert!((ours - game).abs() < 1e-5, "layer {k} at {bx} {bz}: {ours} against {game}");
            }
        }
    }
}
