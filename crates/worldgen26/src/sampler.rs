//! The compiled density samplers (`DensitySampler` and every `*Sampler` of `densityfunction/**`),
//! with both evaluation paths of the game: `value` (`sampleValue`, one point) and `volume`
//! (`sampleVolume`, a whole `DensityVolume` at once), and the per-chunk sampler context
//! (`SamplerContext` with caches enabled: per cache id the last volume and the last point).

use crate::df::{Axis, BinOp, Df, Optimizer, Registry, Spline, Tiling, UnaryOp, squeeze};
use crate::interval::Interval;
use crate::mth::{self, block_pos_as_long, clamp, cube, jmax, jmin, lerp, lerp3, square};
use crate::noise::{NoiseStack, create_fbm};
use crate::rng::PosFactory;
use crate::volume::Volume;
use anyhow::{Result, anyhow, bail};
use std::collections::HashMap;
use std::sync::Arc;

#[derive(Clone, Copy, Debug)]
pub enum GradKind {
    Clamped { min_c: i32, max_c: i32 },
    Repeat { range: i32 },
    Mirrored { range: i32 },
}

#[derive(Clone, Debug)]
pub enum SplineS {
    Const(f32),
    Multi { coord: usize, locations: Vec<f32>, values: Vec<SplineS>, derivatives: Vec<f32> },
}

#[derive(Clone, Debug)]
pub enum S {
    Const(f32),
    Noise { noise: Arc<NoiseStack>, xz: f64, y: f64 },
    ShiftedXz { sx: Box<S>, sz: Box<S>, noise: Arc<NoiseStack>, xz: f64, y: f64 },
    ShiftedXyz { sx: Box<S>, sy: Box<S>, sz: Box<S>, noise: Arc<NoiseStack>, xz: f64, y: f64 },
    ShiftB(Arc<NoiseStack>),
    Gradient { axis: Axis, kind: GradKind, from: i32, from_value: f32, factor: f32 },
    Unary(UnaryOp, Box<S>),
    Add(Box<S>, Box<S>),
    ConstAdd(Box<S>, f32),
    ConstSub(f32, Box<S>),
    Sub(Box<S>, Box<S>),
    Mul(Box<S>, Box<S>),
    ConstMul(Box<S>, f32),
    Div(Box<S>, Box<S>),
    ConstDiv(f32, Box<S>),
    Min(Box<S>, Box<S>, f32),
    ConstMin(Box<S>, f32),
    Max(Box<S>, Box<S>, f32),
    ConstMax(Box<S>, f32),
    Spline { spline: Box<SplineS>, coords: Vec<S> },
    Lerp(Box<S>, Box<S>, Box<S>),
    LerpConstFirst(Box<S>, f32, Box<S>),
    LerpConstSecond(Box<S>, Box<S>, f32),
    Clamp(Box<S>, f32, f32),
    RangeChoice { input: Box<S>, min: f32, max: f32, in_range: Box<S>, out_range: Box<S> },
    RangeChoiceConst { input: Box<S>, min: f32, max: f32, in_range: f32, out_range: f32 },
    IntervalSelect { input: Box<S>, thresholds: Vec<f32>, samplers: Vec<S> },
    SingleThreshold { input: Box<S>, threshold: f32, below: Box<S>, above: Box<S> },
    Cache(usize),
    Interpolated { input: Box<S>, cxz: i32, cy: i32, inv_xz: f32, inv_y: f32 },
    SliceX(Box<S>, i32),
    SliceY(Box<S>, i32),
    SliceZ(Box<S>, i32),
    SliceXz(Box<S>, i32, i32),
    FindTopSurface { density: Box<S>, upper: Box<S>, lower: i32, cell_height: i32 },
}

/// The compiled cache inputs (per cache id), shared by every root sampler of one world.
#[derive(Clone, Debug, Default)]
pub struct Program {
    pub caches: Vec<S>,
}

#[derive(Clone, Debug)]
struct Cell {
    vol: Option<Volume>,
    buf: Vec<f32>,
    key: i64,
    value: f32,
}

/// `SamplerContext` with caches enabled (one per `NoiseChunk`), and a buffer pool.
pub struct Ctx {
    cells: Vec<Cell>,
    pool: Vec<Vec<f32>>,
}

impl Ctx {
    pub fn new(cache_count: usize) -> Ctx {
        Ctx { cells: vec![Cell { vol: None, buf: Vec::new(), key: 0, value: f32::NAN }; cache_count], pool: Vec::new() }
    }

    #[inline]
    pub fn take(&mut self, n: usize) -> Vec<f32> {
        let mut v = self.pool.pop().unwrap_or_default();
        v.clear();
        v.resize(n, 0.0);
        v
    }

    #[inline]
    pub fn give(&mut self, v: Vec<f32>) {
        self.pool.push(v);
    }

    /// `SamplerContext.sampleVolumeCached`.
    fn volume_cached(&mut self, p: &Program, id: usize, out: &mut [f32], vol: &Volume) {
        if self.cells[id].vol != Some(*vol) {
            let mut buf = std::mem::take(&mut self.cells[id].buf);
            buf.clear();
            buf.resize(vol.size(), 0.0);
            // the cell's volume is set before its input runs (an input never reads its own cache)
            self.cells[id].vol = Some(*vol);
            p.caches[id].volume(p, self, &mut buf, vol);
            self.cells[id].buf = buf;
        }
        out.copy_from_slice(&self.cells[id].buf[..vol.size()]);
    }

    /// `SamplerContext.sampleValueCached`.
    fn value_cached(&mut self, p: &Program, id: usize, x: i32, y: i32, z: i32) -> f32 {
        let key = block_pos_as_long(x, y, z);
        let cell = &self.cells[id];
        if cell.key == key && !cell.value.is_nan() {
            return cell.value;
        }
        if let Some(v) = cell.vol
            && let Some(i) = v.index_of_block(x, y, z)
        {
            return cell.buf[i];
        }
        let value = p.caches[id].value(p, self, x, y, z);
        let cell = &mut self.cells[id];
        cell.key = key;
        cell.value = value;
        value
    }
}

#[inline(always)]
fn leaky_relu(factor: f32, v: f32) -> f32 {
    if v > 0.0 { v } else { v * factor }
}

