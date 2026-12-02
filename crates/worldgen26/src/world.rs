//! One world's terrain fill (`NoiseBasedChunkGenerator.doFill` per chunk, as `buildTerrain`
//! runs it on a fresh `NoiseChunk`) and box fills over many chunks on threads.

use crate::aquifer::{Aquifer, AquiferSamplers, Block};
use crate::data::WorldData;
use crate::rng::{PosFactory, Xoroshiro};
use crate::sampler::{Compiler, Ctx, Program, S};
use crate::volume::Volume;
use anyhow::Result;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

/// A world's compiled terrain (`RandomState` for one seed: the noises, the compiled final density
/// and aquifer functions, the aquifer's positional random).
pub struct WorldGen {
    pub seed: i64,
    pub prog: Program,
    pub final_density: S,
    pub aquifer: AquiferSamplers,
    pub aquifer_random: PosFactory,
    pub min_y: i32,
    pub height: i32,
}

/// A block box, inclusive bounds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BlockBox {
    pub min_x: i32,
    pub min_y: i32,
    pub min_z: i32,
    pub max_x: i32,
    pub max_y: i32,
    pub max_z: i32,
}

impl BlockBox {
    pub fn new(min_x: i32, min_y: i32, min_z: i32, max_x: i32, max_y: i32, max_z: i32) -> BlockBox {
        assert!(min_x <= max_x && min_y <= max_y && min_z <= max_z, "empty box");
        BlockBox { min_x, min_y, min_z, max_x, max_y, max_z }
    }

    pub fn size_x(&self) -> usize {
        (self.max_x - self.min_x + 1) as usize
    }
    pub fn size_y(&self) -> usize {
        (self.max_y - self.min_y + 1) as usize
    }
    pub fn size_z(&self) -> usize {
        (self.max_z - self.min_z + 1) as usize
    }
}

/// The fill of a box: per block its [`Block`] (as u8) and, when asked, its final density.
/// Index of block (x, y, z): `((y - min_y) * size_z + (z - min_z)) * size_x + (x - min_x)`.
pub struct Fill {
    pub bbox: BlockBox,
    pub blocks: Vec<u8>,
    /// Empty unless densities were asked for.
    pub density: Vec<f32>,
}

impl Fill {
    #[inline(always)]
    pub fn index(&self, x: i32, y: i32, z: i32) -> usize {
        let b = &self.bbox;
        (((y - b.min_y) as usize * b.size_z()) + (z - b.min_z) as usize) * b.size_x() + (x - b.min_x) as usize
    }

    pub fn block(&self, x: i32, y: i32, z: i32) -> Block {
        match self.blocks[self.index(x, y, z)] {
            0 => Block::Air,
            1 => Block::Solid,
            2 => Block::Water,
            _ => Block::Lava,
        }
    }
}

/// One chunk's fill: blocks and densities for y in [min_y, max_y] (indexed y, then z, then x).
pub struct ChunkFill {
    pub min_y: i32,
    pub max_y: i32,
    pub blocks: Vec<u8>,
    pub density: Vec<f32>,
}

impl ChunkFill {
    #[inline(always)]
    pub fn index(&self, lx: i32, y: i32, lz: i32) -> usize {
        (((y - self.min_y) * 16 + lz) * 16 + lx) as usize
    }
}

impl WorldGen {
    /// The overworld of `seed` from the bundled 26.3 data.
    pub fn new(seed: i64) -> Result<WorldGen> {
        WorldGen::with_data(WorldData::v26_3(), seed)
    }

    pub fn with_data(data: &WorldData, seed: i64) -> Result<WorldGen> {
        // RandomState: XoroshiroRandomSource(seed).forkPositional()
        let random = Xoroshiro::from_seed(seed).fork_positional();
        let mut c = Compiler::new(&data.reg, random);
        let final_density = c.sampler(&data.final_density)?;
        let aquifer = AquiferSamplers {
            barrier: c.sampler(&data.barrier)?,
            floodedness: c.sampler(&data.floodedness)?,
            spread: c.sampler(&data.spread)?,
            lava: c.sampler(&data.lava)?,
            exclusion: c.sampler(&data.exclusion)?,
            surface_level: c.sampler(&data.surface_level)?,
        };
        let prog = c.finish()?;
        // getOrCreateRandomFactory("minecraft:aquifer") = random.fromHashOf(name).forkPositional()
        let aquifer_random = random.from_hash_of("minecraft:aquifer").fork_positional();
        Ok(WorldGen { seed, prog, final_density, aquifer, aquifer_random, min_y: data.min_y, height: data.height })
    }

    /// A fresh sampler context (one per `NoiseChunk`).
    pub fn context(&self) -> Ctx {
        Ctx::new(self.prog.caches.len())
    }

