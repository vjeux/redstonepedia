// COMMISSION's stages on the GPU (`mushroom::gpu` drives them): the same integers and the same
// IEEE float operations as `mushroom::commission`'s CPU stages (__fmul_rn, __fmaf_rn: nothing is
// contracted), so each keeps exactly what its CPU stage keeps.

typedef unsigned long long u64;
typedef long long i64;
typedef unsigned int u32;

#define SILVER 0x6A09E667F3BCC909ULL
#define GOLDEN 0x9E3779B97F4A7C15ULL

struct S {
    u64 a, b;
};

struct Keys {
    u64 cont0, cont1;
    u64 yo[6];
    u32 span, pad;
    // yo[0] folded into the step before it (`stepp_yo`), and octaves 1 and 2's yo xor octave 0's
    // (`fieldd`), from `Keys::new`
    u64 yk[2];
    u64 yd[4];
};

__device__ __forceinline__ u64 rotl(u64 x, int k) { return (x << k) | (x >> (64 - k)); }

// Xoroshiro128++'s output and state step
__device__ __forceinline__ u64 outp(S s) { return rotl(s.a + s.b, 17) + s.a; }
// a ^ b ^ c by one LOP3 a word, written in PTX: given the xors as C, ptxas folds a step's
// h = s.b ^ s.a into the a-word's first xor (rot ^ s.a ^ s.b), then needs a second for h << 21
__device__ __forceinline__ u32 lop96(u32 a, u32 b, u32 c) {
    u32 d;
    asm("lop3.b32 %0, %1, %2, %3, 0x96;" : "=r"(d) : "r"(a), "r"(b), "r"(c));
    return d;
}
__device__ __forceinline__ u64 xor3(u64 a, u64 b, u64 c) {
    return ((u64)lop96((u32)(a >> 32), (u32)(b >> 32), (u32)(c >> 32)) << 32) | lop96((u32)a, (u32)b, (u32)c);
}

__device__ __forceinline__ S stepp(S s) {
    u64 h = s.b ^ s.a;
    S r;
    r.a = xor3(rotl(s.a, 49), h, h << 21);
    r.b = rotl(h, 28);
    return r;
}

__device__ __forceinline__ u64 mix13(u64 z) {
    z = (z ^ (z >> 30)) * 0xBF58476D1CE4E5B9ULL;
    z = (z ^ (z >> 27)) * 0x94D049BB133111EBULL;
    return z ^ (z >> 31);
}

// `Config::noise`: the continentalness random of a seed
__device__ __forceinline__ S noise(const Keys& k, i64 seed) {
    u64 lo = (u64)seed ^ SILVER;
    S w = {mix13(lo), mix13(lo + GOLDEN)};
    S n = {outp(w) ^ k.cont0, outp(stepp(w)) ^ k.cont1};
    return n;
}

// a stepped fork's octave i draw: its y offset's 24 bits
__device__ __forceinline__ u32 field(const Keys& k, S f, int i) {
    S s = {f.a ^ k.yo[2 * i], f.b ^ k.yo[2 * i + 1]};
    return (u32)(outp(s) >> 32) & 0xFFFFFFu;
}

// `Config::dist` (exact: 24 bits times 2^-24, minus 0.5)
__device__ __forceinline__ float dist(u32 f) { return fabsf(__fsub_rn(__fmul_rn((float)f, 5.9604645e-8f), 0.5f)); }

__device__ __forceinline__ bool near(const Keys& k, u32 f) {
    int d = (int)f - (1 << 23);
    return (u32)(d < 0 ? -d : d) < k.span;
}

// `near` of a draw's 24 bits from its output's high word h (the bits are its low 24, as `field`
// takes them): f within span of 2^23 is f - l < s for l = 2^23 - span + 1, s = 2 span - 1; h << 8
// is f 256 exactly (the 8 bits above shifted out), so with L and S those times 256 the test is
// (h << 8) - L < S, the CPU's own (`simd::Keys::term_passes`).
__device__ __forceinline__ bool near_hi(const Keys& k, u64 out) {
    // ((h << 8) - L) is ((h - L / 256) << 8) mod 2^32: the subtraction folds into the add of out's
    // high word
    u32 S = (2 * k.span - 1) << 8;
    return (((u32)(out >> 32) - ((1u << 23) - k.span + 1)) << 8) < S;
}

// A fork's random stepped and xored with octave 0's yo, one xor fewer than `stepp` then the xor:
// the step is linear over bits, so with h = b ^ a ^ yk0 its a-word gains yk0 ^ (yk0 << 21), which
// is yo0 (yk0 = (I + shl21)^-1 yo0), and its b-word rotl(yk0, 28), which yk1 = rotl(yk0, 28) ^ yo1
// turns into yo1. The queues keep this, octave 0's draw is its `outp`, octaves 1 and 2's `fieldd`.
__device__ __forceinline__ S stepp_yo(const Keys& k, S s) {
    u64 h = s.b ^ s.a ^ k.yk[0];
    S r;
    r.a = rotl(s.a, 49) ^ h ^ (h << 21);
    r.b = rotl(h, 28) ^ k.yk[1];
    return r;
}

// `field(k, f, i)` for i = 1, 2 from f's `stepp_yo` form fs: f ^ yo_i is fs ^ (yo_i ^ yo_0)
__device__ __forceinline__ u32 fieldd(const Keys& k, S fs, int i) {
    S s = {fs.a ^ k.yd[2 * (i - 1)], fs.b ^ k.yd[2 * (i - 1) + 1]};
    return (u32)(outp(s) >> 32) & 0xFFFFFFu;
}

// `filter_seeds`: the seeds of base..base + n whose score is below 0.038 into out (count), by
// the first term alone, then the second alone, then the whole score (`Config::score`'s order)
extern "C" __global__ void seeds(Keys k, i64 base, u64 n, i64* out, u32* count, u32 cap) {
    u64 stride = (u64)gridDim.x * blockDim.x;
    for (u64 i = blockIdx.x * (u64)blockDim.x + threadIdx.x; i < n; i += stride) {
        i64 seed = base + (i64)i;
        S nn = noise(k, seed);
        S s1 = stepp(nn);
        S fa = stepp(S{outp(nn), outp(s1)});
        u32 a0 = field(k, fa, 0);
        if (!near(k, a0)) continue;
        S s2 = stepp(s1);
        S fb = stepp(S{outp(s2), outp(stepp(s2))});
        u32 b0 = field(k, fb, 0);
        if (!near(k, b0)) continue;
        float s = __fmul_rn(0.35f, dist(a0));
        s = __fmaf_rn(0.35f, dist(b0), s);
        s = __fmaf_rn(0.11f, dist(field(k, fa, 1)), s);
        s = __fmaf_rn(0.11f, dist(field(k, fb, 1)), s);
        s = __fmaf_rn(0.04f, dist(field(k, fa, 2)), s);
        s = __fmaf_rn(0.04f, dist(field(k, fb, 2)), s);
        if (s < 0.038f) {
            u32 j = atomicAdd(count, 1u);
            if (j < cap) out[j] = seed;
        }
    }
}

#define FULL 0xffffffffu
#define QWARPS 4

// A warp's queues: the seeds past the first term (with the state after fork A's first draw and
// fork A stepped, in its `stepp_yo` form), and those past the second too (both forks' `stepp_yo`
// forms, both first fields). Each pass runs on 32 of them at a time, so that no lane idles
// through a pass most seeds never reach. The first takes two seeds a lane a step (`queue2`), so
// it holds up to 31 + 64.
struct Q1 {
    i64 seed[96];
    u64 s1a[96], s1b[96], faa[96], fab[96];
};
struct Q2 {
    i64 seed[64];
    u64 faa[64], fab[64], fba[64], fbb[64];
    u32 a0[64], b0[64];
};

// the lanes below this one, from the lane mask register (the compiler rebuilt (1 << lane) - 1
// at every queue store)
__device__ __forceinline__ u32 below(u32 lane) {
    u32 m;
    asm("mov.u32 %0, %%lanemask_lt;" : "=r"(m));
    return m;
}

