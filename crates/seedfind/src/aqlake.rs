//! Aquifer lava lakes (y -50..-11). Partially flooded aquifer cells of a lava macro cell fill a
//! cavern up to their level (about -20 for the cells located in y -40..-1), so a big cavern at
//! y ~ -30 becomes a lava lake where the aquifer says so. The cavern (cheese + layer) is the same in
//! every copy of a pair alignment (every 331 period blocks); the aquifer noises are not: each copy
//! is a separate draw. A cheap score per copy: the cavern's open points at y -30 that sit in a
//! lava macro cell (|aquifer_lava| > 0.3 at (x/64, y/40, z/64): `Aquifer.computeFluidType`) with a
//! partially flooded floodedness ((0.4, 0.8] at the point: `computeSurfaceLevel` below land).

use crate::noise::NormalNoise;
use crate::sea::{NoiseSpec, SeaParams, make_noise, proxy_g};

pub struct AqNoises {
    pub lava: NormalNoise,
    pub flood: NormalNoise,
}

impl AqNoises {
    pub fn new(seed: u64) -> Self {
        let lava = make_noise(
            seed,
            &NoiseSpec { name: "minecraft:aquifer_lava".into(), first_octave: -1, amplitudes: vec![1.0], xz_scale: 1.0, y_scale: 1.0 },
        );
        let flood = make_noise(
            seed,
            &NoiseSpec {
                name: "minecraft:aquifer_fluid_level_floodedness".into(),
                first_octave: -7,
                amplitudes: vec![1.0],
                xz_scale: 1.0,
                y_scale: 0.67,
            },
        );
        Self { lava, flood }
    }

    /// The macro cell (64 x 40 x 64) of (x, y, z) picks lava.
    pub fn lava_at(&self, x: i64, y: i64, z: i64) -> bool {
        let (mx, my, mz) = (x.div_euclid(64), y.div_euclid(40), z.div_euclid(64));
        self.lava.get_value(mx as f64, my as f64, mz as f64).abs() > 0.3
    }

    /// The floodedness at (x, y, z) is in the partially flooded band (below land).
    pub fn partial_at(&self, x: i64, y: i64, z: i64) -> bool {
        let v = self.flood.get_value(x as f64, y as f64 * 0.67, z as f64).clamp(-1.0, 1.0);
        v > 0.4 && v <= 0.8
    }
}

/// The open points (offsets from (x, z), at `step`) of the cavern around (x, z) at height `y`:
/// the cheese + layer proxy (all cheese octaves) below 0, no bottom slide.
pub fn open_mask(seed: u64, p: &SeaParams, x: i64, z: i64, half: i64, step: i64, y: i32) -> Vec<(i64, i64)> {
    let cheese = make_noise(seed, &p.cheese);
    let layer = make_noise(seed, &p.layer);
    let mut out = Vec::new();
    for dz in (-half..=half).step_by(step as usize) {
        for dx in (-half..=half).step_by(step as usize) {
            let (bx, bz) = ((x + dx) as f64, (z + dz) as f64);
            let c = cheese.get_value(bx * p.cheese.xz_scale, y as f64 * p.cheese.y_scale, bz * p.cheese.xz_scale);
            let l = layer.get_value(bx * p.layer.xz_scale, y as f64 * p.layer.y_scale, bz * p.layer.xz_scale);
            if proxy_g(c, l) < 0.0 {
                out.push((dx, dz));
            }
        }
    }
    out
}

/// How many of the mask's points around (x, z) are lava-aquifer points at height `y`.
pub fn lake_score(aq: &AqNoises, mask: &[(i64, i64)], x: i64, z: i64, y: i64) -> usize {
    mask.iter().filter(|&&(dx, dz)| aq.lava_at(x + dx, y, z + dz) && aq.partial_at(x + dx, y, z + dz)).count()
}

/// Stage A for lakes: the sea search's caverns at y = `p.y` (the caller sets it to ~-30 with a
/// threshold of 0: no bottom slide up there), each scored by its aquifer-lava area: the open
/// points (16-block grid, all cheese octaves) whose macro cell picks lava and whose floodedness
/// is partial. The candidates' `volume` is that area in blocks (`area` the cavern's).
/// The slices a lake candidate is scored on (the lake spans y -51..-11; one slice at -30 alone
/// barely ranks candidates: rank correlation with the exact lake 0.29 for these three vs 0.0
/// within a band of the -30 score).
pub const LAKE_YS: [i32; 3] = [-38, -30, -22];

pub fn scan_world_lake(seed: u64, p: &SeaParams, step: i64) -> Vec<crate::sea::Candidate> {
    let caverns = crate::sea::scan_world_v5(seed, p);
    let aq = AqNoises::new(seed);
    let mut out: Vec<crate::sea::Candidate> = caverns
        .into_iter()
        .take(12)
        .map(|mut c| {
            // each slice stands for 8 levels: the score reads as lake blocks
            let s: usize = LAKE_YS
                .iter()
                .map(|&y| {
                    let mask = open_mask(seed, p, c.x, c.z, 448, step, y);
                    lake_score(&aq, &mask, c.x, c.z, y as i64)
                })
                .sum();
            c.volume = (s as i64 * step * step * 8) as f64;
            c
        })
        .collect();
    out.sort_by(|a, b| b.volume.partial_cmp(&a.volume).unwrap());
    out
}
