//! `worldgen26`: the bundled data, the game harness, validation and timing.

use anyhow::{Context, Result, bail};
use std::path::PathBuf;

mod harness;

fn usage() -> ! {
    eprintln!(
        "usage:
  worldgen26 extract-data [--jar PATH] [--out PATH]   write data/worldgen-26.3.json from the server jar
  worldgen26 validate --seed S --chunk CX,CZ [--radius R] [--ymin Y] [--ymax Y] [--densities] [--game-file PATH]
                                                     the game's fill of (2R)^2 chunks vs this port (the game's
                                                     fill read from / saved to PATH)
  worldgen26 bench --seed S [--x X --z Z] [--size N] [--ymin Y] [--ymax Y] [--threads T]
  worldgen26 dump --seed S --chunk CX,CZ [--ymin Y] [--ymax Y]   this port's blocks of one chunk
  worldgen26 known --game-file PATH --chunks I,J..   unit-test literals (digests, sample blocks) of saved chunks"
    );
    std::process::exit(2)
}

struct Args {
    rest: Vec<String>,
}

impl Args {
    fn take(&mut self, key: &str) -> Option<String> {
        let i = self.rest.iter().position(|a| a == key)?;
        if i + 1 >= self.rest.len() {
            return None;
        }
        let v = self.rest.remove(i + 1);
        self.rest.remove(i);
        Some(v)
    }

    fn flag(&mut self, key: &str) -> bool {
        match self.rest.iter().position(|a| a == key) {
            Some(i) => {
                self.rest.remove(i);
                true
            }
            None => false,
        }
    }

    fn num<T: std::str::FromStr>(&mut self, key: &str, default: Option<T>) -> Result<T> {
        match self.take(key) {
            Some(v) => v.parse::<T>().map_err(|_| anyhow::anyhow!("bad {key} {v}")),
            None => default.with_context(|| format!("{key} is required")),
        }
    }

    fn pair(&mut self, key: &str) -> Result<Option<(i32, i32)>> {
        let Some(v) = self.take(key) else { return Ok(None) };
        let (a, b) = v.split_once(',').with_context(|| format!("{key} wants A,B"))?;
        Ok(Some((a.trim().parse()?, b.trim().parse()?)))
    }
}

fn main() -> Result<()> {
    let mut all: Vec<String> = std::env::args().skip(1).collect();
    if all.is_empty() {
        usage();
    }
    let cmd = all.remove(0);
    let mut a = Args { rest: all };
    match cmd.as_str() {
        "extract-data" => {
            let jar = match a.take("--jar") {
                Some(p) => PathBuf::from(p),
                None => mctas::setup::install_server("26.3")?.server_jar,
            };
            let out = a.take("--out").map(PathBuf::from).unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("data/worldgen-26.3.json"));
            let text = worldgen26::data::bundle_from_jar(&jar)?;
            worldgen26::data::WorldData::parse(&text)?;
            std::fs::create_dir_all(out.parent().unwrap())?;
            std::fs::write(&out, &text)?;
            eprintln!("wrote {} ({} bytes)", out.display(), text.len());
        }
        "validate" => {
            let seed: i64 = a.num("--seed", None)?;
            let (cx, cz) = a.pair("--chunk")?.context("--chunk CX,CZ is required")?;
            let radius: i32 = a.num("--radius", Some(4))?;
            let ymin: i32 = a.num("--ymin", Some(-64))?;
            let ymax: i32 = a.num("--ymax", Some(0))?;
            let threads: usize = a.num("--threads", Some(32))?;
            let densities = a.flag("--densities");
            let saved = a.take("--game-file").map(PathBuf::from);
            let chunks: Vec<(i32, i32)> = (cz - radius..cz + radius).flat_map(|z| (cx - radius..cx + radius).map(move |x| (x, z))).collect();
            harness::validate(seed, &chunks, ymin, ymax, densities, threads, saved.as_deref())?;
        }
        "bench" => {
            let seed: i64 = a.num("--seed", None)?;
            let x: i32 = a.num("--x", Some(0))?;
            let z: i32 = a.num("--z", Some(0))?;
            let size: i32 = a.num("--size", Some(1024))?;
            let ymin: i32 = a.num("--ymin", Some(-64))?;
            let ymax: i32 = a.num("--ymax", Some(-1))?;
            let threads: usize = a.num("--threads", Some(64))?;
            let t0 = std::time::Instant::now();
            let wg = worldgen26::WorldGen::new(seed)?;
            let t1 = std::time::Instant::now();
            let bbox = worldgen26::BlockBox::new(x, ymin, z, x + size - 1, ymax, z + size - 1);
            let fill = wg.fill(bbox, false, threads);
            let t2 = std::time::Instant::now();
            let mut counts = [0usize; 4];
            for b in &fill.blocks {
                counts[*b as usize] += 1;
            }
            // lava the aquifers placed (the global lava ends below y -54)
            let mut aquifer_lava = 0usize;
            let mut first: Option<(i32, i32, i32)> = None;
            for y in bbox.min_y.max(-54)..=bbox.max_y {
                for z in bbox.min_z..=bbox.max_z {
                    for x in bbox.min_x..=bbox.max_x {
                        if fill.block(x, y, z) == worldgen26::Block::Lava {
                            aquifer_lava += 1;
                            first.get_or_insert((x, y, z));
                        }
                    }
                }
            }
            println!(
                "seed {seed} box x {}..{} y {}..{} z {}..{}: {} blocks in {:.3} s on {threads} threads (compile {:.3} s); air {} solid {} water {} lava {} (aquifer lava at y >= -54: {aquifer_lava}, first at {first:?})",
                bbox.min_x,
                bbox.max_x,
                bbox.min_y,
                bbox.max_y,
                bbox.min_z,
                bbox.max_z,
                fill.blocks.len(),
                (t2 - t1).as_secs_f64(),
                (t1 - t0).as_secs_f64(),
                counts[0],
                counts[1],
                counts[2],
                counts[3]
            );
        }
        "dump" => {
            let seed: i64 = a.num("--seed", None)?;
            let (cx, cz) = a.pair("--chunk")?.context("--chunk CX,CZ is required")?;
            let ymin: i32 = a.num("--ymin", Some(-64))?;
            let ymax: i32 = a.num("--ymax", Some(0))?;
            let wg = worldgen26::WorldGen::new(seed)?;
            let cf = wg.fill_chunk(cx, cz, ymin, ymax);
            for y in (ymin..=ymax).rev() {
                println!("y {y}");
                for lz in 0..16 {
                    let row: String = (0..16).map(|lx| ['.', '#', '~', '*'][cf.blocks[cf.index(lx, y, lz)] as usize]).collect();
                    println!("  {row}");
                }
            }
        }
        "known" => {
            let path = PathBuf::from(a.take("--game-file").context("--game-file is required")?);
            let picks: Vec<usize> = a.take("--chunks").context("--chunks I,J,.. is required")?.split(',').map(|s| s.trim().parse()).collect::<Result<_, _>>()?;
            harness::known(&path, &picks)?;
        }
        _ => usage(),
    }
    if !a.rest.is_empty() {
        bail!("unknown arguments: {:?}", a.rest);
    }
    Ok(())
}