// the whole score of Q2's entries [n - c, n), one a lane (lanes c.. idle)
__device__ __forceinline__ void pass3(const Keys& k, Q2& q, int n, int c, int lane, i64* out, u32* count, u32 cap) {
    if (lane < c) {
        int e = n - c + lane;
        S fa = {q.faa[e], q.fab[e]}, fb = {q.fba[e], q.fbb[e]};
        float s = __fmul_rn(0.35f, dist(q.a0[e]));
        s = __fmaf_rn(0.35f, dist(q.b0[e]), s);
        s = __fmaf_rn(0.11f, dist(fieldd(k, fa, 1)), s);
        s = __fmaf_rn(0.11f, dist(fieldd(k, fb, 1)), s);
        s = __fmaf_rn(0.04f, dist(fieldd(k, fa, 2)), s);
        s = __fmaf_rn(0.04f, dist(fieldd(k, fb, 2)), s);
        if (s < 0.038f) {
            u32 j = atomicAdd(count, 1u);
            if (j < cap) out[j] = q.seed[e];
        }
    }
}

// the second term of Q1's entries [n1 - c, n1), one a lane; those that pass onto Q2 (and Q2
// through `pass3` 32 at a time)
__device__ __forceinline__ void pass2(const Keys& k, Q1& q1, Q2& q2, int n1, int c, int& n2, int lane, i64* out, u32* count, u32 cap) {
    bool live = lane < c;
    int e = n1 - c + lane;
    S s1 = {0, 0}, fa = {0, 0};
    i64 seed = 0;
    if (live) {
        s1 = S{q1.s1a[e], q1.s1b[e]};
        fa = S{q1.faa[e], q1.fab[e]};
        seed = q1.seed[e];
    }
    S s2 = stepp(s1);
    S fb = stepp_yo(k, S{outp(s2), outp(stepp(s2))});
    u64 ob = outp(fb);
    bool p = live && near_hi(k, ob);
    u32 b0 = (u32)(ob >> 32) & 0xFFFFFFu;
    u32 m = __ballot_sync(FULL, p);
    __syncwarp();
    if (p) {
        int at = n2 + __popc(m & below(lane));
        q2.seed[at] = seed;
        q2.faa[at] = fa.a;
        q2.fab[at] = fa.b;
        q2.fba[at] = fb.a;
        q2.fbb[at] = fb.b;
        q2.a0[at] = (u32)(outp(fa) >> 32) & 0xFFFFFFu;
        q2.b0[at] = b0;
    }
    n2 += __popc(m);
    __syncwarp();
    if (n2 >= 32) {
        pass3(k, q2, n2, 32, lane, out, count, cap);
        n2 -= 32;
        __syncwarp();
    }
}

// a value the compiler takes as unknown (an empty asm): computed once a run, it stays in its
// register, where the compiler would otherwise rebuild it from the run's index each seed
__device__ __forceinline__ u64 opaque64(u64 x) {
    asm("" : "+l"(x));
    return x;
}
__device__ __forceinline__ u32 opaque32(u32 x) {
    asm("" : "+r"(x));
    return x;
}

// `mix13` after its first xorshift (`seeds_q` applies that a run at a time)
__device__ __forceinline__ u64 mix13_tail(u64 z) {
    z = z * 0xBF58476D1CE4E5B9ULL;
    z = (z ^ (z >> 27)) * 0x94D049BB133111EBULL;
    return z ^ (z >> 31);
}

// The first term of seed s0 + i of a run (s0 a multiple of 256), from the run's constants:
// lo = seed ^ SILVER is l0 ^ i for l0 = s0 ^ SILVER, so lo >> 30 is l0 >> 30 and the first mix13's
// lo ^ (lo >> 30) is z1h | (i ^ c1lo) (c1 = SILVER ^ (l0 >> 30), z1h = (s0 ^ c1) less its low
// byte); the second's lo + GOLDEN is pz + (i ^ SILVER's low byte) for pz = l0 less its low byte
// plus GOLDEN, whose bits past 29 are the run's k2 when pz and pz + 255 agree there. The run goes
// in the order of j = i ^ 9 (SILVER's low byte): the second input is pz + j, the first
// z1h | (j ^ c1x) for c1x = c1lo ^ 9.
struct P1 {
    bool p;
    // the random after fork A's first draw, and fork A stepped in its `stepp_yo` form
    S s1, fa;
};
__device__ __forceinline__ P1 first_run(const Keys& k, int j, u64 z1h, u32 c1x, u64 pz, u64 k2) {
    u64 z1 = z1h | (u64)((u32)j ^ c1x);
    u64 z2 = pz + (u64)(u32)j;
    S w = {mix13_tail(z1), mix13_tail(z2 ^ k2)};
    S nn = {outp(w) ^ k.cont0, outp(stepp(w)) ^ k.cont1};
    P1 r;
    r.s1 = stepp(nn);
    r.fa = stepp_yo(k, S{outp(nn), outp(r.s1)});
    r.p = near_hi(k, outp(r.fa));
    return r;
}

// two seeds a lane past the first term (a, then b) into the warp's first queue, then the queue
// through `pass2` 32 at a time: one sync and one check a pair of seeds
__device__ __forceinline__ void queue2(const Keys& k, Q1& q1, Q2& q2, int& n1, int& n2, int lane, const P1& a, i64 sa, const P1& b, i64 sb, i64* out, u32* count, u32 cap) {
    u32 ma = __ballot_sync(FULL, a.p), mb = __ballot_sync(FULL, b.p);
    int ca = __popc(ma);
    if (a.p) {
        int at = n1 + __popc(ma & below(lane));
        q1.seed[at] = sa;
        q1.s1a[at] = a.s1.a;
        q1.s1b[at] = a.s1.b;
        q1.faa[at] = a.fa.a;
        q1.fab[at] = a.fa.b;
    }
    if (b.p) {
        int at = n1 + ca + __popc(mb & below(lane));
        q1.seed[at] = sb;
        q1.s1a[at] = b.s1.a;
        q1.s1b[at] = b.s1.b;
        q1.faa[at] = b.fa.a;
        q1.fab[at] = b.fa.b;
    }
    n1 += ca + __popc(mb);
    __syncwarp();
    while (n1 >= 32) {
        pass2(k, q1, q2, n1, 32, n2, lane, out, count, cap);
        n1 -= 32;
        __syncwarp();
    }
}

// `seeds` over `runs` runs of 256 seeds from base (a multiple of 256), each lane its own runs,
// the passes compacted through the warp's queues
extern "C" __global__ void __launch_bounds__(QWARPS * 32) seeds_q(Keys k, i64 base, u64 runs, i64* out, u32* count, u32 cap) {
    __shared__ Q1 q1s[QWARPS];
    __shared__ Q2 q2s[QWARPS];
    int warp = threadIdx.x >> 5, lane = threadIdx.x & 31;
    Q1& q1 = q1s[warp];
    Q2& q2 = q2s[warp];
    int n1 = 0, n2 = 0;
    u64 lanes = (u64)gridDim.x * blockDim.x;
    u64 first = blockIdx.x * (u64)blockDim.x + threadIdx.x - lane;
    for (u64 r0 = first; r0 < runs; r0 += lanes) {
        u64 r = r0 + lane;
        bool valid = r < runs;
        i64 s0 = base + (i64)(r << 8);
        // the run's constants (`first_run`); a warp with a run past the end (one a launch) or one
        // whose pz and pz + 255 differ past bit 29 (about 1 run in 2^22) takes the loop below
        u64 l0 = (u64)s0 ^ SILVER;
        u64 c1 = SILVER ^ (l0 >> 30);
        u64 z1h = opaque64(((u64)s0 ^ c1) & ~255ULL);
        u32 c1lo = opaque32((u32)c1 & 255u);
        u64 pz = opaque64((l0 & ~255ULL) + GOLDEN);
        u64 k2 = opaque64(pz >> 30);
        if (__all_sync(FULL, valid && ((pz + 255) >> 30) == k2)) {
            const u32 c1x = opaque32(c1lo ^ (u32)(SILVER & 255));
            // the run's first seed kept in its register: the compiler otherwise rebuilt it from
            // the run's index at every queue store (seed s0 + i is s0 | (j ^ 9))
            const u64 s0k = opaque64((u64)s0);
            for (int j = 0; j < 256; j += 2) {
                P1 a = first_run(k, j, z1h, c1x, pz, k2);
                P1 b = first_run(k, j + 1, z1h, c1x, pz, k2);
                i64 sa = (i64)(s0k | (u64)(u32)(j ^ (int)(SILVER & 255)));
                i64 sb = (i64)(s0k | (u64)(u32)((j + 1) ^ (int)(SILVER & 255)));
                queue2(k, q1, q2, n1, n2, lane, a, sa, b, sb, out, count, cap);
            }
            continue;
        }
        for (int i = 0; i < 256; i++) {
            i64 seed = s0 + i;
            S nn = noise(k, seed);
            S s1 = stepp(nn);
            S fa = stepp_yo(k, S{outp(nn), outp(s1)});
            bool p = valid && near_hi(k, outp(fa));
            u32 m = __ballot_sync(FULL, p);
            if (p) {
                int at = n1 + __popc(m & below(lane));
                q1.seed[at] = seed;
                q1.s1a[at] = s1.a;
                q1.s1b[at] = s1.b;
                q1.faa[at] = fa.a;
                q1.fab[at] = fa.b;
            }
            n1 += __popc(m);
            __syncwarp();
            if (n1 >= 32) {
                pass2(k, q1, q2, n1, 32, n2, lane, out, count, cap);
                n1 -= 32;
                __syncwarp();
            }
        }
    }
    // what is left in the queues
    while (n1 > 0) {
        int c = n1 < 32 ? n1 : 32;
        pass2(k, q1, q2, n1, c, n2, lane, out, count, cap);
        n1 -= c;
        __syncwarp();
    }
    while (n2 > 0) {
        int c = n2 < 32 ? n2 : 32;
        pass3(k, q2, n2, c, lane, out, count, cap);
        n2 -= c;
        __syncwarp();
    }
}

