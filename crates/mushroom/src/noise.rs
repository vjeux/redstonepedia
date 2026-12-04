//! The game's randomness and noise, as far as the continentalness needs them (26.3, bit-exact):
//! `XoroshiroRandomSource` with its positional factory and MD5 name seeds, `ImprovedNoise`'s
//! point path in floats, and `NormalNoise` as layered Perlin with float weights.

const GOLDEN: u64 = 0x9E37_79B9_7F4A_7C15;
const SILVER: u64 = 0x6A09_E667_F3BC_C909;

fn mix13(mut z: u64) -> u64 {
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}

/// `XoroshiroRandomSource` (Xoroshiro128++).
#[derive(Clone, Copy)]
pub struct Xoro(u64, u64);

impl Xoro {
    /// `new XoroshiroRandomSource(seed)`.
    pub fn from_seed(seed: i64) -> Xoro {
        let lo = seed as u64 ^ SILVER;
        Xoro::parts(mix13(lo), mix13(lo.wrapping_add(GOLDEN)))
    }

    fn parts(lo: u64, hi: u64) -> Xoro {
        if lo | hi == 0 { Xoro(GOLDEN, SILVER) } else { Xoro(lo, hi) }
    }

    fn next_long(&mut self) -> u64 {
        let (s0, mut s1) = (self.0, self.1);
        let r = s0.wrapping_add(s1).rotate_left(17).wrapping_add(s0);
        s1 ^= s0;
        self.0 = s0.rotate_left(49) ^ s1 ^ (s1 << 21);
        self.1 = s1.rotate_left(28);
        r
    }

    /// `nextInt(bound)` (Lemire's method on the low 32 bits).
    fn next_int(&mut self, bound: u32) -> u32 {
        let b = bound as u64;
        let mut m = (self.next_long() as u32 as u64) * b;
        if (m & 0xFFFF_FFFF) < b {
            let t = (bound.wrapping_neg() % bound) as u64;
            while (m & 0xFFFF_FFFF) < t {
                m = (self.next_long() as u32 as u64) * b;
            }
        }
        (m >> 32) as u32
    }

    fn next_double(&mut self) -> f64 {
        (self.next_long() >> 11) as f64 * (1.0 / (1u64 << 53) as f64)
    }

    /// `forkPositional()`: the factory's two seeds.
    pub fn fork(&mut self) -> (u64, u64) {
        (self.next_long(), self.next_long())
    }

    /// The factory `f`'s `fromHashOf(name)`, `h` = `name_hash(name)`.
    pub fn at(f: (u64, u64), h: (u64, u64)) -> Xoro {
        Xoro::parts(h.0 ^ f.0, h.1 ^ f.1)
    }
}

/// MD5's per-step constants (RFC 1321).
const MD5_K: [u32; 64] = [
    0xd76aa478, 0xe8c7b756, 0x242070db, 0xc1bdceee, 0xf57c0faf, 0x4787c62a, 0xa8304613, 0xfd469501, 0x698098d8, 0x8b44f7af, 0xffff5bb1, 0x895cd7be,
    0x6b901122, 0xfd987193, 0xa679438e, 0x49b40821, 0xf61e2562, 0xc040b340, 0x265e5a51, 0xe9b6c7aa, 0xd62f105d, 0x02441453, 0xd8a1e681, 0xe7d3fbc8,
    0x21e1cde6, 0xc33707d6, 0xf4d50d87, 0x455a14ed, 0xa9e3e905, 0xfcefa3f8, 0x676f02d9, 0x8d2a4c8a, 0xfffa3942, 0x8771f681, 0x6d9d6122, 0xfde5380c,
    0xa4beea44, 0x4bdecfa9, 0xf6bb4b60, 0xbebfbc70, 0x289b7ec6, 0xeaa127fa, 0xd4ef3085, 0x04881d05, 0xd9d4d039, 0xe6db99e5, 0x1fa27cf8, 0xc4ac5665,
    0xf4292244, 0x432aff97, 0xab9423a7, 0xfc93a039, 0x655b59c3, 0x8f0ccc92, 0xffeff47d, 0x85845dd1, 0x6fa87e4f, 0xfe2ce6e0, 0xa3014314, 0x4e0811a1,
    0xf7537e82, 0xbd3af235, 0x2ad7d2bb, 0xeb86d391,
];