#[inline(always)]
fn unary(op: UnaryOp, v: f32) -> f32 {
    match op {
        UnaryOp::Abs => v.abs(),
        UnaryOp::Square => square(v),
        UnaryOp::Cube => cube(v),
        UnaryOp::Sqrt => (v as f64).sqrt() as f32,
        UnaryOp::HalfNegative => leaky_relu(0.5, v),
        UnaryOp::QuarterNegative => leaky_relu(0.25, v),
        UnaryOp::Reciprocal => 1.0 / v,
        UnaryOp::Negate => -v,
        UnaryOp::Squeeze => squeeze(v),
        UnaryOp::Log => (v as f64).ln() as f32,
        UnaryOp::Sign => mth::signum(v),
    }
}

impl GradKind {
    #[inline(always)]
    fn compute(&self, from: i32, from_value: f32, factor: f32, c: i32) -> f32 {
        match *self {
            GradKind::Clamped { min_c, max_c } => {
                let rel = c.max(min_c).min(max_c) - from;
                from_value + rel as f32 * factor
            }
            GradKind::Repeat { range } => from_value + (c - from).rem_euclid(range) as f32 * factor,
            GradKind::Mirrored { range } => {
                let rel = c - from;
                let tile = rel.div_euclid(range);
                let local = rel - tile * range;
                if tile & 1 == 0 { from_value + local as f32 * factor } else { from_value + (range - local) as f32 * factor }
            }
        }
    }
}

/// `CubicSpline.Multipoint.sample` over a coordinate source.
fn spline_sample(sp: &SplineS, coord: &mut dyn FnMut(usize) -> f32) -> f32 {
    match sp {
        SplineS::Const(v) => *v,
        SplineS::Multi { coord: c, locations, values, derivatives } => {
            let input = coord(*c);
            let n = locations.len() as i32;
            let start = mth::binary_search(0, n, |i| input < locations[i as usize]) - 1;
            let last = n - 1;
            let linear_extend = |value: f32, index: usize| -> f32 {
                let d = derivatives[index];
                if d == 0.0 { value } else { value + d * (input - locations[index]) }
            };
            if start < 0 {
                let v = spline_sample(&values[0], coord);
                linear_extend(v, 0)
            } else if start == last {
                let v = spline_sample(&values[last as usize], coord);
                linear_extend(v, last as usize)
            } else {
                let s = start as usize;
                let x1 = locations[s];
                let x2 = locations[s + 1];
                let t = (input - x1) / (x2 - x1);
                let d1 = derivatives[s];
                let d2 = derivatives[s + 1];
                let y1 = spline_sample(&values[s], coord);
                let y2 = spline_sample(&values[s + 1], coord);
                let a = d1 * (x2 - x1) - (y2 - y1);
                let b = -d2 * (x2 - x1) + (y2 - y1);
                lerp(t, y1, y2) + t * (1.0 - t) * lerp(t, a, b)
            }
        }
    }
}