// ---- Octave tables (`Tab::new`) ----

struct TabKeys {
    u64 cont0, cont1;
    // the octave's name hash
    u64 name0, name1;
    // which fork: 0 A, 1 B
    u32 fork, pad;
};

__device__ __forceinline__ u64 longp(S& r) {
    u64 v = outp(r);
    r = stepp(r);
    return v;
}

// `Rng::int`: Lemire's method on the low 32 bits
__device__ __forceinline__ u32 intp(S& r, u32 bound) {
    u64 b = bound;
    u64 m = (u64)(u32)longp(r) * b;
    if ((u32)m < bound) {
        u32 t = (0u - bound) % bound;
        while ((u32)m < t) m = (u64)(u32)longp(r) * b;
    }
    return (u32)(m >> 32);
}

// `Tab::new(forks(seed)[fork], name)` of each seed: its 256 permutation bytes and 3 offsets. The
// shuffle is in shared memory, each thread's 256 bytes 260 apart (so the lanes' p[j] fall in
// different banks); in local memory it waited on L2.
#define TABT 128
extern "C" __global__ void __launch_bounds__(TABT) tabs(TabKeys k, const i64* seeds, u32 n, unsigned char* p_out, float* o_out) {
    __shared__ __align__(16) unsigned char ps[TABT * 260 + 16];
    u32 i = blockIdx.x * blockDim.x + threadIdx.x;
    unsigned char* p = ps + threadIdx.x * 260;
    if (i < n) {
        i64 seed = seeds[i];
        u64 lo = (u64)seed ^ SILVER;
        S w = {mix13(lo), mix13(lo + GOLDEN)};
        S nn = {outp(w) ^ k.cont0, outp(stepp(w)) ^ k.cont1};
        if (k.fork) nn = stepp(stepp(nn));
        S r = {outp(nn) ^ k.name0, outp(stepp(nn)) ^ k.name1};
        for (int j = 0; j < 3; j++) o_out[3 * i + j] = __fmul_rn(__fmul_rn((float)(u32)(longp(r) >> 40), 5.9604645e-8f), 256.0f);
        for (int j = 0; j < 256; j += 4) *(u32*)(p + j) = (u32)j | (u32)(j + 1) << 8 | (u32)(j + 2) << 16 | (u32)(j + 3) << 24;
        for (int j = 0; j < 256; j++) {
            u32 x = j + intp(r, 256 - j);
            unsigned char a = p[j];
            p[j] = p[x];
            p[x] = a;
        }
    }
    __syncthreads();
    // the block's tables out 16 bytes a lane at a time (coalesced)
    u32 b0 = blockIdx.x * blockDim.x;
    u32 m = n > b0 ? (n - b0 < TABT ? n - b0 : TABT) : 0;
    for (u32 j = threadIdx.x; j < m * 64; j += TABT) {
        u32 t = j >> 6, w = j & 63;
        *(u32*)(p_out + 256 * (u64)(b0 + t) + 4 * w) = *(const u32*)(ps + t * 260 + 4 * w);
    }
}

// ---- filter_gradvecs_1 ----

#define CELL 512

// The centre's columns quantized for the scan: q = max(floor(2 c), -31) (c <= 0, the kernels
// are penalties), held as u = q + 31 in 0..31, so the four columns' u sum to at most 124 and four
// windows' sums fit one word without carries. Why the cut keeps every window the float gate
// keeps: floor(2 c) > 2 c - 1 and clamping only raises q, so the q sum exceeds 2 C - 4 for the
// real sum C of the four stored floats; the gate (((a + b) + d) + e) >= -12 rounds three times
// at magnitudes below 16, within 3 2^-20 of C, so C >= -12 - 3 2^-20 and the q sum > -28.00001,
// at least -28: the u sum is at least 96, and adding 32 sets the byte's top bit.
#ifndef QKEEP
#define QKEEP 0x20202020u
#endif
#define QTOP 0x80808080u

__device__ __forceinline__ u32 quant(float c) {
    int q = (int)floorf(__fmul_rn(c, 2.0f));
    q = q < -31 ? -31 : (q > 0 ? 0 : q);
    return (u32)(q + 31);
}

// The window (nx, nz)'s check as the CPU's: its centre (((a + b) + d) + e) at least -12, then all
// 12 columns (`scores`' order) above -18.5.
__device__ __forceinline__ bool window(const float (*c)[6][256], const unsigned short (*cxy)[264], int nx, int nz) {
    float gate = __fadd_rn(__fadd_rn(__fadd_rn(c[0][2][(cxy[0][nx + 2] + nz) & 255], c[0][3][(cxy[0][nx + 3] + nz) & 255]), c[1][2][(cxy[1][nx + 2] + nz) & 255]), c[1][3][(cxy[1][nx + 3] + nz) & 255]);
    if (!(gate >= -12.0f)) return false;
    float sum = 0.0f;
    for (int x = 0; x < 6; x++) {
        sum = __fadd_rn(sum, c[0][x][(cxy[0][nx + x] + nz) & 255]);
        sum = __fadd_rn(sum, c[1][x][(cxy[1][nx + x] + nz) & 255]);
    }
    return sum > -18.5f;
}

