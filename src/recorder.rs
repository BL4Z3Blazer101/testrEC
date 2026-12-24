//! Zero-copy GPU recording pipeline:
//!
//!   Windows.Graphics.Capture (GPU frames)
//!     -> D3D11 video processor (crop / scale / BGRA->NV12 entirely on the GPU)
//!     -> Media Foundation hardware H.264 encoder (NVENC / Quick Sync / AMF)
//!     -> MP4 (+ AAC audio from WASAPI)
//!
//! Frames never touch the CPU on the main path. If the GPU path fails (odd driver, VM...) the
//! recorder transparently restarts in "compatibility mode" (CPU read-back, still hardware
//! encoder when available, software encoder otherwise).

use std::mem::ManuallyDrop;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use windows::core::{w, IInspectable, Interface, Result, PCWSTR};
use windows::Foundation::TypedEventHandler;
use windows::Graphics::Capture::{Direct3D11CaptureFramePool, GraphicsCaptureItem};
use windows::Graphics::DirectX::Direct3D11::IDirect3DDevice;
use windows::Graphics::DirectX::DirectXPixelFormat;
use windows::Win32::Foundation::{HMODULE, HWND, RECT, WAIT_OBJECT_0};
use windows::Win32::Graphics::Direct3D::*;
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::Graphics::Dxgi::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::{CoInitializeEx, CoTaskMemFree, CoUninitialize, COINIT_MULTITHREADED};
use windows::Win32::System::Threading::{
    GetCurrentThread, SetThreadPriority, WaitForMultipleObjects, INFINITE, THREAD_PRIORITY_ABOVE_NORMAL,
};
use windows::Win32::System::WinRT::Direct3D11::{CreateDirect3D11DeviceFromDXGIDevice, IDirect3DDxgiInterfaceAccess};
use windows::Win32::System::WinRT::Graphics::Capture::IGraphicsCaptureItemInterop;

use crate::pacer::Pacer;
use crate::util::{wide, Event, Timer};

/// Upper bound for the recording frame rate (the monitor's refresh rate is used up to this).
pub const MAX_FPS: u32 = 144;
/// Current frame-rate cap; lowered on retry if the hardware encoder rejects the native rate.
pub static FPS_CAP: AtomicU32 = AtomicU32::new(MAX_FPS);
/// Hardware H.264 encoders generally top out around 4096 px.
const MAX_DIM: u32 = 4096;
/// H.264 level 5.2 (the highest hardware encoders support) allows 2,073,600 macroblocks/s.
const H264_L52_MBPS: u64 = 2_073_600;

#[derive(Clone, Copy)]
pub enum Target {
    /// A whole monitor, optionally cropped to a rectangle (relative to the monitor's top-left).
    Monitor { hmon: isize, crop: Option<RECT> },
    /// A single window.
    Window(isize),
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum AudioMode {
    System,
    SystemAndMic,
    None,
}

#[derive(Clone, Copy)]
pub struct Options {
    pub audio: AudioMode,
    /// Fragmented MP4: the file stays playable even if the app/PC dies mid-recording.
    pub fragmented: bool,
    /// Force the CPU read-back path.
    pub compat: bool,
    /// Encode HEVC (H.265) while recording: roughly half the file size at the same quality.
    pub hevc: bool,
    /// Smaller files: about 60 % lower bitrate (roughly 2.5x smaller), for quick captures.
    pub small: bool,
}

// ---------------------------------------------------------------- live statistics (for the UI)

pub struct Stats {
    frames: AtomicU64,
    repeats: AtomicU64,
    fps: AtomicU32,
}

pub static STATS: Stats = Stats { frames: AtomicU64::new(0), repeats: AtomicU64::new(0), fps: AtomicU32::new(0) };

impl Stats {
    pub fn frames(&self) -> u64 {
        self.frames.load(Ordering::Relaxed)
    }
    pub fn repeats(&self) -> u64 {
        self.repeats.load(Ordering::Relaxed)
    }
    pub fn target_fps(&self) -> u32 {
        self.fps.load(Ordering::Relaxed)
    }
    fn reset(&self) {
        self.frames.store(0, Ordering::Relaxed);
        self.repeats.store(0, Ordering::Relaxed);
    }
}

// ---------------------------------------------------------------- shared writer

/// Thread-safe wrapper around the MF sink writer (video + audio threads both write to it).
pub struct SharedWriter(Mutex<IMFSinkWriter>);

// The sink writer is only ever touched while holding the mutex.
unsafe impl Send for SharedWriter {}
unsafe impl Sync for SharedWriter {}

impl SharedWriter {
    pub fn write(&self, stream: u32, sample: &IMFSample) -> Result<()> {
        let w = self.0.lock().unwrap();
        unsafe { w.WriteSample(stream, sample) }
    }
}

/// COM interfaces are free-threaded here (multithread-protected D3D device, MTA threads),
/// but windows-rs does not mark them `Send`; this opt-in wrapper does.
struct SendBox<T>(T);
unsafe impl<T> Send for SendBox<T> {}
unsafe impl<T> Sync for SendBox<T> {}
impl<T> SendBox<T> {
    fn get(&self) -> &T {
        &self.0
    }
}

/// Makes sure the audio thread stops even if the video loop bails out with an error.
struct StopOnDrop(Arc<AtomicBool>);
impl Drop for StopOnDrop {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Relaxed);
    }
}

// ---------------------------------------------------------------- latest captured frame

#[derive(Clone)]
struct Snapshot {
    tex: ID3D11Texture2D,
    generation: u64, // bumps when the texture is re-created
    seq: u64,        // bumps on every new frame
    w: u32,
    h: u32,
    arrived: i64, // 100 ns since start
}

struct Latest {
    tex: Option<ID3D11Texture2D>,
    w: u32,
    h: u32,
    generation: u64,
    seq: u64,
    arrived: i64,
}

