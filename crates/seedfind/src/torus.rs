//! The period trick for whole-world noise searches.
//!
//! `ImprovedNoise` hashes lattice coordinates `& 255`, so every octave tiles the plane: the
//! octaves of a `PerlinNoise` whose lowest frequency is `2^first * xz_scale` all repeat every
//! `P = 256 / (2^first * xz_scale)` input units (65536 blocks for `cave_cheese`/`cave_layer`).
//! A `NormalNoise` is `first(x) + second(k x)` with `k = 1.0181268882175227`, so at a fixed y a
//! whole world is the sum of two periodic fields read at `u = X mod P` and `v = k X mod P`.
//! Along one axis the world's period blocks `X = u + P m` shift `v` by `D m` with
//! `D = (k - 1) P` (1187.97 for P = 65536): the ~915 blocks per axis of a 60M-wide world
//! realize nearly every relative alignment of the two fields, ~72 units apart on average.
//! So a world's best feature is (almost) its best pair of a `first` blob with a `second` blob,
//! found by sampling two P x P tori instead of the 60M x 60M world.

use crate::coarse::{accumulate_plane, OctaveTerm};
use crate::noise::{NormalNoise, PerlinNoise, NORMAL_INPUT_FACTOR};

/// Octave terms of one Perlin sum in its OWN input coordinates (`noise(x*xz, y*ys, z*xz)`),
/// weighted by the NormalNoise value factor.
pub fn perlin_terms<'a>(p: &'a PerlinNoise, value_factor: f64, xz_scale: f64, y_scale: f64) -> Vec<OctaveTerm<'a>> {
    let mut out = Vec::new();
    let mut freq = p.lowest_freq_input_factor;
    let mut amp = p.lowest_freq_value_factor;
    for (i, l) in p.levels.iter().enumerate() {
        if let Some(noise) = l {
            out.push(OctaveTerm {
                noise,
                fx: xz_scale * freq,
                fy: y_scale * freq,
                fz: xz_scale * freq,
                weight: p.amplitudes[i] * amp * value_factor,
            });
        }
        freq *= 2.0;
        amp /= 2.0;
    }
    out
}

/// Period (input units) of a Perlin sum's lowest octave.
pub fn period(p: &PerlinNoise, xz_scale: f64) -> f64 {
    256.0 / (p.lowest_freq_input_factor * xz_scale)
}

