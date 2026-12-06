//! COMMISSION's pipeline on an NVIDIA GPU (`mushroom::commission`'s stages as CUDA kernels in
//! `gpu.cu`, compiled at run time by NVRTC and driven through the CUDA driver API; both libraries
//! are opened with `dlopen`, so the crate keeps nothing but std and builds without CUDA). Each
//! kernel keeps exactly what its CPU stage keeps: integer stages the same integers, float stages
//! the same IEEE operations in the same order (`__fmul_rn`, `__fmaf_rn`, no contraction).

use std::ffi::{c_char, c_int, c_void, CStr, CString};

unsafe extern "C" {
    fn dlopen(filename: *const c_char, flag: c_int) -> *mut c_void;
    fn dlsym(handle: *mut c_void, symbol: *const c_char) -> *mut c_void;
    fn dlerror() -> *const c_char;
}

const RTLD_NOW: c_int = 2;
const RTLD_GLOBAL: c_int = 0x100;

/// A kernel's arguments: the addresses of the values given (kept alive by the caller).
macro_rules! args {
    ($($v:expr),*) => { [$(&mut $v as *mut _ as *mut c_void),*] };
}

/// The kernels' source.
const SOURCE: &str = include_str!("gpu.cu");

type CuResult = c_int;

/// A library opened with `dlopen` and the functions taken from it.
struct Lib(*mut c_void);

impl Lib {
    fn open(names: &[&str]) -> Result<Lib, String> {
        for name in names {
            let c = CString::new(*name).unwrap();
            let h = unsafe { dlopen(c.as_ptr(), RTLD_NOW) };
            if !h.is_null() {
                return Ok(Lib(h));
            }
        }
        Err(format!("dlopen {names:?}: {}", unsafe { CStr::from_ptr(dlerror()) }.to_string_lossy()))
    }

    /// The function `name` as the function pointer type `F`.
    fn get<F: Copy>(&self, name: &str) -> Result<F, String> {
        let c = CString::new(name).unwrap();
        let p = unsafe { dlsym(self.0, c.as_ptr()) };
        if p.is_null() {
            return Err(format!("dlsym {name}"));
        }
        assert_eq!(std::mem::size_of::<F>(), std::mem::size_of::<*mut c_void>());
        Ok(unsafe { std::mem::transmute_copy(&p) })
    }
}

/// The CUDA driver API calls the search uses.
#[allow(non_snake_case)]
struct Cu {
    cuGetErrorString: unsafe extern "C" fn(CuResult, *mut *const c_char) -> CuResult,
    cuModuleGetFunction: unsafe extern "C" fn(*mut *mut c_void, *mut c_void, *const c_char) -> CuResult,
    cuMemAlloc: unsafe extern "C" fn(*mut u64, usize) -> CuResult,
    cuMemFree: unsafe extern "C" fn(u64) -> CuResult,
    cuMemcpyHtoD: unsafe extern "C" fn(u64, *const c_void, usize) -> CuResult,
    cuMemcpyDtoH: unsafe extern "C" fn(*mut c_void, u64, usize) -> CuResult,
    cuMemsetD32: unsafe extern "C" fn(u64, u32, usize) -> CuResult,
    #[allow(clippy::type_complexity)]
    cuLaunchKernel: unsafe extern "C" fn(*mut c_void, u32, u32, u32, u32, u32, u32, u32, *mut c_void, *mut *mut c_void, *mut *mut c_void) -> CuResult,
    cuCtxSynchronize: unsafe extern "C" fn() -> CuResult,
    cuCtxSetCurrent: unsafe extern "C" fn(*mut c_void) -> CuResult,
    cuStreamCreate: unsafe extern "C" fn(*mut *mut c_void, u32) -> CuResult,
    cuStreamSynchronize: unsafe extern "C" fn(*mut c_void) -> CuResult,
    cuMemcpyHtoDAsync: unsafe extern "C" fn(u64, *const c_void, usize, *mut c_void) -> CuResult,
    cuMemcpyDtoHAsync: unsafe extern "C" fn(*mut c_void, u64, usize, *mut c_void) -> CuResult,
    cuMemsetD32Async: unsafe extern "C" fn(u64, u32, usize, *mut c_void) -> CuResult,
    _lib: Lib,
}

impl Cu {
    fn check(&self, r: CuResult, what: &str) -> Result<(), String> {
        if r == 0 {
            return Ok(());
        }
        let mut s: *const c_char = std::ptr::null();
        unsafe { (self.cuGetErrorString)(r, &mut s) };
        let msg = if s.is_null() { String::new() } else { unsafe { CStr::from_ptr(s) }.to_string_lossy().into_owned() };
        Err(format!("{what}: CUDA error {r} {msg}"))
    }
}

/// A device buffer of `n` values of `T`.
pub struct Buf<T> {
    ptr: u64,
    n: usize,
    _t: std::marker::PhantomData<T>,
}

/// The GPU, its context and the compiled kernels.
pub struct Gpu {
    cu: Cu,
    module: *mut c_void,
    ctx: *mut c_void,
    /// the device's multiprocessors
    pub sms: u32,
    pub name: String,
}

// SAFETY: the driver API is thread-safe; each thread binds the context (`bind`) before its calls.
unsafe impl Send for Gpu {}
unsafe impl Sync for Gpu {}

/// The GPU and one stream: what a pipeline issues its copies and kernels on, in order. The null
/// stream's lane (`Gpu::lane`) waits for each kernel; a stream's (`Gpu::new_lane`) only where the
/// host reads results.
pub struct Lane<'a> {
    pub g: &'a Gpu,
    s: *mut c_void,
}

impl Lane<'_> {
    pub fn alloc<T: Copy>(&self, n: usize) -> Result<Buf<T>, String> {
        self.g.alloc(n)
    }

    pub fn free<T>(&self, b: Buf<T>) {
        self.g.free(b)
    }

    fn wait(&self, what: &str) -> Result<(), String> {
        let cu = &self.g.cu;
        unsafe { cu.check(if self.s.is_null() { (cu.cuCtxSynchronize)() } else { (cu.cuStreamSynchronize)(self.s) }, what) }
    }

    pub fn upload<T: Copy>(&self, b: &Buf<T>, v: &[T]) -> Result<(), String> {
        assert!(v.len() <= b.n);
        let cu = &self.g.cu;
        unsafe { cu.check((cu.cuMemcpyHtoDAsync)(b.ptr, v.as_ptr() as *const c_void, std::mem::size_of_val(v), self.s), "cuMemcpyHtoDAsync")? };
        self.wait("upload")
    }

    pub fn download<T: Copy + Default>(&self, b: &Buf<T>, n: usize) -> Result<Vec<T>, String> {
        let mut v = vec![T::default(); n.min(b.n)];
        let cu = &self.g.cu;
        unsafe { cu.check((cu.cuMemcpyDtoHAsync)(v.as_mut_ptr() as *mut c_void, b.ptr, std::mem::size_of_val(&v[..]), self.s), "cuMemcpyDtoHAsync")? };
        self.wait("download")?;
        Ok(v)
    }

    pub fn zero<T>(&self, b: &Buf<T>) -> Result<(), String> {
        let cu = &self.g.cu;
        unsafe { cu.check((cu.cuMemsetD32Async)(b.ptr, 0, (b.n * std::mem::size_of::<T>()).div_ceil(4), self.s), "cuMemsetD32Async") }
    }

    /// Kernel `name` on `grid` blocks of `block` threads with the arguments' addresses `args`.
    pub fn launch(&self, name: &str, grid: u32, block: u32, shared: u32, args: &mut [*mut c_void]) -> Result<(), String> {
        let mut f = std::ptr::null_mut();
        let c = CString::new(name).unwrap();
        let cu = &self.g.cu;
        unsafe {
            cu.check((cu.cuModuleGetFunction)(&mut f, self.g.module, c.as_ptr()), name)?;
            cu.check((cu.cuLaunchKernel)(f, grid, 1, 1, block, 1, 1, shared, self.s, args.as_mut_ptr(), std::ptr::null_mut()), name)?;
        }
        if self.s.is_null() {
            self.wait(name)?;
        }
        Ok(())
    }
}