impl Latest {
    fn snapshot(&self) -> Option<Snapshot> {
        self.tex.as_ref().map(|t| Snapshot {
            tex: t.clone(),
            generation: self.generation,
            seq: self.seq,
            w: self.w,
            h: self.h,
            arrived: self.arrived,
        })
    }
}

struct Handler {
    latest: Arc<Mutex<Latest>>,
    ctx: ID3D11DeviceContext,
    device: ID3D11Device,
    winrt_dev: IDirect3DDevice,
    pool_size: Arc<Mutex<(i32, i32)>>,
    event: Arc<Event>,
    start: Instant,
}

fn now100(start: &Instant) -> i64 {
    (start.elapsed().as_nanos() / 100) as i64
}

// ---------------------------------------------------------------- small helpers

fn pack(hi: u32, lo: u32) -> u64 {
    ((hi as u64) << 32) | lo as u64
}

fn refresh_rate(hmon: HMONITOR) -> u32 {
    unsafe {
        let mut mi = MONITORINFOEXW::default();
        mi.monitorInfo.cbSize = std::mem::size_of::<MONITORINFOEXW>() as u32;
        if GetMonitorInfoW(hmon, &mut mi as *mut _ as *mut MONITORINFO).as_bool() {
            let mut dm = DEVMODEW::default();
            dm.dmSize = std::mem::size_of::<DEVMODEW>() as u16;
            if EnumDisplaySettingsW(PCWSTR(mi.szDevice.as_ptr()), ENUM_CURRENT_SETTINGS, &mut dm).as_bool() {
                let f = dm.dmDisplayFrequency;
                if f > 1 {
                    return f;
                }
            }
        }
    }
    60
}

/// Output size: even numbers, capped at MAX_DIM, aspect ratio preserved.
fn fit_dims(w: i32, h: i32) -> (u32, u32) {
    let (mut w, mut h) = (w.max(2) as f64, h.max(2) as f64);
    let mut s = (MAX_DIM as f64 / w).min(MAX_DIM as f64 / h).min(1.0);
    // Optional resolution cap from settings.ini (max_height, e.g. 1080); 0 = no cap.
    let max_h = crate::settings::number("max_height", 0);
    if max_h > 0 {
        s = s.min(max_h as f64 / h);
    }
    w *= s;
    h *= s;
    (((w as u32) & !1).max(2), ((h as u32) & !1).max(2))
}

/// Frame rate we can actually record: the monitor's refresh rate, limited by MAX_FPS and by
/// what H.264 level 5.2 hardware can encode at this resolution (e.g. 4K -> ~64 fps). If the
/// refresh rate is too high we use an even divisor (144 Hz 4K -> 48 fps) so frames drop evenly.
fn choose_fps(refresh: u32, w: u32, h: u32) -> u32 {
    let mbs = (((w + 15) / 16) as u64) * (((h + 15) / 16) as u64);
    let level_cap = ((H264_L52_MBPS / mbs.max(1)) as u32).max(10);
    let capped = refresh.min(FPS_CAP.load(Ordering::Relaxed)).max(1);
    if capped <= level_cap {
        capped
    } else {
        let n = (capped + level_cap - 1) / level_cap;
        ((capped + n / 2) / n).max(1)
    }
}

fn utf16_to_string(s: &[u16]) -> String {
    let n = s.iter().position(|&c| c == 0).unwrap_or(s.len());
    String::from_utf16_lossy(&s[..n])
}

/// Name of the first hardware H.264 encoder, if the system has one.
fn hw_encoder_name() -> Option<String> {
    unsafe {
        let info = MFT_REGISTER_TYPE_INFO { guidMajorType: MFMediaType_Video, guidSubtype: MFVideoFormat_H264 };
        let mut arr: *mut Option<IMFActivate> = std::ptr::null_mut();
        let mut n = 0u32;
        MFTEnumEx(
            MFT_CATEGORY_VIDEO_ENCODER,
            MFT_ENUM_FLAG_HARDWARE | MFT_ENUM_FLAG_SORTANDFILTER,
            None,
            Some(&info),
            &mut arr,
            &mut n,
        )
        .ok()?;
        if arr.is_null() || n == 0 {
            return None;
        }
        let items = std::slice::from_raw_parts_mut(arr, n as usize);
        let mut name = String::from("hardware H.264 encoder");
        if let Some(a) = items[0].as_ref() {
            let mut p = windows::core::PWSTR::null();
            let mut len = 0u32;
            if a.GetAllocatedString(&MFT_FRIENDLY_NAME_Attribute, &mut p, &mut len).is_ok() && !p.is_null() {
                name = String::from_utf16_lossy(p.as_wide());
                CoTaskMemFree(Some(p.0 as *const _));
            }
        }
        for it in items.iter_mut() {
            drop(it.take());
        }
        CoTaskMemFree(Some(arr as *const _));
        Some(name)
    }
}

/// The GPU that actually drives the monitor (important on laptops with iGPU + dGPU: capturing
/// on the wrong adapter forces cross-GPU copies).
unsafe fn adapter_for_monitor(hmon: HMONITOR) -> Option<(IDXGIAdapter, String)> {
    let factory: IDXGIFactory1 = CreateDXGIFactory1().ok()?;
    let mut i = 0;
    while let Ok(a) = factory.EnumAdapters1(i) {
        let mut j = 0;
        while let Ok(o) = a.EnumOutputs(j) {
            if let Ok(d) = o.GetDesc() {
                if d.Monitor == hmon {
                    let name = a.GetDesc1().map(|d| utf16_to_string(&d.Description)).unwrap_or_default();
                    return Some((a.cast().ok()?, name));
                }
            }
            j += 1;
        }
        i += 1;
    }
    None
}

