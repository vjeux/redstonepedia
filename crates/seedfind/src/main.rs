//! `seedfind`: command line for the seed searches.

use std::io::Write;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::Instant;

use seedfind::noise::NORMAL_INPUT_FACTOR;
use seedfind::sea::{self, SeaParams};
use seedfind::torus::NoiseTori;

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