impl Gpu {
    /// The null stream's lane: every call waits for its work.
    pub fn lane(&self) -> Lane<'_> {
        Lane { g: self, s: std::ptr::null_mut() }
    }

    /// A lane on a new stream that does not wait for the null stream (CU_STREAM_NON_BLOCKING).
    pub fn new_lane(&self) -> Result<Lane<'_>, String> {
        let mut s = std::ptr::null_mut();
        unsafe { self.cu.check((self.cu.cuStreamCreate)(&mut s, 1), "cuStreamCreate")? };
        Ok(Lane { g: self, s })
    }

    /// Makes the context current on this thread (each thread that calls the driver).
    pub fn bind(&self) -> Result<(), String> {
        unsafe { self.cu.check((self.cu.cuCtxSetCurrent)(self.ctx), "cuCtxSetCurrent") }
    }
}

impl Gpu {
    /// Device 0: its context, and the kernels compiled for its architecture.
    pub fn new() -> Result<Gpu, String> {
        let lib = Lib::open(&["libcuda.so.1", "libcuda.so"])?;
        type Init = unsafe extern "C" fn(u32) -> CuResult;
        type DeviceGet = unsafe extern "C" fn(*mut c_int, c_int) -> CuResult;
        type Attr = unsafe extern "C" fn(*mut c_int, c_int, c_int) -> CuResult;
        type Name = unsafe extern "C" fn(*mut c_char, c_int, c_int) -> CuResult;
        type Retain = unsafe extern "C" fn(*mut *mut c_void, c_int) -> CuResult;
        type SetFlags = unsafe extern "C" fn(c_int, u32) -> CuResult;
        type Load = unsafe extern "C" fn(*mut *mut c_void, *const c_void) -> CuResult;
        let cu = Cu {
            cuGetErrorString: lib.get("cuGetErrorString")?,
            cuModuleGetFunction: lib.get("cuModuleGetFunction")?,
            cuMemAlloc: lib.get("cuMemAlloc_v2")?,
            cuMemFree: lib.get("cuMemFree_v2")?,
            cuMemcpyHtoD: lib.get("cuMemcpyHtoD_v2")?,
            cuMemcpyDtoH: lib.get("cuMemcpyDtoH_v2")?,
            cuMemsetD32: lib.get("cuMemsetD32_v2")?,
            cuLaunchKernel: lib.get("cuLaunchKernel")?,
            cuCtxSynchronize: lib.get("cuCtxSynchronize")?,
            cuCtxSetCurrent: lib.get("cuCtxSetCurrent")?,
            cuStreamCreate: lib.get("cuStreamCreate")?,
            cuStreamSynchronize: lib.get("cuStreamSynchronize")?,
            cuMemcpyHtoDAsync: lib.get("cuMemcpyHtoDAsync_v2")?,
            cuMemcpyDtoHAsync: lib.get("cuMemcpyDtoHAsync_v2")?,
            cuMemsetD32Async: lib.get("cuMemsetD32Async")?,
            _lib: Lib(lib.0),
        };
        let (init, device_get, attr, name_of, retain, load): (Init, DeviceGet, Attr, Name, Retain, Load) =
            (lib.get("cuInit")?, lib.get("cuDeviceGet")?, lib.get("cuDeviceGetAttribute")?, lib.get("cuDeviceGetName")?, lib.get("cuDevicePrimaryCtxRetain")?, lib.get("cuModuleLoadData")?);
        let (mut dev, mut major, mut minor, mut sms, mut ctx) = (0, 0, 0, 0, std::ptr::null_mut());
        let mut name = [0 as c_char; 256];
        unsafe {
            cu.check(init(0), "cuInit")?;
            cu.check(device_get(&mut dev, 0), "cuDeviceGet")?;
            // CU_DEVICE_ATTRIBUTE_COMPUTE_CAPABILITY_MAJOR / MINOR, MULTIPROCESSOR_COUNT
            cu.check(attr(&mut major, 75, dev), "compute capability")?;
            cu.check(attr(&mut minor, 76, dev), "compute capability")?;
            cu.check(attr(&mut sms, 16, dev), "multiprocessors")?;
            cu.check(name_of(name.as_mut_ptr(), 256, dev), "cuDeviceGetName")?;
            // how a thread waits on the GPU (GPU_SCHED spin, yield or block): blocking by default,
            // so the waiting pipeline threads leave the CPU to `search`'s seed filter workers
            let flags = match std::env::var("GPU_SCHED").as_deref() {
                Ok("spin") => 1,
                Ok("yield") => 2,
                Ok("auto") => 0,
                _ => 4,
            };
            let set_flags: SetFlags = lib.get("cuDevicePrimaryCtxSetFlags_v2")?;
            cu.check(set_flags(dev, flags), "cuDevicePrimaryCtxSetFlags")?;
            cu.check(retain(&mut ctx, dev), "cuDevicePrimaryCtxRetain")?;
            cu.check((cu.cuCtxSetCurrent)(ctx), "cuCtxSetCurrent")?;
        }
        let ptx = compile(&format!("--gpu-architecture=compute_{major}{minor}"))?;
        let mut module = std::ptr::null_mut();
        unsafe { cu.check(load(&mut module, ptx.as_ptr() as *const c_void), "cuModuleLoadData")? };
        let name = unsafe { CStr::from_ptr(name.as_ptr()) }.to_string_lossy().into_owned();
        Ok(Gpu { cu, module, ctx, sms: sms as u32, name })
    }

    pub fn alloc<T: Copy>(&self, n: usize) -> Result<Buf<T>, String> {
        let mut ptr = 0;
        unsafe { self.cu.check((self.cu.cuMemAlloc)(&mut ptr, (n * std::mem::size_of::<T>()).max(4)), "cuMemAlloc")? };
        Ok(Buf { ptr, n, _t: std::marker::PhantomData })
    }

    pub fn free<T>(&self, b: Buf<T>) {
        unsafe { (self.cu.cuMemFree)(b.ptr) };
    }

    pub fn upload<T: Copy>(&self, b: &Buf<T>, v: &[T]) -> Result<(), String> {
        assert!(v.len() <= b.n);
        unsafe { self.cu.check((self.cu.cuMemcpyHtoD)(b.ptr, v.as_ptr() as *const c_void, std::mem::size_of_val(v)), "cuMemcpyHtoD") }
    }

    pub fn download<T: Copy + Default>(&self, b: &Buf<T>, n: usize) -> Result<Vec<T>, String> {
        let mut v = vec![T::default(); n.min(b.n)];
        unsafe { self.cu.check((self.cu.cuMemcpyDtoH)(v.as_mut_ptr() as *mut c_void, b.ptr, std::mem::size_of_val(&v[..])), "cuMemcpyDtoH")? };
        Ok(v)
    }

    pub fn zero<T>(&self, b: &Buf<T>) -> Result<(), String> {
        unsafe { self.cu.check((self.cu.cuMemsetD32)(b.ptr, 0, (b.n * std::mem::size_of::<T>()).div_ceil(4)), "cuMemsetD32") }
    }

    /// Runs kernel `name` on `grid` blocks of `block` threads with the arguments' addresses
    /// `args`, `shared` bytes of dynamic shared memory, and waits for it.
    pub fn launch(&self, name: &str, grid: u32, block: u32, shared: u32, args: &mut [*mut c_void]) -> Result<(), String> {
        self.lane().launch(name, grid, block, shared, args)
    }

    /// Kernel `name`'s registers a thread, static shared and local bytes: a line to print.
    pub fn kernel_info(&self, name: &str) -> Result<String, String> {
        let mut f = std::ptr::null_mut();
        let c = CString::new(name).unwrap();
        type Attr = unsafe extern "C" fn(*mut c_int, c_int, *mut c_void) -> CuResult;
        let attr: Attr = self.cu._lib.get("cuFuncGetAttribute")?;
        let (mut regs, mut shared, mut local) = (0, 0, 0);
        unsafe {
            self.cu.check((self.cu.cuModuleGetFunction)(&mut f, self.module, c.as_ptr()), name)?;
            // CU_FUNC_ATTRIBUTE_NUM_REGS, SHARED_SIZE_BYTES, LOCAL_SIZE_BYTES
            self.cu.check(attr(&mut regs, 4, f), name)?;
            self.cu.check(attr(&mut shared, 1, f), name)?;
            self.cu.check(attr(&mut local, 3, f), name)?;
        }
        Ok(format!("{name}: {regs} registers, {shared} B shared, {local} B local"))
    }
}

