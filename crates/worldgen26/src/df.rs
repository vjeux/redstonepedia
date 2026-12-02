//! Density functions as the datapack declares them (`densityfunction/**`), and the compiler's
//! rewrite (`DensityFunctionCompiler`): references inlined, every `cache` deduplicated by its input
//! into one cache id, and `DfRewriteRule.SLICE_UNIFORM_AXES` (a function that ignores an axis its
//! parent uses is wrapped in a `slice` at coordinate 0 of that axis). The value ranges
//! (`range()`) and domain axes (`domainAxes()`) the compiler reads are ported too.

use crate::interval::{self, Interval};
use crate::json::Json;
use crate::noise::{NoiseParams, fbm_range};
use anyhow::{Context, Result, anyhow, bail};
use std::collections::HashMap;

pub const AXIS_X: u8 = 1;
pub const AXIS_Y: u8 = 2;
pub const AXIS_Z: u8 = 4;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Axis {
    X,
    Y,
    Z,
}

impl Axis {
    pub fn bit(self) -> u8 {
        match self {
            Axis::X => AXIS_X,
            Axis::Y => AXIS_Y,
            Axis::Z => AXIS_Z,
        }
    }

    pub fn choose(self, x: i32, y: i32, z: i32) -> i32 {
        match self {
            Axis::X => x,
            Axis::Y => y,
            Axis::Z => z,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tiling {
    ClampToEdge,
    Repeat,
    MirroredRepeat,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UnaryOp {
    Abs,
    Square,
    Cube,
    Sqrt,
    HalfNegative,
    QuarterNegative,
    Reciprocal,
    Negate,
    Squeeze,
    Log,
    Sign,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BinOp {
    Add,
    Sub,
    Mul,
    Div,
    Min,
    Max,
}

/// `CubicSpline<SplineFunction.Coordinate>`.
#[derive(Clone, Debug, PartialEq)]
pub enum Spline {
    Const(f32),
    Multi { coord: Df, locations: Vec<f32>, values: Vec<Spline>, derivatives: Vec<f32> },
}

#[derive(Clone, Debug, PartialEq)]
pub enum Df {
    Const(f32),
    /// `DensityFunctions.HolderHolder` of a registry reference.
    Ref(String),
    Noise { noise: String, xz_scale: f64, y_scale: f64, shift_x: Box<Df>, shift_y: Box<Df>, shift_z: Box<Df> },
    ShiftA(String),
    ShiftB(String),
    Shift(String),
    Gradient { axis: Axis, tiling: Tiling, from: i32, to: i32, from_value: f32, to_value: f32 },
    Unary(UnaryOp, Box<Df>),
    Binary(BinOp, Box<Df>, Box<Df>),
    Spline(Box<Spline>),
    Lerp(Box<Df>, Box<Df>, Box<Df>),
    Clamp(Box<Df>, f32, f32),
    RangeChoice { input: Box<Df>, min: f32, max: f32, in_range: Box<Df>, out_range: Box<Df> },
    IntervalSelect { input: Box<Df>, thresholds: Vec<f32>, functions: Vec<Df> },
    Cache(Box<Df>),
    BlendDensity(Box<Df>),
    Interpolated { input: Box<Df>, cell_xz: i32, cell_y: i32 },
    Slice { axis: Axis, coordinate: i32, input: Box<Df> },
    FindTopSurface { density: Box<Df>, upper: Box<Df>, lower: i32, cell_height: i32 },
    BlendedNoise { xz_scale: f64, y_scale: f64, xz_factor: f64, y_factor: f64, smear: f64 },
    BlendAlpha,
    BlendOffset,
    Beardifier,
    /// `DensityFunctionCompiler.PreparedCache` (compared by id).
    Prepared { id: usize, range: Interval, axes: u8 },
}

/// The worldgen registries this port reads: density functions and noise parameters by id.
#[derive(Clone, Debug, Default)]
pub struct Registry {
    pub functions: HashMap<String, Df>,
    pub noises: HashMap<String, NoiseParams>,
}

fn qualify(id: &str) -> String {
    if id.contains(':') { id.to_string() } else { format!("minecraft:{id}") }
}

fn f32_field(j: &Json, key: &str) -> Result<f32> {
    j.get(key).and_then(Json::as_f32).ok_or_else(|| anyhow!("missing float field {key}"))
}

fn f64_field(j: &Json, key: &str) -> Result<f64> {
    j.get(key).and_then(Json::as_f64).ok_or_else(|| anyhow!("missing double field {key}"))
}

fn i32_field(j: &Json, key: &str) -> Result<i32> {
    j.get(key).and_then(Json::as_i32).ok_or_else(|| anyhow!("missing int field {key}"))
}

fn df_field(j: &Json, key: &str) -> Result<Box<Df>> {
    Ok(Box::new(Df::parse(j.get(key).ok_or_else(|| anyhow!("missing field {key}"))?)?))
}

fn axis_field(j: &Json) -> Result<Axis> {
    Ok(match j.get("axis").and_then(Json::as_str) {
        Some("x") => Axis::X,
        Some("y") => Axis::Y,
        Some("z") => Axis::Z,
        a => bail!("bad axis {a:?}"),
    })
}

impl NoiseParams {
    /// `NormalNoise.Parameters.CODEC`.
    pub fn parse(j: &Json) -> Result<NoiseParams> {
        if let Some(n) = j.get("normalize")
            && *n != Json::Bool(true)
        {
            bail!("only the default normalization is ported (normalize = {})", n.to_text());
        }
        Ok(NoiseParams {
            base_amplitude: j.get("base_amplitude").map(|v| v.as_f64().ok_or_else(|| anyhow!("bad base_amplitude"))).transpose()?.unwrap_or(1.0),
            base_octave: i32_field(j, "base_octave")?,
            octave_count: j.get("octave_count").map(|v| v.as_i32().ok_or_else(|| anyhow!("bad octave_count"))).transpose()?.unwrap_or(1),
            amplitude_modifiers: match j.get("amplitude_modifiers") {
                Some(a) => a.as_array().ok_or_else(|| anyhow!("bad amplitude_modifiers"))?.iter().map(|v| v.as_f64().ok_or_else(|| anyhow!("bad amplitude"))).collect::<Result<_>>()?,
                None => Vec::new(),
            },
        })
    }
}

impl Spline {
    fn parse(j: &Json) -> Result<Spline> {
        if let Some(v) = j.as_f32() {
            return Ok(Spline::Const(v));
        }
        let coord = Df::parse(j.get("coordinate").context("spline coordinate")?)?;
        let points = j.get("points").and_then(Json::as_array).context("spline points")?;
        if points.is_empty() {
            bail!("a multipoint spline needs points");
        }
        let mut locations = Vec::new();
        let mut values = Vec::new();
        let mut derivatives = Vec::new();
        for p in points {
            locations.push(f32_field(p, "location")?);
            values.push(Spline::parse(p.get("value").context("spline point value")?)?);
            derivatives.push(f32_field(p, "derivative")?);
        }
        Ok(Spline::Multi { coord, locations, values, derivatives })
    }

    fn map_coords(&self, f: &mut dyn FnMut(&Df) -> Df) -> Spline {
        match self {
            Spline::Const(v) => Spline::Const(*v),
            Spline::Multi { coord, locations, values, derivatives } => Spline::Multi {
                coord: f(coord),
                locations: locations.clone(),
                values: values.iter().map(|v| v.map_coords(f)).collect(),
                derivatives: derivatives.clone(),
            },
        }
    }

    fn for_each_coord(&self, f: &mut dyn FnMut(&Df)) {
        if let Spline::Multi { coord, values, .. } = self {
            f(coord);
            for v in values {
                v.for_each_coord(f);
            }
        }
    }

    /// `CubicSpline.range()`.
    fn range(&self, reg: &Registry) -> Interval {
        match self {
            Spline::Const(v) => Interval::exact(*v),
            Spline::Multi { coord, locations, values, derivatives } => {
                let last = locations.len() - 1;
                let mut min_value = f32::INFINITY;
                let mut max_value = f32::NEG_INFINITY;
                let input = coord.range(reg);
                if input.nai {
                    return input;
                }
                let linear_extend = |input: f32, value: f32, index: usize| -> f32 {
                    let d = derivatives[index];
                    if d == 0.0 { value } else { value + d * (input - locations[index]) }
                };
                if input.min < locations[0] {
                    let first = values[0].range(reg);
                    let e1 = linear_extend(input.min, first.min, 0);
                    let e2 = linear_extend(input.min, first.max, 0);
                    min_value = crate::mth::jmin(min_value, crate::mth::jmin(e1, e2));
                    max_value = crate::mth::jmax(max_value, crate::mth::jmax(e1, e2));
                }
                if input.max > locations[last] {
                    let lr = values[last].range(reg);
                    let e1 = linear_extend(input.max, lr.min, last);
                    let e2 = linear_extend(input.max, lr.max, last);
                    min_value = crate::mth::jmin(min_value, crate::mth::jmin(e1, e2));
                    max_value = crate::mth::jmax(max_value, crate::mth::jmax(e1, e2));
                }
                let ranges: Vec<Interval> = values.iter().map(|v| v.range(reg)).collect();
                for r in &ranges {
                    min_value = crate::mth::jmin(min_value, r.min);
                    max_value = crate::mth::jmax(max_value, r.max);
                }
                for i in 0..last {
                    let x1 = locations[i];
                    let x2 = locations[i + 1];
                    let x_diff = x2 - x1;
                    let (min1, max1) = (ranges[i].min, ranges[i].max);
                    let (min2, max2) = (ranges[i + 1].min, ranges[i + 1].max);
                    let d1 = derivatives[i];
                    let d2 = derivatives[i + 1];
                    if d1 != 0.0 || d2 != 0.0 {
                        let p1 = d1 * x_diff;
                        let p2 = d2 * x_diff;
                        let min_lerp1 = crate::mth::jmin(min1, min2);
                        let max_lerp1 = crate::mth::jmax(max1, max2);
                        let min_a = p1 - max2 + min1;
                        let max_a = p1 - min2 + max1;
                        let min_b = -p2 + min2 - max1;
                        let max_b = -p2 + max2 - min1;
                        let min_lerp2 = crate::mth::jmin(min_a, min_b);
                        let max_lerp2 = crate::mth::jmax(max_a, max_b);
                        min_value = crate::mth::jmin(min_value, min_lerp1 + 0.25 * min_lerp2);
                        max_value = crate::mth::jmax(max_value, max_lerp1 + 0.25 * max_lerp2);
                    }
                }
                Interval::of(min_value, max_value)
            }
        }
    }
}

impl Df {
    pub fn zero() -> Df {
        Df::Const(0.0)
    }

    /// `DensityFunction.CODEC`: a number (constant), a string (reference) or a typed object.
    pub fn parse(j: &Json) -> Result<Df> {
        if let Some(v) = j.as_f32() {
            return Ok(Df::Const(v));
        }
        if let Some(name) = j.as_str() {
            return Ok(Df::Ref(qualify(name)));
        }
        let ty = j.get("type").and_then(Json::as_str).ok_or_else(|| anyhow!("density function without a type: {}", j.to_text()))?;
        let ty = ty.strip_prefix("minecraft:").unwrap_or(ty);
        let noise_name = |j: &Json| -> Result<String> { Ok(qualify(j.get("noise").and_then(Json::as_str).context("noise reference")?)) };
        let unary = |op: UnaryOp| -> Result<Df> { Ok(Df::Unary(op, df_field(j, "input")?)) };
        let binary = |op: BinOp| -> Result<Df> { Ok(Df::Binary(op, df_field(j, "left")?, df_field(j, "right")?)) };
        Ok(match ty {
            "constant" => Df::Const(f32_field(j, "value")?),
            "noise" => Df::Noise {
                noise: noise_name(j)?,
                xz_scale: f64_field(j, "xz_scale")?,
                y_scale: f64_field(j, "y_scale")?,
                shift_x: if j.get("shift_x").is_some() { df_field(j, "shift_x")? } else { Box::new(Df::zero()) },
                shift_y: if j.get("shift_y").is_some() { df_field(j, "shift_y")? } else { Box::new(Df::zero()) },
                shift_z: if j.get("shift_z").is_some() { df_field(j, "shift_z")? } else { Box::new(Df::zero()) },
            },
            "shift_a" => Df::ShiftA(noise_name(j)?),
            "shift_b" => Df::ShiftB(noise_name(j)?),
            "shift" => Df::Shift(noise_name(j)?),
            "gradient" => {
                let tiling = match j.get("tiling").and_then(Json::as_str) {
                    None | Some("clamp_to_edge") => Tiling::ClampToEdge,
                    Some("repeat") => Tiling::Repeat,
                    Some("mirrored_repeat") => Tiling::MirroredRepeat,
                    Some(t) => bail!("bad tiling {t}"),
                };
                Df::Gradient {
                    axis: axis_field(j)?,
                    tiling,
                    from: i32_field(j, "from_coordinate")?,
                    to: i32_field(j, "to_coordinate")?,
                    from_value: f32_field(j, "from_value")?,
                    to_value: f32_field(j, "to_value")?,
                }
            }
            "abs" => unary(UnaryOp::Abs)?,
            "square" => unary(UnaryOp::Square)?,
            "cube" => unary(UnaryOp::Cube)?,
            "sqrt" => unary(UnaryOp::Sqrt)?,
            "half_negative" => unary(UnaryOp::HalfNegative)?,
            "quarter_negative" => unary(UnaryOp::QuarterNegative)?,
            "reciprocal" => unary(UnaryOp::Reciprocal)?,
            "negate" => unary(UnaryOp::Negate)?,
            "squeeze" => unary(UnaryOp::Squeeze)?,
            "log" => unary(UnaryOp::Log)?,
            "sign" => unary(UnaryOp::Sign)?,
            "add" => binary(BinOp::Add)?,
            "sub" => binary(BinOp::Sub)?,
            "mul" => binary(BinOp::Mul)?,
            "div" => binary(BinOp::Div)?,
            "min" => binary(BinOp::Min)?,
            "max" => binary(BinOp::Max)?,
            "spline" => Df::Spline(Box::new(Spline::parse(j.get("spline").context("spline")?)?)),
            "lerp" => Df::Lerp(df_field(j, "alpha")?, df_field(j, "first")?, df_field(j, "second")?),
            "clamp" => Df::Clamp(df_field(j, "input")?, f32_field(j, "min")?, f32_field(j, "max")?),
            "range_choice" => Df::RangeChoice {
                input: df_field(j, "input")?,
                min: f32_field(j, "min_inclusive")?,
                max: f32_field(j, "max_exclusive")?,
                in_range: df_field(j, "when_in_range")?,
                out_range: df_field(j, "when_out_of_range")?,
            },
            "interval_select" => Df::IntervalSelect {
                input: df_field(j, "input")?,
                thresholds: j.get("thresholds").and_then(Json::as_array).context("thresholds")?.iter().map(|v| v.as_f32().context("threshold")).collect::<Result<_>>()?,
                functions: j.get("functions").and_then(Json::as_array).context("functions")?.iter().map(Df::parse).collect::<Result<_>>()?,
            },
            "cache" => Df::Cache(df_field(j, "input")?),
            "blend_density" => Df::BlendDensity(df_field(j, "input")?),
            "interpolated" => Df::Interpolated { input: df_field(j, "input")?, cell_xz: i32_field(j, "cell_size_xz")?, cell_y: i32_field(j, "cell_size_y")? },
            "slice" => Df::Slice { axis: axis_field(j)?, coordinate: i32_field(j, "coordinate")?, input: df_field(j, "input")? },
            "find_top_surface" => Df::FindTopSurface {
                density: df_field(j, "density")?,
                upper: df_field(j, "upper_bound")?,
                lower: i32_field(j, "lower_bound")?,
                cell_height: i32_field(j, "cell_height")?,
            },
            "old_blended_noise" => Df::BlendedNoise {
                xz_scale: f64_field(j, "xz_scale")?,
                y_scale: f64_field(j, "y_scale")?,
                xz_factor: f64_field(j, "xz_factor")?,
                y_factor: f64_field(j, "y_factor")?,
                smear: f64_field(j, "smear_scale_multiplier")?,
            },
            "blend_alpha" => Df::BlendAlpha,
            "blend_offset" => Df::BlendOffset,
            "beardifier" => Df::Beardifier,
            t => bail!("density function type {t} is not ported"),
        })
    }

    /// `DensityFunction.domainAxes()`.
    pub fn axes(&self, reg: &Registry) -> u8 {
        match self {
            Df::Const(_) => 0,
            Df::Ref(name) => reg.functions.get(name).map_or(7, |f| f.axes(reg)),
            Df::Noise { xz_scale, y_scale, shift_x, shift_y, shift_z, .. } => {
                let mut a = 7u8;
                if *y_scale == 0.0 {
                    a &= !AXIS_Y;
                }
                if *xz_scale == 0.0 {
                    a &= !(AXIS_X | AXIS_Z);
                }
                a | shift_x.axes(reg) | shift_y.axes(reg) | shift_z.axes(reg)
            }
            Df::ShiftA(_) | Df::ShiftB(_) => 5,
            Df::Shift(_) => 7,
            Df::Gradient { axis, .. } => axis.bit(),
            Df::Unary(_, i) | Df::Clamp(i, _, _) | Df::Cache(i) | Df::BlendDensity(i) | Df::Interpolated { input: i, .. } => i.axes(reg),
            Df::Binary(_, l, r) => l.axes(reg) | r.axes(reg),
            Df::Spline(s) => {
                let mut a = 0u8;
                s.for_each_coord(&mut |c| a |= c.axes(reg));
                a
            }
            Df::Lerp(a, b, c) => a.axes(reg) | b.axes(reg) | c.axes(reg),
            Df::RangeChoice { input, in_range, out_range, .. } => input.axes(reg) | in_range.axes(reg) | out_range.axes(reg),
            Df::IntervalSelect { input, functions, .. } => functions.iter().fold(input.axes(reg), |a, f| a | f.axes(reg)),
            Df::Slice { axis, input, .. } => input.axes(reg) & !axis.bit(),
            Df::FindTopSurface { density, upper, .. } => (density.axes(reg) | upper.axes(reg)) & !AXIS_Y,
            Df::BlendedNoise { .. } => 7,
            Df::BlendAlpha | Df::BlendOffset => 5,
            Df::Beardifier => 7,
            Df::Prepared { axes, .. } => *axes,
        }
    }

    /// `DensityFunction.range()`.
    pub fn range(&self, reg: &Registry) -> Interval {
        match self {
            Df::Const(v) => Interval::exact(*v),
            Df::Ref(name) => reg.functions.get(name).map_or(interval::INFINITE, |f| f.range(reg)),
            Df::Noise { noise, .. } => reg.noises.get(noise).map_or(interval::INFINITE, NoiseParams::range),
            Df::ShiftA(n) | Df::ShiftB(n) | Df::Shift(n) => Interval::mul(reg.noises.get(n).map_or(interval::INFINITE, NoiseParams::range), Interval::exact(4.0)),
            Df::Gradient { from_value, to_value, .. } => Interval::encapsulating2(*from_value, *to_value),
            Df::Unary(op, i) => {
                let r = i.range(reg);
                match op {
                    UnaryOp::Abs => Interval::abs(r),
                    UnaryOp::Square => Interval::square(r),
                    UnaryOp::Cube => Interval::map_monotonic(r, crate::mth::cube),
                    UnaryOp::Sqrt => Interval::pow_exact(r, 0.5),
                    UnaryOp::HalfNegative => Interval::map_monotonic(r, |v| if v > 0.0 { v } else { v * 0.5 }),
                    UnaryOp::QuarterNegative => Interval::map_monotonic(r, |v| if v > 0.0 { v } else { v * 0.25 }),
                    UnaryOp::Reciprocal => Interval::reciprocal(r),
                    UnaryOp::Negate => Interval::sub(Interval::exact(0.0), r),
                    UnaryOp::Squeeze => Interval::map_monotonic(r, squeeze),
                    UnaryOp::Log => Interval::log(r),
                    UnaryOp::Sign => Interval::sign(r),
                }
            }
            Df::Binary(op, l, r) => {
                let (l, r) = (l.range(reg), r.range(reg));
                match op {
                    BinOp::Add => Interval::add(l, r),
                    BinOp::Sub => Interval::sub(l, r),
                    BinOp::Mul => Interval::mul(l, r),
                    BinOp::Div => Interval::div(l, r),
                    BinOp::Min => Interval::min(l, r),
                    BinOp::Max => Interval::max(l, r),
                }
            }
            Df::Spline(s) => s.range(reg),
            Df::Lerp(a, b, c) => Interval::lerp(a.range(reg), b.range(reg), c.range(reg)),
            Df::Clamp(i, min, max) => Interval::clamp(i.range(reg), *min, *max),
            Df::RangeChoice { in_range, out_range, .. } => Interval::encapsulating_list(&[in_range.range(reg), out_range.range(reg)]),
            Df::IntervalSelect { functions, .. } => Interval::encapsulating_list(&functions.iter().map(|f| f.range(reg)).collect::<Vec<_>>()),
            Df::Cache(i) | Df::BlendDensity(i) | Df::Interpolated { input: i, .. } | Df::Slice { input: i, .. } => i.range(reg),
            Df::FindTopSurface { upper, lower, .. } => Interval::of(*lower as f32, crate::mth::jmax(*lower as f32, upper.range(reg).max)),
            Df::BlendedNoise { y_scale, smear, .. } => fbm_range(-15, 684.412 * y_scale * smear, 0.99998474_f32 as f64),
            Df::BlendAlpha => Interval::of(0.0, 1.0),
            Df::BlendOffset | Df::Beardifier => interval::INFINITE,
            Df::Prepared { range, .. } => *range,
        }
    }

    /// `rewriteChildren(rule)`.
    pub fn rewrite_children(&self, f: &mut dyn FnMut(&Df) -> Df) -> Df {
        let b = |d: Df| Box::new(d);
        match self {
            Df::Const(_)
            | Df::ShiftA(_)
            | Df::ShiftB(_)
            | Df::Shift(_)
            | Df::Gradient { .. }
            | Df::BlendedNoise { .. }
            | Df::BlendAlpha
            | Df::BlendOffset
            | Df::Beardifier
            | Df::Prepared { .. } => self.clone(),
            Df::Ref(_) => self.clone(),
            Df::Noise { noise, xz_scale, y_scale, shift_x, shift_y, shift_z } => Df::Noise {
                noise: noise.clone(),
                xz_scale: *xz_scale,
                y_scale: *y_scale,
                shift_x: b(f(shift_x)),
                shift_y: b(f(shift_y)),
                shift_z: b(f(shift_z)),
            },
            Df::Unary(op, i) => Df::Unary(*op, b(f(i))),
            Df::Binary(op, l, r) => {
                let l = f(l);
                let r = f(r);
                Df::Binary(*op, b(l), b(r))
            }
            Df::Spline(s) => Df::Spline(Box::new(s.map_coords(f))),
            Df::Lerp(a, x, y) => {
                let a = f(a);
                let x = f(x);
                let y = f(y);
                Df::Lerp(b(a), b(x), b(y))
            }
            Df::Clamp(i, min, max) => Df::Clamp(b(f(i)), *min, *max),
            Df::RangeChoice { input, min, max, in_range, out_range } => {
                let input = f(input);
                let in_range = f(in_range);
                let out_range = f(out_range);
                Df::RangeChoice { input: b(input), min: *min, max: *max, in_range: b(in_range), out_range: b(out_range) }
            }
            Df::IntervalSelect { input, thresholds, functions } => {
                let input = f(input);
                let functions = functions.iter().map(&mut *f).collect();
                Df::IntervalSelect { input: b(input), thresholds: thresholds.clone(), functions }
            }
            Df::Cache(i) => Df::Cache(b(f(i))),
            Df::BlendDensity(i) => Df::BlendDensity(b(f(i))),
            Df::Interpolated { input, cell_xz, cell_y } => Df::Interpolated { input: b(f(input)), cell_xz: *cell_xz, cell_y: *cell_y },
            Df::Slice { axis, coordinate, input } => Df::Slice { axis: *axis, coordinate: *coordinate, input: b(f(input)) },
            Df::FindTopSurface { density, upper, lower, cell_height } => {
                let density = f(density);
                let upper = f(upper);
                Df::FindTopSurface { density: b(density), upper: b(upper), lower: *lower, cell_height: *cell_height }
            }
        }
    }
}

/// `UnaryFunction.SqueezeSampler.apply`.
#[inline(always)]
pub fn squeeze(input: f32) -> f32 {
    let c = crate::mth::clamp(input, -1.0, 1.0);
    c / 2.0 - crate::mth::cube(c) / 24.0
}

/// `DfRewriteRule.SliceUniformAxes`.
pub fn slice_uniform_axes(parent: u8, f: &Df, reg: &Registry) -> Df {
    if matches!(f, Df::Const(_) | Df::Gradient { .. }) {
        return f.clone();
    }
    let domain = f.axes(reg);
    if parent == domain {
        f.rewrite_children(&mut |c| slice_uniform_axes(parent, c, reg))
    } else {
        let nf = f.rewrite_children(&mut |c| slice_uniform_axes(domain, c, reg));
        let removed = parent & !domain;
        remove_axes(nf, removed)
    }
}

fn remove_axes(mut f: Df, axes: u8) -> Df {
    let mut existing = 0u8;
    let mut cur = &f;
    while let Df::Slice { axis, input, .. } = cur {
        existing |= axis.bit();
        cur = input;
    }
    let filtered = axes & !existing;
    if filtered & AXIS_X != 0 {
        f = Df::Slice { axis: Axis::X, coordinate: 0, input: Box::new(f) };
    }
    if filtered & AXIS_Z != 0 {
        f = Df::Slice { axis: Axis::Z, coordinate: 0, input: Box::new(f) };
    }
    if filtered & AXIS_Y != 0 {
        f = Df::Slice { axis: Axis::Y, coordinate: 0, input: Box::new(f) };
    }
    f
}

/// `DensityFunctionCompiler`'s rewrite with its cache table: each distinct cache input (compared
/// as the datapack wrote it, before any rewrite) is one id; its rewritten input is kept here to
/// be compiled once.
pub struct Optimizer<'a> {
    pub reg: &'a Registry,
    prepared: Vec<(Df, Df)>,
    /// The rewritten input of cache id i.
    pub cache_inputs: Vec<Df>,
}

impl<'a> Optimizer<'a> {
    pub fn new(reg: &'a Registry) -> Self {
        Optimizer { reg, prepared: Vec::new(), cache_inputs: Vec::new() }
    }

    /// The compiler's `optimizerRule`: references and caches first, then the slices.
    pub fn optimize(&mut self, f: &Df) -> Result<Df> {
        let f1 = self.rule1(f)?;
        Ok(slice_uniform_axes(7, &f1, self.reg))
    }

    fn rule1(&mut self, f: &Df) -> Result<Df> {
        let f = match f {
            Df::Ref(name) => self.reg.functions.get(name).ok_or_else(|| anyhow!("unknown density function {name}"))?.clone(),
            other => other.clone(),
        };
        if let Df::Cache(input) = &f {
            return self.reuse_or_prepare_cache(input);
        }
        let mut err = None;
        let out = f.rewrite_children(&mut |c| match self.rule1(c) {
            Ok(v) => v,
            Err(e) => {
                err.get_or_insert(e);
                Df::zero()
            }
        });
        match err {
            Some(e) => Err(e),
            None => Ok(out),
        }
    }

    fn reuse_or_prepare_cache(&mut self, input: &Df) -> Result<Df> {
        if let Some((_, p)) = self.prepared.iter().find(|(k, _)| k == input) {
            return Ok(p.clone());
        }
        let id = self.cache_inputs.len();
        // reserve the id before the input is rewritten (nextCacheId++ comes first)
        self.cache_inputs.push(Df::zero());
        let rewritten = self.optimize(input)?;
        let prepared = Df::Prepared { id, range: rewritten.range(self.reg), axes: rewritten.axes(self.reg) };
        self.cache_inputs[id] = rewritten;
        self.prepared.push((input.clone(), prepared.clone()));
        Ok(prepared)
    }
}