unsafe fn create_device(hmon: HMONITOR) -> Result<(ID3D11Device, ID3D11DeviceContext, String)> {
    let flags = D3D11_CREATE_DEVICE_BGRA_SUPPORT | D3D11_CREATE_DEVICE_VIDEO_SUPPORT;
    let levels = [D3D_FEATURE_LEVEL_11_1, D3D_FEATURE_LEVEL_11_0];
    if let Some((adapter, name)) = adapter_for_monitor(hmon) {
        let mut dev = None;
        let mut ctx = None;
        let r = D3D11CreateDevice(
            &adapter,
            D3D_DRIVER_TYPE_UNKNOWN,
            HMODULE::default(),
            flags,
            Some(&levels),
            D3D11_SDK_VERSION,
            Some(&mut dev),
            None,
            Some(&mut ctx),
        );
        if r.is_ok() {
            return Ok((dev.unwrap(), ctx.unwrap(), name));
        }
        crate::log!("device on monitor adapter '{name}' failed: {r:?}; using default adapter");
    }
    let mut dev = None;
    let mut ctx = None;
    D3D11CreateDevice(
        None,
        D3D_DRIVER_TYPE_HARDWARE,
        HMODULE::default(),
        flags,
        Some(&levels),
        D3D11_SDK_VERSION,
        Some(&mut dev),
        None,
        Some(&mut ctx),
    )?;
    Ok((dev.unwrap(), ctx.unwrap(), "default adapter".into()))
}

fn make_bgra_copy(device: &ID3D11Device, w: u32, h: u32) -> Result<ID3D11Texture2D> {
    let desc = D3D11_TEXTURE2D_DESC {
        Width: w,
        Height: h,
        MipLevels: 1,
        ArraySize: 1,
        Format: DXGI_FORMAT_B8G8R8A8_UNORM,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Usage: D3D11_USAGE_DEFAULT,
        BindFlags: (D3D11_BIND_SHADER_RESOURCE.0 | D3D11_BIND_RENDER_TARGET.0) as u32,
        CPUAccessFlags: 0,
        MiscFlags: 0,
    };
    let mut t = None;
    unsafe { device.CreateTexture2D(&desc, None, Some(&mut t))? };
    Ok(t.unwrap())
}

// ---------------------------------------------------------------- GPU colour conversion

struct Converter {
    vdev: ID3D11VideoDevice,
    vctx: ID3D11VideoContext,
    venum: ID3D11VideoProcessorEnumerator,
    vp: ID3D11VideoProcessor,
    ring: Vec<(ID3D11Texture2D, ID3D11VideoProcessorOutputView)>,
    slot: usize,
    out_w: u32,
    out_h: u32,
    view: Option<(u64, ID3D11VideoProcessorInputView)>,
}

impl Converter {
    /// `nv12 = true`: output NV12 textures for the hardware encoder. `false`: BGRA (compat path).
    unsafe fn new(
        device: &ID3D11Device,
        ctx: &ID3D11DeviceContext,
        in_w: u32,
        in_h: u32,
        out_w: u32,
        out_h: u32,
        fps: u32,
        nv12: bool,
    ) -> Result<Self> {
        let vdev: ID3D11VideoDevice = device.cast()?;
        let vctx: ID3D11VideoContext = ctx.cast()?;
        let cd = D3D11_VIDEO_PROCESSOR_CONTENT_DESC {
            InputFrameFormat: D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
            InputFrameRate: DXGI_RATIONAL { Numerator: fps, Denominator: 1 },
            InputWidth: in_w,
            InputHeight: in_h,
            OutputFrameRate: DXGI_RATIONAL { Numerator: fps, Denominator: 1 },
            OutputWidth: out_w,
            OutputHeight: out_h,
            Usage: D3D11_VIDEO_USAGE_PLAYBACK_NORMAL,
        };
        let venum = vdev.CreateVideoProcessorEnumerator(&cd)?;
        let vp = vdev.CreateVideoProcessor(&venum, 0)?;

        // Input: full-range RGB.  Output: BT.709 limited-range YCbCr (NV12) or full-range RGB.
        // Input is screen RGB = full range (0-255).
        vctx.VideoProcessorSetStreamColorSpace(&vp, 0, &D3D11_VIDEO_PROCESSOR_COLOR_SPACE { _bitfield: 1 << 4 });
        // NV12 output = BT.709 matrix (bit 2) + limited range 16-235 (value 2 in bits 4-5), matching
        // the MF_MT_VIDEO_NOMINAL_RANGE we declare. Compat BGRA output = full range.
        let out_cs = if nv12 { (1 << 2) | (2 << 4) } else { 1 << 4 };
        vctx.VideoProcessorSetOutputColorSpace(&vp, &D3D11_VIDEO_PROCESSOR_COLOR_SPACE { _bitfield: out_cs });
        vctx.VideoProcessorSetStreamFrameFormat(&vp, 0, D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE);
        // No automatic filters/enhancements: we want a bit-exact, cheap conversion.
        vctx.VideoProcessorSetStreamAutoProcessingMode(&vp, 0, false);
        let black = D3D11_VIDEO_COLOR {
            Anonymous: D3D11_VIDEO_COLOR_0 { RGBA: D3D11_VIDEO_COLOR_RGBA { R: 0.0, G: 0.0, B: 0.0, A: 1.0 } },
        };
        vctx.VideoProcessorSetOutputBackgroundColor(&vp, false, &black);
        let full = RECT { left: 0, top: 0, right: out_w as i32, bottom: out_h as i32 };
        vctx.VideoProcessorSetOutputTargetRect(&vp, true, Some(&full));

        let (format, ring_len) = if nv12 { (DXGI_FORMAT_NV12, 10) } else { (DXGI_FORMAT_B8G8R8A8_UNORM, 3) };
        // Hardware encoders want the VIDEO_ENCODER bind flag on NV12 input textures; if the
        // driver refuses that combination fall back to plain flags.
        let flag_sets: Vec<u32> = if nv12 {
            vec![
                (D3D11_BIND_RENDER_TARGET.0 | D3D11_BIND_VIDEO_ENCODER.0) as u32,
                (D3D11_BIND_RENDER_TARGET.0 | D3D11_BIND_SHADER_RESOURCE.0) as u32,
            ]
        } else {
            vec![D3D11_BIND_RENDER_TARGET.0 as u32]
        };
        let mk = |bind: u32| D3D11_TEXTURE2D_DESC {
            Width: out_w,
            Height: out_h,
            MipLevels: 1,
            ArraySize: 1,
            Format: format,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: bind,
            CPUAccessFlags: 0,
            MiscFlags: 0,
        };
        let mut bind = flag_sets[0];
        let mut first = None;
        for (i, b) in flag_sets.iter().enumerate() {
            let mut t = None;
            match device.CreateTexture2D(&mk(*b), None, Some(&mut t)) {
                Ok(()) => {
                    bind = *b;
                    first = t;
                    if i > 0 {
                        crate::log!("encoder textures: using fallback bind flags");
                    }
                    break;
                }
                Err(e) if i + 1 == flag_sets.len() => return Err(e),
                Err(_) => {}
            }
        }
        let mut ring = Vec::new();
        for i in 0..ring_len {
            let t = if i == 0 {
                first.take().unwrap()
            } else {
                let mut t = None;
                device.CreateTexture2D(&mk(bind), None, Some(&mut t))?;
                t.unwrap()
            };
            let ovd = D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC {
                ViewDimension: D3D11_VPOV_DIMENSION_TEXTURE2D,
                Anonymous: D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC_0 { Texture2D: D3D11_TEX2D_VPOV { MipSlice: 0 } },
            };
            let mut ov = None;
            vdev.CreateVideoProcessorOutputView(&t, &venum, &ovd, Some(&mut ov))?;
            ring.push((t, ov.unwrap()));
        }
        Ok(Converter { vdev, vctx, venum, vp, ring, slot: 0, out_w, out_h, view: None })
    }

