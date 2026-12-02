//! The 26.x noises, bit-exact: `PerlinNoise` (the old ImprovedNoise, float after the lattice
//! step), `SmearedPerlinNoise` (BlendedNoise's octaves), `NoiseStack` (layers with float
//! weights) and `NormalNoise` (octave parameters, normalization, seeding).
//!
//! Two evaluation paths exist in the game and both are ported: the point path (`get`, the
//! coordinates multiplied as `(block * scale) * frequency`) and the volume path (`add_to_volume`,
//! `block * (scale * frequency)`, the 8 corner dot products split as `xz + y`). They agree except
//! where the two roundings of the coordinate differ.

use crate::interval::Interval;
use crate::mth::{floor, lerp3, smoothstep};
use crate::rng::{PosFactory, Xoroshiro};
use crate::volume::Volume;

/// `GradientNoise.GRADIENT`.
const GRADIENT: [(i8, i8, i8); 16] = [
    (1, 1, 0),
    (-1, 1, 0),
    (1, -1, 0),
    (-1, -1, 0),
    (1, 0, 1),
    (-1, 0, 1),
    (1, 0, -1),
    (-1, 0, -1),
    (0, 1, 1),
    (0, -1, 1),
    (0, 1, -1),
    (0, -1, -1),
    (1, 1, 0),
    (0, -1, 1),
    (-1, 1, 0),
    (0, -1, -1),
];

/// `GradientNoise.HALF_ROUND_OFF` = `Math.nextDown(1.6777216E7)` (2^24 is 0x4170000000000000).
const HALF_ROUND_OFF: f64 = f64::from_bits(0x416F_FFFF_FFFF_FFFF);

/// `GradientNoise.wrap`.
#[inline(always)]
pub fn wrap(x: f64) -> f64 {
    if x >= -HALF_ROUND_OFF && x < HALF_ROUND_OFF { x } else { x - (x / 3.3554432E7 + 0.5).floor() * 3.3554432E7 }
}

/// `Gradient.dot(float, float, float)`: `x * gx + y * gy + z * gz` in Java's order.
#[inline(always)]
fn dot(g: (i8, i8, i8), x: f32, y: f32, z: f32) -> f32 {
    g.0 as f32 * x + g.1 as f32 * y + g.2 as f32 * z
}

/// `Gradient.dotXz(float, float)`.
#[inline(always)]
fn dot_xz(g: (i8, i8, i8), x: f32, z: f32) -> f32 {
    g.0 as f32 * x + g.2 as f32 * z
}

/// `PerlinNoise` / `SmearedPerlinNoise`: offsets and the permutation table.
#[derive(Clone, Debug)]
pub struct Perlin {
    pub perms: [u8; 256],
    pub ox: f64,
    pub oy: f64,
    pub oz: f64,
    /// `SmearedPerlinNoise.fudgeYScale` (None: a plain `PerlinNoise`).
    pub fudge_y_scale: Option<f64>,
}

impl Perlin {
    /// `GradientNoise(random, 256.0)`.
    pub fn new(r: &mut Xoroshiro, fudge_y_scale: Option<f64>) -> Perlin {
        let ox = r.next_double() * 256.0;
        let oy = r.next_double() * 256.0;
        let oz = r.next_double() * 256.0;
        let mut perms = [0u8; 256];
        for (i, p) in perms.iter_mut().enumerate() {
            *p = i as u8;
        }
        for i in 0..256 {
            let offset = r.next_int_bound(256 - i as i32) as usize;
            perms.swap(i, offset + i);
        }
        Perlin { perms, ox, oy, oz, fudge_y_scale }
    }

    #[inline(always)]
    fn permute(&self, x: i32) -> i32 {
        self.perms[(x & 0xFF) as usize] as i32
    }

    #[inline(always)]
    fn grad(&self, x: i32) -> (i8, i8, i8) {
        GRADIENT[(self.permute(x) & 15) as usize]
    }

