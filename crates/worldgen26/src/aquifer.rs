//! `Aquifer.NoiseBasedAquifer` (26.3, data-driven by `Aquifer.Config`) and the overworld's
//! global fluid picker (`NoiseBasedChunkGenerator.createFluidPicker`).

use crate::mth::{self, clamp_d, clamped_map_d, map_d, quantize};
use crate::rng::PosFactory;
use crate::sampler::{Ctx, Program, S};
use crate::volume::Volume;
use std::collections::HashMap;

/// What the fill puts in a block.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Block {
    Air = 0,
    Solid = 1,
    Water = 2,
    Lava = 3,
}

/// `DimensionType.WAY_BELOW_MIN_Y` = `MIN_Y << 4` = -2032 * 16.
pub const WAY_BELOW_MIN_Y: i32 = -32512;
/// The overworld's `sea_level`.
pub const SEA_LEVEL: i32 = 63;

/// `Aquifer.FluidStatus` (the fluid is Water or Lava, or Air for the empty status).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FluidStatus {
    pub level: i32,
    pub fluid: Block,
}

impl FluidStatus {
    #[inline(always)]
    pub fn at(&self, y: i32) -> Block {
        if y < self.level { self.fluid } else { Block::Air }
    }
}

/// The global fluid picker: lava below y -54, the sea (water up to 63) above.
#[inline(always)]
pub fn global_fluid(_x: i32, y: i32, _z: i32) -> FluidStatus {
    if y < (-54).min(SEA_LEVEL) { FluidStatus { level: -54, fluid: Block::Lava } } else { FluidStatus { level: SEA_LEVEL, fluid: Block::Water } }
}

/// The aquifer's density functions (`Aquifer.Config`), compiled.
#[derive(Clone, Debug)]
pub struct AquiferSamplers {
    pub barrier: S,
    pub floodedness: S,
    pub spread: S,
    pub lava: S,
    pub exclusion: S,
    pub surface_level: S,
}

const SURFACE_SAMPLING_OFFSETS_IN_CHUNKS: [(i32, i32); 13] =
    [(0, 0), (-2, -1), (-1, -1), (0, -1), (1, -1), (-3, 0), (-2, 0), (-1, 0), (1, 0), (-2, 1), (-1, 1), (0, 1), (1, 1)];

#[inline(always)]
fn grid_x(c: i32) -> i32 {
    c >> 4
}
#[inline(always)]
fn from_grid_x(g: i32, o: i32) -> i32 {
    (g << 4) + o
}
#[inline(always)]
fn grid_y(c: i32) -> i32 {
    c.div_euclid(12)
}
#[inline(always)]
fn from_grid_y(g: i32, o: i32) -> i32 {
    g * 12 + o
}

#[inline(always)]
fn similarity(d1: i32, d2: i32) -> f64 {
    1.0 - (d2 - d1) as f64 / 25.0
}

pub struct Aquifer<'a> {
    prog: &'a Program,
    s: &'a AquiferSamplers,
    random: PosFactory,
    cache: Vec<Option<FluidStatus>>,
    locations: Vec<Option<(i32, i32, i32)>>,
    skip_sampling_above_y: i32,
    min_grid_x: i32,
    min_grid_y: i32,
    min_grid_z: i32,
    grid_size_x: i32,
    grid_size_z: i32,
    surface_level_cache: HashMap<(i32, i32), i32>,
}

