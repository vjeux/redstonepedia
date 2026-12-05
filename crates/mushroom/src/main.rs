//! `mushroom scan --base B --worlds W [--step 1] [--threads T] --out F [--min-area 2000000]`:
//! worlds B, B + step, ... (resumable: F.progress holds a line "r LO HI" per finished block of
//! 1,024 worlds, older files a line per world; F every island of at least --min-area: seed area
//! cells chunks x0 x1 z0 z1 lowest x z).
//! `mushroom world --seed S1,S2,...`: single worlds, one per thread. `mushroom island --seed S --x X --z Z`: the
//! exact island holding a block. `mushroom commission --base B --worlds N`:
//! COMMISSION's GPU pipeline on CPU threads (`mushroom::commission`; with --gpu on an NVIDIA
//! GPU, `mushroom::gpu`), with --out F a resumable run that switches to a new build appearing at
//! --swap; `mushroom gpu-check`: the GPU's search against the CPU's; `mushroom deploy`: a new
//! build onto the search boxes; `mushroom filter-seeds`:
//! its seed filter's pass rates. Settings: --pair-below --center-below --basin-below --tol
//! --keep --measure --est-min (`mushroom::Opts`).

use mushroom::{commission, island, lcurve, level_at, scan, tick, Flood, Island, LCurve, Opts, Perlin, Scratch, World, K, PROF};
use std::io::Write;

mod tail;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Mutex;
use std::time::Instant;

fn arg<T: std::str::FromStr>(args: &[String], name: &str, default: T) -> T {
    match args.iter().position(|a| a == name) {
        Some(i) => args.get(i + 1).and_then(|v| v.parse().ok()).unwrap_or_else(|| panic!("{name} needs a value")),
        None => default,
    }
}