/// `RandomSupport.seedFromHashOf(name)`: the MD5 of the name as two big-endian longs (one MD5
/// block: names of at most 55 bytes).
pub fn name_hash(name: &str) -> (u64, u64) {
    const S: [u32; 16] = [7, 12, 17, 22, 5, 9, 14, 20, 4, 11, 16, 23, 6, 10, 15, 21];
    let n = name.len();
    assert!(n <= 55);
    let mut block = [0u8; 64];
    block[..n].copy_from_slice(name.as_bytes());
    block[n] = 0x80;
    block[56..].copy_from_slice(&(n as u64 * 8).to_le_bytes());
    let m: [u32; 16] = std::array::from_fn(|i| u32::from_le_bytes(block[4 * i..4 * i + 4].try_into().unwrap()));
    let h0 = [0x67452301u32, 0xefcdab89, 0x98badcfe, 0x10325476];
    let [mut a, mut b, mut c, mut d] = h0;
    for i in 0..64 {
        let (f, g) = match i / 16 {
            0 => ((b & c) | (!b & d), i),
            1 => ((d & b) | (!d & c), (5 * i + 1) % 16),
            2 => (b ^ c ^ d, (3 * i + 5) % 16),
            _ => (c ^ (b | !d), (7 * i) % 16),
        };
        let f = f.wrapping_add(a).wrapping_add(MD5_K[i]).wrapping_add(m[g]);
        (a, d, c) = (d, c, b);
        b = b.wrapping_add(f.rotate_left(S[(i / 16) * 4 + i % 4]));
    }
    let h = [h0[0].wrapping_add(a), h0[1].wrapping_add(b), h0[2].wrapping_add(c), h0[3].wrapping_add(d)];
    let mut out = [0u8; 16];
    for (i, w) in h.iter().enumerate() {
        out[4 * i..4 * i + 4].copy_from_slice(&w.to_le_bytes());
    }
    (u64::from_be_bytes(out[..8].try_into().unwrap()), u64::from_be_bytes(out[8..].try_into().unwrap()))
}

/// `GradientNoise.GRADIENT`.
pub const GRAD: [[f32; 3]; 16] = [
    [1.0, 1.0, 0.0],
    [-1.0, 1.0, 0.0],
    [1.0, -1.0, 0.0],
    [-1.0, -1.0, 0.0],
    [1.0, 0.0, 1.0],
    [-1.0, 0.0, 1.0],
    [1.0, 0.0, -1.0],
    [-1.0, 0.0, -1.0],
    [0.0, 1.0, 1.0],
    [0.0, -1.0, 1.0],
    [0.0, 1.0, -1.0],
    [0.0, -1.0, -1.0],
    [1.0, 1.0, 0.0],
    [0.0, -1.0, 1.0],
    [-1.0, 1.0, 0.0],
    [0.0, -1.0, -1.0],
];

pub fn smooth(x: f32) -> f32 {
    x * x * x * (x * (x * 6.0 - 15.0) + 10.0)
}

fn lerp(a: f32, p0: f32, p1: f32) -> f32 {
    p0 + a * (p1 - p0)
}

/// One `ImprovedNoise`: its offsets and permutation.
#[derive(Clone)]
pub struct Perlin {
    pub p: [u8; 256],
    pub o: [f64; 3],
}

impl Perlin {
    /// `new ImprovedNoise(random)`, into this one.
    fn seed(&mut self, r: &mut Xoro) {
        for o in &mut self.o {
            *o = r.next_double() * 256.0;
        }
        for (i, v) in self.p.iter_mut().enumerate() {
            *v = i as u8;
        }
        for i in 0..256 {
            let j = r.next_int(256 - i as u32) as usize;
            self.p.swap(i, i + j);
        }
    }

    fn perm(&self, i: i32) -> i32 {
        self.p[(i & 255) as usize] as i32
    }