impl S {
    /// `sampleValue`: one point.
    pub fn value(&self, p: &Program, c: &mut Ctx, x: i32, y: i32, z: i32) -> f32 {
        match self {
            S::Const(v) => *v,
            S::Noise { noise, xz, y: ys } => noise.get(x as f64 * xz, y as f64 * ys, z as f64 * xz),
            S::ShiftedXz { sx, sz, noise, xz, y: ys } => {
                let nx = x as f64 * xz + sx.value(p, c, x, y, z) as f64;
                let ny = y as f64 * ys;
                let nz = z as f64 * xz + sz.value(p, c, x, y, z) as f64;
                noise.get(nx, ny, nz)
            }
            S::ShiftedXyz { sx, sy, sz, noise, xz, y: ys } => {
                let nx = x as f64 * xz + sx.value(p, c, x, y, z) as f64;
                let ny = y as f64 * ys + sy.value(p, c, x, y, z) as f64;
                let nz = z as f64 * xz + sz.value(p, c, x, y, z) as f64;
                noise.get(nx, ny, nz)
            }
            S::ShiftB(noise) => noise.get(z as f64 * 0.25, x as f64 * 0.25, 0.0) * 4.0,
            S::Gradient { axis, kind, from, from_value, factor } => kind.compute(*from, *from_value, *factor, axis.choose(x, y, z)),
            S::Unary(op, i) => unary(*op, i.value(p, c, x, y, z)),
            S::Add(l, r) => l.value(p, c, x, y, z) + r.value(p, c, x, y, z),
            S::ConstAdd(l, k) => l.value(p, c, x, y, z) + k,
            S::ConstSub(k, r) => k - r.value(p, c, x, y, z),
            S::Sub(l, r) => l.value(p, c, x, y, z) - r.value(p, c, x, y, z),
            S::Mul(l, r) => {
                let a = l.value(p, c, x, y, z);
                if a == 0.0 { 0.0 } else { a * r.value(p, c, x, y, z) }
            }
            S::ConstMul(l, k) => l.value(p, c, x, y, z) * k,
            S::Div(l, r) => {
                let a = l.value(p, c, x, y, z);
                if a == 0.0 { 0.0 } else { a / r.value(p, c, x, y, z) }
            }
            S::ConstDiv(k, r) => k / r.value(p, c, x, y, z),
            S::Min(l, r, right_min) => {
                let a = l.value(p, c, x, y, z);
                if a <= *right_min { a } else { jmin(a, r.value(p, c, x, y, z)) }
            }
            S::ConstMin(l, k) => jmin(l.value(p, c, x, y, z), *k),
            S::Max(l, r, right_max) => {
                let a = l.value(p, c, x, y, z);
                if a >= *right_max { a } else { jmax(a, r.value(p, c, x, y, z)) }
            }
            S::ConstMax(l, k) => jmax(l.value(p, c, x, y, z), *k),
            S::Spline { spline, coords } => {
                let mut cached = [f32::NAN; 8];
                let mut extra: Vec<f32> = if coords.len() > 8 { vec![f32::NAN; coords.len()] } else { Vec::new() };
                let mut coord = |i: usize| -> f32 {
                    let slot = if i < 8 { &mut cached[i] } else { &mut extra[i] };
                    if !slot.is_nan() {
                        return *slot;
                    }
                    let v = coords[i].value(p, c, x, y, z);
                    let slot = if i < 8 { &mut cached[i] } else { &mut extra[i] };
                    *slot = v;
                    v
                };
                spline_sample(spline, &mut coord)
            }
            S::Lerp(a, f, s) => {
                let alpha = a.value(p, c, x, y, z);
                if alpha == 0.0 {
                    f.value(p, c, x, y, z)
                } else if alpha == 1.0 {
                    s.value(p, c, x, y, z)
                } else {
                    let fv = f.value(p, c, x, y, z);
                    let sv = s.value(p, c, x, y, z);
                    lerp(alpha, fv, sv)
                }
            }
            S::LerpConstFirst(a, f, s) => {
                let alpha = a.value(p, c, x, y, z);
                if alpha == 0.0 {
                    *f
                } else if alpha == 1.0 {
                    s.value(p, c, x, y, z)
                } else {
                    lerp(alpha, *f, s.value(p, c, x, y, z))
                }
            }
            S::LerpConstSecond(a, f, s) => {
                let alpha = a.value(p, c, x, y, z);
                if alpha == 0.0 {
                    f.value(p, c, x, y, z)
                } else if alpha == 1.0 {
                    *s
                } else {
                    lerp(alpha, f.value(p, c, x, y, z), *s)
                }
            }
            S::Clamp(i, min, max) => clamp(i.value(p, c, x, y, z), *min, *max),
            S::RangeChoice { input, min, max, in_range, out_range } => {
                let v = input.value(p, c, x, y, z);
                if v >= *min && v < *max { in_range.value(p, c, x, y, z) } else { out_range.value(p, c, x, y, z) }
            }
            S::RangeChoiceConst { input, min, max, in_range, out_range } => {
                let v = input.value(p, c, x, y, z);
                if v >= *min && v < *max { *in_range } else { *out_range }
            }
            S::IntervalSelect { input, thresholds, samplers } => {
                let v = input.value(p, c, x, y, z);
                samplers[select_index(thresholds, samplers.len(), v)].value(p, c, x, y, z)
            }
            S::SingleThreshold { input, threshold, below, above } => {
                let v = input.value(p, c, x, y, z);
                if v < *threshold { below.value(p, c, x, y, z) } else { above.value(p, c, x, y, z) }
            }
            S::Cache(id) => c.value_cached(p, *id, x, y, z),
            S::Interpolated { input, cxz, cy, .. } => {
                let xi = x.rem_euclid(*cxz);
                let yi = y.rem_euclid(*cy);
                let zi = z.rem_euclid(*cxz);
                if xi == 0 && yi == 0 && zi == 0 {
                    return input.value(p, c, x, y, z);
                }
                let vol = Volume::new(2, 2, 2, x - xi, y - yi, z - zi, *cxz, *cy, *cxz);
                let mut b = c.take(8);
                input.volume(p, c, &mut b, &vol);
                let r = lerp3(
                    xi as f32 / *cxz as f32,
                    yi as f32 / *cy as f32,
                    zi as f32 / *cxz as f32,
                    b[vol.index(0, 0, 0)],
                    b[vol.index(1, 0, 0)],
                    b[vol.index(0, 1, 0)],
                    b[vol.index(1, 1, 0)],
                    b[vol.index(0, 0, 1)],
                    b[vol.index(1, 0, 1)],
                    b[vol.index(0, 1, 1)],
                    b[vol.index(1, 1, 1)],
                );
                c.give(b);
                r
            }
            S::SliceX(i, sx) => i.value(p, c, *sx, y, z),
            S::SliceY(i, sy) => i.value(p, c, x, *sy, z),
            S::SliceZ(i, sz) => i.value(p, c, x, y, *sz),
            S::SliceXz(i, sx, sz) => i.value(p, c, *sx, y, *sz),
            S::FindTopSurface { density, upper, lower, cell_height } => {
                let ub = upper.value(p, c, x, y, z);
                find_surface_from(p, c, density, *lower, *cell_height, x, z, ub) as f32
            }
        }
    }

