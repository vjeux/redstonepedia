//! The official server's own count of a candidate (`seedfind verify`): the unmodified 26.3 jar
//! generates the area exactly as `mctas terrain gen` does (RCON, the chunks forceloaded to FULL
//! with their neighbours, saved), then the saved chunks are read back (`terrain::region`) and
//! the lava is flood-filled (6-connected: a lava block touches lava through a face).
//!
//! Lava sources (`level=0`) and flowing lava are counted apart; the headline number is sources.

use anyhow::{Result, bail};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use terrain::region;
use terrain::worldgen::{self, GenOpts};

pub const MIN_Y: i32 = -64;
pub const HEIGHT: i32 = 384;

/// Generate the chunks within `half` blocks of (x, z) (plus one ring) and keep the world in
/// `keep`; returns its overworld folder.
pub fn generate_area(version: &str, seed: i64, x: i32, z: i32, half: i32, keep: &Path, processors: u32) -> Result<PathBuf> {
    let o = GenOpts {
        version: version.to_string(),
        seed,
        center: [x, z],
        // a small kept box (its .mcterrain assembly stays cheap) and the area as the margin:
        // every margin chunk is forceloaded and waited for at FULL too
        radius: 8,
        margin_chunks: (half + 15) / 16 + 1,
        days: 0,
        keep: false,
        processors,
    };
    worldgen::generate(&o, Some(keep))?;
    let modern = keep.join("dimensions").join("minecraft").join("overworld");
    Ok(if modern.exists() { modern } else { keep.to_path_buf() })
}

#[derive(Clone, Debug, Default)]
pub struct LavaBody {
    pub sources: u64,
    pub flowing: u64,
    /// distinct (x, z) columns holding any of its lava
    pub columns: u64,
    pub min: [i32; 3],
    pub max: [i32; 3],
    pub touches_edge: bool,
    /// one of its source blocks (a /tp target)
    pub at: [i32; 3],
    /// sources per y, from the box's lowest y up
    pub per_y: Vec<u64>,
}

/// Every 6-connected lava body inside the block box [x0, x1] x [y0, y1] x [z0, z1], largest
/// (by sources) first.
pub fn lava_bodies(dim: &Path, x0: i32, x1: i32, y0: i32, y1: i32, z0: i32, z1: i32) -> Result<Vec<LavaBody>> {
    if x1 < x0 || y1 < y0 || z1 < z0 {
        bail!("empty box");
    }
    let (nx, ny, nz) = ((x1 - x0 + 1) as usize, (y1 - y0 + 1) as usize, (z1 - z0 + 1) as usize);
    // 0 = not lava, 1 = flowing, 2 = source
    let mut cell = vec![0u8; nx * ny * nz];
    let idx = |x: usize, y: usize, z: usize| (x * nz + z) * ny + y;
    let mut cache = HashMap::new();
    let mut missing = 0;
    for cx in x0.div_euclid(16)..=x1.div_euclid(16) {
        for cz in z0.div_euclid(16)..=z1.div_euclid(16) {
            let Some(ch) = region::read_chunk(dim, cx, cz, &mut cache, HEIGHT)? else {
                missing += 1;
                continue;
            };
            if ch.status != "minecraft:full" {
                missing += 1;
            }
            for bx in (cx * 16).max(x0)..=(cx * 16 + 15).min(x1) {
                for bz in (cz * 16).max(z0)..=(cz * 16 + 15).min(z1) {
                    for by in y0..=y1 {
                        let s = ch.state(bx, by, bz);
                        if let Some(rest) = s.strip_prefix("minecraft:lava") {
                            let v = if rest.is_empty() || rest.contains("level=0]") || rest.contains("level=0,") { 2 } else { 1 };
                            cell[idx((bx - x0) as usize, (by - y0) as usize, (bz - z0) as usize)] = v;
                        }
                    }
                }
            }
        }
    }
    if missing > 0 {
        bail!("{missing} chunks of the box are not generated (FULL) in {}", dim.display());
    }
    Ok(flood(&cell, [nx, ny, nz], [x0, y0, z0]))
}