// One block per seed (grid-stride): octave -9 A's kernel column sums c[y][x][w] (the six
// corners p[w..w + 6], `Conv::set_scalar`'s order); the centre's four columns quantized four
// windows to a word (`quant`), in four copies shifted by 0..3 bytes so every word read is
// aligned; each word's four windows by the quantized cut, each lane noting the words it keeps
// (a bit each, no branch), then those words into a queue for the block and their windows checked
// as the CPU does (`window`) a thread each, the windows kept into out as (seed index, x, z).
#define GWARPS 8
// the block's queue of flagged words (`gv1`): past it, each lane checks its own
#ifndef GQ1
#define GQ1 1024
#endif
extern "C" __global__ void __launch_bounds__(GWARPS * 32) gv1(const unsigned char* p_all, const float* o_all, u32 n, const float* kern, int* out, u32* count, u32 cap, u32* stats) {
    __shared__ float c[2][6][256];
    __shared__ float kk[2 * 6 * 6 * 16];
    __shared__ u32 qb[4][4][128];
    __shared__ u32 ub[4][132];
    __shared__ unsigned char p[256];
    __shared__ unsigned short cxy[2][264];
    // per nx, the centre columns' word offsets into qb (copy off & 3, word off >> 2), 4 x 16 bits
    __shared__ uint2 wo[256];
    // the flagged words (nx | word << 8) and their count
    __shared__ unsigned short gq[GQ1];
    __shared__ u32 gn;
    int tid = threadIdx.x, warp = tid >> 5, lane = tid & 31;
    for (int j = tid; j < 2 * 6 * 6 * 16; j += GWARPS * 32) kk[j] = kern[j];
    for (u32 s = blockIdx.x; s < n; s += gridDim.x) {
        __syncthreads();
        p[tid] = p_all[256 * (u64)s + tid];
        if (tid == 0) gn = 0;
        float o0 = o_all[3 * s], o1 = o_all[3 * s + 1], o2 = o_all[3 * s + 2];
        __syncthreads();
        int ny = (int)o1;
        for (int x = tid; x < 262; x += GWARPS * 32) {
            int px = p[x & 255];
            cxy[0][x] = p[(px + ny) & 255];
            cxy[1][x] = p[(px + ny + 1) & 255];
        }
        {
            int w = tid;
            int h[6];
#pragma unroll
            for (int d = 0; d < 6; d++) h[d] = p[(w + d) & 255] & 15;
#pragma unroll
            for (int y = 0; y < 2; y++)
#pragma unroll
                for (int x = 0; x < 6; x++) {
                    float sum = 0.0f;
#pragma unroll
                    for (int d = 0; d < 6; d++) sum = __fadd_rn(sum, kk[((y * 6 + x) * 6 + d) * 16 + h[d]]);
                    c[y][x][w] = sum;
                }
        }
        __syncthreads();
        {
            int nx = tid;
            u32 off[4];
#pragma unroll
            for (int k = 0; k < 4; k++) {
                u32 o = cxy[k >> 1][nx + 2 + (k & 1)];
                off[k] = (u32)k * 512 + (o & 3) * 128 + (o >> 2);
            }
            wo[nx] = make_uint2(off[0] | off[1] << 16, off[2] | off[3] << 16);
        }
        // the centre columns (y, x) = (0, 2) (0, 3) (1, 2) (1, 3) quantized, byte w of column k
        // at ub[k] byte w (w up to 527, wrapping at 256)
        for (int k = 0; k < 4; k++)
            for (int m = tid; m < 132; m += GWARPS * 32) {
                const float* col = c[k >> 1][2 + (k & 1)];
                ub[k][m] = quant(col[(4 * m) & 255]) | quant(col[(4 * m + 1) & 255]) << 8 | quant(col[(4 * m + 2) & 255]) << 16 | quant(col[(4 * m + 3) & 255]) << 24;
            }
        __syncthreads();
        // copy r's word m: bytes 4 m + r .. 4 m + r + 3
        {
            int k = tid >> 6, m0 = (tid & 63) * 2;
            for (int m = m0; m < m0 + 2; m++) {
                u32 lo = ub[k][m], hi = ub[k][m + 1];
                qb[k][0][m] = lo;
                qb[k][1][m] = __funnelshift_r(lo, hi, 8);
                qb[k][2][m] = __funnelshift_r(lo, hi, 16);
                qb[k][3][m] = __funnelshift_r(lo, hi, 24);
            }
        }
        __syncthreads();
        const u32* qbw = &qb[0][0][0] + lane;
        // the lane's words the cut keeps: bit 2 it + h for its nx iteration it, half h
        u64 flags = 0;
#pragma unroll 4
        for (int it = 0; it < 256 / GWARPS; it++) {
            uint2 v = wo[warp + GWARPS * it];
            const u32 *w0 = qbw + (v.x & 0xffff), *w1 = qbw + (v.x >> 16), *w2 = qbw + (v.y & 0xffff), *w3 = qbw + (v.y >> 16);
            u32 m0 = (QKEEP + w0[0] + w1[0] + w2[0] + w3[0]) & QTOP;
            u32 m1 = (QKEEP + w0[32] + w1[32] + w2[32] + w3[32]) & QTOP;
            flags |= (u64)((m0 != 0) | (m1 != 0) << 1) << (2 * it);
        }
        if (stats) atomicAdd(&stats[0], (u32)__popcll(flags));
        int xc = (int)__fmul_rn(__fsub_rn(2.5f, o0), (float)CELL), zc = (int)__fmul_rn(__fsub_rn(2.5f, o2), (float)CELL);
        // the flagged words into the block's queue (a warp's offsets by its prefix sums, one
        // atomic a warp), then checked a thread each: a lane with several no longer holds up its
        // warp. Past GQ1 of them (about 1 seed in 800 at 512), each lane checks its own as below.
        u32 nf = __popcll(flags), incl = nf;
#pragma unroll
        for (int o = 1; o < 32; o <<= 1) {
            u32 t = __shfl_up_sync(FULL, incl, o);
            if (lane >= o) incl += t;
        }
        u32 wb = 0;
        if (lane == 31) wb = atomicAdd(&gn, incl);
        wb = __shfl_sync(FULL, wb, 31);
        u32 at = wb + incl - nf;
        for (u64 f = flags; f; f &= f - 1, at++)
            if (at < GQ1) {
                int b = __ffsll(f) - 1;
                gq[at] = (unsigned short)((warp + GWARPS * (b >> 1)) | ((lane + 32 * (b & 1)) << 8));
            }
        __syncthreads();
        u32 total = gn;
        if (total <= GQ1) {
            for (u32 j = tid; j < total; j += GWARPS * 32) {
                u32 e = gq[j];
                int nx = e & 255, word = e >> 8;
                uint2 v = wo[nx];
                const u32* qf = &qb[0][0][0] + word;
                u32 m = (QKEEP + qf[v.x & 0xffff] + qf[v.x >> 16] + qf[v.y & 0xffff] + qf[v.y >> 16]) & QTOP;
                for (u32 bits = ((m >> 7) & 1) | ((m >> 14) & 2) | ((m >> 21) & 4) | ((m >> 28) & 8); bits; bits &= bits - 1) {
                    int nz = 4 * word + __ffs(bits) - 1;
                    if (stats) atomicAdd(&stats[1], 1u);
                    if (window(c, cxy, nx, nz)) {
                        u32 jo = atomicAdd(count, 1u);
                        if (jo < cap) {
                            out[3 * jo] = (int)s;
                            out[3 * jo + 1] = xc + nx * CELL;
                            out[3 * jo + 2] = zc + nz * CELL;
                        }
                    }
                }
            }
            continue;
        }
        if (stats && tid == 0) atomicAdd(&stats[2], 1u);
        // past the queue: each lane its own flagged words, again for their four windows' bits,
        // those the cut keeps checked as the CPU
        while (flags) {
            int b = __ffsll(flags) - 1;
            flags &= flags - 1;
            int nx = warp + GWARPS * (b >> 1), half = b & 1;
            uint2 v = wo[nx];
            int sh = 32 * half;
            u32 m = (QKEEP + qbw[(v.x & 0xffff) + sh] + qbw[(v.x >> 16) + sh] + qbw[(v.y & 0xffff) + sh] + qbw[(v.y >> 16) + sh]) & QTOP;
            for (u32 bits = ((m >> 7) & 1) | ((m >> 14) & 2) | ((m >> 21) & 4) | ((m >> 28) & 8); bits; bits &= bits - 1) {
                int nz = 4 * (lane + sh) + __ffs(bits) - 1;
                if (stats) atomicAdd(&stats[1], 1u);
                if (window(c, cxy, nx, nz)) {
                    u32 j = atomicAdd(count, 1u);
                    if (j < cap) {
                        out[3 * j] = (int)s;
                        out[3 * j + 1] = xc + nx * CELL;
                        out[3 * j + 2] = zc + nz * CELL;
                    }
                }
            }
        }
    }
}

// ---- filter_2_01a / filter_2_01b (`count_01`) ----

// `smooth`: ((x x) x) ((x ((x 6) - 15)) + 10), each step rounded
__device__ __forceinline__ float smooth(float x) {
    return __fmul_rn(__fmul_rn(__fmul_rn(x, x), x), __fadd_rn(__fmul_rn(x, __fsub_rn(__fmul_rn(x, 6.0f), 15.0f)), 10.0f));
}

// `lerp`: fma(t, b - a, a)
__device__ __forceinline__ float lerpf(float t, float a, float b) { return __fmaf_rn(t, __fsub_rn(b, a), a); }