    /// `sampleVolume`: every point of `vol` into `out` (`out.len() == vol.size()`).
    pub fn volume(&self, p: &Program, c: &mut Ctx, out: &mut [f32], vol: &Volume) {
        let n = vol.size();
        debug_assert_eq!(out.len(), n);
        match self {
            S::Const(v) => out.fill(*v),
            S::Noise { noise, xz, y } => {
                out.fill(0.0);
                noise.add_to_volume(out, vol, *xz, *y, 1.0);
            }
            S::ShiftedXz { sx, sz, noise, xz, y } => {
                sx.volume(p, c, out, vol);
                let mut zb = c.take(n);
                sz.volume(p, c, &mut zb, vol);
                let mut i = 0;
                for iz in 0..vol.size_z {
                    let bz = vol.block_z(iz) as f64 * xz;
                    for ix in 0..vol.size_x {
                        let bx = vol.block_x(ix) as f64 * xz;
                        for iy in 0..vol.size_y {
                            let nx = bx + out[i] as f64;
                            let ny = vol.block_y(iy) as f64 * y;
                            let nz = bz + zb[i] as f64;
                            out[i] = noise.get(nx, ny, nz);
                            i += 1;
                        }
                    }
                }
                c.give(zb);
            }
            S::ShiftedXyz { sx, sy, sz, noise, xz, y } => {
                sx.volume(p, c, out, vol);
                let mut yb = c.take(n);
                sy.volume(p, c, &mut yb, vol);
                let mut zb = c.take(n);
                sz.volume(p, c, &mut zb, vol);
                let mut i = 0;
                for iz in 0..vol.size_z {
                    let bz = vol.block_z(iz) as f64 * xz;
                    for ix in 0..vol.size_x {
                        let bx = vol.block_x(ix) as f64 * xz;
                        for iy in 0..vol.size_y {
                            let nx = bx + out[i] as f64;
                            let ny = vol.block_y(iy) as f64 * y + yb[i] as f64;
                            let nz = bz + zb[i] as f64;
                            out[i] = noise.get(nx, ny, nz);
                            i += 1;
                        }
                    }
                }
                c.give(zb);
                c.give(yb);
            }
            S::ShiftB(noise) => {
                let tv = Volume::new(vol.size_z, vol.size_x, 1, vol.min_z, vol.min_x, 0, vol.step_z, vol.step_x, 1);
                let mut tb = c.take(tv.size());
                tb.fill(0.0);
                noise.add_to_volume(&mut tb, &tv, 0.25, 0.25, 4.0);
                for iz in 0..vol.size_z {
                    for ix in 0..vol.size_x {
                        let v = tb[tv.index(iz, ix, 0)];
                        let start = vol.index(ix, 0, iz);
                        out[start..start + vol.size_y as usize].fill(v);
                    }
                }
                c.give(tb);
            }
            S::Gradient { axis, kind, from, from_value, factor } => match axis {
                Axis::X => {
                    for ix in 0..vol.size_x {
                        let v = kind.compute(*from, *from_value, *factor, vol.block_x(ix));
                        for iz in 0..vol.size_z {
                            let start = vol.index(ix, 0, iz);
                            out[start..start + vol.size_y as usize].fill(v);
                        }
                    }
                }
                Axis::Y => {
                    for iy in 0..vol.size_y {
                        let v = kind.compute(*from, *from_value, *factor, vol.block_y(iy));
                        for iz in 0..vol.size_z {
                            for ix in 0..vol.size_x {
                                out[vol.index(ix, iy, iz)] = v;
                            }
                        }
                    }
                }
                Axis::Z => {
                    for iz in 0..vol.size_z {
                        let v = kind.compute(*from, *from_value, *factor, vol.block_z(iz));
                        let start = vol.index(0, 0, iz);
                        out[start..start + (vol.size_x * vol.size_y) as usize].fill(v);
                    }
                }
            },
            S::Unary(op, i) => {
                i.volume(p, c, out, vol);
                for v in out.iter_mut() {
                    *v = unary(*op, *v);
                }
            }
            S::Add(l, r) => {
                l.volume(p, c, out, vol);
                let mut rb = c.take(n);
                r.volume(p, c, &mut rb, vol);
                for (o, b) in out.iter_mut().zip(&rb) {
                    *o += *b;
                }
                c.give(rb);
            }
            S::ConstAdd(l, k) => {
                l.volume(p, c, out, vol);
                for o in out.iter_mut() {
                    *o += *k;
                }
            }
            S::ConstSub(k, r) => {
                r.volume(p, c, out, vol);
                for o in out.iter_mut() {
                    *o = *k - *o;
                }
            }
            S::Sub(l, r) => {
                l.volume(p, c, out, vol);
                let mut rb = c.take(n);
                r.volume(p, c, &mut rb, vol);
                for (o, b) in out.iter_mut().zip(&rb) {
                    *o += -*b;
                }
                c.give(rb);
            }
            S::Mul(l, r) => {
                l.volume(p, c, out, vol);
                let mut rb = c.take(n);
                r.volume(p, c, &mut rb, vol);
                for (o, b) in out.iter_mut().zip(&rb) {
                    *o *= *b;
                }
                c.give(rb);
            }
            S::ConstMul(l, k) => {
                l.volume(p, c, out, vol);
                for o in out.iter_mut() {
                    *o *= *k;
                }
            }
            S::Div(l, r) => {
                l.volume(p, c, out, vol);
                let mut rb = c.take(n);
                r.volume(p, c, &mut rb, vol);
                for (o, b) in out.iter_mut().zip(&rb) {
                    *o /= *b;
                }
                c.give(rb);
            }
            S::ConstDiv(k, r) => {
                r.volume(p, c, out, vol);
                for o in out.iter_mut() {
                    *o = *k / *o;
                }
            }
            S::Min(l, r, _) => {
                l.volume(p, c, out, vol);
                let mut rb = c.take(n);
                r.volume(p, c, &mut rb, vol);
                for (o, b) in out.iter_mut().zip(&rb) {
                    if *b < *o {
                        *o = *b;
                    }
                }
                c.give(rb);
            }
            S::ConstMin(l, k) => {
                l.volume(p, c, out, vol);
                for o in out.iter_mut() {
                    if *k < *o {
                        *o = *k;
                    }
                }
            }
            S::Max(l, r, _) => {
                l.volume(p, c, out, vol);
                let mut rb = c.take(n);
                r.volume(p, c, &mut rb, vol);
                for (o, b) in out.iter_mut().zip(&rb) {
                    if *b > *o {
                        *o = *b;
                    }
                }
                c.give(rb);
            }
            S::ConstMax(l, k) => {
                l.volume(p, c, out, vol);
                for o in out.iter_mut() {
                    if *k > *o {
                        *o = *k;
                    }
                }
            }
            S::Spline { spline, coords } => {
                let mut bufs: Vec<Option<Vec<f32>>> = vec![None; coords.len()];
                for i in 0..n {
                    let mut coord = |k: usize| -> f32 {
                        if bufs[k].is_none() {
                            let mut b = c.take(n);
                            coords[k].volume(p, c, &mut b, vol);
                            bufs[k] = Some(b);
                        }
                        bufs[k].as_ref().unwrap()[i]
                    };
                    out[i] = spline_sample(spline, &mut coord);
                }
                for b in bufs.into_iter().flatten() {
                    c.give(b);
                }
            }
            S::Lerp(a, f, s) => {
                a.volume(p, c, out, vol);
                let mut fb = c.take(n);
                f.volume(p, c, &mut fb, vol);
                let mut sb = c.take(n);
                s.volume(p, c, &mut sb, vol);
                for i in 0..n {
                    let alpha = out[i];
                    out[i] = if alpha == 0.0 {
                        fb[i]
                    } else if alpha == 1.0 {
                        sb[i]
                    } else {
                        lerp(alpha, fb[i], sb[i])
                    };
                }
                c.give(sb);
                c.give(fb);
            }
            S::LerpConstFirst(a, f, s) => {
                a.volume(p, c, out, vol);
                let mut sb = c.take(n);
                s.volume(p, c, &mut sb, vol);
                for i in 0..n {
                    let alpha = out[i];
                    out[i] = if alpha == 0.0 {
                        *f
                    } else if alpha == 1.0 {
                        sb[i]
                    } else {
                        lerp(alpha, *f, sb[i])
                    };
                }
                c.give(sb);
            }
            S::LerpConstSecond(a, f, s) => {
                a.volume(p, c, out, vol);
                let mut fb = c.take(n);
                f.volume(p, c, &mut fb, vol);
                for i in 0..n {
                    let alpha = out[i];
                    out[i] = if alpha == 0.0 {
                        fb[i]
                    } else if alpha == 1.0 {
                        *s
                    } else {
                        lerp(alpha, fb[i], *s)
                    };
                }
                c.give(fb);
            }
            S::Clamp(i, min, max) => {
                i.volume(p, c, out, vol);
                for o in out.iter_mut() {
                    *o = clamp(*o, *min, *max);
                }
            }
            S::RangeChoice { input, min, max, in_range, out_range } => {
                in_range.volume(p, c, out, vol);
                let mut ib = c.take(n);
                input.volume(p, c, &mut ib, vol);
                let mut ob = c.take(n);
                out_range.volume(p, c, &mut ob, vol);
                for i in 0..n {
                    let v = ib[i];
                    if !(v >= *min) || !(v < *max) {
                        out[i] = ob[i];
                    }
                }
                c.give(ob);
                c.give(ib);
            }
            S::RangeChoiceConst { input, min, max, in_range, out_range } => {
                input.volume(p, c, out, vol);
                for o in out.iter_mut() {
                    *o = if *o >= *min && *o < *max { *in_range } else { *out_range };
                }
            }
            S::IntervalSelect { input, thresholds, samplers } => {
                input.volume(p, c, out, vol);
                let mut bufs = Vec::with_capacity(samplers.len());
                for s in samplers {
                    let mut b = c.take(n);
                    s.volume(p, c, &mut b, vol);
                    bufs.push(b);
                }
                for i in 0..n {
                    let k = select_index(thresholds, samplers.len(), out[i]);
                    out[i] = bufs[k][i];
                }
                for b in bufs {
                    c.give(b);
                }
            }
            S::SingleThreshold { input, threshold, below, above } => {
                input.volume(p, c, out, vol);
                let mut bb = c.take(n);
                below.volume(p, c, &mut bb, vol);
                let mut ab = c.take(n);
                above.volume(p, c, &mut ab, vol);
                for i in 0..n {
                    out[i] = if out[i] < *threshold { bb[i] } else { ab[i] };
                }
                c.give(ab);
                c.give(bb);
            }
            S::Cache(id) => c.volume_cached(p, *id, out, vol),
            S::Interpolated { input, cxz, cy, inv_xz, inv_y } => interpolated_volume(p, c, input, *cxz, *cy, *inv_xz, *inv_y, out, vol),
            S::SliceX(i, sx) => {
                if vol.size_x == 1 && vol.min_x == *sx {
                    i.volume(p, c, out, vol);
                } else {
                    let iv = Volume::new(1, vol.size_y, vol.size_z, *sx, vol.min_y, vol.min_z, vol.step_x, vol.step_y, vol.step_z);
                    let mut ib = c.take(iv.size());
                    i.volume(p, c, &mut ib, &iv);
                    let mut k = 0;
                    for iz in 0..vol.size_z {
                        for _ix in 0..vol.size_x {
                            for iy in 0..vol.size_y {
                                out[k] = ib[iv.index(0, iy, iz)];
                                k += 1;
                            }
                        }
                    }
                    c.give(ib);
                }
            }
            S::SliceY(i, sy) => {
                if vol.size_y == 1 && vol.min_y == *sy {
                    i.volume(p, c, out, vol);
                } else {
                    let iv = Volume::new(vol.size_x, 1, vol.size_z, vol.min_x, *sy, vol.min_z, vol.step_x, vol.step_y, vol.step_z);
                    let mut ib = c.take(iv.size());
                    i.volume(p, c, &mut ib, &iv);
                    for iz in 0..vol.size_z {
                        for ix in 0..vol.size_x {
                            let v = ib[iv.index(ix, 0, iz)];
                            let start = vol.index(ix, 0, iz);
                            out[start..start + vol.size_y as usize].fill(v);
                        }
                    }
                    c.give(ib);
                }
            }
            S::SliceZ(i, sz) => {
                if vol.size_z == 1 && vol.min_z == *sz {
                    i.volume(p, c, out, vol);
                } else {
                    let iv = Volume::new(vol.size_x, vol.size_y, 1, vol.min_x, vol.min_y, *sz, vol.step_x, vol.step_y, vol.step_z);
                    let mut ib = c.take(iv.size());
                    i.volume(p, c, &mut ib, &iv);
                    let mut k = 0;
                    for _iz in 0..vol.size_z {
                        for ix in 0..vol.size_x {
                            for iy in 0..vol.size_y {
                                out[k] = ib[iv.index(ix, iy, 0)];
                                k += 1;
                            }
                        }
                    }
                    c.give(ib);
                }
            }
            S::SliceXz(i, sx, sz) => {
                if vol.size_x == 1 && vol.size_z == 1 && vol.min_x == *sx && vol.min_z == *sz {
                    i.volume(p, c, out, vol);
                } else {
                    let iv = Volume::new(1, vol.size_y, 1, *sx, vol.min_y, *sz, vol.step_x, vol.step_y, vol.step_z);
                    let mut ib = c.take(iv.size());
                    i.volume(p, c, &mut ib, &iv);
                    for iy in 0..vol.size_y {
                        let v = ib[iv.index(0, iy, 0)];
                        let mut k = vol.index(0, iy, 0);
                        for _iz in 0..vol.size_z {
                            for _ix in 0..vol.size_x {
                                out[k] = v;
                                k += vol.size_y as usize;
                            }
                        }
                    }
                    c.give(ib);
                }
            }
            S::FindTopSurface { density, upper, lower, cell_height } => {
                assert!(vol.size_y == 1, "Cannot sample with sizeY={}", vol.size_y);
                upper.volume(p, c, out, vol);
                let mut k = 0;
                for iz in 0..vol.size_z {
                    let bz = vol.block_z(iz);
                    for ix in 0..vol.size_x {
                        let bx = vol.block_x(ix);
                        let ub = out[k];
                        out[k] = find_surface_from(p, c, density, *lower, *cell_height, bx, bz, ub) as f32;
                        k += 1;
                    }
                }
            }
        }
    }
}