/// NVRTC opens its builtins (`libnvrtc-builtins.so.12.N`) by name when it compiles, which fails
/// ("failed to open libnvrtc-builtins.so.12.8") on a box where CUDA's lib64 is not on the loader's
/// path (`cuda-nvrtc-12-8` installed without the devel packages' ld.so.conf entries). Loaded first
/// from their directories (`RTLD_GLOBAL`), they are found by soname among the loaded objects.
fn preload_builtins() {
    let mut done: Vec<String> = Vec::new();
    for dir in ["/usr/local/cuda-12.8/lib64", "/usr/local/cuda-12/lib64", "/usr/local/cuda/lib64"] {
        let Ok(entries) = std::fs::read_dir(dir) else { continue };
        for e in entries.flatten() {
            let name = e.file_name();
            let Some(n) = name.to_str() else { continue };
            if is_builtins_soname(n) && !done.iter().any(|d| d == n) {
                let c = CString::new(format!("{dir}/{n}")).unwrap();
                if !unsafe { dlopen(c.as_ptr(), RTLD_NOW | RTLD_GLOBAL) }.is_null() {
                    done.push(n.to_string());
                }
            }
        }
    }
}

/// Whether `name` is the file of a builtins soname NVRTC 12 opens: libnvrtc-builtins.so.12.N, N
/// digits (not the fully versioned file, the unversioned link, the .alt flavor or CUDA 13's)
fn is_builtins_soname(name: &str) -> bool {
    name.strip_prefix("libnvrtc-builtins.so.12.").is_some_and(|m| !m.is_empty() && m.bytes().all(|b| b.is_ascii_digit()))
}

/// `SOURCE` to PTX by NVRTC with `arch` (`--gpu-architecture=compute_XY`).
fn compile(arch: &str) -> Result<Vec<u8>, String> {
    preload_builtins();
    let lib = Lib::open(&["libnvrtc.so.12", "libnvrtc.so", "/usr/local/cuda/lib64/libnvrtc.so.12", "/usr/local/cuda-12.8/lib64/libnvrtc.so.12"])?;
    type Create = unsafe extern "C" fn(*mut *mut c_void, *const c_char, *const c_char, c_int, *const *const c_char, *const *const c_char) -> c_int;
    type Compile = unsafe extern "C" fn(*mut c_void, c_int, *const *const c_char) -> c_int;
    type Size = unsafe extern "C" fn(*mut c_void, *mut usize) -> c_int;
    type Get = unsafe extern "C" fn(*mut c_void, *mut c_char) -> c_int;
    let (create, comp, log_size, log, ptx_size, ptx): (Create, Compile, Size, Get, Size, Get) =
        (lib.get("nvrtcCreateProgram")?, lib.get("nvrtcCompileProgram")?, lib.get("nvrtcGetProgramLogSize")?, lib.get("nvrtcGetProgramLog")?, lib.get("nvrtcGetPTXSize")?, lib.get("nvrtcGetPTX")?);
    let src = CString::new(SOURCE).unwrap();
    let name = CString::new("gpu.cu").unwrap();
    let mut opts: Vec<CString> = [arch, "--fmad=false", "--std=c++17"].iter().map(|o| CString::new(*o).unwrap()).collect();
    if std::env::var_os("GPU_LINEINFO").is_some() {
        opts.push(CString::new("--generate-line-info").unwrap());
    }
    // tuning knobs for experiments: GPU_DEFINE="NAME=VALUE NAME=VALUE"
    if let Ok(d) = std::env::var("GPU_DEFINE") {
        for kv in d.split_whitespace() {
            opts.push(CString::new(format!("-D{kv}")).unwrap());
        }
    }
    let optp: Vec<*const c_char> = opts.iter().map(|o| o.as_ptr()).collect();
    let mut prog = std::ptr::null_mut();
    unsafe {
        if create(&mut prog, src.as_ptr(), name.as_ptr(), 0, std::ptr::null(), std::ptr::null()) != 0 {
            return Err("nvrtcCreateProgram".into());
        }
        let r = comp(prog, optp.len() as c_int, optp.as_ptr());
        let mut n = 0;
        log_size(prog, &mut n);
        let mut text = vec![0 as c_char; n.max(1)];
        log(prog, text.as_mut_ptr());
        if r != 0 {
            return Err(format!("nvrtcCompileProgram: {}", CStr::from_ptr(text.as_ptr()).to_string_lossy()));
        }
        ptx_size(prog, &mut n);
        let mut out = vec![0u8; n];
        ptx(prog, out.as_mut_ptr() as *mut c_char);
        Ok(out)
    }
}

/// The seed filter's constants as `gpu.cu`'s `Keys`.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct Keys {
    pub cont: [u64; 2],
    pub yo: [u64; 6],
    pub span: u32,
    pub pad: u32,
    /// `yo[0]` folded into the step before it (`stepp_yo`), as the CPU's `sf::Keys::yk`
    pub yk: [u64; 2],
    /// octaves 1 and 2's `yo` xor octave 0's (`fieldd`)
    pub yd: [u64; 4],
}

impl Keys {
    pub fn new(c: &crate::commission::Config) -> Keys {
        let (cont, yo, span) = c.keys();
        let (ya, yb) = yo[0];
        // (I + shl21)^-1 = I + shl21 + shl42 + shl63 (shl21 to the 4th is 0)
        let k0 = ya ^ (ya << 21) ^ (ya << 42) ^ (ya << 63);
        Keys {
            cont: [cont.0, cont.1],
            yo: [yo[0].0, yo[0].1, yo[1].0, yo[1].1, yo[2].0, yo[2].1],
            span: span as u32,
            pad: 0,
            yk: [k0, k0.rotate_left(28) ^ yb],
            yd: [yo[1].0 ^ ya, yo[1].1 ^ yb, yo[2].0 ^ ya, yo[2].1 ^ yb],
        }
    }
}

/// The seeds of base..base + n that pass `filter_seeds`, in no order: the 256-aligned runs
/// through the compacted kernel, the ends through the plain one.
pub fn filter_seeds(g: &Gpu, base: i64, n: u64) -> Result<Vec<i64>, String> {
    let cap = (n / 4000 + 1024) as u32;
    let (out, count) = (g.alloc::<i64>(cap as usize)?, g.alloc::<u32>(1)?);
    let v = filter_seeds_on(&g.lane(), base, n, &out, &count);
    g.free(out);
    g.free(count);
    v
}

/// `filter_seeds` on a lane into the buffers `out` (its capacity bounds the seeds kept) and
/// `count`.
fn filter_seeds_on(l: &Lane, base: i64, n: u64, out: &Buf<i64>, count: &Buf<u32>) -> Result<Vec<i64>, String> {
    let keys = Keys::new(&crate::commission::Config::default());
    let cap = out.n as u32;
    l.zero(count)?;
    let head = ((256 - (base as u64 & 255)) & 255).min(n);
    let runs = (n - head) / 256;
    let tail = n - head - 256 * runs;
    let sms = l.g.sms;
    let plain = |b: i64, len: u64| -> Result<(), String> {
        if len == 0 {
            return Ok(());
        }
        let (mut k, mut b, mut nn, mut op, mut cp, mut capv) = (keys, b, len, out.ptr, count.ptr, cap);
        let mut a = args!(k, b, nn, op, cp, capv);
        l.launch("seeds", (len.div_ceil(256) as u32).min(sms * 16), 256, 0, &mut a)
    };
    plain(base, head)?;
    if runs > 0 {
        let (mut k, mut b, mut nn, mut op, mut cp, mut capv) = (keys, base + head as i64, runs, out.ptr, count.ptr, cap);
        let mut a = args!(k, b, nn, op, cp, capv);
        l.launch("seeds_q", (runs.div_ceil(128) as u32).min(sms * 16), 128, 0, &mut a)?;
    }
    plain(base + (head + 256 * runs) as i64, tail)?;
    let got = l.download(count, 1)?[0];
    if got > cap {
        return Err(format!("{got} seeds past the buffer's {cap}"));
    }
    l.download(out, got as usize)
}