// `grad`: fma(x, g0, fma(y, g1, z g2))
__device__ __forceinline__ float gradf(const float4* g, u32 h, float x, float y, float z) {
    float4 v = g[h & 15];
    return __fmaf_rn(x, v.x, __fmaf_rn(y, v.y, __fmul_rn(z, v.z)));
}

// An octave of one sum for `count_01`: its table, input and value factors, the y data
struct Oct {
    const unsigned char* p;
    float o0, o2, fi, fv, ry, gy, sy;
    int iy;
};

// `Tab::cell`: the corners' hashes 000 100 010 110 001 101 011 111
__device__ __forceinline__ void cellf(const unsigned char* p, int x, int y, int z, u32 h[8]) {
    int p0 = p[x & 255], p1 = p[(x + 1) & 255];
    int p00 = p[(p0 + y) & 255], p01 = p[(p0 + y + 1) & 255], p10 = p[(p1 + y) & 255], p11 = p[(p1 + y + 1) & 255];
    h[0] = p[(p00 + z) & 255];
    h[1] = p[(p10 + z) & 255];
    h[2] = p[(p01 + z) & 255];
    h[3] = p[(p11 + z) & 255];
    h[4] = p[(p00 + z + 1) & 255];
    h[5] = p[(p10 + z + 1) & 255];
    h[6] = p[(p01 + z + 1) & 255];
    h[7] = p[(p11 + z + 1) & 255];
}

// `interp`, the y data (fy, fy - 1, smooth(fy)) and z data given
__device__ __forceinline__ float interpf(const float4* g, const u32 h[8], float fx, float fy, float gyv, float sy, float fz, float gzv, float sz) {
    float gx = __fsub_rn(fx, 1.0f);
    float n0 = gradf(g, h[0], fx, fy, fz), n1 = gradf(g, h[1], gx, fy, fz), n2 = gradf(g, h[2], fx, gyv, fz), n3 = gradf(g, h[3], gx, gyv, fz);
    float n4 = gradf(g, h[4], fx, fy, gzv), n5 = gradf(g, h[5], gx, fy, gzv), n6 = gradf(g, h[6], fx, gyv, gzv), n7 = gradf(g, h[7], gx, gyv, gzv);
    float sx = smooth(fx);
    return lerpf(sz, lerpf(sy, lerpf(sx, n0, n1), lerpf(sx, n2, n3)), lerpf(sy, lerpf(sx, n4, n5), lerpf(sx, n6, n7)));
}

// `interp` from the corners' gradients, the y data (fy, fy - 1, smooth(fy)) and z data given
__device__ __forceinline__ float interpg(const float4 G[8], float fx, float fy, float gyv, float sy, float fz, float gzv, float sz) {
    float gx = __fsub_rn(fx, 1.0f);
    #define GD(k, X, Y, Z) __fmaf_rn(X, G[k].x, __fmaf_rn(Y, G[k].y, __fmul_rn(Z, G[k].z)))
    float n0 = GD(0, fx, fy, fz), n1 = GD(1, gx, fy, fz), n2 = GD(2, fx, gyv, fz), n3 = GD(3, gx, gyv, fz);
    float n4 = GD(4, fx, fy, gzv), n5 = GD(5, gx, fy, gzv), n6 = GD(6, fx, gyv, gzv), n7 = GD(7, gx, gyv, gzv);
    #undef GD
    float sx = smooth(fx);
    return lerpf(sz, lerpf(sy, lerpf(sx, n0, n1), lerpf(sx, n2, n3)), lerpf(sy, lerpf(sx, n4, n5), lerpf(sx, n6, n7)));
}

// `grad` without the table: every GRAD vector has two components +-1 and one 0, so
// fma(x, g0, fma(y, g1, z g2)) is the one rounded sum of the two signed coordinates (the inner
// steps are exact; zeros' signs aside, which no later value or comparison sees). Which two and
// their signs are Perlin's improved-noise rule: u = h < 8 ? x : y, v = h < 4 ? y : (h == 12 or
// 14 ? x : z), u negated by bit 0, v by bit 1 (`gpu_grads_are_the_tables` in the host checks all
// 16 against GRAD).
__device__ __forceinline__ float gradh(u32 h, float x, float y, float z) {
    h &= 15;
    float u = h < 8 ? x : y;
    float v = h < 4 ? y : ((h == 12 || h == 14) ? x : z);
    return __fadd_rn((h & 1) ? -u : u, (h & 2) ? -v : v);
}

// `interp` from the corners' hashes (8 bytes in two words)
__device__ __forceinline__ float interph(u32 ha, u32 hb, float fx, float fy, float gyv, float sy, float fz, float gzv, float sz) {
    float gx = __fsub_rn(fx, 1.0f);
    float n0 = gradh(ha, fx, fy, fz), n1 = gradh(ha >> 8, gx, fy, fz), n2 = gradh(ha >> 16, fx, gyv, fz), n3 = gradh(ha >> 24, gx, gyv, fz);
    float n4 = gradh(hb, fx, fy, gzv), n5 = gradh(hb >> 8, gx, fy, gzv), n6 = gradh(hb >> 16, fx, gyv, gzv), n7 = gradh(hb >> 24, gx, gyv, gzv);
    float sx = smooth(fx);
    return lerpf(sz, lerpf(sy, lerpf(sx, n0, n1), lerpf(sx, n2, n3)), lerpf(sy, lerpf(sx, n4, n5), lerpf(sx, n6, n7)));
}

// A cell's corners for a row: `grad`'s inner step fma(y, g1, z g2) per corner (it depends on the
// row and cell, not on x) and g0, so that a sample's corner is the outer step fma(x, g0, A)
// alone: the same two operations as `grad`. Corner k: x offset bit 0, y bit 1, z bit 2.
__device__ __forceinline__ void cornersf(const unsigned char* p, const float4* gt, int ix, int iy, int iz, float fy, float gyv, float fz, float gzv, float A[8], float g0[8]) {
    u32 h[8];
    cellf(p, ix, iy, iz, h);
#pragma unroll
    for (int k = 0; k < 8; k++) {
        float4 g = gt[h[k] & 15];
        A[k] = __fmaf_rn((k & 2) ? gyv : fy, g.y, __fmul_rn((k & 4) ? gzv : fz, g.z));
        g0[k] = g.x;
    }
}

// `interp` at x fraction fx from a cell's `cornersf`
__device__ __forceinline__ float interpc(const float A[8], const float g0[8], float fx, float sy, float sz) {
    float gx = __fsub_rn(fx, 1.0f);
    float n[8];
#pragma unroll
    for (int k = 0; k < 8; k++) n[k] = __fmaf_rn((k & 1) ? gx : fx, g0[k], A[k]);
    float sx = smooth(fx);
    return lerpf(sz, lerpf(sy, lerpf(sx, n[0], n[1]), lerpf(sx, n[2], n[3])), lerpf(sy, lerpf(sx, n[4], n[5]), lerpf(sx, n[6], n[7])));
}

// one lane's count of its 8 samples (row j, columns 8 h .. 8 h + 7) below -0.55: both octaves
// a sample at a time, each octave's cell corners (`cornersf`) once for the samples in it
__device__ __forceinline__ u32 count8(const float4* gt, const Oct& a, const Oct& b, int x, int z, int j, int h8) {
    float zw = (float)(z + j * 128 - 960);
    float zca = __fmaf_rn(zw, a.fi, a.o2), zcb = __fmaf_rn(zw, b.fi, b.o2);
    int iza = (int)floorf(zca), izb = (int)floorf(zcb);
    float rza = __fsub_rn(zca, (float)iza), rzb = __fsub_rn(zcb, (float)izb);
    float gza = __fsub_rn(rza, 1.0f), gzb = __fsub_rn(rzb, 1.0f), sza = smooth(rza), szb = smooth(rzb);
    int cxa = 0x7fffffff, cxb = 0x7fffffff;
    float Aa[8], ga[8], Ab[8], gb[8];
    u32 k = 0;
#pragma unroll 1
    for (int i = 0; i < 8; i++) {
        float xw = (float)(x + (h8 + i) * 128 - 960);
        float xca = __fmaf_rn(xw, a.fi, a.o0), xcb = __fmaf_rn(xw, b.fi, b.o0);
        int ixa = (int)floorf(xca), ixb = (int)floorf(xcb);
        if (ixa != cxa) {
            cornersf(a.p, gt, ixa, a.iy, iza, a.ry, a.gy, rza, gza, Aa, ga);
            cxa = ixa;
        }
        if (ixb != cxb) {
            cornersf(b.p, gt, ixb, b.iy, izb, b.ry, b.gy, rzb, gzb, Ab, gb);
            cxb = ixb;
        }
        float na = interpc(Aa, ga, __fsub_rn(xca, (float)ixa), a.sy, sza);
        float nb = interpc(Ab, gb, __fsub_rn(xcb, (float)ixb), b.sy, szb);
        k += __fmaf_rn(nb, b.fv, __fmul_rn(na, a.fv)) < -0.55f;
    }
    return k;
}