    /// `PerlinNoise.sampleAndLerp`.
    #[inline(always)]
    #[allow(clippy::too_many_arguments)]
    fn sample_and_lerp(&self, x: i32, y: i32, z: i32, rx: f32, ry: f32, rz: f32, original_ry: f32) -> f32 {
        let x0 = self.permute(x);
        let x1 = self.permute(x.wrapping_add(1));
        let xy00 = self.permute(x0.wrapping_add(y));
        let xy01 = self.permute(x0.wrapping_add(y).wrapping_add(1));
        let xy10 = self.permute(x1.wrapping_add(y));
        let xy11 = self.permute(x1.wrapping_add(y).wrapping_add(1));
        let d000 = dot(self.grad(xy00.wrapping_add(z)), rx, ry, rz);
        let d100 = dot(self.grad(xy10.wrapping_add(z)), rx - 1.0, ry, rz);
        let d010 = dot(self.grad(xy01.wrapping_add(z)), rx, ry - 1.0, rz);
        let d110 = dot(self.grad(xy11.wrapping_add(z)), rx - 1.0, ry - 1.0, rz);
        let d001 = dot(self.grad(xy00.wrapping_add(z).wrapping_add(1)), rx, ry, rz - 1.0);
        let d101 = dot(self.grad(xy10.wrapping_add(z).wrapping_add(1)), rx - 1.0, ry, rz - 1.0);
        let d011 = dot(self.grad(xy01.wrapping_add(z).wrapping_add(1)), rx, ry - 1.0, rz - 1.0);
        let d111 = dot(self.grad(xy11.wrapping_add(z).wrapping_add(1)), rx - 1.0, ry - 1.0, rz - 1.0);
        let xa = smoothstep(rx);
        let ya = smoothstep(original_ry);
        let za = smoothstep(rz);
        lerp3(xa, ya, za, d000, d100, d010, d110, d001, d101, d011, d111)
    }

    /// `SmearedPerlinNoise.computeFudgeY`.
    #[inline(always)]
    fn fudge_y(fudge_y_scale: f64, original_y: f64, relative_y: f64) -> f64 {
        let limit = if original_y >= 0.0 && original_y < relative_y { original_y } else { relative_y };
        floor(limit / fudge_y_scale + 1.0E-7_f32 as f64) as f64 * fudge_y_scale
    }

    /// The point path: `PerlinNoise.get(x, y, z)` / `SmearedPerlinNoise.get(x, y, z)`.
    #[inline]
    pub fn get(&self, x_in: f64, y_in: f64, z_in: f64) -> f32 {
        let x = wrap(x_in) + self.ox;
        let y = wrap(y_in) + self.oy;
        let z = wrap(z_in) + self.oz;
        let fx = floor(x);
        let fy = floor(y);
        let fz = floor(z);
        let rx = (x - fx as f64) as f32;
        let rz = (z - fz as f64) as f32;
        match self.fudge_y_scale {
            None => {
                let ry = (y - fy as f64) as f32;
                self.sample_and_lerp(fx, fy, fz, rx, ry, rz, ry)
            }
            Some(scale) => {
                let ry = y - fy as f64;
                let fudged = (ry - Self::fudge_y(scale, y_in, ry)) as f32;
                self.sample_and_lerp(fx, fy, fz, rx, fudged, rz, ry as f32)
            }
        }
    }

