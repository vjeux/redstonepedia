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

/// The highest non-air block of each column of the box, highest first, at most `n`:
/// (x, y, z, block state).
pub fn highest_blocks(dim: &Path, x0: i32, x1: i32, z0: i32, z1: i32, n: usize) -> Result<Vec<(i32, i32, i32, String)>> {
    let air = |s: &str| s == "minecraft:air" || s == "minecraft:cave_air" || s == "minecraft:void_air";
    let mut cache = HashMap::new();
    let mut all = Vec::new();
    for cx in x0.div_euclid(16)..=x1.div_euclid(16) {
        for cz in z0.div_euclid(16)..=z1.div_euclid(16) {
            let Some(ch) = region::read_chunk(dim, cx, cz, &mut cache, HEIGHT)? else { continue };
            for bx in (cx * 16).max(x0)..=(cx * 16 + 15).min(x1) {
                for bz in (cz * 16).max(z0)..=(cz * 16 + 15).min(z1) {
                    if let Some(y) = (MIN_Y..MIN_Y + HEIGHT).rev().find(|&y| !air(ch.state(bx, y, bz))) {
                        all.push((bx, y, bz, ch.state(bx, y, bz).to_string()));
                    }
                }
            }
        }
    }
    all.sort_by(|a, b| b.1.cmp(&a.1).then((a.0, a.2).cmp(&(b.0, b.2))));
    all.truncate(n);
    Ok(all)
}

/// The structure starts saved in the box's chunks: id, start chunk and bounding box.
pub fn structures_in(dim: &Path, x0: i32, x1: i32, z0: i32, z1: i32) -> Result<Vec<String>> {
    let mut cache = HashMap::new();
    let mut out = Vec::new();
    for cx in x0.div_euclid(16)..=x1.div_euclid(16) {
        for cz in z0.div_euclid(16)..=z1.div_euclid(16) {
            let Some(ch) = region::read_chunk(dim, cx, cz, &mut cache, HEIGHT)? else { continue };
            for s in &ch.structures {
                out.push(format!("{} (chunk {cx} {cz}): x {}..{} y {}..{} z {}..{}", s.id, s.min[0], s.max[0], s.min[1], s.max[1], s.min[2], s.max[2]));
            }
        }
    }
    Ok(out)
}

/// The largest axis-aligned squares of columns holding lava (source or flowing) in the box, one per
/// height y in [y0, y1]: (y, side, min x, min z), the largest first.
pub fn lava_squares(dim: &Path, x0: i32, x1: i32, y0: i32, y1: i32, z0: i32, z1: i32) -> Result<Vec<(i32, u32, i32, i32)>> {
    let (nx, nz, ny) = ((x1 - x0 + 1) as usize, (z1 - z0 + 1) as usize, (y1 - y0 + 1) as usize);
    let mut lava = vec![false; ny * nx * nz];
    let mut cache = HashMap::new();
    for cx in x0.div_euclid(16)..=x1.div_euclid(16) {
        for cz in z0.div_euclid(16)..=z1.div_euclid(16) {
            let Some(ch) = region::read_chunk(dim, cx, cz, &mut cache, HEIGHT)? else { continue };
            for bx in (cx * 16).max(x0)..=(cx * 16 + 15).min(x1) {
                for bz in (cz * 16).max(z0)..=(cz * 16 + 15).min(z1) {
                    for by in y0..=y1 {
                        if ch.state(bx, by, bz).starts_with("minecraft:lava") {
                            lava[((by - y0) as usize * nz + (bz - z0) as usize) * nx + (bx - x0) as usize] = true;
                        }
                    }
                }
            }
        }
    }
    let mut out = Vec::new();
    let mut side = vec![0u32; nx * nz];
    for iy in 0..ny {
        let l = &lava[iy * nx * nz..(iy + 1) * nx * nz];
        let mut best = (0u32, 0i32, 0i32);
        for z in 0..nz {
            for x in 0..nx {
                let i = z * nx + x;
                side[i] = if !l[i] {
                    0
                } else if x == 0 || z == 0 {
                    1
                } else {
                    1 + side[i - 1].min(side[i - nx]).min(side[i - nx - 1])
                };
                if side[i] > best.0 {
                    best = (side[i], x0 + x as i32 + 1 - side[i] as i32, z0 + z as i32 + 1 - side[i] as i32);
                }
            }
        }
        out.push((y0 + iy as i32, best.0, best.1, best.2));
    }
    out.sort_by(|a, b| b.1.cmp(&a.1));
    Ok(out)
}