// the 16 hashes' `gradh` at (x, y, z) = (0.75, -0.3125, 0.4375) and (-0.1, 0.7, -0.9) into out
// (the host checks them against GRAD's fma steps)
extern "C" __global__ void grads(float* out) {
    int h = threadIdx.x;
    if (h < 16) {
        out[2 * h] = gradh(h, 0.75f, -0.3125f, 0.4375f);
        out[2 * h + 1] = gradh(h, -0.1f, 0.7f, -0.9f);
    }
}

__device__ __forceinline__ Oct octf(const unsigned char* p, const float* o, float fi, float fv) {
    Oct r;
    r.p = p;
    r.o0 = o[0];
    r.o2 = o[2];
    r.fi = fi;
    r.fv = fv;
    float yf = floorf(o[1]);
    r.iy = (int)yf;
    r.ry = __fsub_rn(o[1], (float)r.iy);
    r.gy = __fsub_rn(r.ry, 1.0f);
    r.sy = smooth(r.ry);
    return r;
}

// One warp per window (seed index, x, z) of `win`: `count_01` of the seed's octave tables
// (p0, o0: -9; p1, o1: -8; both by seed index), factors f = [fi0, fv0, fi1, fv1]; those with at
// least `min` samples below -0.55 into out.
#define CWARPS 8
#ifndef CBLOCKS
#define CBLOCKS 3
#endif
extern "C" __global__ void __launch_bounds__(CWARPS * 32, CBLOCKS) count01(const int* win, u32 n, const unsigned char* p0all, const float* o0all, const unsigned char* p1all, const float* o1all, float fi0, float fv0, float fi1, float fv1, u32 min, int* out, u32* count, u32 cap) {
    __shared__ float4 g[16];
    __shared__ unsigned char ps[CWARPS][2][256];
    int warp = threadIdx.x >> 5, lane = threadIdx.x & 31;
    if (threadIdx.x < 16) {
        const float G[16][3] = {{1, 1, 0}, {-1, 1, 0}, {1, -1, 0}, {-1, -1, 0}, {1, 0, 1}, {-1, 0, 1}, {1, 0, -1}, {-1, 0, -1}, {0, 1, 1}, {0, -1, 1}, {0, 1, -1}, {0, -1, -1}, {1, 1, 0}, {0, -1, 1}, {-1, 1, 0}, {0, -1, -1}};
        g[threadIdx.x] = make_float4(G[threadIdx.x][0], G[threadIdx.x][1], G[threadIdx.x][2], 0.0f);
    }
    __syncthreads();
    for (u32 wi = blockIdx.x * CWARPS + warp; wi < n; wi += gridDim.x * CWARPS) {
        int s = win[3 * wi], x = win[3 * wi + 1], z = win[3 * wi + 2];
        __syncwarp();
        ((uint2*)ps[warp][0])[lane] = ((const uint2*)(p0all + 256 * (u64)s))[lane];
        ((uint2*)ps[warp][1])[lane] = ((const uint2*)(p1all + 256 * (u64)s))[lane];
        __syncwarp();
        Oct a = octf(ps[warp][0], o0all + 3 * s, fi0, fv0), b = octf(ps[warp][1], o1all + 3 * s, fi1, fv1);
        u32 k = count8(g, a, b, x, z, lane >> 1, (lane & 1) * 8);
        k = __reduce_add_sync(FULL, k);
        if (lane == 0 && k >= min) {
            u32 at = atomicAdd(count, 1u);
            if (at < cap) {
                out[3 * at] = s;
                out[3 * at + 1] = x;
                out[3 * at + 2] = z;
            }
        }
    }
}

// ---- count_01_most: `simd::Cols` on the GPU ----

// `count_01_most`'s cut: at or past it, a sample's column value says the exact one is not below
// -0.55 (the proof is `count_01_most`'s: the same operations, 62 units of 2^-24 at most apart).
#define MAYBE (-0.55f + 1.0f / 65536.0f)

// One octave's columns for a lane: its sample's x data (lattice column lo of the window's first
// sample's, its fraction, smoothstep, fraction - 1) and its own column's y prefixes (column i).
struct ColLane {
    const unsigned char* p;
    float fi, o2, sy, ry, ryg;
    int lo, pre0, pre1;
    float fx, gx, sx;
    // the octave's gradient offsets into g, 16 (p & 15), its table twice (`levelc`)
    const unsigned char* gt;
};

// `Cols::level`: column (pre0, pre1)'s sums over y at lattice row z: g_x, g_z, g_y d_y, for zz = z
// mod 256 (0..256): with the table twice pre + zz needs no wrap, and its entry is g's offset
__device__ __forceinline__ void levelc(const float4* g, const ColLane& c, int zz, float out[3]) {
    const char* gb = (const char*)g;
    float4 a = *(const float4*)(gb + c.gt[c.pre0 + zz]), b = *(const float4*)(gb + c.gt[c.pre1 + zz]);
    out[0] = lerpf(c.sy, a.x, b.x);
    out[1] = lerpf(c.sy, a.z, b.z);
    out[2] = lerpf(c.sy, __fmul_rn(a.y, c.ry), __fmul_rn(b.y, c.ryg));
}

// The lane's octave data for the window at x (`Cols::new`): false if the 16 samples span more
// than 15 columns
__device__ __forceinline__ bool colnew(const unsigned char* p, const float* o, float fi, int x, int i, ColLane& c) {
    c.p = p;
    c.fi = fi;
    c.o2 = o[2];
    int iy = (int)floorf(o[1]);
    c.ry = __fsub_rn(o[1], (float)iy);
    c.ryg = __fsub_rn(c.ry, 1.0f);
    c.sy = smooth(c.ry);
    float xv = __fmaf_rn((float)(x - 960 + 128 * i), fi, o[0]);
    float xf = floorf(xv);
    int ix = (int)xf;
    c.fx = __fsub_rn(xv, xf);
    c.gx = __fsub_rn(c.fx, 1.0f);
    c.sx = smooth(c.fx);
    int ix0 = __shfl_sync(FULL, ix, 0);
    c.lo = ix - ix0;
    int px = p[(ix0 + i) & 255];
    c.pre0 = p[(px + iy) & 255];
    c.pre1 = p[(px + iy + 1) & 255];
    return __reduce_max_sync(FULL, (u32)c.lo) <= 14;
}

// One row of one octave for a lane (`Cols::row_at`) from its row's z data zd = (rz, gz, sz, iz):
// the column levels at iz and iz + 1 (`lv`, kept from the lane's previous row `pz` when they
// overlap), this lane's column's P and Q, and its sample's value from columns lo and lo + 1
// (shuffled in its half).
__device__ __forceinline__ float colrow_z(const float4* g, const ColLane& c, float lv[2][3], int& pz, bool first, float4 zd, int half) {
    float rz = zd.x, gz = zd.y, sz = zd.z;
    int iz = __float_as_int(zd.w), zz = iz & 255;
    if (first || iz != pz + 1) {
        if (first || iz != pz) levelc(g, c, zz, lv[0]);
    } else {
        lv[0][0] = lv[1][0];
        lv[0][1] = lv[1][1];
        lv[0][2] = lv[1][2];
    }
    if (first || iz != pz) levelc(g, c, zz + 1, lv[1]);
    pz = iz;
    float pp = lerpf(sz, lv[0][0], lv[1][0]);
    float q0 = __fmaf_rn(lv[0][1], rz, lv[0][2]);
    float q1 = __fmaf_rn(lv[1][1], gz, lv[1][2]);
    float q = lerpf(sz, q0, q1);
    int a = half + c.lo, b = (half + c.lo + 1) & 31;
    float pl = __shfl_sync(FULL, pp, a), ql = __shfl_sync(FULL, q, a);
    float ph = __shfl_sync(FULL, pp, b), qh = __shfl_sync(FULL, q, b);
    float l0 = __fmaf_rn(c.fx, pl, ql), l1 = __fmaf_rn(c.gx, ph, qh);
    return lerpf(c.sx, l0, l1);
}