/// The lava bodies the exact port of the game's noise fill (`worldgen26`: final density and
/// aquifers, before carvers and features) puts in the box: every lava block is a source.
pub fn exact_bodies(seed: i64, x0: i32, x1: i32, y0: i32, y1: i32, z0: i32, z1: i32, threads: usize) -> Result<Vec<LavaBody>> {
    let wg = worldgen26::WorldGen::new(seed)?;
    let bbox = worldgen26::BlockBox::new(x0, y0, z0, x1, y1, z1);
    let fill = wg.fill(bbox, false, threads);
    let (nx, ny, nz) = (bbox.size_x(), bbox.size_y(), bbox.size_z());
    let mut cell = vec![0u8; nx * ny * nz];
    // the fill is (y, z, x)-major; the flood is (x, z, y)-major
    for y in 0..ny {
        for z in 0..nz {
            let row = &fill.blocks[(y * nz + z) * nx..(y * nz + z + 1) * nx];
            for (x, &b) in row.iter().enumerate() {
                if b == worldgen26::Block::Lava as u8 {
                    cell[(x * nz + z) * ny + y] = 2;
                }
            }
        }
    }
    Ok(flood(&cell, [nx, ny, nz], [x0, y0, z0]))
}

/// 6-connected bodies of `cell` (0 none, 1 flowing lava, 2 source; (x, z, y)-major), largest
/// (by sources) first; bodies under 64 blocks are dropped.
pub fn flood(cell: &[u8], n: [usize; 3], origin: [i32; 3]) -> Vec<LavaBody> {
    let [nx, ny, nz] = n;
    let [x0, y0, z0] = origin;
    let idx = |x: usize, y: usize, z: usize| (x * nz + z) * ny + y;
    let mut seen = vec![false; cell.len()];
    let mut stack = Vec::new();
    let mut out = Vec::new();
    let mut cols = Vec::new();
    for x in 0..nx {
        for z in 0..nz {
            for y in 0..ny {
                let s = idx(x, y, z);
                if cell[s] == 0 || seen[s] {
                    continue;
                }
                let mut b = LavaBody { min: [i32::MAX; 3], max: [i32::MIN; 3], ..Default::default() };
                cols.clear();
                seen[s] = true;
                stack.push((x, y, z));
                while let Some((px, py, pz)) = stack.pop() {
                    let c = cell[idx(px, py, pz)];
                    let w = [px as i32 + x0, py as i32 + y0, pz as i32 + z0];
                    if c == 2 {
                        b.sources += 1;
                        b.at = w;
                        if b.per_y.is_empty() {
                            b.per_y = vec![0; ny];
                        }
                        b.per_y[py] += 1;
                    } else {
                        b.flowing += 1;
                    }
                    cols.push((px * nz + pz) as u32);
                    for a in 0..3 {
                        b.min[a] = b.min[a].min(w[a]);
                        b.max[a] = b.max[a].max(w[a]);
                    }
                    if px == 0 || pz == 0 || px == nx - 1 || pz == nz - 1 {
                        b.touches_edge = true;
                    }
                    let mut visit = |qx: usize, qy: usize, qz: usize| {
                        let q = idx(qx, qy, qz);
                        if cell[q] != 0 && !seen[q] {
                            seen[q] = true;
                            stack.push((qx, qy, qz));
                        }
                    };
                    if px > 0 {
                        visit(px - 1, py, pz);
                    }
                    if px + 1 < nx {
                        visit(px + 1, py, pz);
                    }
                    if py > 0 {
                        visit(px, py - 1, pz);
                    }
                    if py + 1 < ny {
                        visit(px, py + 1, pz);
                    }
                    if pz > 0 {
                        visit(px, py, pz - 1);
                    }
                    if pz + 1 < nz {
                        visit(px, py, pz + 1);
                    }
                }
                cols.sort_unstable();
                cols.dedup();
                b.columns = cols.len() as u64;
                if b.sources + b.flowing >= 64 {
                    out.push(b);
                }
            }
        }
    }
    out.sort_by(|a, b| b.sources.cmp(&a.sources));
    out
}