    /// Converts `src` (cropped to `rect`) into the next ring texture and returns its index.
    unsafe fn convert(&mut self, tex: &ID3D11Texture2D, generation: u64, rect: RECT) -> Result<usize> {
        if self.view.as_ref().map(|v| v.0) != Some(generation) {
            let ivd = D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC {
                FourCC: 0,
                ViewDimension: D3D11_VPIV_DIMENSION_TEXTURE2D,
                Anonymous: D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC_0 {
                    Texture2D: D3D11_TEX2D_VPIV { MipSlice: 0, ArraySlice: 0 },
                },
            };
            let mut iv = None;
            crate::log::step(self.vdev.CreateVideoProcessorInputView(tex, &self.venum, &ivd, Some(&mut iv)), "video input view")?;
            self.view = Some((generation, iv.unwrap()));
        }
        // Fit (letterbox) the source rectangle into the fixed output size.
        let (sw, sh) = ((rect.right - rect.left).max(2) as f64, (rect.bottom - rect.top).max(2) as f64);
        let scale = (self.out_w as f64 / sw).min(self.out_h as f64 / sh);
        let (dw, dh) = ((((sw * scale) as i32) & !1).max(2), (((sh * scale) as i32) & !1).max(2));
        let dx = (self.out_w as i32 - dw) / 2;
        let dy = (self.out_h as i32 - dh) / 2;
        let dest = RECT { left: dx, top: dy, right: dx + dw, bottom: dy + dh };
        self.vctx.VideoProcessorSetStreamSourceRect(&self.vp, 0, true, Some(&rect));
        self.vctx.VideoProcessorSetStreamDestRect(&self.vp, 0, true, Some(&dest));

        let stream = D3D11_VIDEO_PROCESSOR_STREAM {
            Enable: true.into(),
            OutputIndex: 0,
            InputFrameOrField: 0,
            PastFrames: 0,
            FutureFrames: 0,
            ppPastSurfaces: std::ptr::null_mut(),
            pInputSurface: ManuallyDrop::new(Some(self.view.as_ref().unwrap().1.clone())),
            ppFutureSurfaces: std::ptr::null_mut(),
            ppPastSurfacesRight: std::ptr::null_mut(),
            pInputSurfaceRight: ManuallyDrop::new(None),
            ppFutureSurfacesRight: std::ptr::null_mut(),
        };
        self.slot = (self.slot + 1) % self.ring.len();
        let mut streams = [stream];
        let r = self.vctx.VideoProcessorBlt(&self.vp, &self.ring[self.slot].1, 0, &streams);
        // Release the extra reference we put in the stream struct.
        ManuallyDrop::drop(&mut streams[0].pInputSurface);
        crate::log::step(r, "video blit")?;
        Ok(self.slot)
    }
}

/// CPU read-back of a BGRA texture into an MF memory buffer (compatibility path only).
struct Readback {
    staging: ID3D11Texture2D,
    w: u32,
    h: u32,
}

impl Readback {
    unsafe fn new(device: &ID3D11Device, w: u32, h: u32) -> Result<Self> {
        let desc = D3D11_TEXTURE2D_DESC {
            Width: w,
            Height: h,
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Usage: D3D11_USAGE_STAGING,
            BindFlags: 0,
            CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
            MiscFlags: 0,
        };
        let mut t = None;
        device.CreateTexture2D(&desc, None, Some(&mut t))?;
        Ok(Readback { staging: t.unwrap(), w, h })
    }