    /// `ImprovedNoise.noise(x, y, z)`, the point path (the game's float arithmetic).
    pub fn get(&self, x: f64, y: f64, z: f64) -> f32 {
        const H: f64 = 16_777_216.0;
        let wrap = |v: f64| if (-H..H).contains(&v) { v } else { v - (v / 3.3554432E7 + 0.5).floor() * 3.3554432E7 };
        let (x, y, z) = (wrap(x) + self.o[0], wrap(y) + self.o[1], wrap(z) + self.o[2]);
        let (fx, fy, fz) = (x.floor() as i32, y.floor() as i32, z.floor() as i32);
        let (rx, ry, rz) = ((x - fx as f64) as f32, (y - fy as f64) as f32, (z - fz as f64) as f32);
        let (x0, x1) = (self.perm(fx), self.perm(fx.wrapping_add(1)));
        let (a, b) = (self.perm(x0.wrapping_add(fy)), self.perm(x0.wrapping_add(fy).wrapping_add(1)));
        let (c, d) = (self.perm(x1.wrapping_add(fy)), self.perm(x1.wrapping_add(fy).wrapping_add(1)));
        let g = |h: i32, x: f32, y: f32, z: f32| {
            let g = GRAD[(self.perm(h) & 15) as usize];
            g[0] * x + g[1] * y + g[2] * z
        };
        let (z0, z1) = (fz, fz.wrapping_add(1));
        let (xa, ya, za) = (smooth(rx), smooth(ry), smooth(rz));
        let lo = lerp(ya, lerp(xa, g(a.wrapping_add(z0), rx, ry, rz), g(c.wrapping_add(z0), rx - 1.0, ry, rz)), lerp(xa, g(b.wrapping_add(z0), rx, ry - 1.0, rz), g(d.wrapping_add(z0), rx - 1.0, ry - 1.0, rz)));
        let hi = lerp(
            ya,
            lerp(xa, g(a.wrapping_add(z1), rx, ry, rz - 1.0), g(c.wrapping_add(z1), rx - 1.0, ry, rz - 1.0)),
            lerp(xa, g(b.wrapping_add(z1), rx, ry - 1.0, rz - 1.0), g(d.wrapping_add(z1), rx - 1.0, ry - 1.0, rz - 1.0)),
        );
        lerp(za, lo, hi)
    }
}

/// `NormalNoise` (26.3): per kept octave, a layer of each of its two Perlin sums (the second at
/// 1.0181268882175227 times the frequency), with float weights.
pub struct Noise {
    name: (u64, u64),
    /// (`octave_N`'s name hash, frequency, weight) per kept octave.
    octaves: Vec<((u64, u64), f64, f32)>,
    /// Two per octave: its first sum's layer, its second's.
    pub layers: Vec<Perlin>,
}

/// `NormalNoise.INPUT_FACTOR`: the second sum's frequency over the first's.
pub const K: f64 = 1.0181268882175227;

impl Noise {
    /// `NormalNoise.Parameters(baseOctave, amplitudes)` with `base_amplitude` (26.3), unseeded.
    pub fn new(name: &str, base_amplitude: f64, base_octave: i32, mods: &[f64]) -> Noise {
        let n = mods.len() as i32;
        let (mut freq, mut amp) = (2f64.powi(base_octave), base_amplitude * (2f64.powi(n - 1) / (2f64.powi(n) - 1.0)));
        let mut kept = Vec::new();
        for (i, &m) in mods.iter().enumerate() {
            if m != 0.0 {
                kept.push((base_octave + i as i32, freq, amp * m));
            }
            freq *= 2.0;
            amp *= 0.5;
        }
        // the normalization: DoubleStream.sum() (Kahan) of the amplitudes over sqrt 2 times their
        // root-sum-square deviation
        let (mut s, mut comp) = (0.0f64, 0.0f64);
        for &(_, _, a) in &kept {
            let t = a.abs() - comp;
            let v = s + t;
            comp = (v - s) - t;
            s = v;
        }
        let target = s - comp;
        let dev = kept.iter().map(|&(_, _, a)| (0.2702247831245211 * a.abs()).powi(2)).sum::<f64>().sqrt();
        let factor = target * 0.3333333333333333 / (dev * 2f64.sqrt());
        let octaves = kept.iter().map(|&(i, f, a)| (name_hash(&format!("octave_{i}")), f, (factor * a) as f32)).collect::<Vec<_>>();
        let layers = vec![Perlin { p: [0; 256], o: [0.0; 3] }; 2 * octaves.len()];
        Noise { name: name_hash(name), octaves, layers }
    }

    /// The world's noise: `create(world.fromHashOf(name))`, into these layers.
    pub fn seed(&mut self, world: (u64, u64)) {
        self.seed_layers(world, u64::MAX);
    }

    /// `seed`, only the layers in `mask` (bit 2 i + s: octave i's sum s; each layer has its own
    /// random, so any of them can be seeded alone).
    pub fn seed_layers(&mut self, world: (u64, u64), mask: u64) {
        let mut r = Xoro::at(world, self.name);
        let (first, second) = (r.fork(), r.fork());
        for (i, o) in self.octaves.iter().enumerate() {
            if (mask >> (2 * i)) & 1 != 0 {
                self.layers[2 * i].seed(&mut Xoro::at(first, o.0));
            }
            if (mask >> (2 * i + 1)) & 1 != 0 {
                self.layers[2 * i + 1].seed(&mut Xoro::at(second, o.0));
            }
        }
    }

