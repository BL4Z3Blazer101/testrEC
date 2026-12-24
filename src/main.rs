#![windows_subsystem = "windows"]

#[macro_use]
mod log;
mod audio;
mod clipboard;
mod pacer;
mod picker;
mod recorder;
mod settings;
mod sys;
mod util;

use serde_json::{json, Value};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tao::dpi::LogicalSize;
use tao::event::{Event, StartCause, WindowEvent};
use tao::event_loop::{ControlFlow, EventLoopBuilder};
use tao::window::WindowBuilder;
use wry::WebViewBuilder;

use windows::Win32::Foundation::{POINT, RECT};
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MonitorFromPoint, MonitorFromRect, MONITORINFO, MONITOR_DEFAULTTONEAREST, MONITOR_DEFAULTTOPRIMARY,
};
use windows::Win32::System::SystemInformation::GetLocalTime;
use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_CONTROL, VK_MENU};
use windows::Win32::UI::WindowsAndMessaging::GetCursorPos;

const HTML: &str = include_str!("../assets/index.html");

#[derive(Debug)]
enum UserEvent {
    Ipc(String),
    Hotkey,
}

type Outcome = Arc<Mutex<Option<Result<PathBuf, String>>>>;

struct Rec {
    stop: Option<Arc<AtomicBool>>,
    outcome: Outcome,
    started: Option<Instant>,
    out: Option<PathBuf>,
    status: String,
    state: Value,
}

fn default_folder() -> String {
    let base = std::env::var_os("USERPROFILE").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("."));
    base.join("Videos").join("LightRec").to_string_lossy().into_owned()
}

fn region_target(r: RECT) -> recorder::Target {
    let hmon = unsafe { MonitorFromRect(&r, MONITOR_DEFAULTTONEAREST) };
    let mut mi = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
    unsafe {
        let _ = GetMonitorInfoW(hmon, &mut mi);
    }
    let m = mi.rcMonitor;
    let c = RECT {
        left: r.left.max(m.left) - m.left,
        top: r.top.max(m.top) - m.top,
        right: r.right.min(m.right) - m.left,
        bottom: r.bottom.min(m.bottom) - m.top,
    };
    recorder::Target::Monitor { hmon: hmon.0 as isize, crop: Some(c) }
}

fn output_path(folder: &str) -> PathBuf {
    let dir = PathBuf::from(folder);
    let _ = std::fs::create_dir_all(&dir);
    let t = unsafe { GetLocalTime() };
    dir.join(format!(
        "Recording_{:04}-{:02}-{:02}_{:02}-{:02}-{:02}.mp4",
        t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute, t.wSecond
    ))
}

impl Rec {
    fn new() -> Self {
        Rec {
            stop: None,
            outcome: Arc::new(Mutex::new(None)),
            started: None,
            out: None,
            status: "Ready  ·  Ctrl + Alt + R".into(),
            state: json!({ "capture": "area", "audio": "computer", "smaller": false, "compat": false, "crash": true }),
        }
    }

    fn recording(&self) -> bool {
        self.stop.is_some()
    }

    fn toggle(&mut self) {
        if self.recording() {
            self.stop_now();
        } else {
            self.start();
        }
    }

    fn start(&mut self) {
        let capture = self.state["capture"].as_str().unwrap_or("area").to_string();
        let target = match capture.as_str() {
            "screen" => {
                let mut p = POINT::default();
                unsafe {
                    let _ = GetCursorPos(&mut p);
                }
                let hmon = unsafe { MonitorFromPoint(p, MONITOR_DEFAULTTOPRIMARY) };
                recorder::Target::Monitor { hmon: hmon.0 as isize, crop: None }
            }
            "window" => match picker::pick(true) {
                picker::Pick::Window(h) => recorder::Target::Window(h),
                _ => {
                    self.status = "Cancelled".into();
                    return;
                }
            },
            _ => match picker::pick(false) {
                picker::Pick::Region(r) => region_target(r),
                _ => {
                    self.status = "Cancelled".into();
                    return;
                }
            },
        };
        let audio = match self.state["audio"].as_str().unwrap_or("computer") {
            "mic" => recorder::AudioMode::SystemAndMic,
            "off" => recorder::AudioMode::None,
            _ => recorder::AudioMode::System,
        };
        let opts = recorder::Options {
            audio,
            fragmented: self.state["crash"].as_bool().unwrap_or(true),
            compat: self.state["compat"].as_bool().unwrap_or(false),
            hevc: false,
            small: self.state["smaller"].as_bool().unwrap_or(false),
        };
        let folder = settings::value("folder").unwrap_or_else(default_folder);
        let path = output_path(&folder);
        let stop = Arc::new(AtomicBool::new(false));
        let slot = self.outcome.clone();
        *slot.lock().unwrap() = None;
        self.out = Some(path.clone());
        recorder::spawn(target, opts, path, stop.clone(), move |res| {
            *slot.lock().unwrap() = Some(res);
        });
        self.stop = Some(stop);
        self.started = Some(Instant::now());
        self.status = "Recording".into();
    }

    fn stop_now(&mut self) {
        if let Some(s) = &self.stop {
            s.store(true, Ordering::Relaxed);
        }
        self.status = "Saving…".into();
    }

