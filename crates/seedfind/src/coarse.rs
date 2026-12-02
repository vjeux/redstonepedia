//! Coarse, coherent evaluation of noise octaves on regular 2D grids (fixed y), for scanning
//! whole worlds. Approximate (f32 inner math): a filter, never a result.
//!
//! An octave at fixed y is, inside one lattice cell, `lerp(sz, lerp(sx, P0, P1), lerp(sx, Q0, Q1))`
//! with P/Q linear in (fx, fz): the y lerp is folded into the eight corner dot products once
//! per cell, so a sample costs a dozen fused multiply-adds and no hashing.

use crate::noise::{mth_floor, smoothstep, ImprovedNoise, NormalNoise, GRADIENT, NORMAL_INPUT_FACTOR};

/// One ImprovedNoise octave of a NormalNoise, with its total weight in the noise's value.
#[derive(Clone, Copy, Debug)]
pub struct OctaveTerm<'a> {
    pub noise: &'a ImprovedNoise,
    /// noise-space units per block (x, y, z).
    pub fx: f64,
    pub fy: f64,
    pub fz: f64,
    pub weight: f64,
}

/// The octave terms of `nn` sampled as `noise(x * xz_scale, y * y_scale, z * xz_scale)`,
/// lowest frequency first; `max_per_perlin` keeps only the lowest N nonzero octaves of each
/// of the two Perlin sums.
pub fn octave_terms(nn: &NormalNoise, xz_scale: f64, y_scale: f64, max_per_perlin: usize) -> Vec<OctaveTerm<'_>> {
    let mut out = Vec::new();
    for (pi, p) in [&nn.first, &nn.second].into_iter().enumerate() {
        let m = if pi == 0 { 1.0 } else { NORMAL_INPUT_FACTOR };
        let mut freq = p.lowest_freq_input_factor;
        let mut amp = p.lowest_freq_value_factor;
        let mut kept = 0;
        for (i, l) in p.levels.iter().enumerate() {
            if let Some(noise) = l {
                if kept < max_per_perlin {
                    out.push(OctaveTerm {
                        noise,
                        fx: xz_scale * m * freq,
                        fy: y_scale * m * freq,
                        fz: xz_scale * m * freq,
                        weight: p.amplitudes[i] * amp * nn.value_factor,
                    });
                }
                kept += 1;
            }
            freq *= 2.0;
            amp /= 2.0;
        }
    }
    out
}

/// Largest possible |value| of the octaves NOT kept by `octave_terms(.., n)` (bound on the
/// remainder): sum of weight * max|ImprovedNoise| (<= 1.0 for Minecraft's gradients... use 1.1
/// for safety margin on corner cases).
pub fn remainder_bound(nn: &NormalNoise, max_per_perlin: usize) -> f64 {
    let mut s = 0.0;
    for p in [&nn.first, &nn.second] {
        let mut amp = p.lowest_freq_value_factor;
        let mut kept = 0;
        for (i, l) in p.levels.iter().enumerate() {
            if l.is_some() {
                if kept >= max_per_perlin {
                    s += (p.amplitudes[i] * amp).abs() * 1.1;
                }
                kept += 1;
            }
            amp /= 2.0;
        }
    }
    s * nn.value_factor
}

#[inline(always)]
fn perm(n: &ImprovedNoise, i: i32) -> i32 {
    n.p[(i & 255) as usize] as i32
}

/// `out[iz * nx + ix] += weight * octave(x0 + ix*step, y, z0 + iz*step)` (approximately).
///
/// Per lattice row of cells (one `iz`), every sample's value is
/// `A + B fz + sz (E + F fz)` with A, B, E, F depending only on the sample's x: they are
/// filled once per band and each grid row then costs four FMAs per sample.
#[allow(clippy::too_many_arguments)]
pub fn accumulate_plane(t: &OctaveTerm, y: i32, x0: i32, z0: i32, step: i32, nx: usize, nz: usize, out: &mut [f32]) {
    // per-call scratch, recycled per thread (small allocations on 170 threads scaled
    // terribly: the pair loop ran 20x slower per world at 64 threads)
    thread_local! {
        static SCRATCH: std::cell::RefCell<(Vec<i32>, Vec<f32>, Vec<f32>, Vec<f32>, Vec<f32>, Vec<f32>, Vec<f32>)> =
            const { std::cell::RefCell::new((Vec::new(), Vec::new(), Vec::new(), Vec::new(), Vec::new(), Vec::new(), Vec::new())) };
    }
    SCRATCH.with(|s| {
        let mut s = s.borrow_mut();
        let (ixs, fxs, sxs, a_, b_, e_, f_) = &mut *s;
        ixs.resize(nx, 0);
        for v in [&mut *fxs, &mut *sxs, &mut *a_, &mut *b_, &mut *e_, &mut *f_] {
            v.resize(nx, 0.0);
        }
        accumulate_plane_in(t, y, x0, z0, step, nx, nz, out, ixs, fxs, sxs, a_, b_, e_, f_)
    })
}