/// `gpu.cu`'s `TabKeys`.
#[repr(C)]
#[derive(Clone, Copy)]
struct TabKeys {
    cont: [u64; 2],
    name: [u64; 2],
    fork: u32,
    pad: u32,
}

/// Octave tables of the `n` seeds in `seeds` (fork 0 A, 1 B; `name` the octave's hash): their
/// permutations (256 bytes each) and offsets (3 floats each), on the device.
fn tabs(g: &Gpu, seeds: &Buf<i64>, n: u32, fork: u32, name: (u64, u64)) -> Result<(Buf<u8>, Buf<f32>), String> {
    let (p, o) = (g.alloc::<u8>(256 * n as usize)?, g.alloc::<f32>(3 * n as usize)?);
    tabs_into(&g.lane(), seeds, n, fork, name, &p, &o)?;
    Ok((p, o))
}

/// `tabs` into the buffers p (256 bytes a seed) and o (3 floats a seed).
fn tabs_into(l: &Lane, seeds: &Buf<i64>, n: u32, fork: u32, name: (u64, u64), p: &Buf<u8>, o: &Buf<f32>) -> Result<(), String> {
    assert!(256 * n as usize <= p.n && 3 * n as usize <= o.n);
    if n == 0 {
        return Ok(());
    }
    let (cont, _, _) = crate::commission::Config::default().keys();
    let (mut k, mut sp, mut nn, mut pp, mut op) = (TabKeys { cont: [cont.0, cont.1], name: [name.0, name.1], fork, pad: 0 }, seeds.ptr, n, p.ptr, o.ptr);
    let mut a = args!(k, sp, nn, pp, op);
    l.launch("tabs", n.div_ceil(128), 128, 0, &mut a)
}

/// What a pipeline or the CPU tail counted per stage (`commission::STAGES`: inputs, outputs,
/// nanoseconds) and found (seed, x, z).
type Part = ([[u64; 3]; 14], Vec<(i64, i32, i32)>);

/// A seed index and window centre.
type Windows = Vec<(u32, i32, i32)>;

/// `filter_gradvecs_1` of each seed: (index in `seeds`, x, z) of its windows, in no order; and
/// the seeds' octave -9 A tables, for checks.
pub fn gradvecs1(g: &Gpu, seeds: &[i64]) -> Result<(Windows, Vec<u8>, Vec<f32>), String> {
    let c = crate::commission::Config::default();
    let n = seeds.len() as u32;
    let sb = g.alloc::<i64>(seeds.len())?;
    g.upload(&sb, seeds)?;
    let t0 = std::time::Instant::now();
    let (p, o) = tabs(g, &sb, n, 0, c.oct()[0])?;
    let t_tabs = t0.elapsed().as_secs_f64();
    let kern: Vec<f32> = crate::commission::kernels::A.iter().flatten().flatten().flatten().copied().collect();
    let kb = g.alloc::<f32>(kern.len())?;
    g.upload(&kb, &kern)?;
    let cap = 64 * n + 1024;
    let (out, count) = (g.alloc::<i32>(3 * cap as usize)?, g.alloc::<u32>(1)?);
    g.zero(&count)?;
    let want_stats = std::env::var_os("GPU_STATS").is_some();
    let stats = g.alloc::<u32>(4)?;
    g.zero(&stats)?;
    let (mut pp, mut op, mut nn, mut kp, mut outp, mut cp, mut capv, mut st) = (p.ptr, o.ptr, n, kb.ptr, out.ptr, count.ptr, cap, if want_stats { stats.ptr } else { 0 });
    let mut args: [*mut c_void; 8] = [&mut pp as *mut _ as _, &mut op as *mut _ as _, &mut nn as *mut _ as _, &mut kp as *mut _ as _, &mut outp as *mut _ as _, &mut cp as *mut _ as _, &mut capv as *mut _ as _, &mut st as *mut _ as _];
    let t1 = std::time::Instant::now();
    g.launch("gv1", n.min(g.sms * 8).max(1), 256, 0, &mut args)?;
    if std::env::var_os("GPU_TIMES").is_some() {
        eprintln!("tabs {:.3} s, gv1 {:.3} s for {n} seeds", t_tabs, t1.elapsed().as_secs_f64());
    }
    if want_stats {
        let s = g.download(&stats, 4)?;
        eprintln!("per seed: {:.1} words flagged, {:.1} windows checked; {} seeds past the queue", s[0] as f64 / n as f64, s[1] as f64 / n as f64, s[2]);
    }
    g.free(stats);
    let got = g.download(&count, 1)?[0];
    assert!(got <= cap, "{got} windows past the buffer's {cap}");
    let flat = g.download(&out, 3 * got as usize)?;
    let w = flat.chunks(3).map(|t| (t[0] as u32, t[1], t[2])).collect();
    let (pv, ov) = (g.download(&p, 256 * n as usize)?, g.download(&o, 3 * n as usize)?);
    g.free(sb);
    g.free(p);
    g.free(o);
    g.free(kb);
    g.free(out);
    g.free(count);
    Ok((w, pv, ov))
}

/// Whether the GPU's tables and `filter_gradvecs_1` windows of the seeds base..base + n keeps
/// equal the CPU's, and the GPU's time: a line to print.
pub fn check_gradvecs1(g: &Gpu, base: i64, n: u64) -> Result<String, String> {
    let c = crate::commission::Config::default();
    let mut seeds = filter_seeds(g, base, n)?;
    seeds.sort();
    let t = std::time::Instant::now();
    let (mut got, p, o) = gradvecs1(g, &seeds)?;
    let secs = t.elapsed().as_secs_f64();
    for (i, &s) in seeds.iter().enumerate() {
        let tab = crate::commission::seed_tab(&c, s);
        if tab.p[..] != p[256 * i..256 * (i + 1)] || tab.o.iter().zip(&o[3 * i..3 * i + 3]).any(|(a, b)| a.to_bits() != b.to_bits()) {
            return Err(format!("seed {s}: its table differs from the CPU's"));
        }
    }
    got.sort();
    let mut cv = crate::commission::Conv::default();
    let mut want = Vec::new();
    let mut w = Vec::new();
    for (i, &s) in seeds.iter().enumerate() {
        w.clear();
        crate::commission::seed_gradvecs1(&c, s, &mut cv, &mut w);
        want.extend(w.iter().map(|&(x, z)| (i as u32, x, z)));
    }
    want.sort();
    if got != want {
        let first = got.iter().zip(&want).position(|(a, b)| a != b).unwrap_or(got.len().min(want.len()));
        return Err(format!("{} windows against the CPU's {}; first difference at {first}: {:?} vs {:?}", got.len(), want.len(), got.get(first), want.get(first)));
    }
    Ok(format!("{} seeds of {n}: tables and {} windows equal to the CPU's; GPU {secs:.3} s with copies", seeds.len(), got.len()))
}

/// The GPU's `filter_gradvecs_1` rate over the seeds of base..base + n that pass the seed filter
/// (no CPU check): a line to print.
pub fn speed_gradvecs1(g: &Gpu, base: i64, n: u64) -> Result<String, String> {
    let seeds = filter_seeds(g, base, n)?;
    gradvecs1(g, &seeds[..seeds.len().min(1000)])?;
    let t = std::time::Instant::now();
    let (w, _, _) = gradvecs1(g, &seeds)?;
    let secs = t.elapsed().as_secs_f64();
    Ok(format!("{} seeds, {} windows in {secs:.3} s with copies: {:.2} M seeds/s, {:.1} G seeds/s of the search's", seeds.len(), w.len(), seeds.len() as f64 / secs / 1e6, n as f64 / secs / 1e9))
}

