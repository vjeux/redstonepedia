use seedfind::coarse::{accumulate_plane, octave_terms};
use seedfind::noise::NormalNoise;
use seedfind::rng::Xoroshiro;
use std::time::Instant;

fn main() {
    let mut r = Xoroshiro::from_seed(12345);
    let cheese = NormalNoise::new(&mut r, -8, &[0.5, 1.0, 2.0, 1.0, 2.0, 1.0, 0.0, 2.0, 0.0]);
    let layer = NormalNoise::new(&mut r, -8, &[1.0]);
    let mut terms = octave_terms(&cheese, 1.0, 0.6666666666666666, 3);
    terms.extend(octave_terms(&layer, 1.0, 8.0, 1));
    let (n, step) = (1152usize, 16);
    let mut out = vec![0f32; n * n];
    let t0 = Instant::now();
    let reps = 20;
    for rep in 0..reps {
        out.iter_mut().for_each(|v| *v = 0.0);
        for t in &terms {
            accumulate_plane(t, -56, rep * 20000, 777, step, n, n, &mut out);
        }
    }
    let dt = t0.elapsed().as_secs_f64();
    let evals = (reps as f64) * (n * n) as f64 * terms.len() as f64;
    println!("terms {} samples/tile {} : {:.2} ns per sample-octave, {:.1} ms per tile", terms.len(), n * n, dt / evals * 1e9, dt / reps as f64 * 1e3);
    let s: f64 = out.iter().map(|v| *v as f64).sum();
    println!("checksum {s}");
}
