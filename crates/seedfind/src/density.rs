//! Data-driven density functions (`worldgen/density_function`, `noise_settings`), loaded from
//! the game's own JSON and evaluated with the Java semantics.
//!
//! `Graph` is an arena: every named function (`minecraft:overworld/caves/entrances`, ...) is
//! built once, so shared subgraphs share node ids (needed for the cache markers).
//! `Ctx::Point` evaluation is `DensityFunction.compute(SinglePointContext)`: markers
//! (`interpolated`, `flat_cache`, `cache_*`) are transparent there, exactly as in Java when no
//! `NoiseChunk` wraps the function. Chunk-exact evaluation (cell interpolation, quart-snapped
//! flat caches) is `crate::chunk`.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use serde_json::Value;

use crate::noise::{lerp, mth_floor, ImprovedNoise, NormalNoise, PerlinNoise, PosFactory};
use crate::rng::Xoroshiro;

pub type NodeId = u32;
pub type NoiseId = u32;

#[derive(Clone, Debug)]
pub enum Node {
    Const(f64),
    Add(NodeId, NodeId),
    Mul(NodeId, NodeId),
    Min(NodeId, NodeId),
    Max(NodeId, NodeId),
    Abs(NodeId),
    Square(NodeId),
    Cube(NodeId),
    HalfNegative(NodeId),
    QuarterNegative(NodeId),
    Squeeze(NodeId),
    Invert(NodeId),
    Clamp(NodeId, f64, f64),
    YClampedGradient { from_y: f64, to_y: f64, from_value: f64, to_value: f64 },
    Noise { noise: NoiseId, xz_scale: f64, y_scale: f64 },
    ShiftedNoise { noise: NoiseId, xz_scale: f64, y_scale: f64, shift_x: NodeId, shift_y: NodeId, shift_z: NodeId },
    ShiftA(NoiseId),
    ShiftB(NoiseId),
    Shift(NoiseId),
    RangeChoice { input: NodeId, min_inclusive: f64, max_exclusive: f64, in_range: NodeId, out_of_range: NodeId },
    Spline(u32),
    WeirdScaled { input: NodeId, noise: NoiseId, rarity: Rarity },
    OldBlendedNoise(u32),
    Interpolated(NodeId),
    FlatCache(NodeId),
    Cache2d(NodeId),
    CacheOnce(NodeId),
    CacheAllInCell(NodeId),
    BlendAlpha,
    BlendOffset,
    BlendDensity(NodeId),
    Beardifier,
    EndIslands,
    /// A type this loader does not know yet: evaluation panics with its name.
    Unknown(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Rarity {
    Type1,
    Type2,
}

impl Rarity {
    /// `NoiseRouterData.QuantizedSpaghettiRarity`.
    #[inline]
    pub fn map(self, d: f64) -> f64 {
        match self {
            Rarity::Type1 => {
                if d < -0.5 {
                    0.75
                } else if d < 0.0 {
                    1.0
                } else if d < 0.5 {
                    1.5
                } else {
                    2.0
                }
            }
            Rarity::Type2 => {
                if d < -0.75 {
                    0.5
                } else if d < -0.5 {
                    0.75
                } else if d < 0.5 {
                    1.0
                } else if d < 0.75 {
                    2.0
                } else {
                    3.0
                }
            }
        }
    }
}

/// `CubicSpline` (float arithmetic, as in Java).
#[derive(Clone, Debug)]
pub enum Spline {
    Const(f32),
    Multi { coordinate: NodeId, locations: Vec<f32>, values: Vec<Spline>, derivatives: Vec<f32> },
}

#[derive(Clone, Debug)]
pub struct BlendedParams {
    pub xz_scale: f64,
    pub y_scale: f64,
    pub xz_factor: f64,
    pub y_factor: f64,
    pub smear_scale_multiplier: f64,
}

#[derive(Clone, Debug)]
pub struct NoiseParams {
    pub first_octave: i32,
    pub amplitudes: Vec<f64>,
}

/// The vanilla datapack, as extracted from the server jar (`data/minecraft/...`).
#[derive(Clone, Debug)]
pub struct Datapack {
    pub root: PathBuf,
}

impl Datapack {
    pub fn new(root: impl AsRef<Path>) -> Self {
        Self { root: root.as_ref().to_path_buf() }
    }

    fn path_of(&self, kind: &str, id: &str) -> PathBuf {
        let (ns, path) = match id.split_once(':') {
            Some((ns, p)) => (ns, p),
            None => ("minecraft", id),
        };
        self.root.join("data").join(ns).join("worldgen").join(kind).join(format!("{path}.json"))
    }

    pub fn read(&self, kind: &str, id: &str) -> Value {
        let p = self.path_of(kind, id);
        let s = std::fs::read_to_string(&p).unwrap_or_else(|e| panic!("{}: {e}", p.display()));
        serde_json::from_str(&s).unwrap_or_else(|e| panic!("{}: {e}", p.display()))
    }

    pub fn noise_params(&self, id: &str) -> NoiseParams {
        let v = self.read("noise", id);
        NoiseParams {
            first_octave: v["firstOctave"].as_i64().expect("firstOctave") as i32,
            amplitudes: v["amplitudes"].as_array().expect("amplitudes").iter().map(|a| a.as_f64().unwrap()).collect(),
        }
    }
}

pub fn full_id(id: &str) -> String {
    if id.contains(':') {
        id.to_string()
    } else {
        format!("minecraft:{id}")
    }
}

/// The density-function graph of one noise settings (world-independent).
#[derive(Clone, Debug, Default)]
pub struct Graph {
    pub nodes: Vec<Node>,
    pub splines: Vec<Spline>,
    pub blended: Vec<BlendedParams>,
    /// Noise ids by full name ("minecraft:cave_cheese"), with their parameters.
    pub noise_names: Vec<String>,
    pub noise_params: Vec<NoiseParams>,
    named: HashMap<String, NodeId>,
    noise_index: HashMap<String, NoiseId>,
}

impl Graph {
    pub fn node(&self, id: NodeId) -> &Node {
        &self.nodes[id as usize]
    }

    fn push(&mut self, n: Node) -> NodeId {
        self.nodes.push(n);
        (self.nodes.len() - 1) as NodeId
    }

    pub fn named(&self, id: &str) -> Option<NodeId> {
        self.named.get(&full_id(id)).copied()
    }

    fn noise_id(&mut self, dp: &Datapack, v: &Value) -> NoiseId {
        let name = match v {
            Value::String(s) => full_id(s),
            _ => panic!("inline noise parameters are not supported: {v}"),
        };
        if let Some(&i) = self.noise_index.get(&name) {
            return i;
        }
        let p = dp.noise_params(&name);
        self.noise_names.push(name.clone());
        self.noise_params.push(p);
        let i = (self.noise_names.len() - 1) as NoiseId;
        self.noise_index.insert(name, i);
        i
    }

    /// Build (or reuse) the node for a JSON density function value.
    pub fn build(&mut self, dp: &Datapack, v: &Value) -> NodeId {
        match v {
            Value::Number(n) => self.push(Node::Const(n.as_f64().unwrap())),
            Value::String(name) => {
                let name = full_id(name);
                if let Some(&id) = self.named.get(&name) {
                    return id;
                }
                let json = dp.read("density_function", &name);
                let id = self.build(dp, &json);
                self.named.insert(name, id);
                id
            }
            Value::Object(o) => {
                let ty = o.get("type").and_then(|t| t.as_str()).unwrap_or_else(|| panic!("no type: {v}"));
                let ty = ty.strip_prefix("minecraft:").unwrap_or(ty);
                let arg = |g: &mut Graph, k: &str| -> NodeId {
                    let a = o.get(k).unwrap_or_else(|| panic!("{ty}: missing {k}"));
                    g.build(dp, a)
                };
                let num = |k: &str| -> f64 { o.get(k).and_then(|x| x.as_f64()).unwrap_or_else(|| panic!("{ty}: missing {k}")) };
                match ty {
                    "constant" => self.push(Node::Const(num("argument"))),
                    "add" | "mul" | "min" | "max" => {
                        let a = arg(self, "argument1");
                        let b = arg(self, "argument2");
                        self.push(match ty {
                            "add" => Node::Add(a, b),
                            "mul" => Node::Mul(a, b),
                            "min" => Node::Min(a, b),
                            _ => Node::Max(a, b),
                        })
                    }
                    "abs" | "square" | "cube" | "half_negative" | "quarter_negative" | "squeeze" | "invert" | "interpolated"
                    | "flat_cache" | "cache_2d" | "cache_once" | "cache_all_in_cell" | "blend_density" => {
                        let a = arg(self, "argument");
                        self.push(match ty {
                            "abs" => Node::Abs(a),
                            "square" => Node::Square(a),
                            "cube" => Node::Cube(a),
                            "half_negative" => Node::HalfNegative(a),
                            "quarter_negative" => Node::QuarterNegative(a),
                            "squeeze" => Node::Squeeze(a),
                            "invert" => Node::Invert(a),
                            "interpolated" => Node::Interpolated(a),
                            "flat_cache" => Node::FlatCache(a),
                            "cache_2d" => Node::Cache2d(a),
                            "cache_once" => Node::CacheOnce(a),
                            "cache_all_in_cell" => Node::CacheAllInCell(a),
                            _ => Node::BlendDensity(a),
                        })
                    }
                    "clamp" => {
                        let a = arg(self, "input");
                        self.push(Node::Clamp(a, num("min"), num("max")))
                    }
                    "y_clamped_gradient" => self.push(Node::YClampedGradient {
                        from_y: num("from_y"),
                        to_y: num("to_y"),
                        from_value: num("from_value"),
                        to_value: num("to_value"),
                    }),
                    "noise" => {
                        let noise = self.noise_id(dp, &o["noise"]);
                        self.push(Node::Noise { noise, xz_scale: num("xz_scale"), y_scale: num("y_scale") })
                    }
                    "shifted_noise" => {
                        let noise = self.noise_id(dp, &o["noise"]);
                        let shift_x = arg(self, "shift_x");
                        let shift_y = arg(self, "shift_y");
                        let shift_z = arg(self, "shift_z");
                        self.push(Node::ShiftedNoise { noise, xz_scale: num("xz_scale"), y_scale: num("y_scale"), shift_x, shift_y, shift_z })
                    }
                    "shift_a" | "shift_b" | "shift" => {
                        let noise = self.noise_id(dp, &o["argument"]);
                        self.push(match ty {
                            "shift_a" => Node::ShiftA(noise),
                            "shift_b" => Node::ShiftB(noise),
                            _ => Node::Shift(noise),
                        })
                    }
                    "range_choice" => {
                        let input = arg(self, "input");
                        let in_range = arg(self, "when_in_range");
                        let out_of_range = arg(self, "when_out_of_range");
                        self.push(Node::RangeChoice {
                            input,
                            min_inclusive: num("min_inclusive"),
                            max_exclusive: num("max_exclusive"),
                            in_range,
                            out_of_range,
                        })
                    }
                    "spline" => {
                        let s = self.build_spline(dp, &o["spline"]);
                        self.splines.push(s);
                        let i = (self.splines.len() - 1) as u32;
                        self.push(Node::Spline(i))
                    }
                    "weird_scaled_sampler" => {
                        let input = arg(self, "input");
                        let noise = self.noise_id(dp, &o["noise"]);
                        let rarity = match o["rarity_value_mapper"].as_str().unwrap() {
                            "type_1" => Rarity::Type1,
                            "type_2" => Rarity::Type2,
                            r => panic!("rarity_value_mapper {r}"),
                        };
                        self.push(Node::WeirdScaled { input, noise, rarity })
                    }
                    "old_blended_noise" => {
                        self.blended.push(BlendedParams {
                            xz_scale: num("xz_scale"),
                            y_scale: num("y_scale"),
                            xz_factor: num("xz_factor"),
                            y_factor: num("y_factor"),
                            smear_scale_multiplier: num("smear_scale_multiplier"),
                        });
                        let i = (self.blended.len() - 1) as u32;
                        self.push(Node::OldBlendedNoise(i))
                    }
                    "blend_alpha" => self.push(Node::BlendAlpha),
                    "blend_offset" => self.push(Node::BlendOffset),
                    "beardifier" => self.push(Node::Beardifier),
                    "end_islands" => self.push(Node::EndIslands),
                    other => self.push(Node::Unknown(format!("{other}: {v}"))),
                }
            }
            other => panic!("bad density function {other}"),
        }
    }

    fn build_spline(&mut self, dp: &Datapack, v: &Value) -> Spline {
        match v {
            Value::Number(n) => Spline::Const(n.as_f64().unwrap() as f32),
            Value::Object(o) => {
                let coordinate = self.build(dp, &o["coordinate"]);
                let pts = o["points"].as_array().expect("points");
                let mut locations = Vec::new();
                let mut values = Vec::new();
                let mut derivatives = Vec::new();
                for p in pts {
                    locations.push(p["location"].as_f64().unwrap() as f32);
                    derivatives.push(p["derivative"].as_f64().unwrap() as f32);
                    values.push(self.build_spline(dp, &p["value"]));
                }
                Spline::Multi { coordinate, locations, values, derivatives }
            }
            other => panic!("bad spline {other}"),
        }
    }
}

/// The router functions of a noise settings file (`noise_router` entries).
#[derive(Clone, Debug)]
pub struct Router {
    pub graph: Graph,
    pub entries: HashMap<String, NodeId>,
    pub settings: Value,
}

impl Router {
    pub fn load(dp: &Datapack, settings_id: &str) -> Self {
        let settings = dp.read("noise_settings", settings_id);
        let mut graph = Graph::default();
        let mut entries = HashMap::new();
        let router = settings["noise_router"].as_object().expect("noise_router");
        let mut keys: Vec<&String> = router.keys().collect();
        keys.sort();
        for k in keys {
            let id = graph.build(dp, &router[k]);
            entries.insert(k.clone(), id);
        }
        Self { graph, entries, settings }
    }

    pub fn entry(&self, name: &str) -> NodeId {
        *self.entries.get(name).unwrap_or_else(|| panic!("router has no {name}"))
    }
}

/// `BlendedNoise` (old_blended_noise), seeded from `fromHashOf("minecraft:terrain")`.
#[derive(Clone, Debug)]
pub struct Blended {
    pub min_limit: PerlinNoise,
    pub max_limit: PerlinNoise,
    pub main: PerlinNoise,
    pub xz_multiplier: f64,
    pub y_multiplier: f64,
    pub xz_factor: f64,
    pub y_factor: f64,
    pub smear_scale_multiplier: f64,
}

/// `PerlinNoise.createLegacyForBlendedNoise(random, rangeClosed(first, 0))`: legacy
/// initialization, octaves created from the highest frequency down.
pub fn perlin_legacy(r: &mut Xoroshiro, first_octave: i32) -> PerlinNoise {
    let n = (-first_octave + 1) as usize;
    let mut levels: Vec<Option<ImprovedNoise>> = vec![None; n];
    let j = -first_octave as usize; // index of octave 0
    levels[j] = Some(ImprovedNoise::new(r));
    for i1 in (0..j).rev() {
        levels[i1] = Some(ImprovedNoise::new(r));
    }
    let amplitudes = vec![1.0; n];
    let lowest_freq_input_factor = 2f64.powi(first_octave);
    let lowest_freq_value_factor = 2f64.powi(n as i32 - 1) / (2f64.powi(n as i32) - 1.0);
    let mut p = PerlinNoise {
        first_octave,
        levels,
        amplitudes,
        lowest_freq_input_factor,
        lowest_freq_value_factor,
        max_value: 0.0,
    };
    p.max_value = p.edge_value(2.0);
    p
}

impl Blended {
    pub fn new(r: &mut Xoroshiro, p: &BlendedParams) -> Self {
        let min_limit = perlin_legacy(r, -15);
        let max_limit = perlin_legacy(r, -15);
        let main = perlin_legacy(r, -7);
        Self {
            min_limit,
            max_limit,
            main,
            xz_multiplier: 684.412 * p.xz_scale,
            y_multiplier: 684.412 * p.y_scale,
            xz_factor: p.xz_factor,
            y_factor: p.y_factor,
            smear_scale_multiplier: p.smear_scale_multiplier,
        }
    }

    /// `PerlinNoise.getOctaveNoise(i)` = levels[len - 1 - i].
    fn octave(p: &PerlinNoise, i: usize) -> Option<&ImprovedNoise> {
        p.levels[p.levels.len() - 1 - i].as_ref()
    }

    pub fn compute(&self, x: i32, y: i32, z: i32) -> f64 {
        use crate::noise::wrap;
        let d0 = x as f64 * self.xz_multiplier;
        let d1 = y as f64 * self.y_multiplier;
        let d2 = z as f64 * self.xz_multiplier;
        let d3 = d0 / self.xz_factor;
        let d4 = d1 / self.y_factor;
        let d5 = d2 / self.xz_factor;
        let d6 = self.y_multiplier * self.smear_scale_multiplier;
        let d7 = d6 / self.y_factor;
        let mut d8 = 0.0;
        let mut d9 = 0.0;
        let mut d10 = 0.0;
        let mut d11 = 1.0;
        for i in 0..8 {
            if let Some(n) = Self::octave(&self.main, i) {
                d10 += n.noise_scaled(wrap(d3 * d11), wrap(d4 * d11), wrap(d5 * d11), d7 * d11, d4 * d11) / d11;
            }
            d11 /= 2.0;
        }
        let d16 = (d10 / 10.0 + 1.0) / 2.0;
        let flag1 = d16 >= 1.0;
        let flag2 = d16 <= 0.0;
        d11 = 1.0;
        for j in 0..16 {
            let d12 = wrap(d0 * d11);
            let d13 = wrap(d1 * d11);
            let d14 = wrap(d2 * d11);
            let d15 = d6 * d11;
            if !flag1 {
                if let Some(n) = Self::octave(&self.min_limit, j) {
                    d8 += n.noise_scaled(d12, d13, d14, d15, d1 * d11) / d11;
                }
            }
            if !flag2 {
                if let Some(n) = Self::octave(&self.max_limit, j) {
                    d9 += n.noise_scaled(d12, d13, d14, d15, d1 * d11) / d11;
                }
            }
            d11 /= 2.0;
        }
        clamped_lerp(d8 / 512.0, d9 / 512.0, d16) / 128.0
    }
}

#[inline]
pub fn clamped_lerp(a: f64, b: f64, t: f64) -> f64 {
    if t < 0.0 {
        a
    } else if t > 1.0 {
        b
    } else {
        lerp(t, a, b)
    }
}

/// `Mth.clampedMap`.
#[inline]
pub fn clamped_map(v: f64, from_min: f64, from_max: f64, to_min: f64, to_max: f64) -> f64 {
    clamped_lerp(to_min, to_max, (v - from_min) / (from_max - from_min))
}

#[inline]
pub fn mth_clamp(v: f64, lo: f64, hi: f64) -> f64 {
    if v < lo {
        lo
    } else if v > hi {
        hi
    } else {
        v
    }
}

/// One world's instantiated noises for a graph (`RandomState`).
#[derive(Clone, Debug)]
pub struct WorldNoises {
    pub seed: u64,
    pub random: PosFactory,
    pub noises: Vec<NormalNoise>,
    pub blended: Vec<Blended>,
}

impl WorldNoises {
    pub fn new(graph: &Graph, seed: u64) -> Self {
        let random = Xoroshiro::from_seed(seed).fork_positional();
        let noises = graph
            .noise_names
            .iter()
            .zip(&graph.noise_params)
            .map(|(name, p)| NormalNoise::new(&mut random.from_hash_of(name), p.first_octave, &p.amplitudes))
            .collect();
        let blended = graph
            .blended
            .iter()
            .map(|p| Blended::new(&mut random.from_hash_of("minecraft:terrain"), p))
            .collect();
        Self { seed, random, noises, blended }
    }
}

/// Raw evaluation (`SinglePointContext`, markers transparent, no blending, no structures).
pub struct Eval<'a> {
    pub g: &'a Graph,
    pub w: &'a WorldNoises,
}

impl<'a> Eval<'a> {
    pub fn new(g: &'a Graph, w: &'a WorldNoises) -> Self {
        Self { g, w }
    }