    unsafe fn read(&self, ctx: &ID3D11DeviceContext, src: &ID3D11Texture2D) -> Result<IMFMediaBuffer> {
        ctx.CopyResource(&self.staging, src);
        let mut m = D3D11_MAPPED_SUBRESOURCE::default();
        ctx.Map(&self.staging, 0, D3D11_MAP_READ, 0, Some(&mut m))?;
        let row = (self.w * 4) as usize;
        let size = row * self.h as usize;
        let res = (|| -> Result<IMFMediaBuffer> {
            let buf = MFCreateMemoryBuffer(size as u32)?;
            let mut p = std::ptr::null_mut();
            buf.Lock(&mut p, None, None)?;
            for y in 0..self.h as usize {
                std::ptr::copy_nonoverlapping(
                    (m.pData as *const u8).add(y * m.RowPitch as usize),
                    p.add(y * row),
                    row,
                );
            }
            buf.Unlock()?;
            buf.SetCurrentLength(size as u32)?;
            Ok(buf)
        })();
        ctx.Unmap(&self.staging, 0);
        res
    }
}

// ---------------------------------------------------------------- per-frame pipeline

struct Pipeline {
    gpu: bool,
    ctx: ID3D11DeviceContext,
    conv: Converter,
    rb: Option<Readback>,
    writer: Arc<SharedWriter>,
    vstream: u32,
    interval: i64,
    frame_bytes: u32,
    crop: Option<RECT>,
    last_buf: Option<IMFMediaBuffer>,
    converted_seq: u64,
}

impl Pipeline {
    /// Encodes the newest captured frame (converting it first if it changed) at `ts`.
    unsafe fn emit(&mut self, ts: i64, snap: &Snapshot) -> Result<bool> {
        let changed = self.last_buf.is_none() || snap.seq != self.converted_seq;
        if changed {
            let mut r = self.crop.unwrap_or(RECT { left: 0, top: 0, right: snap.w as i32, bottom: snap.h as i32 });
            r.right = r.right.min(snap.w as i32);
            r.bottom = r.bottom.min(snap.h as i32);
            if r.right - r.left < 2 || r.bottom - r.top < 2 {
                return Ok(false);
            }
            let slot = crate::log::step(self.conv.convert(&snap.tex, snap.generation, r), "colour conversion")?;
            let tex = &self.conv.ring[slot].0;
            let buf = if self.gpu {
                let b = MFCreateDXGISurfaceBuffer(&ID3D11Texture2D::IID, tex, 0, false)?;
                b.SetCurrentLength(self.frame_bytes)?;
                b
            } else {
                self.rb.as_ref().unwrap().read(&self.ctx, tex)?
            };
            self.last_buf = Some(buf);
            self.converted_seq = snap.seq;
        }
        let sample = MFCreateSample()?;
        sample.AddBuffer(self.last_buf.as_ref().unwrap())?;
        sample.SetSampleTime(ts)?;
        sample.SetSampleDuration(self.interval)?;
        crate::log::step(self.writer.write(self.vstream, &sample), "write frame")?;
        STATS.frames.fetch_add(1, Ordering::Relaxed);
        Ok(changed)
    }
}

// ---------------------------------------------------------------- sink writer setup

struct WriterSetup {
    writer: IMFSinkWriter,
    vstream: u32,
    astream: Option<u32>,
}

