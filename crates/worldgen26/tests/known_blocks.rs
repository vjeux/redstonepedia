//! Known blocks of the game's own fill (26.3 `NoiseBasedChunkGenerator.doFill`, no structures, no
//! blending), from the Java harness (`worldgen26 validate --game-file`, then `worldgen26 known`):
//! whole-chunk digests of the blocks and the final densities' bits, and single blocks with their
//! density bits. No Java needed here.

use worldgen26::{Block, BlockBox, WorldGen};

struct GameChunk {
    seed: i64,
    cx: i32,
    cz: i32,
    ymin: i32,
    ymax: i32,
    blocks: u64,
    density: u64,
}

struct KnownBlock {
    seed: i64,
    x: i32,
    y: i32,
    z: i32,
    block: u8,
    density: u32,
}

/// The lava-sea seed at its sea, seed 1373340 at both named places (one with an aquifer lava
/// lake at y -25), seed 42 by an aquifer lava pool.
const CHUNKS: &[GameChunk] = &[
    GameChunk { seed: -6927795221712720884, cx: 576900, cz: 570122, ymin: -64, ymax: 0, blocks: 0x56798aedfcc4455b, density: 0xf5ff9d6822ffc4b0 },
    GameChunk { seed: 1373340, cx: -1560455, cz: -1348233, ymin: -64, ymax: 0, blocks: 0xfdfce0658fb7ba16, density: 0xa0d9b8e82ece4b23 },
    GameChunk { seed: 1373340, cx: -1560481, cz: -1348209, ymin: -64, ymax: 0, blocks: 0x36ed33bcbe89390e, density: 0xdc01251d9cbf632c },
    GameChunk { seed: 42, cx: 63, cz: 0, ymin: -64, ymax: 0, blocks: 0x2842dd2f2be451a8, density: 0x63fc2d3c4d5ee277 },
];

const BLOCKS: &[KnownBlock] = &[
    KnownBlock { seed: -6927795221712720884, x: 9230400, y: 0, z: 9121952, block: 1, density: 0x3c2d7c42 },
    KnownBlock { seed: -6927795221712720884, x: 9230414, y: 0, z: 9121963, block: 2, density: 0xbb8ef3cf },
    KnownBlock { seed: -6927795221712720884, x: 9230408, y: 0, z: 9121964, block: 0, density: 0xbbfe9559 },
    KnownBlock { seed: 1373340, x: -24967280, y: 0, z: -21571728, block: 0, density: 0xbc67b567 },
    KnownBlock { seed: 1373340, x: -24967280, y: 0, z: -21571718, block: 1, density: 0x3b2aa077 },
    KnownBlock { seed: 1373340, x: -24967691, y: -25, z: -21571344, block: 3, density: 0xbb8b063d },
    KnownBlock { seed: 1373340, x: -24967681, y: -25, z: -21571344, block: 2, density: 0xbb1d3734 },
    KnownBlock { seed: 1373340, x: -24967692, y: -25, z: -21571343, block: 3, density: 0xbb941a1a },
    KnownBlock { seed: 1373340, x: -24967681, y: -42, z: -21571332, block: 0, density: 0xbd83f874 },
    KnownBlock { seed: 42, x: 1009, y: -21, z: 0, block: 0, density: 0xbccc4778 },
    KnownBlock { seed: 42, x: 1012, y: -30, z: 1, block: 3, density: 0xbaeab840 },
    KnownBlock { seed: 42, x: 1013, y: -31, z: 1, block: 3, density: 0xbcc98540 },
];

fn fnv64(bytes: impl Iterator<Item = u8>) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in bytes {
        h ^= b as u64;
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    h
}

#[test]
fn whole_chunks_match_the_game() {
    for c in CHUNKS {
        let wg = WorldGen::new(c.seed).unwrap();
        let f = wg.fill_chunk(c.cx, c.cz, c.ymin, c.ymax);
        assert_eq!(fnv64(f.blocks.iter().copied()), c.blocks, "blocks of chunk {} {} of seed {}", c.cx, c.cz, c.seed);
        assert_eq!(fnv64(f.density.iter().flat_map(|d| d.to_bits().to_le_bytes())), c.density, "densities of chunk {} {} of seed {}", c.cx, c.cz, c.seed);
    }
}

#[test]
fn single_blocks_match_the_game() {
    for b in BLOCKS {
        let wg = WorldGen::new(b.seed).unwrap();
        // a small box around the block, through the threaded box fill
        let bbox = BlockBox::new(b.x - 3, b.y - 2, b.z - 3, b.x + 3, b.y + 2, b.z + 3);
        let f = wg.fill(bbox, true, 2);
        let got = f.block(b.x, b.y, b.z);
        let want = [Block::Air, Block::Solid, Block::Water, Block::Lava][b.block as usize];
        assert_eq!(got, want, "block at {} {} {} of seed {}", b.x, b.y, b.z, b.seed);
        assert_eq!(f.density[f.index(b.x, b.y, b.z)].to_bits(), b.density, "density at {} {} {} of seed {}", b.x, b.y, b.z, b.seed);
    }
}

#[test]
fn every_open_block_below_y_minus_54_is_lava() {
    let wg = WorldGen::new(1373340).unwrap();
    let f = wg.fill(BlockBox::new(0, -64, 0, 63, -55, 63), true, 4);
    for (b, d) in f.blocks.iter().zip(&f.density) {
        assert_eq!(*b == Block::Lava as u8, *d <= 0.0);
    }
}