/// Whether `gpu.cu`'s table-free `gradh` equals `grad`'s fma steps over GRAD for all 16 hashes at
/// two points, bit for bit.
pub fn check_grads(g: &Gpu) -> Result<String, String> {
    let out = g.alloc::<f32>(32)?;
    let mut op = out.ptr;
    let mut args: [*mut c_void; 1] = [&mut op as *mut _ as _];
    g.launch("grads", 1, 32, 0, &mut args)?;
    let v = g.download(&out, 32)?;
    g.free(out);
    for (h, gr) in crate::GRAD.iter().enumerate() {
        for (k, (x, y, z)) in [(0.75f32, -0.3125f32, 0.4375f32), (-0.1, 0.7, -0.9)].into_iter().enumerate() {
            let want = x.mul_add(gr[0], y.mul_add(gr[1], z * gr[2]));
            if want.to_bits() != v[2 * h + k].to_bits() && want != v[2 * h + k] {
                return Err(format!("hash {h} at {x} {y} {z}: {} against GRAD's {want}", v[2 * h + k]));
            }
        }
    }
    Ok("gradh equals GRAD's fma steps for all 16 hashes".to_string())
}

/// `filter_2_01a` of the windows `win` (seed index into `seeds`, x, z): those kept, in no order.
pub fn filter_2_01a(g: &Gpu, seeds: &[i64], win: &[(u32, i32, i32)]) -> Result<Vec<(u32, i32, i32)>, String> {
    let c = crate::commission::Config::default();
    let n = seeds.len() as u32;
    let sb = g.alloc::<i64>(seeds.len())?;
    g.upload(&sb, seeds)?;
    let (p0, o0) = tabs(g, &sb, n, 0, c.oct()[0])?;
    let (p1, o1) = tabs(g, &sb, n, 0, c.oct()[1])?;
    let flat: Vec<i32> = win.iter().flat_map(|&(s, x, z)| [s as i32, x, z]).collect();
    let wb = g.alloc::<i32>(flat.len())?;
    g.upload(&wb, &flat)?;
    let cap = win.len() as u32 / 16 + 1024;
    let (out, count) = (g.alloc::<i32>(3 * cap as usize)?, g.alloc::<u32>(1)?);
    g.zero(&count)?;
    let nw = win.len() as u32;
    let (mut wp, mut nn, mut pp0, mut op0, mut pp1, mut op1) = (wb.ptr, nw, p0.ptr, o0.ptr, p1.ptr, o1.ptr);
    let (mut fi0, mut fv0, mut fi1, mut fv1, mut min) = (c.f[0][0], c.f[0][2], c.f[1][0], c.f[1][2], 27u32);
    let (mut outp, mut cp, mut capv) = (out.ptr, count.ptr, cap);
    let mut args: [*mut c_void; 14] = [
        &mut wp as *mut _ as _,
        &mut nn as *mut _ as _,
        &mut pp0 as *mut _ as _,
        &mut op0 as *mut _ as _,
        &mut pp1 as *mut _ as _,
        &mut op1 as *mut _ as _,
        &mut fi0 as *mut _ as _,
        &mut fv0 as *mut _ as _,
        &mut fi1 as *mut _ as _,
        &mut fv1 as *mut _ as _,
        &mut min as *mut _ as _,
        &mut outp as *mut _ as _,
        &mut cp as *mut _ as _,
        &mut capv as *mut _ as _,
    ];
    let t = std::time::Instant::now();
    g.launch("count01", nw.div_ceil(8).min(g.sms * 32).max(1), 256, 0, &mut args)?;
    if std::env::var_os("GPU_TIMES").is_some() {
        eprintln!("count01 {:.3} s for {nw} windows", t.elapsed().as_secs_f64());
    }
    let got = g.download(&count, 1)?[0];
    assert!(got <= cap, "{got} windows past the buffer's {cap}");
    let v = g.download(&out, 3 * got as usize)?;
    g.free(sb);
    for b in [p0, p1] {
        g.free(b);
    }
    for b in [o0, o1] {
        g.free(b);
    }
    g.free(wb);
    g.free(out);
    g.free(count);
    Ok(v.chunks(3).map(|t| (t[0] as u32, t[1], t[2])).collect())
}

/// Whether the GPU's `filter_2_01a` keeps exactly the CPU's windows among the `filter_gradvecs_1`
/// windows of the seeds of base..base + n (the CPU on every thread), and the GPU's time.
pub fn check_2_01a(g: &Gpu, base: i64, n: u64) -> Result<String, String> {
    let c = crate::commission::Config::default();
    let mut seeds = filter_seeds(g, base, n)?;
    seeds.sort();
    let (win, _, _) = gradvecs1(g, &seeds)?;
    let t = std::time::Instant::now();
    let mut got = filter_2_01a(g, &seeds, &win)?;
    let secs = t.elapsed().as_secs_f64();
    got.sort();
    let mut by_seed: Vec<Vec<(i32, i32)>> = vec![Vec::new(); seeds.len()];
    for &(s, x, z) in &win {
        by_seed[s as usize].push((x, z));
    }
    let threads = std::thread::available_parallelism().map_or(8, |n| n.get());
    let chunk = seeds.len().div_ceil(threads).max(1);
    let mut want: Vec<(u32, i32, i32)> = std::thread::scope(|sc| {
        let hs: Vec<_> = by_seed
            .chunks_mut(chunk)
            .enumerate()
            .map(|(k, part)| {
                let (c, seeds) = (&c, &seeds);
                sc.spawn(move || {
                    let mut v = Vec::new();
                    for (o, a) in part.iter_mut().enumerate() {
                        let i = k * chunk + o;
                        crate::commission::seed_01a(c, seeds[i], a);
                        v.extend(a.iter().map(|&(x, z)| (i as u32, x, z)));
                    }
                    v
                })
            })
            .collect();
        hs.into_iter().flat_map(|h| h.join().unwrap()).collect()
    });
    want.sort();
    if got != want {
        return Err(format!("{} windows kept against the CPU's {} of {}", got.len(), want.len(), win.len()));
    }
    Ok(format!("{} seeds, {} windows: the CPU's {} kept; GPU {secs:.3} s with copies", seeds.len(), win.len(), got.len()))
}

/// The CPU's `filter_seeds` over base..base + n on every thread, sorted.
pub fn cpu_seeds(base: i64, n: u64) -> Vec<i64> {
    let c = crate::commission::Config::default();
    let threads = std::thread::available_parallelism().map_or(8, |n| n.get()) as u64;
    let mut v: Vec<i64> = std::thread::scope(|s| {
        let hs: Vec<_> = (0..threads)
            .map(|k| {
                let c = &c;
                s.spawn(move || {
                    let (lo, hi) = (n * k / threads, n * (k + 1) / threads);
                    let mut kept = Vec::new();
                    let mut s0 = lo;
                    while s0 < hi {
                        let seed = base.wrapping_add(s0 as i64);
                        let len = (256 - (seed as u64 & 255)).min(hi - s0);
                        crate::commission::filter_seeds(c, seed, len as usize, &mut kept);
                        s0 += len;
                    }
                    kept
                })
            })
            .collect();
        hs.into_iter().flat_map(|h| h.join().unwrap()).collect()
    });
    v.sort();
    v
}

/// Whether the GPU's seed filter keeps exactly the CPU's seeds of base..base + n, and its speed
/// over `big` seeds from there: a line to print.
pub fn check_seeds(g: &Gpu, base: i64, n: u64, big: u64) -> Result<String, String> {
    let mut got = filter_seeds(g, base, n)?;
    got.sort();
    let want = cpu_seeds(base, n);
    if got != want {
        return Err(format!("{} seeds against the CPU's {}", got.len(), want.len()));
    }
    let t = std::time::Instant::now();
    let kept = filter_seeds(g, base, big)?.len();
    let secs = t.elapsed().as_secs_f64();
    Ok(format!("{} ({} SMs): the CPU's {} seeds of {n}; {kept} of {big} in {secs:.3} s, {:.2} G seeds/s", g.name, g.sms, got.len(), big as f64 / secs / 1e9))
}

// ---- The whole search ----