#[allow(clippy::too_many_arguments)]
unsafe fn build_writer(
    path: &Path,
    gpu: bool,
    fragmented: bool,
    hevc: bool,
    mgr: Option<&IMFDXGIDeviceManager>,
    out_w: u32,
    out_h: u32,
    fps: u32,
    bitrate: u32,
    audio: AudioMode,
) -> Result<WriterSetup> {
    // HEVC reaches the same visual quality at about 60 % of the H.264 bitrate.
    let bitrate = if hevc { bitrate / 10 * 6 } else { bitrate };
    let mut attrs = None;
    MFCreateAttributes(&mut attrs, 6)?;
    let attrs: IMFAttributes = attrs.unwrap();
    attrs.SetUINT32(&MF_READWRITE_ENABLE_HARDWARE_TRANSFORMS, 1)?;
    attrs.SetUINT32(&MF_SINK_WRITER_DISABLE_THROTTLING, 1)?;
    attrs.SetUINT32(&MF_LOW_LATENCY, 1)?;
    if let (true, Some(m)) = (gpu, mgr) {
        attrs.SetUnknown(&MF_SINK_WRITER_D3D_MANAGER, m)?;
    }
    if fragmented {
        attrs.SetGUID(&MF_TRANSCODE_CONTAINERTYPE, &MFTranscodeContainerType_FMPEG4)?;
    }
    let wpath = wide(&path.to_string_lossy());
    let writer = MFCreateSinkWriterFromURL(PCWSTR(wpath.as_ptr()), None, &attrs)?;

    let vout = MFCreateMediaType()?;
    vout.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
    vout.SetGUID(&MF_MT_SUBTYPE, if hevc { &MFVideoFormat_HEVC } else { &MFVideoFormat_H264 })?;
    vout.SetUINT32(&MF_MT_AVG_BITRATE, bitrate)?;
    // Declare the colour description in the file (BT.709, limited 16-235), so players decode it right.
    let _ = vout.SetUINT32(&MF_MT_VIDEO_NOMINAL_RANGE, MFNominalRange_16_235.0 as u32);
    let _ = vout.SetUINT32(&MF_MT_YUV_MATRIX, MFVideoTransferMatrix_BT709.0 as u32);
    let _ = vout.SetUINT32(&MF_MT_VIDEO_PRIMARIES, MFVideoPrimaries_BT709.0 as u32);
    let _ = vout.SetUINT32(&MF_MT_TRANSFER_FUNCTION, MFVideoTransFunc_709.0 as u32);
    vout.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
    vout.SetUINT64(&MF_MT_FRAME_SIZE, pack(out_w, out_h))?;
    vout.SetUINT64(&MF_MT_FRAME_RATE, pack(fps, 1))?;
    vout.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, pack(1, 1))?;
    if hevc {
        let _ = vout.SetUINT32(&MF_MT_MPEG2_PROFILE, 1); // HEVC Main profile (8-bit 4:2:0)
    } else {
        vout.SetUINT32(&MF_MT_MPEG2_PROFILE, eAVEncH264VProfile_High.0 as u32)?;
    }
    vout.SetUINT32(&MF_MT_MAX_KEYFRAME_SPACING, fps * 2)?;
    let vstream = writer.AddStream(&vout)?;

    let vin = MFCreateMediaType()?;
    vin.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
    vin.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
    vin.SetUINT64(&MF_MT_FRAME_SIZE, pack(out_w, out_h))?;
    vin.SetUINT64(&MF_MT_FRAME_RATE, pack(fps, 1))?;
    vin.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, pack(1, 1))?;
    if gpu {
        vin.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_NV12)?;
        vin.SetUINT32(&MF_MT_VIDEO_NOMINAL_RANGE, MFNominalRange_16_235.0 as u32)?;
        vin.SetUINT32(&MF_MT_YUV_MATRIX, MFVideoTransferMatrix_BT709.0 as u32)?;
        vin.SetUINT32(&MF_MT_VIDEO_PRIMARIES, MFVideoPrimaries_BT709.0 as u32)?;
        vin.SetUINT32(&MF_MT_TRANSFER_FUNCTION, MFVideoTransFunc_709.0 as u32)?;
    } else {
        // Top-down BGRA; MF inserts the colour converter in front of the encoder.
        vin.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_RGB32)?;
        vin.SetUINT32(&MF_MT_DEFAULT_STRIDE, out_w * 4)?;
    }

    // Encoder tuning. Rate control, mean/max bitrate and GOP size are *required* ICodecAPI
    // properties for certified hardware encoders. Peak-constrained VBR spends bits where the
    // picture moves and saves them on static screens. If a driver rejects any of it we retry
    // with the plain media type.
    let mut p = None;
    MFCreateAttributes(&mut p, 5)?;
    let params: IMFAttributes = p.unwrap();
    let _ = params.SetUINT32(&CODECAPI_AVEncCommonRateControlMode, eAVEncCommonRateControlMode_PeakConstrainedVBR.0 as u32);
    let _ = params.SetUINT32(&CODECAPI_AVEncCommonMeanBitRate, bitrate);
    let _ = params.SetUINT32(&CODECAPI_AVEncCommonMaxBitRate, bitrate / 2 * 3);
    let _ = params.SetUINT32(&CODECAPI_AVEncMPVGOPSize, fps * 2);
    let _ = params.SetUINT32(&CODECAPI_AVEncMPVDefaultBPictureCount, 0);
    if let Err(e) = writer.SetInputMediaType(vstream, &vin, &params) {
        crate::log!("encoder tuning rejected ({e}); using defaults");
        writer.SetInputMediaType(vstream, &vin, None)?;
    }

    let mut astream = None;
    if audio != AudioMode::None {
        let aout = MFCreateMediaType()?;
        aout.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio)?;
        aout.SetGUID(&MF_MT_SUBTYPE, &MFAudioFormat_AAC)?;
        aout.SetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE, 16)?;
        aout.SetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND, crate::audio::RATE)?;
        aout.SetUINT32(&MF_MT_AUDIO_NUM_CHANNELS, 2)?;
        aout.SetUINT32(&MF_MT_AUDIO_AVG_BYTES_PER_SECOND, 24_000)?; // 192 kbit/s
        aout.SetUINT32(&MF_MT_AAC_PAYLOAD_TYPE, 0)?;
        aout.SetUINT32(&MF_MT_AAC_AUDIO_PROFILE_LEVEL_INDICATION, 0x29)?;
        let idx = writer.AddStream(&aout)?;

        let ain = MFCreateMediaType()?;
        ain.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio)?;
        ain.SetGUID(&MF_MT_SUBTYPE, &MFAudioFormat_PCM)?;
        ain.SetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE, 16)?;
        ain.SetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND, crate::audio::RATE)?;
        ain.SetUINT32(&MF_MT_AUDIO_NUM_CHANNELS, 2)?;
        ain.SetUINT32(&MF_MT_AUDIO_BLOCK_ALIGNMENT, 4)?;
        ain.SetUINT32(&MF_MT_AUDIO_AVG_BYTES_PER_SECOND, crate::audio::RATE * 4)?;
        writer.SetInputMediaType(idx, &ain, None)?;
        astream = Some(idx);
    }
    writer.BeginWriting()?;
    Ok(WriterSetup { writer, vstream, astream })
}

// ---------------------------------------------------------------- public entry point

/// Starts a recording on its own thread. `on_done` is called when the file is finalized.
pub fn spawn(
    target: Target,
    opts: Options,
    path: PathBuf,
    stop: Arc<AtomicBool>,
    on_done: impl FnOnce(std::result::Result<PathBuf, String>) + Send + 'static,
) {
    std::thread::spawn(move || {
        unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_ABOVE_NORMAL);
            let _ = MFStartup(MF_VERSION, MFSTARTUP_FULL);
        }
        let _mm = crate::sys::mmcss(w!("Capture"));
        let res = session(target, opts, &path, &stop).map(|_| path.clone());
        if let Err(e) = &res {
            crate::log!("recording failed: {e}");
        }
        unsafe {
            let _ = MFShutdown();
            CoUninitialize();
        }
        on_done(res);
    });
}

fn file_len(p: &Path) -> u64 {
    std::fs::metadata(p).map(|m| m.len()).unwrap_or(0)
}

