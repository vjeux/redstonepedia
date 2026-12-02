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
| 135 | 543 (3 lakes at y 72) | /tp -28286543 72 1815191 |
| 1002778 | 541 | /tp 81904 65 20540303 |
| 132 | 534 (4 lakes at y 64) | /tp -18243086 64 11611132 |
| 4 | 521 (3 lakes) | /tp -15813013 63 22664240 |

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