    /// The volume path: `PerlinNoise.addToVolume` / `SmearedPerlinNoise.addToVolume`.
    pub fn add_to_volume(&self, buf: &mut [f32], vol: &Volume, xz_scale: f64, y_scale: f64, amplitude: f32) {
        let mut d = [0.0f32; 8];
        let mut g = [0.0f32; 8];
        let mut index = 0usize;
        for iz in 0..vol.size_z {
            let z = wrap(vol.block_z(iz) as f64 * xz_scale) + self.oz;
            let fz = floor(z);
            let rz = (z - fz as f64) as f32;
            let az = smoothstep(rz);
            for ix in 0..vol.size_x {
                let x = wrap(vol.block_x(ix) as f64 * xz_scale) + self.ox;
                let fx = floor(x);
                let rx = (x - fx as f64) as f32;
                let x0 = self.permute(fx);
                let x1 = self.permute(fx.wrapping_add(1));
                let ax = smoothstep(rx);
                let mut last_fy = i32::MIN;
                for iy in 0..vol.size_y {
                    let original_y = vol.block_y(iy) as f64 * y_scale;
                    let y = wrap(original_y) + self.oy;
                    let fy = floor(y);
                    let ry_d = y - fy as f64;
                    let ry = ry_d as f32;
                    let ay = smoothstep(ry);
                    if last_fy != fy {
                        let xy00 = self.permute(x0.wrapping_add(fy));
                        let xy01 = self.permute(x0.wrapping_add(fy).wrapping_add(1));
                        let xy10 = self.permute(x1.wrapping_add(fy));
                        let xy11 = self.permute(x1.wrapping_add(fy).wrapping_add(1));
                        let g000 = self.grad(xy00.wrapping_add(fz));
                        let g100 = self.grad(xy10.wrapping_add(fz));
                        let g010 = self.grad(xy01.wrapping_add(fz));
                        let g110 = self.grad(xy11.wrapping_add(fz));
                        let g001 = self.grad(xy00.wrapping_add(fz).wrapping_add(1));
                        let g101 = self.grad(xy10.wrapping_add(fz).wrapping_add(1));
                        let g011 = self.grad(xy01.wrapping_add(fz).wrapping_add(1));
                        let g111 = self.grad(xy11.wrapping_add(fz).wrapping_add(1));
                        d = [
                            dot_xz(g000, rx, rz),
                            dot_xz(g100, rx - 1.0, rz),
                            dot_xz(g010, rx, rz),
                            dot_xz(g110, rx - 1.0, rz),
                            dot_xz(g001, rx, rz - 1.0),
                            dot_xz(g101, rx - 1.0, rz - 1.0),
                            dot_xz(g011, rx, rz - 1.0),
                            dot_xz(g111, rx - 1.0, rz - 1.0),
                        ];
                        g = [g000.1 as f32, g100.1 as f32, g010.1 as f32, g110.1 as f32, g001.1 as f32, g101.1 as f32, g011.1 as f32, g111.1 as f32];
                        last_fy = fy;
                    }
                    let yr = match self.fudge_y_scale {
                        None => ry,
                        Some(scale) => (ry_d - Self::fudge_y(scale, original_y, ry_d)) as f32,
                    };
                    let yr1 = yr - 1.0;
                    let v = lerp3(
                        ax,
                        ay,
                        az,
                        d[0] + g[0] * yr,
                        d[1] + g[1] * yr,
                        d[2] + g[2] * yr1,
                        d[3] + g[3] * yr1,
                        d[4] + g[4] * yr,
                        d[5] + g[5] * yr,
                        d[6] + g[6] * yr1,
                        d[7] + g[7] * yr1,
                    );
                    buf[index] += amplitude * v;
                    index += 1;
                }
            }
        }
    }
}

/// One `NoiseStack.Layer`.
#[derive(Clone, Debug)]
pub struct Layer {
    pub noise: Perlin,
    pub frequency: f64,
    pub amplitude: f32,
}

/// `NoiseStack` (all its layers are Perlin, or all smeared Perlin: the same arithmetic).
#[derive(Clone, Debug)]
pub struct NoiseStack {
    pub layers: Vec<Layer>,
}

impl NoiseStack {
    /// The point path: `value += amplitude * noise.get(x * f, y * f, z * f)`.
    #[inline]
    pub fn get(&self, x: f64, y: f64, z: f64) -> f32 {
        let mut value = 0.0f32;
        for l in &self.layers {
            let f = l.frequency;
            value += l.amplitude * l.noise.get(x * f, y * f, z * f);
        }
        value
    }

    /// The volume path.
    pub fn add_to_volume(&self, buf: &mut [f32], vol: &Volume, xz_scale: f64, y_scale: f64, amplitude: f32) {
        for l in &self.layers {
            let f = l.frequency;
            l.noise.add_to_volume(buf, vol, xz_scale * f, y_scale * f, amplitude * l.amplitude);
        }
    }
}

/// `NormalNoise.Parameters` (default normalization: every overworld noise).
#[derive(Clone, Debug, PartialEq)]
pub struct NoiseParams {
    pub base_amplitude: f64,
    pub base_octave: i32,
    pub octave_count: i32,
    pub amplitude_modifiers: Vec<f64>,
}

/// `2^k` exactly (`Math.pow(2.0, k)` / `Math.pow(0.5, -k)` on exact powers of two).
fn pow2(k: i32) -> f64 {
    let mut v = 1.0f64;
    if k >= 0 {
        for _ in 0..k {
            v *= 2.0;
        }
    } else {
        for _ in 0..-k {
            v *= 0.5;
        }
    }
    v
}

/// `DoubleStream.sum()`: Java's compensated (Kahan) summation, sequential.
pub fn java_double_sum(values: impl Iterator<Item = f64>) -> f64 {
    let (mut s0, mut s1, mut simple) = (0.0f64, 0.0f64, 0.0f64);
    for v in values {
        let tmp = v - s1;
        let sum = s0;
        let velvel = sum + tmp;
        s1 = (velvel - sum) - tmp;
        s0 = velvel;
        simple += v;
    }
    let tmp = s0 - s1;
    if tmp.is_nan() && simple.is_infinite() { simple } else { tmp }
}

