# seedfind: world seed search (crates/seedfind)

Finds world seeds of the official Java 26.3 game with an interesting feature. The first search:
the **largest connected lava body in caves** of the overworld (vjeux 2026-12-01: "lava in caves,
not surface").

## The lava sea

Below y = -54 every open cave block is lava (the aquifer's global fluid). The biggest bodies are
"lava seas": wide `cave_cheese` caverns that reach the bottom, where `cave_layer` is near zero.
Prior art: the 1.18 video "Finding the Biggest Lava Lake in Minecraft" (411,513 blocks, seed
-6927795221712720884, x 9230406 z 9121965). The official 26.3 server counts **416,702** lava
sources in one 6-connected body there (`seedfind verify`, the body still touched the +-400 box).

## Why a whole world fits in two tori (the period trick)

`ImprovedNoise` hashes the lattice with `& 255`, so each octave of a Perlin sum repeats every 256
lattice cells. For `cave_cheese` (lowest octave 2^-8 per block) the whole first sum of the
`NormalNoise` repeats every P = 65,536 blocks in x and z; the second sum is read at
k = 1.0181268882175227 times the input, so it repeats every P/k. The world's field at (x, z) is
c1(x mod P) + c2(k x mod P): two tori of 65,536^2 blocks. A world (+-30M blocks) holds 915 period
blocks per axis, and each realizes the second torus at offset (k - 1) P m mod P, so nearly every
alignment of a first-torus place with a second-torus place exists somewhere in the world (within
+-75 blocks). A world's best cavern is the best pair of deep regions of the two tori.

## Stage A (`sea-scan`, v5): per world, ~0.07 s of one core

1. Each cheese sum's 2 lowest octaves are streamed over its torus at 32-block spacing in strips,
   box-filtered at 256 and 512 blocks and reduced to the 256 deepest per-block minima per scale
   (`stream_blobs`; no torus is kept, ~1 MB per thread); the third octave's box mean is added at
   those candidates only and the 64 deepest kept (`refine_blobs`).
2. Every pair of blobs is realized in the world (`Realizer`: the period block whose second-torus
   offset lands closest) and scored on a 15 x 15 window at 64-block spacing read from the two
   blobs' patches (cheese + `cave_layer`), largest 4-connected component of the proxy
   `g = 4 L^2 + clamp(0.27 + C, -1, 1) < -0.234375` (the y = -56 corner), depth from the
   y = -64/-56/-48 interpolation.
3. The 24 best are evaluated from the noises on an 81 x 81 window at 16 blocks (4 octaves).

Quality is measured against a slow "gold" configuration on 1,500 worlds (`sea-quality`,
`sea-compare`; gold = `--v1 --blobs 48 --pairs 120 --alts 3`): v5 is within 2% of gold in 15/15
of gold's top worlds and finds more in 699/1500. Throughput: ~940 worlds/s per 174-core box (v1
was 265/s at lower quality). Pairs whose window center is far from open are skipped
(`--center-margin 0.15`, no quality change). Allocation-free hot loops matter: small
allocations on 170 threads made the pair loop 20x slower.

## Stage C (`verify`): the official server's count

`seedfind verify --seed S --x X --z Z --half 512` generates the area with the unmodified 26.3 jar
(`terrain::worldgen::generate`, as `mctas terrain gen`), reads the saved chunks back and
flood-fills the lava (6-connected; sources and flowing counted apart). ~2-3 minutes per
candidate. The proxy over-merges caverns separated by thin walls (seed 1373340: proxy 438k, real
279,184 + 136,081), so every candidate is verified before it is called a record.

## Results so far (official 26.3 server)

| seed | where | lava sources |
|---|---|---|
| 4424331 | /tp -12042933 -54 26725827 | **457,471** (its copies: 455,951; 453,726; 452,869) |
| 3992514 | /tp 1036260 -54 -3977464 | 440,602 (its 7 copies: 435,910 to 440,500) |
| 497332 | /tp 28321185 -54 11709298 | 417,374 |
| -6927795221712720884 | /tp 9230178 -54 9122082 | 417,055 (the video's; 416,702 in a +-400 box) |
| 2162270 | /tp -28068913 -54 26994939 | 412,005 |
| 1373340 | /tp -24967493 -55 -21571824 | 279,184 (the proxy said 438k: two seas split by a wall) |

A cavern repeats every 331 period blocks (21,692,416 blocks): the cheese and layer sums
realize the same alignment to 0.02 blocks there, so each candidate has up to 9 copies in the
world, the same cavern with its own noodles, pillars and aquifers (`verify-list --copies`).
Copies differ by about +-1% in the real game.

## Running a search

`seedfind sea-scan --machine M --machines 5 --batch 100000 --min 300000 --out sea-mM.tsv` on
each box (the defaults are the fleet config); `seedfind verify-list --in <tsvs> --min 440000
--copies --parallel 4 --processors 24 --out real.tsv` with `MCTAS_VANILLA_DIR` on disk when
`/dev/shm` is small (a 900 x 900 area is ~45 MB).