/// `IntervalSelectFunction.Sampler.selectSamplerIndex`.
#[inline(always)]
fn select_index(thresholds: &[f32], count: usize, v: f32) -> usize {
    for (i, t) in thresholds.iter().enumerate() {
        if v < *t {
            return i;
        }
    }
    count - 1
}

/// `FindTopSurfaceFunction.Sampler.findSurfaceFrom`.
#[allow(clippy::too_many_arguments)]
fn find_surface_from(p: &Program, c: &mut Ctx, density: &S, lower: i32, cell_height: i32, x: i32, z: i32, upper: f32) -> i32 {
    let top = mth::floor_f(upper / cell_height as f32).wrapping_mul(cell_height);
    if top <= lower {
        return lower;
    }
    let mut probe = top;
    while probe >= lower {
        if density.value(p, c, x, probe, z) > 0.0 {
            return probe;
        }
        probe -= cell_height;
    }
    lower
}

/// `InterpolatedFunction.Sampler.sampleVolume`.
#[allow(clippy::too_many_arguments)]
fn interpolated_volume(p: &Program, c: &mut Ctx, input: &S, cxz: i32, cy: i32, inv_xz: f32, inv_y: f32, out: &mut [f32], vol: &Volume) {
    if (vol.step_x == cxz || vol.size_x == 1)
        && (vol.step_y == cy || vol.size_y == 1)
        && (vol.step_z == cxz || vol.size_z == 1)
        && vol.min_x.rem_euclid(cxz) == 0
        && vol.min_y.rem_euclid(cy) == 0
        && vol.min_z.rem_euclid(cxz) == 0
    {
        input.volume(p, c, out, vol);
    } else if vol.step_x == 1 && vol.step_y == 1 && vol.step_z == 1 {
        interpolated_block_step(p, c, input, cxz, cy, inv_xz, inv_y, out, vol);
    } else {
        let bv = Volume::new(vol.size_x * vol.step_x, vol.size_y * vol.step_y, vol.size_z * vol.step_z, vol.min_x, vol.min_y, vol.min_z, 1, 1, 1);
        let mut bb = c.take(bv.size());
        interpolated_block_step(p, c, input, cxz, cy, inv_xz, inv_y, &mut bb, &bv);
        for iz in 0..vol.size_z {
            for ix in 0..vol.size_x {
                for iy in 0..vol.size_y {
                    out[vol.index(ix, iy, iz)] = bb[bv.index(ix * vol.step_x, iy * vol.step_y, iz * vol.step_z)];
                }
            }
        }
        c.give(bb);
    }
}