/// One Perlin sum sampled on its torus at fixed y: `vals[iz * n + ix]` at input coordinate
/// (ix * step, iz * step).
/// Big f32 buffers are recycled per thread: allocating and freeing ~70 MB per world on 170
/// threads turns into mmap/munmap and TLB-shootdown storms (40 threads ran 8x slower per world
/// than one).
thread_local! {
    static POOL: std::cell::RefCell<Vec<Vec<f32>>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// A zeroed buffer of `len` (recycled when one is free).
pub fn take_buf(len: usize) -> Vec<f32> {
    POOL.with(|p| {
        let mut p = p.borrow_mut();
        match p.iter().position(|v| v.capacity() >= len) {
            Some(i) => {
                let mut v = p.swap_remove(i);
                v.clear();
                v.resize(len, 0.0);
                v
            }
            None => vec![0f32; len],
        }
    })
}

/// Hand a buffer back for reuse.
pub fn give_buf(v: Vec<f32>) {
    if v.capacity() >= 1 << 16 {
        POOL.with(|p| {
            let mut p = p.borrow_mut();
            if p.len() < 24 {
                p.push(v);
            }
        })
    }
}

impl Drop for Torus {
    fn drop(&mut self) {
        give_buf(std::mem::take(&mut self.vals));
    }
}

#[derive(Clone, Debug)]
pub struct Torus {
    pub period: i64,
    pub step: i32,
    pub n: usize,
    pub vals: Vec<f32>,
}

impl Torus {
    /// Sample `p` (weighted by `value_factor`) at y over its whole period. The y input is
    /// `y * y_scale` for the first sum and `k * y * y_scale` for the second (`y_mult`).
    pub fn sample(p: &PerlinNoise, value_factor: f64, xz_scale: f64, y_scale: f64, y_mult: f64, y: i32, step: i32, octaves: usize) -> Self {
        let per = period(p, xz_scale);
        assert!(per.fract() == 0.0, "non-integer period {per}");
        let per = per as i64;
        assert!(per % step as i64 == 0);
        let n = (per / step as i64) as usize;
        let mut vals = take_buf(n * n);
        // the plane helper takes integer block coords for x/z and an integer y; fold the y
        // multiplier into each term's y frequency instead.
        for mut t in perlin_terms(p, value_factor, xz_scale, y_scale).into_iter().take(octaves) {
            t.fy *= y_mult;
            accumulate_plane(&t, y, 0, 0, step, n, n, &mut vals);
        }
        Self { period: per, step, n, vals }
    }

    /// Like `sample`, but every output value is the mean of a `f x f` block of samples taken
    /// at `step` (a proper low-pass for the highest kept octave), computed in strips so the
    /// full-resolution torus is never stored. The result has spacing `step * f`.
    #[allow(clippy::too_many_arguments)]
    pub fn sample_mean(p: &PerlinNoise, value_factor: f64, xz_scale: f64, y_scale: f64, y_mult: f64, y: i32, step: i32, octaves: usize, f: usize) -> Self {
        let per = period(p, xz_scale);
        assert!(per.fract() == 0.0, "non-integer period {per}");
        let per = per as i64;
        assert!(per % (step as i64 * f as i64) == 0);
        let n_full = (per / step as i64) as usize;
        let n = n_full / f;
        let terms: Vec<OctaveTerm> = perlin_terms(p, value_factor, xz_scale, y_scale)
            .into_iter()
            .take(octaves)
            .map(|mut t| {
                t.fy *= y_mult;
                t
            })
            .collect();
        let strip_rows = (64 / f).max(1) * f; // full-res rows per strip, a multiple of f
        let mut strip = vec![0f32; n_full * strip_rows];
        let mut vals = vec![0f32; n * n];
        let inv = 1.0 / (f * f) as f32;
        let mut r0 = 0;
        while r0 < n_full {
            let rows = strip_rows.min(n_full - r0);
            let buf = &mut strip[..n_full * rows];
            buf.iter_mut().for_each(|v| *v = 0.0);
            for t in &terms {
                accumulate_plane(t, y, 0, (r0 as i64 * step as i64) as i32, step, n_full, rows, buf);
            }
            for rz in 0..rows / f {
                let out = &mut vals[(r0 / f + rz) * n..(r0 / f + rz + 1) * n];
                for dz in 0..f {
                    let row = &buf[(rz * f + dz) * n_full..(rz * f + dz + 1) * n_full];
                    for (ox, o) in out.iter_mut().enumerate() {
                        let mut s = 0.0;
                        for dx in 0..f {
                            s += row[ox * f + dx];
                        }
                        *o += s;
                    }
                }
                out.iter_mut().for_each(|v| *v *= inv);
            }
            r0 += rows;
        }
        Self { period: per, step: step * f as i32, n, vals }
    }

    /// Cell means of the lowest `octaves` octaves on the torus, with cells of `cell` input
    /// units: each octave is sampled at a quarter of its wavelength over ITS OWN period
    /// (octave i repeats every P / 2^i), averaged per cell and tiled. Cost per octave is a
    /// 1024 x 1024 sample grid whatever its period, and the means are proper low-passes.
    #[allow(clippy::too_many_arguments)]
    pub fn cell_means(p: &PerlinNoise, value_factor: f64, xz_scale: f64, y_scale: f64, y_mult: f64, y: i32, octaves: usize, cell: i64) -> Self {
        let per = period(p, xz_scale) as i64;
        let n = (per / cell) as usize;
        let mut vals = vec![0f32; n * n];
        for mut t in perlin_terms(p, value_factor, xz_scale, y_scale).into_iter().take(octaves) {
            t.fy *= y_mult;
            let wavelength = 1.0 / t.fx; // input units per lattice unit
            let oper = (256.0 * wavelength).round() as i64; // this octave's period
            let s = (wavelength / 4.0).round() as i64; // sample spacing
            assert!(s >= 1 && cell % s == 0 && oper % cell == 0, "octave wavelength {wavelength} vs cell {cell}");
            let ns = (oper / s) as usize; // samples per axis over the octave's period
            let per_cell = (cell / s) as usize;
            let nc = (oper / cell) as usize; // cells per axis over the octave's period
            let mut samples = vec![0f32; ns * ns];
            accumulate_plane(&t, y, 0, 0, s as i32, ns, ns, &mut samples);
            let mut means = vec![0f32; nc * nc];
            for cz in 0..nc {
                for dz in 0..per_cell {
                    let row = &samples[(cz * per_cell + dz) * ns..(cz * per_cell + dz + 1) * ns];
                    let out = &mut means[cz * nc..(cz + 1) * nc];
                    for (cx, o) in out.iter_mut().enumerate() {
                        let mut acc = 0.0;
                        for dx in 0..per_cell {
                            acc += row[cx * per_cell + dx];
                        }
                        *o += acc;
                    }
                }
            }
            let inv = 1.0 / (per_cell * per_cell) as f32;
            for iz in 0..n {
                let src = &means[(iz % nc) * nc..(iz % nc + 1) * nc];
                let dst = &mut vals[iz * n..(iz + 1) * n];
                for (ix, d) in dst.iter_mut().enumerate() {
                    *d += src[ix % nc] * inv;
                }
            }
        }
        Self { period: per, step: cell as i32, n, vals }
    }

    /// Bilinear read at a (wrapped) input coordinate.
    #[inline]
    pub fn at(&self, x: f64, z: f64) -> f32 {
        let n = self.n;
        let inv = 1.0 / self.step as f64;
        let (xs, zs) = (x * inv, z * inv);
        let (flx, flz) = (xs.floor(), zs.floor());
        let (fx, fz) = ((xs - flx) as f32, (zs - flz) as f32);
        let (ix, iz, jx, jz) = if n.is_power_of_two() {
            let m = n - 1;
            let (ix, iz) = (flx as i64 as usize & m, flz as i64 as usize & m);
            (ix, iz, (ix + 1) & m, (iz + 1) & m)
        } else {
            let ni = n as i64;
            let (ix, iz) = ((flx as i64).rem_euclid(ni) as usize, (flz as i64).rem_euclid(ni) as usize);
            (ix, iz, (ix + 1) % n, (iz + 1) % n)
        };
        let v00 = self.vals[iz * n + ix];
        let v10 = self.vals[iz * n + jx];
        let v01 = self.vals[jz * n + ix];
        let v11 = self.vals[jz * n + jx];
        let a = v00 + fx * (v10 - v00);
        let b = v01 + fx * (v11 - v01);
        a + fz * (b - a)
    }

    /// 2 x 2 means: half the resolution (a sample now stands for the block between its four).
    pub fn down2(&self) -> Torus {
        let n = self.n / 2;
        let mut vals = take_buf(n * n);
        for iz in 0..n {
            let r0 = &self.vals[(2 * iz) * self.n..(2 * iz + 1) * self.n];
            let r1 = &self.vals[(2 * iz + 1) * self.n..(2 * iz + 2) * self.n];
            let out = &mut vals[iz * n..(iz + 1) * n];
            for (ix, o) in out.iter_mut().enumerate() {
                *o = 0.25 * (r0[2 * ix] + r0[2 * ix + 1] + r1[2 * ix] + r1[2 * ix + 1]);
            }
        }
        Torus { period: self.period, step: self.step * 2, n, vals }
    }

    #[inline]
    pub fn grid(&self, ix: usize, iz: usize) -> f32 {
        self.vals[(iz % self.n) * self.n + (ix % self.n)]
    }
}

/// A NormalNoise at fixed y as two tori: value(X, Z) = first.at(X, Z) + second.at(kX, kZ).
#[derive(Clone, Debug)]
pub struct NoiseTori {
    pub first: Torus,
    pub second: Torus,
    pub xz_scale: f64,
}

impl NoiseTori {
    pub fn new(nn: &NormalNoise, xz_scale: f64, y_scale: f64, y: i32, step: i32, octaves: usize) -> Self {
        let first = Torus::sample(&nn.first, nn.value_factor, xz_scale, y_scale, 1.0, y, step, octaves);
        let second = Torus::sample(&nn.second, nn.value_factor, xz_scale, y_scale, NORMAL_INPUT_FACTOR, y, step, octaves);
        Self { first, second, xz_scale }
    }

    /// Approximate NormalNoise value at block (x, z).
    #[inline]
    pub fn value(&self, x: f64, z: f64) -> f32 {
        let k = NORMAL_INPUT_FACTOR;
        self.first.at(x * self.xz_scale, z * self.xz_scale) + self.second.at(k * x * self.xz_scale, k * z * self.xz_scale)
    }
}

/// World block coordinate (one axis) whose first-sum input is `u` (mod P) and whose
/// second-sum input `k X` is closest to `v` (mod P), among |X| < `limit`. Returns
/// (X, circular error in second-sum units).
pub fn realize_axis(u: f64, v: f64, period: f64, limit: f64) -> (f64, f64) {
    let k = NORMAL_INPUT_FACTOR;
    let mut best = (0.0, f64::MAX);
    let m_max = ((limit - u.abs()) / period).floor() as i64;
    for m in -m_max..=m_max {
        let x = u + period * m as f64;
        if x.abs() >= limit {
            continue;
        }
        let d = (k * x - v).rem_euclid(period);
        let err = d.min(period - d);
        if err < best.1 {
            best = (x, err);
        }
    }
    best
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rng::Xoroshiro;

    #[test]
    fn tori_reproduce_the_noise_far_out() {
        let mut r = Xoroshiro::from_seed(4242);
        let nn = NormalNoise::new(&mut r, -8, &[0.5, 1.0, 2.0, 1.0, 2.0, 1.0, 0.0, 2.0, 0.0]);
        let ys = 0.6666666666666666;
        let y = -56;
        let tori = NoiseTori::new(&nn, 1.0, ys, y, 4, 99);
        let mut worst = 0f64;
        for i in 0..200 {
            // grid-aligned (multiples of 4 in both inputs is impossible for the second sum,
            // so compare at first-sum grid points and accept the bilinear error)
            let x = (i as f64 * 1_234_567.0) % 29_000_000.0 - 14_000_000.0;
            let z = (i as f64 * 7_654_321.0) % 29_000_000.0 - 14_000_000.0;
            let x = (x / 4.0).floor() * 4.0;
            let z = (z / 4.0).floor() * 4.0;
            let exact = nn.get_value(x, y as f64 * ys, z);
            let approx = tori.value(x, z) as f64;
            worst = worst.max((exact - approx).abs());
        }
        // the highest octave (period 128) is bilinearly read at 4-unit spacing in the second sum
        assert!(worst < 0.05, "worst {worst}");
    }

    #[test]
    fn realize_axis_finds_alignments() {
        let p = 65536.0;
        for (u, v) in [(100.0, 50000.0), (64000.0, 3.0), (30000.0, 30000.0)] {
            let (x, err) = realize_axis(u, v, p, 29_999_984.0);
            assert!((x - u).rem_euclid(p) < 1e-6);
            assert!(err < 160.0, "err {err}");
        }
    }
}