/// Runs the GPU path; if it fails early (or produces an empty file) retries in compat mode.
fn session(target: Target, opts: Options, path: &Path, stop: &Arc<AtomicBool>) -> std::result::Result<(), String> {
    let hw = hw_encoder_name();
    match &hw {
        Some(n) => crate::log!("hardware H.264 encoder: {n}"),
        None => crate::log!("no hardware H.264 encoder found - using software encoding (more CPU)"),
    }
    let mut attempts: Vec<(bool, u32)> = Vec::new();
    // User's frame-rate cap from settings.ini (max_fps); the fallback attempt never goes above 60.
    let user_cap = crate::settings::number("max_fps", MAX_FPS).clamp(10, MAX_FPS);
    if !opts.compat && hw.is_some() {
        attempts.push((true, user_cap));
    }
    attempts.push((false, user_cap));
    attempts.push((false, user_cap.min(60)));

    let mut last_err = String::from("no attempt was made");
    for (gpu, cap) in attempts {
        if stop.load(Ordering::Relaxed) {
            break;
        }
        FPS_CAP.store(cap, Ordering::Relaxed);
        STATS.reset();
        crate::log!("attempt: {} path, up to {cap} fps -> {}", if gpu { "GPU" } else { "compat" }, path.display());
        let res = catch_unwind(AssertUnwindSafe(|| unsafe { record(target, opts, gpu, path, stop) }));
        match res {
            Ok(Ok(())) if STATS.frames() > 0 || stop.load(Ordering::Relaxed) => {
                crate::log!("saved {} frames ({} repeats), {} bytes", STATS.frames(), STATS.repeats(), file_len(path));
                return Ok(());
            }
            Ok(Ok(())) => last_err = "no frames were captured".into(),
            Ok(Err(e)) => last_err = e.message(),
            Err(_) => last_err = "internal error (see log file)".into(),
        }
        crate::log!("attempt failed: {last_err}");
        let _ = std::fs::remove_file(path);
    }
    Err(last_err)
}