fn line(seed: i64, i: &Island) -> String {
    format!("{seed}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{:.4}\t{}\t{}\n", i.area(), i.cells, i.chunks, i.bbox[0], i.bbox[2], i.bbox[1], i.bbox[3], i.min, i.at[0], i.at[1])
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let d = Opts::default();
    let o = Opts {
        basin_below: arg(&args, "--basin-below", d.basin_below),
        pair_below: arg(&args, "--pair-below", d.pair_below),
        tol: arg(&args, "--tol", d.tol),
        center_below: arg(&args, "--center-below", d.center_below),
        keep: arg(&args, "--keep", d.keep),
        measure: arg(&args, "--measure", d.measure),
        est_min: arg(&args, "--est-min", d.est_min),
        cap: arg(&args, "--cap", d.cap),
        coarse: arg(&args, "--coarse", d.coarse as u8) != 0,
        prescore: arg(&args, "--prescore", d.prescore),
        region_min: arg(&args, "--region-min", d.region_min),
        phi_area: arg(&args, "--phi-area", d.phi_area),
        phi_max: arg(&args, "--phi-max", d.phi_max),
        phi_cap: arg(&args, "--phi-cap", d.phi_cap),
        phi_area2: arg(&args, "--phi-area2", d.phi_area2),
        phi_max2: arg(&args, "--phi-max2", d.phi_max2),
        phi_cap2: arg(&args, "--phi-cap2", d.phi_cap2),
        basin_min: arg(&args, "--basin-min", d.basin_min),
        pre_area: arg(&args, "--pre-area", d.pre_area),
        pre_below: arg(&args, "--pre-below", d.pre_below),
        pre_area2: arg(&args, "--pre-area2", d.pre_area2),
        pre_below2: arg(&args, "--pre-below2", d.pre_below2),
        cphi_area: arg(&args, "--cphi-area", d.cphi_area),
        cphi_max: arg(&args, "--cphi-max", d.cphi_max),
        flood8: arg(&args, "--flood8", d.flood8 as u8) != 0,
        big_area: arg(&args, "--big-area", d.big_area),
        big_tol: arg(&args, "--big-tol", d.big_tol),
        big_center: arg(&args, "--big-center", d.big_center),
        big_pair: arg(&args, "--big-pair", d.big_pair),
        big_phi_max2: arg(&args, "--big-phi-max2", d.big_phi_max2),
        big_keep: arg(&args, "--big-keep", d.big_keep),
        rerank: arg(&args, "--rerank", d.rerank),
        rerank_w: arg(&args, "--rerank-w", d.rerank_w),
        big_phi_max: arg(&args, "--big-phi-max", d.big_phi_max),
    };
    match args.get(1).map(String::as_str) {
        Some("world") => {
            // world --seed S1,S2,... | --seeds-from F1,F2 [--min-island 6000000] [--threads T]:
            // single worlds, one per thread (the files' seeds with an island of --min-island),
            // then how many have one
            let min_island: u64 = arg(&args, "--min-island", 6_000_000);
            let seeds: Vec<i64> = match (args.iter().any(|a| a == "--seeds-from"), args.iter().any(|a| a == "--base")) {
                (true, _) => file_seeds(&arg(&args, "--seeds-from", String::new()), min_island),
                // --base B --worlds N: seeds B..B+N (too many for one argument)
                (_, true) => {
                    let b: i64 = arg(&args, "--base", 1);
                    (b..b + arg::<i64>(&args, "--worlds", 1000)).collect()
                }
                _ => arg(&args, "--seed", String::from("1")).split(',').filter_map(|s| s.trim().parse::<i64>().ok()).collect(),
            };
            let threads: usize = arg(&args, "--threads", std::thread::available_parallelism().map_or(8, |n| n.get())).min(seeds.len().max(1));
            let quiet = arg(&args, "--quiet", 0u8) != 0;
            // one world per thread at a time, printed in the given order
            let (next, out) = (AtomicUsize::new(0), Mutex::new(vec![WorldRow::default(); seeds.len()]));
            let prof = Mutex::new([0u64; 14]);
            // the time stamp counter's rate
            let (c0, i0) = (tick(), Instant::now());
            std::thread::sleep(std::time::Duration::from_millis(50));
            let rate = (tick() - c0) as f64 / i0.elapsed().as_secs_f64();
            let t0 = Instant::now();
            std::thread::scope(|s| {
                for _ in 0..threads {
                    s.spawn(|| {
                        let mut sc = Scratch::default();
                        loop {
                            let k = next.fetch_add(1, Ordering::Relaxed);
                            let Some(&seed) = seeds.get(k) else { break };
                            let t = Instant::now();
                            let (places, pairs) = scan(seed, &o, &mut sc);
                            let secs = t.elapsed().as_secs_f64();
                            let tops: Vec<String> = sc.islands.iter().take(3).map(|i| format!("{:.3}m (est {:.3}m) at {} {}", i.area() as f64 / 1e6, i.est as f64 / 1e6, i.at[0], i.at[1])).collect();
                            let first = sc.islands.first();
                            out.lock().unwrap()[k] = WorldRow {
                                line: format!("seed {seed}: {secs:.3} s, {pairs} pairs, {places} places; {}", tops.join(", ")),
                                secs,
                                passed: sc.stage == 4,
                                stage: sc.stage,
                                area: first.map_or(0, |i| i.area()),
                                est: first.map_or(0, |i| i.est),
                                top_est: sc.islands.iter().map(|i| i.est).max().unwrap_or(0),
                            };
                        }
                        let mut p = prof.lock().unwrap();
                        for (t, v) in p.iter_mut().zip(sc.prof) {
                            *t += v;
                        }
                    });
                }
            });
            let out = out.into_inner().unwrap();
            if !quiet {
                for r in &out {
                    println!("{}", r.line);
                }
            }
            let (wall, busy) = (t0.elapsed().as_secs_f64(), out.iter().map(|r| r.secs).sum::<f64>());
            let big: Vec<&WorldRow> = out.iter().filter(|r| r.area >= min_island).collect();
            let passed = out.iter().filter(|r| r.passed).count();
            let stopped: Vec<usize> = (1..4u8).map(|s| out.iter().filter(|r| r.stage == s).count()).collect();
            println!(
                "{} worlds in {wall:.2} s on {threads} threads ({:.4} s a world per thread), {passed} past the filters (stopped by the first torus {}, the second {}, the two-torus test {}), {} with a {:.1}m+ island",
                seeds.len(),
                busy / seeds.len() as f64,
                stopped[0],
                stopped[1],
                stopped[2],
                big.len(),
                min_island as f64 / 1e6
            );
            // where the time went (ms a world per thread)
            let p = prof.into_inner().unwrap();
            let ms = |v: u64| 1e3 * v as f64 / rate / seeds.len() as f64;
            let parts: Vec<String> = PROF.iter().zip(p).map(|(name, v)| format!("{name} {:.3}", ms(v))).collect();
            println!("  ms a world: {} (total {:.3})", parts.join(", "), ms(p.iter().sum()));
            if !big.is_empty() {
                // how the coarse estimates of those islands compare with their exact areas
                let q: Vec<f64> = big.iter().map(|r| r.est as f64 / r.area as f64).collect();
                let smallest = big.iter().map(|r| r.est).min().unwrap();
                let not_top = big.iter().filter(|r| r.est < r.top_est).count();
                println!(
                    "  their estimates: {:.3} to {:.3} of the exact area (mean {:.3}), the smallest {:.3}m; {not_top} not the largest estimate measured",
                    q.iter().cloned().fold(f64::MAX, f64::min),
                    q.iter().cloned().fold(0.0, f64::max),
                    q.iter().sum::<f64>() / q.len() as f64,
                    smallest as f64 / 1e6
                );
            }
            // --against F1,D2,...: each world's largest island here against the largest the scan
            // files hold for it (a looser or stricter search of the same worlds)
            let against = arg(&args, "--against", String::new());
            if !against.is_empty() {
                let files = best_by_seed(&against, 0);
                let (mut more, mut less, mut same) = (0, 0, 0);
                for (seed, r) in seeds.iter().zip(&out) {
                    let f = files.get(seed).map_or(0, |b| b.0);
                    if r.area != f {
                        println!("  seed {seed}: {:.3}m here, {:.3}m in the files", r.area as f64 / 1e6, f as f64 / 1e6);
                    }
                    match r.area.cmp(&f) {
                        std::cmp::Ordering::Greater => more += 1,
                        std::cmp::Ordering::Less => less += 1,
                        std::cmp::Ordering::Equal => same += 1,
                    }
                }
                println!("  against the files: {more} worlds with a larger island here, {less} with a smaller one, {same} the same");
            }
        }
        Some("top") => {
            // top --files F1,D2,... [--n 200] [--min 6000000]: the largest islands of scan files
            // (a directory: its .tsv files), the best of each seed, largest first, as the files'
            // own lines (seed area cells chunks x0 x1 z0 z1 lowest x z); --each 1: every island
            // (one line per seed and box), and how many seeds hold more than one
            let (n, min): (usize, u64) = (arg(&args, "--n", 200), arg(&args, "--min", 6_000_000));
            let files = arg(&args, "--files", String::new());
            let mut top: Vec<(u64, String)> = if arg(&args, "--each", 0u8) != 0 {
                let mut seen = std::collections::HashSet::new();
                let mut all = Vec::new();
                for f in scan_files(&files) {
                    let text = std::fs::read_to_string(&f).unwrap_or_else(|e| panic!("{}: {e}", f.display()));
                    let ranked = text.starts_with("rank\t");
                    for l in text.lines() {
                        if let Some((s, a, line)) = scan_line(l, ranked) {
                            let c: Vec<&str> = line.split('\t').collect();
                            if a >= min && seen.insert((s, c.get(4).map(|v| v.to_string()), c.get(6).map(|v| v.to_string()))) {
                                all.push((s, a, line));
                            }
                        }
                    }
                }
                let mut per = std::collections::HashMap::<i64, u32>::new();
                for (s, _, _) in &all {
                    *per.entry(*s).or_default() += 1;
                }
                eprintln!("{} islands of {min}+ from {} seeds; {} seeds hold more than one", all.len(), per.len(), per.values().filter(|&&c| c > 1).count());
                all.into_iter().map(|(_, a, l)| (a, l)).collect()
            } else {
                best_by_seed(&files, min).into_values().collect()
            };
            top.sort_unstable_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
            // --ranked 1: a rank, the files' columns named, and the lowest cell as a /tp
            let ranked = arg(&args, "--ranked", 0u8) != 0;
            if ranked {
                println!("rank\tseed\tblocks\tbiome_cells\tchunks\tx0\tx1\tz0\tz1\tlowest\ttp");
            }
            for (k, (_, l)) in top.iter().take(n).enumerate() {
                if ranked {
                    let c: Vec<&str> = l.split('\t').collect();
                    println!("{}\t{}\t/tp {} ~ {}", k + 1, c[..9].join("\t"), c[9], c[10]);
                } else {
                    println!("{l}");
                }
            }
        }
        Some("tori") => {
            // tori --base B --worlds N [--below -0.6] [--float 1] [--threads T]: both tori of
            // each world as the passes for the basins' areas alone make them, every row (no
            // early stop), fixed point unless --float: their time, by part (`Scratch::prof`)
            let (base, worlds): (i64, i64) = (arg(&args, "--base", 1), arg(&args, "--worlds", 1000));
            let (below, float): (f32, bool) = (arg(&args, "--below", -0.6), arg(&args, "--float", 0u8) != 0);
            let threads: usize = arg(&args, "--threads", 1);
            let (next, prof, sum) = (AtomicUsize::new(0), Mutex::new([0u64; 14]), Mutex::new(0u64));
            let (c0, i0) = (tick(), Instant::now());
            std::thread::sleep(std::time::Duration::from_millis(50));
            let rate = (tick() - c0) as f64 / i0.elapsed().as_secs_f64();
            let t0 = Instant::now();
            std::thread::scope(|s| {
                for _ in 0..threads {
                    s.spawn(|| {
                        let mut sc = Scratch::default();
                        sc.float_bits = float;
                        let mut areas = 0u64;
                        while let i @ 0.. = next.fetch_add(1, Ordering::Relaxed) as i64 {
                            if i >= worlds {
                                break;
                            }
                            let (a, b) = sc.area_passes(base + i, below);
                            areas += (a + b) as u64;
                        }
                        *sum.lock().unwrap() += areas;
                        let mut p = prof.lock().unwrap();
                        for (t, v) in p.iter_mut().zip(sc.prof) {
                            *t += v;
                        }
                    });
                }
            });
            let secs = t0.elapsed().as_secs_f64();
            let p = prof.into_inner().unwrap();
            let ms = |c: u64| c as f64 / rate * 1e3 / worlds as f64;
            let parts: Vec<String> = PROF.iter().zip(p).filter(|(_, c)| *c > 0).map(|(n, c)| format!("{n} {:.3}", ms(c))).collect();
            println!("{worlds} worlds' tori in {secs:.2} s on {threads} threads ({}; largest basins summed {})", if float { "f32" } else { "fixed point" }, sum.into_inner().unwrap());
            println!("  ms a world: {} (total {:.3})", parts.join(", "), ms(p.iter().sum()));
        }
        Some("coarse") => {
            // coarse --seeds-from F1,D2 [--min-island 7300000] [--random-base B] [--random N]
            // [--levels -0.7,-0.6,-0.5]: each world's first torus on the 1,024-block grid, its
            // largest basin below each level: the positives' (worlds with an island of
            // --min-island) least against the random worlds' (how many a cutoff there stops)
            let min_island: u64 = arg(&args, "--min-island", 7_300_000);
            let pos = file_seeds(&arg(&args, "--seeds-from", String::new()), min_island);
            let (rb, rn): (i64, i64) = (arg(&args, "--random-base", 9_400_001), arg(&args, "--random", 5000));
            let levels: Vec<f32> = arg(&args, "--levels", String::from("-0.7,-0.6,-0.5")).split(',').map(|a| a.parse().unwrap()).collect();
            // --octaves K: the first K octaves only (0: all four)
            let octaves: usize = arg(&args, "--octaves", 0);
            // --torus 2: the second torus instead
            let second = arg(&args, "--torus", 1u8) == 2;
            // --ls 11: the 2,048-block grid instead
            let ls: u32 = arg(&args, "--ls", 10);
            let seeds: Vec<(i64, bool)> = pos.iter().map(|&s| (s, true)).chain((rb..rb + rn).map(|s| (s, false))).collect();
            let threads = std::thread::available_parallelism().map_or(8, |n| n.get()).min(seeds.len());
            let (next, out) = (AtomicUsize::new(0), Mutex::new(vec![Vec::new(); seeds.len()]));
            std::thread::scope(|s| {
                for _ in 0..threads {
                    s.spawn(|| {
                        let mut sc = Scratch::default();
                        sc.coarse_octaves = octaves;
                        while let Some(&(seed, _)) = seeds.get(next.fetch_add(1, Ordering::Relaxed)) {
                            let k = seeds.iter().position(|&(t, _)| t == seed).unwrap();
                            let pick = |t: (u32, u32)| if second { t.1 } else { t.0 };
                            let mut v: Vec<u32> = levels.iter().map(|&l| pick(sc.coarse_basins(seed, l, ls))).collect();
                            // and the full torus's largest -0.6 basin (512-block cells)
                            v.push(pick(sc.area_passes(seed, -0.6)));
                            out.lock().unwrap()[k] = v;
                        }
                    });
                }
            });
            let out = out.into_inner().unwrap();
            for (j, l) in levels.iter().enumerate() {
                let (mut p, mut r): (Vec<u32>, Vec<u32>) = (Vec::new(), Vec::new());
                for (k, &(_, positive)) in seeds.iter().enumerate() {
                    if positive { &mut p } else { &mut r }.push(out[k][j]);
                }
                p.sort_unstable();
                let least = p.first().copied().unwrap_or(0);
                let stopped = |c: u32| r.iter().filter(|&&a| a < c).count() as f64 / r.len().max(1) as f64 * 100.0;
                println!("level {l:.2}: {} positives' largest {}-block basin from {least} (then {:?}); a cutoff of {least} stops {:.1}% of {} random worlds ({}: {:.1}%, {}: {:.1}%)", p.len(), 1u32 << ls, &p[1..p.len().min(6)], stopped(least), r.len(), least + 1, stopped(least + 1), least + 2, stopped(least + 2));
                // --list N: the N positives with the fewest cells there, with their islands
                let list: usize = arg(&args, "--list", 0);
                if list > 0 {
                    let best = best_by_seed(&arg(&args, "--seeds-from", String::new()), min_island);
                    let mut pv: Vec<(u32, i64)> = seeds.iter().enumerate().filter(|(_, s)| s.1).map(|(k, s)| (out[k][j], s.0)).collect();
                    pv.sort_unstable_by_key(|&(v, s)| (v, std::cmp::Reverse(best.get(&s).map_or(0, |b| b.0))));
                    let shown: Vec<String> = pv.iter().take(list).map(|&(v, s)| format!("{s} {:.3}m: {v}", best.get(&s).map_or(0, |b| b.0) as f64 / 1e6)).collect();
                    println!("  the fewest: {}", shown.join(", "));
                }
                // with the full first torus's 11 cells below -0.6: how many either test stops
                let full = levels.len();
                for c in [least.saturating_sub(1), least] {
                    let either = seeds.iter().enumerate().filter(|&(k, &(_, positive))| !positive && (out[k][j] < c || out[k][full] < 11)).count();
                    println!("  cutoff {c} or the full test: {:.1}% stopped (the full test alone {:.1}%)", either as f64 / r.len().max(1) as f64 * 100.0, seeds.iter().enumerate().filter(|&(k, &(_, positive))| !positive && out[k][full] < 11).count() as f64 / r.len().max(1) as f64 * 100.0);
                }
            }
        }
        Some("coarse-phi") => {
            // coarse-phi --seeds-from F1,D2 [--min-island 7300000] [--random-base 9400001]
            // [--random 20000] [--areas 4,6,8,10,12] [--show 16]: each world's tori on the
            // 1,024-block grid from octaves 0 and 1 (f32 strip passes), the level at which each
            // torus's largest basin first reaches each area (`Scratch::coarse_level`); the
            // positives' (an island of --min-island) worst level sum, and how many of the random
            // worlds that pass both coarse pre-tests (the worlds a test there would see) are above
            // it; the --show largest positives' sums
            let min_island: u64 = arg(&args, "--min-island", 7_300_000);
            let files = arg(&args, "--seeds-from", String::new());
            let best = best_by_seed(&files, min_island);
            let (rb, rn): (i64, i64) = (arg(&args, "--random-base", 9_400_001), arg(&args, "--random", 20_000));
            let areas: Vec<u32> = arg(&args, "--areas", String::from("4,6,8,10,12")).split(',').map(|a| a.parse().unwrap()).collect();
            let show: usize = arg(&args, "--show", 16);
            // the random worlds passing both pre-tests, then every world's levels
            let threads = std::thread::available_parallelism().map_or(8, |n| n.get());
            let (next, kept) = (AtomicUsize::new(0), Mutex::new(Vec::new()));
            std::thread::scope(|s| {
                for _ in 0..threads {
                    s.spawn(|| {
                        let mut sc = Scratch::default();
                        while let i @ 0.. = next.fetch_add(1, Ordering::Relaxed) as i64 {
                            if i >= rn {
                                break;
                            }
                            if sc.pretests(rb + i, &o) {
                                kept.lock().unwrap().push(rb + i);
                            }
                        }
                    });
                }
            });
            let kept = kept.into_inner().unwrap();
            let seeds: Vec<(i64, bool)> = best.keys().map(|&s| (s, true)).chain(kept.iter().map(|&s| (s, false))).collect();
            let (next, out) = (AtomicUsize::new(0), Mutex::new(vec![Vec::new(); seeds.len()]));
            std::thread::scope(|s| {
                for _ in 0..threads {
                    s.spawn(|| {
                        let mut sc = Scratch::default();
                        sc.coarse_octaves = 2;
                        while let Some(k) = Some(next.fetch_add(1, Ordering::Relaxed)).filter(|&k| k < seeds.len()) {
                            let v: Vec<(f32, f32)> = areas.iter().map(|&a| (sc.coarse_level(seeds[k].0, false, a), sc.coarse_level(seeds[k].0, true, a))).collect();
                            out.lock().unwrap()[k] = v;
                        }
                    });
                }
            });
            let out = out.into_inner().unwrap();
            println!("{} positives (a {:.1}m+ island), {} of {rn} random worlds pass both pre-tests", best.len(), min_island as f64 / 1e6, kept.len());
            // --joint: each area's bound (at its positives' worst) also among the random worlds the
            // first area's bound lets through
            let joint = arg(&args, "--joint", 0u8) == 1;
            let worst_of = |j: usize| (0..seeds.len()).filter(|&k| seeds[k].1).map(|k| out[k][j].0 + out[k][j].1).fold(f32::MIN, f32::max);
            let first_bound = worst_of(0) + arg(&args, "--margin", 0.005f32);
            let through: Vec<usize> = (0..seeds.len()).filter(|&k| !seeds[k].1 && out[k][0].0 + out[k][0].1 <= first_bound).collect();
            for (j, &a) in areas.iter().enumerate() {
                let sum = |k: usize| out[k][j].0 + out[k][j].1;
                let pk: Vec<usize> = (0..seeds.len()).filter(|&k| seeds[k].1).collect();
                let worst = pk.iter().map(|&k| sum(k)).fold(f32::MIN, f32::max);
                let rk: Vec<usize> = (0..seeds.len()).filter(|&k| !seeds[k].1).collect();
                let stopped = |m: f32| 100.0 * rk.iter().filter(|&&k| sum(k) > m).count() as f64 / rk.len().max(1) as f64;
                println!("area {a:2}: positives' worst sum {worst:.3}; of the random worlds past the pre-tests a bound there stops {:.1}% (+0.01: {:.1}%, +0.02: {:.1}%, +0.05: {:.1}%)", stopped(worst), stopped(worst + 0.01), stopped(worst + 0.02), stopped(worst + 0.05));
                if joint && j > 0 {
                    let m = worst + arg(&args, "--margin", 0.005f32);
                    let s = through.iter().filter(|&&k| sum(k) > m).count();
                    println!("  of the {} random worlds area {}'s bound ({first_bound:.3}) lets through, this one's ({m:.3}) stops {s} ({:.1}%)", through.len(), areas[0], 100.0 * s as f64 / through.len().max(1) as f64);
                }
                let mut by_size = pk.clone();
                by_size.sort_unstable_by_key(|&k| std::cmp::Reverse(best[&seeds[k].0].0));
                let top: Vec<String> = by_size.iter().take(show).map(|&k| format!("{:.3}m {:.3}", best[&seeds[k].0].0 as f64 / 1e6, sum(k))).collect();
                println!("  the largest: {}", top.join(", "));
                let mut by_sum = pk.clone();
                by_sum.sort_unstable_by(|&x, &y| sum(y).total_cmp(&sum(x)));
                let low: Vec<String> = by_sum.iter().take(8).map(|&k| format!("{} {:.3}m {:.3}", seeds[k].0, best[&seeds[k].0].0 as f64 / 1e6, sum(k))).collect();
                println!("  the worst: {}", low.join(", "));
            }
        }
        Some("island") => {
            // one island (`--seed --x --z`), or one per line of `--list` (columns `--cols` of
            // seed, x and z, 1-based, split at commas or tabs; lines that do not parse skipped),
            // each printed with the line it came from
            let measure = |seed: i64, x: i32, z: i32| {
                let mut w = World::default();
                w.seed(seed);
                island(&w, x, z, 64, u64::MAX, &mut Flood::default())
            };
            let list: String = arg(&args, "--list", String::new());
            if list.is_empty() {
                let i = measure(arg(&args, "--seed", 0i64), arg(&args, "--x", 0), arg(&args, "--z", 0)).expect("no mushroom cell within 256 blocks");
                print!("{}", line(arg(&args, "--seed", 0i64), &i));
            } else {
                let cols: Vec<usize> = arg(&args, "--cols", String::from("1,2,3")).split(',').map(|c| c.trim().parse::<usize>().expect("--cols: three 1-based column numbers") - 1).collect();
                assert!(cols.len() == 3, "--cols: the columns of seed, x and z");
                for l in std::fs::read_to_string(&list).expect("--list: a readable file").lines() {
                    let f: Vec<&str> = l.split([',', '\t']).map(str::trim).collect();
                    let seed = f.get(cols[0]).and_then(|s| s.parse::<i64>().ok());
                    let get = |k: usize| f.get(cols[k]).and_then(|s| s.parse::<i32>().ok());
                    let (Some(seed), Some(x), Some(z)) = (seed, get(1), get(2)) else { continue };
                    match measure(seed, x, z) {
                        Some(i) => println!("{}\t{}", line(seed, &i).trim_end(), l.trim_end()),
                        None => println!("{seed}\tnone within 256 blocks\t{}", l.trim_end()),
                    }
                }
            }
        }
        Some("scan") => {
            let (base, worlds, step): (i64, i64, i64) = (arg(&args, "--base", 1), arg(&args, "--worlds", 1000), arg(&args, "--step", 1));
            let threads: usize = arg(&args, "--threads", std::thread::available_parallelism().map_or(8, |n| n.get()));
            let (out, min_area): (String, u64) = (arg(&args, "--out", String::from("mushroom.tsv")), arg(&args, "--min-area", 2_000_000));
            // progress: a line "r LO HI" per finished block of BLOCK worlds (every world of the
            // range from LO to HI with this step is done); older files hold a line per world
            const BLOCK: i64 = 1024;
            let progress = format!("{out}.progress");
            let (mut ranges, mut single) = (Vec::<(i64, i64)>::new(), std::collections::HashSet::<i64>::new());
            for l in std::fs::read_to_string(&progress).unwrap_or_default().lines() {
                let mut c = l.split('\t');
                match c.next() {
                    Some("r") => {
                        if let (Some(Ok(lo)), Some(Ok(hi))) = (c.next().map(str::parse::<i64>), c.next().map(str::parse::<i64>)) {
                            ranges.push((lo, hi));
                        }
                    }
                    Some(s) => {
                        if let Ok(s) = s.parse() {
                            single.insert(s);
                        }
                    }
                    None => {}
                }
            }
            ranges.sort_unstable();
            let is_done = |s: i64| single.contains(&s) || ranges.partition_point(|r| r.0 <= s).checked_sub(1).is_some_and(|k| s <= ranges[k].1);
            let left = (0..worlds).filter(|&i| !is_done(base + i * step)).count();
            eprintln!("{left} worlds to scan ({} done before), {threads} threads", worlds as usize - left);
            let open = |f: &str| Mutex::new(std::fs::OpenOptions::new().create(true).append(true).open(f).unwrap());
            let (out_f, prog_f) = (open(&out), open(&progress));
            let (next, count, best) = (AtomicUsize::new(0), AtomicUsize::new(0), Mutex::new((0u64, String::new())));
            let blocks = (worlds + BLOCK - 1) / BLOCK;
            let t0 = Instant::now();
            std::thread::scope(|s| {
                for _ in 0..threads {
                    s.spawn(|| {
                        let mut sc = Scratch::default();
                        let mut lines = String::new();
                        loop {
                            let b = next.fetch_add(1, Ordering::Relaxed) as i64;
                            if b >= blocks {
                                break;
                            }
                            let (i0, i1) = (b * BLOCK, ((b + 1) * BLOCK).min(worlds));
                            let todo: Vec<i64> = (i0..i1).map(|i| base + i * step).filter(|&s| !is_done(s)).collect();
                            if todo.is_empty() {
                                continue;
                            }
                            lines.clear();
                            for &seed in &todo {
                                scan(seed, &o, &mut sc);
                                for i in sc.islands.iter().filter(|i| i.area() >= min_area) {
                                    lines.push_str(&line(seed, i));
                                }
                                if let Some(i) = sc.islands.first() {
                                    let mut b = best.lock().unwrap();
                                    if i.area() > b.0 {
                                        *b = (i.area(), format!("seed {seed}: {:.3}m at {} {}", i.area() as f64 / 1e6, i.at[0], i.at[1]));
                                        eprintln!("new best {}", b.1);
                                    }
                                }
                                let n = count.fetch_add(1, Ordering::Relaxed) + 1;
                                if n % 100_000 == 0 {
                                    let h = t0.elapsed().as_secs_f64() / 3600.0;
                                    eprintln!("{n} worlds in {h:.2} h ({:.0} worlds/hour); best {}", n as f64 / h, best.lock().unwrap().1);
                                }
                            }
                            // the block's islands, then the block (so a resumed scan redoes a block
                            // whose islands may be missing)
                            if !lines.is_empty() {
                                out_f.lock().unwrap().write_all(lines.as_bytes()).unwrap();
                            }
                            prog_f.lock().unwrap().write_all(format!("r\t{}\t{}\n", base + i0 * step, base + (i1 - 1) * step).as_bytes()).unwrap();
                        }
                    });
                }
            });
            println!("done: {} worlds; best {}", count.load(Ordering::Relaxed), best.lock().unwrap().1);
        }
        Some("levels") => {
            // levels --seed S1,... | --seeds-from F1,F2 [--min-island 6000000] [--area 23]
            // [--cut -0.45] [--threads T]: each torus's level at which its largest low region
            // reaches --area cells, by `level_at` (the scan's two-torus test) against the full
            // merge tree (`lcurve`), and `level_at`'s time
            let min_island: u64 = arg(&args, "--min-island", 6_000_000);
            let seeds: Vec<i64> = match args.iter().any(|a| a == "--seeds-from") {
                true => file_seeds(&arg(&args, "--seeds-from", String::new()), min_island),
                false => arg(&args, "--seed", String::from("1")).split(',').filter_map(|s| s.trim().parse::<i64>().ok()).collect(),
            };
            let (area, cut): (u32, f32) = (arg(&args, "--area", 23), arg(&args, "--cut", -0.45));
            let threads: usize = arg(&args, "--threads", std::thread::available_parallelism().map_or(8, |n| n.get())).min(seeds.len().max(1));
            // both tori of every world, nothing after them
            let o = Opts { region_min: 0, phi_area: 0, phi_area2: 0, pre_area: 0, pre_area2: 0, cphi_area: 0, pair_below: -99.0, ..o.clone() };
            // per world: level_at's seconds for both tori, tori where it differs from lcurve,
            // tori where both reached the area
            let (next, out, work) = (AtomicUsize::new(0), Mutex::new((0f64, 0usize, 0usize, 0f32)), Mutex::new([0u64; 7]));
            std::thread::scope(|s| {
                for _ in 0..threads {
                    s.spawn(|| {
                        let (mut sc, mut lc, mut lc2, mut l, mut sz) = (Scratch::default(), LCurve::default(), LCurve::default(), [0f32], [0u32; 0]);
                        while let Some(&seed) = seeds.get(next.fetch_add(1, Ordering::Relaxed)) {
                            scan(seed, &o, &mut sc);
                            let (a1, a2) = sc.basin_areas();
                            let (d1, d2) = sc.tori();
                            let floor = |a: u32| if a < area { o.basin_below } else { f32::NEG_INFINITY };
                            let t = Instant::now();
                            let fast = [level_at(d1, cut, area, floor(a1), &mut lc), level_at(d2, cut, area, floor(a2), &mut lc)];
                            let secs = t.elapsed().as_secs_f64();
                            let (mut differ, mut reached, mut worst) = (0, 0, 0f32);
                            for (d, f) in [d1, d2].into_iter().zip(fast) {
                                lcurve(d, cut, &[area], &mut l, &[], &mut sz, &mut lc2);
                                // lcurve reads `cut` for an area not reached below it
                                let exact = (l[0] < cut).then_some(l[0]);
                                match (f, exact) {
                                    (Some(f), Some(e)) => {
                                        reached += 1;
                                        worst = worst.max((f - e).abs());
                                        differ += (f != e) as usize;
                                    }
                                    (None, None) => {}
                                    _ => differ += 1,
                                }
                            }
                            let mut g = out.lock().unwrap();
                            g.0 += secs;
                            g.1 += differ;
                            g.2 += reached;
                            g.3 = g.3.max(worst);
                        }
                        let mut w = work.lock().unwrap();
                        for (t, v) in w.iter_mut().zip(lc.work) {
                            *t += v;
                        }
                    });
                }
            });
            let (secs, differ, reached, worst) = out.into_inner().unwrap();
            let w = work.into_inner().unwrap();
            let per = |v: u64| v as f64 / (2 * seeds.len()) as f64;
            println!(
                "{} worlds: level_at {:.3} ms a world (both tori), {differ} of {} tori differ from the full merge tree (largest difference {worst}), {reached} reach {area} cells below {cut}",
                seeds.len(),
                1e3 * secs / seeds.len() as f64,
                2 * seeds.len()
            );
            println!(
                "  a torus: {:.0} runs, {:.0} cells gathered, {:.0} joined; ms in runs {:.3}, gathering {:.3}, sorting {:.3}, joining {:.3}",
                per(w[0]),
                per(w[1]),
                per(w[2]),
                per(w[3]) / 1e6,
                per(w[4]) / 1e6,
                per(w[5]) / 1e6,
                per(w[6]) / 1e6
            );
        }
        Some("lcurve") => {
            // lcurve --seeds-from F1,F2 [--min-island 6000000] [--random-base 9100001 --random 3000]
            // [--areas 1,4,9,16,23,27,36] [--top -0.2] [--threads T] [--out lcurve.tsv]: each world's
            // scan and, per torus, the level at which its largest low region reaches each area
            // (`mushroom::lcurve`, 512-block cells); the report: how well those levels separate
            // the worlds whose scan finds an island of --min-island (the files' seeds with one)
            // from random ones
            let min_island: u64 = arg(&args, "--min-island", 6_000_000);
            let mut seeds: Vec<(i64, bool)> = file_seeds(&arg(&args, "--seeds-from", String::new()), min_island).into_iter().map(|s| (s, false)).collect();
            let (rb, rn): (i64, i64) = (arg(&args, "--random-base", 9_100_001), arg(&args, "--random", 3000));
            seeds.extend((0..rn).map(|i| (rb + i, true)));
            // (ascending: `lcurve` reads each area's level as its sweep passes it)
            let mut areas: Vec<u32> = arg(&args, "--areas", String::from("1,4,9,16,23,27,36")).split(',').map(|a| a.parse().unwrap()).collect();
            areas.sort_unstable();
            areas.dedup();
            // (ascending: `lcurve` reads each level's area as its sweep passes it)
            let mut levels: Vec<f32> = arg(&args, "--levels", String::from("-0.7,-0.65,-0.6,-0.55,-0.5")).split(',').map(|a| a.parse().unwrap()).collect();
            levels.sort_by(f32::total_cmp);
            let top: f32 = arg(&args, "--top", -0.2);
            let threads: usize = arg(&args, "--threads", std::thread::available_parallelism().map_or(8, |n| n.get()));
            eprintln!("{} worlds ({} from the files), {threads} threads", seeds.len(), seeds.len() - rn as usize);
            // both tori of every world: no world skipped for its basins
            let o = Opts { region_min: 0, phi_area: 0, phi_area2: 0, pre_area: 0, pre_area2: 0, cphi_area: 0, ..o.clone() };
            let (rows, next) = (Mutex::new(Vec::new()), AtomicUsize::new(0));
            let t0 = Instant::now();
            std::thread::scope(|s| {
                for _ in 0..threads {
                    s.spawn(|| {
                        let (mut sc, mut lc) = (Scratch::default(), LCurve::default());
                        let (mut l1, mut l2) = (vec![0f32; areas.len()], vec![0f32; areas.len()]);
                        let (mut s1, mut s2) = (vec![0u32; levels.len()], vec![0u32; levels.len()]);
                        while let Some(&(seed, random)) = seeds.get(next.fetch_add(1, Ordering::Relaxed)) {
                            let (_, pairs) = scan(seed, &o, &mut sc);
                            let best = sc.islands.first().map_or(0, |i| i.area());
                            let (d1, d2) = sc.tori();
                            lcurve(d1, top, &areas, &mut l1, &levels, &mut s1, &mut lc);
                            lcurve(d2, top, &areas, &mut l2, &levels, &mut s2, &mut lc);
                            rows.lock().unwrap().push(Row { seed, random, best, pairs, l1: l1.clone(), l2: l2.clone(), s1: s1.clone(), s2: s2.clone() });
                        }
                    });
                }
            });
            let rows = rows.into_inner().unwrap();
            eprintln!("{:.1} s", t0.elapsed().as_secs_f64());
            let mut f = std::fs::File::create(arg(&args, "--out", String::from("lcurve.tsv"))).unwrap();
            for r in &rows {
                let l: Vec<String> = r.l1.iter().chain(&r.l2).map(|v| format!("{v:.3}")).chain(r.s1.iter().chain(&r.s2).map(|s| s.to_string())).collect();
                writeln!(f, "{}\t{}\t{}\t{}\t{}", r.seed, r.random as u8, r.best, r.pairs, l.join("\t")).unwrap();
            }
            // --also A:B,...: (area, bound) tests the joint report's worlds pass besides
            let also: Vec<(u32, f32)> = arg(&args, "--also", String::new())
                .split(',')
                .filter_map(|s| s.split_once(':').and_then(|(a, b)| Some((a.trim().parse().ok()?, b.trim().parse().ok()?))))
                .collect();
            lcurve_report(&rows, &areas, &levels, min_island, arg(&args, "--show", 8), arg(&args, "--joint", 23), &also);
        }
        Some("tail") => {
            // tail [--n 4000] [--p0 0.1] [--moves 300] [--max 14000000] [--seed 1] [--threads T]:
            // the chance that a place's island reaches each size, by subset simulation over the
            // noise's own inputs (src/tail.rs)
            let threads = arg(&args, "--threads", std::thread::available_parallelism().map_or(8, |n| n.get()));
            let cal: String = arg(&args, "--calibrate", String::new());
            if !cal.is_empty() {
                tail::calibrate(&cal, arg(&args, "--min", 8_000_000), arg(&args, "--align", 512.0));
                return;
            }
            let stats: Vec<f64> = arg(&args, "--stats", String::new()).split(',').filter(|s| !s.is_empty()).map(|s| s.parse().unwrap()).collect();
            tail::run(arg(&args, "--n", 4000), arg(&args, "--p0", 0.1), arg(&args, "--moves", 300), arg(&args, "--max", 14e6), arg(&args, "--seed", 1u64), threads, &stats);
        }
        Some("shifted") => {
            // shifted --list F [--min 8000000] [--shifts 16] [--seed 1] [--threads T] [scan flags]:
            // each island of the ranked list F (`top --ranked 1`) scanned again in its world
            // moved by random offsets (`World::shift`, both in [0, 1024) blocks: the island as if
            // it lay elsewhere against the scan's grids), with the scan's settings and flags: how
            // often the scan still finds it (an island of at least 97% of its area); the first
            // shift is 0 (it must find it)
            let list: String = arg(&args, "--list", String::new());
            let (min, shifts, rs): (u64, usize, u64) = (arg(&args, "--min", 8_000_000), arg(&args, "--shifts", 16), arg(&args, "--seed", 1));
            // --verbose 1: each shifted miss, with what the scan found instead
            let verbose = arg(&args, "--verbose", 0u8) != 0;
            let p0: (u32, f32, usize) = (arg(&args, "--p0-area", 0), arg(&args, "--p0-below", -0.45), arg(&args, "--p0-octaves", 2));
            let text = std::fs::read_to_string(&list).unwrap_or_else(|e| panic!("{list}: {e}"));
            let isl: Vec<(i64, u64)> = text
                .lines()
                .skip(1)
                .filter_map(|l| {
                    let c: Vec<&str> = l.split('\t').collect();
                    Some((c.get(1)?.parse().ok()?, c.get(2)?.parse().ok()?))
                })
                .filter(|&(_, a)| a >= min)
                .collect();
            let jobs: Vec<(usize, usize)> = (0..isl.len()).flat_map(|i| (0..shifts).map(move |k| (i, k))).collect();
            let threads = arg(&args, "--threads", std::thread::available_parallelism().map_or(8, |n| n.get())).min(jobs.len().max(1));
            let (next, found) = (AtomicUsize::new(0), Mutex::new(vec![vec![false; shifts]; isl.len()]));
            let t0 = Instant::now();
            std::thread::scope(|s| {
                for _ in 0..threads {
                    s.spawn(|| {
                        let mut sc = Scratch::default();
                        while let Some(&(i, k)) = jobs.get(next.fetch_add(1, Ordering::Relaxed)) {
                            let (seed, area) = isl[i];
                            let mut h = rs ^ (seed as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ (k as u64).wrapping_mul(0xD1B5_4A32_D192_ED03);
                            let mut unit = || {
                                h = (h ^ (h >> 31)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
                                h ^= h >> 29;
                                (h >> 11) as f64 / (1u64 << 53) as f64
                            };
                            sc.world.shift = if k == 0 { [0.0; 2] } else { [(unit() * 1024.0).floor(), (unit() * 1024.0).floor()] };
                            let (places, pairs) = scan(seed, &o, &mut sc);
                            // found: measured at 97% of its area or more, or its rough flood at 95%
                            // (the offset noise is not moved, so the exact flood can lose a neck)
                            let mut hit = sc.islands.iter().any(|j| j.area() as f64 >= 0.97 * area as f64 || j.est as f64 >= 0.95 * area as f64);
                            // --p0-area A [--p0-below L] [--p0-octaves K]: and both tori hold a basin
                            // of A cells below L on the 2,048-block grid from their first K octaves
                            if p0.0 > 0 {
                                sc.coarse_octaves = p0.2;
                                let (a1, a2) = sc.coarse_basins(seed, p0.1, 11);
                                sc.coarse_octaves = 0;
                                hit &= a1 >= p0.0 && a2 >= p0.0;
                            }
                            if verbose && !hit {
                                let best = sc.islands.first().map_or(0.0, |j| j.area() as f64 / area as f64);
                                let est = sc.islands.first().map_or(0.0, |j| j.est as f64 / area as f64);
                                eprintln!("miss {seed} shift {:?}: {places} places, {pairs} pairs, {} measured, best {best:.3} of the island (est {est:.3})", sc.world.shift, sc.islands.len());
                            }
                            found.lock().unwrap()[i][k] = hit;
                        }
                    });
                }
            });
            let found = found.into_inner().unwrap();
            let (mut all, mut hits, mut controls) = (0usize, 0usize, 0usize);
            for (i, f) in found.iter().enumerate() {
                let h = f[1..].iter().filter(|&&b| b).count();
                println!("{}\t{:.3}m\t{}\t{h} of {}", isl[i].0, isl[i].1 as f64 / 1e6, if f[0] { "found" } else { "MISSED at 0" }, shifts - 1);
                (all, hits, controls) = (all + shifts - 1, hits + h, controls + f[0] as usize);
            }
            println!("{} islands ({} found unshifted); shifted: {hits} of {all} found ({:.1}%), {:.1} s", isl.len(), controls, 100.0 * hits as f64 / all.max(1) as f64, t0.elapsed().as_secs_f64());
        }
        Some("ceiling") => {
            // ceiling [--octaves 0,1,2,3,4,5,6,7,8] [--seed 1] [--nx 16] [--nz 33]: the island at
            // block (0, 0) when the listed octaves' Perlin inputs (both sums: permutation and
            // offsets) are built for it (`design`) instead of drawn from a seed; the rest of
            // world --seed's noise as drawn
            let seed: i64 = arg(&args, "--seed", 1);
            let (nx, nz): (usize, usize) = (arg(&args, "--nx", 16), arg(&args, "--nz", 33));
            let octs: Vec<usize> = arg(&args, "--octaves", String::from("0,1,2,3,4,5,6,7,8")).split(',').filter(|s| !s.is_empty()).map(|s| s.parse().unwrap()).collect();
            let mut w = World::default();
            w.seed(seed);
            for &i in &octs {
                let (freq, weight) = {
                    let o = w.cont.octave(i);
                    (o.2, o.3)
                };
                for s in 0..2 {
                    let (perlin, worst) = design(nx, nz, (seed as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ (2 * i + s) as u64);
                    w.cont.layers[2 * i + s] = perlin;
                    // the layer reads block x at x / 4 * freq (the second sum K times that)
                    let lattice = 4.0 / freq / if s == 1 { K } else { 1.0 };
                    eprintln!(
                        "octave {i} sum {}: weight {weight:.4}, {lattice:.0}-block lattice, patch {:.0} x {:.0} blocks, its largest value {worst:.3}",
                        s + 1,
                        (nx - 1) as f64 * lattice,
                        (nz - 1) as f64 * lattice
                    );
                }
            }
            let t0 = Instant::now();
            match island(&w, 0, 0, 64, 50_000_000, &mut Flood::default()) {
                Some(isl) => print!("{}{}", if isl.capped { "capped at 50M cells: " } else { "" }, line(seed, &isl)),
                None => println!("no mushroom cell near 0 0"),
            }
            eprintln!("{:.1} s", t0.elapsed().as_secs_f64());
        }
        Some("commission") => {
            // commission --base B --worlds N [--threads T] [--size 8000000] [--gpu]: COMMISSION's
            // GPU pipeline on CPU threads (`mushroom::commission`; with --gpu, on the machine's
            // NVIDIA GPU, `mushroom::gpu`, the same counts and places): its stage table, then each
            // place that passed every stage with the exact island there and the world's largest
            // (`scan`), marked * from --size. With --out F [--chunk 1099511627776] [--stop-at UNIX]
            // [--swap PATH]: the same over the range in chunks, resumable (`commission_scan`)
            let threads: usize = arg(&args, "--threads", std::thread::available_parallelism().map_or(8, |n| n.get()));
            let (base, n): (i64, u64) = (arg(&args, "--base", 1i64), arg(&args, "--worlds", 1u64 << 32));
            let out: String = arg(&args, "--out", String::new());
            let gpu = args.iter().any(|a| a == "--gpu");
            if !out.is_empty() {
                let (chunk, stop_at, swap) = (arg(&args, "--chunk", 1u64 << 40), arg(&args, "--stop-at", u64::MAX), arg(&args, "--swap", String::new()));
                commission_scan(&o, &CommissionRun { base, n, threads, out, chunk, stop_at, swap, gpu });
            } else {
                let r = if gpu {
                    let g = mushroom::gpu::Gpu::new().unwrap_or_else(|e| panic!("--gpu: {e}"));
                    mushroom::gpu::search(&g, base, n, threads).unwrap_or_else(|e| panic!("--gpu: {e}"))
                } else {
                    commission::search(base, n, threads)
                };
                print!("{}", r.table());
                let size: u64 = arg(&args, "--size", 8_000_000);
                let mut sc = Scratch::default();
                for &(seed, x, z) in &r.found {
                    let mut w = World::default();
                    w.seed(seed);
                    let here = island(&w, x, z, 64, u64::MAX, &mut Flood::default()).map_or(0, |i| i.area());
                    scan(seed, &o, &mut sc);
                    let (best, at) = sc.islands.first().map_or((0, [0, 0]), |i| (i.area(), i.at));
                    println!("{seed}\t{x}\t{z}\there {here}\tlargest {best} at {} {}{}", at[0], at[1], if here.max(best) >= size { "\t*" } else { "" });
                }
            }
        }
        Some("gpu-check") => {
            // gpu-check --base B --worlds N: `commission --gpu`'s search against the CPU's on every
            // thread over the same seeds: both stage tables, and whether every stage's counts and
            // the places match (exit 1 if not; `gpu::check_search`)
            let g = mushroom::gpu::Gpu::new().unwrap_or_else(|e| panic!("gpu-check: {e}"));
            match mushroom::gpu::check_search(&g, arg(&args, "--base", 135_200_000_001i64), arg(&args, "--worlds", 1u64 << 32)) {
                Ok(s) => println!("{s}"),
                Err(s) => {
                    println!("{s}");
                    std::process::exit(1);
                }
            }
        }
        Some("deploy") => {
            // deploy --fleet F --workspace W --copy 'PROGRAM ... {src} {node}:{path}' [--state
            // deploy-state] [--baseline BIN] [--base 135200000001] [--worlds 20000000000]: a new
            // finder build onto the search boxes, each build checked first (`deploy`)
            let s = |k: &str| arg(&args, k, String::new());
            let (fleet, workspace, copy) = (s("--fleet"), s("--workspace"), s("--copy"));
            assert!(!fleet.is_empty() && !workspace.is_empty() && !copy.is_empty(), "deploy needs --fleet, --workspace and --copy");
            let state = arg(&args, "--state", String::from("deploy-state"));
            deploy(&fleet, &workspace, &state, &s("--baseline"), &copy, arg(&args, "--base", 135_200_000_001i64), arg(&args, "--worlds", 20_000_000_000u64));
        }
        Some("filter-seeds") => {
            // filter-seeds --base B --worlds N | --seeds-from F1,D2 [--min-island 7200000]: how many
            // seeds pass COMMISSION's seed filter (`commission::Config::score`) at five cuts (theirs:
            // 0.038), of seeds B..B+N or of the files' seeds, by their largest island's size
            let c = commission::Config::default();
            let cuts = [0.025f32, 0.03, 0.035, commission::MAX_SCORE, 0.045];
            let row = |label: String, counts: [u64; 5], n: u64| {
                let parts: Vec<String> = cuts.iter().zip(counts).map(|(cut, k)| format!("< {cut}: {k} ({:.4}%)", 100.0 * k as f64 / n.max(1) as f64)).collect();
                println!("{label}: {}", parts.join(", "));
            };
            let count = |scores: &mut dyn Iterator<Item = f32>| {
                let mut m = [0u64; 5];
                for s in scores {
                    for (m, &cut) in m.iter_mut().zip(&cuts) {
                        *m += (s < cut) as u64;
                    }
                }
                m
            };
            let files: String = arg(&args, "--seeds-from", String::new());
            if files.is_empty() {
                let (b, n): (i64, i64) = (arg(&args, "--base", 1), arg(&args, "--worlds", 4_000_000));
                let t = std::thread::available_parallelism().map_or(8, |n| n.get()) as i64;
                let c = &c;
                let m = std::thread::scope(|s| {
                    let hs: Vec<_> = (0..t).map(|k| s.spawn(move || count(&mut (b + n * k / t..b + n * (k + 1) / t).map(|seed| c.score(seed))))).collect();
                    hs.into_iter().map(|h| h.join().unwrap()).fold([0u64; 5], |a, m| std::array::from_fn(|i| a[i] + m[i]))
                });
                row(format!("seeds {b} to {}", b + n - 1), m, n as u64);
            } else {
                let min_island: u64 = arg(&args, "--min-island", 7_200_000);
                let best = best_by_seed(&files, min_island);
                let mut floors = vec![min_island];
                floors.extend([7_500_000, 8_000_000, 8_500_000, 9_000_000].into_iter().filter(|&f| f > min_island));
                for floor in floors {
                    let seeds: Vec<i64> = best.iter().filter(|(_, v)| v.0 >= floor).map(|(&s, _)| s).collect();
                    if !seeds.is_empty() {
                        row(format!("islands of {:.1}m+ ({} seeds)", floor as f64 / 1e6, seeds.len()), count(&mut seeds.iter().map(|&s| c.score(s))), seeds.len() as u64);
                    }
                }
            }
        }
        _ => eprintln!("usage: mushroom scan|world|island|lcurve|commission|gpu-check|filter-seeds (see the source's header)"),
    }
}

/// `mushroom commission --out F`: seeds base..base + n in chunks of `chunk`, skipping those
/// F.progress lists ("r LO HI", HI exclusive). A chunk's places are measured on threads of their
/// own while the next chunk runs (`measure_places`, on as many threads as places, up to the
/// run's), their islands appended to F as scan-file lines in the places' order, then the chunk's
/// line to F.progress: a chunk is done only once its islands are written. Stops before a chunk
/// once the clock is past `stop_at` (unix seconds). When a file appears at `swap` (a new build,
/// `mushroom deploy`), it is renamed to `swap`-UNIX and, once every measured chunk is written, run
/// in this process's place with the same arguments: it resumes where this one stopped. With
/// `gpu`, the chunks run on the GPU (`gpu::search`), after a check of this build's GPU search
/// against its CPU one on `GPU_CHECK` (any stage's counts off: exit 1, the --out files untouched),
/// so every build a --swap brings onto a GPU box checks itself there first.
fn commission_scan(o: &Opts, run: &CommissionRun) {
    let &CommissionRun { base, n, threads, ref out, chunk, stop_at, ref swap, gpu } = run;
    // on the GPU, first this build's GPU against its CPU on a fixed range, before --out is touched
    let g = gpu.then(|| {
        let g = mushroom::gpu::Gpu::new().unwrap_or_else(|e| panic!("--gpu: {e}"));
        match mushroom::gpu::check_search(&g, GPU_CHECK.0, GPU_CHECK.1) {
            Ok(s) => println!("gpu check: {}", s.lines().next().unwrap_or_default()),
            Err(s) => {
                println!("gpu check FAILED, nothing written:\n{s}");
                std::process::exit(1);
            }
        }
        g
    });
    let prog = format!("{out}.progress");
    // a run stopped mid-write can leave a partial last line: cut it (its chunk has no progress
    // line yet, so the chunk runs again)
    trim_partial_line(out);
    trim_partial_line(&prog);
    let done: std::collections::HashSet<(i64, i64)> = std::fs::read_to_string(&prog)
        .unwrap_or_default()
        .lines()
        .filter_map(|l| {
            let f: Vec<&str> = l.split_whitespace().collect();
            if f.len() == 3 && f[0] == "r" { Some((f[1].parse().ok()?, f[2].parse().ok()?)) } else { None }
        })
        .collect();
    let chunks = n.div_ceil(chunk);
    let todo: Vec<(i64, u64)> = (0..chunks)
        .map(|i| (base + (i * chunk) as i64, chunk.min(n - i * chunk)))
        .filter(|&(lo, len)| !done.contains(&(lo, lo + len as i64)))
        .collect();
    println!("{chunks} chunks of {chunk} seeds from {base}, {} done before; {threads} threads", chunks - todo.len() as u64);
    let (tx, rx) = std::sync::mpsc::channel::<(i64, i64, Vec<(i64, i32, i32)>)>();
    let (o2, out2) = (o.clone(), out.to_string());
    let measurer = std::thread::spawn(move || {
        let open = |p: &str| std::fs::OpenOptions::new().create(true).append(true).open(p).unwrap_or_else(|e| panic!("{p}: {e}"));
        let (mut f, mut pf) = (open(&out2), open(&format!("{out2}.progress")));
        for (lo, hi, found) in rx {
            let t = Instant::now();
            for ((seed, x, z), isl) in found.iter().copied().zip(measure_places(&o2, &found, threads)) {
                let best = isl.first().map_or(0, |i| i.area());
                println!("found {seed} at {x} {z}: {}", isl.iter().map(|i| format!("{:.3}m at {} {}", i.area() as f64 / 1e6, i.at[0], i.at[1])).collect::<Vec<_>>().join(", "));
                for i in &isl {
                    f.write_all(line(seed, i).as_bytes()).expect("write --out");
                }
                if best == 0 {
                    println!("  (no island measured at {seed} {x} {z})");
                }
            }
            writeln!(pf, "r {lo} {hi}").expect("write --out progress");
            if !found.is_empty() {
                println!("measured chunk {lo}..{hi}'s {} places in {:.1} s", found.len(), t.elapsed().as_secs_f64());
            }
        }
    });
    let now = || std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
    let mut total = commission::Report { stats: [[0; 3]; 14], found: Vec::new(), seeds: 0, threads, secs: 0.0 };
    let t0 = Instant::now();
    let mut swapped = None;
    for (k, &(lo, len)) in todo.iter().enumerate() {
        if now() >= stop_at {
            println!("stopping: past --stop-at {stop_at}");
            break;
        }
        if !swap.is_empty() && std::path::Path::new(swap).exists() {
            let to = format!("{swap}-{}", now());
            std::fs::rename(swap, &to).unwrap_or_else(|e| panic!("swap: {swap} -> {to}: {e}"));
            println!("swap: new binary {to}; it takes over once this one's places are written");
            swapped = Some(to);
            break;
        }
        let r = match &g {
            Some(g) => mushroom::gpu::search(g, lo, len, threads).unwrap_or_else(|e| panic!("--gpu: {e}")),
            None => commission::search(lo, len, threads),
        };
        for (a, b) in total.stats.iter_mut().zip(r.stats) {
            for (x, y) in a.iter_mut().zip(b) {
                *x += y;
            }
        }
        (total.seeds, total.secs) = (total.seeds + r.seeds, total.secs + r.secs);
        total.found.extend(&r.found);
        let wall = t0.elapsed().as_secs_f64();
        println!(
            "chunk {lo}..{}: {:.1} s, {:.2} G seeds/s, {} places; {} of {} chunks, {:.3e} seeds in {wall:.0} s ({:.2} G/s)",
            lo + len as i64,
            r.secs,
            len as f64 / r.secs / 1e9,
            r.found.len(),
            k + 1,
            todo.len(),
            total.seeds as f64,
            total.seeds as f64 / wall / 1e9
        );
        tx.send((lo, lo + len as i64, r.found)).expect("measurer gone");
    }
    drop(tx);
    measurer.join().expect("measurer panicked");
    if total.seeds > 0 {
        total.secs = t0.elapsed().as_secs_f64();
        print!("{}", total.table());
    }
    if let Some(to) = swapped {
        use std::os::unix::{fs::PermissionsExt, process::CommandExt};
        std::fs::set_permissions(&to, std::fs::Permissions::from_mode(0o755)).unwrap_or_else(|e| panic!("swap: {to}: {e}"));
        std::io::stdout().flush().expect("stdout");
        let err = std::process::Command::new(&to).args(std::env::args_os().skip(1)).exec();
        panic!("swap: exec {to}: {err}");
    }
}

/// The range `commission --gpu --out` checks its GPU's search against its CPU's on before its
/// first chunk (`gpu::check_search`): 2^32 seeds, 0.2 s on an A100, 12 s on its box's 22 threads.
const GPU_CHECK: (i64, u64) = (135_200_000_001, 1 << 32);

/// A resumable `commission --out` run (`commission_scan`).
struct CommissionRun {
    base: i64,
    n: u64,
    threads: usize,
    out: String,
    chunk: u64,
    stop_at: u64,
    /// where a new build to switch to appears ("" = never)
    swap: String,
    /// the chunks on the GPU (`gpu::search`) rather than the CPU (`commission::search`)
    gpu: bool,
}

/// `commission_islands` of each place, on up to `threads` threads at once: the places' islands
/// in the places' order.
fn measure_places(o: &Opts, found: &[(i64, i32, i32)], threads: usize) -> Vec<Vec<Island>> {
    let next = std::sync::atomic::AtomicUsize::new(0);
    let mut out: Vec<(usize, Vec<Island>)> = std::thread::scope(|s| {
        let hs: Vec<_> = (0..threads.min(found.len()).max(1))
            .map(|_| {
                let next = &next;
                s.spawn(move || {
                    let (mut sc, mut v) = (Scratch::default(), Vec::new());
                    loop {
                        let i = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                        let Some(&(seed, x, z)) = found.get(i) else { break };
                        v.push((i, commission_islands(o, seed, x, z, &mut sc)));
                    }
                    v
                })
            })
            .collect();
        hs.into_iter().flat_map(|h| h.join().unwrap()).collect()
    });
    out.sort_by_key(|&(i, _)| i);
    out.into_iter().map(|(_, isl)| isl).collect()
}

/// `mushroom deploy`: builds the finder in `workspace` once per target CPU the fleet file names
/// (lines: node, target CPU, path, tab-separated; # comments), checks every build against
/// `baseline` (identical stage counts on seeds base..base + worlds, and the speed of each, here),
/// then copies each node its CPU's build to its path with `copy` (its {src}, {node}, {path}
/// replaced; split on spaces, no shell), all nodes at once. The first build becomes the next
/// baseline (`state`/current) and the deploy a line of `state`/deploys.tsv.
fn deploy(fleet: &str, workspace: &str, state: &str, baseline: &str, copy: &str, base: i64, worlds: u64) {
    let rows: Vec<[String; 3]> = std::fs::read_to_string(fleet)
        .unwrap_or_else(|e| panic!("{fleet}: {e}"))
        .lines()
        .filter(|l| !l.trim().is_empty() && !l.starts_with('#'))
        .map(|l| match l.split('\t').collect::<Vec<_>>()[..] {
            [node, cpu, path] => [node.to_string(), cpu.to_string(), path.to_string()],
            _ => panic!("{fleet}: want node, target CPU, path: {l}"),
        })
        .collect();
    let mut cpus: Vec<&str> = rows.iter().map(|r| r[1].as_str()).collect();
    cpus.sort_unstable();
    cpus.dedup();
    std::fs::create_dir_all(state).unwrap_or_else(|e| panic!("{state}: {e}"));
    let mut builds: Vec<(String, String)> = Vec::new();
    for cpu in cpus {
        let target = format!("{state}/target-{cpu}");
        let st = std::process::Command::new("cargo")
            .args(["build", "--release", "--offline", "-p", "mushroom"])
            .current_dir(workspace)
            .env("RUSTFLAGS", format!("-C target-cpu={cpu}"))
            .env("CARGO_TARGET_DIR", &target)
            .status()
            .expect("cargo");
        assert!(st.success(), "cargo build for {cpu} failed");
        let bin = format!("{state}/mushroom-{cpu}");
        std::fs::copy(format!("{target}/release/mushroom"), &bin).unwrap_or_else(|e| panic!("{bin}: {e}"));
        builds.push((cpu.to_string(), bin));
    }
    let baseline = if baseline.is_empty() { format!("{state}/current") } else { baseline.to_string() };
    let (want, t0) = stage_counts(&baseline, base, worlds);
    println!("baseline {baseline}: {} stages, {:.2} G seeds/s", want.len(), worlds as f64 / t0 / 1e9);
    let mut rates = Vec::new();
    for (cpu, bin) in &builds {
        let (got, t) = stage_counts(bin, base, worlds);
        assert!(got == want, "the {cpu} build's stage counts differ from the baseline's:\n{got:?}\n{want:?}");
        println!("{cpu} build: stage counts identical, {:.2} G seeds/s ({:.3}x)", worlds as f64 / t / 1e9, t0 / t);
        rates.push(format!("{cpu} {:.3}x", t0 / t));
    }
    let jobs: Vec<_> = rows
        .iter()
        .map(|[node, cpu, path]| {
            let src = &builds.iter().find(|b| &b.0 == cpu).expect("built").1;
            let argv: Vec<String> = copy.split(' ').filter(|w| !w.is_empty()).map(|w| w.replace("{src}", src).replace("{node}", node).replace("{path}", path)).collect();
            let label = format!("{node}:{path}");
            std::thread::spawn(move || (label, std::process::Command::new(&argv[0]).args(&argv[1..]).output()))
        })
        .collect();
    let mut failed = 0;
    for j in jobs {
        let (label, r) = j.join().expect("copy thread");
        match r {
            Ok(o) if o.status.success() => println!("{label}: copied"),
            Ok(o) => {
                failed += 1;
                println!("{label}: FAILED ({}) {}", o.status, String::from_utf8_lossy(&o.stderr).trim());
            }
            Err(e) => {
                failed += 1;
                println!("{label}: FAILED {e}");
            }
        }
    }
    std::fs::copy(&builds[0].1, format!("{state}/current")).expect("new baseline");
    let head = std::process::Command::new("git").args(["-C", &format!("{workspace}/crates/mushroom"), "rev-parse", "HEAD"]).output().map_or(String::new(), |o| String::from_utf8_lossy(&o.stdout).trim().to_string());
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
    let mut log = std::fs::OpenOptions::new().create(true).append(true).open(format!("{state}/deploys.tsv")).expect("deploys.tsv");
    writeln!(log, "{now}\t{head}\t{}\t{} of {} nodes", rates.join(", "), rows.len() - failed, rows.len()).expect("deploys.tsv");
    println!("{} of {} nodes have the new build ({head}); each --swap run switches to it at its next chunk", rows.len() - failed, rows.len());
    assert!(failed == 0, "{failed} copies failed");
}

/// `bin commission --base B --worlds N`: its stage table's (stage, inputs, outputs), and the
/// run's wall time.
fn stage_counts(bin: &str, base: i64, worlds: u64) -> (Vec<(String, u64, u64)>, f64) {
    let t = Instant::now();
    let out = std::process::Command::new(bin).args(["commission", "--base", &base.to_string(), "--worlds", &worlds.to_string()]).output().unwrap_or_else(|e| panic!("{bin}: {e}"));
    let secs = t.elapsed().as_secs_f64();
    assert!(out.status.success(), "{bin}: {}", out.status);
    (stage_lines(&String::from_utf8_lossy(&out.stdout)), secs)
}

/// The (stage, inputs, outputs) of a `commission` stage table: its lines with "inputs -> outputs".
fn stage_lines(table: &str) -> Vec<(String, u64, u64)> {
    table
        .lines()
        .filter_map(|l| {
            let f: Vec<&str> = l.split_whitespace().collect();
            let p = f.iter().position(|&w| w == "->")?;
            Some((f.first()?.to_string(), f.get(p.checked_sub(1)?)?.parse().ok()?, f.get(p + 1)?.parse().ok()?))
        })
        .collect()
}

/// Cuts a file back to its last complete line (what a run stopped mid-write leaves).
fn trim_partial_line(path: &str) {
    let Ok(bytes) = std::fs::read(path) else { return };
    if bytes.last().is_some_and(|&b| b != b'\n') {
        let keep = bytes.iter().rposition(|&b| b == b'\n').map_or(0, |i| i + 1);
        let f = std::fs::OpenOptions::new().write(true).open(path).unwrap_or_else(|e| panic!("{path}: {e}"));
        f.set_len(keep as u64).unwrap_or_else(|e| panic!("{path}: {e}"));
        println!("{path}: cut a partial last line ({} bytes)", bytes.len() - keep);
    }
}

/// The islands of a place that passed COMMISSION's stages, largest first: every island holding a
/// cell of a 128-block lattice within 4,096 blocks of it (the place is a mean of low samples and
/// can sit beside its island), and the scan's islands of the world, each once.
fn commission_islands(o: &Opts, seed: i64, x: i32, z: i32, sc: &mut Scratch) -> Vec<Island> {
    let mut w = World::default();
    w.seed(seed);
    let mut f = Flood::default();
    let mut v: Vec<Island> = Vec::new();
    for dz in (-4096..=4096).step_by(128) {
        for dx in (-4096..=4096).step_by(128) {
            v.extend(island(&w, x + dx, z + dz, 0, u64::MAX, &mut f));
        }
    }
    // the near islands of at least 1M blocks, and the largest
    v.sort_by_key(|i| std::cmp::Reverse(i.cells));
    let mut keep: Vec<Island> = v.iter().enumerate().filter(|(k, i)| *k == 0 || i.area() >= 1_000_000).map(|(_, i)| i.clone()).collect();
    scan(seed, o, sc);
    for i in &sc.islands {
        if !keep.iter().any(|k| k.at == i.at) {
            keep.push(i.clone());
        }
    }
    keep.sort_by_key(|i| std::cmp::Reverse(i.cells));
    keep
}

/// A permutation being built (`design`): its entries and the indices and values taken.
struct Perm {
    p: [u8; 256],
    idx: [bool; 256],
    val: [bool; 256],
}

impl Perm {
    fn put(&mut self, i: usize, v: usize) {
        assert!(!self.idx[i] && !self.val[v], "index {i} or value {v} taken twice");
        (self.p[i], self.idx[i], self.val[v]) = (v as u8, true, true);
    }
}

/// Perlin inputs (permutation and offsets) built so that the noise's slice y = 0 stays at most
/// about -0.35 over a patch of nx by nz lattice corners centred on the origin (`ceiling`). Every
/// corner just below the slice gets a gradient pointing down and every one just above a gradient
/// pointing up, the slice half way between, so their y terms add -0.5 everywhere; the other
/// component is ordered so that a + never follows a - along it (those terms then stay at most
/// +0.147, with a -0.5 dip where it changes). The game's hash ties the corners together: low
/// corner (X, Z) reads p[A(X) + Z] with A(X) = p[p[X] + Y0], high corner p[B(X) + Z] with
/// B(X) = p[p[X] + Y0 + 1]. So p[128..192) holds the 64 z-only down gradients (g_z -1 first),
/// p[192..256) the 64 x-only up ones (g_x -1 first; B increasing in X), A(X), B(X) and p[X]
/// other values (Y0 = 0: p[X] = q routes to p[q] = A(X), p[q + 1] = B(X)); the patch's X are
/// 128 - nx..128, its Z 0..nz. The rest of p is shuffled by `salt`. Returns the inputs and the
/// largest value measured over the patch.
fn design(nx: usize, nz: usize, salt: u64) -> (Perlin, f32) {
    let mut m = Perm { p: [0; 256], idx: [false; 256], val: [false; 256] };
    let res = |r: &[usize]| (0..256usize).filter(|v| r.contains(&(v & 15))).collect::<Vec<_>>();
    for (k, v) in res(&[11, 15]).into_iter().chain(res(&[9, 13])).enumerate() {
        m.put(128 + k, v);
    }
    for (k, v) in res(&[1, 14]).into_iter().chain(res(&[0, 12])).enumerate() {
        m.put(192 + k, v);
    }
    // A(X): free values whose windows [A, A + nz) fit p[128..192), nearest the one that puts the
    // g_z change mid-patch; B(X) likewise in p[192..256), increasing
    let near = |lo: usize, hi: usize, mid: usize, m: &Perm| {
        let mut c: Vec<usize> = (lo..=hi).filter(|&v| !m.val[v]).collect();
        c.sort_by_key(|&v| v.abs_diff(mid));
        c.truncate(nx);
        c
    };
    let a = near(128, 192 - nz, 160 - nz / 2, &m);
    let mut b = near(192, 256 - nz, 224 - nz / 2, &m);
    assert!(a.len() == nx && b.len() == nx, "no room for {nx} x {nz} corners");
    b.sort_unstable();
    let mut reserved = m.val;
    for &v in a.iter().chain(&b) {
        reserved[v] = true;
    }
    let x0 = 128 - nx;
    let mut q = 0usize;
    for k in 0..nx {
        while q + 1 < x0 && (m.idx[q] || m.idx[q + 1] || m.val[q] || reserved[q]) {
            q += 1;
        }
        assert!(q + 1 < x0, "no room to route {nx} columns");
        m.put(x0 + k, q);
        m.put(q, a[k]);
        m.put(q + 1, b[k]);
        q += 2;
    }
    let mut free: Vec<usize> = (0..256).filter(|&v| !m.val[v]).collect();
    let mut s = salt | 1;
    for i in (1..free.len()).rev() {
        s ^= s << 13;
        s ^= s >> 7;
        s ^= s << 17;
        free.swap(i, (s % (i as u64 + 1)) as usize);
    }
    let rest: Vec<usize> = (0..256).filter(|&i| !m.idx[i]).collect();
    for (i, v) in rest.into_iter().zip(free) {
        m.put(i, v);
    }
    let (cx, cz) = ((nx - 1) as f64 / 2.0, (nz - 1) as f64 / 2.0);
    let perlin = Perlin { p: m.p, o: [x0 as f64 + cx, 0.5, cz] };
    let mut worst = f32::MIN;
    for i in 0..=(nx - 1) * 8 {
        for j in 0..=(nz - 1) * 8 {
            worst = worst.max(perlin.get(i as f64 / 8.0 - cx, 0.0, j as f64 / 8.0 - cz));
        }
    }
    (perlin, worst)
}

/// One world of `world`: its printed line, scan time, whether it got past the filters, its
/// largest island's area and coarse estimate, and the largest estimate measured.
#[derive(Clone, Default)]
struct WorldRow {
    line: String,
    secs: f64,
    passed: bool,
    stage: u8,
    area: u64,
    est: u64,
    top_est: u64,
}

/// The largest island of each seed in the scan files `files` (comma-separated; a directory: its
/// .tsv files), of at least `min` blocks: seed -> (area, the file's line).
fn best_by_seed(files: &str, min: u64) -> std::collections::HashMap<i64, (u64, String)> {
    let mut best = std::collections::HashMap::<i64, (u64, String)>::new();
    for f in scan_files(files) {
        let text = std::fs::read_to_string(&f).unwrap_or_else(|e| panic!("{}: {e}", f.display()));
        let ranked = text.starts_with("rank\t");
        for l in text.lines() {
            if let Some((s, a, line)) = scan_line(l, ranked)
                && a >= min
                && best.get(&s).is_none_or(|b| b.0 < a)
            {
                best.insert(s, (a, line));
            }
        }
    }
    best
}

/// A scan file line's seed, largest-island area and the line in the scan files' format (seed
/// area cells chunks x0 x1 z0 z1 lowest x z); `ranked`: a line of a ranked top list (`top
/// --ranked 1`: rank, those columns to the lowest, "/tp x ~ z"), converted.
fn scan_line(l: &str, ranked: bool) -> Option<(i64, u64, String)> {
    let c: Vec<&str> = l.split('\t').collect();
    let (seed, area) = if ranked { (c.get(1)?, c.get(2)?) } else { (c.first()?, c.get(1)?) };
    let (s, a) = (seed.parse().ok()?, area.parse().ok()?);
    if !ranked {
        return Some((s, a, l.to_string()));
    }
    let tp: Vec<&str> = c.get(10)?.split(' ').collect();
    let (x, z) = (tp.get(1)?, tp.get(3)?);
    Some((s, a, format!("{}\t{x}\t{z}", c.get(1..10)?.join("\t"))))
}

/// The scan files named in `files` (comma-separated; a directory: its .tsv files, sorted).
fn scan_files(files: &str) -> Vec<std::path::PathBuf> {
    let mut out = Vec::new();
    for f in files.split(',').filter(|f| !f.is_empty()) {
        let p = std::path::PathBuf::from(f);
        if p.is_dir() {
            let mut d: Vec<_> = std::fs::read_dir(&p).unwrap_or_else(|e| panic!("{f}: {e}")).filter_map(|e| e.ok().map(|e| e.path())).filter(|e| e.extension().is_some_and(|x| x == "tsv")).collect();
            d.sort();
            out.extend(d);
        } else {
            out.push(p);
        }
    }
    out
}

/// The seeds (deduplicated, in file order) of the scan files `files` (comma-separated) with an
/// island of at least `min` blocks.
fn file_seeds(files: &str, min: u64) -> Vec<i64> {
    let (mut seeds, mut seen) = (Vec::new(), std::collections::HashSet::new());
    for f in scan_files(files) {
        let text = std::fs::read_to_string(&f).unwrap_or_else(|e| panic!("{}: {e}", f.display()));
        let ranked = text.starts_with("rank\t");
        for l in text.lines() {
            if let Some((s, a, _)) = scan_line(l, ranked)
                && a >= min
                && seen.insert(s)
            {
                seeds.push(s);
            }
        }
    }
    seeds
}

/// One world of `lcurve`: its seed, whether it is one of the random worlds, its scan's largest
/// island and basin pairs, each torus's levels (per area) and largest region's area (per level).
struct Row {
    seed: i64,
    random: bool,
    best: u64,
    pairs: u64,
    l1: Vec<f32>,
    l2: Vec<f32>,
    s1: Vec<u32>,
    s2: Vec<u32>,
}

/// The value at quantile q of `v`.
fn pct(v: &[f32], q: f64) -> f32 {
    let mut v = v.to_vec();
    v.sort_by(f32::total_cmp);
    v[((v.len() - 1) as f64 * q).round() as usize]
}

/// How well each area's levels separate the worlds with an island of `min_island` (the
/// positives) from random ones: per area, the positives' sum of the two tori's levels (phi) and
/// first torus's level (L1), and the share of random worlds a cutoff at the positives' largest
/// would drop (none of the positives lost), by phi, by L1 alone (known before the second torus
/// is computed) and by either. Per level, the same for the largest region's area below it
/// (S1, S2: the positives' smallest as the cutoff), alone and with phi at the area nearest 6m.
fn lcurve_report(rows: &[Row], areas: &[u32], levels: &[f32], min_island: u64, show: usize, joint: u32, also: &[(u32, f32)]) {
    let pos: Vec<&Row> = rows.iter().filter(|r| r.best >= min_island).collect();
    let rnd: Vec<&Row> = rows.iter().filter(|r| r.random).collect();
    let missed = rows.iter().filter(|r| !r.random && r.best < min_island).count();
    println!(
        "{} positives (a {:.1}m+ island by this scan; {} of the files' seeds are not found by it), {} random worlds ({} positives among them)",
        pos.len(),
        min_island as f64 / 1e6,
        missed,
        rnd.len(),
        rnd.iter().filter(|r| r.best >= min_island).count()
    );
    if pos.is_empty() || rnd.is_empty() {
        return;
    }
    let share = |f: &dyn Fn(&Row) -> bool| 100.0 * rnd.iter().filter(|r| f(r)).count() as f64 / rnd.len() as f64;
    for (k, &a) in areas.iter().enumerate() {
        let phi = |r: &Row| r.l1[k] + r.l2[k];
        let pphi: Vec<f32> = pos.iter().map(|r| phi(r)).collect();
        let pl1: Vec<f32> = pos.iter().map(|r| r.l1[k]).collect();
        let pl2: Vec<f32> = pos.iter().map(|r| r.l2[k]).collect();
        let rphi: Vec<f32> = rnd.iter().map(|r| phi(r)).collect();
        let (phi_max, phi_95, l1_max) = (pct(&pphi, 1.0), pct(&pphi, 0.95), pct(&pl1, 1.0));
        println!(
            "area {a:2} cells ({:4.1}m blocks): positives phi {:.3} p50 {:.3} p95 {:.3} max {:.3}, L1 max {:.3}, L2 max {:.3}; random phi p5 {:.3} p50 {:.3} p95 {:.3}; dropped: phi > max {:.1}%, L1 > max {:.1}%, either {:.1}%, phi > p95 {:.1}%",
            a as f64 * 0.262144,
            pct(&pphi, 0.0),
            pct(&pphi, 0.5),
            phi_95,
            phi_max,
            l1_max,
            pct(&pl2, 1.0),
            pct(&rphi, 0.05),
            pct(&rphi, 0.5),
            pct(&rphi, 0.95),
            share(&|r| phi(r) > phi_max),
            share(&|r| r.l1[k] > l1_max),
            share(&|r| r.l1[k] > l1_max || phi(r) > phi_max),
            share(&|r| phi(r) > phi_95)
        );
    }
    let min_pairs = pos.iter().map(|r| r.pairs).min().unwrap();
    println!("basin pairs: positives from {min_pairs}; random worlds below that: {:.1}%", share(&|r| r.pairs < min_pairs));
    // with the `joint` area's test at its positives' worst (as `Opts::phi_max`), and each `also`
    // (area, bound) test (`--also 36:-0.895`: the tests the scan runs besides), each other
    // area's: how many of the random worlds those let through it stops too
    let worst = |k: usize| pct(&pos.iter().map(|r| r.l1[k] + r.l2[k]).collect::<Vec<_>>(), 1.0);
    let k0 = areas.iter().position(|&a| a == joint).unwrap_or(0);
    let also_k: Vec<(usize, f32)> = also.iter().filter_map(|&(a, b)| areas.iter().position(|&x| x == a).map(|k| (k, b))).collect();
    let pass0: Vec<&&Row> = rnd.iter().filter(|r| r.l1[k0] + r.l2[k0] <= worst(k0) && also_k.iter().all(|&(k, b)| r.l1[k] + r.l2[k] <= b)).collect();
    let with: String = also.iter().map(|&(a, b)| format!(" and {a}'s <= {b:.3}")).collect();
    for (k, &a) in areas.iter().enumerate().filter(|&(k, _)| k != k0 && !also_k.iter().any(|&(j, _)| j == k)) {
        let m = worst(k);
        let both = pass0.iter().filter(|r| r.l1[k] + r.l2[k] <= m).count();
        println!("  area {} then {a}: {} random worlds pass area {}'s test (phi <= {:.3}{with}), {both} pass both (area {a}'s phi <= {m:.3}): {:.1}% stopped by the second", areas[k0], pass0.len(), areas[k0], worst(k0), 100.0 * (1.0 - both as f64 / pass0.len().max(1) as f64));
        // the second test's bound with a margin above the positives' worst
        let looser: Vec<String> = [0.01f32, 0.02, 0.03, 0.05]
            .iter()
            .map(|&d| format!("{:.3}: {:.1}%", m + d, 100.0 * (1.0 - pass0.iter().filter(|r| r.l1[k] + r.l2[k] <= m + d).count() as f64 / pass0.len().max(1) as f64)))
            .collect();
        println!("    stopped with the bound looser: {}", looser.join(", "));
    }
    // the area nearest 23 cells (6m blocks) for phi
    let k6 = (0..areas.len()).min_by_key(|&k| areas[k].abs_diff(23)).unwrap();
    let phi6 = |r: &Row| r.l1[k6] + r.l2[k6];
    let phi6_max = pct(&pos.iter().map(|r| phi6(r)).collect::<Vec<_>>(), 1.0);
    for (j, &t) in levels.iter().enumerate() {
        let (m1, m2) = (pos.iter().map(|r| r.s1[j]).min().unwrap(), pos.iter().map(|r| r.s2[j]).min().unwrap());
        let mut p1: Vec<u32> = pos.iter().map(|r| r.s1[j]).collect();
        p1.sort();
        println!(
            "level {t:.2}: positives' largest region S1 from {m1} (then {:?}), S2 from {m2}; dropped: S1 < {m1} {:.1}%, S1 < {m1} or S2 < {m2} {:.1}%, those or phi({}) > {phi6_max:.3} {:.1}%",
            &p1[1..p1.len().min(6)],
            share(&|r| r.s1[j] < m1),
            share(&|r| r.s1[j] < m1 || r.s2[j] < m2),
            areas[k6],
            share(&|r| r.s1[j] < m1 || r.s2[j] < m2 || phi6(r) > phi6_max)
        );
        let m = m1.min(m2);
        let cuts: Vec<String> = (0..=4u32.min(m))
            .map(|d| format!("{}: {:.1}% / {:.1}%", m - d, share(&|r| r.s1[j] < m - d), share(&|r| r.s1[j] < m - d || r.s2[j] < m - d)))
            .collect();
        println!("  one cutoff for both tori (S1 alone / either): {}", cuts.join(", "));
    }
    let mut top: Vec<&&Row> = pos.iter().collect();
    top.sort_by_key(|r| std::cmp::Reverse(r.best));
    // the largest positives (--show N), each area's level sum
    for r in top.iter().take(show) {
        let phis: Vec<String> = areas.iter().enumerate().map(|(k, a)| format!("phi({a}) {:.3}", r.l1[k] + r.l2[k])).collect();
        println!("  {:.3}m seed {}: S1 {:?} S2 {:?} {}", r.best as f64 / 1e6, r.seed, r.s1, r.s2, phis.join(" "));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// COMMISSION's place for seed 2842694665392 measures to its 9,370,288-block island, first.
    #[test]
    fn commission_islands_measure_the_9_37m_island() {
        let isl = commission_islands(&Opts::default(), 2842694665392, 23990252, -18251016, &mut Scratch::default());
        assert_eq!(isl.first().map(|i| (i.area(), i.at)), Some((9_370_288, [23987778, -18253178])));
    }

    /// The resumable run writes a chunk's islands, then its progress line, and skips done chunks.
    #[test]
    fn commission_scan_resumes() {
        let dir = std::env::temp_dir().join(format!("mushroom-commission-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let out = dir.join("c.tsv");
        let out = out.to_str().unwrap();
        let run = CommissionRun { base: 2842694665390, n: 5, threads: 4, out: out.to_string(), chunk: 2, stop_at: u64::MAX, swap: String::new(), gpu: false };
        commission_scan(&Opts::default(), &run);
        let text = std::fs::read_to_string(out).unwrap();
        assert!(text.starts_with("2842694665392\t9370288\t"), "{text}");
        let prog = std::fs::read_to_string(format!("{out}.progress")).unwrap();
        assert_eq!(prog, "r 2842694665390 2842694665392\nr 2842694665392 2842694665394\nr 2842694665394 2842694665395\n");
        // again: every chunk done, nothing written
        commission_scan(&Opts::default(), &run);
        assert_eq!(std::fs::read_to_string(out).unwrap(), text);
        // a partial last line (a run stopped mid-write) is cut before the run appends
        std::fs::write(out, format!("{text}2842694665392\t93")).unwrap();
        commission_scan(&Opts::default(), &run);
        assert_eq!(std::fs::read_to_string(out).unwrap(), text);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Places measured on several threads come back as one thread measures them, in order.
    #[test]
    fn measure_places_keeps_the_places_and_their_order() {
        let o = Opts::default();
        let found = [(2842694665392, 23990252, -18251016), (2842694665392, 23990300, -18251100), (2842694665391, 0, 0), (2842694665392, 23990252, -18251016)];
        let key = |v: &[Island]| v.iter().map(|i| (i.area(), i.at)).collect::<Vec<_>>();
        let mut sc = Scratch::default();
        let one: Vec<_> = found.iter().map(|&(s, x, z)| key(&commission_islands(&o, s, x, z, &mut sc))).collect();
        let many: Vec<_> = measure_places(&o, &found, 3).iter().map(|v| key(v)).collect();
        assert_eq!(many, one);
        assert_eq!(one[0].first().map(|i| i.0), Some(9_370_288));
    }

    /// Without --gpu the run is the CPU's: `commission::search`'s places, each measured as before
    /// (`commission_islands`, in order), its islands' lines exactly.
    #[test]
    fn commission_scan_without_gpu_is_the_cpu_search() {
        let dir = std::env::temp_dir().join(format!("mushroom-commission-cpu-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let out = dir.join("c.tsv");
        let out = out.to_str().unwrap();
        let (base, n) = (2842694665390, 5);
        let run = CommissionRun { base, n, threads: 4, out: out.to_string(), chunk: 5, stop_at: u64::MAX, swap: String::new(), gpu: false };
        commission_scan(&Opts::default(), &run);
        let mut sc = Scratch::default();
        let want: String = commission::search(base, n, 4).found.iter().flat_map(|&(s, x, z)| commission_islands(&Opts::default(), s, x, z, &mut sc).iter().map(|i| line(s, i)).collect::<Vec<_>>()).collect();
        assert!(!want.is_empty());
        assert_eq!(std::fs::read_to_string(out).unwrap(), want);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// A stage table's (stage, inputs, outputs), as `deploy` compares them.
    #[test]
    fn stage_lines_read_the_table() {
        let t = "filter_seeds         -    523.001 ms |  46.000 % |      20000000000 ->      3181137 |       38.24 Gips |  0.000 ops\n\
                 junk line\n\
                 total                -    999.081 ms |   0.000 % |                5 ->            1 |                  |   5.005  ips\n";
        assert_eq!(stage_lines(t), vec![("filter_seeds".to_string(), 20_000_000_000, 3_181_137), ("total".to_string(), 5, 1)]);
    }
}
