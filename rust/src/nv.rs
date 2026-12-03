//! Minimal bindings to NVIDIA's Video Effects runtime (NVVideoEffects.dll, NVCVImage.dll).
//! Declarations follow the MIT-licensed headers of github.com/NVIDIA-Maxine/Maxine-VFX-SDK.
//! The DLLs themselves are NVIDIA's and are never shipped with this program.

use anyhow::{anyhow, bail, Context, Result};
use libloading::os::windows::{Library, LOAD_LIBRARY_SEARCH_SYSTEM32, LOAD_WITH_ALTERED_SEARCH_PATH};
use std::ffi::{c_char, c_int, c_uint, c_void, CStr, CString};
use std::path::Path;
use std::ptr;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Arc, Once};

type Status = c_int;

/// Once CUDA has crashed, freeing anything can take the process down, so it is leaked instead.
static BROKEN: AtomicBool = AtomicBool::new(false);

fn broken(what: String) -> anyhow::Error {
    BROKEN.store(true, Relaxed);
    GpuBroken(what).into()
}
type Handle = *mut c_void;
type Stream = *mut c_void;

const RGBA: c_int = 6;
const U8: c_int = 1;
const CHUNKY: c_uint = 0;
const CPU: c_uint = 0;
const GPU: c_uint = 1;

/// Mirrors `NvCVImage`.
#[repr(C)]
pub struct Image {
    width: c_uint,
    height: c_uint,
    pitch: c_int,
    pixel_format: c_int,
    component_type: c_int,
    pixel_bytes: u8,
    component_bytes: u8,
    num_components: u8,
    planar: u8,
    gpu_mem: u8,
    colorspace: u8,
    reserved: [u8; 2],
    pixels: *mut c_void,
    delete_ptr: *mut c_void,
    delete_proc: *mut c_void,
    buffer_bytes: u64,
}

struct Api {
    create: unsafe extern "C" fn(*const c_char, *mut Handle) -> Status,
    destroy: unsafe extern "C" fn(Handle),
    set_u32: unsafe extern "C" fn(Handle, *const c_char, c_uint) -> Status,
    set_f32: unsafe extern "C" fn(Handle, *const c_char, f32) -> Status,
    set_image: unsafe extern "C" fn(Handle, *const c_char, *mut Image) -> Status,
    set_stream: unsafe extern "C" fn(Handle, *const c_char, Stream) -> Status,
    load: unsafe extern "C" fn(Handle) -> Status,
    run: unsafe extern "C" fn(Handle, c_int) -> Status,
    alloc: unsafe extern "C" fn(*mut Image, c_uint, c_uint, c_int, c_int, c_uint, c_uint, c_uint) -> Status,
    dealloc: unsafe extern "C" fn(*mut Image),
    transfer: unsafe extern "C" fn(*const Image, *mut Image, f32, Stream, *mut Image) -> Status,
    error_string: unsafe extern "C" fn(Status) -> *const c_char,
    cu_ctx_synchronize: unsafe extern "C" fn() -> c_int,
    // Keep the libraries loaded for as long as the function pointers live.
    _libs: [Library; 3],
}

/// CUDA errors after which the context stays unusable until the process restarts.
#[derive(Debug)]
pub struct GpuBroken(pub String);
impl std::fmt::Display for GpuBroken {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        write!(f, "the GPU's AI processing crashed ({})", self.0)
    }
}
impl std::error::Error for GpuBroken {}

#[derive(Clone)]
pub struct Runtime(Arc<Api>);