    /// Returns true when something changed.
    fn poll(&mut self) -> bool {
        let done = self.outcome.lock().unwrap().take();
        match done {
            Some(res) => {
                self.stop = None;
                self.started = None;
                self.status = match res {
                    Ok(p) => {
                        let copied = clipboard::copy_file(&p).is_ok();
                        let name = p.file_name().map(|f| f.to_string_lossy().into_owned()).unwrap_or_default();
                        if copied { format!("Saved {name} · copied") } else { format!("Saved {name}") }
                    }
                    Err(e) => format!("Recording failed: {e}"),
                };
                true
            }
            None => false,
        }
    }

    fn snapshot(&self) -> Value {
        let elapsed = self.started.map(|s| s.elapsed().as_secs()).unwrap_or(0);
        let size_mb = self
            .out
            .as_ref()
            .and_then(|p| std::fs::metadata(p).ok())
            .map(|m| m.len())
            .unwrap_or(0) as f64
            / 1_048_576.0;
        json!({
            "recording": self.recording(),
            "elapsed": elapsed,
            "fps": recorder::STATS.target_fps(),
            "size_mb": size_mb,
            "status": self.status,
        })
    }
}

fn save_settings(v: &Value) {
    if let Some(path) = settings::path() {
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let folder = v["folder"].as_str().unwrap_or("").to_string();
        let fps = v["max_fps"].as_u64().unwrap_or(120);
        let h = v["max_height"].as_u64().unwrap_or(0);
        let _ = std::fs::write(path, format!("folder={folder}\nmax_fps={fps}\nmax_height={h}\n"));
    }
}

/// Ctrl+Alt+R from anywhere: checked on a light background thread.
fn start_hotkey_thread(proxy: tao::event_loop::EventLoopProxy<UserEvent>) {
    std::thread::spawn(move || {
        let mut prev = false;
        loop {
            std::thread::sleep(Duration::from_millis(40));
            let down = |vk: i32| unsafe { GetAsyncKeyState(vk) as u16 & 0x8000 != 0 };
            let now = down(VK_CONTROL.0 as i32) && down(VK_MENU.0 as i32) && down(0x52);
            if now && !prev {
                let _ = proxy.send_event(UserEvent::Hotkey);
            }
            prev = now;
        }
    });
}

fn main() -> wry::Result<()> {
    log::init();
    sys::init_process();

    let event_loop = EventLoopBuilder::<UserEvent>::with_user_event().build();
    let proxy = event_loop.create_proxy();

    let window = WindowBuilder::new()
        .with_title("LightRec")
        .with_decorations(false)
        .with_transparent(true)
        .with_inner_size(LogicalSize::new(512.0, 940.0))
        .build(&event_loop)
        .expect("create window");

    // real frosted glass behind the window (Windows 10/11); the page supplies the tint
    let _ = window_vibrancy::apply_acrylic(&window, Some((20, 22, 28, 90)));

    let ipc_proxy = proxy.clone();
    let webview = WebViewBuilder::new()
        .with_html(HTML)
        .with_transparent(true)
        .with_ipc_handler(move |req| {
            let _ = ipc_proxy.send_event(UserEvent::Ipc(req.into_body()));
        })
        .build(&window)?;

    start_hotkey_thread(proxy);

    let mut rec = Rec::new();
    let mut last_sent = String::new();

    event_loop.run(move |event, _, flow| {
        *flow = ControlFlow::WaitUntil(Instant::now() + Duration::from_millis(200));
        match event {
            Event::NewEvents(StartCause::ResumeTimeReached { .. }) | Event::NewEvents(StartCause::Init) => {
                rec.poll();
                let snap = rec.snapshot().to_string();
                if snap != last_sent {
                    let _ = webview.evaluate_script(&format!("window.onEngine({snap})"));
                    last_sent = snap;
                }
            }
            Event::UserEvent(UserEvent::Hotkey) => rec.toggle(),
            Event::UserEvent(UserEvent::Ipc(body)) => {
                let Ok(msg) = serde_json::from_str::<Value>(&body) else { return };
                match msg["cmd"].as_str().unwrap_or("") {
                    "ready" => {
                        let s = json!({
                            "folder": settings::value("folder").unwrap_or_else(default_folder),
                            "max_fps": settings::number("max_fps", 120),
                            "max_height": settings::number("max_height", 0),
                        });
                        let _ = webview.evaluate_script(&format!("window.initSettings({s})"));
                    }
                    "state" => rec.state = msg,
                    "toggle" => rec.toggle(),
                    "folder" => {
                        let f = settings::value("folder").unwrap_or_else(default_folder);
                        let _ = std::process::Command::new("explorer").arg(f).spawn();
                    }
                    "save" => save_settings(&msg),
                    "min" => window.set_minimized(true),
                    "max" => window.set_maximized(!window.is_maximized()),
                    "drag" => {
                        let _ = window.drag_window();
                    }
                    "close" => *flow = ControlFlow::Exit,
                    _ => {}
                }
            }
            Event::WindowEvent { event: WindowEvent::CloseRequested, .. } => *flow = ControlFlow::Exit,
            _ => {}
        }
    });
}