    /// The chunk's fill for blocks y in [y0, y1] (clamped to the world). The density volume is
    /// widened to whole interpolation cells (8 blocks), which gives the same values as the game's
    /// full-height volume: each block depends only on its cell's corners.
    pub fn fill_chunk(&self, cx: i32, cz: i32, y0: i32, y1: i32) -> ChunkFill {
        let world_max = self.min_y + self.height - 1;
        let y0 = y0.max(self.min_y);
        let y1 = y1.min(world_max);
        assert!(y0 <= y1, "the box misses the world's height");
        let vy0 = self.min_y + (y0 - self.min_y).div_euclid(8) * 8;
        let vy1 = (self.min_y + ((y1 - self.min_y).div_euclid(8) + 1) * 8 - 1).min(world_max);
        let vol = Volume::blocks(16, vy1 - vy0 + 1, 16, cx * 16, vy0, cz * 16);
        let mut ctx = self.context();
        let mut aquifer = Aquifer::new(&self.prog, &mut ctx, &self.aquifer, self.aquifer_random, &vol);
        let mut dens = ctx.take(vol.size());
        self.final_density.volume(&self.prog, &mut ctx, &mut dens, &vol);
        let sy = (y1 - y0 + 1) as usize;
        let mut out = ChunkFill { min_y: y0, max_y: y1, blocks: vec![0; sy * 256], density: vec![0.0; sy * 256] };
        // doFill's order: z, x, then y from the top
        for z in 0..16 {
            let bz = cz * 16 + z;
            for x in 0..16 {
                let bx = cx * 16 + x;
                for vy in (0..vol.size_y).rev() {
                    let by = vol.block_y(vy);
                    let d = dens[vol.index(x, vy, z)];
                    if by < y0 || by > y1 {
                        continue;
                    }
                    let b = aquifer.compute_substance(&mut ctx, bx, by, bz, d as f64);
                    let k = out.index(x, by, z);
                    out.blocks[k] = b as u8;
                    out.density[k] = d;
                }
            }
        }
        out
    }

    /// The fill of a box, chunks spread over `threads` threads.
    pub fn fill(&self, bbox: BlockBox, with_density: bool, threads: usize) -> Fill {
        let (sx, sy, sz) = (bbox.size_x(), bbox.size_y(), bbox.size_z());
        let mut fill = Fill { bbox, blocks: vec![0; sx * sy * sz], density: if with_density { vec![0.0; sx * sy * sz] } else { Vec::new() } };
        let (cx0, cx1, cz0, cz1) = (bbox.min_x >> 4, bbox.max_x >> 4, bbox.min_z >> 4, bbox.max_z >> 4);
        let chunks: Vec<(i32, i32)> = (cz0..=cz1).flat_map(|cz| (cx0..=cx1).map(move |cx| (cx, cz))).collect();
        let next = AtomicUsize::new(0);
        let threads = threads.max(1).min(chunks.len());
        // results are copied into the shared arrays under a lock, a chunk at a time
        let shared = Mutex::new(&mut fill);
        std::thread::scope(|s| {
            for _ in 0..threads {
                s.spawn(|| {
                    loop {
                        let i = next.fetch_add(1, Ordering::Relaxed);
                        if i >= chunks.len() {
                            break;
                        }
                        let (cx, cz) = chunks[i];
                        let cf = self.fill_chunk(cx, cz, bbox.min_y, bbox.max_y);
                        let mut f = shared.lock().unwrap();
                        let lx0 = (bbox.min_x - cx * 16).max(0);
                        let lx1 = (bbox.max_x - cx * 16).min(15);
                        let lz0 = (bbox.min_z - cz * 16).max(0);
                        let lz1 = (bbox.max_z - cz * 16).min(15);
                        for y in bbox.min_y..=bbox.max_y {
                            for lz in lz0..=lz1 {
                                let src = cf.index(lx0, y, lz);
                                let dst = f.index(cx * 16 + lx0, y, cz * 16 + lz);
                                let n = (lx1 - lx0 + 1) as usize;
                                f.blocks[dst..dst + n].copy_from_slice(&cf.blocks[src..src + n]);
                                if with_density {
                                    f.density[dst..dst + n].copy_from_slice(&cf.density[src..src + n]);
                                }
                            }
                        }
                    }
                });
            }
        });
        fill
    }
}

/// `fill(seed, box)`: the overworld of `seed` in `bbox` (blocks and final densities), on every
/// available core up to 64.
pub fn fill(seed: i64, bbox: BlockBox) -> Result<Fill> {
    let wg = WorldGen::new(seed)?;
    let threads = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(1).min(64);
    Ok(wg.fill(bbox, true, threads))
}