    pub fn compute(&self, id: NodeId, x: i32, y: i32, z: i32) -> f64 {
        match self.g.node(id) {
            Node::Const(c) => *c,
            Node::Add(a, b) => self.compute(*a, x, y, z) + self.compute(*b, x, y, z),
            Node::Mul(a, b) => {
                let d = self.compute(*a, x, y, z);
                if d == 0.0 {
                    0.0
                } else {
                    d * self.compute(*b, x, y, z)
                }
            }
            Node::Min(a, b) => {
                let d = self.compute(*a, x, y, z);
                d.min(self.compute(*b, x, y, z))
            }
            Node::Max(a, b) => {
                let d = self.compute(*a, x, y, z);
                d.max(self.compute(*b, x, y, z))
            }
            Node::Abs(a) => self.compute(*a, x, y, z).abs(),
            Node::Square(a) => {
                let d = self.compute(*a, x, y, z);
                d * d
            }
            Node::Cube(a) => {
                let d = self.compute(*a, x, y, z);
                d * d * d
            }
            Node::HalfNegative(a) => {
                let d = self.compute(*a, x, y, z);
                if d > 0.0 {
                    d
                } else {
                    d * 0.5
                }
            }
            Node::QuarterNegative(a) => {
                let d = self.compute(*a, x, y, z);
                if d > 0.0 {
                    d
                } else {
                    d * 0.25
                }
            }
            Node::Squeeze(a) => {
                let d = mth_clamp(self.compute(*a, x, y, z), -1.0, 1.0);
                d / 2.0 - d * d * d / 24.0
            }
            Node::Invert(a) => 1.0 / self.compute(*a, x, y, z),
            Node::Clamp(a, lo, hi) => mth_clamp(self.compute(*a, x, y, z), *lo, *hi),
            Node::YClampedGradient { from_y, to_y, from_value, to_value } => {
                clamped_map(y as f64, *from_y, *to_y, *from_value, *to_value)
            }
            Node::Noise { noise, xz_scale, y_scale } => {
                self.w.noises[*noise as usize].get_value(x as f64 * xz_scale, y as f64 * y_scale, z as f64 * xz_scale)
            }
            Node::ShiftedNoise { noise, xz_scale, y_scale, shift_x, shift_y, shift_z } => {
                let d0 = x as f64 * xz_scale + self.compute(*shift_x, x, y, z);
                let d1 = y as f64 * y_scale + self.compute(*shift_y, x, y, z);
                let d2 = z as f64 * xz_scale + self.compute(*shift_z, x, y, z);
                self.w.noises[*noise as usize].get_value(d0, d1, d2)
            }
            Node::ShiftA(n) => self.shift(*n, x as f64, 0.0, z as f64),
            Node::ShiftB(n) => self.shift(*n, z as f64, x as f64, 0.0),
            Node::Shift(n) => self.shift(*n, x as f64, y as f64, z as f64),
            Node::RangeChoice { input, min_inclusive, max_exclusive, in_range, out_of_range } => {
                let d = self.compute(*input, x, y, z);
                if d >= *min_inclusive && d < *max_exclusive {
                    self.compute(*in_range, x, y, z)
                } else {
                    self.compute(*out_of_range, x, y, z)
                }
            }
            Node::Spline(s) => self.spline(&self.g.splines[*s as usize], x, y, z) as f64,
            Node::WeirdScaled { input, noise, rarity } => {
                let d = self.compute(*input, x, y, z);
                let d1 = rarity.map(d);
                d1 * self.w.noises[*noise as usize].get_value(x as f64 / d1, y as f64 / d1, z as f64 / d1).abs()
            }
            Node::OldBlendedNoise(i) => self.w.blended[*i as usize].compute(x, y, z),
            Node::Interpolated(a)
            | Node::FlatCache(a)
            | Node::Cache2d(a)
            | Node::CacheOnce(a)
            | Node::CacheAllInCell(a)
            | Node::BlendDensity(a) => self.compute(*a, x, y, z),
            Node::BlendAlpha => 1.0,
            Node::BlendOffset => 0.0,
            Node::Beardifier => 0.0,
            Node::EndIslands => panic!("end_islands is not implemented"),
            Node::Unknown(s) => panic!("unknown density function {s}"),
        }
    }