#[allow(clippy::too_many_arguments)]
fn interpolated_block_step(p: &Program, c: &mut Ctx, input: &S, cxz: i32, cy: i32, inv_xz: f32, inv_y: f32, out: &mut [f32], vol: &Volume) {
    let min_cx = vol.min_x.div_euclid(cxz);
    let min_cy = vol.min_y.div_euclid(cy);
    let min_cz = vol.min_z.div_euclid(cxz);
    let max_cx = vol.max_block_x().div_euclid(cxz);
    let max_cy = vol.max_block_y().div_euclid(cy);
    let max_cz = vol.max_block_z().div_euclid(cxz);
    let ccx = max_cx - min_cx + 1;
    let ccy = max_cy - min_cy + 1;
    let ccz = max_cz - min_cz + 1;
    let cv = Volume::new(
        if vol.max_block_x().rem_euclid(cxz) == 0 { ccx } else { ccx + 1 },
        if vol.max_block_y().rem_euclid(cy) == 0 { ccy } else { ccy + 1 },
        if vol.max_block_z().rem_euclid(cxz) == 0 { ccz } else { ccz + 1 },
        min_cx * cxz,
        min_cy * cy,
        min_cz * cxz,
        cxz,
        cy,
        cxz,
    );
    let mut cb = c.take(cv.size());
    input.volume(p, c, &mut cb, &cv);
    for cz in 0..ccz {
        let ncz = (cz + 1).min(cv.size_z - 1);
        for cx in 0..ccx {
            let ncx = (cx + 1).min(cv.size_x - 1);
            let mut v000 = cb[cv.index(cx, 0, cz)];
            let mut v100 = cb[cv.index(ncx, 0, cz)];
            let mut v001 = cb[cv.index(cx, 0, ncz)];
            let mut v101 = cb[cv.index(ncx, 0, ncz)];
            for cyi in 0..ccy {
                let ncy = (cyi + 1).min(cv.size_y - 1);
                let v010 = cb[cv.index(cx, ncy, cz)];
                let v110 = cb[cv.index(ncx, ncy, cz)];
                let v011 = cb[cv.index(cx, ncy, ncz)];
                let v111 = cb[cv.index(ncx, ncy, ncz)];
                // fillCell
                let cox = cv.block_x(cx) - vol.min_x;
                let coy = cv.block_y(cyi) - vol.min_y;
                let coz = cv.block_z(cz) - vol.min_z;
                let x0 = 0.max(-cox);
                let y0 = 0.max(-coy);
                let z0 = 0.max(-coz);
                let x1 = cxz.min(vol.size_x - cox) - 1;
                let y1 = cy.min(vol.size_y - coy) - 1;
                let z1 = cxz.min(vol.size_z - coz) - 1;
                for z in z0..=z1 {
                    let oz = coz + z;
                    let az = z as f32 * inv_xz;
                    let v00 = lerp(az, v000, v001);
                    let v01 = lerp(az, v010, v011);
                    let v10 = lerp(az, v100, v101);
                    let v11 = lerp(az, v110, v111);
                    for x in x0..=x1 {
                        let ox = cox + x;
                        let ax = x as f32 * inv_xz;
                        let v0 = lerp(ax, v00, v10);
                        let v1 = lerp(ax, v01, v11);
                        let step = (v1 - v0) * inv_y;
                        let mut value = v0 + step * y0 as f32;
                        let mut k = vol.index(ox, coy + y0, oz);
                        for _y in y0..=y1 {
                            out[k] = value;
                            k += 1;
                            value += step;
                        }
                    }
                }
                v000 = v010;
                v100 = v110;
                v001 = v011;
                v101 = v111;
            }
        }
    }
    c.give(cb);
}

/// The compile step (`compileSampler` of every density function) for one world: its noises are
/// instantiated from the world's `RandomState` random (`fromHashOf(noise id)`), the blended
/// noise from `fromHashOf("minecraft:terrain")`.
pub struct Compiler<'a> {
    pub opt: Optimizer<'a>,
    random: PosFactory,
    noises: HashMap<String, Arc<NoiseStack>>,
    compiled_caches: Vec<Option<S>>,
}

