//! `seedfind`: command line for the seed searches.

use std::io::Write;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::Instant;

use seedfind::noise::NORMAL_INPUT_FACTOR;
use seedfind::sea::{self, SeaParams};
use seedfind::torus::NoiseTori;

/// surface-scan: the time spent on the clusters' lakes (shapes, potential), summed over threads.
static EVAL_NS: AtomicU64 = AtomicU64::new(0);

fn arg<T: std::str::FromStr>(args: &[String], name: &str, default: T) -> T {
    match args.iter().position(|a| a == name) {
        Some(i) => args[i + 1].parse().ok().unwrap_or_else(|| panic!("bad value for {name}")),
        None => default,
    }
}

/// The body a result line reports: the largest, or in lake mode the largest entirely above the
/// sea (min y >= -53: a lake that touches the bottom sea is the sea).
fn pick_body(bs: &[seedfind::verify::LavaBody], lake: bool) -> seedfind::verify::LavaBody {
    if lake {
        bs.iter().filter(|b| b.min[1] >= -53).max_by_key(|b| b.sources).cloned().unwrap_or_default()
    } else {
        bs.first().cloned().unwrap_or_default()
    }
}

/// Stage C for one copy: the official server generates the area around (cx, cz) (+-640 for a
/// lake, +-448 for a sea), its saved lava is flood-filled and the reported body counted. The
/// world folder is kept only when the body is >= `keep_min`. One result line: seed cx cz fill
/// sources flowing columns edge /tp second seconds.
#[allow(clippy::too_many_arguments)]
fn official_line(seed: i64, cx: i32, cz: i32, fill: u64, lake: bool, procs: u32, real_dir: &str, keep_min: u64) -> String {
    let keep = std::path::PathBuf::from(format!("{real_dir}/{seed}_{cx}_{cz}"));
    let t = Instant::now();
    let h = if lake { 640 } else { 448 };
    let res = seedfind::verify::generate_area("26.3", seed, cx, cz, h, &keep, procs)
        .and_then(|dim| seedfind::verify::lava_bodies(&dim, cx - h, cx + h, seedfind::verify::MIN_Y, 0, cz - h, cz + h));
    match res {
        Ok(bs) => {
            let top = pick_body(&bs, lake);
            if top.sources < keep_min {
                let _ = std::fs::remove_dir_all(&keep);
            }
            format!(
                "{seed}\t{cx}\t{cz}\t{fill}\t{}\t{}\t{}\t{}\t/tp {} {} {}\t{}\t{:.0}\n",
                top.sources,
                top.flowing,
                top.columns,
                top.touches_edge,
                top.at[0],
                top.at[1] + 1,
                top.at[2],
                bs.get(1).map_or(0, |b| b.sources),
                t.elapsed().as_secs_f64()
            )
        }
        Err(e) => {
            let _ = std::fs::remove_dir_all(&keep);
            format!("{seed}\t{cx}\t{cz}\t{fill}\terror\t{e:#}\n")
        }
    }
}

/// The candidates of `--in` (sea-scan lines: seed, x, z, estimate) at or above `min`, not yet in
/// `out` (keyed by seed, x, z), best first; with `--copies`, every copy of each (a cavern repeats
/// every 331 period blocks: the cheese and layer sums realize the same alignment to 0.02 blocks
/// there, with their own noodles, pillars and aquifers).
fn candidate_list(args: &[String], min: f64, out: &str) -> Vec<(i64, i32, i32, f64)> {
    let ins: String = arg(args, "--in", String::new());
    let done: std::collections::HashSet<(i64, i32, i32)> = std::fs::read_to_string(out)
        .unwrap_or_default()
        .lines()
        .filter_map(|l| {
            let mut it = l.split('\t');
            Some((it.next()?.parse().ok()?, it.next()?.parse().ok()?, it.next()?.parse().ok()?))
        })
        .collect();
    let mut found: Vec<(i64, i32, i32, f64)> = Vec::new();
    for f in ins.split(',').filter(|s| !s.is_empty()) {
        for l in std::fs::read_to_string(f).unwrap_or_default().lines() {
            let c: Vec<&str> = l.split('\t').collect();
            if c.len() < 4 {
                continue;
            }
            let (Ok(s), Ok(x), Ok(z), Ok(v)) = (c[0].parse::<i64>(), c[1].parse::<i32>(), c[2].parse::<i32>(), c[3].parse::<f64>()) else {
                continue;
            };
            if v >= min {
                found.push((s, x, z, v));
            }
        }
    }
    let mut keys: Vec<(i64, i32, i32, f64)> = Vec::new();
    for &(s, x, z, v) in &found {
        if args.iter().any(|a| a == "--copies") {
            const COPY: i64 = 331 * 65536;
            let lim = 29_999_000i64;
            for mx in -2i64..=2 {
                for mz in -2i64..=2 {
                    let (cx, cz) = (x as i64 + mx * COPY, z as i64 + mz * COPY);
                    if cx.abs() < lim && cz.abs() < lim {
                        keys.push((s, cx as i32, cz as i32, v));
                    }
                }
            }
        } else {
            keys.push((s, x, z, v));
        }
    }
    let mut seen = std::collections::HashSet::new();
    let mut todo: Vec<(i64, i32, i32, f64)> = keys.into_iter().filter(|t| !done.contains(&(t.0, t.1, t.2)) && seen.insert((t.0, t.1, t.2))).collect();
    todo.sort_by(|a, b| b.3.partial_cmp(&a.3).unwrap());
    todo
}

/// The largest bodies, one line each (and their sources per y with `profile`).
fn print_bodies(bodies: &[seedfind::verify::LavaBody], profile: bool) {
    for b in bodies.iter().take(6) {
        println!(
            "  {:>8} lava sources ({:>6} flowing) over {:>7} columns, x {}..{} y {}..{} z {}..{}{}  /tp {} {} {}",
            b.sources,
            b.flowing,
            b.columns,
            b.min[0],
            b.max[0],
            b.min[1],
            b.max[1],
            b.min[2],
            b.max[2],
            if b.touches_edge { " (TOUCHES THE BOX EDGE)" } else { "" },
            b.at[0],
            b.at[1] + 1,
            b.at[2]
        );
        if profile {
            let rows: Vec<String> = b
                .per_y
                .iter()
                .enumerate()
                .filter(|(_, n)| **n > 0)
                .map(|(i, n)| format!("y{}:{n}", seedfind::verify::MIN_Y + i as i32))
                .collect();
            println!("      sources per y: {}", rows.join(" "));
        }
    }
}