/// One `NormalNoise.OctaveInfo`.
#[derive(Clone, Copy, Debug)]
pub struct OctaveInfo {
    pub octave_index: i32,
    pub frequency: f64,
    pub amplitude: f64,
}

impl NoiseParams {
    /// `NormalNoise.buildOctaves(..., normalize = true, ...)`.
    pub fn octaves(&self) -> Vec<OctaveInfo> {
        let mut frequency = pow2(self.base_octave);
        let n = self.octave_count;
        let mut amplitude = self.base_amplitude * (pow2(n - 1) / (pow2(n) - 1.0));
        let mut out = Vec::new();
        for i in 0..n {
            let modifier = if self.amplitude_modifiers.is_empty() { 1.0 } else { self.amplitude_modifiers[i as usize] };
            if modifier != 0.0 {
                out.push(OctaveInfo { octave_index: self.base_octave + i, frequency, amplitude: amplitude * modifier });
            }
            frequency *= 2.0;
            amplitude *= 0.5;
        }
        out
    }

    /// (normalizationFactor, targetAmplitude).
    pub fn normalization(&self) -> (f64, f64) {
        let octaves = self.octaves();
        let target_amplitude = java_double_sum(octaves.iter().map(|o| o.amplitude.abs()));
        let mut variance = 0.0f64;
        for o in &octaves {
            let layer_deviation = 0.2702247831245211 * o.amplitude.abs();
            variance += layer_deviation * layer_deviation;
        }
        let input_deviation = variance.sqrt();
        let factor = if input_deviation == 0.0 {
            0.0
        } else {
            let input_sum_deviation = input_deviation * 2.0f64.sqrt();
            let target_deviation = target_amplitude * 0.3333333333333333;
            target_deviation / input_sum_deviation
        };
        (factor, target_amplitude)
    }

    /// `NormalNoise.range()`.
    pub fn range(&self) -> Interval {
        let (_, target) = self.normalization();
        Interval::of_symmetric((target * 0.3333333333333333 * 6.0) as f32)
    }

    /// `NormalNoise.create(random)` with `random` = the noise's own source.
    pub fn create(&self, random: &mut Xoroshiro) -> NoiseStack {
        let first: PosFactory = random.fork_positional();
        let second: PosFactory = random.fork_positional();
        let (factor, _) = self.normalization();
        let mut layers = Vec::new();
        for o in self.octaves() {
            let seed = format!("octave_{}", o.octave_index);
            let a = Perlin::new(&mut first.from_hash_of(&seed), None);
            let b = Perlin::new(&mut second.from_hash_of(&seed), None);
            let value_factor = (factor * o.amplitude) as f32;
            layers.push(Layer { noise: a, frequency: o.frequency, amplitude: value_factor });
            layers.push(Layer { noise: b, frequency: o.frequency * 1.0181268882175227, amplitude: value_factor });
        }
        NoiseStack { layers }
    }
}

/// `BlendedNoise.createFbm(random, firstOctave, smearScaleY, valueFactor)`.
pub fn create_fbm(random: &mut Xoroshiro, first_octave: i32, smear_scale_y: f64, value_factor: f64) -> NoiseStack {
    let octaves = -first_octave + 1;
    let mut factor = 1.0f64;
    let mut value_factor = value_factor / (pow2(octaves) - 1.0);
    let mut layers = Vec::new();
    for _ in (0..octaves).rev() {
        let noise = Perlin::new(random, Some(smear_scale_y * factor));
        layers.push(Layer { noise, frequency: factor, amplitude: value_factor as f32 });
        factor /= 2.0;
        value_factor *= 2.0;
    }
    NoiseStack { layers }
}

/// `BlendedNoise.computeFbmRange`.
pub fn fbm_range(first_octave: i32, smear_scale_y: f64, value_factor: f64) -> Interval {
    let octaves = -first_octave + 1;
    let mut factor = 1.0f64;
    let mut value_factor = value_factor / (pow2(octaves) - 1.0);
    let mut range = Interval::exact(0.0);
    for _ in (0..octaves).rev() {
        let layer = Interval::of_symmetric(((smear_scale_y * factor).abs() + 2.0) as f32);
        range = Interval::add(range, Interval::mul(layer, Interval::exact(value_factor as f32)));
        factor /= 2.0;
        value_factor *= 2.0;
    }
    range
}
