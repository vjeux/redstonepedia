//! The mushroom crate's continentalness (crates/mushroom, no dependencies) is worldgen26's
//! `overworld/continents` density function, bit for bit.

#[test]
fn mushroom_continents_is_worldgen26s() {
    let data = worldgen26::data::WorldData::v26_3();
    let mut w = mushroom::World::default();
    let mut r = seedfind::peak::JavaRandom::new(7);
    for seed in [1i64, -238622667612756785, 4025, 300122200] {
        let mut c = worldgen26::sampler::Compiler::new(&data.reg, worldgen26::rng::Xoroshiro::from_seed(seed).fork_positional());
        let cont = c.sampler(&worldgen26::df::Df::Ref("minecraft:overworld/continents".into())).unwrap();
        let prog = c.finish().unwrap();
        let mut ctx = worldgen26::sampler::Ctx::new(prog.caches.len());
        w.seed(seed);
        for _ in 0..20_000 {
            let (qx, qz) = (r.next_int_bound(15_000_000) - 7_500_000, r.next_int_bound(15_000_000) - 7_500_000);
            let want = cont.value(&prog, &mut ctx, qx * 4, 0, qz * 4);
            assert_eq!(w.cell(qx, qz).to_bits(), want.to_bits(), "seed {seed} cell {qx} {qz}");
        }
    }
}