#[allow(clippy::too_many_arguments)]
fn accumulate_plane_in(
    t: &OctaveTerm,
    y: i32,
    x0: i32,
    z0: i32,
    step: i32,
    nx: usize,
    nz: usize,
    out: &mut [f32],
    ixs: &mut [i32],
    fxs: &mut [f32],
    sxs: &mut [f32],
    a_: &mut [f32],
    b_: &mut [f32],
    e_: &mut [f32],
    f_: &mut [f32],
) {
    debug_assert_eq!(out.len(), nx * nz);
    let n = t.noise;
    let yy = y as f64 * t.fy + n.yo;
    let iy = mth_floor(yy);
    let fy = (yy - iy as f64) as f32;
    let sy = smoothstep(yy - iy as f64) as f32;
    for k in 0..nx {
        let xx = (x0 as f64 + (k as i64 * step as i64) as f64) * t.fx + n.xo;
        let ix = mth_floor(xx);
        let f = xx - ix as f64;
        ixs[k] = ix;
        fxs[k] = f as f32;
        sxs[k] = smoothstep(f) as f32;
    }
    let w = t.weight as f32;
    const OFF: [[f32; 3]; 8] = [
        [0.0, 0.0, 0.0],
        [1.0, 0.0, 0.0],
        [0.0, 1.0, 0.0],
        [1.0, 1.0, 0.0],
        [0.0, 0.0, 1.0],
        [1.0, 0.0, 1.0],
        [0.0, 1.0, 1.0],
        [1.0, 1.0, 1.0],
    ];
    let mut kz = 0;
    while kz < nz {
        let zz0 = (z0 as f64 + (kz as i64 * step as i64) as f64) * t.fz + n.zo;
        let iz = mth_floor(zz0);
        // the band: consecutive rows in the same lattice z cell
        let mut kz_end = kz + 1;
        while kz_end < nz {
            let zz = (z0 as f64 + (kz_end as i64 * step as i64) as f64) * t.fz + n.zo;
            if mth_floor(zz) != iz {
                break;
            }
            kz_end += 1;
        }
        // fill A, B, E, F for the band
        let mut k = 0;
        while k < nx {
            let ix = ixs[k];
            let mut end = k + 1;
            while end < nx && ixs[end] == ix {
                end += 1;
            }
            let i = perm(n, ix);
            let j = perm(n, ix + 1);
            let kk = perm(n, i + iy);
            let l = perm(n, i + iy + 1);
            let i1 = perm(n, j + iy);
            let j1 = perm(n, j + iy + 1);
            let h = [
                perm(n, kk + iz),
                perm(n, i1 + iz),
                perm(n, l + iz),
                perm(n, j1 + iz),
                perm(n, kk + iz + 1),
                perm(n, i1 + iz + 1),
                perm(n, l + iz + 1),
                perm(n, j1 + iz + 1),
            ];
            let mut kc = [0f32; 8];
            let mut gxs = [0f32; 8];
            let mut gzs = [0f32; 8];
            for c in 0..8 {
                let g = GRADIENT[(h[c] & 15) as usize];
                let (gx, gy, gz) = (g[0] as f32, g[1] as f32, g[2] as f32);
                kc[c] = -gx * OFF[c][0] + gy * (fy - OFF[c][1]) - gz * OFF[c][2];
                gxs[c] = gx;
                gzs[c] = gz;
            }
            let fold = |u: usize, v: usize| -> (f32, f32, f32) {
                (kc[u] + sy * (kc[v] - kc[u]), gxs[u] + sy * (gxs[v] - gxs[u]), gzs[u] + sy * (gzs[v] - gzs[u]))
            };
            let (kp0, xp0, zp0) = fold(0, 2);
            let (kp1, xp1, zp1) = fold(1, 3);
            let (kq0, xq0, zq0) = fold(4, 6);
            let (kq1, xq1, zq1) = fold(5, 7);
            for s in k..end {
                let fx = fxs[s];
                let sx = sxs[s];
                let a = kp0 + xp0 * fx + sx * ((kp1 - kp0) + (xp1 - xp0) * fx);
                let b = zp0 + sx * (zp1 - zp0);
                let c = kq0 + xq0 * fx + sx * ((kq1 - kq0) + (xq1 - xq0) * fx);
                let d = zq0 + sx * (zq1 - zq0);
                a_[s] = a;
                b_[s] = b;
                e_[s] = c - a;
                f_[s] = d - b;
            }
            k = end;
        }
        for r in kz..kz_end {
            let zz = (z0 as f64 + (r as i64 * step as i64) as f64) * t.fz + n.zo;
            let fz64 = zz - iz as f64;
            let fz = fz64 as f32;
            let sz = smoothstep(fz64) as f32;
            let row = &mut out[r * nx..(r + 1) * nx];
            for s in 0..nx {
                let lo = a_[s] + b_[s] * fz;
                let d = e_[s] + f_[s] * fz;
                row[s] += w * (lo + sz * d);
            }
        }
        kz = kz_end;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rng::Xoroshiro;

    #[test]
    fn plane_matches_exact_noise() {
        let mut r = Xoroshiro::from_seed(99);
        let nn = NormalNoise::new(&mut r, -8, &[0.5, 1.0, 2.0, 1.0, 2.0, 1.0, 0.0, 2.0, 0.0]);
        let terms = octave_terms(&nn, 1.0, 0.6666666666666666, 99);
        let (nx, nz, step) = (40usize, 30usize, 7);
        let (x0, z0, y) = (-1000, 3333, -56);
        let mut out = vec![0f32; nx * nz];
        for t in &terms {
            accumulate_plane(t, y, x0, z0, step, nx, nz, &mut out);
        }
        let mut worst = 0f64;
        for kz in 0..nz {
            for kx in 0..nx {
                let x = x0 + (kx as i32) * step;
                let z = z0 + (kz as i32) * step;
                let exact = nn.get_value(x as f64, y as f64 * 0.6666666666666666, z as f64);
                worst = worst.max((exact - out[kz * nx + kx] as f64).abs());
            }
        }
        assert!(worst < 1e-4, "worst {worst}");
    }
}