fn usage() -> ! {
    eprintln!(
        "seedfind <command>\n\
         \x20 sea-world --seed S [--top N]           stage A on one world (candidates + timing)\n\
         \x20 sea-near --seed S --x X --z Z          proxy window at a world position\n\
         \x20 sea-scan --from A --to B [--threads T] --out FILE   stage A over seeds A..B"
    );
    std::process::exit(2)
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.len() < 2 {
        usage();
    }
    let mut p = SeaParams::vanilla_guess();
    p.pair_step = arg(&args, "--pair-step", p.pair_step);
    p.pair_cell = arg(&args, "--pair-cell", p.pair_cell);
    p.pair_octaves = arg(&args, "--pair-octaves", p.pair_octaves);
    p.win_octaves = arg(&args, "--win-octaves", p.win_octaves);
    p.blobs = arg(&args, "--blobs", p.blobs);
    p.pairs = arg(&args, "--pairs", p.pairs);
    p.alts = arg(&args, "--alts", p.alts);
    p.half = arg(&args, "--half", p.half);
    if let Some(i) = args.iter().position(|a| a == "--scales") {
        p.scales = args[i + 1].split(',').map(|s| s.parse().expect("--scales")).collect();
    }
    p.prune = arg(&args, "--prune", p.prune);
    p.coarse_half = arg(&args, "--coarse-half", p.coarse_half);
    p.exact_top = arg(&args, "--exact-top", p.exact_top);
    let v1 = args.iter().any(|a| a == "--v1");
    let v2 = args.iter().any(|a| a == "--v2");
    let v3 = args.iter().any(|a| a == "--v3");
    let v4 = args.iter().any(|a| a == "--v4");
    p.coarse_step = arg(&args, "--coarse-step", p.coarse_step);
    p.center_margin = arg(&args, "--center-margin", p.center_margin);
    p.blob_down = args.iter().any(|a| a == "--blob-down");
    p.blob_octaves = arg(&args, "--blob-octaves", p.blob_octaves);
    p.blob_over = arg(&args, "--blob-over", p.blob_over);
    p.y = arg(&args, "--y", p.y);
    p.thr = arg(&args, "--thr", p.thr);
    p.refine_step = arg(&args, "--refine-step", p.refine_step);
    p.lake_mask_octaves = arg(&args, "--lake-mask-octaves", p.lake_mask_octaves);
    p.coarse_only = args.iter().any(|a| a == "--coarse-only");
    p.layer_rank = args.iter().any(|a| a == "--layer-rank");
    // lake mode: caverns at y -30 (no bottom slide: threshold 0) scored by their aquifer-lava
    // area; stages B and C then measure the largest body entirely above the sea (min y >= -53)
    let lake = args.iter().any(|a| a == "--lake");
    // lake mode: how many of the world's best caverns get the aquifer score
    let lake_caverns: usize = arg(&args, "--lake-caverns", 12);
    // lake mode: the level-aware score at every copy of each cavern (aqlake::scan_world_lake2)
    let lake_copies = args.iter().any(|a| a == "--lake-copies");
    if lake {
        p.y = arg(&args, "--y", -30);
        p.thr = arg(&args, "--thr", 0.0);
    }
    let p = p;
    let scan = |seed: u64| {
        if lake {
            if lake_copies {
                seedfind::aqlake::scan_world_lake2(seed, &p, 32, lake_caverns)
            } else {
                seedfind::aqlake::scan_world_lake(seed, &p, 32, lake_caverns)
            }
        } else if v1 {
            sea::scan_world(seed, &p)
        } else if v4 {
            sea::scan_world_v4(seed, &p)
        } else if v3 {
            sea::scan_world_v3(seed, &p)
        } else if v2 {
            sea::scan_world_v2(seed, &p)
        } else {
            // the default (v5; `--v5` is accepted and changes nothing)
            sea::scan_world_v5(seed, &p)
        }
    };
    match args[1].as_str() {
        "sea-world" => {
            let seed: i64 = arg(&args, "--seed", 0);
            let top: usize = arg(&args, "--top", 10);
            let t0 = Instant::now();
            let c = scan(seed as u64);
            println!("seed {seed}: {} candidates in {:.3} s", c.len(), t0.elapsed().as_secs_f64());
            for k in c.iter().take(top) {
                println!(
                    "  x {:>9} z {:>9}  est volume {:>9.0}  area {:>8.0}{}",
                    k.x,
                    k.z,
                    k.volume,
                    k.area,
                    if k.touches_edge { "  (touches window edge)" } else { "" }
                );
            }
        }
        "sea-near" => {
            let seed: i64 = arg(&args, "--seed", 0);
            let x: f64 = arg(&args, "--x", 0.0);
            let z: f64 = arg(&args, "--z", 0.0);
            let cheese = sea::make_noise(seed as u64, &p.cheese);
            let layer = sea::make_noise(seed as u64, &p.layer);
            let exact_c = cheese.get_value(x, p.y as f64 * p.cheese.y_scale, z);
            println!("cheese at ({x},{},{z}): {exact_c:.4}", p.y);
            match sea::evaluate_window(seed as u64, &cheese, &layer, x as i64, z as i64, &p) {
                Some(k) => println!(
                    "largest component in window: est volume {:.0} area {:.0} near x {} z {}{}",
                    k.volume,
                    k.area,
                    k.x,
                    k.z,
                    if k.touches_edge { " (touches edge)" } else { "" }
                ),
                None => println!("nothing open in the window"),
            }
        }
        "sea-scan" => {
            // Seeds [base + b*batch, base + (b+1)*batch) for batches b = machine, machine +
            // machines, ... < batches. Worlds whose best estimate >= --min are appended to
            // --out; finished batches go to --progress (re-running skips them).
            let base: i64 = arg(&args, "--base", 0);
            let batch: i64 = arg(&args, "--batch", 100_000);
            let batches: i64 = arg(&args, "--batches", 1_000_000);
            let machine: i64 = arg(&args, "--machine", 0);
            let machines: i64 = arg(&args, "--machines", 1);
            let min: f64 = arg(&args, "--min", 300_000.0);
            let threads: usize = arg(&args, "--threads", std::thread::available_parallelism().map(|n| n.get()).unwrap_or(1));
            let out: String = arg(&args, "--out", "sea.tsv".to_string());
            let progress: String = arg(&args, "--progress", format!("{out}.progress"));
            let done: std::collections::HashSet<i64> = std::fs::read_to_string(&progress)
                .unwrap_or_default()
                .lines()
                .filter_map(|l| l.split('\t').next()?.parse().ok())
                .collect();
            let f = Mutex::new(std::fs::OpenOptions::new().create(true).append(true).open(&out).unwrap());
            let pf = Mutex::new(std::fs::OpenOptions::new().create(true).append(true).open(&progress).unwrap());
            // stage B inline: worlds whose estimate is >= --exact-min get the exact noise fill of
            // each copy, one line per copy in --exact-out, on a worker beside the scan
            let exact_min: f64 = arg(&args, "--exact-min", 420_000.0);
            let exact_out: String = arg(&args, "--exact-out", format!("{out}.exact"));
            let exact_threads: usize = arg(&args, "--exact-threads", 8);
            // stage C inline: a copy whose exact fill is >= --real-min goes through the official
            // server on this box (needs MCTAS_HOME set up; MCTAS_VANILLA_DIR on disk for a small
            // /dev/shm), one line per copy in --real-out
            let real_min: u64 = arg(&args, "--real-min", 445_000);
            let real_out: String = arg(&args, "--real-out", format!("{out}.real"));
            let real_dir: String = arg(&args, "--real-dir", "/tmp/sf/verify-local".to_string());
            let real_procs: u32 = arg(&args, "--real-processors", 24);
            let keep_min: u64 = arg(&args, "--keep-min", 700_000);
            let mut ef = std::fs::OpenOptions::new().create(true).append(true).open(&exact_out).unwrap();
            let mut rf = std::fs::OpenOptions::new().create(true).append(true).open(&real_out).unwrap();
            let (tx, rx) = std::sync::mpsc::channel::<(i64, i64, i64, f64)>();
            let exact_tx = Mutex::new(tx);
            let exact_worker = std::thread::spawn(move || {
                for (seed, x, z, est) in rx {
                    const COPY: i64 = 331 * 65536;
                    let mut for_real: Vec<(i32, i32, u64)> = Vec::new();
                    for mx in -2i64..=2 {
                        for mz in -2i64..=2 {
                            let (cx, cz) = (x + mx * COPY, z + mz * COPY);
                            if cx.abs() >= 29_999_000 || cz.abs() >= 29_999_000 {
                                continue;
                            }
                            let (cx, cz) = (cx as i32, cz as i32);
                            let h = 448;
                            let (ylo, yhi) = if lake { (-56, -8) } else { (seedfind::verify::MIN_Y, 0) };
                            let l = match seedfind::verify::exact_bodies(seed, cx - h, cx + h, ylo, yhi, cz - h, cz + h, exact_threads) {
                                Ok(bs) => {
                                    let top = pick_body(&bs, lake);
                                    if top.sources >= real_min {
                                        for_real.push((cx, cz, top.sources));
                                    }
                                    format!(
                                        "{seed}\t{cx}\t{cz}\t{est:.0}\t{}\t{}\t{}\t/tp {} {} {}\t{}\n",
                                        top.sources,
                                        top.columns,
                                        top.touches_edge,
                                        top.at[0],
                                        top.at[1] + 1,
                                        top.at[2],
                                        bs.get(1).map_or(0, |b| b.sources)
                                    )
                                }
                                Err(e) => format!("{seed}\t{cx}\t{cz}\t{est:.0}\terror\t{e:#}\n"),
                            };
                            ef.write_all(l.as_bytes()).unwrap();
                        }
                    }
                    for (cx, cz, fill) in for_real {
                        let l = official_line(seed, cx, cz, fill, lake, real_procs, &real_dir, keep_min);
                        rf.write_all(l.as_bytes()).unwrap();
                    }
                }
            });
            let t0 = Instant::now();
            let best = Mutex::new(0f64);
            let worlds = AtomicU64::new(0);
            for b in (machine..batches).step_by(machines as usize) {
                if done.contains(&b) {
                    continue;
                }
                let from = base + b * batch;
                let next = AtomicU64::new(0);
                let tb = Instant::now();
                let batch_best = Mutex::new((0f64, 0i64));
                std::thread::scope(|s| {
                    for _ in 0..threads {
                        s.spawn(|| loop {
                            let i = next.fetch_add(1, Ordering::Relaxed);
                            if i >= batch as u64 {
                                break;
                            }
                            let seed = from + i as i64;
                            let c = scan(seed as u64);
                            worlds.fetch_add(1, Ordering::Relaxed);
                            let Some(k) = c.first() else { continue };
                            {
                                let mut bb = batch_best.lock().unwrap();
                                if k.volume > bb.0 {
                                    *bb = (k.volume, seed);
                                }
                            }
                            if k.volume < min {
                                continue;
                            }
                            // seed, then every distinct candidate >= min/2: x z volume area edge
                            let mut line = format!("{seed}");
                            for k2 in c.iter().filter(|k2| k2.volume >= min * 0.5).take(8) {
                                line.push_str(&format!(
                                    "\t{}\t{}\t{:.0}\t{:.0}\t{}",
                                    k2.x, k2.z, k2.volume, k2.area, k2.touches_edge as u8
                                ));
                            }
                            line.push('\n');
                            f.lock().unwrap().write_all(line.as_bytes()).unwrap();
                            if k.volume >= exact_min {
                                // stage B runs beside the scan (a batch must not wait on it)
                                let _ = exact_tx.lock().unwrap().send((seed, k.x, k.z, k.volume));
                            }
                            let mut b = best.lock().unwrap();
                            if k.volume > *b {
                                *b = k.volume;
                                eprintln!(
                                    "[{:.0}s] new best: seed {seed} x {} z {} est {:.0}",
                                    t0.elapsed().as_secs_f64(),
                                    k.x,
                                    k.z,
                                    k.volume
                                );
                            }
                        });
                    }
                });
                let (bv, bs) = *batch_best.lock().unwrap();
                writeln!(
                    pf.lock().unwrap(),
                    "{b}\t{from}\t{}\t{:.1}\t{bs}\t{bv:.0}",
                    from + batch,
                    tb.elapsed().as_secs_f64()
                )
                .unwrap();
                eprintln!(
                    "[{:.0}s] batch {b} done ({} worlds total, {:.0} worlds/s), batch best seed {bs} est {bv:.0}",
                    t0.elapsed().as_secs_f64(),
                    worlds.load(Ordering::Relaxed),
                    worlds.load(Ordering::Relaxed) as f64 / t0.elapsed().as_secs_f64()
                );
            }
            // let the stage-B worker finish its queue
            drop(exact_tx);
            exact_worker.join().unwrap();
            // the run's summary on stdout (a finished run's output is its report): the best
            // official-server counts and the best exact fills so far
            for (what, file, col) in [("official server", &real_out, 4usize), ("exact fill", &exact_out, 4usize)] {
                let mut rows: Vec<(u64, String)> = std::fs::read_to_string(file)
                    .unwrap_or_default()
                    .lines()
                    .filter_map(|l| Some((l.split('\t').nth(col)?.parse().ok()?, l.to_string())))
                    .collect();
                rows.sort_by(|a, b| b.0.cmp(&a.0));
                println!("best {what} counts ({file}):");
                for (_, l) in rows.iter().take(8) {
                    println!("  {l}");
                }
            }
        }
        "sea-debug" => {
            let seed: i64 = arg(&args, "--seed", 0);
            let x: f64 = arg(&args, "--x", 0.0);
            let z: f64 = arg(&args, "--z", 0.0);
            let cheese = sea::make_noise(seed as u64, &p.cheese);
            let c = NoiseTori::new(&cheese, 1.0, p.cheese.y_scale, p.y, 16, 99);
            let k = NORMAL_INPUT_FACTOR;
            for (name, t, px, pz) in [("first", &c.first, x, z), ("second", &c.second, k * x, k * z)] {
                let per = t.period as f64;
                let (ux, uz) = (px.rem_euclid(per), pz.rem_euclid(per));
                let v = t.at(px, pz);
                for w in [4usize, 8, 16, 32] {
                    let sm = seedfind::sea::smoothed(t, w);
                    let (ix, iz) = ((ux / p.pair_step as f64) as usize, (uz / p.pair_step as f64) as usize);
                    let here = sm[iz * t.n + ix];
                    let below = sm.iter().filter(|&&s| s < here).count();
                    let min = sm.iter().cloned().fold(f32::MAX, f32::min);
                    println!(
                        "{name}: input ({ux:.0},{uz:.0}) raw {v:.3}  w{w:>2}: smoothed {here:.3} (min {min:.3}), {below} of {} samples lower",
                        sm.len()
                    );
                }
            }
        }
        "sea-quality" => {
            // per-world best estimate for seeds [from, to), sorted by seed, to compare configs
            let from: i64 = arg(&args, "--from", 0);
            let to: i64 = arg(&args, "--to", 1000);
            let threads: usize = arg(&args, "--threads", 32);
            let out: String = arg(&args, "--out", "quality.tsv".to_string());
            let next = AtomicU64::new(0);
            let res = Mutex::new(Vec::new());
            let t0 = Instant::now();
            std::thread::scope(|s| {
                for _ in 0..threads {
                    s.spawn(|| loop {
                        let i = next.fetch_add(1, Ordering::Relaxed);
                        if i >= (to - from) as u64 {
                            break;
                        }
                        let seed = from + i as i64;
                        let c = scan(seed as u64);
                        let (v, x, z) = c.first().map_or((0.0, 0, 0), |k| (k.volume, k.x, k.z));
                        res.lock().unwrap().push((seed, v, x, z));
                    });
                }
            });
            let dt = t0.elapsed().as_secs_f64();
            let ph: Vec<f64> = sea::PHASE_NS.iter().map(|a| a.load(Ordering::Relaxed) as f64 / 1e6 / (to - from) as f64).collect();
            if ph.iter().any(|&v| v > 0.0) {
                eprintln!("phases per world (ms, v5): blobs {:.1} (planes {:.1}, smoothing {:.1}), patches {:.1}, pairs {:.1}, lake score {:.1}", ph[0], ph[4], ph[5], ph[1], ph[2], ph[3]);
            }
            let mut r = res.into_inner().unwrap();
            r.sort_by_key(|e| e.0);
            let mut f = std::fs::File::create(&out).unwrap();
            for (s, v, x, z) in &r {
                writeln!(f, "{s}\t{v:.0}\t{x}\t{z}").unwrap();
            }
            // --cand-out F --cand-top N: the N best worlds as candidate lines (seed x z estimate),
            // the input of exact-list / verify-list
            let cand_out: String = arg(&args, "--cand-out", String::new());
            if !cand_out.is_empty() {
                let n: usize = arg(&args, "--cand-top", 40);
                let mut by_v: Vec<&(i64, f64, i64, i64)> = r.iter().collect();
                by_v.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap());
                let mut cf = std::fs::File::create(&cand_out).unwrap();
                for (s, v, x, z) in by_v.into_iter().take(n) {
                    writeln!(cf, "{s}\t{x}\t{z}\t{v:.0}").unwrap();
                }
            }
            eprintln!("{} worlds in {dt:.1} s on {threads} threads ({:.2} ms/world/thread)", r.len(), dt * 1e3 * threads as f64 / r.len() as f64);
        }
        "sea-compare" => {
            // sea-compare GOLD TEST: how much of the gold config's per-world best the test keeps
            let read = |p: &str| -> std::collections::HashMap<i64, f64> {
                std::fs::read_to_string(p)
                    .unwrap()
                    .lines()
                    .filter_map(|l| {
                        let mut it = l.split('\t');
                        Some((it.next()?.parse().ok()?, it.next()?.parse().ok()?))
                    })
                    .collect()
            };
            let gold = read(&args[2]);
            let test = read(&args[3]);
            let mut pairs: Vec<(f64, f64)> = gold.iter().filter_map(|(s, g)| Some((*g, *test.get(s)?))).collect();
            pairs.sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap());
            let n = pairs.len();
            for frac in [1.0, 0.1, 0.01] {
                let m = ((n as f64 * frac).ceil() as usize).max(1);
                let top = &pairs[..m];
                let kept = top.iter().filter(|(g, t)| *t >= 0.98 * g).count();
                let ratio: f64 = top.iter().map(|(g, t)| if *g > 0.0 { t / g } else { 1.0 }).sum::<f64>() / m as f64;
                let better = top.iter().filter(|(g, t)| *t > 1.02 * g).count();
                println!(
                    "top {:>5} worlds by gold: test >= 98% of gold in {kept} ({:.1}%), mean ratio {ratio:.3}, test better in {better}",
                    m,
                    100.0 * kept as f64 / m as f64
                );
            }
        }
        "sea-score" => {
            // cheap cascade score per world: seed then one column per --score-scales entry
            let from: i64 = arg(&args, "--from", 0);
            let to: i64 = arg(&args, "--to", 1000);
            let threads: usize = arg(&args, "--threads", 32);
            let cell: i64 = arg(&args, "--cell", 128);
            let scales: Vec<usize> = arg(&args, "--score-scales", "3,5".to_string())
                .split(',')
                .map(|s| s.parse().expect("--score-scales"))
                .collect();
            let out: String = arg(&args, "--out", "score.tsv".to_string());
            let next = AtomicU64::new(0);
            let res = Mutex::new(Vec::new());
            let t0 = Instant::now();
            std::thread::scope(|s| {
                for _ in 0..threads {
                    s.spawn(|| loop {
                        let i = next.fetch_add(1, Ordering::Relaxed);
                        if i >= (to - from) as u64 {
                            break;
                        }
                        let seed = from + i as i64;
                        let sc = sea::world_score(seed as u64, &p, cell, &scales);
                        res.lock().unwrap().push((seed, sc));
                    });
                }
            });
            let dt = t0.elapsed().as_secs_f64();
            let mut r = res.into_inner().unwrap();
            r.sort_by_key(|e| e.0);
            let mut f = std::fs::File::create(&out).unwrap();
            for (s, sc) in &r {
                let cols: Vec<String> = sc.iter().map(|v| format!("{v:.5}")).collect();
                writeln!(f, "{s}\t{}", cols.join("\t")).unwrap();
            }
            eprintln!("{} worlds in {dt:.1} s on {threads} threads ({:.2} ms/world/thread)", r.len(), dt * 1e3 * threads as f64 / r.len() as f64);
        }
        "sea-recall" => {
            // sea-recall GOLD SCORES: where the gold config's best worlds rank by each score column
            let gold: Vec<(i64, f64)> = std::fs::read_to_string(&args[2])
                .unwrap()
                .lines()
                .filter_map(|l| {
                    let mut it = l.split('\t');
                    Some((it.next()?.parse().ok()?, it.next()?.parse().ok()?))
                })
                .collect();
            let scores: std::collections::HashMap<i64, Vec<f64>> = std::fs::read_to_string(&args[3])
                .unwrap()
                .lines()
                .filter_map(|l| {
                    let mut it = l.split('\t');
                    let s: i64 = it.next()?.parse().ok()?;
                    Some((s, it.filter_map(|v| v.parse().ok()).collect()))
                })
                .collect();
            let ncol = scores.values().next().map_or(0, |v| v.len());
            let mut g = gold.clone();
            g.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap());
            for col in 0..ncol {
                let mut ranked: Vec<(f64, i64)> = scores.iter().map(|(s, v)| (v[col], *s)).collect();
                ranked.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap());
                let rank: std::collections::HashMap<i64, usize> = ranked.iter().enumerate().map(|(i, (_, s))| (*s, i)).collect();
                let n = ranked.len() as f64;
                for top in [5usize, 15, 50] {
                    let pct: Vec<f64> = g.iter().take(top).filter_map(|(s, _)| rank.get(s)).map(|&r| 100.0 * r as f64 / n).collect();
                    let worst = pct.iter().cloned().fold(0.0, f64::max);
                    let within = |c: f64| pct.iter().filter(|&&p| p < c).count();
                    println!(
                        "score col {col}: gold top {top}: within best 2% {}, 5% {}, 10% {}, 20% {}; worst percentile {worst:.1}",
                        within(2.0),
                        within(5.0),
                        within(10.0),
                        within(20.0)
                    );
                }
            }
        }
        "verify" => {
            // the official server generates the area; the saved chunks' lava is flood-filled
            let seed: i64 = arg(&args, "--seed", 0);
            let x: i32 = arg(&args, "--x", 0);
            let z: i32 = arg(&args, "--z", 0);
            let half: i32 = arg(&args, "--half", 400);
            let y_max: i32 = arg(&args, "--y-max", 0);
            let version: String = arg(&args, "--version", "26.3".to_string());
            let keep: String = arg(&args, "--keep", format!("/tmp/seedfind-verify/{seed}_{x}_{z}"));
            let keep = std::path::PathBuf::from(keep);
            let t0 = Instant::now();
            let dim = if args.iter().any(|a| a == "--reuse") && keep.exists() {
                let modern = keep.join("dimensions").join("minecraft").join("overworld");
                if modern.exists() { modern } else { keep.clone() }
            } else {
                seedfind::verify::generate_area(&version, seed, x, z, half, &keep, arg(&args, "--processors", 16)).unwrap_or_else(|e| panic!("generate: {e:#}"))
            };
            eprintln!("generated in {:.0} s; world {}", t0.elapsed().as_secs_f64(), keep.display());
            let bodies = seedfind::verify::lava_bodies(&dim, x - half, x + half, seedfind::verify::MIN_Y, y_max, z - half, z + half)
                .unwrap_or_else(|e| panic!("read: {e:#}"));
            println!("seed {seed} around x {x} z {z} (+-{half}, y -64..{y_max}), official {version} server:");
            print_bodies(&bodies, args.iter().any(|a| a == "--profile"));
        }
        "exact" => {
            // exact --seed S --x X --z Z [--half 448 --y-max 0 --threads N --profile]: the exact
            // port of the game's noise fill (worldgen26; no carvers, no features) flood-filled
            let seed: i64 = arg(&args, "--seed", 0);
            let x: i32 = arg(&args, "--x", 0);
            let z: i32 = arg(&args, "--z", 0);
            let half: i32 = arg(&args, "--half", 448);
            let y_max: i32 = arg(&args, "--y-max", 0);
            let threads: usize = arg(&args, "--threads", std::thread::available_parallelism().map(|n| n.get()).unwrap_or(1));
            let t0 = Instant::now();
            let bodies = seedfind::verify::exact_bodies(seed, x - half, x + half, seedfind::verify::MIN_Y, y_max, z - half, z + half, threads)
                .unwrap_or_else(|e| panic!("exact: {e:#}"));
            println!("seed {seed} around x {x} z {z} (+-{half}, y -64..{y_max}), exact noise fill ({:.2} s):", t0.elapsed().as_secs_f64());
            print_bodies(&bodies, args.iter().any(|a| a == "--profile"));
        }
        "lake-score" => {
            // lake-score --seed S --x X --z Z [--exact]: each copy's aquifer-lava score at y -30
            // over the cavern's open points (and, with --exact, its largest lake in the exact fill)
            let seed: i64 = arg(&args, "--seed", 0);
            let x: i64 = arg(&args, "--x", 0);
            let z: i64 = arg(&args, "--z", 0);
            let half: i64 = arg(&args, "--half", 448);
            let step: i64 = arg(&args, "--step", 16);
            let yl: i32 = arg(&args, "--lake-y", -30);
            let mask = seedfind::aqlake::open_mask(seed as u64, &p, x, z, half, step, yl);
            let aq = seedfind::aqlake::AqNoises::new(seed as u64);
            println!("seed {seed} cavern at x {x} z {z}: {} open points at y {yl} (step {step})", mask.len());
            const COPY: i64 = 331 * 65536;
            for mx in -2i64..=2 {
                for mz in -2i64..=2 {
                    let (cx, cz) = (x + mx * COPY, z + mz * COPY);
                    if cx.abs() >= 29_999_000 || cz.abs() >= 29_999_000 {
                        continue;
                    }
                    let s = seedfind::aqlake::lake_score(&aq, &mask, cx, cz, yl as i64);
                    let mut line = format!("  copy x {cx} z {cz}: score {s}");
                    if args.iter().any(|a| a == "--exact") {
                        let (h, x0, z0) = (half as i32, cx as i32, cz as i32);
                        let bs = seedfind::verify::exact_bodies(seed, x0 - h, x0 + h, seedfind::verify::MIN_Y, 0, z0 - h, z0 + h, 96).unwrap();
                        let lake = bs.iter().filter(|b| b.min[1] >= -53).map(|b| b.sources).max().unwrap_or(0);
                        line.push_str(&format!(", exact sea {} lake {lake}", bs.first().map_or(0, |b| b.sources)));
                    }
                    println!("{line}");
                }
            }
        }
        "lake-score-list" => {
            // lake-score-list --in exact.tsv [--ys -40,-30,-20]: for every exact-fill line (seed x z
            // est lake ...), the aquifer-lava score summed over the slices; prints the rank
            // correlation of each slice set's score with the exact lake
            let ins: String = arg(&args, "--in", String::new());
            let ys: Vec<i32> = arg(&args, "--ys", "-30".to_string()).split(',').map(|s| s.parse().expect("--ys")).collect();
            let step: i64 = arg(&args, "--step", 32);
            let mut rows: Vec<(f64, f64, f64)> = Vec::new();
            let mut seeds: Vec<i64> = Vec::new();
            for l in std::fs::read_to_string(&ins).unwrap_or_default().lines() {
                let c: Vec<&str> = l.split('\t').collect();
                if c.len() < 5 {
                    continue;
                }
                let (Ok(s), Ok(x), Ok(z), Ok(lake)) = (c[0].parse::<i64>(), c[1].parse::<i64>(), c[2].parse::<i64>(), c[4].parse::<f64>()) else {
                    continue;
                };
                let aq = seedfind::aqlake::AqNoises::new(s as u64);
                let one = {
                    let m = seedfind::aqlake::open_mask(s as u64, &p, x, z, 448, step, -30);
                    seedfind::aqlake::lake_score(&aq, &m, x, z, -30) as f64
                };
                let level = args.iter().any(|a| a == "--level");
                let multi: f64 = ys
                    .iter()
                    .map(|&y| {
                        let m = seedfind::aqlake::open_mask(s as u64, &p, x, z, 448, step, y);
                        if level {
                            seedfind::aqlake::lake_score_level(&aq, &m, x, z, y as i64) as f64
                        } else {
                            seedfind::aqlake::lake_score(&aq, &m, x, z, y as i64) as f64
                        }
                    })
                    .sum();
                rows.push((one, multi, lake));
                seeds.push(s);
            }
            // per seed: the exact lake of the copy the score ranks first, against the best copy
            // and the mean copy (how well the score picks a world's best copy)
            {
                let mut by: std::collections::BTreeMap<i64, Vec<(f64, f64)>> = std::collections::BTreeMap::new();
                for (s, r) in seeds.iter().zip(&rows) {
                    by.entry(*s).or_default().push((r.1, r.2));
                }
                let (mut picked, mut best, mut mean, mut n) = (0f64, 0f64, 0f64, 0f64);
                for v in by.values().filter(|v| v.len() >= 2) {
                    let top = v.iter().cloned().fold((f64::MIN, 0.0), |a, b| if b.0 > a.0 { b } else { a });
                    picked += top.1;
                    best += v.iter().map(|x| x.1).fold(0.0, f64::max);
                    mean += v.iter().map(|x| x.1).sum::<f64>() / v.len() as f64;
                    n += 1.0;
                }
                if n > 0.0 {
                    println!(
                        "{n} seeds with copies: the score's top copy {:.0}, the best copy {:.0}, the mean copy {:.0} (mean lake)",
                        picked / n,
                        best / n,
                        mean / n
                    );
                }
            }
            let rank = |v: Vec<f64>| -> Vec<f64> {
                let mut idx: Vec<usize> = (0..v.len()).collect();
                idx.sort_by(|&a, &b| v[a].partial_cmp(&v[b]).unwrap());
                let mut r = vec![0.0; v.len()];
                for (k, &i) in idx.iter().enumerate() {
                    r[i] = k as f64;
                }
                r
            };
            let spearman = |a: Vec<f64>, b: Vec<f64>| -> f64 {
                let (ra, rb) = (rank(a), rank(b));
                let n = ra.len() as f64;
                let (ma, mb) = (ra.iter().sum::<f64>() / n, rb.iter().sum::<f64>() / n);
                let cov: f64 = ra.iter().zip(&rb).map(|(x, y)| (x - ma) * (y - mb)).sum();
                let va: f64 = ra.iter().map(|x| (x - ma).powi(2)).sum();
                let vb: f64 = rb.iter().map(|y| (y - mb).powi(2)).sum();
                cov / (va * vb).sqrt()
            };
            let lakes: Vec<f64> = rows.iter().map(|r| r.2).collect();
            println!(
                "{} lakes: rank correlation with the exact lake: y -30 alone {:.3}, slices {:?} {:.3}",
                rows.len(),
                spearman(rows.iter().map(|r| r.0).collect(), lakes.clone()),
                ys,
                spearman(rows.iter().map(|r| r.1).collect(), lakes)
            );
        }
        "probe" => {
            // probe --world DIR --x X --z Z [--y0 -64 --y1 0]: the saved block states of a column
            let world = std::path::PathBuf::from(arg(&args, "--world", String::new()));
            let x: i32 = arg(&args, "--x", 0);
            let z: i32 = arg(&args, "--z", 0);
            let y0: i32 = arg(&args, "--y0", -64);
            let y1: i32 = arg(&args, "--y1", 0);
            let modern = world.join("dimensions").join("minecraft").join("overworld");
            let dim = if modern.exists() { modern } else { world.clone() };
            let mut cache = std::collections::HashMap::new();
            let ch = terrain::region::read_chunk(&dim, x.div_euclid(16), z.div_euclid(16), &mut cache, seedfind::verify::HEIGHT)
                .expect("read")
                .expect("chunk not generated");
            let mut run: Option<(String, i32, i32)> = None;
            for y in y0..=y1 {
                let s = ch.state(x, y, z).to_string();
                match &mut run {
                    Some((name, _, hi)) if *name == s => *hi = y,
                    _ => {
                        if let Some((name, lo, hi)) = run.take() {
                            println!("  y {lo}..{hi}: {name}");
                        }
                        run = Some((s, y, y));
                    }
                }
            }
            if let Some((name, lo, hi)) = run {
                println!("  y {lo}..{hi}: {name}");
            }
        }
        "exact-list" => {
            // exact-list --in A.tsv,B.tsv --min 380000 [--copies] [--lake] --out exact.tsv
            // [--real-min R --real-out F]: stage B, the exact noise fill (worldgen26) of every
            // candidate, flood-filled (~0.5 s each); with --real-min, stage C (the official
            // server) on every copy whose fill is >= R, one line each in --real-out
            let min: f64 = arg(&args, "--min", 380_000.0);
            let out: String = arg(&args, "--out", "exact.tsv".to_string());
            let half: i32 = arg(&args, "--half", 448);
            let threads: usize = arg(&args, "--threads", std::thread::available_parallelism().map(|n| n.get()).unwrap_or(1));
            let real_min: u64 = arg(&args, "--real-min", u64::MAX);
            let real_out: String = arg(&args, "--real-out", format!("{out}.real"));
            let real_dir: String = arg(&args, "--real-dir", "/tmp/sf/verify-local".to_string());
            let real_procs: u32 = arg(&args, "--real-processors", 24);
            let keep_min: u64 = arg(&args, "--keep-min", 700_000);
            let todo = candidate_list(&args, min, &out);
            eprintln!("exact-list: {} candidates >= {min}", todo.len());
            let mut outf = std::fs::OpenOptions::new().create(true).append(true).open(&out).unwrap();
            let mut rf = (real_min < u64::MAX).then(|| std::fs::OpenOptions::new().create(true).append(true).open(&real_out).unwrap());
            // lake mode reads only the lake's levels (as sea-scan does)
            let (ylo, yhi) = if lake { (-56, -8) } else { (seedfind::verify::MIN_Y, 0) };
            for (seed, x, z, est) in todo {
                let t0 = Instant::now();
                let mut fill = 0;
                let line = match seedfind::verify::exact_bodies(seed, x - half, x + half, ylo, yhi, z - half, z + half, threads) {
                    Ok(b) => {
                        let top = pick_body(&b, lake);
                        fill = top.sources;
                        let second = b.get(1).map_or(0, |b| b.sources);
                        format!(
                            "{seed}\t{x}\t{z}\t{est:.0}\t{}\t{}\t{}\t{}..{}\t{}..{}\t{}..{}\t/tp {} {} {}\t{second}\t{:.2}",
                            top.sources,
                            top.columns,
                            top.touches_edge,
                            top.min[0],
                            top.max[0],
                            top.min[1],
                            top.max[1],
                            top.min[2],
                            top.max[2],
                            top.at[0],
                            top.at[1] + 1,
                            top.at[2],
                            t0.elapsed().as_secs_f64()
                        )
                    }
                    Err(e) => format!("{seed}\t{x}\t{z}\t{est:.0}\terror\t{e:#}"),
                };
                println!("{line}");
                writeln!(outf, "{line}").unwrap();
                if let Some(rf) = rf.as_mut()
                    && fill >= real_min
                {
                    let l = official_line(seed, x, z, fill, lake, real_procs, &real_dir, keep_min);
                    print!("  official: {l}");
                    rf.write_all(l.as_bytes()).unwrap();
                }
            }
        }
        "best" => {
            // best --in A,B [--col 5] [--top 10] [--per-seed]: the lines of result files with
            // the largest value in column --col (1-based), at most one per seed with --per-seed
            let ins: String = arg(&args, "--in", String::new());
            let col: usize = arg(&args, "--col", 5);
            let top: usize = arg(&args, "--top", 10);
            let per_seed = args.iter().any(|a| a == "--per-seed");
            let mut rows: Vec<(f64, String, String)> = Vec::new();
            for f in ins.split(',').filter(|s| !s.is_empty()) {
                for l in std::fs::read_to_string(f).unwrap_or_default().lines() {
                    let c: Vec<&str> = l.split('\t').collect();
                    if let Some(v) = c.get(col.saturating_sub(1)).and_then(|v| v.parse::<f64>().ok()) {
                        rows.push((v, c[0].to_string(), l.to_string()));
                    }
                }
            }
            rows.sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap());
            let mut seen = std::collections::HashSet::new();
            let mut thresholds = [0usize; 4];
            let (mut sum, mut cnt) = (0f64, 0usize);
            for (v, s, _) in &rows {
                if !per_seed || seen.insert(s.clone()) {
                    sum += v;
                    cnt += 1;
                    for (i, t) in [500_000.0, 600_000.0, 700_000.0, 750_000.0].iter().enumerate() {
                        if v >= t {
                            thresholds[i] += 1;
                        }
                    }
                }
            }
            println!(
                "{} lines, {cnt} counted ({}), mean {:.0}: >= 500k {}, >= 600k {}, >= 700k {}, >= 750k {}",
                rows.len(),
                if per_seed { "best per seed" } else { "all" },
                if cnt > 0 { sum / cnt as f64 } else { 0.0 },
                thresholds[0],
                thresholds[1],
                thresholds[2],
                thresholds[3]
            );
            seen.clear();
            let mut n = 0;
            for (_, s, l) in &rows {
                if n >= top {
                    break;
                }
                if !per_seed || seen.insert(s.clone()) {
                    println!("  {l}");
                    n += 1;
                }
            }
        }
        "top-list" => {
            // top-list --lake-real A,B --lake-exact C --sea-real D --sea-exact E [--top 1000]
            // --out F: one row per (seed, kind), its best measured copy, ranked by lava sources.
            // A copy's official count (the 26.3 server) wins over its exact fill (noise and
            // aquifers, no carvers or structures); lines are seed x z est sources ... /tp ...
            let top: usize = arg(&args, "--top", 1000);
            let out: String = arg(&args, "--out", "top.tsv".to_string());
            // (seed, kind) -> copy (x, z) -> (server count, fill count, tp)
            type Copies = std::collections::HashMap<(i64, i64), (f64, f64, String)>;
            let mut by: std::collections::HashMap<(i64, &str), Copies> = std::collections::HashMap::new();
            for (flag, kind, server) in [("--lake-real", "lake", true), ("--lake-exact", "lake", false), ("--sea-real", "sea", true), ("--sea-exact", "sea", false)] {
                let files: String = arg(&args, flag, String::new());
                for f in files.split(',').filter(|s| !s.is_empty()) {
                    for l in std::fs::read_to_string(f).unwrap_or_default().lines() {
                        let c: Vec<&str> = l.split('\t').collect();
                        if c.len() < 5 {
                            continue;
                        }
                        let (Ok(s), Ok(x), Ok(z), Ok(v)) = (c[0].parse::<i64>(), c[1].parse::<i64>(), c[2].parse::<i64>(), c[4].parse::<f64>()) else {
                            continue;
                        };
                        let tp = c.iter().find(|f| f.starts_with("/tp ")).map(|s| s.to_string()).unwrap_or_default();
                        let e = by.entry((s, kind)).or_default().entry((x, z)).or_insert((0.0, 0.0, String::new()));
                        if server {
                            e.0 = e.0.max(v);
                        } else {
                            e.1 = e.1.max(v);
                        }
                        if e.2.is_empty() || (server && !tp.is_empty()) {
                            if !tp.is_empty() {
                                e.2 = tp;
                            }
                        }
                    }
                }
            }
            // per (seed, kind): the copy with the largest count (its server count if it has one)
            let mut rows: Vec<(f64, i64, &str, &str, String, usize)> = by
                .iter()
                .filter_map(|(&(s, kind), copies)| {
                    copies
                        .values()
                        .map(|(srv, fill, tp)| if *srv > 0.0 { (*srv, "server", tp.clone()) } else { (*fill, "fill", tp.clone()) })
                        .max_by(|a, b| a.0.partial_cmp(&b.0).unwrap())
                        .map(|(v, m, tp)| (v, s, kind, m, tp, copies.len()))
                })
                .collect();
            rows.sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap().then(a.1.cmp(&b.1)));
            // --unverified-out F [--unverified-min 700000]: the lake copies whose fill reaches the
            // bar but the server never counted (a candidate list for exact-list --real-min)
            let unv: String = arg(&args, "--unverified-out", String::new());
            if !unv.is_empty() {
                let umin: f64 = arg(&args, "--unverified-min", 700_000.0);
                let mut u: Vec<(f64, i64, i64, i64)> = by
                    .iter()
                    .filter(|((_, kind), _)| *kind == "lake")
                    .flat_map(|(&(s, _), copies)| copies.iter().filter(|(_, e)| e.0 == 0.0 && e.1 >= umin).map(move |(&(x, z), e)| (e.1, s, x, z)))
                    .collect();
                u.sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap());
                let mut uf = std::fs::File::create(&unv).unwrap();
                for (v, s, x, z) in &u {
                    writeln!(uf, "{s}\t{x}\t{z}\t{v:.0}").unwrap();
                }
                println!("{} lake copies with a fill >= {umin:.0} and no server count -> {unv}", u.len());
            }
            let mut f = std::fs::File::create(&out).unwrap();
            writeln!(f, "rank\tseed\tkind\tlava_sources\tmeasured\ttp\tcopies_measured").unwrap();
            for (i, (v, s, kind, m, tp, n)) in rows.iter().take(top).enumerate() {
                writeln!(f, "{}\t{s}\t{kind}\t{v:.0}\t{m}\t{}\t{n}", i + 1, if tp.is_empty() { "-" } else { tp }).unwrap();
            }
            let taken = &rows[..rows.len().min(top)];
            println!(
                "{} (seed, kind) rows from {} copies; wrote the top {} to {out}: {} measured by the server, {} lakes, {} seas, the last at {:.0}",
                rows.len(),
                by.values().map(|c| c.len()).sum::<usize>(),
                taken.len(),
                taken.iter().filter(|r| r.3 == "server").count(),
                taken.iter().filter(|r| r.2 == "lake").count(),
                taken.iter().filter(|r| r.2 == "sea").count(),
                taken.last().map(|r| r.0).unwrap_or(0.0)
            );
        }
        "surface-stats" => {
            // surface-stats --samples N [--threads T]: one surface lake's lava blocks over N
            // random draws of LakeFeature's grid (mean, tail, the largest draw and its picture)
            let n: u64 = arg(&args, "--samples", 100_000_000);
            let threads: usize = arg(&args, "--threads", std::thread::available_parallelism().map(|n| n.get()).unwrap_or(1));
            let t0 = Instant::now();
            let hists: Vec<(Vec<u64>, u32, u64)> = std::thread::scope(|sc| {
                let hs: Vec<_> = (0..threads)
                    .map(|t| {
                        sc.spawn(move || {
                            let mut h = vec![0u64; 16 * 16 * 8 + 1];
                            let (mut best, mut best_seed) = (0u32, 0u64);
                            let mut i = t as u64;
                            while i < n {
                                let s = seedfind::rng::mix_stafford13(i.wrapping_mul(0x9E37_79B9_7F4A_7C15).wrapping_add(1));
                                let v = seedfind::lake::lake_shape(&mut seedfind::rng::XRand::new(s)).lava_volume();
                                h[v as usize] += 1;
                                if v > best {
                                    (best, best_seed) = (v, s);
                                }
                                i += threads as u64;
                            }
                            (h, best, best_seed)
                        })
                    })
                    .collect();
                hs.into_iter().map(|h| h.join().unwrap()).collect()
            });
            let mut h = vec![0u64; 16 * 16 * 8 + 1];
            for (hh, _, _) in &hists {
                for (a, b) in h.iter_mut().zip(hh) {
                    *a += b;
                }
            }
            let (best, best_seed) = hists.iter().map(|x| (x.1, x.2)).max().unwrap();
            let total: u64 = h.iter().sum();
            let mean = h.iter().enumerate().map(|(v, c)| v as f64 * *c as f64).sum::<f64>() / total as f64;
            let quantile = |q: f64| -> usize {
                let mut acc = 0u64;
                for (v, c) in h.iter().enumerate() {
                    acc += c;
                    if acc as f64 >= q * total as f64 {
                        return v;
                    }
                }
                h.len() - 1
            };
            println!(
                "{total} lakes in {:.0} s: lava blocks mean {mean:.1}, median {}, 99% {}, 99.99% {}, 99.9999% {}, max {best}",
                t0.elapsed().as_secs_f64(),
                quantile(0.5),
                quantile(0.99),
                quantile(0.9999),
                quantile(0.999999)
            );
            let tail: Vec<String> = h.iter().enumerate().rev().filter(|(_, c)| **c > 0).take(8).map(|(v, c)| format!("{v}: {c}")).collect();
            println!("largest values (blocks: draws): {}", tail.join(", "));
            let shape = seedfind::lake::lake_shape(&mut seedfind::rng::XRand::new(best_seed));
            let l = seedfind::cluster::PlacedLake { cx: 0, cz: 0, ox: 0, oz: 0, shape };
            let comps = seedfind::cluster::components(&[l]);
            println!("the largest ({} ellipsoids, {} lava columns), its lava from above:\n{}", shape.ellipsoids, shape.top_area(), seedfind::cluster::picture(&[l], &comps[0]));
        }
        "surface-scan" => {
            // surface-scan --base B [--machine M --machines N] --worlds W --out F [--threads T]
            // [--band 256] [--k-min 3] [--min 400] [--sim-min 700] [--real-min 900]
            // [--bands-limit K]: stage A over whole worlds (seeds B + M + i N), bands of rows
            // spread over the threads; every cluster's potential >= --min goes to F (seed x z
            // potential lakes chunks), those >= --sim-min through stage B (F.sim: seed x z
            // potential volume lakes placed tried heights /tp), those >= --real-min through the
            // official server (F.real: seed x z potential sim sources flowing exposed /tp secs).
            // Resumable: F.progress lists the finished worlds.
            let base: i64 = arg(&args, "--base", 0);
            let machine: i64 = arg(&args, "--machine", 0);
            let machines: i64 = arg(&args, "--machines", 1);
            let worlds: i64 = arg(&args, "--worlds", 1);
            let out: String = arg(&args, "--out", "surface.tsv".to_string());
            let threads: usize = arg(&args, "--threads", std::thread::available_parallelism().map(|n| n.get()).unwrap_or(1));
            let band: i32 = arg(&args, "--band", 1024);
            // --grid S (default 8): stage A on every S-th chunk of every S-th row, lakes grown into
            // their clusters (surface::grid_clusters); 1 = whole rows (band_clusters)
            let grid: i32 = arg(&args, "--grid", 8);
            let grid_rows: i32 = arg(&args, "--grid-rows", 64);
            // --region FILE: scan only the map cells whose (continentalness, erosion) bin is in the
            // table (surface-terrain --out); --region-step / --region-octaves: the maps
            // --ocean THR: do not test the chunks of ocean cells (the continentalness noise below THR
            // at all 4 corners of a --ocean-dx x --ocean-dz block cell; surface::OceanFilter)
            let ocean_thr: Option<f32> = args.iter().position(|a| a == "--ocean").and_then(|i| args.get(i + 1)).and_then(|v| v.parse().ok());
            let ocean_step: i32 = arg(&args, "--ocean-step", 64);
            let ocean_octaves: usize = arg(&args, "--ocean-octaves", 5);
            let ocean_dx: i32 = arg(&args, "--ocean-dx", 1024);
            let ocean_dz: i32 = arg(&args, "--ocean-dz", 512);
            let k_min: usize = arg(&args, "--k-min", 3);
            let min: u32 = arg(&args, "--min", 400);
            let sim_min: u32 = arg(&args, "--sim-min", 700);
            let real_min: u32 = arg(&args, "--real-min", 900);
            let sim_threads: usize = arg(&args, "--sim-threads", 8);
            let bands_limit: usize = arg(&args, "--bands-limit", usize::MAX);
            let real_dir: String = arg(&args, "--real-dir", "/tmp/sf/verify-surface".to_string());
            let bench_rows: i32 = arg(&args, "--bench-rows", 0);
            if bench_rows > 0 {
                // the even-row scan alone (both kernels, one thread, then --bench-threads threads
                // at once), then a whole band
                let w = seedfind::lake::World::new(base as u64);
                for k in [0u8, 7, 6, 5, 4] {
                    seedfind::surface::KERNEL.store(k, Ordering::Relaxed);
                    let t = Instant::now();
                    let mut v = Vec::new();
                    for r in 0..bench_rows {
                        v.clear();
                        seedfind::surface::row_lakes(&w, r * 2, seedfind::surface::CHUNK_MIN, seedfind::surface::CHUNK_MAX + 1, &mut v);
                    }
                    let dt = t.elapsed().as_secs_f64();
                    println!("row kernel {k}: {:.3} ns per chunk on one thread ({} lakes in the last row)", dt * 1e9 / (bench_rows as f64 * 3_750_000.0), v.len());
                }
                seedfind::surface::KERNEL.store(arg(&args, "--kernel", 0u8), Ordering::Relaxed);
                for (name, f) in [("v1", seedfind::surface::row_lakes_v1 as fn(&seedfind::lake::World, i32, i32, i32, &mut Vec<i32>))] {
                    let t = Instant::now();
                    let mut v = Vec::new();
                    for r in 0..bench_rows {
                        v.clear();
                        f(&w, r * 2, seedfind::surface::CHUNK_MIN, seedfind::surface::CHUNK_MAX + 1, &mut v);
                    }
                    let dt = t.elapsed().as_secs_f64();
                    println!("row kernel {name}: {:.3} ns per chunk on one thread ({} lakes in the last row)", dt * 1e9 / (bench_rows as f64 * 3_750_000.0), v.len());
                }
                let bt: usize = arg(&args, "--bench-threads", 0);
                if bt > 0 {
                    let t = Instant::now();
                    std::thread::scope(|sc| {
                        for k in 0..bt {
                            let w = &w;
                            sc.spawn(move || {
                                let mut v = Vec::new();
                                for r in 0..bench_rows {
                                    v.clear();
                                    seedfind::surface::row_lakes(w, (k as i32 * bench_rows + r) * 2, seedfind::surface::CHUNK_MIN, seedfind::surface::CHUNK_MAX + 1, &mut v);
                                }
                            });
                        }
                    });
                    let dt = t.elapsed().as_secs_f64();
                    println!("row kernel masks on {bt} threads: {:.3} ns per chunk per thread, {:.2e} chunks/s in all", dt * 1e9 * bt as f64 / (bench_rows as f64 * bt as f64 * 3_750_000.0), bench_rows as f64 * bt as f64 * 3_750_000.0 / dt);
                }
                let t = Instant::now();
                let c = seedfind::surface::band_clusters(&w, seedfind::surface::CHUNK_MIN, seedfind::surface::CHUNK_MAX + 1, 0, band, 99);
                let dt = t.elapsed().as_secs_f64();
                println!("band_clusters ({band} rows, k_min 99): {:.3} s = {:.3} ns per chunk of the band ({} clusters)", dt, dt * 1e9 / (band as f64 * 3_750_000.0), c.len());
                let ns: Vec<f64> = seedfind::surface::BAND_NS.iter().map(|a| a.load(Ordering::Relaxed) as f64 / 1e6).collect();
                println!("  even rows {:.0} ms, odd rows {:.0} ms, neighbor checks {:.0} ms, flood {:.0} ms", ns[0], ns[1], ns[2], ns[3]);
                return;
            }
            let progress = format!("{out}.progress");
            let done: std::collections::HashSet<i64> = std::fs::read_to_string(&progress).unwrap_or_default().lines().filter_map(|l| l.split('\t').next()?.parse().ok()).collect();
            let append = |path: &str, s: &str| {
                use std::io::Write as _;
                let mut f = std::fs::OpenOptions::new().create(true).append(true).open(path).unwrap();
                f.write_all(s.as_bytes()).unwrap();
            };
            // stage B and C run beside stage A on a pool of --sim-workers threads: candidates go
            // down a channel
            let sim_workers: usize = arg(&args, "--sim-workers", 12);
            let (tx, rx) = std::sync::mpsc::channel::<(i64, Vec<(i32, i32)>, u32)>();
            let rx = std::sync::Arc::new(Mutex::new(rx));
            let (out_s, out_r) = (format!("{out}.sim"), format!("{out}.real"));
            let bests = std::sync::Arc::new(Mutex::new(((0u32, String::new()), (0u32, String::new()))));
            let pool: Vec<_> = (0..sim_workers)
                .map(|_| {
                    let (out_s, out_r, real_dir, rx, bests) = (out_s.clone(), out_r.clone(), real_dir.clone(), rx.clone(), bests.clone());
                    std::thread::spawn(move || {
                        let mut wgs: std::collections::HashMap<i64, worldgen26::WorldGen> = std::collections::HashMap::new();
                        loop {
                            let Ok((seed, chunks, pot)) = rx.lock().unwrap().recv() else { break };
                            let w = seedfind::lake::World::new(seed as u64);
                            let lakes = seedfind::surface::cluster_lakes(&w, &chunks);
                            if wgs.len() > 4 {
                                wgs.clear();
                            }
                            let wg = wgs.entry(seed).or_insert_with(|| worldgen26::WorldGen::new(seed).unwrap());
                            let s = seedfind::surface::simulate(wg, &lakes, sim_threads);
                            let (x, z) = (s.at[0], s.at[2]);
                            let hs: Vec<String> = s.heights.iter().map(|h| h.to_string()).collect();
                            let line = format!("{seed}\t{x}\t{z}\t{pot}\t{}\t{}\t{}\t{}\t{}\t/tp {} {} {}\n", s.volume, s.lakes, s.placed, s.tried, hs.join(","), s.at[0], s.at[1] + 1, s.at[2]);
                            append(&out_s, &line);
                            {
                                let mut b = bests.lock().unwrap();
                                if s.volume > b.0.0 {
                                    b.0 = (s.volume, line.trim_end().to_string());
                                }
                            }
                            if s.volume < real_min {
                                continue;
                            }
                            let half = 48 + chunks.iter().map(|c| (c.0 * 16 + 8 - x).abs().max((c.1 * 16 + 8 - z).abs())).max().unwrap_or(0);
                            let (y0, y1) = (s.heights.iter().min().unwrap() - 12, s.heights.iter().max().unwrap() + 12);
                            let keep = std::path::PathBuf::from(format!("{real_dir}/{seed}_{x}_{z}"));
                            let t = Instant::now();
                            let r = seedfind::surface::official_surface(seed, x, z, half, y0.max(-10), y1.min(319), &keep, 16);
                            let line = match r {
                                Ok(Some(b)) => format!("{seed}\t{x}\t{z}\t{pot}\t{}\t{}\t{}\t{}\t/tp {} {} {}\t{:.0}\n", s.volume, b.sources, b.flowing, b.exposed, b.at[0], b.at[1] + 1, b.at[2], t.elapsed().as_secs_f64()),
                                Ok(None) => format!("{seed}\t{x}\t{z}\t{pot}\t{}\t0\t0\t0\t-\t{:.0}\n", s.volume, t.elapsed().as_secs_f64()),
                                Err(e) => format!("{seed}\t{x}\t{z}\t{pot}\t{}\terror\t{e:#}\n", s.volume),
                            };
                            append(&out_r, &line);
                            let n: u32 = line.split('\t').nth(5).and_then(|v| v.parse().ok()).unwrap_or(0);
                            {
                                let mut b = bests.lock().unwrap();
                                if n > b.1.0 {
                                    b.1 = (n, line.trim_end().to_string());
                                }
                            }
                            if n < 2000 {
                                let _ = std::fs::remove_dir_all(&keep);
                            }
                        }
                    })
                })
                .collect();
            for i in 0..worlds {
                let seed = base + machine + i * machines;
                if done.contains(&seed) {
                    continue;
                }
                let t0 = Instant::now();
                let w = seedfind::lake::World::new(seed as u64);
                let gridv = seedfind::surface::Grid::world(grid.max(1));
                // the ocean filter's tori for this world (when --ocean is given)
                let tb = Instant::now();
                let of = ocean_thr.map(|thr| seedfind::surface::OceanFilter::new(seed as u64, ocean_step, ocean_octaves, thr, ocean_dx, ocean_dz, threads));
                let tori_secs = tb.elapsed().as_secs_f64();
                let rf = of.as_ref();
                seedfind::surface::SKIP_COLS[0].store(0, Ordering::Relaxed);
                seedfind::surface::SKIP_COLS[1].store(0, Ordering::Relaxed);
                let starts: Vec<i32> = if grid > 1 {
                    (0..gridv.rows()).step_by(grid_rows as usize).take(bands_limit).collect()
                } else {
                    (seedfind::surface::CHUNK_MIN..=seedfind::surface::CHUNK_MAX).step_by(band as usize).take(bands_limit).collect()
                };
                // chunks covered by the tasks (for the per-chunk time)
                let covered = if grid > 1 { starts.len() as f64 * grid_rows as f64 * gridv.columns() as f64 * (grid * grid) as f64 } else { starts.len() as f64 * band as f64 * 3_750_000.0 };
                let tested = if grid > 1 { covered / (grid * grid) as f64 } else { covered };
                let next = std::sync::atomic::AtomicUsize::new(0);
                let found: std::sync::Mutex<Vec<(u32, usize, i32, i32, Vec<(i32, i32)>)>> = std::sync::Mutex::new(Vec::new());
                let sizes: Vec<std::sync::atomic::AtomicU64> = (0..16).map(|_| std::sync::atomic::AtomicU64::new(0)).collect();
                std::thread::scope(|sc| {
                    for _ in 0..threads {
                        sc.spawn(|| loop {
                            let k = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                            let Some(&z0) = starts.get(k) else { break };
                            let cl = if grid > 1 {
                                seedfind::surface::grid_clusters(&w, &gridv, z0, z0 + grid_rows, k_min, rf)
                            } else {
                                let z1 = (z0 + band).min(seedfind::surface::CHUNK_MAX + 1);
                                seedfind::surface::band_clusters(&w, seedfind::surface::CHUNK_MIN, seedfind::surface::CHUNK_MAX + 1, z0, z1, k_min)
                            };
                            let te = Instant::now();
                            let mut mine = Vec::new();
                            for c in cl {
                                sizes[c.len().min(15)].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                                let lakes = seedfind::surface::cluster_lakes_lava(&w, &c);
                                // the union cannot hold more than all the lakes' lava together
                                if lakes.iter().map(|l| l.shape.lava_volume()).sum::<u32>() < min {
                                    continue;
                                }
                                let (v, n, x, z) = seedfind::surface::potential(&lakes);
                                if v >= min {
                                    mine.push((v, n, x, z, c));
                                }
                            }
                            EVAL_NS.fetch_add(te.elapsed().as_nanos() as u64, Ordering::Relaxed);
                            found.lock().unwrap().extend(mine);
                        });
                    }
                });
                let mut found = found.into_inner().unwrap();
                found.sort_by(|a, b| b.0.cmp(&a.0));
                let mut s = String::new();
                for (v, n, x, z, c) in &found {
                    let cs: Vec<String> = c.iter().map(|(a, b)| format!("{a},{b}")).collect();
                    s.push_str(&format!("{seed}\t{x}\t{z}\t{v}\t{n}\t{}\n", cs.join(" ")));
                    if *v >= sim_min {
                        tx.send((seed, c.clone(), *v)).unwrap();
                    }
                }
                append(&out, &s);
                let sz: Vec<String> = sizes.iter().enumerate().skip(k_min).map(|(k, n)| format!("{k}:{}", n.load(std::sync::atomic::Ordering::Relaxed))).collect();
                let secs = t0.elapsed().as_secs_f64();
                append(&progress, &format!("{seed}\t{}\t{}\t{secs:.0}\t{}\n", found.len(), found.first().map_or(0, |f| f.0), sz.join(" ")));
                let ns: Vec<f64> = seedfind::surface::BAND_NS.iter().map(|a| a.swap(0, Ordering::Relaxed) as f64 / 1e9).collect();
                let eval = EVAL_NS.swap(0, Ordering::Relaxed) as f64 / 1e9;
                let (kept, dropped) = (seedfind::surface::SKIP_COLS[0].load(Ordering::Relaxed) as f64, seedfind::surface::SKIP_COLS[1].load(Ordering::Relaxed) as f64);
                let region_note = if rf.is_some() { format!("; ocean filter: {:.1}% of the grid tested, tori {tori_secs:.2} s, lattice rows {:.0} thread-s", 100.0 * kept / (kept + dropped).max(1.0), ns[2]) } else { String::new() };
                eprintln!(
                    "world {seed}: {} tasks in {secs:.1} s ({:.2} ns per chunk tested per thread, {:.3} per chunk of the world; thread-s: rows {:.0}, odd rows or neighbors {:.0}, neighbor checks {:.0}, groups {:.0}, lakes {eval:.0}); clusters by size {}; {} with potential >= {min}, best {}{region_note}",
                    starts.len(),
                    secs * 1e9 * threads as f64 / tested,
                    secs * 1e9 * threads as f64 / covered,
                    ns[0],
                    ns[1],
                    ns[2],
                    ns[3],
                    sz.join(" "),
                    found.len(),
                    found.first().map_or(0, |f| f.0)
                );
            }
            drop(tx);
            for h in pool {
                h.join().unwrap();
            }
            let b = bests.lock().unwrap();
            println!("best stage B: {}", b.0.1);
            println!("best official: {}", b.1.1);
        }
        "surface-sim" => {
            // surface-sim --seed S --chunks "cx,cz cx,cz ..." [--threads T]: stage B on those
            // lake chunks (heights, placed, the largest body), timed
            let seed: i64 = arg(&args, "--seed", 0);
            let threads: usize = arg(&args, "--threads", 8);
            let chunks: Vec<(i32, i32)> = arg(&args, "--chunks", String::new())
                .split_whitespace()
                .filter_map(|p| {
                    let (a, b) = p.split_once(',')?;
                    Some((a.parse().ok()?, b.parse().ok()?))
                })
                .collect();
            let w = seedfind::lake::World::new(seed as u64);
            let lakes = seedfind::surface::cluster_lakes(&w, &chunks);
            let t = Instant::now();
            let wg = worldgen26::WorldGen::new(seed).unwrap();
            let t1 = t.elapsed().as_secs_f64();
            let s = seedfind::surface::simulate(&wg, &lakes, threads);
            let (v, n, x, z) = seedfind::surface::potential(&lakes);
            println!("{} lakes (potential {v} in {n} lakes around {x} {z}); worldgen setup {t1:.2} s, stage B {:.3} s", lakes.len(), t.elapsed().as_secs_f64() - t1);
            println!("heights {:?}; placed {}/{}; largest body {} lava blocks in {} lakes at {:?}", s.heights, s.placed, s.tried, s.volume, s.lakes, s.at);
            for r in &s.refusals {
                println!("  lake {} (chunk {} {}) refused: {} at {:?}", r.0, lakes[r.0].cx, lakes[r.0].cz, r.1, r.2);
            }
            // --world DIR: each lake against a world the official server generated
            let world: String = arg(&args, "--world", String::new());
            if !world.is_empty() {
                let p = std::path::PathBuf::from(&world);
                let modern = p.join("dimensions").join("minecraft").join("overworld");
                let mut sw = seedfind::surface::SavedWorld::new(if modern.exists() { &modern } else { &p });
                for (i, l) in lakes.iter().enumerate() {
                    let f = seedfind::surface::find_in_world(&mut sw, l);
                    let refused = s.refusals.iter().any(|r| r.0 == i);
                    println!(
                        "  lake {i} (chunk {} {}, at {} {}): stage B h {} {}; world {}",
                        l.cx,
                        l.cz,
                        l.x0(),
                        l.z0(),
                        s.heights[i],
                        if refused { "refused" } else { "placed or not tried" },
                        match f {
                            Some((h, m, t)) => format!("{m}/{t} at h {h}"),
                            None => "none".into(),
                        }
                    );
                }
            }
        }
        "surface-verify" => {
            // surface-verify --seed S --x X --z Z [--half 96] [--y0 40 --y1 200] [--keep DIR]:
            // stage C alone: the official server generates the area; its lava bodies open to the sky
            let seed: i64 = arg(&args, "--seed", 0);
            let x: i32 = arg(&args, "--x", 0);
            let z: i32 = arg(&args, "--z", 0);
            let half: i32 = arg(&args, "--half", 96);
            let (y0, y1): (i32, i32) = (arg(&args, "--y0", 40), arg(&args, "--y1", 200));
            let keep = std::path::PathBuf::from(arg(&args, "--keep", format!("/tmp/sf/verify-surface/{seed}_{x}_{z}")));
            let t = Instant::now();
            let dim = seedfind::verify::generate_area("26.3", seed, x, z, half, &keep, arg(&args, "--processors", 16)).unwrap();
            let bodies = seedfind::surface::surface_bodies(&dim, x - half, x + half, y0, y1, z - half, z + half).unwrap();
            println!("seed {seed} around x {x} z {z} (+-{half}, y {y0}..{y1}), official 26.3 server, {:.0} s:", t.elapsed().as_secs_f64());
            for b in bodies.iter().filter(|b| b.exposed > 0).take(10) {
                println!("  {} sources ({} flowing, {} open to the sky), x {}..{} y {}..{} z {}..{}, /tp {} {} {}", b.sources, b.flowing, b.exposed, b.min[0], b.max[0], b.min[1], b.max[1], b.min[2], b.max[2], b.at[0], b.at[1] + 1, b.at[2]);
            }
        }
        "surface-census" => {
            // surface-census --seed S [--samples 4000] [--threads 32]: random lake chunks of a
            // world (one per random 4,096-chunk stretch of a random row) through stage B one at a
            // time: how many the game places, why the rest fail (water by the lava half: the
            // surface is water, an ocean, river or lake; air by the lava half: slopes and
            // overhangs) and at which heights
            let seed: i64 = arg(&args, "--seed", 1);
            let samples: usize = arg(&args, "--samples", 4000);
            let threads: usize = arg(&args, "--threads", 32);
            let w = seedfind::lake::World::new(seed as u64);
            let wg = worldgen26::WorldGen::new(seed).unwrap();
            let mut spots = Vec::new();
            let mut r = 0x1234_5678u64 ^ seed as u64;
            let mut v = Vec::new();
            while spots.len() < samples {
                r = seedfind::rng::mix_stafford13(r.wrapping_add(0x9E37_79B9_7F4A_7C15));
                let z = seedfind::surface::CHUNK_MIN + (r % 3_750_000) as i32;
                let x0 = seedfind::surface::CHUNK_MIN + ((r >> 32) % (3_750_000 - 4096)) as i32;
                v.clear();
                seedfind::surface::row_lakes(&w, z, x0, x0 + 4096, &mut v);
                if let Some(&x) = v.first() {
                    spots.push((x, z));
                }
            }
            let next = std::sync::atomic::AtomicUsize::new(0);
            let res: Mutex<Vec<(&'static str, i32)>> = Mutex::new(Vec::new());
            let t = Instant::now();
            std::thread::scope(|sc| {
                for _ in 0..threads {
                    sc.spawn(|| loop {
                        let i = next.fetch_add(1, Ordering::Relaxed);
                        let Some(&(x, z)) = spots.get(i) else { break };
                        let pl = seedfind::surface::cluster_lakes(&w, &[(x, z)]);
                        let s = seedfind::surface::simulate(&wg, &pl, 1);
                        let why = if s.placed == 1 { "placed" } else { s.refusals.first().map(|r| r.1).unwrap_or("not tried (bedrock)") };
                        res.lock().unwrap().push((why, s.heights[0]));
                    });
                }
            });
            let res = res.into_inner().unwrap();
            println!("seed {seed}: {} random lake chunks through stage B in {:.0} s", res.len(), t.elapsed().as_secs_f64());
            let mut whys: Vec<&str> = res.iter().map(|r| r.0).collect();
            whys.sort();
            whys.dedup();
            for why in whys {
                let mut hs: Vec<i32> = res.iter().filter(|r| r.0 == why).map(|r| r.1).collect();
                hs.sort();
                let q = |f: f64| hs[((hs.len() - 1) as f64 * f) as usize];
                let at63 = hs.iter().filter(|&&h| h == 63).count();
                println!(
                    "  {why}: {} ({:.1}%), heights min {} 10% {} median {} 90% {} max {}, at 63 (the sea's surface + 1): {}",
                    hs.len(),
                    100.0 * hs.len() as f64 / res.len() as f64,
                    hs[0],
                    q(0.1),
                    q(0.5),
                    q(0.9),
                    hs[hs.len() - 1],
                    at63
                );
            }
        }
        "surface-terrain" => {
            // surface-terrain --seeds A..B [--samples 5000] [--threads 64] [--step 2048]
            // [--octaves 3] [--k 3] [--map-cost 0.05] [--min-n 40] [--out region.txt]: random lake
            // spots of each world (as surface-census) through stage B, binned by the region
            // filter's cell means of continentalness and erosion. Per bin: its share of the spots
            // (= of the world's area) and how often a lake is placed there (p). The bins sorted by
            // p, and for each prefix: the area kept, the placed lakes kept, and the gain in merged
            // k-lake groups per thread-second against scanning everything,
            // (sum_kept a p^k / sum_all a p^k) / (area kept + map cost). --out writes the prefix
            // with the best gain (bins of at least --min-n spots only): the scan's --region.
            let seeds: String = arg(&args, "--seeds", "1..10".to_string());
            let (sa, sb) = seeds.split_once("..").map(|(a, b)| (a.parse::<i64>().unwrap(), b.parse::<i64>().unwrap())).unwrap_or((1, 10));
            let samples: usize = arg(&args, "--samples", 5000);
            let threads: usize = arg(&args, "--threads", 64);
            let step: i32 = arg(&args, "--step", 2048);
            let octaves: usize = arg(&args, "--octaves", 3);
            let k: i32 = arg(&args, "--k", 3);
            let map_cost: f64 = arg(&args, "--map-cost", 0.05);
            let min_n: u32 = arg(&args, "--min-n", 40);
            let outp: String = arg(&args, "--out", String::new());
            use seedfind::surface::{rbin, RBIN, RBINS};
            // per spot: continentalness, erosion (cell means) and 0 water, 1 refused otherwise, 2 placed
            let all: Mutex<Vec<(f32, f32, u8)>> = Mutex::new(Vec::new());
            let t0 = Instant::now();
            for seed in sa..=sb {
                let w = seedfind::lake::World::new(seed as u64);
                let wg = worldgen26::WorldGen::new(seed).unwrap();
                let (cn, en) = (seedfind::surface::continents_noise(seed as u64), seedfind::surface::erosion_noise(seed as u64));
                let rf = seedfind::surface::RegionFilter::new(&cn, &en, octaves, step, vec![true; RBINS * RBINS]);
                let mut spots = Vec::new();
                let mut r = 0x5151_7272u64 ^ (seed as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15);
                let mut v = Vec::new();
                while spots.len() < samples {
                    r = seedfind::rng::mix_stafford13(r.wrapping_add(0x9E37_79B9_7F4A_7C15));
                    let z = seedfind::surface::CHUNK_MIN + (r % 3_750_000) as i32;
                    let x0 = seedfind::surface::CHUNK_MIN + ((r >> 32) % (3_750_000 - 4096)) as i32;
                    v.clear();
                    seedfind::surface::row_lakes(&w, z, x0, x0 + 4096, &mut v);
                    if let Some(&x) = v.first() {
                        spots.push((x, z));
                    }
                }
                let next = std::sync::atomic::AtomicUsize::new(0);
                std::thread::scope(|sc| {
                    for _ in 0..threads {
                        sc.spawn(|| loop {
                            let i = next.fetch_add(1, Ordering::Relaxed);
                            let Some(&(x, z)) = spots.get(i) else { break };
                            let pl = seedfind::surface::cluster_lakes(&w, &[(x, z)]);
                            let s = seedfind::surface::simulate(&wg, &pl, 1);
                            let o = if s.placed == 1 {
                                2
                            } else if s.refusals.first().is_some_and(|r| r.1.starts_with("water")) {
                                0
                            } else {
                                1
                            };
                            let (c, e) = rf.cell_means(pl[0].x0(), pl[0].z0());
                            all.lock().unwrap().push((c, e, o));
                        });
                    }
                });
            }
            let all = all.into_inner().unwrap();
            let total = all.len() as f64;
            let mut n = vec![0u32; RBINS * RBINS];
            let mut water = vec![0u32; RBINS * RBINS];
            let mut placed = vec![0u32; RBINS * RBINS];
            for &(c, e, o) in &all {
                let b = rbin(c) * RBINS + rbin(e);
                n[b] += 1;
                water[b] += (o == 0) as u32;
                placed[b] += (o == 2) as u32;
            }
            let total_placed: u32 = placed.iter().sum();
            let p = |b: usize| placed[b] as f64 / n[b].max(1) as f64;
            let merged_all: f64 = (0..RBINS * RBINS).map(|b| n[b] as f64 / total * p(b).powi(k)).sum();
            println!(
                "{} lake spots of seeds {sa}..{sb} in {:.0} s: {:.1}% on water, {:.1}% placed (maps: {octaves} octaves every {step} blocks)",
                all.len(),
                t0.elapsed().as_secs_f64(),
                100.0 * water.iter().sum::<u32>() as f64 / total,
                100.0 * total_placed as f64 / total
            );
            // the marginals: by continentalness, by erosion
            for (name, by_c) in [("continentalness", true), ("erosion", false)] {
                let mut line = format!("  by {name}:");
                for i in 0..RBINS {
                    let bins: Vec<usize> = (0..RBINS).map(|j| if by_c { i * RBINS + j } else { j * RBINS + i }).collect();
                    let (nn, ww, pp): (u32, u32, u32) = bins.iter().fold((0, 0, 0), |a, &b| (a.0 + n[b], a.1 + water[b], a.2 + placed[b]));
                    if nn >= 30 {
                        line.push_str(&format!(" {:+.1}: {} w{:.0}% p{:.3};", i as f32 * RBIN - 1.5, nn, 100.0 * ww as f64 / nn as f64, pp as f64 / nn as f64));
                    }
                }
                println!("{line}");
            }
            // the eligible bins by placement rate
            let mut order: Vec<usize> = (0..RBINS * RBINS).filter(|&b| n[b] >= min_n).collect();
            order.sort_by(|&a, &b| p(b).partial_cmp(&p(a)).unwrap().then(n[b].cmp(&n[a])));
            println!("  bin (continentalness, erosion)   spots  water  placed     p | prefix: area  placed kept  gain (k={k}, map cost {map_cost})");
            let (mut area, mut pk, mut merged) = (0f64, 0u32, 0f64);
            let mut best = (0f64, 0usize);
            for (i, &b) in order.iter().enumerate() {
                area += n[b] as f64 / total;
                pk += placed[b];
                merged += n[b] as f64 / total * p(b).powi(k);
                let gain = (merged / merged_all) / (area + map_cost);
                if gain > best.0 {
                    best = (gain, i + 1);
                }
                let (cb, eb) = (b / RBINS, b % RBINS);
                if i < 40 || i + 1 == order.len() {
                    println!(
                        "  [{:+.1},{:+.1}) x [{:+.1},{:+.1})  {:6} {:5.1}% {:6} {:5.3} | {:5.1}%  {:5.1}%  {:6.2}",
                        cb as f32 * RBIN - 1.5,
                        cb as f32 * RBIN - 1.4,
                        eb as f32 * RBIN - 1.5,
                        eb as f32 * RBIN - 1.4,
                        n[b],
                        100.0 * water[b] as f64 / n[b] as f64,
                        placed[b],
                        p(b),
                        100.0 * area,
                        100.0 * pk as f64 / total_placed.max(1) as f64,
                        gain
                    );
                }
            }
            let kept: Vec<usize> = order[..best.1].to_vec();
            let karea: f64 = kept.iter().map(|&b| n[b] as f64 / total).sum();
            let kplaced: u32 = kept.iter().map(|&b| placed[b]).sum();
            println!(
                "best: the first {} bins: {:.1}% of the area, {:.1}% of the placed lakes, gain {:.2}x in merged {k}-lake groups per thread-second",
                best.1,
                100.0 * karea,
                100.0 * kplaced as f64 / total_placed.max(1) as f64,
                best.0
            );
            if !outp.is_empty() {
                let mut f = std::fs::File::create(&outp).unwrap();
                for b in kept {
                    writeln!(f, "{} {}", b / RBINS, b % RBINS).unwrap();
                }
                println!("wrote {outp}");
            }
        }
        "surface-where" => {
            // surface-where --in A.sim,B.sim [--min 450]: where stage B's big lakes are: each
            // .sim line (seed x z potential volume ...) with a volume >= --min gets its
            // continentalness and erosion (all octaves, at the lake), tabulated by bin with the
            // bin's share of the world's area (from random points of the same worlds)
            let ins: String = arg(&args, "--in", String::new());
            let min: u32 = arg(&args, "--min", 450);
            use seedfind::surface::{rbin, RBIN, RBINS};
            let mut rows: Vec<(i64, i32, i32, u32)> = Vec::new();
            for f in ins.split(',').filter(|s| !s.is_empty()) {
                for l in std::fs::read_to_string(f).unwrap_or_default().lines() {
                    let c: Vec<&str> = l.split('\t').collect();
                    if c.len() < 5 {
                        continue;
                    }
                    let (Ok(s), Ok(x), Ok(z), Ok(v)) = (c[0].parse::<i64>(), c[1].parse::<i32>(), c[2].parse::<i32>(), c[4].parse::<u32>()) else { continue };
                    if v >= min {
                        rows.push((s, x, z, v));
                    }
                }
            }
            rows.sort();
            // per seed: the lakes' bins, and the area's bins from 200 random points
            let mut lake_c = vec![[0u32; 3]; RBINS];
            let mut lake_e = vec![[0u32; 3]; RBINS];
            let mut area_c = vec![0u32; RBINS];
            let mut area_e = vec![0u32; RBINS];
            let (mut nseeds, mut r) = (0, 0x7777u64);
            let mut i = 0;
            while i < rows.len() {
                let seed = rows[i].0;
                let (cn, en) = (seedfind::surface::continents_noise(seed as u64), seedfind::surface::erosion_noise(seed as u64));
                let rf = seedfind::surface::RegionFilter::new(&cn, &en, 99, 1, vec![]);
                let value = |x: i32, z: i32| {
                    let (mut mc, mut me) = (Vec::new(), Vec::new());
                    rf.maps(x, z, 1, 1, &mut mc, &mut me);
                    (mc[0], me[0])
                };
                while i < rows.len() && rows[i].0 == seed {
                    let (_, x, z, v) = rows[i];
                    let (c, e) = value(x, z);
                    for (t, thr) in [450u32, 500, 520].iter().enumerate() {
                        if v >= *thr {
                            lake_c[rbin(c)][t] += 1;
                            lake_e[rbin(e)][t] += 1;
                        }
                    }
                    i += 1;
                }
                for _ in 0..200 {
                    r = seedfind::rng::mix_stafford13(r.wrapping_add(0x9E37_79B9_7F4A_7C15));
                    let x = -29_999_000 + (r % 59_998_000) as i32;
                    let z = -29_999_000 + ((r >> 32) % 59_998_000) as i32;
                    let (c, e) = value(x, z);
                    area_c[rbin(c)] += 1;
                    area_e[rbin(e)] += 1;
                }
                nseeds += 1;
            }
            let tot: [u32; 3] = [0, 1, 2].map(|t| lake_c.iter().map(|b| b[t]).sum());
            let atot = area_c.iter().sum::<u32>().max(1) as f64;
            println!("{} lakes (stage B) >= {min} in {nseeds} worlds: {} >= 450, {} >= 500, {} >= 520", rows.len(), tot[0], tot[1], tot[2]);
            for (name, lakes, area) in [("continentalness", &lake_c, &area_c), ("erosion", &lake_e, &area_e)] {
                println!("  by {name}: bin  area | lakes >= 450, 500, 520 (share; share / area)");
                for b in 0..RBINS {
                    if area[b] == 0 && lakes[b][0] == 0 {
                        continue;
                    }
                    let a = area[b] as f64 / atot;
                    let mut s = format!("    {:+.1}  {:5.1}% |", b as f32 * RBIN - 1.5, 100.0 * a);
                    for t in 0..3 {
                        let sh = lakes[b][t] as f64 / tot[t].max(1) as f64;
                        s.push_str(&format!(" {:5} ({:5.1}%; {:4.2})", lakes[b][t], 100.0 * sh, if a > 0.0 { sh / a } else { 0.0 }));
                    }
                    println!("{s}");
                }
            }
        }
        "surface-ocean" => {
            // surface-ocean --in A.sim,B.sim [--levels -0.45,-0.4,-0.35,-0.3,-0.25,-0.2] [--dx 1024]
            // [--dz 512] [--step 64] [--octaves 5]: the ocean filter against stage B's big lakes:
            // per threshold, the share of the world's area it skips (random cells of the same
            // worlds) and how many lakes >= 450 / 500 / 520 it would have skipped
            let ins: String = arg(&args, "--in", String::new());
            let thrs: Vec<f32> = arg(&args, "--levels", "-0.45,-0.4,-0.35,-0.3,-0.25,-0.2".to_string()).split(',').filter_map(|v| v.parse().ok()).collect();
            let (dx, dz): (i32, i32) = (arg(&args, "--dx", 1024), arg(&args, "--dz", 512));
            let (step, octaves): (i32, usize) = (arg(&args, "--step", 64), arg(&args, "--octaves", 5));
            let threads: usize = arg(&args, "--threads", 64);
            let mut rows: Vec<(i64, i32, i32, u32)> = Vec::new();
            for f in ins.split(',').filter(|s| !s.is_empty()) {
                for l in std::fs::read_to_string(f).unwrap_or_default().lines() {
                    let c: Vec<&str> = l.split('\t').collect();
                    if c.len() < 5 {
                        continue;
                    }
                    let (Ok(s), Ok(x), Ok(z), Ok(v)) = (c[0].parse::<i64>(), c[1].parse::<i32>(), c[2].parse::<i32>(), c[4].parse::<u32>()) else { continue };
                    if v >= 450 {
                        rows.push((s, x, z, v));
                    }
                }
            }
            rows.sort();
            // per lake and per random cell: the largest of its cell's 4 corners
            let mut lakes: Vec<(f32, u32)> = Vec::new();
            let mut area: Vec<f32> = Vec::new();
            let (mut r, mut nseeds, mut err, mut nerr) = (0x3131u64, 0, 0f64, 0);
            let t0 = Instant::now();
            let mut i = 0;
            while i < rows.len() {
                let seed = rows[i].0;
                let of = seedfind::surface::OceanFilter::new(seed as u64, step, octaves, 0.0, dx, dz, threads);
                let cmax = |x: i32, z: i32| {
                    let (cx, cz) = (x.div_euclid(dx) * dx, z.div_euclid(dz) * dz);
                    [(cx, cz), (cx + dx, cz), (cx, cz + dz), (cx + dx, cz + dz)].iter().map(|&(a, b)| of.value(a, b)).fold(f32::MIN, f32::max)
                };
                while i < rows.len() && rows[i].0 == seed {
                    lakes.push((cmax(rows[i].1, rows[i].2), rows[i].3));
                    i += 1;
                }
                let nn = seedfind::surface::continents_noise(seed as u64);
                let terms = seedfind::coarse::octave_terms(&nn, 0.25, 0.0, 99);
                for _ in 0..300 {
                    r = seedfind::rng::mix_stafford13(r.wrapping_add(0x9E37_79B9_7F4A_7C15));
                    let x = -29_999_000 + (r % 59_998_000) as i32;
                    let z = -29_999_000 + ((r >> 32) % 59_998_000) as i32;
                    area.push(cmax(x, z));
                    if nseeds < 5 {
                        // the tori against the noise itself (all octaves)
                        let mut v = vec![0f32; 1];
                        for t in &terms {
                            seedfind::coarse::accumulate_plane(t, 0, x, z, 1, 1, 1, &mut v);
                        }
                        err += (v[0] - of.value(x, z)).abs() as f64;
                        nerr += 1;
                    }
                }
                nseeds += 1;
            }
            println!(
                "{} lakes (stage B >= 450) in {nseeds} worlds, {:.0} s; the tori ({octaves} octaves every {step} blocks) differ from the noise by {:.3} on average",
                lakes.len(),
                t0.elapsed().as_secs_f64(),
                err / nerr.max(1) as f64
            );
            println!("  threshold  area skipped  lakes lost >= 450   >= 500   >= 520  (cells {dx} x {dz} blocks)");
            for &thr in &thrs {
                let skipped = area.iter().filter(|&&m| m < thr).count() as f64 / area.len().max(1) as f64;
                let lost = |min: u32| (lakes.iter().filter(|l| l.0 < thr && l.1 >= min).count(), lakes.iter().filter(|l| l.1 >= min).count());
                let (a, b, c) = (lost(450), lost(500), lost(520));
                println!(
                    "  {thr:+.2}      {:5.1}%        {:3} of {:3}      {:2} of {:2}  {:2} of {:2}   speedup if free: {:.2}x",
                    100.0 * skipped,
                    a.0,
                    a.1,
                    b.0,
                    b.1,
                    c.0,
                    c.1,
                    (1.0 - a.0 as f64 / a.1.max(1) as f64) / (1.0 - skipped)
                );
            }
        }
        "surface-check" => {
            // surface-check (--world DIR --seed S --x X --z Z | --worlds-dir D) [--half H]
            // [--verbose]: every predicted surface lake of the box (stage A's draws; only chunks
            // whose 3 x 3 neighborhood the server finished) against a world the official server
            // generated: found (its lava at one height above y -10), stage B's prediction (placed
            // or refused, height), and the sky-open lava columns no predicted lake explains. With
            // --worlds-dir, every world folder named seed_x_z in it.
            let half: i32 = arg(&args, "--half", 400);
            let verbose = args.iter().any(|a| a == "--verbose");
            let mut worlds: Vec<(std::path::PathBuf, i64, i32, i32)> = Vec::new();
            let wd: String = arg(&args, "--worlds-dir", String::new());
            if wd.is_empty() {
                worlds.push((std::path::PathBuf::from(arg(&args, "--world", String::new())), arg(&args, "--seed", 0), arg(&args, "--x", 0), arg(&args, "--z", 0)));
            } else {
                let mut names: Vec<_> = std::fs::read_dir(&wd).unwrap().filter_map(|e| e.ok()).map(|e| e.path()).collect();
                names.sort();
                for p in names {
                    let n = p.file_name().unwrap().to_string_lossy().to_string();
                    let f: Vec<&str> = n.split('_').collect();
                    if let [s, x, z] = f[..] {
                        if let (Ok(s), Ok(x), Ok(z)) = (s.parse(), x.parse(), z.parse()) {
                            worlds.push((p.clone(), s, x, z));
                        }
                    }
                }
                worlds.truncate(arg(&args, "--limit", usize::MAX));
            }
            // totals: considered, in the world, B placed, both, B height right
            let (mut tn, mut tw, mut tb, mut tboth, mut th, mut topen, mut tun) = (0, 0, 0, 0, 0, 0, 0);
            for (world, seed, x, z) in &worlds {
                let modern = world.join("dimensions").join("minecraft").join("overworld");
                let dim = if modern.exists() { modern } else { world.clone() };
                let w = seedfind::lake::World::new(*seed as u64);
                let wg = worldgen26::WorldGen::new(*seed).unwrap();
                let mut sw = seedfind::surface::SavedWorld::new(&dim);
                let (c0, c1) = ((x - half).div_euclid(16) + 1, (x + half).div_euclid(16) - 1);
                let (d0, d1) = ((z - half).div_euclid(16) + 1, (z + half).div_euclid(16) - 1);
                let (mut n, mut found, mut bp, mut both, mut hok) = (0, 0, 0, 0, 0);
                let mut placed_lakes = Vec::new();
                for cz in d0..=d1 {
                    for cx in c0..=c1 {
                        let lakes = seedfind::surface::cluster_lakes(&w, &[(cx, cz)]);
                        let Some(l) = lakes.first() else { continue };
                        if (-1..=1).any(|dz| (-1..=1).any(|dx| sw.status(cx + dx, cz + dz) != "minecraft:full")) {
                            continue;
                        }
                        n += 1;
                        let f = seedfind::surface::find_in_world(&mut sw, l);
                        let s = seedfind::surface::simulate(&wg, &lakes, 4);
                        let in_world = f.is_some_and(|(_, m, t)| m * 10 >= t * 9);
                        let b = s.placed == 1;
                        if in_world {
                            found += 1;
                            placed_lakes.push((*l, f.unwrap().0));
                        }
                        bp += b as usize;
                        both += (in_world && b) as usize;
                        hok += (in_world && s.heights[0] == f.unwrap().0) as usize;
                        if verbose || in_world != b {
                            println!(
                                "  {seed} chunk {cx} {cz} lake at x {} z {}: {} lava; world {}; stage B {} at h {}{}",
                                l.x0(),
                                l.z0(),
                                l.shape.lava_volume(),
                                match f {
                                    Some((h, m, t)) => format!("{m}/{t} at h {h}"),
                                    None => "none".into(),
                                },
                                if b { "placed" } else { "refused" },
                                s.heights[0],
                                s.refusals.first().map(|r| format!(" ({} at {:?})", r.1, r.2)).unwrap_or_default()
                            );
                        }
                    }
                }
                // sky-open lava the predicted lakes do not explain
                let (mut open, mut unexplained) = (0, Vec::new());
                for bx in c0 * 16..=c1 * 16 + 15 {
                    for bz in d0 * 16..=d1 * 16 + 15 {
                        let mut y = 319;
                        while y > -10 && sw.class(bx, y, bz) == 0 {
                            y -= 1;
                        }
                        if y <= -10 || sw.class(bx, y, bz) != 3 {
                            continue;
                        }
                        open += 1;
                        let explained = placed_lakes.iter().any(|(l, h)| {
                            let (gx, gz) = (bx - (l.x0() - 8), bz - (l.z0() - 8));
                            (0..16).contains(&gx) && (0..16).contains(&gz) && (1..4).any(|gy| l.shape.get(gx as usize, gy, gz as usize) && h - 4 + gy as i32 == y)
                        });
                        if !explained {
                            unexplained.push((bx, y, bz));
                        }
                    }
                }
                println!(
                    "{seed} {x} {z}: {n} lakes predicted; in the world {found}; stage B placed {bp} ({both} of them in the world), height right for {hok}/{found}; {open} sky-open lava columns, {} unexplained{}",
                    unexplained.len(),
                    if unexplained.is_empty() { String::new() } else { format!(" e.g. {:?}", &unexplained[..unexplained.len().min(4)]) }
                );
                (tn, tw, tb, tboth, th, topen, tun) = (tn + n, tw + found, tb + bp, tboth + both, th + hok, topen + open, tun + unexplained.len());
            }
            println!(
                "total over {} worlds: {tn} lakes predicted, {tw} in the worlds; stage B placed {tb}: {tboth} right, {} wrong, {} missed; height right for {th}/{tw}; {topen} sky-open lava columns, {tun} unexplained",
                worlds.len(),
                tb - tboth,
                tw - tboth
            );
        }
        "verify-list" => {
            // verify-list --in A.tsv,B.tsv --min 400000 --out real.tsv [--parallel 3]: every
            // candidate (a sea-scan line's best) at or above --min not yet in --out goes through
            // the official server; one result line per candidate
            let min: f64 = arg(&args, "--min", 400_000.0);
            let out: String = arg(&args, "--out", "real.tsv".to_string());
            let par: usize = arg(&args, "--parallel", 3);
            let half: i32 = arg(&args, "--half", 448);
            let version: String = arg(&args, "--version", "26.3".to_string());
            let keep_dir: String = arg(&args, "--keep-dir", "/tmp/seedfind-verify".to_string());
            let procs: u32 = arg(&args, "--processors", 16);
            let todo = candidate_list(&args, min, &out);
            eprintln!("verify-list: {} candidates >= {min} to verify", todo.len());
            let next = AtomicU64::new(0);
            let outf = Mutex::new(std::fs::OpenOptions::new().create(true).append(true).open(&out).unwrap());
            std::thread::scope(|s| {
                for _ in 0..par {
                    s.spawn(|| loop {
                        let i = next.fetch_add(1, Ordering::Relaxed) as usize;
                        if i >= todo.len() {
                            break;
                        }
                        let (seed, x, z, est) = todo[i];
                        let keep = std::path::PathBuf::from(format!("{keep_dir}/{seed}_{x}_{z}"));
                        let t0 = Instant::now();
                        let res = seedfind::verify::generate_area(&version, seed, x, z, half, &keep, procs)
                            .and_then(|dim| seedfind::verify::lava_bodies(&dim, x - half, x + half, seedfind::verify::MIN_Y, 0, z - half, z + half));
                        let line = match res {
                            Ok(b) => {
                                let top = if lake {
                                    b.iter().filter(|b| b.min[1] >= -53).max_by_key(|b| b.sources).cloned().unwrap_or_default()
                                } else {
                                    b.first().cloned().unwrap_or_default()
                                };
                                let second = b.get(1).map_or(0, |b| b.sources);
                                format!(
                                    "{seed}\t{x}\t{z}\t{est:.0}\t{}\t{}\t{}\t{}\t{}..{}\t{}..{}\t{}..{}\t/tp {} {} {}\t{second}\t{:.0}",
                                    top.sources,
                                    top.flowing,
                                    top.columns,
                                    top.touches_edge,
                                    top.min[0],
                                    top.max[0],
                                    top.min[1],
                                    top.max[1],
                                    top.min[2],
                                    top.max[2],
                                    top.at[0],
                                    top.at[1] + 1,
                                    top.at[2],
                                    t0.elapsed().as_secs_f64()
                                )
                            }
                            Err(e) => format!("{seed}\t{x}\t{z}\t{est:.0}\terror\t{e:#}"),
                        };
                        eprintln!("{line}");
                        writeln!(outf.lock().unwrap(), "{line}").unwrap();
                        // the world folders are big: keep only the record-class ones
                        let keep_it = line.split('\t').nth(4).and_then(|v| v.parse::<u64>().ok()).is_some_and(|v| v >= 400_000);
                        if !keep_it {
                            let _ = std::fs::remove_dir_all(&keep);
                        }
                    });
                }
            });
        }
        _ => usage(),
    }
}