impl Runtime {
    /// `libs` is the folder holding NVIDIA's DLLs. Must be called on the thread that runs effects.
    pub fn load(libs: &Path) -> Result<Runtime> {
        unsafe {
            static PREPARE: Once = Once::new();
            PREPARE.call_once(|| {
                let mut joined = libs.as_os_str().to_owned();
                joined.push(";");
                joined.push(std::env::var_os("PATH").unwrap_or_default());
                std::env::set_var("PATH", joined);
            });

            let open = |p: &Path| {
                Library::load_with_flags(p, LOAD_WITH_ALTERED_SEARCH_PATH)
                    .with_context(|| format!("could not load {} (is the Microsoft Visual C++ runtime installed?)", p.display()))
            };
            let cuda = Library::load_with_flags("nvcuda.dll", LOAD_LIBRARY_SEARCH_SYSTEM32).context("no NVIDIA driver found (nvcuda.dll)")?;
            let cvimage = open(&libs.join("NVCVImage.dll"))?;
            let effects = open(&libs.join("NVVideoEffects.dll"))?;

            // The effects use CUDA's primary context; make it current on this thread.
            let init: unsafe extern "C" fn(c_uint) -> c_int = *cuda.get(b"cuInit\0")?;
            let get: unsafe extern "C" fn(*mut c_int, c_int) -> c_int = *cuda.get(b"cuDeviceGet\0")?;
            let retain: unsafe extern "C" fn(*mut *mut c_void, c_int) -> c_int = *cuda.get(b"cuDevicePrimaryCtxRetain\0")?;
            let current: unsafe extern "C" fn(*mut c_void) -> c_int = *cuda.get(b"cuCtxSetCurrent\0")?;
            let (mut device, mut context) = (0, ptr::null_mut());
            let codes = [init(0), get(&mut device, 0), retain(&mut context, device), current(context)];
            if codes.iter().any(|&c| c != 0) {
                bail!("CUDA could not start (codes {codes:?})");
            }

            static PIN: Once = Once::new();
            PIN.call_once(|| {
                for name in ["NVCVImage.dll", "NVVideoEffects.dll"] {
                    std::mem::forget(open(&libs.join(name)));
                }
            });

            macro_rules! f {
                ($lib:expr, $name:literal) => {
                    *$lib.get(concat!($name, "\0").as_bytes()).context($name)?
                };
            }
            Ok(Runtime(Arc::new(Api {
                create: f!(effects, "NvVFX_CreateEffect"),
                destroy: f!(effects, "NvVFX_DestroyEffect"),
                set_u32: f!(effects, "NvVFX_SetU32"),
                set_f32: f!(effects, "NvVFX_SetF32"),
                set_image: f!(effects, "NvVFX_SetImage"),
                set_stream: f!(effects, "NvVFX_SetCudaStream"),
                load: f!(effects, "NvVFX_Load"),
                run: f!(effects, "NvVFX_Run"),
                alloc: f!(cvimage, "NvCVImage_Alloc"),
                dealloc: f!(cvimage, "NvCVImage_Dealloc"),
                transfer: f!(cvimage, "NvCVImage_Transfer"),
                error_string: f!(cvimage, "NvCV_GetErrorStringFromCode"),
                cu_ctx_synchronize: f!(cuda, "cuCtxSynchronize"),
                _libs: [cuda, cvimage, effects],
            })))
        }
    }

    fn check(&self, status: Status, what: &str) -> Result<()> {
        if status == 0 {
            return Ok(());
        }
        let pointer = unsafe { (self.0.error_string)(status) };
        let text = if pointer.is_null() {
            "unknown error".into()
        } else {
            unsafe { CStr::from_ptr(pointer) }.to_string_lossy().into_owned()
        };
        // Ask CUDA itself whether the context survived.
        let cuda = unsafe { (self.0.cu_ctx_synchronize)() };
        if cuda != 0 {
            return Err(broken(format!("{what}: {text}, CUDA {cuda}")));
        }
        Err(anyhow!("{what}: {text} ({status})"))
    }

    fn image(&self, w: u32, h: u32, format: c_int, kind: c_int, layout: c_uint, space: c_uint) -> Result<Buffer> {
        let mut image: Box<Image> = Box::new(unsafe { std::mem::zeroed() });
        let status = unsafe { (self.0.alloc)(&mut *image, w, h, format, kind, layout, space, 0) };
        self.check(status, &format!("allocating a {w}x{h} image"))?;
        Ok(Buffer { rt: self.clone(), image })
    }