impl<'a> Compiler<'a> {
    pub fn new(reg: &'a Registry, random: PosFactory) -> Self {
        Compiler { opt: Optimizer::new(reg), random, noises: HashMap::new(), compiled_caches: Vec::new() }
    }

    /// `RandomState.getSampler(function)`: optimize then compile.
    pub fn sampler(&mut self, f: &Df) -> Result<S> {
        let optimized = self.opt.optimize(f)?;
        self.compile(&optimized)
    }

    /// The program: every cache input, compiled.
    pub fn finish(mut self) -> Result<Program> {
        let mut caches = Vec::new();
        for id in 0..self.opt.cache_inputs.len() {
            if self.compiled_caches.get(id).and_then(|c| c.as_ref()).is_none() {
                self.compile_cache(id)?;
            }
            caches.push(self.compiled_caches[id].clone().unwrap());
        }
        Ok(Program { caches })
    }

    fn noise(&mut self, name: &str) -> Result<Arc<NoiseStack>> {
        if let Some(n) = self.noises.get(name) {
            return Ok(n.clone());
        }
        let params = self.opt.reg.noises.get(name).ok_or_else(|| anyhow!("unknown noise {name}"))?;
        let mut r = self.random.from_hash_of(name);
        let n = Arc::new(params.create(&mut r));
        self.noises.insert(name.to_string(), n.clone());
        Ok(n)
    }

    fn compile_cache(&mut self, id: usize) -> Result<()> {
        if self.compiled_caches.len() <= id {
            self.compiled_caches.resize(id + 1, None);
        }
        if self.compiled_caches[id].is_none() {
            let input = self.opt.cache_inputs[id].clone();
            let s = self.compile(&input)?;
            self.compiled_caches[id] = Some(s);
        }
        Ok(())
    }

    fn range(&self, f: &Df) -> Interval {
        f.range(self.opt.reg)
    }