    /// `NormalNoise.getValue(x, y, z)`, the point path.
    pub fn get(&self, x: f64, y: f64, z: f64) -> f32 {
        let mut v = 0.0f32;
        for (i, o) in self.octaves.iter().enumerate() {
            let f = o.1;
            v += o.2 * self.layers[2 * i].get(x * f, y * f, z * f);
            let f = o.1 * K;
            v += o.2 * self.layers[2 * i + 1].get(x * f, y * f, z * f);
        }
        v
    }

    /// Octave i: (first sum's layer, second's, frequency, weight).
    pub fn octave(&self, i: usize) -> (&Perlin, &Perlin, f64, f32) {
        (&self.layers[2 * i], &self.layers[2 * i + 1], self.octaves[i].1, self.octaves[i].2)
    }
}

/// A world's `overworld/continents`: `continentalness` at (x/4 + shift_x, z/4 + shift_z), the
/// shifts `offset` at (x/4, 0, z/4) and (z/4, x/4, 0), times 4.
pub struct World {
    pub cont: Noise,
    pub offset: Noise,
    /// The continentalness moved by this many blocks (x, z): block (x, z) reads the world's
    /// (x + shift[0], z + shift[1]), the island as if it lay elsewhere against the scan's grids
    /// (`mushroom shifted`; the offset noise stays). Applied as `need` seeds each layer.
    pub shift: [f64; 2],
    /// `seed_lazy`'s world random, and the layers seeded since (`need`)
    world: (u64, u64),
    seeded: u64,
}

impl Default for World {
    fn default() -> World {
        World {
            cont: Noise::new("minecraft:continentalness", 0.8880832896205223, -9, &[1.0, 1.0, 2.0, 2.0, 2.0, 1.0, 1.0, 1.0, 1.0]),
            offset: Noise::new("minecraft:offset", 0.9381732587751005, -3, &[1.0, 1.0, 1.0, 0.0]),
            shift: [0.0; 2],
            world: (0, 0),
            seeded: u64::MAX,
        }
    }
}

impl World {
    pub fn seed(&mut self, seed: i64) {
        self.seed_lazy(seed);
        self.need(u64::MAX);
    }

    /// The world `seed`, its noise's layers seeded only as `need` asks for them (`scan`: most
    /// worlds stop on 2 of `cont`'s 18 layers; seeding all 24 cost 0.014 ms a world).
    pub fn seed_lazy(&mut self, seed: i64) {
        self.world = Xoro::from_seed(seed).fork();
        self.seeded = 0;
    }

    /// Seeds the layers in `mask` not seeded yet: bit 2 i + s, `cont`'s octave i's sum s; bit 63,
    /// `offset`'s (`cell` needs them all: `u64::MAX`).
    pub fn need(&mut self, mask: u64) {
        let todo = mask & !self.seeded;
        if todo == 0 {
            return;
        }
        self.cont.seed_layers(self.world, todo);
        if self.shift != [0.0; 2] {
            for b in 0..self.cont.layers.len() {
                if (todo >> b) & 1 != 0 {
                    let f = self.cont.octaves[b / 2].1 * if b % 2 == 1 { K } else { 1.0 };
                    let o = &mut self.cont.layers[b].o;
                    o[0] += self.shift[0] * 0.25 * f;
                    o[2] += self.shift[1] * 0.25 * f;
                }
            }
        }
        if todo >> 63 != 0 {
            self.offset.seed_layers(self.world, u64::MAX);
        }
        self.seeded |= todo;
    }

    /// The continentalness of biome cell (qx, qz): block (4 qx, 0, 4 qz).
    pub fn cell(&self, qx: i32, qz: i32) -> f32 {
        let (x, z) = ((qx * 4) as f64, (qz * 4) as f64);
        let sx = self.offset.get(x * 0.25, 0.0, z * 0.25) * 4.0;
        let sz = self.offset.get(z * 0.25, x * 0.25, 0.0) * 4.0;
        self.cont.get(x * 0.25 + sx as f64, 0.0, z * 0.25 + sz as f64)
    }
}

/// The top of the mushroom fields' continentalness span [-1.2, -1.05] (every other parameter
/// full range; lower values are still nearest to it).
pub const MUSHROOM_MAX: f32 = -1.05;

/// Mushroom fields: continentalness below -1.05 as `Climate.quantizeCoord` sees it.
pub fn is_mushroom(v: f32) -> bool {
    ((v * 10000.0) as i64) < (MUSHROOM_MAX * 10000.0) as i64
}