/// The lava body holding block `at` in the box: its columns' farthest pair (the body's length
/// as a straight line between two of its lava columns: the diameter of their convex hull, by
/// rotating calipers), with the two columns.
#[allow(clippy::too_many_arguments)]
pub fn body_diameter(dim: &Path, x0: i32, x1: i32, y0: i32, y1: i32, z0: i32, z1: i32, at: [i32; 3]) -> Result<(f64, [i32; 2], [i32; 2])> {
    let (nx, ny, nz) = ((x1 - x0 + 1) as usize, (y1 - y0 + 1) as usize, (z1 - z0 + 1) as usize);
    let idx = |x: usize, y: usize, z: usize| (y * nz + z) * nx + x;
    let mut lava = vec![false; nx * ny * nz];
    let mut cache = HashMap::new();
    for cx in x0.div_euclid(16)..=x1.div_euclid(16) {
        for cz in z0.div_euclid(16)..=z1.div_euclid(16) {
            let Some(ch) = region::read_chunk(dim, cx, cz, &mut cache, HEIGHT)? else { continue };
            for bx in (cx * 16).max(x0)..=(cx * 16 + 15).min(x1) {
                for bz in (cz * 16).max(z0)..=(cz * 16 + 15).min(z1) {
                    for by in y0..=y1 {
                        if ch.state(bx, by, bz).starts_with("minecraft:lava") {
                            lava[idx((bx - x0) as usize, (by - y0) as usize, (bz - z0) as usize)] = true;
                        }
                    }
                }
            }
        }
    }
    let s = idx((at[0] - x0) as usize, (at[1] - y0) as usize, (at[2] - z0) as usize);
    if !lava[s] {
        bail!("no lava at {at:?}");
    }
    let mut column = vec![false; nx * nz];
    let mut seen = vec![false; lava.len()];
    let mut stack = vec![s];
    seen[s] = true;
    while let Some(i) = stack.pop() {
        let x = i % nx;
        let z = (i / nx) % nz;
        let y = i / (nx * nz);
        column[z * nx + x] = true;
        let mut push = |j: usize| {
            if lava[j] && !seen[j] {
                seen[j] = true;
                stack.push(j);
            }
        };
        if x > 0 {
            push(i - 1);
        }
        if x + 1 < nx {
            push(i + 1);
        }
        if z > 0 {
            push(i - nx);
        }
        if z + 1 < nz {
            push(i + nx);
        }
        if y > 0 {
            push(i - nx * nz);
        }
        if y + 1 < ny {
            push(i + nx * nz);
        }
    }
    // the convex hull of the columns (monotone chain), then the farthest pair on it
    let mut pts: Vec<(i64, i64)> = (0..nx * nz).filter(|&i| column[i]).map(|i| ((i % nx) as i64, (i / nx) as i64)).collect();
    pts.sort();
    let cross = |o: (i64, i64), a: (i64, i64), b: (i64, i64)| (a.0 - o.0) * (b.1 - o.1) - (a.1 - o.1) * (b.0 - o.0);
    let mut hull: Vec<(i64, i64)> = Vec::new();
    for pass in 0..2 {
        let start = hull.len();
        let iter: Box<dyn Iterator<Item = &(i64, i64)>> = if pass == 0 { Box::new(pts.iter()) } else { Box::new(pts.iter().rev()) };
        for &p in iter {
            while hull.len() >= start + 2 && cross(hull[hull.len() - 2], hull[hull.len() - 1], p) <= 0 {
                hull.pop();
            }
            hull.push(p);
        }
        hull.pop();
    }
    let mut best = (0i64, (0, 0), (0, 0));
    for i in 0..hull.len() {
        for j in i + 1..hull.len() {
            let (a, b) = (hull[i], hull[j]);
            let d = (a.0 - b.0).pow(2) + (a.1 - b.1).pow(2);
            if d > best.0 {
                best = (d, a, b);
            }
        }
    }
    let (_, a, b) = best;
    Ok(((best.0 as f64).sqrt(), [x0 + a.0 as i32, z0 + a.1 as i32], [x0 + b.0 as i32, z0 + b.1 as i32]))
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