    pub fn compile(&mut self, f: &Df) -> Result<S> {
        let b = |s: S| Box::new(s);
        Ok(match f {
            Df::Const(v) => S::Const(*v),
            Df::Ref(name) => bail!("unresolved reference {name} at compile time"),
            Df::Noise { noise, xz_scale, y_scale, shift_x, shift_y, shift_z } => {
                let n = self.noise(noise)?;
                let zero = Df::Const(0.0);
                let is_zero = |d: &Df| matches!(d, Df::Const(v) if v.to_bits() == 0.0f32.to_bits()) && *d == zero;
                if is_zero(shift_x) && is_zero(shift_y) && is_zero(shift_z) {
                    S::Noise { noise: n, xz: *xz_scale, y: *y_scale }
                } else {
                    let sx = self.compile(shift_x)?;
                    let sz = self.compile(shift_z)?;
                    if is_zero(shift_y) {
                        S::ShiftedXz { sx: b(sx), sz: b(sz), noise: n, xz: *xz_scale, y: *y_scale }
                    } else {
                        let sy = self.compile(shift_y)?;
                        S::ShiftedXyz { sx: b(sx), sy: b(sy), sz: b(sz), noise: n, xz: *xz_scale, y: *y_scale }
                    }
                }
            }
            Df::ShiftA(name) => S::ConstMul(b(S::Noise { noise: self.noise(name)?, xz: 0.25, y: 0.0 }), 4.0),
            Df::ShiftB(name) => S::ShiftB(self.noise(name)?),
            Df::Shift(name) => S::ConstMul(b(S::Noise { noise: self.noise(name)?, xz: 0.25, y: 0.25 }), 4.0),
            Df::Gradient { axis, tiling, from, to, from_value, to_value } => {
                let range = to - from;
                let factor = (to_value - from_value) / range as f32;
                let kind = match tiling {
                    Tiling::ClampToEdge => GradKind::Clamped { min_c: (*from).min(*to), max_c: (*from).max(*to) },
                    Tiling::Repeat => GradKind::Repeat { range },
                    Tiling::MirroredRepeat => GradKind::Mirrored { range },
                };
                S::Gradient { axis: *axis, kind, from: *from, from_value: *from_value, factor }
            }
            Df::Unary(op, i) => S::Unary(*op, b(self.compile(i)?)),
            Df::Binary(op, l, r) => {
                let ls = self.compile(l)?;
                let rs = self.compile(r)?;
                let lc = if let Df::Const(v) = **l { Some(v) } else { None };
                let rc = if let Df::Const(v) = **r { Some(v) } else { None };
                match op {
                    BinOp::Add => match (lc, rc) {
                        (Some(k), _) => S::ConstAdd(b(rs), k),
                        (_, Some(k)) => S::ConstAdd(b(ls), k),
                        _ => S::Add(b(ls), b(rs)),
                    },
                    BinOp::Sub => match (lc, rc) {
                        (Some(k), _) => S::ConstSub(k, b(rs)),
                        (_, Some(k)) => S::ConstAdd(b(ls), -k),
                        _ => S::Sub(b(ls), b(rs)),
                    },
                    BinOp::Mul => match (lc, rc) {
                        (Some(k), _) => S::ConstMul(b(rs), k),
                        (_, Some(k)) => S::ConstMul(b(ls), k),
                        _ => S::Mul(b(ls), b(rs)),
                    },
                    BinOp::Div => match (lc, rc) {
                        (Some(k), _) => S::ConstDiv(k, b(rs)),
                        (_, Some(k)) => S::ConstMul(b(ls), 1.0 / k),
                        _ => S::Div(b(ls), b(rs)),
                    },
                    BinOp::Min => {
                        let (lr, rr) = (self.range(l), self.range(r));
                        if lr.max < rr.min {
                            ls
                        } else if rr.max < lr.min {
                            rs
                        } else {
                            match (lc, rc) {
                                (Some(k), _) => S::ConstMin(b(rs), k),
                                (_, Some(k)) => S::ConstMin(b(ls), k),
                                _ => S::Min(b(ls), b(rs), rr.min),
                            }
                        }
                    }
                    BinOp::Max => {
                        let (lr, rr) = (self.range(l), self.range(r));
                        if lr.min > rr.max {
                            ls
                        } else if rr.min > lr.max {
                            rs
                        } else {
                            match (lc, rc) {
                                (Some(k), _) => S::ConstMax(b(rs), k),
                                (_, Some(k)) => S::ConstMax(b(ls), k),
                                _ => S::Max(b(ls), b(rs), rr.max),
                            }
                        }
                    }
                }
            }
            Df::Spline(sp) => {
                let mut coord_fns: Vec<Df> = Vec::new();
                let mut coords: Vec<S> = Vec::new();
                let spline = self.compile_spline(sp, &mut coord_fns, &mut coords)?;
                S::Spline { spline: Box::new(spline), coords }
            }
            Df::Lerp(a, fst, snd) => {
                let a_s = self.compile(a)?;
                let f_s = self.compile(fst)?;
                let s_s = self.compile(snd)?;
                if let Df::Const(k) = **fst {
                    S::LerpConstFirst(b(a_s), k, b(s_s))
                } else if let Df::Const(k) = **snd {
                    S::LerpConstSecond(b(a_s), b(f_s), k)
                } else {
                    S::Lerp(b(a_s), b(f_s), b(s_s))
                }
            }
            Df::Clamp(i, min, max) => S::Clamp(b(self.compile(i)?), *min, *max),
            Df::RangeChoice { input, min, max, in_range, out_range } => {
                let is = self.compile(input)?;
                if let (Df::Const(a), Df::Const(o)) = (&**in_range, &**out_range) {
                    S::RangeChoiceConst { input: b(is), min: *min, max: *max, in_range: *a, out_range: *o }
                } else {
                    let ins = self.compile(in_range)?;
                    let outs = self.compile(out_range)?;
                    S::RangeChoice { input: b(is), min: *min, max: *max, in_range: b(ins), out_range: b(outs) }
                }
            }
            Df::IntervalSelect { input, thresholds, functions } => {
                let is = self.compile(input)?;
                if thresholds.len() == 1 {
                    let below = self.compile(&functions[0])?;
                    let above = self.compile(functions.last().unwrap())?;
                    S::SingleThreshold { input: b(is), threshold: thresholds[0], below: b(below), above: b(above) }
                } else {
                    let samplers = functions.iter().map(|f| self.compile(f)).collect::<Result<Vec<_>>>()?;
                    S::IntervalSelect { input: b(is), thresholds: thresholds.clone(), samplers }
                }
            }
            Df::Cache(_) => bail!("Cannot compile cache before it has been deduplicated"),
            Df::Prepared { id, .. } => {
                self.compile_cache(*id)?;
                S::Cache(*id)
            }
            // no blender in a new world: blend_density is its input, blend_alpha 1, blend_offset 0
            Df::BlendDensity(i) => self.compile(i)?,
            Df::BlendAlpha => S::Const(1.0),
            Df::BlendOffset => S::Const(0.0),
            // no structures: the beardifier's context field is unset, its fallback is 0
            Df::Beardifier => S::Const(0.0),
            Df::Interpolated { input, cell_xz, cell_y } => {
                S::Interpolated { input: b(self.compile(input)?), cxz: *cell_xz, cy: *cell_y, inv_xz: 1.0 / *cell_xz as f32, inv_y: 1.0 / *cell_y as f32 }
            }
            Df::Slice { axis, coordinate, input } => {
                if let Df::Slice { axis: inner_axis, coordinate: inner_c, input: inner } = &**input
                    && ((*axis == Axis::X && *inner_axis == Axis::Z) || (*axis == Axis::Z && *inner_axis == Axis::X))
                {
                    let (x, z) = if *axis == Axis::X { (*coordinate, *inner_c) } else { (*inner_c, *coordinate) };
                    return Ok(S::SliceXz(b(self.compile(inner)?), x, z));
                }
                let i = self.compile(input)?;
                match axis {
                    Axis::X => S::SliceX(b(i), *coordinate),
                    Axis::Y => S::SliceY(b(i), *coordinate),
                    Axis::Z => S::SliceZ(b(i), *coordinate),
                }
            }
            Df::FindTopSurface { density, upper, lower, cell_height } => {
                let d = self.compile(density)?;
                let u = self.compile(upper)?;
                S::SliceY(b(S::FindTopSurface { density: b(d), upper: b(u), lower: *lower, cell_height: *cell_height }), 0)
            }
            Df::BlendedNoise { xz_scale, y_scale, xz_factor, y_factor, smear } => {
                let mut r = self.random.from_hash_of("minecraft:terrain");
                let xz_mult = 684.412 * xz_scale;
                let y_mult = 684.412 * y_scale;
                let limit_smear = y_mult * smear;
                let main_smear = limit_smear / y_factor;
                let min_limit = Arc::new(create_fbm(&mut r, -15, limit_smear, 0.99998474_f32 as f64));
                let max_limit = Arc::new(create_fbm(&mut r, -15, limit_smear, 0.99998474_f32 as f64));
                let main = Arc::new(create_fbm(&mut r, -7, main_smear, 12.75));
                let min_s = S::Noise { noise: min_limit, xz: xz_mult, y: y_mult };
                let max_s = S::Noise { noise: max_limit, xz: xz_mult, y: y_mult };
                let main_s = S::Noise { noise: main, xz: xz_mult / xz_factor, y: y_mult / y_factor };
                let choice = S::Clamp(b(S::ConstAdd(b(main_s), 0.5)), 0.0, 1.0);
                S::Lerp(b(choice), b(min_s), b(max_s))
            }
        })
    }

    fn compile_spline(&mut self, sp: &Spline, coord_fns: &mut Vec<Df>, coords: &mut Vec<S>) -> Result<SplineS> {
        Ok(match sp {
            Spline::Const(v) => SplineS::Const(*v),
            Spline::Multi { coord, locations, values, derivatives } => {
                let idx = match coord_fns.iter().position(|c| c == coord) {
                    Some(i) => i,
                    None => {
                        let s = self.compile(coord)?;
                        coord_fns.push(coord.clone());
                        coords.push(s);
                        coords.len() - 1
                    }
                };
                let values = values.iter().map(|v| self.compile_spline(v, coord_fns, coords)).collect::<Result<Vec<_>>>()?;
                SplineS::Multi { coord: idx, locations: locations.clone(), values, derivatives: derivatives.clone() }
            }
        })
    }
}
