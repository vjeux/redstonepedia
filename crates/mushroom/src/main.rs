//! `mushroom scan --base B --worlds W [--step 1] [--threads T] --out F [--min-area 2000000]`:
//! worlds B, B + step, ... (resumable: F.progress holds seed, largest island, islands measured,
//! seconds; F every island of at least --min-area: seed area cells chunks x0 x1 z0 z1 lowest x z).
//! `mushroom world --seed S1,S2,...`: single worlds. `mushroom island --seed S --x X --z Z`: the
//! exact island holding a block. Settings: --pair-below --center-below --basin-below --tol
//! --keep --measure --est-min (`mushroom::Opts`).

use mushroom::{island, scan, Flood, Island, Opts, Scratch, World};
use std::io::Write;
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
    };
    match args.get(1).map(String::as_str) {
        Some("world") => {
            let mut sc = Scratch::default();
            for seed in arg(&args, "--seed", String::from("1")).split(',').filter_map(|s| s.trim().parse::<i64>().ok()) {
                let t = Instant::now();
                let (places, pairs) = scan(seed, &o, &mut sc);
                let tops: Vec<String> = sc.islands.iter().take(3).map(|i| format!("{:.3}m at {} {}", i.area() as f64 / 1e6, i.at[0], i.at[1])).collect();
                println!("seed {seed}: {:.3} s, {pairs} pairs, {places} places; {}", t.elapsed().as_secs_f64(), tops.join(", "));
            }
        }
        Some("island") => {
            let mut w = World::default();
            w.seed(arg(&args, "--seed", 0i64));
            let i = island(&w, arg(&args, "--x", 0), arg(&args, "--z", 0), 64, u64::MAX, &mut Flood::default()).expect("no mushroom cell within 256 blocks");
            print!("{}", line(arg(&args, "--seed", 0i64), &i));
        }
        Some("scan") => {
            let (base, worlds, step): (i64, i64, i64) = (arg(&args, "--base", 1), arg(&args, "--worlds", 1000), arg(&args, "--step", 1));
            let threads: usize = arg(&args, "--threads", std::thread::available_parallelism().map_or(8, |n| n.get()));
            let (out, min_area): (String, u64) = (arg(&args, "--out", String::from("mushroom.tsv")), arg(&args, "--min-area", 2_000_000));
            let progress = format!("{out}.progress");
            let done: std::collections::HashSet<i64> = std::fs::read_to_string(&progress).unwrap_or_default().lines().filter_map(|l| l.split('\t').next()?.parse().ok()).collect();
            let todo: Vec<i64> = (0..worlds).map(|i| base + i * step).filter(|s| !done.contains(s)).collect();
            eprintln!("{} worlds to scan ({} done before), {threads} threads", todo.len(), done.len());
            let open = |f: &str| Mutex::new(std::fs::OpenOptions::new().create(true).append(true).open(f).unwrap());
            let (out_f, prog_f) = (open(&out), open(&progress));
            let (next, count, best) = (AtomicUsize::new(0), AtomicUsize::new(0), Mutex::new((0u64, String::new())));
            let t0 = Instant::now();
            std::thread::scope(|s| {
                for _ in 0..threads {
                    s.spawn(|| {
                        let mut sc = Scratch::default();
                        let (mut lines, mut prog) = (String::new(), String::new());
                        while let Some(&seed) = todo.get(next.fetch_add(1, Ordering::Relaxed)) {
                            let t = Instant::now();
                            scan(seed, &o, &mut sc);
                            lines.clear();
                            prog.clear();
                            for i in sc.islands.iter().filter(|i| i.area() >= min_area) {
                                lines.push_str(&line(seed, i));
                            }
                            let top = sc.islands.first().map_or(0, |i| i.area());
                            prog.push_str(&format!("{seed}\t{top}\t{}\t{:.2}\n", sc.islands.len(), t.elapsed().as_secs_f64()));
                            if !lines.is_empty() {
                                out_f.lock().unwrap().write_all(lines.as_bytes()).unwrap();
                            }
                            prog_f.lock().unwrap().write_all(prog.as_bytes()).unwrap();
                            if let Some(i) = sc.islands.first() {
                                let mut b = best.lock().unwrap();
                                if i.area() > b.0 {
                                    *b = (i.area(), format!("seed {seed}: {:.3}m at {} {}", i.area() as f64 / 1e6, i.at[0], i.at[1]));
                                    eprintln!("new best {}", b.1);
                                }
                            }
                            let n = count.fetch_add(1, Ordering::Relaxed) + 1;
                            if n % 1000 == 0 {
                                let h = t0.elapsed().as_secs_f64() / 3600.0;
                                eprintln!("{n} worlds in {h:.2} h ({:.0} worlds/hour); best {}", n as f64 / h, best.lock().unwrap().1);
                            }
                        }
                    });
                }
            });
            println!("done: {} worlds; best {}", count.load(Ordering::Relaxed), best.lock().unwrap().1);
        }
        _ => eprintln!("usage: mushroom scan|world|island (see the source's header)"),
    }
}