    #[inline]
    fn shift(&self, n: NoiseId, x: f64, y: f64, z: f64) -> f64 {
        self.w.noises[n as usize].get_value(x * 0.25, y * 0.25, z * 0.25) * 4.0
    }

    pub fn spline(&self, s: &Spline, x: i32, y: i32, z: i32) -> f32 {
        match s {
            Spline::Const(c) => *c,
            Spline::Multi { coordinate, locations, values, derivatives } => {
                let f = self.compute(*coordinate, x, y, z) as f32;
                spline_apply(f, locations, derivatives, |i| self.spline(&values[i], x, y, z))
            }
        }
    }
}

/// `CubicSpline.Multipoint.apply` for coordinate `f`, values evaluated lazily.
#[inline]
pub fn spline_apply(f: f32, locations: &[f32], derivatives: &[f32], mut value: impl FnMut(usize) -> f32) -> f32 {
    // Mth.binarySearch(0, n, i -> f < locations[i]) - 1
    let n = locations.len();
    let mut lo = 0usize;
    let mut len = n;
    while len > 0 {
        let half = len / 2;
        let mid = lo + half;
        if f < locations[mid] {
            len = half;
        } else {
            lo = mid + 1;
            len -= half + 1;
        }
    }
    let i = lo as isize - 1;
    let last = n - 1;
    let linear_extend = |v: f32, idx: usize| -> f32 {
        let d = derivatives[idx];
        if d == 0.0 {
            v
        } else {
            v + d * (f - locations[idx])
        }
    };
    if i < 0 {
        let v = value(0);
        linear_extend(v, 0)
    } else if i as usize == last {
        let v = value(last);
        linear_extend(v, last)
    } else {
        let i = i as usize;
        let f1 = locations[i];
        let f2 = locations[i + 1];
        let f3 = (f - f1) / (f2 - f1);
        let f4 = derivatives[i];
        let f5 = derivatives[i + 1];
        let f6 = value(i);
        let f7 = value(i + 1);
        let f8 = f4 * (f2 - f1) - (f7 - f6);
        let f9 = -f5 * (f2 - f1) + (f7 - f6);
        lerpf(f3, f6, f7) + f3 * (1.0 - f3) * lerpf(f3, f8, f9)
    }
}

#[inline(always)]
pub fn lerpf(t: f32, a: f32, b: f32) -> f32 {
    a + t * (b - a)
}

/// `Mth.floor` re-export for chunk code.
#[inline(always)]
pub fn floor_div(a: i32, b: i32) -> i32 {
    a.div_euclid(b)
}

#[allow(dead_code)]
fn _unused() {
    let _ = mth_floor(0.0);
}
