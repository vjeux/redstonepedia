//! The game side of the validation: the Java harness (`java/.../FillHarness.java`, embedded)
//! compiled against the 26.3 server with the JDK's own `javac` (cached by a hash of its source)
//! and run with the server's `java`; its fill compared block by block with this port's.

use anyhow::{Context, Result, bail};
use mctas::setup::{self, ServerInstall};
use mctas::{net, paths};
use std::path::{Path, PathBuf};
use std::process::Command;
use worldgen26::WorldGen;

const SOURCE: (&str, &str) = ("dev/vjeux/mctas/worldgen26/FillHarness.java", include_str!("../java/dev/vjeux/mctas/worldgen26/FillHarness.java"));
const MAIN_CLASS: &str = "dev.vjeux.mctas.worldgen26.FillHarness";
const VERSION: &str = "26.3";

fn classpath(install: &ServerInstall, classes: Option<&Path>) -> String {
    let sep = if cfg!(windows) { ";" } else { ":" };
    let mut parts = Vec::new();
    if let Some(c) = classes {
        parts.push(c.display().to_string());
    }
    parts.push(install.server_jar.display().to_string());
    parts.push(install.libs_dir.join("*").display().to_string());
    parts.join(sep)
}

/// The harness compiled against the server (cached by a hash of its source).
fn compile() -> Result<(ServerInstall, PathBuf)> {
    let install = setup::install_server(VERSION)?;
    let (name, text) = SOURCE;
    let hash = &net::sha256_hex(format!("{VERSION}{name}{text}").as_bytes())[..12];
    let dir = paths::version_dir(VERSION).join(format!("worldgen26-harness-{hash}"));
    let classes = dir.join("classes");
    if dir.join(".built").exists() {
        return Ok((install, classes));
    }
    let tmp = paths::version_dir(VERSION).join(format!("worldgen26-harness-{hash}.tmp-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    let src = tmp.join("src").join(name);
    std::fs::create_dir_all(src.parent().unwrap())?;
    std::fs::write(&src, text)?;
    std::fs::create_dir_all(tmp.join("classes"))?;
    let javac = setup::javac_for(&install.java);
    let major = setup::required_java(VERSION)?;
    let out = Command::new(&javac)
        .args(["--release", &major.to_string(), "-nowarn", "-encoding", "UTF-8", "-cp", &classpath(&install, None), "-d"])
        .arg(tmp.join("classes"))
        .arg(&src)
        .output()
        .with_context(|| format!("running {}", javac.display()))?;
    if !out.status.success() {
        let _ = std::fs::remove_dir_all(&tmp);
        bail!("javac (the worldgen26 harness) failed:\n{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    }
    std::fs::write(tmp.join(".built"), b"ok")?;
    if std::fs::rename(&tmp, &dir).is_err() {
        let _ = std::fs::remove_dir_all(&tmp);
        if !dir.join(".built").exists() {
            bail!("could not move the harness into {}", dir.display());
        }
    }
    Ok((install, classes))
}

/// Runs the harness with `args` in a fresh run folder; returns its stdout and the folder.
pub fn run(args: &[String]) -> Result<(String, PathBuf)> {
    let (install, classes) = compile()?;
    let dir = paths::run_dir().join(format!("worldgen26-{}-{}", std::process::id(), std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)?.as_nanos()));
    std::fs::create_dir_all(&dir)?;
    let out = Command::new(&install.java)
        .args(["-Xmx8g", "-XX:+UseParallelGC", "-XX:ParallelGCThreads=4", "-XX:CICompilerCount=4", "--enable-native-access=ALL-UNNAMED", "-cp", &classpath(&install, Some(&classes)), MAIN_CLASS])
        .args(args)
        .current_dir(&dir)
        .output()
        .with_context(|| format!("starting {}", install.java.display()))?;
    std::fs::write(dir.join("stderr.log"), &out.stderr)?;
    if !out.status.success() {
        bail!("the harness failed ({}): {}", out.status, String::from_utf8_lossy(&out.stderr).lines().rev().take(30).collect::<Vec<_>>().into_iter().rev().collect::<Vec<_>>().join("\n"));
    }
    Ok((String::from_utf8_lossy(&out.stdout).into_owned(), dir))
}

/// One chunk of the game's fill.
pub struct GameChunk {
    pub seed: i64,
    pub cx: i32,
    pub cz: i32,
    pub ymin: i32,
    pub ymax: i32,
    pub blocks: Vec<u8>,
    pub density: Vec<f32>,
}

/// The game's fill of `chunks` of `seed`, y in [ymin, ymax].
pub fn game_fill(jobs: &[(i64, i32, i32)], ymin: i32, ymax: i32) -> Result<Vec<GameChunk>> {
    let dir = paths::run_dir().join(format!("worldgen26-jobs-{}", std::process::id()));
    std::fs::create_dir_all(&dir)?;
    let jobs_file = dir.join("jobs.txt");
    let out_file = dir.join("fill.bin");
    let text: String = jobs.iter().map(|(s, x, z)| format!("{s} {x} {z} {ymin} {ymax}\n")).collect();
    std::fs::write(&jobs_file, text)?;
    let (stdout, run_dir) = run(&["fill".to_string(), jobs_file.display().to_string(), out_file.display().to_string()])?;
    eprint!("{stdout}");
    let data = std::fs::read(&out_file)?;
    let _ = std::fs::remove_dir_all(&run_dir);
    let _ = std::fs::remove_dir_all(&dir);
    parse_game_fill(&data)
}

/// The harness's `fill` output, read back.
pub fn parse_game_fill(data: &[u8]) -> Result<Vec<GameChunk>> {
    fn take<'a>(data: &'a [u8], p: &mut usize, n: usize) -> Result<&'a [u8]> {
        if *p + n > data.len() {
            bail!("short harness output");
        }
        let s = &data[*p..*p + n];
        *p += n;
        Ok(s)
    }
    let mut p = 0usize;
    let mut out = Vec::new();
    while p < data.len() {
        let seed = i64::from_be_bytes(take(data, &mut p, 8)?.try_into()?);
        let cx = i32::from_be_bytes(take(data, &mut p, 4)?.try_into()?);
        let cz = i32::from_be_bytes(take(data, &mut p, 4)?.try_into()?);
        let y0 = i32::from_be_bytes(take(data, &mut p, 4)?.try_into()?);
        let y1 = i32::from_be_bytes(take(data, &mut p, 4)?.try_into()?);
        let n = ((y1 - y0 + 1) * 256) as usize;
        let blocks = take(data, &mut p, n)?.to_vec();
        let density = take(data, &mut p, 4 * n)?.chunks(4).map(|c| f32::from_bits(u32::from_be_bytes(c.try_into().unwrap()))).collect();
        out.push(GameChunk { seed, cx, cz, ymin: y0, ymax: y1, blocks, density });
    }
    Ok(out)
}

/// The game's fill of the jobs, from `saved` when it exists (else from a harness run, then saved
/// there when a path is given).
pub fn game_fill_cached(jobs: &[(i64, i32, i32)], ymin: i32, ymax: i32, saved: Option<&Path>) -> Result<Vec<GameChunk>> {
    if let Some(path) = saved
        && path.exists()
    {
        let game = parse_game_fill(&std::fs::read(path)?)?;
        let same = game.len() == jobs.len() && game.iter().zip(jobs).all(|(g, (s, x, z))| g.seed == *s && g.cx == *x && g.cz == *z && g.ymin == ymin && g.ymax == ymax);
        if !same {
            bail!("{} holds another fill (other chunks or heights)", path.display());
        }
        eprintln!("the game's fill from {}", path.display());
        return Ok(game);
    }
    let game = game_fill(jobs, ymin, ymax)?;
    if let Some(path) = saved {
        let mut bytes = Vec::new();
        for g in &game {
            bytes.extend_from_slice(&g.seed.to_be_bytes());
            for v in [g.cx, g.cz, g.ymin, g.ymax] {
                bytes.extend_from_slice(&v.to_be_bytes());
            }
            bytes.extend_from_slice(&g.blocks);
            for d in &g.density {
                bytes.extend_from_slice(&d.to_bits().to_be_bytes());
            }
        }
        std::fs::write(path, bytes)?;
        eprintln!("saved the game's fill to {}", path.display());
    }
    Ok(game)
}

/// FNV-1a over bytes (the unit test's digests of whole chunks).
pub fn fnv64(bytes: impl Iterator<Item = u8>) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in bytes {
        h ^= b as u64;
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    h
}

/// Rust literals for the unit test from a saved game fill: per chosen chunk its digests (blocks,
/// density bits) and a few blocks of each kind with their density bits.
pub fn known(path: &Path, picks: &[usize]) -> Result<()> {
    let game = parse_game_fill(&std::fs::read(path)?)?;
    for &i in picks {
        let g = game.get(i).with_context(|| format!("no chunk {i} in {}", path.display()))?;
        let blocks_digest = fnv64(g.blocks.iter().copied());
        let density_digest = fnv64(g.density.iter().flat_map(|d| d.to_bits().to_le_bytes()));
        println!("    GameChunk {{ seed: {}, cx: {}, cz: {}, ymin: {}, ymax: {}, blocks: 0x{blocks_digest:016x}, density: 0x{density_digest:016x} }},", g.seed, g.cx, g.cz, g.ymin, g.ymax);
        let mut found = [0usize; 4];
        for y in (g.ymin..=g.ymax).rev() {
            for lz in 0..16 {
                for lx in 0..16 {
                    let k = (((y - g.ymin) * 16 + lz) * 16 + lx) as usize;
                    let b = g.blocks[k] as usize & 3;
                    // lava above the global lava's top: the aquifers' own
                    if found[b] < 2 && (b != 3 || y >= -54) && (lx + lz + y).rem_euclid(5) == 0 {
                        found[b] += 1;
                        println!("    KnownBlock {{ seed: {}, x: {}, y: {y}, z: {}, block: {b}, density: 0x{:08x} }},", g.seed, g.cx * 16 + lx, g.cz * 16 + lz, g.density[k].to_bits());
                    }
                }
            }
        }
    }
    Ok(())
}

/// The game's fill vs this port's on `chunks` of `seed`: differing blocks and densities.
pub fn validate(seed: i64, chunks: &[(i32, i32)], ymin: i32, ymax: i32, show_densities: bool, threads: usize, saved: Option<&Path>) -> Result<()> {
    let jobs: Vec<(i64, i32, i32)> = chunks.iter().map(|(x, z)| (seed, *x, *z)).collect();
    let t0 = std::time::Instant::now();
    let game = game_fill_cached(&jobs, ymin, ymax, saved)?;
    let t1 = std::time::Instant::now();
    let wg = WorldGen::new(seed)?;
    let next = std::sync::atomic::AtomicUsize::new(0);
    let results: Vec<std::sync::Mutex<Option<worldgen26::ChunkFill>>> = game.iter().map(|_| std::sync::Mutex::new(None)).collect();
    std::thread::scope(|s| {
        for _ in 0..threads.max(1) {
            s.spawn(|| {
                loop {
                    let i = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    if i >= game.len() {
                        break;
                    }
                    let g = &game[i];
                    *results[i].lock().unwrap() = Some(wg.fill_chunk(g.cx, g.cz, g.ymin, g.ymax));
                }
            });
        }
    });
    let t2 = std::time::Instant::now();
    let (mut total, mut block_diff, mut dens_diff, mut dens_bits_diff) = (0usize, 0usize, 0usize, 0usize);
    let mut pairs = [[0usize; 4]; 4];
    let mut counts = [0usize; 4];
    let mut aquifer_lava = 0usize;
    let mut shown = 0;
    for (g, r) in game.iter().zip(&results) {
        let r = r.lock().unwrap();
        let r = r.as_ref().unwrap();
        for y in g.ymin..=g.ymax {
            for lz in 0..16 {
                for lx in 0..16 {
                    let k = (((y - g.ymin) * 16 + lz) * 16 + lx) as usize;
                    let kr = r.index(lx, y, lz);
                    let (gb, rb) = (g.blocks[k], r.blocks[kr]);
                    let (gd, rd) = (g.density[k], r.density[kr]);
                    total += 1;
                    counts[gb as usize & 3] += 1;
                    if gb == 3 && y >= -54 {
                        aquifer_lava += 1;
                    }
                    if gb != rb {
                        block_diff += 1;
                        pairs[gb as usize & 3][rb as usize & 3] += 1;
                    }
                    if gd != rd {
                        dens_diff += 1;
                    }
                    if gd.to_bits() != rd.to_bits() {
                        dens_bits_diff += 1;
                    }
                    if (gb != rb || (show_densities && gd != rd)) && shown < 20 {
                        shown += 1;
                        println!(
                            "  diff at {} {} {}: game {} {:e} ({:08x}) port {} {:e} ({:08x})",
                            g.cx * 16 + lx,
                            y,
                            g.cz * 16 + lz,
                            gb,
                            gd,
                            gd.to_bits(),
                            rb,
                            rd,
                            rd.to_bits()
                        );
                    }
                }
            }
        }
    }
    println!(
        "seed {seed}: {} chunks, y {ymin}..{ymax}, {total} blocks (game: air {} solid {} water {} lava {}, of which aquifer lava at y >= -54: {aquifer_lava}): {block_diff} blocks differ, {dens_diff} densities differ ({dens_bits_diff} by bits); game {:.1} s, port {:.2} s",
        game.len(),
        counts[0],
        counts[1],
        counts[2],
        counts[3],
        (t1 - t0).as_secs_f64(),
        (t2 - t1).as_secs_f64()
    );
    if block_diff > 0 {
        println!("  game -> port (0 air, 1 solid, 2 water, 3 lava): {pairs:?}");
    }
    Ok(())
}