/// `count01` over `n` windows of `win` (device: seed index, x, z) with the tables p0/o0 (octave
/// -9) and p1/o1 (-8) by seed index, factors [fi0, fv0, fi1, fv1] and `min`; returns how many it
/// kept into `out` (capacity `cap` windows).
#[allow(clippy::too_many_arguments)]
fn count01(l: &Lane, win: &Buf<i32>, n: u32, t0: (&Buf<u8>, &Buf<f32>), t1: (&Buf<u8>, &Buf<f32>), f: [f32; 4], min: u32, out: &Buf<i32>, cap: u32, count: &Buf<u32>, mid: &Buf<i32>) -> Result<u32, String> {
    if n == 0 {
        return Ok(0);
    }
    let exact_only = std::env::var("GPU_COUNT01").is_ok_and(|v| v == "exact");
    let run = |kernel: &str, src: &Buf<i32>, n: u32, dst: &Buf<i32>, cap: u32| -> Result<u32, String> {
        l.zero(count)?;
        let (mut wp, mut nn, mut p0, mut o0, mut p1, mut o1) = (src.ptr, n, t0.0.ptr, t0.1.ptr, t1.0.ptr, t1.1.ptr);
        let ([mut fi0, mut fv0, mut fi1, mut fv1], mut mn, mut op, mut cp, mut capv) = (f, min, dst.ptr, count.ptr, cap);
        let mut a = args!(wp, nn, p0, o0, p1, o1, fi0, fv0, fi1, fv1, mn, op, cp, capv);
        l.launch(kernel, n.div_ceil(8).min(l.g.sms * 32), 256, 0, &mut a)?;
        let got = l.download(count, 1)?[0];
        if got > cap {
            return Err(format!("{kernel}: {got} windows past the buffer's {cap}"));
        }
        Ok(got)
    };
    if exact_only {
        return run("count01", win, n, out, cap);
    }
    // the column bound first (`count_01_most`), the exact count on what it keeps
    let maybe = run("count01c", win, n, mid, (mid.n / 3) as u32)?;
    if maybe == 0 {
        return Ok(0);
    }
    run("count01", mid, maybe, out, cap)
}

/// `gpu.cu`'s `TabKeys18`.
#[repr(C)]
#[derive(Clone, Copy)]
struct TabKeys18 {
    cont: [u64; 2],
    names: [u64; 18],
}

/// `gpu.cu`'s `Grid2`.
#[repr(C)]
#[derive(Clone, Copy)]
struct Grid2 {
    inp: [f32; 18],
    val: [f32; 9],
    layers: i32,
    side: i32,
    step: i32,
    min: i32,
    center: i32,
}

/// One pipeline of `search`: on lane `l`, batches of `BATCH` seeds from `next` until n, all their
/// stages (with `GPU_CPU_TAIL`, those after `filter_2_01b` to the CPU worker by `tx`). Its stage
/// counts and wall times, and its finds.
#[allow(clippy::too_many_arguments, clippy::type_complexity)]
/// Where a pipeline's seeds come from: batches of the range from `next` it filters itself, or the
/// lists `search`'s CPU workers filtered, taken until SEEDS_BATCH seeds.
enum Src<'a> {
    Range(&'a std::sync::atomic::AtomicU64),
    Seeds(std::sync::mpsc::Receiver<Vec<i64>>),
}

/// A `Src::Seeds` pipeline's batch: about the seeds 2^31 seeds leave (the tail at the end of a
/// range is the GPU's work on one of them).
const SEEDS_BATCH: usize = 1 << 18;

