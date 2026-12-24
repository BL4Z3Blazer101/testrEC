//! WASAPI audio capture (system loopback and/or microphone) -> 48 kHz stereo 16-bit PCM
//! -> Media Foundation AAC encoder (through the shared sink writer).
//!
//! The audio thread is *clock driven*: every ~10 ms it produces exactly as many samples as
//! wall-clock time says should exist, padding with silence. WASAPI loopback delivers no
//! packets while nothing is playing, so this keeps audio and video perfectly in sync.
//!
//! If the default playback/recording device changes (headphones plugged in, Bluetooth
//! connects, driver reset...) the stream is re-opened on the new default device, as Microsoft
//! recommends for AUDCLNT_E_DEVICE_INVALIDATED.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use windows::core::{w, Result};
use windows::Win32::Media::Audio::*;
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::*;
use windows::Win32::System::Threading::{GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_ABOVE_NORMAL};

use crate::recorder::{AudioMode, SharedWriter};
use crate::util::Timer;

pub const RATE: u32 = 48_000;
const CHANNELS: usize = 2;

struct Source {
    client: IAudioClient,
    cap: IAudioCaptureClient,
    id: String,
    q: VecDeque<f32>,
}

fn default_device(loopback: bool) -> Result<IMMDevice> {
    unsafe {
        let en: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
        en.GetDefaultAudioEndpoint(if loopback { eRender } else { eCapture }, eConsole)
    }
}

fn device_id(dev: &IMMDevice) -> String {
    unsafe {
        match dev.GetId() {
            Ok(p) => {
                let s = String::from_utf16_lossy(p.as_wide());
                CoTaskMemFree(Some(p.0 as *const _));
                s
            }
            Err(_) => String::new(),
        }
    }
}

impl Source {
    fn open(loopback: bool) -> Result<Source> {
        unsafe {
            let dev = default_device(loopback)?;
            let id = device_id(&dev);
            let client: IAudioClient = dev.Activate(CLSCTX_ALL, None)?;
            let fmt = WAVEFORMATEX {
                wFormatTag: 3, // WAVE_FORMAT_IEEE_FLOAT
                nChannels: CHANNELS as u16,
                nSamplesPerSec: RATE,
                nAvgBytesPerSec: RATE * CHANNELS as u32 * 4,
                nBlockAlign: (CHANNELS * 4) as u16,
                wBitsPerSample: 32,
                cbSize: 0,
            };
            let mut flags = AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY;
            if loopback {
                flags |= AUDCLNT_STREAMFLAGS_LOOPBACK;
            }
            client.Initialize(AUDCLNT_SHAREMODE_SHARED, flags, 2_000_000, 0, &fmt, None)?;
            let cap: IAudioCaptureClient = client.GetService()?;
            client.Start()?;
            Ok(Source { client, cap, id, q: VecDeque::new() })
        }
    }

    fn drain(&mut self) -> Result<()> {
        unsafe {
            while self.cap.GetNextPacketSize()? > 0 {
                let mut data = std::ptr::null_mut();
                let mut frames = 0u32;
                let mut flags = 0u32;
                self.cap.GetBuffer(&mut data, &mut frames, &mut flags, None, None)?;
                let n = frames as usize * CHANNELS;
                if flags & (AUDCLNT_BUFFERFLAGS_SILENT.0 as u32) != 0 || data.is_null() {
                    self.q.extend(std::iter::repeat(0.0f32).take(n));
                } else {
                    let s = std::slice::from_raw_parts(data as *const f32, n);
                    self.q.extend(s.iter().copied());
                }
                self.cap.ReleaseBuffer(frames)?;
            }
        }
        Ok(())
    }
}

impl Drop for Source {
    fn drop(&mut self) {
        unsafe {
            let _ = self.client.Stop();
        }
    }
}

/// A capture slot that survives device changes.
struct Slot {
    loopback: bool,
    src: Option<Source>,
    last_check: Instant,
}

impl Slot {
    fn new(loopback: bool) -> Slot {
        let src = Source::open(loopback).ok();
        if src.is_none() {
            crate::log!("audio: no {} device available yet", if loopback { "playback" } else { "microphone" });
        }
        Slot { loopback, src, last_check: Instant::now() }
    }