impl<'a> Aquifer<'a> {
    /// `NoiseBasedAquifer(cachingSamplers, config, positionalRandomFactory, volume, fluidPicker)`.
    pub fn new(prog: &'a Program, ctx: &mut Ctx, s: &'a AquiferSamplers, random: PosFactory, vol: &Volume) -> Aquifer<'a> {
        let min_grid_x = grid_x(vol.min_x - 5);
        let max_grid_x = grid_x(vol.max_block_x() - 5) + 1;
        let grid_size_x = max_grid_x - min_grid_x + 1;
        let min_grid_y = grid_y(vol.min_y + 1) - 1;
        let max_grid_y = grid_y(vol.max_block_y() + 1) + 1;
        let grid_size_y = max_grid_y - min_grid_y + 1;
        let min_grid_z = grid_x(vol.min_z - 5);
        let max_grid_z = grid_x(vol.max_block_z() - 5) + 1;
        let grid_size_z = max_grid_z - min_grid_z + 1;
        let total = (grid_size_x * grid_size_y * grid_size_z) as usize;
        let mut a = Aquifer {
            prog,
            s,
            random,
            cache: vec![None; total],
            locations: vec![None; total],
            skip_sampling_above_y: 0,
            min_grid_x,
            min_grid_y,
            min_grid_z,
            grid_size_x,
            grid_size_z,
            surface_level_cache: HashMap::new(),
        };
        let max_surface = a.max_surface_level(ctx, from_grid_x(min_grid_x, 0), from_grid_x(min_grid_z, 0), from_grid_x(max_grid_x, 9), from_grid_x(max_grid_z, 9));
        let max_adjusted = max_surface + 8;
        let skip_grid_y = grid_y(max_adjusted + 12) + 1;
        a.skip_sampling_above_y = from_grid_y(skip_grid_y, 11) - 1;
        a
    }

    pub fn skip_sampling_above_y(&self) -> i32 {
        self.skip_sampling_above_y
    }

    /// `maxSurfaceLevel`: the surface levels of a quart grid, sampled as one volume (and kept).
    fn max_surface_level(&mut self, ctx: &mut Ctx, min_bx: i32, min_bz: i32, max_bx: i32, max_bz: i32) -> i32 {
        let (min_qx, max_qx, min_qz, max_qz) = (min_bx >> 2, max_bx >> 2, min_bz >> 2, max_bz >> 2);
        let vol = Volume::new(max_qx - min_qx + 1, 1, max_qz - min_qz + 1, min_qx << 2, 0, min_qz << 2, 4, 1, 4);
        let mut buf = ctx.take(vol.size());
        self.s.surface_level.volume(self.prog, ctx, &mut buf, &vol);
        let mut max_y = i32::MIN;
        for z in 0..vol.size_z {
            for x in 0..vol.size_x {
                let level = mth::floor_f(buf[vol.index(x, 0, z)]);
                self.surface_level_cache.insert((vol.block_x(x), vol.block_z(z)), level);
                if level > max_y {
                    max_y = level;
                }
            }
        }
        ctx.give(buf);
        max_y
    }

    /// `surfaceLevel(blockX, blockZ)`: the preliminary surface level of the quart containing it.
    fn surface_level(&mut self, ctx: &mut Ctx, bx: i32, bz: i32) -> i32 {
        let qx = (bx >> 2) << 2;
        let qz = (bz >> 2) << 2;
        if let Some(v) = self.surface_level_cache.get(&(qx, qz)) {
            return *v;
        }
        let v = mth::floor_f(self.s.surface_level.value(self.prog, ctx, qx, 0, qz));
        self.surface_level_cache.insert((qx, qz), v);
        v
    }

    #[inline(always)]
    fn index(&self, gx: i32, gy: i32, gz: i32) -> usize {
        let x = gx - self.min_grid_x;
        let y = gy - self.min_grid_y;
        let z = gz - self.min_grid_z;
        ((y * self.grid_size_z + z) * self.grid_size_x + x) as usize
    }

    /// `computeSubstance(x, y, z, density)`: None for the default block (stone).
    pub fn compute_substance(&mut self, ctx: &mut Ctx, x: i32, y: i32, z: i32, density: f64) -> Block {
        if density > 0.0 {
            return Block::Solid;
        }
        let global = global_fluid(x, y, z);
        if y > self.skip_sampling_above_y {
            return global.at(y);
        }
        if global.at(y) == Block::Lava {
            return Block::Lava;
        }
        let x_anchor = grid_x(x - 5);
        let y_anchor = grid_y(y + 1);
        let z_anchor = grid_x(z - 5);
        let (mut d1, mut d2, mut d3, mut d4) = (i32::MAX, i32::MAX, i32::MAX, i32::MAX);
        let (mut i1, mut i2, mut i3, mut i4) = (0usize, 0usize, 0usize, 0usize);
        for x1 in 0..=1 {
            for y1 in -1..=1 {
                for z1 in 0..=1 {
                    let gx = x_anchor + x1;
                    let gy = y_anchor + y1;
                    let gz = z_anchor + z1;
                    let index = self.index(gx, gy, gz);
                    let loc = match self.locations[index] {
                        Some(l) => l,
                        None => {
                            let mut r = self.random.at(gx, gy, gz);
                            let lx = from_grid_x(gx, r.next_int_bound(10));
                            let ly = from_grid_y(gy, r.next_int_bound(9));
                            let lz = from_grid_x(gz, r.next_int_bound(10));
                            self.locations[index] = Some((lx, ly, lz));
                            (lx, ly, lz)
                        }
                    };
                    let dx = loc.0 - x;
                    let dy = loc.1 - y;
                    let dz = loc.2 - z;
                    let dist = dx * dx + dy * dy + dz * dz;
                    if d1 >= dist {
                        i4 = i3;
                        i3 = i2;
                        i2 = i1;
                        i1 = index;
                        d4 = d3;
                        d3 = d2;
                        d2 = d1;
                        d1 = dist;
                    } else if d2 >= dist {
                        i4 = i3;
                        i3 = i2;
                        i2 = index;
                        d4 = d3;
                        d3 = d2;
                        d2 = dist;
                    } else if d3 >= dist {
                        i4 = i3;
                        i3 = index;
                        d4 = d3;
                        d3 = dist;
                    } else if d4 >= dist {
                        i4 = index;
                        d4 = dist;
                    }
                }
            }
        }
        let _ = (i4, d4);
        let s1 = self.status(ctx, i1);
        let sim12 = similarity(d1, d2);
        let fluid = s1.at(y);
        if sim12 <= 0.0 {
            return fluid;
        }
        if fluid == Block::Water && global_fluid(x, y - 1, z).at(y - 1) == Block::Lava {
            return fluid;
        }
        let mut barrier = f64::NAN;
        let s2 = self.status(ctx, i2);
        let b12 = sim12 * self.pressure(ctx, x, y, z, &mut barrier, s1, s2);
        if density + b12 > 0.0 {
            return Block::Solid;
        }
        let s3 = self.status(ctx, i3);
        let sim13 = similarity(d1, d3);
        if sim13 > 0.0 {
            let b13 = sim12 * sim13 * self.pressure(ctx, x, y, z, &mut barrier, s1, s3);
            if density + b13 > 0.0 {
                return Block::Solid;
            }
        }
        let sim23 = similarity(d2, d3);
        if sim23 > 0.0 {
            let b23 = sim12 * sim23 * self.pressure(ctx, x, y, z, &mut barrier, s2, s3);
            if density + b23 > 0.0 {
                return Block::Solid;
            }
        }
        fluid
    }

    /// `calculatePressure`.
    #[allow(clippy::too_many_arguments)]
    fn pressure(&mut self, ctx: &mut Ctx, x: i32, y: i32, z: i32, barrier: &mut f64, s1: FluidStatus, s2: FluidStatus) -> f64 {
        let t1 = s1.at(y);
        let t2 = s2.at(y);
        if (t1 == Block::Lava && t2 == Block::Water) || (t1 == Block::Water && t2 == Block::Lava) {
            return 2.0;
        }
        let diff = (s1.level - s2.level).abs();
        if diff == 0 {
            return 0.0;
        }
        let average = 0.5 * (s1.level + s2.level) as f64;
        let above = y as f64 + 0.5 - average;
        let base = diff as f64 / 2.0;
        let to_middle = base - above.abs();
        let gradient = if above > 0.0 {
            let center = 0.0 + to_middle;
            if center > 0.0 { center / 1.5 } else { center / 2.5 }
        } else {
            let center = 3.0 + to_middle;
            if center > 0.0 { center / 3.0 } else { center / 10.0 }
        };
        let noise = if !(gradient < -2.0) && !(gradient > 2.0) {
            if barrier.is_nan() {
                let v = self.s.barrier.value(self.prog, ctx, x, y, z) as f64;
                *barrier = v;
                v
            } else {
                *barrier
            }
        } else {
            0.0
        };
        2.0 * (noise + gradient)
    }

    /// `getAquiferStatus(index)`.
    fn status(&mut self, ctx: &mut Ctx, index: usize) -> FluidStatus {
        if let Some(s) = self.cache[index] {
            return s;
        }
        let (x, y, z) = self.locations[index].expect("an aquifer location is set before its status is read");
        let s = self.compute_fluid(ctx, x, y, z);
        self.cache[index] = Some(s);
        s
    }

    /// `computeFluid(x, y, z)`.
    fn compute_fluid(&mut self, ctx: &mut Ctx, x: i32, y: i32, z: i32) -> FluidStatus {
        let global = global_fluid(x, y, z);
        let mut lowest = i32::MAX;
        let top = y + 12;
        let bottom = y - 12;
        let mut center_under_global = false;
        for (ox, oz) in SURFACE_SAMPLING_OFFSETS_IN_CHUNKS {
            let sx = x + (ox << 4);
            let sz = z + (oz << 4);
            let level = self.surface_level(ctx, sx, sz);
            let adjusted = level + 8;
            let start = ox == 0 && oz == 0;
            if start && bottom > adjusted {
                return global;
            }
            let pokes = top > adjusted;
            if pokes || start {
                let at_surface = global_fluid(sx, adjusted, sz);
                if at_surface.at(adjusted) != Block::Air {
                    if start {
                        center_under_global = true;
                    }
                    if pokes {
                        return at_surface;
                    }
                }
            }
            lowest = lowest.min(level);
        }
        let level = self.compute_surface_level(ctx, x, y, z, global, lowest, center_under_global);
        FluidStatus { level, fluid: self.compute_fluid_type(ctx, x, y, z, global, level) }
    }

    /// `computeSurfaceLevel`.
    #[allow(clippy::too_many_arguments)]
    fn compute_surface_level(&mut self, ctx: &mut Ctx, x: i32, y: i32, z: i32, global: FluidStatus, lowest: i32, center_under_global: bool) -> i32 {
        let (partially, fully);
        if self.s.exclusion.value(self.prog, ctx, x, y, z) > 0.0 {
            partially = -1.0;
            fully = -1.0;
        } else {
            let below = (lowest + 8) - y;
            let factor = if center_under_global { clamped_map_d(below as f64, 0.0, 64.0, 1.0, 0.0) } else { 0.0 };
            let noise = clamp_d(self.s.floodedness.value(self.prog, ctx, x, y, z) as f64, -1.0, 1.0);
            let fully_threshold = map_d(factor, 1.0, 0.0, -0.3, 0.8);
            let partially_threshold = map_d(factor, 1.0, 0.0, -0.8, 0.4);
            partially = noise - partially_threshold;
            fully = noise - fully_threshold;
        }
        if fully > 0.0 {
            global.level
        } else if partially > 0.0 {
            self.randomized_fluid_surface_level(ctx, x, y, z, lowest)
        } else {
            WAY_BELOW_MIN_Y
        }
    }

    /// `computeRandomizedFluidSurfaceLevel`.
    fn randomized_fluid_surface_level(&mut self, ctx: &mut Ctx, x: i32, y: i32, z: i32, lowest: i32) -> i32 {
        let cx = x.div_euclid(16);
        let cy = y.div_euclid(40);
        let cz = z.div_euclid(16);
        let middle = cy * 40 + 20;
        let spread = (self.s.spread.value(self.prog, ctx, cx, cy, cz) * 10.0) as f64;
        let target = middle + quantize(spread, 3);
        lowest.min(target)
    }

    /// `computeFluidType`.
    #[allow(clippy::too_many_arguments)]
    fn compute_fluid_type(&mut self, ctx: &mut Ctx, x: i32, y: i32, z: i32, global: FluidStatus, level: i32) -> Block {
        let mut fluid = global.fluid;
        if level <= -10 && level != WAY_BELOW_MIN_Y && global.fluid != Block::Lava {
            let lava = self.s.lava.value(self.prog, ctx, x.div_euclid(64), y.div_euclid(40), z.div_euclid(64)) as f64;
            if lava.abs() > 0.3 {
                fluid = Block::Lava;
            }
        }
        fluid
    }
}