// a row's z data (`colrow_z`) at zw (noise coordinates) for the octave of `c`
__device__ __forceinline__ float4 zdata(const ColLane& c, float zw) {
    float zc = __fmaf_rn(zw, c.fi, c.o2);
    float zf = floorf(zc);
    int iz = (int)zf;
    float rz = __fsub_rn(zc, zf);
    return make_float4(rz, __fsub_rn(rz, 1.0f), smooth(rz), __int_as_float(iz));
}

// One warp per window (seed index, x, z) of `win`: an upper bound on `count_01` by `Cols`
// (`count_01_most`), and for the windows it cannot reject the exact count (`count8`); those
// with at least `min` into out. Lane (i, h): sample column i, rows 8 h .. 8 h + 7; its own lattice
// column i's sums for its row, which the lanes of its half read by shuffles; the rows' z data,
// the same for all 16 lanes of a half, computed once a window (a lane each).
#ifndef C2BLOCKS
#define C2BLOCKS 4
#endif
extern "C" __global__ void __launch_bounds__(CWARPS * 32, C2BLOCKS) count01c(const int* win, u32 n, const unsigned char* p0all, const float* o0all, const unsigned char* p1all, const float* o1all, float fi0, float fv0, float fi1, float fv1, u32 min, int* out, u32* count, u32 cap) {
    __shared__ float4 g[16];
    __shared__ unsigned char ps[CWARPS][2][256];
    // the window's rows' z data (`zdata`), octave A then B, rows 0..15
    __shared__ float4 zds[CWARPS][2][16];
    // the octaves' gradient offsets, 16 (p & 15), each table twice (`levelc`)
    __shared__ __align__(8) unsigned char gts[CWARPS][2][512];
    int warp = threadIdx.x >> 5, lane = threadIdx.x & 31;
    if (threadIdx.x < 16) {
        const float G[16][3] = {{1, 1, 0}, {-1, 1, 0}, {1, -1, 0}, {-1, -1, 0}, {1, 0, 1}, {-1, 0, 1}, {1, 0, -1}, {-1, 0, -1}, {0, 1, 1}, {0, -1, 1}, {0, 1, -1}, {0, -1, -1}, {1, 1, 0}, {0, -1, 1}, {-1, 1, 0}, {0, -1, -1}};
        g[threadIdx.x] = make_float4(G[threadIdx.x][0], G[threadIdx.x][1], G[threadIdx.x][2], 0.0f);
    }
    __syncthreads();
    int i = lane & 15, h = lane >> 4, half = lane & 16;
    for (u32 wi = blockIdx.x * CWARPS + warp; wi < n; wi += gridDim.x * CWARPS) {
        int s = win[3 * wi], x = win[3 * wi + 1], z = win[3 * wi + 2];
        __syncwarp();
        {
            uint2 pa = ((const uint2*)(p0all + 256 * (u64)s))[lane], pb = ((const uint2*)(p1all + 256 * (u64)s))[lane];
            ((uint2*)ps[warp][0])[lane] = pa;
            ((uint2*)ps[warp][1])[lane] = pb;
            uint2 ta = make_uint2((pa.x & 0x0f0f0f0fu) << 4, (pa.y & 0x0f0f0f0fu) << 4), tb = make_uint2((pb.x & 0x0f0f0f0fu) << 4, (pb.y & 0x0f0f0f0fu) << 4);
            ((uint2*)gts[warp][0])[lane] = ta;
            ((uint2*)gts[warp][0])[lane + 32] = ta;
            ((uint2*)gts[warp][1])[lane] = tb;
            ((uint2*)gts[warp][1])[lane + 32] = tb;
        }
        __syncwarp();
        ColLane ca, cb;
        bool ok = colnew(ps[warp][0], o0all + 3 * s, fi0, x, i, ca);
        ok &= colnew(ps[warp][1], o1all + 3 * s, fi1, x, i, cb);
        ca.gt = gts[warp][0];
        cb.gt = gts[warp][1];
        u32 hi = 256;
        if (ok) {
            float la[2][3], lb[2][3];
            int pza = 0, pzb = 0;
            u32 k = 0;
            zds[warp][lane >> 4][lane & 15] = zdata(lane < 16 ? ca : cb, (float)(z - 960 + 128 * (lane & 15)));
            __syncwarp();
            for (int m = 0; m < 8; m++) {
                // half h: rows 8 h .. 8 h + 7, consecutive, so a lane's lattice row moves every
                // few rows and both halves (2 or 4 lattice rows apart for A's factors 2^-9 and
                // 2^-8) move on the same ones: the level updates are warp-uniform
                float va = colrow_z(g, ca, la, pza, m == 0, zds[warp][0][8 * h + m], half);
                float vb = colrow_z(g, cb, lb, pzb, m == 0, zds[warp][1][8 * h + m], half);
                k += __fmaf_rn(vb, fv1, __fmul_rn(va, fv0)) < MAYBE;
            }
            hi = __reduce_add_sync(FULL, k);
        }
        // what the bound cannot reject, for the exact count (`count01`)
        if (lane == 0 && hi >= min) {
            u32 at = atomicAdd(count, 1u);
            if (at < cap) {
                out[3 * at] = s;
                out[3 * at + 1] = x;
                out[3 * at + 2] = z;
            }
        }
    }
}

// ---- filter_gradvecs_2 ----

// One block per A window (seed index, x, z) of `win`: octave -9 B's kernel column sums (as gv1's,
// kernel B), then its window at each of the 115 x 115 places where A's lattice (256 cells of 512)
// repeats around (x, z), `gradvecs2_scalar`'s arithmetic: the centre at least -13.5, all 12 above
// -20; the place (seed index, x, z) into out.
#define V2W 115
#define V2HALF 57
#define V2PERIOD (512 * 256)
extern "C" __global__ void __launch_bounds__(256) gv2(const int* win, u32 n, const unsigned char* p_all, const float* o_all, const float* kern, float ifb, int* out, u32* count, u32 cap) {
    __shared__ float c[2][6][256];
    __shared__ float kk[2 * 6 * 6 * 16];
    __shared__ unsigned char p[256];
    __shared__ unsigned short hs[V2W][12];
    __shared__ int nzs[V2W];
    int tid = threadIdx.x;
    for (int j = tid; j < 2 * 6 * 6 * 16; j += 256) kk[j] = kern[j];
    for (u32 wi = blockIdx.x; wi < n; wi += gridDim.x) {
        int s = win[3 * wi], x = win[3 * wi + 1], z = win[3 * wi + 2];
        __syncthreads();
        p[tid] = p_all[256 * (u64)s + tid];
        float o0 = o_all[3 * s], o1 = o_all[3 * s + 1], o2 = o_all[3 * s + 2];
        __syncthreads();
        {
            int w = tid;
            int h[6];
            for (int d = 0; d < 6; d++) h[d] = p[(w + d) & 255] & 15;
            for (int y = 0; y < 2; y++)
                for (int i = 0; i < 6; i++) {
                    float sum = 0.0f;
                    for (int d = 0; d < 6; d++) sum = __fadd_rn(sum, kk[((y * 6 + i) * 6 + d) * 16 + h[d]]);
                    c[y][i][w] = sum;
                }
        }
        int ny = (int)o1;
        if (tid < V2W) {
            int xx = x + (tid - V2HALF) * V2PERIOD;
            int nx = (int)floorf(__fsub_rn(__fmaf_rn((float)xx, ifb, o0), 2.0f));
            for (int y = 0; y < 2; y++)
                for (int i = 0; i < 6; i++) hs[tid][6 * y + i] = p[(p[(nx + i) & 255] + ny + y) & 255];
            int zz = z + (tid - V2HALF) * V2PERIOD;
            nzs[tid] = (int)floorf(__fsub_rn(__fmaf_rn((float)zz, ifb, o2), 2.0f)) & 255;
        }
        __syncthreads();
        for (int k = tid; k < V2W * V2W; k += 256) {
            int tx = k / V2W, tz = k - tx * V2W;
            int nz = nzs[tz];
            const unsigned short* h = hs[tx];
            float gate = __fadd_rn(__fadd_rn(__fadd_rn(c[0][2][(h[2] + nz) & 255], c[0][3][(h[3] + nz) & 255]), c[1][2][(h[8] + nz) & 255]), c[1][3][(h[9] + nz) & 255]);
            if (gate >= -13.5f) {
                float sum = 0.0f;
                for (int i = 0; i < 6; i++) {
                    sum = __fadd_rn(sum, c[0][i][(h[i] + nz) & 255]);
                    sum = __fadd_rn(sum, c[1][i][(h[6 + i] + nz) & 255]);
                }
                if (sum > -20.0f) {
                    u32 at = atomicAdd(count, 1u);
                    if (at < cap) {
                        out[3 * at] = s;
                        out[3 * at + 1] = x + (tx - V2HALF) * V2PERIOD;
                        out[3 * at + 2] = z + (tz - V2HALF) * V2PERIOD;
                    }
                }
            }
        }
    }
}