    /// A frame in GPU memory in the layout both effects take: 8-bit RGBA.
    pub fn gpu_frame(&self, w: u32, h: u32) -> Result<Buffer> {
        self.image(w, h, RGBA, U8, CHUNKY, GPU)
    }

    fn transfer(&self, src: &Image, dst: &mut Image, scale: f32, staging: &mut Image) -> Result<()> {
        let status = unsafe { (self.0.transfer)(src, dst, scale, ptr::null_mut(), staging) };
        self.check(status, "copying a frame")
    }
}

pub struct Buffer {
    rt: Runtime,
    image: Box<Image>,
}

impl Buffer {
    pub fn size(&self) -> (u32, u32) {
        (self.image.width, self.image.height)
    }
}

impl Drop for Buffer {
    fn drop(&mut self) {
        if !BROKEN.load(Relaxed) {
            unsafe { (self.rt.0.dealloc)(&mut *self.image) }
        }
    }
}

/// Moves RGBA8 frames between ordinary memory and GPU frames.
pub struct Transfer {
    rt: Runtime,
    staging: Box<Image>,
}

impl Transfer {
    pub fn new(rt: &Runtime) -> Transfer {
        Transfer { rt: rt.clone(), staging: Box::new(unsafe { std::mem::zeroed() }) }
    }

    fn host(&self, pixels: *mut u8, w: u32, h: u32) -> Image {
        Image {
            width: w,
            height: h,
            pitch: w as c_int * 4,
            pixel_format: RGBA,
            component_type: U8,
            pixel_bytes: 4,
            component_bytes: 1,
            num_components: 4,
            planar: CHUNKY as u8,
            gpu_mem: CPU as u8,
            colorspace: 0,
            reserved: [0; 2],
            pixels: pixels as *mut c_void,
            delete_ptr: ptr::null_mut(),
            delete_proc: ptr::null_mut(),
            buffer_bytes: w as u64 * h as u64 * 4,
        }
    }

    pub fn upload(&mut self, rgba: &[u8], dst: &mut Buffer) -> Result<()> {
        let (w, h) = dst.size();
        if rgba.len() != (w * h * 4) as usize {
            bail!("frame is {} bytes, expected {w}x{h}", rgba.len());
        }
        let source = self.host(rgba.as_ptr() as *mut u8, w, h);
        self.rt.transfer(&source, &mut dst.image, 1.0, &mut self.staging)
    }

    pub fn download(&mut self, src: &Buffer, rgba: &mut Vec<u8>) -> Result<()> {
        let (w, h) = src.size();
        rgba.resize((w * h * 4) as usize, 255);
        let mut target = self.host(rgba.as_mut_ptr(), w, h);
        self.rt.transfer(&src.image, &mut target, 1.0, &mut self.staging)
    }

    /// GPU to GPU copy of two frames of the same size.
    pub fn copy(&mut self, src: &Buffer, dst: &mut Buffer) -> Result<()> {
        self.rt.transfer(&src.image, &mut dst.image, 1.0, &mut self.staging)
    }
}

impl Drop for Transfer {
    fn drop(&mut self) {
        if !BROKEN.load(Relaxed) {
            unsafe { (self.rt.0.dealloc)(&mut *self.staging) }
        }
    }
}

struct Effect {
    rt: Runtime,
    handle: Handle,
}

impl Effect {
    fn new(rt: &Runtime, selector: &str) -> Result<Effect> {
        let name = CString::new(selector)?;
        let mut handle = ptr::null_mut();
        let status = unsafe { (rt.0.create)(name.as_ptr(), &mut handle) };
        rt.check(status, &format!("creating {selector}"))?;
        let effect = Effect { rt: rt.clone(), handle };
        let status = unsafe { (rt.0.set_stream)(handle, c"CudaStream".as_ptr(), ptr::null_mut()) };
        rt.check(status, "setting the CUDA stream")?;
        Ok(effect)
    }

    fn u32(&self, name: &CStr, value: u32) -> Result<()> {
        let status = unsafe { (self.rt.0.set_u32)(self.handle, name.as_ptr(), value) };
        self.rt.check(status, &name.to_string_lossy())
    }