fn pipe(l: &Lane, ka: &Buf<f32>, kb: &Buf<f32>, base: i64, n: u64, src: Src, tx: std::sync::mpsc::Sender<Vec<(i64, i32, i32)>>) -> Result<Part, String> {
    const BATCH: u64 = 1 << 32;
    let c = crate::commission::Config::default();
    let oct = c.oct();
    let cont = c.keys().0;
    let sms = l.g.sms;
    let seeds_cap = (BATCH / 4000 + 4096) as usize;
    let win_cap = 40 * seeds_cap;
    let (a_cap, b_cap) = (win_cap / 64, win_cap / 8);
    let t18_cap = 1 << 16;
    let (sout, sb, wa, wa2, wb, wb2, count) = (l.alloc::<i64>(seeds_cap)?, l.alloc::<i64>(seeds_cap)?, l.alloc::<i32>(3 * win_cap)?, l.alloc::<i32>(3 * a_cap)?, l.alloc::<i32>(3 * b_cap)?, l.alloc::<i32>(3 * a_cap)?, l.alloc::<u32>(1)?);
    let t18 = l.alloc::<u8>(t18_cap * 18 * 268)?;
    // the windows the column bound keeps, for the exact count
    let wm = l.alloc::<i32>(3 * b_cap)?;
    let mut found = Vec::new();
    // the octave tables: A's -9 and -8 of the batch's seeds, B's of its A windows' seeds
    let ta: Vec<(Buf<u8>, Buf<f32>)> = (0..2).map(|_| Ok((l.alloc::<u8>(256 * seeds_cap)?, l.alloc::<f32>(3 * seeds_cap)?))).collect::<Result<_, String>>()?;
    // B's tables for every seed of the batch, indexed as A's: no download, sort and remap of the A
    // windows on the host (whose time the CPU's seed filter workers need more than the GPU needs
    // the extra tables')
    let tb: Vec<(Buf<u8>, Buf<f32>)> = (0..2).map(|_| Ok((l.alloc::<u8>(256 * seeds_cap)?, l.alloc::<f32>(3 * seeds_cap)?))).collect::<Result<_, String>>()?;
    let mut stats = [[0u64; 3]; 14];
    let lap = |st: &mut [u64; 3], t: &mut std::time::Instant| {
        st[2] += t.elapsed().as_nanos() as u64;
        *t = std::time::Instant::now();
    };
    let run = (|| -> Result<(), String> {
        loop {
            let mut t = std::time::Instant::now();
            let seeds = match &src {
                Src::Range(next) => {
                    let lo = next.fetch_add(BATCH, std::sync::atomic::Ordering::Relaxed);
                    if lo >= n {
                        return Ok(());
                    }
                    let len = BATCH.min(n - lo);
                    let seeds = filter_seeds_on(l, base.wrapping_add(lo as i64), len, &sout, &count)?;
                    stats[0][0] += len;
                    stats[0][1] += seeds.len() as u64;
                    lap(&mut stats[0], &mut t);
                    seeds
                }
                // the workers count filter_seeds
                Src::Seeds(rx) => {
                    let mut v = Vec::new();
                    while v.len() < SEEDS_BATCH {
                        match rx.recv() {
                            Ok(s) => v.extend(s),
                            Err(_) => break,
                        }
                    }
                    if v.is_empty() {
                        return Ok(());
                    }
                    if v.len() > seeds_cap {
                        return Err(format!("{} seeds past the buffer's {seeds_cap}", v.len()));
                    }
                    t = std::time::Instant::now();
                    v
                }
            };
            let ns = seeds.len() as u32;
            if ns == 0 {
                continue;
            }
            l.upload(&sb, &seeds)?;
            tabs_into(l, &sb, ns, 0, oct[0], &ta[0].0, &ta[0].1)?;
            tabs_into(l, &sb, ns, 0, oct[1], &ta[1].0, &ta[1].1)?;
            stats[1][0] += ns as u64;
            stats[1][1] += ns as u64;
            // the tables' time as init_seeds (as the CPU counts it), not gv1's: one wait a batch
            l.wait("tabs")?;
            lap(&mut stats[1], &mut t);
            // filter_gradvecs_1
            l.zero(&count)?;
            let (mut pp, mut op, mut nn, mut kp, mut outp, mut cp, mut capv, mut st) = (ta[0].0.ptr, ta[0].1.ptr, ns, ka.ptr, wa.ptr, count.ptr, win_cap as u32, 0u64);
            let mut a = args!(pp, op, nn, kp, outp, cp, capv, st);
            l.launch("gv1", ns.min(sms * 8), 256, 0, &mut a)?;
            let nw = l.download(&count, 1)?[0];
            if nw as usize > win_cap {
                return Err(format!("gv1: {nw} windows past the buffer's {win_cap}"));
            }
            stats[2][0] += ns as u64 * 65536;
            stats[2][1] += nw as u64;
            lap(&mut stats[2], &mut t);
            // filter_2_01a
            let na = count01(l, &wa, nw, (&ta[0].0, &ta[0].1), (&ta[1].0, &ta[1].1), [c.f[0][0], c.f[0][2], c.f[1][0], c.f[1][2]], 27, &wa2, a_cap as u32, &count, &wm)?;
            stats[3][0] += nw as u64;
            stats[3][1] += na as u64;
            lap(&mut stats[3], &mut t);
            if na == 0 {
                continue;
            }
            // the B tables of the batch's seeds (the A windows keep their seed indices)
            tabs_into(l, &sb, ns, 1, oct[0], &tb[0].0, &tb[0].1)?;
            tabs_into(l, &sb, ns, 1, oct[1], &tb[1].0, &tb[1].1)?;
            let bseeds: &[i64] = &seeds;
            // filter_gradvecs_2
            l.zero(&count)?;
            let (mut wp, mut nn, mut pp, mut op, mut kp, mut ifb, mut outp, mut cp, mut capv) = (wa2.ptr, na, tb[0].0.ptr, tb[0].1.ptr, kb.ptr, c.f[0][1], wb.ptr, count.ptr, b_cap as u32);
            let mut a = args!(wp, nn, pp, op, kp, ifb, outp, cp, capv);
            l.launch("gv2", na.min(sms * 8), 256, 0, &mut a)?;
            let nb = l.download(&count, 1)?[0];
            if nb as usize > b_cap {
                return Err(format!("gv2: {nb} places past the buffer's {b_cap}"));
            }
            stats[4][0] += na as u64 * 115 * 115;
            stats[4][1] += nb as u64;
            lap(&mut stats[4], &mut t);
            // filter_2_01b
            let nb2 = count01(l, &wb, nb, (&tb[0].0, &tb[0].1), (&tb[1].0, &tb[1].1), [c.f[0][1], c.f[0][2], c.f[1][1], c.f[1][2]], 20, &wb2, a_cap as u32, &count, &wm)?;
            stats[5][0] += nb as u64;
            stats[5][1] += nb2 as u64;
            lap(&mut stats[5], &mut t);
            if nb2 == 0 {
                continue;
            }
            // the rest on the CPU worker, by seed (GPU_NO_TAIL: drop it, to time the GPU alone)
            let b_win = l.download(&wb2, 3 * nb2 as usize)?;
            let mut by: Vec<(i64, i32, i32)> = b_win.chunks(3).map(|w| (bseeds[w[0] as usize], w[1], w[2])).collect();
            by.sort();
            if std::env::var_os("GPU_CPU_TAIL").is_some() {
                if std::env::var_os("GPU_NO_TAIL").is_none() {
                    tx.send(by).map_err(|e| e.to_string())?;
                }
                continue;
            }
            // filter_2a .. 2d on the GPU: the seeds' 18 tables, then each grid on what passed
            let mut tseeds: Vec<i64> = by.iter().map(|w| w.0).collect();
            tseeds.dedup();
            if tseeds.len() > t18_cap {
                return Err(format!("{} seeds past the late tables' {t18_cap}", tseeds.len()));
            }
            l.upload(&sb, &tseeds)?;
            let mut k18 = TabKeys18 { cont: [cont.0, cont.1], names: [0; 18] };
            for (o, h) in oct.iter().enumerate() {
                k18.names[2 * o] = h.0;
                k18.names[2 * o + 1] = h.1;
            }
            let (mut sp, mut nn, mut tp) = (sb.ptr, tseeds.len() as u32, t18.ptr);
            let mut a = args!(k18, sp, nn, tp);
            l.launch("tabs18", (tseeds.len() as u32).div_ceil(128), 128, 0, &mut a)?;
            let mut cur: Vec<i32> = by.iter().flat_map(|w| [tseeds.binary_search(&w.0).unwrap() as i32, w.1, w.2]).collect();
            for (gi, grid) in crate::commission::GRIDS.iter().enumerate() {
                let nin = (cur.len() / 3) as u32;
                if nin == 0 {
                    break;
                }
                let mut ss: Vec<i32> = cur.chunks(3).map(|w| w[0]).collect();
                ss.dedup();
                stats[6 + 2 * gi][0] += ss.len() as u64;
                stats[6 + 2 * gi][1] += ss.len() as u64;
                l.upload(&wb, &cur)?;
                l.zero(&count)?;
                let mut g2 = Grid2 { inp: [0.0; 18], val: [0.0; 9], layers: grid.layers as i32, side: grid.side, step: grid.step, min: grid.min as i32, center: grid.center as i32 };
                for (li, v) in g2.inp.iter_mut().enumerate() {
                    *v = c.f[li / 2][li % 2];
                }
                for (o, v) in g2.val.iter_mut().enumerate() {
                    *v = c.f[o][2];
                }
                let (mut wp, mut nn, mut tp, mut op, mut cp, mut capv) = (wb.ptr, nin, t18.ptr, wb2.ptr, count.ptr, a_cap as u32);
                let mut a = args!(g2, wp, nn, tp, op, cp, capv);
                l.launch("count2", nin.div_ceil(8).min(sms * 16), 256, 0, &mut a)?;
                let kept = l.download(&count, 1)?[0];
                if kept as usize > a_cap {
                    return Err(format!("count2: {kept} past the buffer's {a_cap}"));
                }
                stats[7 + 2 * gi][0] += nin as u64;
                stats[7 + 2 * gi][1] += kept as u64;
                let mut next_win: Vec<[i32; 3]> = l.download(&wb2, 3 * kept as usize)?.chunks(3).map(|w| [w[0], w[1], w[2]]).collect();
                next_win.sort();
                cur = next_win.into_iter().flatten().collect();
            }
            lap(&mut stats[7], &mut t);
            if !cur.is_empty() {
                found.extend(cur.chunks(3).map(|w| (tseeds[w[0] as usize], w[1] * 4, w[2] * 4)));
            }
        }
    })();
    for b in [sout, sb] {
        l.free(b);
    }
    for b in [wa, wa2, wb, wb2] {
        l.free(b);
    }
    for (p, o) in ta.into_iter().chain(tb) {
        l.free(p);
        l.free(o);
    }
    l.free(t18);
    l.free(wm);
    l.free(count);
    run.map(|()| (stats, found))
}

