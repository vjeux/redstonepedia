# seedfind: world seed search (crates/seedfind)

Finds world seeds of the official Java 26.3 game with an interesting feature. The first search:
the **largest connected lava body in caves** of the overworld (vjeux 2026-12-01: "lava in caves,
not surface").

## Results (official 26.3 server, 6-connected lava sources)

| seed | kind | where | lava sources |
|---|---|---|---|
| 8867270 | aquifer lake, y -51..-14 | /tp -1835906 -36 -24223899 | **771,517** (copies 717,571; 581,660; 561,454; 547,990) |
| 12730391 | aquifer lake | /tp -1734918 -30 -20959028 | 734,814 |
| 113158708 | aquifer lake | /tp -6298212 -17 2638494 | 706,404 |
| 21298537 | aquifer lake | /tp 1965628 -34 15955033 | 701,609 |
| 14724469 | aquifer lake | /tp 18326090 -22 6789309 | 698,463 |
| 155483 | aquifer lake, y -51..-15 | /tp -8092558 -30 -308931 | 630,417 (copies 606,471; 497,994) |
| 7980571 | bottom sea, y -62..-54 | /tp 25991314 -54 4059990 | **466,619** (copies 357k-458k) |
| 4424331 | bottom sea | /tp 9649464 -54 26726012 | 465,831 (copies 452,869-457,471) |
| 3992514 | bottom sea | /tp 22728676 -54 -3977464 | 441,640 |
| -6927795221712720884 | bottom sea | /tp 9230178 -54 9122082 | 417,055 (the 1.18 video's record: 411,513) |

**The video's claims on the official servers** ("Finding the Biggest Lava Lake in Minecraft",
youtube.com/watch?v=0Rf4HvqSmzo), at each of its `/tp`s on every build from 21w43a to 26.3
(`seedfind verify --version V [--square] [--diameter]`; `surface-verify --version V --gap 1`
merges bodies at most one block apart). No build gives its numbers. Its spots are real: the sea
sits at its coordinates with the same extent on every build that has it, and from 26.1 on its
spot holds its four lakes; so its counts likely come from its own method:

| build | surface lake at its /tp (bodies within a block merged): lava, columns | biggest sea |
|---|---|---|
| the video | 4 lakes fused, 371 open lava | 411,513 |
| 21w43a to 1.18-pre6 | none at its spot (the nearest surface lakes 85+ blocks away) | 417,682 (21w43a); 418,678 to 418,739 (21w44a to pre5); none (pre6) |
| 1.18-pre7 to rc1 | 232 to 234 lava, 173 to 175 columns | none (its largest body there: 33,440) |
| 1.18-rc2 to 1.18.1 | 232 to 234, 173 to 175 | 417,304 to 417,309 |
| 1.18.2 to 1.21.11 | 224 to 228, 168 to 171 | 417,047 to 417,060 |
| 26.1 to 26.3 | 4 lakes in two pools split by a one-block wall: 419 to 423, 328 to 329 (339 fused at one height) | 417,054 to 417,055 |

On 1.18 its longest sea spans 952 x 408 (farthest columns 988 apart; the video: 1,012), and its
"315 x 315 square" sea holds at most a 73 x 73 all-lava square (y -55) and spans 435 x 508. The
26.3 lake model finds none of its lakes at the surface spot before 26.1: surface lakes were
placed differently until then.

**The 1,000 largest found** (one row per world, its best copy):
[designs/seedfind/cave-lava-top1000.tsv](../designs/seedfind/cave-lava-top1000.tsv), written by
`seedfind top-list` from every run's `.exact` and `.real` files. `measured` is `server` for an
official count and `fill` for the exact noise fill alone (no carvers, no structures): the server's
count of a lake has been 82% to 106% of its fill (seed 19354161's 810,798-block fill counts
661,561: a carver cut 96,055 off it).

## Two kinds of big lava bodies

- **The lava sea.** Below y = -54 every open cave block is lava (the aquifer's global fluid):
  wide `cave_cheese` caverns that reach the bottom, where `cave_layer` is near zero, hold 4 to 8
  levels of lava. Prior art: the 1.18 video "Finding the Biggest Lava Lake in Minecraft"
  (411,513 blocks, seed -6927795221712720884).
- **The aquifer lake.** Higher up, aquifer cells located in y -40..-1 that are partially flooded
  (floodedness in (0.4, 0.8]) inside a lava macro cell (`|aquifer_lava| > 0.3` at (x/64, y/40,
  z/64)) fill a cavern with lava up to their level (about -20): 25 to 37 levels deep. The
  biggest of these beat the biggest seas by 15%.

## Why a whole world fits in two tori (the period trick)

`ImprovedNoise` hashes the lattice with `& 255`, so each octave of a Perlin sum repeats every 256
lattice cells. For `cave_cheese` (lowest octave 2^-8 per block) the whole first sum of the
`NormalNoise` repeats every P = 65,536 blocks in x and z; the second sum is read at
k = 1.0181268882175227 times the input, so it repeats every P/k. The world's field at (x, z) is
c1(x mod P) + c2(k x mod P): two tori of 65,536^2 blocks. A world (+-30M blocks) holds 915 period
blocks per axis, and each realizes the second torus at offset (k - 1) P m mod P, so nearly every
alignment of a first-torus place with a second-torus place exists somewhere in the world (within
+-75 blocks). A world's best cavern is the best pair of deep regions of the two tori.

Every 331 period blocks (21,692,416 blocks) the second sum's offset comes back to 0.02 blocks, so
each cavern has up to 9 copies in the world. Every noise whose lowest octave period divides
65,536 repeats there too (cheese, layer, noodles, spaghetti, the aquifer's lava and floodedness);
what differs between copies is the terrain (continents, erosion: octave -9), the aquifer's spread
levels and cell jitter, carvers and structures. Seas differ by a few % between copies; lakes by
up to 15%; a structure can cut a sea (seed 7980571: 466,619 in one copy, 357,382 in another).

## The pipeline (`sea-scan`, each box runs all of it on its own worlds)

**Stage A, seas (default; ~0.07 s per world on one core, ~940 worlds/s per 174-core box):**
1. Each cheese sum's 2 lowest octaves are streamed over its torus at 32-block spacing in strips,
   box-filtered at 256 and 512 blocks and reduced to the 256 deepest per-block minima per scale
   (`stream_blobs`; no torus is kept, ~1 MB per thread); the third octave's box mean is added at
   those candidates only and the 64 deepest kept (`refine_blobs`).
2. Every pair of blobs is realized in the world (`Realizer`) and scored on a 15 x 15 window at
   64-block spacing read from the two blobs' patches (cheese + `cave_layer`), largest
   4-connected component of the proxy `g = 4 L^2 + clamp(0.27 + C, -1, 1) < -0.234375` (the
   y = -56 corner), depth from the y = -64/-56/-48 interpolation; a pair whose center is far from
   open is skipped.
3. The 24 best are evaluated from the noises on an 81 x 81 window at 16 blocks (4 octaves).

Quality is measured against a slow "gold" configuration on 1,500 worlds (`sea-quality`,
`sea-compare`; gold = `--v1 --blobs 48 --pairs 120 --alts 3`): v5 is within 2% of gold in 15/15
of gold's top worlds. Allocation-free hot loops matter: small allocations on 170 threads made
the pair loop 20x slower.

**Stage A, lakes (`--lake`):** the same caverns at y -30 (threshold 0: no bottom slide up there),
each scored on y -38, -30 and -22 by its aquifer-lava area (`aqlake`): one slice alone barely
ranks lakes. On 1,500 random worlds the 8 best scores held exact lakes of 86k to 325k.

**Stage B (inline, `--exact-min`):** the exact noise fill (`worldgen26`, bit-exact with the
game's `doFill`: final density and aquifers, no carvers or structures) of each copy of a
candidate, flood-filled. The proxy is off by -6% to +9% (seed 7980571: estimated 420k, filled
454k), so B runs on everything near the top.

**Stage C (inline, `--real-min`; or `verify`, `verify-list`):** the official server generates the
area (`terrain::worldgen::generate`, as `mctas terrain gen`, `--processors` worldgen threads) and
the saved chunks' lava is flood-filled (sources and flowing apart). Carvers add 1-4% to a sea
and up to 3% to a lake; structures can cut a sea.

## The biggest mushroom island (`crates/mushroom`)

The fourth search (vjeux 2026-12-02): the largest mushroom fields island of a default world (the
"Small Biomes" world type). Its size is its biome area: biome cells (4 x 4 blocks, the noise
biome's resolution) times 16. That is how the published records count it: the 0.19m island of
seed -238622667612756785 at -616 -748 is 11,917 cells = 190,672 blocks (`mushroom island`).

- **The biome.** `OverworldBiomeBuilder` gives mushroom fields the continentalness span
  [-1.2, -1.05] with every other parameter full range and depth 0 and 1, like every surface
  biome; the deep ocean starts at -1.05. So a surface biome cell is mushroom fields exactly where
  `overworld/continents` (the `continentalness` noise at x/4 with the game's `offset` shift,
  quantized as `Climate.quantizeCoord`) is below -1.05, and an island is a 4-connected set of
  such cells.
- **The scan** is its own crate with no dependencies (`crates/mushroom`, ~2,750 lines with its
  calibration tools, a 780 KB stripped binary that builds in 3 s): the game's Xoroshiro, MD5
  name seeds and 26.3 noise
  (bit-exact against worldgen26's density function: `seedfind/tests/mushroom_exact.rs`), and the
  method in its `lib.rs` header: the continentalness as two tori (t1(x mod P) + t2(k x mod P),
  P = 524,288), their basins on a 128-block grid, basin pairs realized where each world puts
  them, places scored on a 512-block grid, the best flooded on the 128-block grid and the largest
  measured exactly. No allocation per world once a thread's buffers have grown (a test counts
  them). Earlier versions lived in seedfind (a 75 MB binary on mctas and worldgen26) and were
  removed.
- **Speed** per 172-thread box: the first basin-pairs scan 36k worlds an hour; without
  allocations 310k; the tori streamed strip by strip (octaves 1-3 tiled from their own periods,
  basins from runs of below-bound bits), pairs from a realization table, every grid a power of
  two: 2.4M; then, since only the largest island matters (vjeux), the tori and their basins on
  the 512-block grid only (16 times fewer samples) with pairs below -1.7: 0.027 s a world on an
  idle core against 0.096 before; the first window counts on the 1,024-block grid: 0.025 s.
  After the filters, the class noise and the store below (Dec 3): 0.0021 s a world on an idle
  core; a shared 176-thread Zen 4 box scans ~105M worlds an hour, a 160-thread Zen 5 one ~170M
  (140,800 random worlds on the dev box's 176 threads: 4.7-5.0 s). By Dec 3 9:00, with the
  filters set by the 7.3m+ islands, both tori's main passes by x classes in fixed point with
  early stops, both tori's coarse pre-tests and lazy seeding: 0.000375 s a world on an idle core,
  139,200 random worlds on a 174-thread box 0.88-0.90 s. By 9:30, with the coarse two-torus
  test: 0.000342 s, 0.75-0.80 s. By 9:50, the first torus's pre-test at the 7.3m+ islands'
  minimum: 0.000327 s, 0.72-0.78 s. By 10:30, with `level_at` and the pre-tests dropping isolated
  cells, `realize8` and `Coarse8`: 0.000294 s, 0.65 s. Margins for the islands a record could be
  (coarse test at 7 cells, `region_min` 10, `keep` 150; Dec 3 10:46-11:00) cost it back:
  0.000320 s, 0.71 s. By 11:46, with the second two-torus test at 36 cells and `basin_min` 5:
  0.000283 s, 0.65 s (~770M worlds an hour on a 174-thread box). By 20:40, with the coarse and
  second two-torus tests set by the 8m+ islands: 0.000243 s against 0.000288 the same day;
  1,392,000 random worlds 4.59 s against 5.64 s (~1.1B worlds an hour on a 174-thread box
  against ~890M).
- **Skipping worlds by their basins' areas** (vjeux: "a property to test whether two tori can
  yield a big island cheaply"). A big island needs both tori low over a broad area at the same
  place, so a torus's sublevel sets say how good it can be: L(A), the level at which its largest
  low region first reaches A cells (`mushroom lcurve`, the merge tree in value order). On 132
  worlds whose 6m+ island the scan finds against 5,000 random worlds, L1(23) + L2(23) (6m blocks)
  at the positives' largest drops 95.4% of random worlds with none lost, the first torus alone
  (L1(9)) 70.6%. The same information comes free from the basin pass: the largest region below
  -0.6 had at least 10 cells in the first torus and 11 in the second in every positive (11 or
  more in the 6.8m+ ones). `Opts::region_min` = 10: a world whose first torus has no 10-cell
  basin is skipped before the second torus is computed (64% of random worlds), then one whose
  second has none (87% in all). All 132 positives and both records are still found; 0.0132 s a
  world on an idle core against 0.0272 (1,000 random worlds).
- **The two-torus test** (`Opts::phi_area` = 23, `phi_max` = -1.0): L1(23) + L2(23) itself, for
  the worlds both basin areas let through. `level_at` gets each level exactly (0 of 1,300 tori
  differ from the full merge tree, `mushroom levels`) without sorting the torus: the regions
  below -0.45 are labeled from runs of below-bound bits (the basin pass's method), only the cells
  of regions of 23 cells or more are joined, those below -0.6 in any order when no -0.6 basin
  has 23 cells (the basin pass says so) and the rest bucket by bucket in value order, stopping at
  23 cells: ~1.4 ms a torus, only for the 12.7% of worlds past the basin areas. At -1.0 it
  passes 4.8% of random worlds; of the 301 worlds of every finished range whose 6m+ island the
  scan finds, it keeps 300 (all 43 with 6.5m+, all four 7m+): 0.0104 s a world against 0.0126.
- **The cut set by the islands a record could be** (`phi_max` = -1.03): calibrated on 6m+
  islands the test reached -0.997 at most, on 6.5m+ ones -1.035, on 6.8m+ ones -1.076 (`mushroom
  lcurve --min-island`). At -1.03 every 6.5m+ world the scan finds is kept (and all four 7m+)
  while 1.6% of random worlds get to their pairs against 4.4%.
- **Then set by the 7m+ islands** (`phi_max` = -1.05, `phi_cap` = -0.47), once the record was
  7.89m: the 22 worlds of ~1.1B with a 7m+ island reach -1.052 at most (each torus -0.489; the 8
  largest, 7.2m+, -1.069; the record -1.164), so -1.05 keeps all 22 while 0.7% of random worlds
  get to their pairs: 140,800 random worlds on 176 threads 5.20-5.37 s against 5.80-5.89 (-1.045:
  5.32; -1.06 loses a 7m+ world). It keeps 147 of the 160 worlds with a 6.5m+ island (157 at
  -1.03). The cap -0.47 labels fewer runs (the test 10% faster) and keeps the same worlds; -0.48
  loses a 6.5m+ one.
- **Then by the 7.3m+ islands** (`region_min` = 11, `phi_max` = -1.065, `phi_cap` = -0.50),
  once the record was 8.07m: the 32 known worlds with a 7.3m+ island (the top-1000 list and the
  scan files of seeds 1 to 4.0B) reach -1.069 at most and each torus -0.506 (the 16 with a
  7.5m+ island: -1.090, -0.520), and the 16 have basins of 11+ cells in both tori (one 7.3m+
  world has 10). These keep all 16 7.5m+ worlds and 31 of the 32 7.3m+: 139,200 random worlds
  on 174 threads 2.53-2.59 s against 3.16-3.37 (1.25x; -1.065 and -0.50 alone 1.09x, -1.08
  1.13x but it loses a 7.3m+ world).
- **The stored tori in fixed point** (i16, 8,192 steps a unit, 1.2e-4 apart): with every core
  busy the 4 MB f32 store of every torus slowed 12 times (memory bandwidth: 5 MB a world, most
  never read), and halving it sped up the parts reading memory too. 70,400 random worlds on 176
  threads: 3.22 s against 4.62 (and 5.01 at -1.0). Streaming stores (rows 64-byte aligned:
  `Tor`) then skip the read of every line before it is written and keep the store out of the
  caches the noise and the basin pass use: 140,800 worlds 5.79 s against 6.55, every part
  faster (store 0.29 ms a world against 0.41, basin pass 0.96 against 1.16). The store and the
  basin pass's below-bound bits are then made in `band_row` itself, as each 64 samples come out
  of the registers (one bits word a step), so no row is read back for them: with every core busy
  140,800 worlds 4.69-5.05 s against 4.97-5.57 (the basin pass 0.79-0.84 ms a world against
  1.01-1.14; on an idle core 2% slower, the streaming stores crowding the permutes).
- **The first torus stored only when needed.** With every core busy, streaming a torus's 2 MB
  to memory costs 17% of computing it (every world stopped after the first torus: 2.11-2.21 s
  against 2.57-2.60 for 140,800 worlds), and only the 12.7% of worlds both tori's basins let
  through ever read the first torus's values. So it is computed without its store (its basins
  only) and, for those worlds, again as a store-only pass after the second torus: 140,800
  random worlds on 176 threads 4.01-4.10 s against 4.55-4.62 (1.12x; idle unchanged), every
  line of `mushroom world` identical. The second torus keeps its store: deferring it would
  recompute it for 12.7% of worlds to save the store on 23%.
- **Tried and dropped (filters):** a first-torus basin of 11 cells instead of 10 (6% faster,
  every 6.5m+ world kept, but at 12 a 7m+ record is lost: one sits at 11); ranking places for
  the window counts by their probe's depth (6 of 44 6.5m+ worlds kept); labeling below -0.6
  in the two-torus test when a 23-cell basin exists (exact, rarely used). Against the 7m+
  islands (Dec 3): basins below -0.65 with 8 cells (8% faster, keeps all 7m+ but loses islands of
  6.82m, 6.77m, 6.61m); pairs below -1.75 (loses 4 of 25 7m+ worlds); places below -1.4 (no
  faster); the first torus's two-torus level before the second torus is made (the same worlds,
  5% slower: the level reads the streamed torus back from memory; at 30 cells, where the first
  torus alone drops 90.6% of random worlds, it skips the second torus for 45% more worlds but
  still only breaks even, and storing the first torus through the caches makes it 9% slower);
  the test at 30 cells (7.9m blocks: -0.98 keeps all 7m+ worlds and passes 0.38% of random
  ones, but its cap of -0.45 labels more cells: 2% faster, 12 fewer 6.5m+ worlds); a second
  sum at 30 cells after the 23-cell test (for the 0.7% of worlds it passes, its pairs ~17% of
  the time): the 53 7m+ worlds of seeds 1-2B reach -0.981 at most and the record -1.005 (the
  level at 30 cells hardly follows the island's size: 7.354m reaches -0.982), so -0.98 would cut
  ~40% of the pairs' work with no margin and a safe -0.97 cuts 6% (`mushroom lcurve --areas
  23,30 --show 60`); the two-torus test's cap applied to the first torus alone (a world whose
  first torus has no 23-cell region below -0.47 fails the test whatever its second torus):
  exact, but it drops only 8% more worlds before the second torus (72.3% with the 10-cell
  basins against 64.2%), and labeling the first torus at -0.47 too costs more than it saves.
  With 81 banked 7m+ islands the 10-cell basin cutoff has no margin left (one sits at 10, the
  next at 11): 9 would cost ~5% for a tail of about one in a hundred.
- **Tried and dropped (code):** sorting places by position before the window counts (slower:
  the sort costs more than the cache lines it saves); prefetching cut pairs 3% and window counts
  15% but the totals stayed within noise (kept); run masks for the basin pass (`bits & !(bits <<
  1)` with carries: 20% slower than the two scanning loops); a branch-free run minimum (no
  change); octave 0's sums put in sample order once a lattice row so a row is 4 multiply-adds
  with no shuffles (the noise 15% slower: each row then reads its 4 sums, 16 KB, where the 4 rows
  of a band share them in registers); labeling the tori just above the cap (-0.499, 23 cells,
  which the two-torus test implies: 85% of worlds stop at the first torus against 74%, but the
  basin pass at -0.5 has twice the runs and labels, 10% slower in all); a run that starts a
  component waiting for the next row to touch it before it takes a label (82% of runs start one,
  most never touched: no gain, the run loop's branches cost more than the labels).
- **The first torus without its runs' lowest cells**: only the 0.24% of worlds that reach their
  pairs need the first torus's basin minima, so its main pass skips them (`ccl_row::<false>`) and
  those worlds label it again: the basin pass 8% faster, 2% in all.
- **The first torus's main pass by x classes** (`band0::<true>`, `row_ab::<true>`, `restc_row`,
  `deint4`): a pass that keeps only the basins' areas needs no row values and no store, only the
  below-bound bits, so octave 0's band sums get the other octaves' sum by x class (octave 1's
  rows split into even and odd cells, the tiles taken apart once a torus) and are compared there,
  each class's 16-bit masks put in sample order with `pdep`: no interleave, no row stores, no
  band buffer. The same sums in the same order, so the same bits (a test labels both ways): the
  noise 17% cheaper, 1.10x in all (139,200 random worlds on 174 threads 2.18-2.25 s against
  2.42-2.47; an idle core 0.97 ms a world against 1.08).
- **The first torus's main pass stops at the first component of `region_min` cells**: a world
  it lets through gets its store and -0.6 basins from later passes anyway (the deferred store,
  the relabeling after the two-torus test), so the pass ends once a component's area so far
  (`ccl_row`'s return, a lower bound) reaches the cutoff, reporting the area as unknown
  (u32::MAX: the two-torus test then has no -0.6 floor for that torus, no slower). 1.08x in all:
  139,200 random worlds on 174 threads 1.96-2.07 s against 2.19-2.28; an idle core 0.89-0.90 ms
  a world against 0.96-0.97 (the basin pass 18% cheaper, the noise 3%).
- **The second torus unstored until a world reaches its pairs**: the two-torus test needs the
  second torus's level for the area only to be at most `phi_max` less the first's (and the cap),
  and a region below that cut (one store step up, past the store's rounding: never fewer worlds)
  of the area says so; so the second torus's main pass is the first's (areas alone, by x classes,
  stopping at `region_min` cells), the test is a pass for its areas alone below the cut stopping
  at the area (0.8% of worlds, those whose first torus reaches it), and the 0.24% that reach their
  pairs label it again with its store and minima. 1.11x in all: 139,200 random worlds on 174
  threads 1.86-1.90 s against 2.07-2.11, an idle core 0.82 ms a world against 0.88-0.89; 334
  worlds past the filters against 333, the 890 known worlds with a 6.5m+ island the same.
- **The passes for the basins' areas alone in fixed point** (`Cls::band0w`, `row_abw`, `roww`,
  `ab32`, `deint4w`, `restcw`; both tori's main passes): the same sums in i16 at 8,192 steps a
  unit (a torus is under 1.8, so no sum overflows) with `vpermw` table lookups (32 lanes, as
  fast as `vpermps`'s 16), `vpmulhrsw` products with Q15 coefficients and `vpaddw` sums (2 a
  cycle). A sample's fixed-point value is at most 23 steps from f32's (a table entry 1/2, a sum
  of 4 entries 2, a product c A 2 |c| + 0.9, a row's 4 products 7.5 since the coefficients'
  sizes sum to at most 2, octave 1 the same, octaves 2 and 3's 8 entries 4 each), so the passes
  compare with their bound 24 steps (0.003) up: their below-bound cells hold every one of f32's
  (a test checks it cell by cell on 5 worlds, both tori, two bounds; with no guard the cells
  differ, with 8 steps they already agree), so no world f32 lets through is stopped. The
  two-torus test's pass for the second torus stays f32 (the guard would move its cut beyond the
  calibration's margin). 1.18x in all: 139,200 random worlds on 174 threads 1.55-1.59 s against
  1.84-1.86, an idle core 0.72 ms a world against 0.80; 342 worlds past the filters against 334
  (the 11-cell tests a little looser), the 39 known 7.3m+ worlds the same, 2 more of the 954
  6.5m+ ones found.
- **A coarse pre-test** (`Opts::pre_area`, `pretest`): a big island needs its first torus low
  over a broad area, and the 1,024-block grid from octaves 0 and 1 alone (octaves 2 and 3 are a
  third of the field's weight, detail a 1,024-block cell averages out) says so for a quarter of
  the samples. `mushroom coarse --octaves 2` measured it (f32, the strip passes): the 155 known
  worlds with a 7m+ island (seeds 1 to 5.4B) have a basin of 7 or more of its cells below -0.45
  (the 46 with 7.3m+, 8 or more), and 7 stops 64% of random worlds before any 512-block pass
  (75% with those passes, against their 72%; -0.5 or -0.4 stop fewer, octaves 0-2 fewer too).
  The pre-test makes those samples as the main passes do (fixed point, the 512-block grid's even
  rows and columns: `Cls::band0c`, `row_abw1` for octave 1's even class alone, the halves side by
  side sharing octave 1's rows), its bound GUARD steps up, so its basins are never smaller than
  f32's (a test compares the two on 6 worlds, both tori, two bounds), and stops at the first
  component of 7 cells. 1.23x in all: 139,200 random worlds on 174 threads 1.21-1.28 s against
  1.52-1.57, an idle core 0.584 ms a world against 0.71 (the pre-test 0.135); the 1,121 known
  worlds with a 6.5m+ island (155 with 7m+) come out exactly as before.
- **The second torus's pre-test** (`Opts::pre_area2`), right after the first's and before either
  torus's 512-block pass: the tori are independent noise, so it stops about as many of the worlds
  the first lets through. On its 1,024-block grid (octaves 0 and 1, below -0.45) the 155 known 7m+
  worlds have a basin of 8 or more (the 46 with 7.3m+ too), and 8 stops 75% of random worlds.
  1.29x in all: 139,200 random worlds on 174 threads 0.93-0.98 s against 1.22-1.26, an idle core
  0.437 ms a world against 0.585 (the pre-tests 0.194, the 512-block passes 0.11 from 0.29); the
  known 7m+ worlds the same, 3 of the 1,121 known 6.5m+ ones (all under 7m) now skipped.
- **Each world's noise layers seeded as the passes read them** (`World::seed_lazy`, `need`): all
  24 Perlin layers cost 0.014 ms a world, but the first pre-test reads 2 of them and stops 64% of
  worlds; each layer has its own random, so the pre-tests seed their sum's octaves 0 and 1,
  `torus` its first 4, the stages from the pairs on all. 2.5%, the same islands.
- **The pre-tests drop isolated cells before labeling** (`unisolated`): on the 1,024-block grid
  octave 1 varies from one cell to the next, so the ~10 cells a row below the bound come in 9.3
  runs, mostly single cells with no below-bound 8-neighbor: components of one cell that connect
  nothing. Each half's rows reach the labeling one row late so a row's next row is known, and
  those cells are dropped (a half's first and last rows go in whole): the same basins of 2+
  cells. The pre-tests 0.143 ms a world against 0.200; 139,200 random worlds on 174 threads
  0.88-0.90 s against 0.97-0.98, an idle core 0.375 ms against 0.436; every known world and
  20,000 random ones the same.
- **A coarse two-torus test after the pre-tests** (`Opts::cphi_area`, `cphi_max`;
  `coarse_two_tori`). The worlds both pre-tests let through (9.1%) are 97.5% stopped later, by
  the 512-block passes and the two-torus test, at ~1.8 ms each. The same test on the coarse
  fields (the 1,024-block grid from octaves 0 and 1) separates them at about the islands' own
  size: at 8 cells (8.4M blocks) the level sums of the 65 known 7.3m+ worlds reach -0.955 at
  worst (4406741433, 7.466m), the four 8m+ ones -1.052 to -1.079 (the 8.258m record 8677882667
  -1.062, 2653270166 -1.066), and a bound of -0.95 stops ~69% of the worlds past the pre-tests
  (`mushroom coarse-phi`, f32 strip passes). Unlike area 30 on the 512-block grid (below), the
  biggest islands sit far inside it: their low-frequency fields are deep where the island is.
  The second torus's field is stored (`coarse_store`: the pre-test's fixed-point samples as
  values) and its level found below the pre-test's bound (`level_at_n`, `level_at` for any torus
  size); the first's is then one pre-test pass below the level the sum leaves. Both take each
  value GUARD steps lower, so the test never stops a world whose f32 sum passes (a test against
  the f32 levels). 139,200 random worlds on 174 threads 0.75-0.80 s against 0.87-0.88, an idle
  core 0.342 ms against 0.373; the 7.3m+ worlds the same, 3 of the 220 7m+ ones lost (7.0-7.2m:
  14 against 11) and 43 more of the 6.5-7m ones.
- **The filters' islands, tried at 7.5m+ and set back to 7.3m+** (Dec 3 9:45-9:50). With the
  record at 8.37m the bounds were first set by the 35 known 7.5m+ islands (the first torus's
  pre-test 6 cells below -0.5, the coarse two-torus test -0.968): 1.42 times faster (an idle
  core 0.240 ms a world against 0.342). But of the first three 7.5m+ worlds found after (seeds
  10.0-10.2B), one fails both: 10081419073 (7.563m) has 5 cells below -0.5 and a coarse sum of
  -0.957. A bound at a small sample's edge loses about one new world in n + 1, and 35 is small.
  The bounds are set by the 80 known 7.3m+ worlds again, with the first torus's pre-test raised
  to their minimum: 8 cells below -0.45 (every 7.3m+ and 7.5m+ world has 8 or more there; 75%
  stopped against 64% for 7, the 7m+ minimum). 139,200 random worlds on 174 threads 0.72-0.78 s
  against 0.73-0.82, an idle core 0.327 ms against 0.342; every 7.3m+ world the same, one more of
  the 251 7m+ ones lost. The ~25M worlds a box the 7.5m+ bounds scanned (09:47-09:53) were
  scanned again.
- **`level_at` drops isolated cells first** (`unisolated_n`): on the coarse fields most runs
  below the cut are single cells with no below-cut 8-neighbor, which reach no region of 2+
  cells. The coarse two-torus test 0.025 ms a world against 0.030 (the fine one 0.016 against
  0.017; 17,854 runs a fine torus against 25,744): 3% in all, the same levels (`mushroom levels`:
  0 of 502 tori differ from the full merge tree).
- **The pre-tests label areas alone** (`ccl_area_row`: a label's area, no row values or minima
  read): the pre-tests 0.149-0.153 ms a world against 0.154-0.157, ~2% in all, the same areas.
- **The window counts hoist their cells** (`window`): each column's cell in either store once a
  window and each row's once a row, not every cell's (the second store's through a multiply-add,
  a floor and a saturating cast); the sum of two stored values is exact in f32 (Q a power of
  two), so the bound and the minimum compare integer sums. Window counts 0.021 ms a world against
  0.034; the pairs' offsets and errors cast to integers unchecked (they are in range by
  construction): pairs 0.045 against 0.048. ~4% in all; every known world and 20,000 random ones
  the same.
- **The pairs realize eight second basins at a time** (`RealTab::realize8`, AVX-512): each
  basin's two bin slots (a bin holds at most two candidates in 98.2% of lanes; the others go to
  `realize` itself) are tested in vectors exactly as `realize` tests them (a test, lane by lane),
  the lanes taken in order so the probes come in the same order. The two `realize` calls were
  58% of the pairs' time: pairs 0.032 ms a world against 0.045, ~3.5% in all; every known world
  and 20,000 random ones the same.
- **The rough floods read the field eight layers at a time** (`Coarse8`, AVX-512): the floods'
  field is 4 octaves of both sums read by `Perlin::get` one at a time (77% of the floods' time);
  `Coarse8` makes the 8 layers' `get` in one vector a step, each layer's float operations in
  `get`'s order (the gradients are 0 or 1 in size, so only the adds round), then sums them as
  `coarse_at` does: the same value to the bit (a test, 80,000 places over 4 worlds). Rough floods
  0.007 ms a world against 0.013, ~1.5% in all; every known world the same.
- **A second coarse two-torus test, measured and not built:** at 12 cells the 7.3m+ worlds'
  worst sum is -0.822, and a bound there stops 29% of the worlds area 8's bound lets through
  (area 16: 27%, 10: 20%, 4: 12%, 6: 3%; `mushroom coarse-phi --joint 1`). But no bound the
  pre-tests give caps either torus's 12-cell level, so its exact cut labels most of the field,
  and the 8.258m record sits at -0.863: ~5% for one more calibrated bound.
- **Where the pre-tests' time goes** (Dec 3 10:20): with the labeling compiled out, the first
  pre-test's noise (octaves 0 and 1, the bits, the isolated-cell drop) is 0.093 ms a full pass
  against 0.114 with it: the noise is ~80% of the pre-tests, about 1.2 cycles a sample of the
  1,024-block grid (32 samples to a vector op), near what its operation count allows. Keeping
  every 7.3m+ world, the first pre-test (on every world) is the floor of the scan's cost: 0.114 of
  0.303 ms. A deeper `keep` cut (50 rough floods: 6 of the 80 7.3m+ worlds lose their island)
  and dropping `region_min` now that the coarse tests run first (0.362 ms against 0.312) do not
  pay either.
- **The 512-block stages, counted** (Dec 3 10:30, 139,200 random worlds): 4,750 reach them
  (3.4%); the first torus's basin areas stop 729, the second's 668, the two-torus test 3,113 (93%
  of what is left), 240 pass. They cost ~1.8 ms a world that reaches them, more than half in the
  two-torus stage (the first torus stored, `level_at`, the second's f32 pass): each part ~1-2% of
  the scan. A pre-test on the 2,048-block grid before everything (the second torus 3 cells below
  -0.5 stops 44% at a quarter of the cost) sits exactly at the cutoff for 4 of the 7 8m+ islands:
  dropped.
- **The coarse two-torus test at 7 cells, not 8** (Dec 3 10:46). The two new 8m+ islands
  include 14494097947 (8.040m), whose coarse sum at 8 cells is -0.951: 0.001 inside the -0.95
  bound, where the other six 8m+ islands sit at -1.037 or below. At 7 cells it is -1.041 and the
  7.3m+ worlds' worst is -0.984 (4271620683, 7.354m): a bound of -0.979 keeps every known 8m+
  island 0.062 inside it (`mushroom coarse --list`, `coarse-phi`). It stops ~50% of the worlds
  past the pre-tests against ~57%: an idle core 0.308 ms a world against 0.297 (no coarse test:
  0.317); every 7.3m+ world the same, 3 more 7.0-7.3m ones kept. The pre-tests' cutoffs hold for
  the biggest islands: every 8m+ one has 10 or more cells below -0.45 in either torus against
  their 8.
- **`region_min` 10, not 11** (Dec 3 10:52): 11 was set by the 16 7.5m+ worlds known on Dec 2;
  the 91 known 7.3m+ ones include 3271019370 (7.497m) with a 10-cell first-torus basin, which 11
  lost, and 14494097947 (8.040m) has 12 in its second torus, one from the cutoff. At 10 every
  known 7.3m+ world keeps its island (all 91 the same), the 8m+ ones with 2 cells or more to
  spare; an idle core 0.320 ms a world against 0.307. The fine two-torus bound keeps the 8m+
  islands 0.025 or more inside (-1.090 to -1.144 against -1.065); -1.055 would cost 13%.
- **150 rough floods a world, not 100** (`keep`, Dec 3 11:00): 2761570128's 7.523m island has
  its place at a window-count rank of 91 to 95 (a `keep` of 90 loses it, 95 keeps it), 8282389272's
  7.304m one at 86 to 90: 100 had 5 ranks to spare. 150 costs ~1% (rough floods 0.011 ms a world
  against 0.008); every known world the same. The rough estimates themselves are safe: with
  8-connected floods every 6.5m+ island's is 0.986 to 1.052 of its area, so `est_min` 6M measures
  every island a record could be.
- **A second coarse area, tried and dropped** (Dec 3 11:12): at 12 cells, -0.817 (the 114 known
  7.3m+ worlds' worst -0.822; the 8m+ ones' -0.861) stops 31.8% of the worlds area 7's bound lets
  by (`coarse-phi --joint 1`), and with the test free the scan would save ~0.024 ms a world. But
  the pre-tests bound no 12-cell level, so `level_at` must sort the second torus's cells up to a
  cut of its own: up to 0.5 it costs 0.139 ms a world, up to -0.35 (every stop kept) 0.018 more
  than area 7 alone, as much as it saves (0.333 ms a world against 0.329).
- **`level_at` on 2 x 2 blocks first, tried and dropped** (Dec 3 11:19): labeling is 93% of its
  time on the 512-block tori (0.581 of 0.627 ms a torus at the -0.5 cut, 17,762 runs for 97
  cells in regions of 23). A region of A cells covers at least A/4 blocks, so labeling blocks and
  joining only the cells of block regions that large is exact (`mushroom levels`: 0 of 2,000
  tori differ), but a block set by any of its cells merges the small regions nearby: 11,603 runs
  for 7,100 cells gathered, 2.08 ms a world against 1.25.
- **A second two-torus test at 36 cells** (`phi_area2`, Dec 3 11:25): after the first test
  passes, both tori are stored, so the levels at which their largest regions reach 36 cells cost
  two `level_at` calls. Of 100,000 random worlds, 329 pass the first test; their sum at 36 cells
  then stops 38.0% at the 114 known 7.3m+ worlds' worst (-0.900; 25.2% at -0.890), against
  51.7% at 30 cells, where the 8.072m island 2653270166 sits 0.005 from the 7.3m+ worst (at 36
  the 8m+ ones are -0.948 or below; each torus's level at most -0.387 / -0.431 for 7.3m+, -0.453 /
  -0.443 for 8m+). -0.895 and a cap of -0.38 pass 218 of 139,200 random worlds against 287, and
  an idle core takes 0.307 ms a world against 0.318: every known 7.3m+ and 8m+ world the same; 1
  more of the 399 7m+ ones lost (18296776275, 7.087m) and 39 more of the 2,858 6.5m+ ones.
  `mushroom lcurve` now reports each torus's maximum (L1, L2).
- **A third two-torus test, measured and not built** (Dec 3 11:32): of the 416 of 200,000 random
  worlds past the tests at 23 and 36 cells, 11 cells at the 7.3m+ worst (-1.251; the 8m+ ones
  -1.281 or below) would stop 18.8% (`lcurve --joint 23 --also 36:-0.895`), but in the scan, past
  `region_min`, -1.246 stops 10.5% (437 of 278,400 random worlds past the filters against 488):
  0.300 ms a world against 0.306, within the noise. 9 cells stops 7% for nothing; 30 cells stops
  35.6% but leaves the 8.072m 2653270166 0.005 from the bound, 16 cells 0.011.
- **Pairing only the larger basins, tried and dropped** (Dec 3 11:40): of the worlds past every
  test, the pairs, window counts and floods take ~33 ms each. Pairing only basins of 2 or more
  cells below -0.6 halves the pairs (0.015 ms a world against 0.026), but 6 of the 120 known
  7.3m+ worlds lose their island (3 cells: 13, 4: 19): the pair that lands a probe on the island
  often anchors on a basin of one cell.
- **A pair needs one basin of 5 cells** (`basin_min`, Dec 3 11:46): a small basin still pairs
  with the larger ones, so the island's pair keeps its one-cell anchor. Of the 122 known 7.3m+
  worlds, 18290789837 (7.689m) needs pairs with a 5-cell basin, 940152864 (7.822m) 6,
  14494097947 (8.040m) and 3257057270 (7.511m) 7: at 5 every 7.3m+ and 8m+ world keeps its
  island (the 8m+ ones 2 cells from losing it, as in the pre-tests), 2 more of the 406 7m+ ones are
  lost and 9 more of the 2,920 6.5m+ ones. The pairs drop to a third (0.009 ms a world against
  0.025 at 6 cells); an idle core takes 0.284 ms a world against 0.303, 278,400 worlds on 174
  threads 1.21 s against 1.29-1.35.
- **The bounds set by the 8m+ islands** (`cphi_max` -1.00, `phi_max2` -0.93; Dec 3 20:40). With
  the record past 9m, the islands a record could be are the big ones: 37 of 8m+ are known (all
  server-checked), and 176 of 7.5m+. Measured on them (`mushroom coarse`, `coarse-phi` and
  `lcurve` with `--min-island 7500000` and `8000000`), the pre-tests have no room (37896649616,
  8.714m, has 9 cells below -0.45 on the first torus and 41279959498, 8.642m, 9 on the second,
  against a cutoff of 8), nor has the first two-torus test (the 7.5m+ and 8m+ worst at 23 cells
  are -1.067 and -1.069, against -1.065), nor `region_min` (the 8m+ islands' 13 and 11 cells
  below -0.6, against 10). Two bounds have: at 7 cells the coarse two-torus sums of the 8m+
  islands reach -1.011 (37788458951, 8.237m; the 8.4m+ ones -1.041, the record -1.106) while
  the 7.5m+ ones reach -0.974 (54057908866, 7.915m, which passed -0.979 only through the
  fixed-point guard), and at 36 cells the 8m+ islands reach -0.948 (the 7.5m+ ones -0.915).
  -1.00 and -0.93 keep all 37 8m+ islands, with 0.011 and 0.018 to spare, and lose 9 of the 176
  7.5m+ ones, all under 7.93m. 1,392,000 random worlds on 174 threads take 4.93 s with the
  first against 5.64 s, 4.59 s with both (1.23x); an idle core 0.243 ms a world against 0.288.
- **The pre-tests sit at their 8m+ islands' edge** (measured Dec 3 20:45, left as they are): on
  the pre-tests' own field (`mushroom coarse --octaves 2`), 37896649616 (8.714m) has 8 cells below
  -0.45 on the first torus and 41279959498 (8.642m) 8 on the second, the cutoffs (the next 8m+
  ones 10 and 9). A cutoff of 7 on both costs 11% (1,392,000 random worlds 5.08 s against 4.57;
  one torus alone 4.81 and 4.82 s; the second torus at -0.40 with 11 cells, where the 8m+
  minimum is 12, 4.89 s), most of it the coarse two-torus test running on twice the worlds. With
  one 8m+ island in 37 at each torus's cutoff, the share of record-size islands a cell of margin
  would keep (~3-5%) is smaller than the share of worlds it costs, so the cutoffs stay at 8.
- **The islands the scan misses, measured by moving them** (`mushroom shifted`, Dec 4 00:40).
  Every bound above was set by islands the scan had found, which passed it by construction: the
  42 known 8m+ islands start exactly at the pre-tests' cutoff (8 cells in either torus), piled
  against the cut. Moving each of their worlds by 16 random offsets of up to 1,024 blocks
  (`World::shift`: the island as if it lay elsewhere against the 512- and 1,024-block grids), the
  scan found them in only 71.1% of the moves (the record in 14 of 16). With every filter off it
  finds 76.3%: the pairs lose the most. A pair is realized only where its two basins' lowest cells
  lie within `tol` (2,000 blocks) on each axis, and a big island's two basins can lie farther
  apart: `tol` 3,000 finds 78.9%, 4,000 82.4%, but for every pair, so it costs about what it
  finds (4,000: 15% slower). Only big basins make a big island, and they are few: pairs of two
  basins of 8 or more cells realized with 5,000 blocks and kept below -1.2 (`big_area`,
  `big_tol`, `big_center`) find 84.4% of the moves (6 cells 85.6%, 10 cells 83.2%) for ~2% more
  time, and at their own place every known 7.5m+ island the same (214 of 223): ~16% more of the
  islands a record could be an hour. With them the filters cost 6 points (all off: 90.3%), most in
  the two-torus tests, but loosening those (-1.04 / -0.90: 88.4%) costs 18%: kept. The odds
  model (`tail --stats`) gives the pre-test the same picture without the selection: of its 9.3m+
  islands 80% have 8 cells in both tori around them, against 74% of the known 8m+ islands one
  half-cell off their grid, the rest kept when another basin of the torus passes it.
- **The bounds after the big pairs, measured by moving the islands** (Dec 4 01:05-01:09; the 9
  8.4m+ islands, 32 moves each, a rough flood of 95% or more counting as found since the offset
  noise does not move): bin46's settings find 77.1%, bin47 85.8%, every filter off 94.8%. The
  pre-tests and `region_min` lose none (off: the same 86.8% with `big_pair` -1.6), the coarse
  test 1.7 points, the first two-torus test 2.1, the second 4.2. Loosening the second back to
  -0.895 finds 91.0% (8m+: 88.7% against 86.6%) but costs ~6% (4.86 s against 4.59 at 20:40):
  as much as it finds, so -0.93 stays. A big pair's own depth bound (`big_pair`) at -1.6 finds
  86.6% of the 8m+ moves (with 6-cell big basins 88.1%) for ~2% (4%) more time: a wash, so it
  stays at -1.7, `pair_below`'s. Tighter pre-tests: 9 cells below -0.45 lose recall (8m+ 81.5%,
  10 cells 71.7%); -0.40 with 12 cells keeps it (84.4%) but is 9% slower (5.26-5.43 s against
  4.87-5.02: a pass runs on to 12 cells before it stops, and labels more cells).
- **A pre-test on the 2,048-block grid first, measured and not built** (Dec 4 01:15). The
  pre-tests are two thirds of the time (bin47, an idle core: 0.147 of 0.222 ms a world; the
  coarse two-torus test 0.023, the 512-block passes 0.021, the two-torus test 0.016). A basin of 3
  cells below -0.45 on the 2,048-block grid from octaves 0 and 1 in both tori loses none of the
  moved islands (`shifted --p0-area 3`: 84.8% of the 8m+ moves, 86.1% of the 8.4m+ ones; 4 cells,
  which stops ~47% of random worlds, 82.1% and 82.6%). But `torus::<11>` is the strip path, and on
  the lattice-class path every band's corners are hashed for all its samples (`band0c`), so a
  quarter of the samples would cost ~40% of the pre-test: under 5% saved. Measuring rough floods
  of 5M (`est_min`) finds 86.0% of the 8m+ moves, but an exact flood takes ~0.3 s per 5m island:
  more than it finds.
- **The second two-torus test's margin, big pairs alone** (bin48, Dec 4 01:33-01:40). What the
  second two-torus test costs when loosened is the normal pairs of the worlds it lets through
  (window counts and rough floods, ~29 ms each), not the big pairs, which are few. So a world
  whose sum at 36 cells is above -0.93 but at most -0.895 (`big_phi_max2`) now goes on with its
  big pairs alone and at most 10 rough floods (`big_keep`): 89.9% of the 8.4m+ moves against
  85.8% (8m+: 85.7% against 83.9%; 32 moves each), one more of the 223 known 7.5m+ islands at its
  own place (215), and no measurable cost (1,392,000 random worlds, four interleaved runs:
  4.90-5.14 s against 4.87-5.13; on an idle core the rough floods 0.003 ms a world as before,
  0.006 with 150 of them).
- **The places ranked again in a wider window** (bin49, Dec 4 02:37-02:42). Of bin48's misses of
  the 8.4m+ moves, 22 had places and pairs but measured nothing or the world's second island
  (40978038860 measured its 0.806 one in 7 moves; 44629435590 nothing of 138,000 places in 5).
  The window counts that rank the places for the 150 rough floods use ±1,024 blocks (16 cells on
  the 512-block grid), full for every island of ~4m, so a world's big island tied with its middling
  ones. The best 600 places are now ranked again by their counts in ±3,328 blocks (`rerank`,
  `rerank_w`): 91.4% of the 8.45m+ islands' moves against 89.8% (as many as 600 rough floods,
  which cost ~4%), the 10 8.4m+ islands 90.0% against 87.8%, the 8m+ ones 87.0% against 86.2%,
  every known 7.5m+ island at its own place the same (257 of 265), for ~0.4% more time (window
  counts 0.005 ms a world against 0.004 on an idle core; 4,000 places ~1%, no better).
- **The first two-torus test after bin49, measured and left** (Dec 4 02:47-02:51). With every
  other filter on, it alone off finds 93.1% of the 8.4m+ moves against 90.0% (the coarse test
  off 91.6%, the second two-torus test off the same 90.0%: its margin already passes them, the
  pre-tests and `region_min` off the same). Most of that is its per-torus cap (`phi_cap`): -0.47
  finds 92.5% (-0.45 the same; 8m+: 88.3% against 87.0%), its sum's margin with big pairs alone
  (`big_phi_max` -1.05, as `big_phi_max2`) only 90.3%. But a looser cap searches each torus's
  level further in every world the test sees (~7%), not only in the few it lets through (4 of
  40,000 more): an idle core 0.249-0.256 ms a world against 0.236-0.237 (~6%), and the margin
  ~4%. Both cost more than they find: kept at -0.50 and none.
- **The pre-score's ties broken by depth** (bin50, Dec 4 02:53-02:57). In a world of over 4,000
  places (`prescore`) the places are first cut to the best 4,000 by their 1,024-block window
  counts, as full for a big island as the 512-block ones, and the cut broke ties at random: a big
  island's place could go before the wider ranking saw it (bin49 missed 44629435590, 8.459m, in
  4 of 32 moves with 117,000-141,000 places). Ties now go to the lower probe (as in the 512-block
  ranking): 90.9% of the 8.4m+ moves against 90.0% at no cost (window counts 0.005 ms a world on
  an idle core either way), every known 7.5m+ island at its own place the same (257 of 265). A
  larger pre-score finds more but costs about as much (10,000: 91.2%; 20,000 or none: 91.6%, for
  0.007 and 0.008-0.009 ms of window counts).
- **The recall in the islands found since** (Dec 4 03:55). Of the 10 new 8m+ islands of seeds
  87.7B to 101.2B (scanned by bin47 to bin50), each world scanned alone again by the older scans:
  bin46 misses 2 that bin47 on find, 90458211406 (8,229,120 blocks) and 99447975035 (8,336,624),
  as the moved islands said (bin46 71-77% of them, bin47 on 85-91%); 98954644271 (9,072,080)
  every one finds.
- **The pairs are bound by memory now** (Dec 3 10:35): after `realize8` the probes' generation is
  0.021 of the pairs' 0.032 ms a world, most of it the 4 cache lines each probe asks for (~385K
  probes, ~1.5M lines a world that reaches them). Tried and dropped: the probes' cells in vectors
  (0.031 against 0.032), skipping a probe whose place is kept already (few are; the lookups cost
  more: 0.034), and lower bounds from the stores' 8 x 8-cell block minima to skip the cells a sum
  cannot need (too loose at 4,096 blocks a block: 0.039).
- **Tried and dropped (Dec 3 9:55-10:00):** a deeper `pair_below` (-1.8 loses 29 of the 80
  7.3m+ worlds) or `center_below` (-1.45 loses 13); octave 0 alone as a pre-test before the
  pre-tests (at its 7.3m+ worlds' minimum, 8 cells below -0.40, it stops 68% but costs 0.076 ms a
  pass against 0.105, and the pre-test still runs on most of what it lets through).
- **Tried and dropped (Dec 3 9:00-9:30):** the isolated-cell drop in the 512-block passes (their
  labeling 18% cheaper, but filtering rows of 16 words costs as much) and in `level_at` (25,744
  runs a torus down to 17,915, the labeling 7% cheaper: the runs left are the ones doing the
  unions); pre-tests on octave 0 alone (as selective at -0.30 / 19 cells, but at that level the
  labeling costs 0.230 ms a world against 0.141; at -0.40 / 7 cells 2.7%), at -0.475 or -0.5 (the
  same within the runs' spread); the second torus's pre-test first (it stops more worlds but costs
  more a pass: 0.39 ms a world against 0.38); skipping the 512-block tests after the pre-tests
  (`region_min` 0: 1.22 s against 0.89); the coarse test's levels joined in value order from the
  deepest cell with no labeling first (the first 8-cell region forms late: 0.066 ms a world
  against 0.044).
- **Where the time goes** (`mushroom world` prints it, from the time stamp counter; ms a world,
  Dec 3, 4,000 random worlds on an idle core / 139,200 on 174 threads, with `region_min` 11): the
  noise 0.62 / 1.75 (octave 0's band sums 0.22 / 0.63, octave 1 and the other octaves' sum 0.17
  / 0.43, a row's interleave, compares and store 0.145 / 0.47, octave tiles 0.08 / 0.23), runs
  0.25 / 0.58, the two-torus test 0.07 / 0.17, pairs 0.04 / 0.16, window counts 0.03 / 0.09,
  basins 0.03 / 0.09, rough floods 0.01 / 0.04: 1.06 / 2.94 in all (Dec 3 morning, `region_min`
  10: 2.1 / 5.6). With every core busy each part slows by about the same factor (1 thread to 88:
  x1.2, the all-core clock; 88 to 176: x1.8, two threads to a core), the parts reading the tori
  from memory (pairs, window counts) a little more. The scan boxes are shared hosts (load 170-350
  on 176 threads).
- **The noise by lattice-cell classes** (`Cls`). On the 512-block grid octave i has 2^(i-2)
  lattice units a sample, so every sample of octave 0 sits at one of 4 x 4 spots of its cell
  (octave 1: 2 x 2, octaves 2 and 3: 1), the same in every cell. A sample is then the sum of 8
  corners' terms, each a 16-entry table (weights and offsets folded in) read by the corner's
  gradient hash: one `vpermps` reads it for 16 samples, and `vpermi2b` hashes 64 cells' corners
  at once. Octaves 2 and 3 repeat every 256 and 128 rows: their period tiles (320 KB) are
  computed once a torus. Octave 0's 4 rows of a lattice row share their hashes and table reads:
  per x class and 16 cells the sums A0, B0, A1, B1 of the corners' constant and fz terms, then a
  row is c0 A0 + c1 B0 + c2 A1 + c3 B1. Octave 1 repeats every 512 rows, so the torus is scanned
  as its two halves side by side (each its own basin pass, joined at the end) and each octave 1
  row serves both. The values match the strip pass to 1e-5 (a test): the noise 1.05 ms a world
  against 6.1, 0.0053 s a world on an idle core against 0.0104, 1.5 times the worlds an hour
  with every core busy. A lattice row right after the previous one takes that row's dz = 1
  corner hashes as its own dz = 0 (`Cls::hz` flips which half of the hash buffer is which), so
  octave 1's rows and octave 2's tile hash half the corners: tiles 0.355 ms a world against 0.425
  with every core busy, 1.5-2% in all (octave 0's halves, given a hash buffer each, gained
  nothing measurable: its hashes already serve 4 x classes and 4 rows). Octave 0's sums go
  further: its dz = 1 corners' tables are the dz = 0 ones' (the constant terms less the fz
  terms), so a lattice row's A1 and B1 are the next row's A0 - B0 and B0. Each band makes only
  the next row's A0', B0' (4 corners' hashes and 8 `vpermps` per 16 cells and class instead of
  8 and 16), keeps them for the half's next band and weights them sz and sz fz - sz: octave 0
  21% cheaper, 140,800 random worlds on 176 threads 3.67-3.68 s against 3.93-3.96 (1.07x); the
  largest island is the same in all 20,000 random worlds compared and in the 486 banked ones
  (pair counts move by one where f32 rounding moves a basin). Octave 1 (2 classes, a lattice
  row every 2 grid rows) is made the same way (`row_ab`: each lattice row's A0, B0 once, two
  slots as z steps, then a grid row is 4 multiply-adds a sample): 140,800 random worlds 3.51-3.54
  s against 3.66-3.71 (1.04x), the same largest islands. On this Zen 4 the noise
  runs at ~80% of the vector units (`vpermps` and `vfmadd` zmm one a cycle each, competing; the
  cores at 2.38 GHz), so it is near what its operation count allows. `vpermw` and `vpermb` run
  one a cycle too and `vpaddw` two: a 16-bit noise reads 32 samples a lookup. Its rounding is
  too large for the two-torus test, so only the passes for the basins' areas alone are fixed
  point, guarded so they never stop a world f32 would let through (below, Dec 3 7:55).
- **A second two-torus test, dropped because the record fails it first**: at a larger area the
  level sums separate too (`lcurve --joint 23`: of the random worlds area 23's test lets through,
  area 30's at the 7.3m+ worlds' worst stops 57%, area 34's 55%, and the pairs and floods those
  worlds cost are 19% of the scan). But the worst of the 55 known 7.3m+ worlds at area 30 is the
  record itself (seed 2653270166, 8.07m: -0.980; at 34 it is -0.954, the 4th worst), so a bound
  there sits on the very kind of world the search is for: big islands also come from shallow
  tori that line up. The record passes area 23's test (-1.090 against -1.065).
- **Tried and dropped:** pairing only basins of 2+ cells (one 6.5m+ world of 22 then finds a
  smaller island; 6+ cells keep 16 of 22), or only basins in a 10+ cell region below -0.45 (15%
  faster, one 6.5m+ world of 43 lost: a big island's basin can be a lone dip of one torus where
  the other is deep); screening the first torus on a 1,024- or 2,048-block grid first (kept
  every positive only where it stopped 12-15% of worlds, against 64% for the 512-block basin
  areas); measuring only the largest estimate (4 of 300 6m+ islands lost for 2%).
- **Measuring only 5M+ estimates** (`Opts::est_min`, 4M before): with every core busy the
  islands estimated at 4-5M took a quarter of the time (35,200 random worlds: 3.60 s against
  2.69). Rough estimates run 0.67 to 1.04 of the exact area; the one 6.643m island in 300 whose
  128-block flood split at a neck (4.456m) is the 6.5m+ world it loses (42 of 43; 13 of 13 at
  6.8m+, all four 7m+).
- **8-connected rough floods, then 6M+ estimates** (`Opts::flood8`, `est_min` 6M): a diagonal
  step bridges a neck narrower than a 128-block cell, so that 6.643m island reads 6.668m, and
  every 6.5m+ island's estimate is 0.986 to 1.052 of its area: all 44 worlds of the finished
  ranges with one are found (and all seven 7m+), at the same speed as 4-connected floods with
  5M+ (70,400 random worlds on 176 threads: 3.25 s against 3.23; 6M+ measures every island
  past 6.1m).
- **Pair places below -1.35** (`center_below`, -1.4 before): seed 404107302's 6.579m island
  sits off its basins' line, so the probes at each basin and their midpoint read above -1.4;
  -1.35 keeps it for 1% more time (-1.3: 5%, and its extra places crowd out a 6m+ island).
- **What it keeps.** Of 15 worlds with a 6m+ island, the 512-block scan keeps 14 (seed 3090744's
  6.24m is the one missed), as does the 128-block scan with pairs below -1.9 at 2.3 times the
  cost (below -1.8: all 15 at 3.5 times). Looser pairs on the 512-block grid do not help: the
  100 best places crowd out the island. On 24 worlds with a 5m+ island the 128-block scan at -1.8
  keeps 23 (a 256-block basin grid loses 7 of 20; probes below -1.45 lose 5; 8-bit decimations
  lose 1 for 5% speed).
- **Nothing bigger hides in the worlds it finds** (Dec 3, `mushroom world --against <scan
  files>`): on the 360 banked worlds with a 6.5m+ island, a search 7 times as thorough per world
  (no world filters, pairs below -1.6, places below -1.25, every place's 512-block window count,
  300 places flooded and 10 measured, every estimate) finds the same largest island in all 360:
  none larger. The defaults skip 15 of those worlds, all under 7m (the largest 6.905m), as the
  7m+ calibration of the filters intends.

`mushroom scan --base B --worlds W --threads 172 --out F --min-area 2000000` (worlds B, B + 1,
...; F.progress: seed, largest island, islands measured, seconds; F: every island of at least
--min-area: seed area cells chunks x0 x1 z0 z1 lowest x z), `mushroom world --seed S1,S2`
(single worlds), `mushroom island --seed S --x X --z Z` (the exact island at a block), then
`seedfind mushroom-check --seed S --x X --z Z` (the official server's `execute if biome` at
sample cells, force-loaded; `MCTAS_VANILLA_DIR` on disk: a /dev/shm of 63 MB fills).

The search stopped on Dec 4 at 08:50 (vjeux's word) with seeds 1 to 135,200,000,000 done; a new
range would start at 135,200,000,001.

The community's records go much further (the "Mushroom WR Progression" sheet vjeux pointed to on
Dec 4): its normal-world ("Small Biomes") record is -9149722601043664674, 12.61m (Jul 7, 2026),
measured here at 12,616,096 blocks (788,506 biome cells, at /tp -21904481 ~ 19756459) and agreeing
with the official server in 300 of 300 sampled cells, as do -1676979387644548133 (12,527,984) and
6420159496031114993 (12,045,168). Of the sheet's 47 normal-world rows (`mushroom island --list
sheet.csv --cols 3,4,5`), 40 match its sizes to their rounding. Since Sep 2025 they come from
COMMISSION ([below](#commission)), a GPU search whose first filter skips all but 1 in 6,287 seeds
from the noise's offsets alone and which checks 20 billion seeds a second on one A100, run by many
people (the sheet's seeds show runs from round starting seeds). The octave model puts a 12.6m
island at about 1 in 4 x 10^17 worlds, past what it was checked against (8-9m).

The largest islands after ~135B worlds (seeds 1 to 135,200,000,000; Dec 2-4; the top 1,000 islands,
one per seed, in `designs/seedfind/mushroom-top1000.tsv`:
`mushroom top --files <scan files or directories> --ranked 1`). Every one of these agrees with
the official server in 300 of 300 sampled cells (`seedfind mushroom-check`; the record in 1,000
of 1,000):

| seed | island (blocks) | biome cells | centre (lowest cell) |
|---|---|---|---|
| 49281598598 | **9,290,960** | 580,685 | /tp 21952014 ~ -2343058 |
| 98954644271 | 9,072,080 | 567,005 | /tp 21613506 ~ -29608978 |
| 106369940877 | 8,872,928 | 554,558 | /tp -18410518 ~ -19639518 |
| 19751426931 | 8,735,344 | 545,959 | /tp -24386614 ~ -24882210 |
| 37896649616 | 8,713,664 | 544,604 | /tp -249046 ~ 17189266 |
| 113854498115 | 8,687,472 | 542,967 | /tp 13093574 ~ -19340706 |
| 41279959498 | 8,641,872 | 540,117 | /tp 26360938 ~ 12943322 |
| 55877772055 | 8,486,128 | 530,383 | /tp 14053962 ~ 12772454 |
| 106897355396 | 8,483,712 | 530,232 | /tp -11286234 ~ 4435242 |
| 44629435590 | 8,458,688 | 528,668 | /tp 6189330 ~ -19962306 |
| 40978038860 | 8,453,184 | 528,324 | /tp 4303042 ~ -8594958 |
| 67802484237 | 8,450,336 | 528,146 | /tp -13506134 ~ 15724530 |
| 90127392154 | 8,424,944 | 526,559 | /tp 15851202 ~ 3043094 |
| 58846995582 | 8,417,712 | 526,107 | /tp -5142322 ~ -14023566 |
| 44848362307 | 8,383,248 | 523,953 | /tp 6045386 ~ 10060170 |

Two islands of 9m+, 70 of 8m+, 441 of 7.5m+, 3,069 of 7m+ and 22,250 of 6.5m+. 490 islands have been
checked on the server, among them every 7m+ island of seeds 1 to 2B (`seedfind mushroom-check
--list designs/seedfind/mushroom-top1000.tsv --min 7000000`) and every 8m+ one: every one agrees
in every sampled cell. The record, 6.4% above the one before (19751426931), fills 46% of its
5,731 x 3,535-block box like the other big islands (no thin neck joining two), and sits well
inside every filter: 18 and 12 cells below -0.45 in the pre-tests (8), a coarse sum of -1.106 at
7 cells (-1.00), 26 and 19 cells below -0.6 (`region_min` 10), -1.182 and -1.087 at 23 and 36
cells (-1.065, -0.93), found with pairs of basins of 20 cells (`basin_min` 5).

### COMMISSION

Minecraft@Home's search behind the community's records since Sep 2025:
[COMMISSION](https://github.com/MinecraftAtHome/COMMISSION) (CUDA; d5a0179f read Dec 4, 2026).
`mushroom::commission` is its pipeline on CPU threads, the same stages, thresholds, float
arithmetic and learned kernels (`mushroom commission --base B --worlds N`). Per seed:

1. **A filter on the noise's offsets, before any table is built.** Octaves -9, -8 and -7's
   fractional y offsets, both sums, from the random's draws alone; kept when 0.35, 0.11 and 0.04
   times their distances to 0.5 add up to less than 0.038: 1 in 6,287 seeds. The continentalness
   is read at y = 0, so an octave's y offset decides where that slice cuts its lattice: half way
   between two layers of corners, both layers' gradients reach it. The filter keeps 10.9% of this
   scan's 7.5m+ islands (48 of 441), 11.4% of its 8m+ ones (8 of 70) and its 9.29m record, against
   0.016% of random seeds: 680 times their share (`mushroom filter-seeds`). Every normal-world
   record on the community's sheet from #43 (Sep 17, 2025) on passes it (scores 0.0096 to
   0.0375); #42, the first found with COMMISSION 1.1, which added the filter, scores 0.045, and
   every earlier one 0.042 to 0.29. This scan never looked at the offsets: x's and z's only move
   the pattern, and y's was taken for the same; it is not.
2. **Every 6 x 6 window of octave -9's lattice**, scored by a learned kernel from its corners'
   gradients: the gradient at lattice (X, Y, Z) is p[c_Y(X) + Z] & 15, so per seed a six-corner
   column sum for each of the 256 offsets, then 4 lookups a window and 12 for those that pass
   (1 in 3,709 windows kept). The second sum the same way at each of the 115 x 115 places where
   the first's lattice repeats inside the border: this scan's two-torus pairs, by exhaustion.
3. Counts of samples below -0.55 (octaves -9 and -8 of each sum, 16 x 16) and then below -1.05
   (6 to all 9 octaves, up to 128 x 128 samples 80 blocks apart); its CPU threads measure what
   passes (`mushroom commission` floods it exactly).

On seeds 135,200,000,001 on, the CPU port's stage ratios agree with the A100's within 1% over the
first five stages (1 in 6,287, 3,709, 257, 1,482 and 33), and it finds the A100's 9,370,288-block
island of 2842694665392 again. Speed on the same algorithm:

| | seeds a second |
|---|---|
| `mushroom commission --gpu` on an A100 (80 GB): this repository's own CUDA kernels (below), 2^38 seeds from 135,200,000,001 | 38.6 billion |
| the same at 6f8828ac (before `count01c`'s gradient offsets), in turn with the row above | 38.3 billion |
| the same at 407d2582 (before the step's xors by one LOP3, the runs in j order and the queue stores' registers), in turn with 2f98cad2 at 38.1 | 36.6 billion |
| the same at 41f14fa9 (before the y offset folded into the step), in turn with 407d2582 at 36.9 | 36.4 billion |
| the same at 07c5a548 (before the folded first test and `count01c`'s shared z data), in turn with 41f14fa9 at 36.6 | 35.0 billion |
| the same at 8efa3fdd (before the seed filter's run constants), in turn with 07c5a548 at 35.0 | 34.2 billion |
| the same at 6e6a10ee (17 Xeon workers rather than 12), in turn with 9a8ca36b at 34.4 | 34.1 billion |
| the same at 62c72432 (before the box's Xeon filtering seeds beside it), in turn with 6e6a10ee at 34.1 | 33.1 billion |
| the same at 8819f808 (before gv1's queue of flagged words), in turn with deaed005 at 33.0 | 32.6 billion |
| the same at 30397a63 (before count01c's rows by halves), in turn with 795b6d4e at 32.7 | 31.7 billion |
| COMMISSION on an A100 (80 GB) | 20.3 billion |
| `mushroom commission` on the 160-thread EPYC 9D25 (Zen 5), tuned for the CPU (below) | 28.81 billion |
| the same at 41f14fa9 (before the y offset folded into the step), in turn with the row above | 28.77 billion |
| the same at deaed005 (before the tables 8 seeds at a time), in turn with 62c72432 at 29.9 | 29.5 billion |
| the same at 795b6d4e (before the lattice offsets by `vpermi2b`), in turn with 8819f808 at 28.4 | 28.0 billion |
| the same at 0cb559d5 (before the second term from the first's random), in turn with 30397a63 at 25.9 | 23.5 billion |
| the same at 7a2ecf87 (before the rows' z by vectors), same box, in turn with 668822ff at 24.7 | 23.4 billion |
| the same at ec5fc28b (sampling by columns), in turn with 7a2ecf87 at 23.6 | 21.0 billion |
| the same at 483dd618, in turn with the two above | 19.3 billion |
| `mushroom commission` at 668822ff on a search box's EPYC 9D64 (Zen 4, 174 threads, its host loaded), chunk 957 | 17.65 billion |
| `mushroom commission` on a 176-thread EPYC 9D64 at 2.37 GHz, tuned for the CPU (df6c0084) | 13.3 billion |
| its stages as the GPU runs them, 16 lanes for its threads (3c507837), 9D64 | 7.7 billion |
| this scan (`mushroom world --base B --worlds N`), 9D64 | 250,000 |

The 9D25 is shared and its rates drift by up to 10% with the load of its other tenants, so its rows
come from runs taken in turn with their neighbours (3 to 5 each); their ratios hold within 3%.

The CPU tuning keeps exactly the seeds and places the GPU's stages keep (each part tested against
the scalar code, lane for lane, or bounded against it and decided by it where the bound is too
close to call); the rates below are the 9D64's at df6c0084 unless they say otherwise:
- the seed filter tests the first term alone for every seed, as an integer range of its draw's
  24 bits (equivalent to the float test on all 2^24, `the_first_term_is_an_interval`; 78% fail on
  it, and the score only grows), then the second term alone the same way, then the whole score
  of the 4.7% left, 8 seeds a vector: 31 billion seeds a second, against the A100's 59.9. Runs of
  256 seeds from a multiple of 256 go in another order (`sf::first_aligned`): there `mix13`'s
  first shift is one constant K, and the run goes in the order of lo = seed ^ SILVER's low byte
  v (v = 8 m + lane), so the second `mix13`'s input, lo + GOLDEN, is 256 consecutive values, and
  the first's, lo ^ K, is Z + (v ^ K's low byte), whose product by M1 is a vector a run plus
  8 (m ^ K's low byte / 8) M1 from a table of 32 (one addition of a broadcast load). The second's
  shift is one constant K2 too, so its input xor K2 is (E ^ K2's high part) + (its low byte ^
  K2's), E its value less its low byte (one of two a run, around the carry out of the low byte):
  its product by M1 is one addition of an entry of a 32 by 8 table (`sf::Tt2`, for K2's low byte,
  rebuilt once in 2^22 runs) to one of two constants a run, not an xor and a `vpmullq`. The
  candidates are kept as lo + GOLDEN and decoded only for the seeds kept (`sf::dec`). (In
  t-order, t = seed ^ SILVER ^ K, the first product came by additions and the second input by an
  xor and an addition more: 4 fewer of the 62 instructions than the plain loop, 6% more seeds a
  second on the 9D25; the lo order 2 fewer again, 1.013 times as fast on w3's 9D64, 10 rounds of
  20 billion in turn with 92efcaf1, and 1.0136 on the dev box's; the second product by the table
  1.0072 on w3, in turn with 36003703.) One
  thread of it alone waits on its chains (on the 9D25 a second on the core's other SMT thread runs
  as fast beside it); the two together use the core's width (4 vector operations a cycle, its
  shifts, rotates and `vpmullq` 2 a cycle between them), so only fewer instructions help. The
  first pass keeps, beside each seed it passes (the same `vpcompressq`), the random after fork A's
  first draw, and the second term goes on from it instead of from the seed (about 29 of its 80
  instructions), its keys and buffers kept by the thread instead of cleared and rebuilt every 256
  seeds: the seed filter 1.17 times as fast, the search 1.07 times;
- each term's test folds its draw's xor with octave 0's y offset into the step before it
  (`sf::Keys::yk`; the step is linear over bits, so with h = b ^ a ^ K, for K ^ (K << 21) the
  offset's first word, the step's first word comes out xored, and a second constant turns its
  second word's xor into the offset's second word): a vector operation fewer a term for 8 seeds,
  the search 1.008 times as fast on the 9D25 (8 rounds of 20 billion in turn with 41f14fa9) and
  1.006 times on a search box's 9D64 (10 rounds; the seed filter 563 ms to 555);
- the seeds past the filter get their forks and octave -9 and -8 A tables 8 at a time
  (`simd::tabs8`): the 16 shuffles' draws in vectors, a lane a seed (`Rng::int`'s product by
  `vpmuludq`), the swaps one by one; a seed whose draws reach `Rng::int`'s rejection test (about
  1 in 60,000) has its lane's tables built alone: init_seeds 1.6 times as fast, the search 1.009
  times on the 9D25;
- the window scoring also keeps the centre's column sums in ninths as bytes: a saturating byte
  sum, 64 windows at a time, keeps every window past -12 (the bound is in `simd::NINTHS`) and
  floats are read only where one passes: 630 billion windows a second, against 590. The 12.5% of
  the groups of 64 where a byte sum passes are listed without a branch, and there all 12 column
  sums in sixths as bytes (`simd::SIXTHS`) leave 45 windows a seed of the 150 for floats, one at
  a time: the scoring 1.4 times as fast on the 9D25 (its branches on the groups had cost three
  times its byte sums). The lattice columns' offsets p[p[X] + Y] it reads by (`simd::lattice`)
  come 64 at a time by `vpermi2b` instead of one by one: 67 ns a seed instead of 322, the scoring
  6% faster, the search 1.4%. At the full box's load its parts take (in a 20 billion seed run's
  stage times) the sums 11%, the centre's bytes 44%, the 12 columns' bytes 23% and the floats
  23%: split loads and gathers bound them, and neither aligned loads with `vpermt2b` shifts nor
  the floats 16 windows at a time by gathers gained. The 12 columns' bytes read from one base,
  their columns' offsets (512 (6 y + x) bytes) folded into the loads' displacements: LLVM had kept
  12 pointers on the stack and reloaded them for each listed group, 75 instructions a group to 54,
  the search 1.0115 times as fast on the 9D25 (10 rounds of 20 billion in turn with 2f98cad2;
  `filter_gradvecs_1` 184 ms to 174) and 0.9974 on w3's 9D64 (10 rounds; `filter_gradvecs_1` 225
  ms to 220, the total within its noise);
- the second sum's windows use the same bytes, 64 places at a time by `vpermi2b`: 197 billion a
  second against 103;
- the sampling looks up the permutation by `vpermi2b` instead of gathers, and a row's y and z
  terms come from 4 tables by gradient: 134 million places a second against 303; the later
  grids (`filter_2a`..`2d`) sample 16 points a vector;
- `filter_2_01a` and `2_01b` then sample by lattice columns (`simd::Cols`): with y fixed, a
  sample's noise is (1 - s_x) (f_x P + Q) + s_x ((f_x - 1) P' + Q') from its cell's two columns,
  whose sums over their corners, P and Q, serve every sample of the row beside them: 4 lookups
  and 10 operations a row of 16 an octave, against 16 lookups and 28. It rounds otherwise than the
  corners' lerps, within 62 units of 2^-24 of them (the proof is at `simd::count_01_most`; 4 at
  most seen), so it counts the samples below -0.55 + 2^-16, an upper bound, and only a window
  whose bound reaches its cut (0.4%) is counted the old way: the same windows pass, 329 million
  places a second against 210 on the 9D25. The 16 rows' z data (lattice row, fraction,
  smoothstep) then come from one pass of vectors (`simd::Zs`, bit for bit the scalar ones)
  instead of scalar float code each row, as long as the row's vector arithmetic, and the last
  row is skipped where even 16 more would not reach the cut: 453 million places a second.

The 9D25 box now passes the A100. The A100's lead over the 9D64 (1.5 times at df6c0084) is in the
seed filter (43% of that CPU's time, 51% of the 9D25's: 58 vector instructions for 8 seeds, all
of them 64-bit integer arithmetic); the window scoring and the sampling take 25% and 16% of the
9D25's.

On the GPU (`mushroom commission --gpu`, crates/mushroom/src/gpu.rs driving gpu.cu through the
CUDA driver API, both libraries opened with `dlopen` so the crate keeps nothing but std): every
stage runs on the GPU as the CPU's runs it, its integer stages with the same integers and its
float stages with the same IEEE operations in the same order (`__fmul_rn`, `__fmaf_rn`, nothing
contracted), so it keeps exactly the CPU's seeds, windows and places. `mushroom gpu-check` shows
all 14 stages' counts equal to the CPU search's over 2^32 seeds from 135,200,000,001, and chunk
957 (2^40 seeds from 1052232627781632) finds the 9 places, and the 17 of the next chunk, that a
Zen 4 search box found (the same lines, islands and all): 34.7 s against its 62.3. The kernels:
- the seed filter in warps whose lanes queue the seeds past each term in shared memory, so the
  second term and the score run on full warps of candidates (45.5 billion seeds a second with
  each lane alone, 60 with the queues; it is the ALU pipe's: 83% busy), each term tested on its
  draw's output word as the CPU tests it ((h << 8) - L < S, no mask and absolute value). Within a
  lane's run of 256 seeds from a multiple of 256 both `mix13` inputs differ only in their low byte,
  so their first shift is the run's: the first input after it is z1h | (i ^ c1lo) and the second
  pz + (i ^ 9) xor the run's k2, one constant set a run (`first_run`; the rare warp with a run
  whose pz + 255 crosses bit 30 takes the plain loop), held in registers through empty asm (the
  compiler otherwise rebuilt them from the run's index each seed); two seeds a step into the
  queue (`queue2`). 127 instructions a seed to the first test instead of 136: 1.024 times as
  fast on the A100 (5 rounds of 2^38 in turn with 8efa3fdd). The test's subtraction folds into
  the output's high-word add ((h - L / 256) << 8 < S, the same value mod 2^32), and the run loop
  is taken only by warps whose 32 runs are all valid (the one warp a launch that straddles the
  end takes the plain loop), so no lane tests its validity a seed: 116 instructions a seed.
  With `count01c`'s z data below, 1.044 times as fast as 07c5a548 on the A100 (5 rounds of 2^38
  in turn; 1.022 for these two alone, 1.012 for the z data alone, in turn with 07c5a548). The
  y offset's xor folds into the step before each term's test as on the CPU (`stepp_yo`), the
  queues keep that form, and the score's octave 1 and 2 fields take their offsets xored with
  octave 0's (`fieldd`): 114 instructions a seed, 1.012 times as fast as 41f14fa9 on the A100
  (5 rounds of 2^38 in turn). Nsight on 41f14fa9's seed kernel: its ALU pipe 85% busy, its issue
  slots 69%, its FMA pipe 32%. Moving rotations or shifts onto the FMA pipe instead (by 32-bit
  multiply-adds, exact) was still measured slower in every mix (0.956 to 0.993, the last one for
  one: the 64-bit shifts' high words by IMAD.HI), so only fewer instructions help. Three such
  cuts from the SASS: a step's 3-input xor is one LOP3 by PTX (`xor3`; given the xors in C, ptxas
  folded h = b ^ a into the a-word's first xor, then needed a second), the run goes in the order
  of j = i ^ 9 so the second input is pz + j with no xor, and the queue stores take the run's
  first seed and the lane mask (`%lanemask_lt`) from registers, where ptxas rebuilt them at each
  store: the run loop's two seeds 278 instructions to 256 (its ALU pipe's 185 to 165), 1.042
  times as fast as 407d2582 on the A100 (5 rounds of 2^38 in turn; the LOP3s alone 1.0205, with
  the j order 1.023). `filter_gradvecs_2` with a thread per x place and its offsets in registers
  (38 instructions a place to 18) gained 0.1%, its time hidden by the other pipelines;
- the window scoring by the centre's four columns in 5 bits each (q = max(floor(2 c), -31), four
  windows a word, in four copies shifted by a byte so every read is aligned; a window passing the
  float centre test has a q sum of at least -28, the bound beside `quant`), each lane noting the
  words that pass in a bit of a register; the block's flagged words then go to a queue in shared
  memory (each warp's places by its lanes' prefix sums, one atomic a warp) and their windows'
  floats are checked a thread each, so that a lane with many no longer holds up its warp: 287
  windows a seed of the 65,536;
- `filter_2_01a` and `2_01b` by `simd::Cols`'s columns (the same operations, so the same bound),
  its lane per sample column of a row and its own lattice column's P and Q read by the others by
  shuffles, then the corners' lerps only for the windows the bound cannot reject; each half-warp
  takes 8 consecutive rows (not every other row), so a lane's lattice row, and the column sums it
  keeps from row to row, changes every 2 or 4 rows, on the same rows in both halves (A's input
  factors are powers of 2): 2_01a 1.14 times as fast, the whole 1.03. A row's z data (its floor,
  fractions and `smooth`) is the same for the 16 lanes of a half, so the window's 16 rows times 2
  octaves are computed once, a lane each, and read from shared memory (`zdata`): 25 fewer
  instructions a row, 1.012 times as fast with the row loop unrolled, as the compiler does it
  (kept rolled, 0.9997). Each window's two tables also go into shared memory as their gradient
  offsets into g, 16 (p & 15), each twice, so a column sum's two hash lookups are an add and two
  loads at the lattice row mod 256 (no wrap masks, no `& 15` and scaling): `count01c` 2144 SASS
  instructions to 1856, 1.0084 times as fast as 6f8828ac on the A100 (6 rounds of 2^38 in turn);
- the octave tables' shuffles in shared memory (in local memory they waited on L2), three
  pipelines of batches of 2^32 seeds on their own streams, so one's seed filter (the ALU pipe)
  runs beside another's scoring and sampling (the FMA pipe and shared memory);
- the box's own Xeon filters seeds too: 12 of its 22 threads run the CPU's vector seed filter
  (which needs AVX-512 but not VBMI, so Cooper Lake runs it) on blocks of the same range, about
  14% of it, and a fourth pipeline takes their seeds from the filter on; the pipelines' threads
  wait on the GPU blocked rather than spinning, leaving the cores to them, and B's tables are
  built for every seed of a batch (indexed as A's), so the host no longer sorts and remaps the A
  windows between the GPU's stages: 1.028 times as fast on the A100 box with 17 workers, 1.011
  times more with 12 (19: 0.976).
Profiled (Nsight Compute, opt11): gv1 is bound by shared memory (81% of its wavefronts' peak; its
scan, 39% of its time, reads each window's four quantized columns once, the least it can), and
`count01c` by the FMA pipe (70%).
Tried on the A100 and slower, each exact: the seed filter's rotations or 64-bit adds on the FMA
pipe by wide multiplies (the compiler keeps them, but at half rate they cost more than the ALU
time they free), its runs in `first_aligned`'s order with per-run constants (fewer ALU operations,
3% slower), smaller queues so other kernels fit beside it, the kernel table transposed for wide
loads, a window's rows' z data shared through shared memory, two tables a thread.
The A100 box's 22 Xeon threads (Cooper Lake, no VBMI: built with target-cpu=cooperlake) measure
each chunk's places, several at once: 3.3 s for chunk 957's 9.

COMMISSION's own 5 minutes on the A100 from seed 135,200,000,001 (6.1 trillion seeds) found
2842694665392, 9,370,288 blocks (/tp 23987778 ~ -18253178), above this scan's record, and three
more of 8m+ (6129147219025 at 8.73m, 4538187296552 at 8,314,032, 4228938736336 at 8,120,080).

### The ceiling with perfect noise inputs (`mushroom ceiling`)

How big an island the noise itself allows, if its inputs were chosen instead of drawn from a
seed. Each octave is 3D Perlin noise read on the flat slice y = 0. If every lattice corner just
below the slice has a gradient pointing down and every corner just above one pointing up, with
the slice half way between, their y terms add -0.5 everywhere; ordering the other component so
that a + never follows a - along it keeps the rest at +0.147 at most (a -0.5 dip where it
changes). Every octave of both tori is then at most -0.353, and the continentalness at most
-0.353 x 3.6575 (the two tori's weights) = -1.29, below -1.05 everywhere: with free gradients
there is no ceiling, the whole world is one island.

The game ties the corners together: a layer's gradient at corner (X, Y, Z) is
`GRADIENT[p[p[p[X] + Y] + Z] & 15]` for one 256-entry permutation `p`, so a column of low corners
reads consecutive entries of `p` from `A(X) = p[p[X] + Y0]` (the high ones from `B(X) =
p[p[X] + Y0 + 1]`). `design` puts the 64 z-only down gradients in `p[128..192)` (g_z -1 first)
and the 64 x-only up ones in `p[192..256)` (g_x -1 first), and routes a patch of 16 x 33 corners
to them (A, B and p[X] from the other values, B increasing in X); every built layer measures at
most -0.354 over its patch (15 x 32 lattice cells: 120 x 256 blocks for the finest octave, 30,720
x 65,536 for the coarsest). Measured with the game's own continentalness (`island`, the exact
flood), the island at the origin (Dec 3; the other octaves from world 1 unless built):

| octaves built (both tori) | island (blocks) | box (blocks) |
|---|---|---|
| 0 to 8 | 573,855,968 | 19,144 x 66,964 |
| 0 to 4 | 574,257,648 | 19,148 x 66,948 |
| 0 to 3 | 573,434,368 | 18,952 x 67,100 |
| 0 to 2 | **584,765,584** | 19,160 x 63,388 |
| 0 to 8, world 2's shuffle of the unrouted entries | 475,694,720 | 19,668 x 59,992 |

That is 63 times the record. The fine octaves make no difference: the three coarsest octaves
set the size, and the island runs well past their routed patches because other columns whose
`A(X)` falls in the runs read consecutive down gradients too (so the unrouted entries' order
matters: another shuffle gives 476m). These are lower bounds on the
ceiling (another construction could do better), and no seed reaches them: a seed fixes all 18
permutations through the game's random, and 2^64 seeds draw a vanishing sliver of the 256!^18
possible sets.

### The odds from the octaves (`mushroom tail`)

How rare each size is, computed from the noise's inputs rather than extrapolated from the
islands found. A place is a 2,048-block square window; its island is the one holding the
window's lowest cell, counted only if its deepest cell lies in the window (so each island
belongs to one window), measured on a 64-block grid, 8-connected (on the 39 known 8m+ islands
of Dec 3 that reads 0.995 of the exact area on average, `tail --calibrate`). Octaves 0 to 4 of
both tori are drawn corner by corner, each of the 16 gradients with chance 1/16, the lattices'
phases and slices' heights uniform, and evaluated with the game's own Perlin formula (a test
reads a seeded layer's gradients off its permutation and gets the game's values); octaves 5 to
8 come from a seeded world. Subset simulation: from 4,000 random places, each level keeps the
best tenth by island area and runs Markov chains from them (3,000 moves a state, each move
redrawing one gradient of a layer picked by its octave's weight within 6,144 blocks of the
window, or rarely a layer's phase or the fine octaves' seed, kept only if the island stays at
the level), 30 levels from nothing to 14m in 10 minutes. A world has (59,999,968 / 2,048)^2 =
8.6e8 windows, and the bank shows no clustering (220 islands of 7.5m+ in 220 seeds, 42 of 8m+ in
42: `top --each 1`), so islands a world is the chance a world has one. Dec 4 00:15:

| size | one in ... worlds (model) | measured (seeds 1 to 77.7B) |
|---|---|---|
| 7.5m | 2.3e8 | 3.5e8 (the scan's filters drop some islands this small) |
| 8m | 2.0e9 | 1.85e9 (42 islands) |
| 9m | 1.4e11 | 7.8e10 (1 island) |
| 10m | 9.9e12 | |
| 11m | 6.1e14 | |
| 12m | 3.5e16 | |
| 13m | 2.0e18 | |
| 14m | 1.1e20 | |

Each extra million blocks costs 55 to 70 times, steeper than the ~35 the island counts from 7m
to 8m suggested (which the filters' losses below 7.5m flattened). Three runs put 10m at 1 in
3.8e12, 6.2e12 and 9.9e12 worlds (the last with 4 times the states): about a factor of 2 either
way. The model draws the gradients independently while the game deals each layer's from a
permutation (16 of each), which makes long runs of favourable ones slightly rarer, so its tail is
if anything optimistic. At the fleet's ~1.4e11 worlds a day, a 10m island takes ~70 days on
average, 11m ~12 years, 12m ~700 years; the 2^64 seeds hold about 9 islands of 13m+ and likely
none of 14m.

## Running a search

On each box, with `MCTAS_HOME` holding the 26.3 server and JDK and `MCTAS_VANILLA_DIR` on disk
when `/dev/shm` is small (a 1,300 x 1,300 area is ~90 MB):

`seedfind sea-scan --lake --machine M --machines 4 --batch 100000 --min 300000 --exact-min 600000
--exact-threads 24 --real-min 450000 --out lake-mM.tsv` (lakes), or without `--lake` and with
`--exact-min 390000 --real-min 445000` (seas). Results: `lake-mM.tsv` (stage A), `.exact`
(stage B, one line per copy), `.real` (stage C). `exact-list` / `verify-list` (`--copies`,
`--lake`) rerun B or C on any candidate list.

## Surface lava lakes (`surface-scan`)

The second search (vjeux 2026-12-02): the largest lava lake **on the surface**.

| seed | lava sources (official 26.3 server) | where |
|---|---|---|
| 1000019 | **587** (3 lakes at y 63, 286 blocks open to the sky) | /tp -24238093 63 1206909 |
| 1046685 | 564 (3 lakes, 323 open) | /tp -27206023 64 -7473016 |
| 1020092 | 561 (4 lakes, 359 open) | /tp -6455707 64 14796546 |
| 1005346 | 556 (4 lakes, 351 open) | /tp -8061836 64 7677211 |
| 1037938 | 554 (4 lakes, 314 open) | /tp -28357769 63 23402087 |
| 1015499 | 527, the most open to the sky: 377 | /tp 6755848 64 24281353 |

**The 1,000 largest found** (one row per world, its best cluster):
[designs/seedfind/surface-lava-top1000.tsv](../designs/seedfind/surface-lava-top1000.tsv), written by
`seedfind surface-top-list` from every run's `.sim` and `.real` files; all 1,000 are the official
server's counts (`--verify` measured 1,360 clusters: 1,006 equal to stage B's estimate, 354 below
it, none above). Columns: rank, seed, lava_sources, measured, open_to_sky, lakes and heights
(stage B's), tp, clusters (the world's clusters simulated). The search covered 52,358 worlds
before vjeux stopped it (2026-12-02: "unlikely that we'll find dramatically better with the
current setup").

- **One lake.** `lake_lava_surface`: at most one per chunk, rarity 1/200 (the first float of the
  chunk's feature seed: its decoration seed + 1 + 10000 for the LAKES step's second feature),
  `in_square`, the WORLD_SURFACE_WG heightmap, every surface biome (deep_dark alone lacks it).
  `LakeFeature` draws 4 to 7 ellipsoids in a 16 x 16 x 8 box: lava fills its 3 lower layers, cave
  air the rest. The ellipsoids never reach the box's first row and column, so a lake holds at most
  13 x 13 x 3 = 507 lava blocks; over 10M draws: mean 93, 99.9999% 267, largest 295
  (`seedfind surface-stats`). It is placed only when every block next to its lava half is solid
  (or the same lava) and nothing next to its air half is a liquid: flat or hollow ground. Of
  50,000 random lake spots (`surface-census`, `surface-terrain`), 46% sit on water (always
  refused), 45% are refused on slopes and overhangs and 8.8% are placed (stage B; the official
  server places ~6%: carvers).
- **Merged lakes.** Lakes of neighboring chunks (diagonals too) at one height union into one body;
  at different heights the later one's check fails where they meet. So the big ones are clusters
  of lake chunks on flat ground at one height. A world has about 32M clusters of 3 lake chunks,
  900k of 4, 26k of 5, 740 of 6 and 20 of 7.
- **Stage A** (`surface::grid_clusters`, `--grid 8`): the lake test (two Stafford mixes and one
  Xoroshiro output per chunk, 8 chunks per AVX-512 vector) on every 8th chunk of every 8th row;
  each lake with a lake among its 8 neighbors is grown into its whole cluster. A k-chunk cluster
  holds a grid chunk with probability k/64, so per chunk tested this finds k/2 times more
  k-clusters than testing whole rows: a world in ~2.3 s per 174-core box (1.74 ns per chunk per
  thread, 1.06e11 chunks/s per box), ~7,000 worlds an hour on 5 boxes. Clusters of 3 or more are
  scored by the largest union of their lava at one height (`potential`, an upper bound of the
  merged lake). `--grid 1` tests whole rows (`band_clusters`, ~80 s a world).
- **Stage B** (`surface::simulate`): the exact noise fill (`worldgen26`) gives each lake's height
  and the blocks its border check reads; the lakes are placed in chunk order and the largest
  6-connected body of their lava is the estimate. Against the 12 official worlds: 19 of 21 placed
  lakes right, 2 placed that were not and 2 missed (carvers, which the fill lacks).
- **Stage C** (`surface-verify`): the official server; the largest lava body open to the sky.
  It counted 399 and 385 where stage B said 399 and 385 (seed 1), and 587 for seed 1000019's 587.

What did not pay (measured 2026-12-02):
- **Skipping oceans or mountains in stage A.** No stage-B lake >= 450 lies below continentalness
  -0.2 (38% of the world: `surface-where` over 611 of them), but that noise varies within ~128
  blocks: even one 128-block cell per chunk tested skips only 19% of the area when all 4 of its
  corners must be ocean, and reading the noise costs about as much as the ~1 ns chunk test it
  saves (`surface-ocean`, `--ocean`; coarse maps of continentalness and erosion every 2 km cost
  more than the whole scan and barely predict where lakes place: `surface-terrain`).
- **Scalar tests on the SMT siblings of the vector threads**: 8.2e10 chunks/s per box against
  1.06e11 for 174 vector threads. Hybrid vector + scalar kernels in one thread: no faster.

`seedfind surface-scan --grid 8 --base 1000001 --machine M --machines 5 --worlds 40000 --threads
170 --min 400 --sim-min 450 --real-min 580 --sim-workers 8 --out grid-mM.tsv`: stage A on whole
worlds (seeds 1000001 + M + 5 i, resumable per world: `.progress` with the cluster counts by
size), every cluster with a potential >= `--min` in the file, stage B on those >= `--sim-min`
(`.sim`: seed x z potential lava lakes placed tried heights /tp) and stage C on those >=
`--real-min` (`.real`: seed x z potential sim sources flowing open /tp secs).

## The highest natural block (`peak-scan`)

The third question (vjeux 2026-12-02): the highest naturally generated block of a default world.
It is **a snow layer at y 276** on the roof of a pillager outpost's watchtower whose base sits on
a y-255 peak, and seed 1 alone has it in several places (official 26.3 server):

| seed | the snow at y 276 (x, z) | the outpost's chunk |
|---|---|---|
| 1 | -14001565, -23867914 (`/tp -14001565 277 -23867914`) | -875098, -1491744 |
| 1 | -24489915, 14228151 | -1530619, 889260 |
| 1 | 25358613, 25831782 | 1584914, 1614486 |
| 1 | -25900411, 5092198 | -1618775, 318262 |
| 1 | -8064973, 22272613 | -504061, 1392038 |

Why nothing natural is higher (26.3's code and data):
- **The terrain stops at y 255.** `overworld/final_density` lerps the terrain's density to
  -0.078125 (air) as y goes from 240 to 256. A block at y 255 needs the shape near 1.17 at the
  cell's corners at y 248 (the fade halves it there, the interpolation keeps an eighth of it);
  extreme peaks reach it.
- **An outpost stands on a peak.** `#has_structure/pillager_outpost` holds `#is_mountain` (jagged,
  frozen, stony peaks, snowy slopes, meadow, cherry grove) and grove. `JigsawPlacement.addPieces`
  puts the 16 x 30 x 16 base plate's bottom on the terrain's top block at the centre of its box
  (`getFirstFreeHeight` of WORLD_SURFACE_WG, ground level delta 1), and the watchtower joins the
  plate's `entrance` jigsaw at the same height: its dark oak plank roof is its layer 20, 20 blocks
  above the plate (`seedfind template`). The overgrown copy laid over it (5% of its blocks kept)
  has nothing above layer 20. On a y-255 peak the roof is at y 275 (the plate's box ends at 284,
  inside the world).
- **Snow tops it.** `freeze_top_layer` puts snow on the highest block where it is cold enough:
  jagged and frozen peaks at y 276 (not stony peaks).
- Nothing else gets near: the peaks grow only snow and dead bushes (both seen at y 256), the
  terrain of tree biomes is lower, and the Nether and the End are 256 blocks tall. Amplified
  worlds use other terrain and are not covered.

How the scan finds them (`peak` module):
- **Placement** (as the game: `RandomSpreadStructurePlacement`, `LegacyRandomSource`): one start
  per 32 x 32-chunk cell (separation 8, salt 165745296), the legacy frequency reducer (one in
  five), the villages' exclusion zone (no village placement within 10 chunks, biomes not looked
  at), then the rotation (`setLargeFeatureSeed` of the chunk, `Rotation.getRandom`) and the centre
  of the rotated plate's box. Checked against the server's `/locate` (4 of 4 found where predicted)
  and a generated outpost (its box's bottom at the predicted terrain top, y 117).
- **The terrain**: worldgen26's `sloped_cheese` at the centre at y 248 (one point, ~7 us a thread),
  then the exact noise fill for those above `--min-shape` (0.5). A whole world in 78 s on one
  174-core box: seed 1 has 1.73 billion outposts, 7,284 of them above 0.5 and 192 on a y-255
  column; of 8 of those generated, 5 are outposts with snow at y 276 and 3 sit in badlands (not an
  outpost biome, so no outpost: the scan leaves biomes to the server).

`seedfind peak-scan --seed S [--min-shape 0.5] [--threads 170] --out F` (lines: seed cx cz
rotation x z shape top), then `seedfind peak-check --seed S --x X --z Z` on the best (the
official server: the area's highest blocks and its structures).

## Weekend run, Dec 5-6 2026 (COMMISSION pipeline, `mushroom commission`)

- Searched chunks 0-27,672 of 2^40 seeds each without a gap (seeds 0 to 3.04e16), plus 2,521 more chunks between 27,700 and 33,600: 30,194 chunks, 3.32e16 seeds, on 7 Zen 4 boxes and 3 A100s from Sat 06:48 to Sun 23:12 PT.
- Best island: seed 30393248295462394, 11,611,760 blocks, /tp 5177114 ~ -9902610. Next: 3551520690308986 at 11,590,304.
- 838 worlds with an island of 10 million blocks or more, 26 of 11 million or more, 3 of 11.5 million or more.
- Top 1000: designs/seedfind/mushroom-weekend-top1000.tsv.
