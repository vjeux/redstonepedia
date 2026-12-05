//! `mushroom-deploy --fleet F --workspace W --copy 'PROGRAM ... {src} {node}:{path}' [--state
//! deploy-state] [--baseline BIN] [--base 135200000001] [--worlds 20000000000]`: a new finder
//! build onto the search boxes in one command (docs/tools.md). It is a binary of its own so that
//! `mushroom`, the search the boxes run, never spawns a process: std's spawn code binds glibc
//! 2.39's pidfd_spawnp, and a box with an older glibc (the A100 devvms: 2.34) refuses to load any
//! binary that names it.

use std::io::Write;
use std::time::Instant;

fn arg<T: std::str::FromStr>(args: &[String], name: &str, default: T) -> T {
    match args.iter().position(|a| a == name) {
        Some(i) => args.get(i + 1).and_then(|v| v.parse().ok()).unwrap_or_else(|| panic!("{name} needs a value")),
        None => default,
    }
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let s = |k: &str| arg(&args, k, String::new());
    let (fleet, workspace, copy) = (s("--fleet"), s("--workspace"), s("--copy"));
    assert!(!fleet.is_empty() && !workspace.is_empty() && !copy.is_empty(), "mushroom-deploy needs --fleet, --workspace and --copy");
    let state = arg(&args, "--state", String::from("deploy-state"));
    deploy(&fleet, &workspace, &state, &s("--baseline"), &copy, arg(&args, "--base", 135_200_000_001i64), arg(&args, "--worlds", 20_000_000_000u64));
}

/// Builds the finder in `workspace` once per target CPU the fleet file names (lines: node,
/// target CPU, path, tab-separated; # comments), checks every build against `baseline`
/// (identical stage counts on seeds base..base + worlds, and the speed of each, here), then
/// copies each node its CPU's build to its path with `copy` (its {src}, {node}, {path} replaced;
/// split on spaces, no shell), all nodes at once. The first build becomes the next baseline
/// (`state`/current) and the deploy a line of `state`/deploys.tsv.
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

#[cfg(test)]
mod tests {
    use super::*;

    /// A stage table's (stage, inputs, outputs), as `deploy` compares them.
    #[test]
    fn stage_lines_read_the_table() {
        let t = "filter_seeds         -    523.001 ms |  46.000 % |      20000000000 ->      3181137 |       38.24 Gips |  0.000 ops\n\
                 junk line\n\
                 total                -    999.081 ms |   0.000 % |                5 ->            1 |                  |   5.005  ips\n";
        assert_eq!(stage_lines(t), vec![("filter_seeds".to_string(), 20_000_000_000, 3_181_137), ("total".to_string(), 5, 1)]);
    }
}