/// `commission::search` with the stages through `filter_2_01b` on the GPU, batches of 2^32
/// seeds on `GPU_PIPES` (default 3) pipelines at once, each its own stream (one's seed filter
/// keeps the ALU pipe busy while another's later stages use the FMA pipe and shared memory); the
/// CPU's seed filter on `GPU_CPU_FILTER` (default `threads` - 10: 12 of the A100 box's 22, the
/// best of 12, 14, 17 and 19 measured) workers taking blocks of the same
/// range, their seeds through one more pipeline; and the rest on `threads` - 1 CPU threads beside
/// them: the same stage counts and finds (`check_search`). Stage times are the pipelines' wall
/// times summed (the CPU tail's in 2a, the workers' filter_seeds in theirs).
pub fn search(g: &Gpu, base: i64, n: u64, threads: usize) -> Result<crate::commission::Report, String> {
    let pipes: usize = std::env::var("GPU_PIPES").ok().and_then(|v| v.parse().ok()).unwrap_or(3);
    let cpu: usize = std::env::var("GPU_CPU_FILTER").ok().and_then(|v| v.parse().ok()).unwrap_or(threads.saturating_sub(10));
    let flat = |k: &crate::commission::Kernel| -> Vec<f32> { k.iter().flatten().flatten().flatten().copied().collect() };
    let (ka, kb) = (g.alloc::<f32>(1152)?, g.alloc::<f32>(1152)?);
    g.upload(&ka, &flat(&crate::commission::kernels::A))?;
    g.upload(&kb, &flat(&crate::commission::kernels::B))?;
    let mut r = crate::commission::Report { stats: [[0; 3]; 14], found: Vec::new(), seeds: n, threads, secs: 0.0 };
    let t0 = std::time::Instant::now();
    // the CPU's stages (2a..2d) on a worker, beside the GPU's batches
    let (tx, rx) = std::sync::mpsc::channel::<Vec<(i64, i32, i32)>>();
    let tail_threads = threads.saturating_sub(1).max(1);
    let next = std::sync::atomic::AtomicU64::new(0);
    let c = crate::commission::Config::default();
    let (gpu_parts, tail) = std::thread::scope(|s| {
        let c = &c;
        let worker = s.spawn(move || {
            let (mut st_all, mut found_all) = ([[0u64; 3]; 14], Vec::new());
            for by in rx {
                let t = std::time::Instant::now();
                let groups: Vec<&[(i64, i32, i32)]> = by.chunk_by(|a, b| a.0 == b.0).collect();
                let next = std::sync::atomic::AtomicUsize::new(0);
                let parts: Vec<Part> = std::thread::scope(|s2| {
                    let hs: Vec<_> = (0..tail_threads)
                        .map(|_| {
                            let (groups, next) = (&groups, &next);
                            s2.spawn(move || {
                                let (mut st, mut found, mut b) = ([[0u64; 3]; 14], Vec::new(), Vec::new());
                                loop {
                                    let i = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                                    let Some(gr) = groups.get(i) else { break };
                                    b.clear();
                                    b.extend(gr.iter().map(|&(_, x, z)| (x, z)));
                                    crate::commission::tail(c, gr[0].0, &mut b, &mut st, &mut found);
                                }
                                (st, found)
                            })
                        })
                        .collect();
                    hs.into_iter().map(|h| h.join().unwrap()).collect()
                });
                for (st, found) in parts {
                    for (a, b) in st_all.iter_mut().zip(st) {
                        a[0] += b[0];
                        a[1] += b[1];
                    }
                    found_all.extend(found);
                }
                st_all[7][2] += t.elapsed().as_nanos() as u64;
            }
            (st_all, found_all)
        });
        let hs: Vec<_> = (0..pipes.max(1))
            .map(|_| {
                let (tx, next, ka, kb) = (tx.clone(), &next, &ka, &kb);
                s.spawn(move || -> Result<Part, String> {
                    g.bind()?;
                    let l = g.new_lane()?;
                    pipe(&l, ka, kb, base, n, Src::Range(next), tx)
                })
            })
            .collect();
        // the CPU's seed filter on `cpu` workers, in blocks of CBLOCK seeds from the same range,
        // its seeds through one more pipeline (`Src::Seeds`)
        let (stx, srx) = std::sync::mpsc::channel::<Vec<i64>>();
        let seeds_pipe = (cpu > 0).then(|| {
            let (tx, ka, kb) = (tx.clone(), &ka, &kb);
            s.spawn(move || -> Result<Part, String> {
                g.bind()?;
                let l = g.new_lane()?;
                pipe(&l, ka, kb, base, n, Src::Seeds(srx), tx)
            })
        });
        let workers: Vec<_> = (0..cpu)
            .map(|_| {
                let (stx, next) = (stx.clone(), &next);
                s.spawn(move || {
                    const CBLOCK: u64 = 1 << 24;
                    let (mut sf, mut st, mut kept) = (crate::commission::SeedFilter::new(c), [0u64; 3], Vec::new());
                    loop {
                        let lo = next.fetch_add(CBLOCK, std::sync::atomic::Ordering::Relaxed);
                        if lo >= n {
                            return st;
                        }
                        let hi = (lo + CBLOCK).min(n);
                        let t = std::time::Instant::now();
                        // in runs of 256 seeds from multiples of 256, as `commission::search`
                        let mut s0 = lo;
                        while s0 < hi {
                            let seed = base.wrapping_add(s0 as i64);
                            let len = (256 - (seed as u64 & 255)).min(hi - s0);
                            sf.run(c, seed, len as usize, &mut kept);
                            s0 += len;
                        }
                        st[0] += hi - lo;
                        st[1] += kept.len() as u64;
                        st[2] += t.elapsed().as_nanos() as u64;
                        if !kept.is_empty() && stx.send(std::mem::take(&mut kept)).is_err() {
                            return st;
                        }
                    }
                })
            })
            .collect();
        drop((tx, stx));
        let mut parts: Vec<Result<Part, String>> = hs.into_iter().map(|h| h.join().unwrap()).collect();
        let mut by_cpu = [0u64; 3];
        for w in workers {
            let st = w.join().unwrap();
            for (a, b) in by_cpu.iter_mut().zip(st) {
                *a += b;
            }
            parts.push(Ok((std::array::from_fn(|i| if i == 0 { st } else { [0; 3] }), Vec::new())));
        }
        if std::env::var_os("GPU_STATS").is_some() {
            eprintln!("CPU seed filter: {} workers, {} seeds -> {} ({:.1}% of the range, {:.2} G seeds/s a worker)", cpu, by_cpu[0], by_cpu[1], 100.0 * by_cpu[0] as f64 / n.max(1) as f64, by_cpu[0] as f64 / by_cpu[2].max(1) as f64);
        }
        if let Some(h) = seeds_pipe {
            parts.push(h.join().unwrap());
        }
        (parts, worker.join().unwrap())
    });
    for p in gpu_parts {
        let (st, found) = p?;
        for (a, b) in r.stats.iter_mut().zip(st) {
            for (x, y) in a.iter_mut().zip(b) {
                *x += y;
            }
        }
        r.found.extend(found);
    }
    for (a, b) in r.stats.iter_mut().zip(tail.0) {
        for (x, y) in a.iter_mut().zip(b) {
            *x += y;
        }
    }
    r.found.extend(tail.1);
    g.free(ka);
    g.free(kb);
    r.found.sort();
    r.secs = t0.elapsed().as_secs_f64();
    Ok(r)
}

/// Whether `search` on the GPU and `commission::search` on every CPU thread count and find the
/// same over base..base + n: a line to print (and the two reports' stage tables).
pub fn check_search(g: &Gpu, base: i64, n: u64) -> Result<String, String> {
    let threads = std::thread::available_parallelism().map_or(8, |n| n.get());
    let gr = search(g, base, n, threads)?;
    let cr = crate::commission::search(base, n, threads);
    let table = |r: &crate::commission::Report| -> String {
        crate::commission::STAGES.iter().zip(&r.stats).map(|(s, v)| format!("  {s:<20} {:>16} -> {:>12}  {:9.3} s\n", v[0], v[1], v[2] as f64 / 1e9)).collect()
    };
    let same = gr.stats.iter().zip(&cr.stats).all(|(a, b)| a[0] == b[0] && a[1] == b[1]) && gr.found == cr.found;
    let head = format!(
        "{n} seeds from {base}: GPU {:.3} s ({:.2} G seeds/s), CPU {threads} threads {:.3} s ({:.2} G seeds/s); stage counts and {} finds {}",
        gr.secs,
        n as f64 / gr.secs / 1e9,
        cr.secs,
        n as f64 / cr.secs / 1e9,
        gr.found.len(),
        if same { "IDENTICAL" } else { "DIFFER" }
    );
    let msg = format!("{head}\nGPU:\n{}CPU (thread seconds):\n{}", table(&gr), table(&cr));
    if same {
        Ok(msg)
    } else {
        Err(msg)
    }
}

#[cfg(test)]
mod tests {
    use super::is_builtins_soname;

    #[test]
    fn the_builtins_preloaded_are_the_soname_files_of_cuda_12() {
        // the names in a CUDA 12.8 lib64 next to CUDA 13's
        assert!(is_builtins_soname("libnvrtc-builtins.so.12.8"));
        assert!(is_builtins_soname("libnvrtc-builtins.so.12.10"));
        for other in ["libnvrtc-builtins.so.12.8.93", "libnvrtc-builtins.so", "libnvrtc-builtins.so.12.", "libnvrtc-builtins.alt.so.12.8", "libnvrtc-builtins.so.13.0", "libnvrtc-builtins_static.a", "libnvrtc.so.12"] {
            assert!(!is_builtins_soname(other), "{other}");
        }
    }
}