    fn image(&self, name: &CStr, buffer: &Buffer) -> Result<()> {
        // The effect copies the descriptor; the pixels stay owned by `buffer`.
        let status = unsafe {
            (self.rt.0.set_image)(self.handle, name.as_ptr(), &*buffer.image as *const Image as *mut Image)
        };
        self.rt.check(status, &name.to_string_lossy())
    }

    fn load(&self) -> Result<()> {
        self.rt.check(unsafe { (self.rt.0.load)(self.handle) }, "loading the model")
    }

    fn run(&self) -> Result<()> {
        self.rt.check(unsafe { (self.rt.0.run)(self.handle, 0) }, "running the model")?;
        let code = unsafe { (self.rt.0.cu_ctx_synchronize)() };
        if code != 0 {
            return Err(broken(format!("CUDA {code}")));
        }
        Ok(())
    }
}

impl Drop for Effect {
    fn drop(&mut self) {
        if !BROKEN.load(Relaxed) {
            unsafe { (self.rt.0.destroy)(self.handle) }
        }
    }
}

/// RTX Video Super Resolution. `quality` uses NVIDIA's QualityLevel numbers.
pub struct SuperRes {
    effect: Effect,
    // The SDK keeps pointers to these, so they live as long as the effect.
    pub input: Buffer,
    pub output: Buffer,
}

impl SuperRes {
    pub fn new(rt: &Runtime, input: (u32, u32), output: (u32, u32), quality: u32) -> Result<SuperRes> {
        let effect = Effect::new(rt, "VideoSuperRes")?;
        let src = rt.gpu_frame(input.0, input.1)?;
        let dst = rt.gpu_frame(output.0, output.1)?;
        effect.image(c"SrcImage0", &src)?;
        effect.image(c"DstImage0", &dst)?;
        effect.u32(c"QualityLevel", quality)?;
        let status = unsafe { (rt.0.set_f32)(effect.handle, c"Strength".as_ptr(), 1.0) };
        rt.check(status, "Strength")?;
        effect.load()?;
        Ok(SuperRes { effect, input: src, output: dst })
    }

    pub fn run(&mut self) -> Result<()> {
        self.effect.run()
    }
}

/// NVIDIA Video Frame Generation: frames between `previous` and `current`.
pub struct FrameGen {
    effect: Effect,
    pub previous: Buffer,
    pub current: Buffer,
    pub output: Buffer,
}

impl FrameGen {
    pub fn new(rt: &Runtime, w: u32, h: u32, mode: u32, multiplier: u32) -> Result<FrameGen> {
        let effect = Effect::new(rt, "VideoFrameGeneration")?;
        let previous = rt.gpu_frame(w, h)?;
        let current = rt.gpu_frame(w, h)?;
        let output = rt.gpu_frame(w, h)?;
        effect.image(c"SrcImage0", &previous)?;
        effect.image(c"SrcImage1", &current)?;
        effect.u32(c"InputWidth", w)?;
        effect.u32(c"InputHeight", h)?;
        effect.u32(c"Mode", mode)?;
        // NVIDIA's own sample sets this before loading.
        effect.u32(c"FrameMultiplier", multiplier)?;
        effect.u32(c"AutomaticShotChangeDetectionEnabled", 1)?;
        effect.load()?;
        effect.image(c"DstImage0", &output)?;
        Ok(FrameGen { effect, previous, current, output })
    }

    /// Makes `current` the next pair's `previous`. Call before uploading a new current frame.
    pub fn advance(&mut self) -> Result<()> {
        std::mem::swap(&mut self.previous, &mut self.current);
        self.effect.image(c"SrcImage0", &self.previous)?;
        self.effect.image(c"SrcImage1", &self.current)
    }

    /// Frame `index` of `multiplier - 1` generated frames (1-based), written to `output`.
    pub fn run(&mut self, index: u32, multiplier: u32) -> Result<()> {
        self.effect.u32(c"FrameMultiplier", multiplier)?;
        self.effect.u32(c"ShotChange", 0)?;
        self.effect.u32(c"FrameIndex", index)?;
        self.effect.run()
    }
}
