//! An exact Rust port of the official 26.3 overworld terrain fill: for a world seed and a block
//! box, what `NoiseBasedChunkGenerator.doFill` puts in each block (stone, air, water or lava,
//! before surface rules, carvers and features), ignoring structures (beardifier 0) and
//! blending (a new world), with each block's final density. Bit-exact with the game: validated
//! block by block against the game's own fill (`worldgen26 validate`, the Java harness in
//! `java/`).
//!
//! ```no_run
//! let fill = worldgen26::fill(1373340, worldgen26::BlockBox::new(0, -64, 0, 255, -1, 255)).unwrap();
//! assert_eq!(fill.blocks.len(), 256 * 64 * 256);
//! ```

// The game's float comparisons are mirrored as written (a negated comparison is true for NaN),
// and its loops and helper names kept, so the port reads line by line against the Java.
#![allow(
    clippy::neg_cmp_op_on_partial_ord,
    clippy::should_implement_trait,
    clippy::needless_range_loop,
    clippy::manual_range_contains,
    clippy::explicit_counter_loop,
    clippy::manual_memcpy
)]

pub mod aquifer;
pub mod data;
pub mod df;
pub mod interval;
pub mod json;
pub mod mth;
pub mod noise;
pub mod rng;
pub mod sampler;
pub mod volume;
pub mod world;

pub use aquifer::Block;
pub use world::{BlockBox, ChunkFill, Fill, WorldGen, fill};