unsafe fn record(target: Target, opts: Options, gpu: bool, path: &Path, stop: &Arc<AtomicBool>) -> Result<()> {
    // ---------- which monitor / window ----------
    let (hmon, hwnd_target) = match target {
        Target::Monitor { hmon, .. } => (HMONITOR(hmon as _), None),
        Target::Window(h) => {
            let hw = HWND(h as _);
            (MonitorFromWindow(hw, MONITOR_DEFAULTTONEAREST), Some(hw))
        }
    };

    // ---------- D3D11 device on the GPU that drives that monitor ----------
    let (device, ctx, adapter) = create_device(hmon)?;
    crate::log!("capture adapter: {adapter}");
    let mt: ID3D11Multithread = ctx.cast()?;
    let _ = mt.SetMultithreadProtected(true);
    let dxgi: IDXGIDevice = device.cast()?;
    let _ = dxgi.SetGPUThreadPriority(7); // relative priority, documented range -7..7
    let winrt_dev: IDirect3DDevice = CreateDirect3D11DeviceFromDXGIDevice(&dxgi)?.cast()?;

    // ---------- capture item ----------
    let interop = windows::core::factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>()?;
    let (item, crop): (GraphicsCaptureItem, Option<RECT>) = match target {
        Target::Monitor { crop, .. } => (interop.CreateForMonitor(hmon)?, crop),
        Target::Window(_) => (interop.CreateForWindow(hwnd_target.unwrap())?, None),
    };
    let item_size = item.Size()?;
    let (src_w, src_h) = match crop {
        Some(c) => ((c.right - c.left).max(2), (c.bottom - c.top).max(2)),
        None => (item_size.Width.max(2), item_size.Height.max(2)),
    };
    let (out_w, out_h) = fit_dims(src_w, src_h);
    let refresh = refresh_rate(hmon);
    let fps = choose_fps(refresh, out_w, out_h);
    STATS.fps.store(fps, Ordering::Relaxed);
    let interval: i64 = 10_000_000 / fps as i64;
    let bpp = if opts.small { 0.06 } else { 0.15 }; // bits per pixel per frame
    let bitrate = ((out_w as f64 * out_h as f64 * fps as f64 * bpp) as u32).clamp(6_000_000, 100_000_000);
    crate::log!("capture {src_w}x{src_h} -> {out_w}x{out_h} @ {fps} fps (display {refresh} Hz), {} Mbit/s", bitrate / 1_000_000);

    let start = Instant::now();
    let halt = Arc::new(AtomicBool::new(false));
    let _guard = StopOnDrop(halt.clone());

    // ---------- capture: frame pool keeps only the newest frame ----------
    let latest = Arc::new(Mutex::new(Latest { tex: None, w: 0, h: 0, generation: 0, seq: 0, arrived: 0 }));
    let frame_event = Arc::new(Event::new()?);
    let pool = Direct3D11CaptureFramePool::CreateFreeThreaded(
        &winrt_dev,
        DirectXPixelFormat::B8G8R8A8UIntNormalized,
        2,
        item_size,
    )?;
    {
        let h = SendBox(Handler {
            latest: latest.clone(),
            ctx: ctx.clone(),
            device: device.clone(),
            winrt_dev: winrt_dev.clone(),
            pool_size: Arc::new(Mutex::new((item_size.Width, item_size.Height))),
            event: frame_event.clone(),
            start,
        });
        pool.FrameArrived(&TypedEventHandler::<Direct3D11CaptureFramePool, IInspectable>::new(move |sender, _| {
            let h = h.get();
            let Some(pool) = sender.as_ref() else { return Ok(()) };
            let arrived = now100(&h.start);
            // Drain the pool and keep only the newest frame so WGC never runs out of buffers.
            let mut frame = pool.TryGetNextFrame()?;
            while let Ok(next) = pool.TryGetNextFrame() {
                frame = next;
            }
            let size = frame.ContentSize()?;
            if size.Width <= 0 || size.Height <= 0 {
                return Ok(());
            }
            let access: IDirect3DDxgiInterfaceAccess = frame.Surface()?.cast()?;
            let src: ID3D11Texture2D = access.GetInterface()?;
            {
                // Window was resized -> resize the pool for the next frames.
                let mut ps = h.pool_size.lock().unwrap();
                if *ps != (size.Width, size.Height) {
                    *ps = (size.Width, size.Height);
                    let _ = pool.Recreate(&h.winrt_dev, DirectXPixelFormat::B8G8R8A8UIntNormalized, 2, size);
                }
            }
            let mut sd = D3D11_TEXTURE2D_DESC::default();
            src.GetDesc(&mut sd);
            let w = (size.Width as u32).min(sd.Width);
            let hh = (size.Height as u32).min(sd.Height);
            {
                let mut l = h.latest.lock().unwrap();
                if l.tex.is_none() || l.w != w || l.h != hh {
                    l.tex = Some(make_bgra_copy(&h.device, w, hh)?);
                    l.w = w;
                    l.h = hh;
                    l.generation += 1;
                }
                let b = D3D11_BOX { left: 0, top: 0, front: 0, right: w, bottom: hh, back: 1 };
                h.ctx.CopySubresourceRegion(l.tex.as_ref().unwrap(), 0, 0, 0, 0, &src, 0, Some(&b));
                l.seq += 1;
                l.arrived = arrived;
            }
            h.event.set();
            Ok(())
        }))?;
    }
    // The captured window/monitor went away (window closed, display unplugged...): finish cleanly.
    {
        let halt = halt.clone();
        item.Closed(&TypedEventHandler::<GraphicsCaptureItem, IInspectable>::new(move |_, _| {
            halt.store(true, Ordering::Relaxed);
            Ok(())
        }))?;
    }
    let session = crate::log::step(pool.CreateCaptureSession(&item), "capture session")?;
    let _ = session.SetIsBorderRequired(false); // only honoured on some Windows builds
    let _ = session.SetIsCursorCaptureEnabled(true);

    // ---------- GPU conversion + encoder ----------
    let conv = crate::log::step(Converter::new(&device, &ctx, src_w as u32, src_h as u32, out_w, out_h, fps, gpu), "video converter")?;
    let rb = if gpu { None } else { Some(crate::log::step(Readback::new(&device, out_w, out_h), "readback buffer")?) };

    let mut token = 0u32;
    let mut mgr = None;
    MFCreateDXGIDeviceManager(&mut token, &mut mgr)?;
    let mgr = mgr.unwrap();
    crate::log::step(mgr.ResetDevice(&device, token), "device manager")?;

    let ws = match build_writer(path, gpu, opts.fragmented, opts.hevc, Some(&mgr), out_w, out_h, fps, bitrate, opts.audio) {
        Ok(w) => w,
        Err(e) if opts.hevc => {
            crate::log!("HEVC encoder not available ({e}); recording in H.264 instead");
            crate::log::step(
                build_writer(path, gpu, opts.fragmented, false, Some(&mgr), out_w, out_h, fps, bitrate, opts.audio),
                "encoder/sink writer (H.264 fallback)",
            )?
        }
        Err(e) => return Err(e),
    };
    let writer = Arc::new(SharedWriter(Mutex::new(ws.writer)));

    let mut pipe = Pipeline {
        gpu,
        ctx: ctx.clone(),
        conv,
        rb,
        writer: writer.clone(),
        vstream: ws.vstream,
        interval,
        frame_bytes: out_w * out_h * 3 / 2,
        crop,
        last_buf: None,
        converted_seq: 0,
    };

    // ---------- go ----------
    crate::log::step(session.StartCapture(), "start capture")?;
    let audio_thread = ws.astream.map(|idx| crate::audio::spawn(opts.audio, start, halt.clone(), writer.clone(), idx));

    let timer = Timer::new();
    let mut pacer = Pacer::new(interval);
    let mut result: Result<()> = Ok(());

    while !halt.load(Ordering::Relaxed) {
        if stop.load(Ordering::Relaxed) {
            halt.store(true, Ordering::Relaxed);
            break;
        }
        let now = now100(&start);
        // Wake for: a new frame, the repeat deadline, or (at most) 50 ms to re-check `stop`.
        let wait = pacer.next_fill_deadline().map(|d| d - now).unwrap_or(500_000).clamp(1, 500_000);
        let signalled = if let Some(t) = &timer {
            t.arm(wait);
            WaitForMultipleObjects(&[frame_event.handle(), t.handle()], false, INFINITE)
        } else {
            WaitForMultipleObjects(&[frame_event.handle()], false, (wait / 10_000).max(1) as u32)
        };

        if signalled == WAIT_OBJECT_0 {
            let snap = latest.lock().unwrap().snapshot();
            let Some(snap) = snap else { continue };
            match pacer.frame_arrived(snap.arrived) {
                Some(ts) => {
                    if let Err(e) = pipe.emit(ts, &snap) {
                        result = Err(e);
                        break;
                    }
                }
                None => {} // output slot already taken: drop (the next repeat/frame picks up the newest)
            }
        } else {
            let now = now100(&start);
            if pacer.next_fill_deadline().map_or(false, |d| now >= d) {
                let snap = latest.lock().unwrap().snapshot();
                if let (Some(ts), Some(snap)) = (pacer.idle_fill(now), snap) {
                    match pipe.emit(ts, &snap) {
                        Ok(changed) => {
                            if !changed {
                                STATS.repeats.fetch_add(1, Ordering::Relaxed);
                            }
                        }
                        Err(e) => {
                            result = Err(e);
                            break;
                        }
                    }
                }
            }
        }
    }

    // ---------- shut down (order matters: capture, audio, then finalize the file) ----------
    halt.store(true, Ordering::Relaxed);
    let _ = session.Close();
    let _ = pool.Close();
    if let Some(t) = audio_thread {
        let _ = t.join();
    }
    let fin = writer.0.lock().unwrap().Finalize();
    result.and(fin)
}