// ---- filter_2a .. filter_2d (`count_2_scalar`) ----

// `Tab::sample(x, 0, z)` of the table p/o: (x + o0, 0 + o1, z + o2), floors, `interp`
__device__ __forceinline__ float sample2(const float4* g, const unsigned char* p, const float* o, float x, float z) {
    float xs = __fadd_rn(x, o[0]), ys = __fadd_rn(0.0f, o[1]), zs = __fadd_rn(z, o[2]);
    int ix = (int)floorf(xs), iy = (int)floorf(ys), iz = (int)floorf(zs);
    float fx = __fsub_rn(xs, (float)ix), fy = __fsub_rn(ys, (float)iy), fz = __fsub_rn(zs, (float)iz);
    float A[8], g0[8];
    cornersf(p, g, ix, iy, iz, fy, __fsub_rn(fy, 1.0f), fz, __fsub_rn(fz, 1.0f), A, g0);
    return interpc(A, g0, fx, smooth(fy), smooth(fz));
}

// One warp per input (seed index, x, z) of `win`: `count_2_scalar` of the seed's first `layers`
// tables (layer l: octave l / 2, fork l % 2; `tabs` has 18 a seed, 256 + 12 bytes each, as
// `p` 256 bytes then o 3 floats), the grid `side` x `side` samples `step` apart around (x, z):
// v the layers' fma(sample, value factor, v) in order, counted below -1.05, offsets summed; at
// least `min`: the input (moved to the mean offset if `center`) into out.
struct Grid2 {
    // per layer: the input factor; per octave: the value factor
    float inp[18], val[9];
    int layers, side, step, min, center;
};
#define G2WARPS 8
extern "C" __global__ void __launch_bounds__(G2WARPS * 32) count2(Grid2 gr, const int* win, u32 n, const unsigned char* tabs, int* out, u32* count, u32 cap) {
    __shared__ float4 g[16];
    __shared__ __align__(16) unsigned char tp[G2WARPS][18][256];
    __shared__ float to[G2WARPS][18][3];
    int warp = threadIdx.x >> 5, lane = threadIdx.x & 31;
    if (threadIdx.x < 16) {
        const float G[16][3] = {{1, 1, 0}, {-1, 1, 0}, {1, -1, 0}, {-1, -1, 0}, {1, 0, 1}, {-1, 0, 1}, {1, 0, -1}, {-1, 0, -1}, {0, 1, 1}, {0, -1, 1}, {0, 1, -1}, {0, -1, -1}, {1, 1, 0}, {0, -1, 1}, {-1, 1, 0}, {0, -1, -1}};
        g[threadIdx.x] = make_float4(G[threadIdx.x][0], G[threadIdx.x][1], G[threadIdx.x][2], 0.0f);
    }
    __syncthreads();
    for (u32 wi = blockIdx.x * G2WARPS + warp; wi < n; wi += gridDim.x * G2WARPS) {
        int s = win[3 * wi], x = win[3 * wi + 1], z = win[3 * wi + 2];
        __syncwarp();
        const unsigned char* src = tabs + (u64)s * 18 * 268;
        for (int l = 0; l < gr.layers; l++) {
            for (int j = lane; j < 64; j += 32) ((u32*)tp[warp][l])[j] = ((const u32*)(src + 268 * l))[j];
            if (lane < 3) to[warp][l][lane] = ((const float*)(src + 268 * l + 256))[lane];
        }
        __syncwarp();
        int off = -(gr.step * (gr.side - 1) / 2);
        int k = 0, dx = 0, dz = 0;
        for (int q = lane; q < gr.side * gr.side; q += 32) {
            int j = q / gr.side, i = q - j * gr.side;
            int zs = z + j * gr.step + off, xs = x + i * gr.step + off;
            float v = 0.0f;
            for (int l = 0; l < gr.layers; l++) {
                float inp = gr.inp[l];
                v = __fmaf_rn(sample2(g, tp[warp][l], to[warp][l], __fmul_rn((float)xs, inp), __fmul_rn((float)zs, inp)), gr.val[l / 2], v);
            }
            if (v < -1.05f) {
                k++;
                dx += xs - x;
                dz += zs - z;
            }
        }
        k = __reduce_add_sync(FULL, k);
        dx = __reduce_add_sync(FULL, dx);
        dz = __reduce_add_sync(FULL, dz);
        if (lane == 0 && k >= gr.min) {
            u32 at = atomicAdd(count, 1u);
            if (at < cap) {
                out[3 * at] = s;
                out[3 * at + 1] = gr.center ? x + dx / k : x;
                out[3 * at + 2] = gr.center ? z + dz / k : z;
            }
        }
    }
}

// All 18 octave tables of each seed (layer l: octave l / 2, fork l % 2), 268 bytes each: p, o
struct TabKeys18 {
    u64 cont0, cont1;
    u64 names[18];
};
extern "C" __global__ void __launch_bounds__(TABT) tabs18(TabKeys18 k, const i64* seeds, u32 n, unsigned char* out) {
    __shared__ __align__(16) unsigned char ps[TABT * 260 + 16];
    u32 i = blockIdx.x * blockDim.x + threadIdx.x;
    unsigned char* p = ps + threadIdx.x * 260;
    S fk[2] = {{0, 0}, {0, 0}};
    if (i < n) {
        i64 seed = seeds[i];
        u64 lo = (u64)seed ^ SILVER;
        S w = {mix13(lo), mix13(lo + GOLDEN)};
        S nn = {outp(w) ^ k.cont0, outp(stepp(w)) ^ k.cont1};
        S n2 = stepp(stepp(nn));
        fk[0] = S{outp(nn), outp(stepp(nn))};
        fk[1] = S{outp(n2), outp(stepp(n2))};
    }
    for (int l = 0; l < 18; l++) {
        __syncthreads();
        if (i < n) {
            S r = {fk[l & 1].a ^ k.names[2 * (l >> 1)], fk[l & 1].b ^ k.names[2 * (l >> 1) + 1]};
            float* o = (float*)(out + ((u64)i * 18 + l) * 268 + 256);
            for (int j = 0; j < 3; j++) o[j] = __fmul_rn(__fmul_rn((float)(u32)(longp(r) >> 40), 5.9604645e-8f), 256.0f);
            for (int j = 0; j < 256; j += 4) *(u32*)(p + j) = (u32)j | (u32)(j + 1) << 8 | (u32)(j + 2) << 16 | (u32)(j + 3) << 24;
            for (int j = 0; j < 256; j++) {
                u32 x = j + intp(r, 256 - j);
                unsigned char a = p[j];
                p[j] = p[x];
                p[x] = a;
            }
        }
        __syncthreads();
        u32 b0 = blockIdx.x * blockDim.x;
        u32 m = n > b0 ? (n - b0 < TABT ? n - b0 : TABT) : 0;
        for (u32 j = threadIdx.x; j < m * 64; j += TABT) {
            u32 t = j >> 6, w = j & 63;
            *(u32*)(out + ((u64)(b0 + t) * 18 + l) * 268 + 4 * w) = *(const u32*)(ps + t * 260 + 4 * w);
        }
    }
}