    /// Reads pending packets; re-opens on error or when the default device changed.
    fn pump(&mut self) {
        if let Some(s) = self.src.as_mut() {
            if s.drain().is_err() {
                crate::log!("audio: device lost, re-opening");
                self.src = None;
                self.last_check = Instant::now() - Duration::from_secs(10);
            }
        }
        if self.last_check.elapsed() >= Duration::from_secs(1) {
            self.last_check = Instant::now();
            let current = default_device(self.loopback).map(|d| device_id(&d)).ok();
            let changed = match (&self.src, &current) {
                (Some(s), Some(id)) => s.id != *id,
                (None, Some(_)) => true,
                _ => false,
            };
            if changed {
                let old = self.src.take();
                match Source::open(self.loopback) {
                    Ok(mut n) => {
                        crate::log!("audio: switched to the new default device");
                        if let Some(o) = old {
                            n.q = o.q.clone();
                        }
                        self.src = Some(n);
                    }
                    Err(e) => crate::log!("audio: re-open failed: {e}"),
                }
            }
        }
    }
}

pub fn spawn(
    mode: AudioMode,
    start: Instant,
    halt: Arc<AtomicBool>,
    writer: Arc<SharedWriter>,
    stream: u32,
) -> std::thread::JoinHandle<()> {
    std::thread::spawn(move || unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_ABOVE_NORMAL);
        let _mm = crate::sys::mmcss(w!("Audio"));
        if let Err(e) = run(mode, start, &halt, &writer, stream) {
            crate::log!("audio thread ended with error: {e}");
        }
        CoUninitialize();
    })
}

/// Gentle limiter: transparent below 0.9, smoothly compresses peaks instead of hard clipping
/// (matters when system sound and microphone are summed).
fn soft_limit(v: f32) -> f32 {
    let a = v.abs();
    if a <= 0.9 {
        v
    } else {
        v.signum() * (0.9 + 0.1 * ((a - 0.9) * 10.0).tanh())
    }
}

fn run(mode: AudioMode, start: Instant, halt: &AtomicBool, writer: &SharedWriter, stream: u32) -> Result<()> {
    let mut slots = vec![Slot::new(true)];
    if mode == AudioMode::SystemAndMic {
        slots.push(Slot::new(false));
    }

    let timer = Timer::new();
    let mut written: u64 = 0; // frames (per channel) already sent
    let mut bytes: Vec<u8> = Vec::new();
    let mut mix: Vec<f32> = Vec::new();

    loop {
        let stopping = halt.load(Ordering::Relaxed);
        for s in slots.iter_mut() {
            s.pump();
        }
        let elapsed = (start.elapsed().as_nanos() * RATE as u128 / 1_000_000_000) as u64;
        let behind = elapsed.saturating_sub(written);
        if behind >= 480 || (stopping && behind > 0) {
            let need = behind.min(RATE as u64) as usize;
            mix.clear();
            mix.resize(need * CHANNELS, 0.0);
            for s in slots.iter_mut() {
                let Some(src) = s.src.as_mut() else { continue };
                let take = (src.q.len().min(need * CHANNELS)) & !1;
                for (i, v) in src.q.drain(..take).enumerate() {
                    mix[i] += v;
                }
                // Keep latency bounded if a device clock drifts ahead of the wall clock.
                let cap = RATE as usize * CHANNELS / 5;
                if src.q.len() > cap {
                    let excess = (src.q.len() - cap / 2) & !1;
                    src.q.drain(..excess);
                }
            }
            bytes.clear();
            for v in mix.iter() {
                let i = (soft_limit(*v) * 32767.0) as i16;
                bytes.extend_from_slice(&i.to_le_bytes());
            }
            let t = (written as i64) * 10_000_000 / RATE as i64;
            let d = (need as i64) * 10_000_000 / RATE as i64;
            write_pcm(writer, stream, &bytes, t, d)?;
            written += need as u64;
        }
        if stopping {
            break;
        }
        match &timer {
            Some(t) => t.sleep_100ns(100_000), // 10 ms
            None => std::thread::sleep(Duration::from_millis(10)),
        }
    }
    Ok(())
}

fn write_pcm(writer: &SharedWriter, stream: u32, data: &[u8], time: i64, dur: i64) -> Result<()> {
    unsafe {
        let buf = MFCreateMemoryBuffer(data.len() as u32)?;
        let mut p = std::ptr::null_mut();
        buf.Lock(&mut p, None, None)?;
        std::ptr::copy_nonoverlapping(data.as_ptr(), p, data.len());
        buf.Unlock()?;
        buf.SetCurrentLength(data.len() as u32)?;
        let sample = MFCreateSample()?;
        sample.AddBuffer(&buf)?;
        sample.SetSampleTime(time)?;
        sample.SetSampleDuration(dur)?;
        writer.write(stream, &sample)
    }
}
