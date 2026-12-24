#![windows_subsystem = "windows"]

#[macro_use]
mod log;
mod art;
mod audio;
mod clipboard;
mod pacer;
mod picker;
mod recorder;
mod settings;
mod sys;
mod util;

use art::{Art, Ex, CHARS};
use eframe::egui::{self, Align2, Color32, FontData, FontDefinitions, FontFamily, FontId, Id, Mesh, Order, Painter, Pos2, Rect, RichText, Sense, Shape, Stroke, TextureHandle, Vec2};
use std::f32::consts::TAU;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{POINT, RECT};
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MonitorFromPoint, MonitorFromRect, MONITORINFO, MONITOR_DEFAULTTONEAREST, MONITOR_DEFAULTTOPRIMARY,
};
use windows::Win32::System::SystemInformation::GetLocalTime;
use windows::Win32::UI::WindowsAndMessaging::GetCursorPos;

const BOLD: &[u8] = include_bytes!("../assets/Satoshi-Bold.otf");
const MEDIUM: &[u8] = include_bytes!("../assets/Satoshi-Medium.otf");
const SQUIRCLE: &str = include_str!("../assets/squircle.svg");

const ACCENTS: [(&str, Color32); 7] = [
    ("Blue", Color32::from_rgb(47, 134, 240)),
    ("Teal", Color32::from_rgb(20, 184, 166)),
    ("Purple", Color32::from_rgb(139, 92, 246)),
    ("Pink", Color32::from_rgb(236, 72, 153)),
    ("Orange", Color32::from_rgb(249, 115, 22)),
    ("Green", Color32::from_rgb(34, 197, 94)),
    ("Red", Color32::from_rgb(239, 68, 68)),
];
const REC_RED: Color32 = Color32::from_rgb(255, 77, 94);

#[derive(PartialEq, Clone, Copy)]
enum Capture { Area, Window, Screen }
#[derive(PartialEq, Clone, Copy)]
enum Audio { Computer, Mic, Off }
#[derive(PartialEq, Clone, Copy)]
enum Mode { Dark, Light }

type Outcome = Arc<Mutex<Option<Result<PathBuf, String>>>>;

/// Tiny random generator (no crate needed).
struct Rng(u64);
impl Rng {
    fn f(&mut self) -> f32 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 % 10_000) as f32 / 10_000.0
    }
    fn range(&mut self, a: f32, b: f32) -> f32 {
        a + (b - a) * self.f()
    }
}

struct Burst { start: f64, angle: f32, dist: f32, heart: bool }

/// Per-character state: expression, blink, click reactions and bursts.
struct Kw {
    ex: Ex,
    ex_until: f64,
    chain: bool,
    next_ex: f64,
    blink_next: f64,
    blink_until: f64,
    squish_until: f64,
    talk_until: f64,
    bursts: Vec<Burst>,
    phase: f32,
}

impl Kw {
    fn new(i: usize, rng: &mut Rng) -> Self {
        Kw {
            ex: Ex::Open,
            ex_until: 0.0,
            chain: false,
            next_ex: rng.range(2.2, 3.4) as f64 + i as f64 * 0.2,
            blink_next: rng.range(3.0, 5.0) as f64,
            blink_until: 0.0,
            squish_until: 0.0,
            talk_until: 0.0,
            bursts: Vec::new(),
            phase: rng.range(0.0, TAU),
        }
    }

    /// Advances expressions and blinking. Called once per frame.
    fn tick(&mut self, t: f64, rng: &mut Rng) {
        if t >= self.next_ex && self.ex == Ex::Open {
            let r = rng.f();
            let ex = if r < 0.55 { Ex::Open } else if r < 0.75 { Ex::Happy } else if r < 0.9 { Ex::Wink } else { Ex::Surp };
            if ex != Ex::Open {
                self.ex = ex;
                self.ex_until = t + 1.1;
            }
            self.next_ex = t + rng.range(2.2, 3.4) as f64;
        }
        if t >= self.ex_until && self.ex != Ex::Open {
            if self.chain && self.ex == Ex::Surp {
                self.ex = Ex::Happy;
                self.ex_until = t + 1.0;
            } else {
                self.ex = Ex::Open;
                self.chain = false;
            }
        }
        if t >= self.blink_next {
            self.blink_until = t + 0.12;
            self.blink_next = t + rng.range(3.0, 5.0) as f64;
        }
        self.bursts.retain(|b| t - b.start < 0.9);
    }

    fn display_ex(&self, t: f64) -> Ex {
        if self.ex == Ex::Open && t < self.blink_until { Ex::Blink } else { self.ex }
    }

    /// Click reaction: squish, surprised face, speech bubble and a burst of hearts and sparkles.
    fn react(&mut self, t: f64, rng: &mut Rng) {
        self.squish_until = t + 0.55;
        self.ex = Ex::Surp;
        self.ex_until = t + 0.6;
        self.chain = true;
        self.talk_until = t + 1.4;
        for k in 0..8 {
            self.bursts.push(Burst {
                start: t,
                angle: k as f32 / 8.0 * TAU + rng.range(-0.2, 0.2),
                dist: rng.range(26.0, 44.0),
                heart: k % 2 == 0,
            });
        }
    }
}

struct LightRec {
    capture: Capture,
    audio: Audio,
    audio_picked_at: f64,
    mode: Mode,
    accent: Color32,
    smaller: bool,
    compat: bool,
    crash_safe: bool,
    recording: bool,
    started: Option<Instant>,
    stop: Option<Arc<AtomicBool>>,
    outcome: Outcome,
    current_out: Option<PathBuf>,
    settings_open: bool,
    about_open: bool,
    max_fps: u32,
    max_height: u32,
    folder: String,
    status: String,
    art: Art,
    kws: Vec<Kw>,
    rng: Rng,
}

fn bold(size: f32) -> FontId { FontId::new(size, FontFamily::Name("bold".into())) }
fn medium(size: f32) -> FontId { FontId::new(size, FontFamily::Name("medium".into())) }

fn setup_fonts(ctx: &egui::Context) {
    let mut fonts = FontDefinitions::default();
    fonts.font_data.insert("medium".into(), FontData::from_static(MEDIUM));
    fonts.font_data.insert("bold".into(), FontData::from_static(BOLD));
    fonts.families.entry(FontFamily::Proportional).or_default().insert(0, "medium".into());
    fonts.families.insert(FontFamily::Name("bold".into()), vec!["bold".into(), "medium".into()]);
    fonts.families.insert(FontFamily::Name("medium".into()), vec!["medium".into()]);
    ctx.set_fonts(fonts);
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

fn default_folder() -> String {
    let base = std::env::var_os("USERPROFILE").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("."));
    base.join("Videos").join("LightRec").to_string_lossy().into_owned()
}

/// One wave band as a single mesh (cheap to draw, unlike many small rectangles).
fn wave_mesh(win: Rect, amp: f32, speed: f32, phase: f32, t: f32, col: Color32) -> Mesh {
    let base = win.bottom() - win.height() * 0.46;
    let mut m = Mesh::default();
    let mut x = win.left();
    let mut i = 0u32;
    let b = win.bottom();
    while x < win.right() {
        let x2 = (x + 4.0).min(win.right());
        let y1 = base + amp * (x * 0.02 + t * speed + phase).sin();
        let y2 = base + amp * (x2 * 0.02 + t * speed + phase).sin();
        m.colored_vertex(Pos2::new(x, y1), col);
        m.colored_vertex(Pos2::new(x2, y2), col);
        m.colored_vertex(Pos2::new(x2, b), col);
        m.colored_vertex(Pos2::new(x, b), col);
        m.add_triangle(i, i + 1, i + 2);
        m.add_triangle(i, i + 2, i + 3);
        i += 4;
        x = x2;
    }
    m
}

fn img(p: &Painter, tex: &TextureHandle, rect: Rect, tint: Color32) {
    p.image(tex.id(), rect, Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)), tint);
}

fn glow_text(p: &Painter, pos: Pos2, text: &str, size: f32, accent: Color32, pop: f32) {
    let font = medium(size * (1.0 + 0.2 * pop));
    for k in 0..8 {
        let a = k as f32 * TAU / 8.0;
        let off = Vec2::new(a.cos(), a.sin()) * (2.0 + 4.0 * pop);
        p.text(pos + off, Align2::CENTER_CENTER, text, font.clone(), accent.gamma_multiply(0.35));
    }
    p.text(pos, Align2::CENTER_CENTER, text, font, accent);
}

fn ease_out_back(x: f32) -> f32 {
    let c1 = 1.70158;
    let c3 = c1 + 1.0;
    1.0 + c3 * (x - 1.0).powi(3) + c1 * (x - 1.0).powi(2)
}

/// Draws one character (bob, squish, drift and expression) at a centre point.
fn draw_char(art: &mut Art, ctx: &egui::Context, p: &Painter, kw: &Kw, idx: usize, center: Pos2, size: Vec2, t: f64) {
    let ch = &CHARS[idx];
    let theta = (t / ch.sp as f64 * TAU as f64) as f32 + kw.phase;
    let mut dy = -5.0 * (1.0 - theta.cos());
    let mut dx = 0.0;
    if ch.name == "cloud" {
        dx = 4.0 * (t as f32 * TAU / 3.2).sin();
        dy = 0.0;
    }
    let squish = ((kw.squish_until - t) / 0.55).clamp(0.0, 1.0) as f32;
    let sx = 1.0 + 0.2 * squish;
    let sy = 1.0 - 0.2 * squish;
    let ex = kw.display_ex(t);
    let tex = art.get(ctx, format!("char:{}:{}", ch.name, ex.name()), || art::char_svg(ch, ex));
    let rect = Rect::from_center_size(center + Vec2::new(dx, dy), size * Vec2::new(sx, sy));
    img(p, &tex, rect, Color32::WHITE);

    // orbiting sparkles
    for k in 0..2 {
        let a = t as f32 * (0.9 + k as f32 * 0.4) + kw.phase + k as f32 * 2.0;
        let pos = center + Vec2::new(a.cos(), a.sin()) * (size.x * 0.46);
        p.circle_filled(pos, 5.0, Color32::from_rgba_unmultiplied(255, 255, 255, 60));
        p.circle_filled(pos, 2.4, Color32::WHITE);
    }
    // speech bubble
    if t < kw.talk_until {
        let w = ch.say.chars().count() as f32 * 8.0 + 18.0;
        let r = Rect::from_center_size(Pos2::new(center.x, rect.top() - 6.0), Vec2::new(w, 22.0));
        p.rect_filled(r, 12.0, Color32::WHITE);
        p.text(r.center(), Align2::CENTER_CENTER, ch.say, medium(14.0), Color32::from_rgb(194, 24, 91));
    }
}

impl LightRec {
    fn new(cc: &eframe::CreationContext<'_>) -> Self {
        setup_fonts(&cc.egui_ctx);
        let mut rng = Rng(0x9E37_79B9_7F4A_7C15);
        let kws = (0..CHARS.len()).map(|i| Kw::new(i, &mut rng)).collect();
        Self {
            capture: Capture::Area,
            audio: Audio::Computer,
            audio_picked_at: -10.0,
            mode: Mode::Dark,
            accent: ACCENTS[0].1,
            smaller: false,
            compat: false,
            crash_safe: true,
            recording: false,
            started: None,
            stop: None,
            outcome: Arc::new(Mutex::new(None)),
            current_out: None,
            settings_open: false,
            about_open: false,
            max_fps: settings::number("max_fps", 120),
            max_height: settings::number("max_height", 0),
            folder: settings::value("folder").unwrap_or_else(default_folder),
            status: "Ready  ·  Ctrl + Alt + R".into(),
            art: Art::default(),
            kws,
            rng,
        }
    }

    fn accent_name(&self) -> &'static str {
        ACCENTS.iter().find(|a| a.1 == self.accent).map(|a| a.0).unwrap_or("Blue")
    }

    fn start_recording(&mut self) {
        let target = match self.capture {
            Capture::Screen => {
                let mut p = POINT::default();
                unsafe {
                    let _ = GetCursorPos(&mut p);
                }
                let hmon = unsafe { MonitorFromPoint(p, MONITOR_DEFAULTTOPRIMARY) };
                recorder::Target::Monitor { hmon: hmon.0 as isize, crop: None }
            }
            Capture::Window => match picker::pick(true) {
                picker::Pick::Window(h) => recorder::Target::Window(h),
                _ => {
                    self.status = "Cancelled".into();
                    return;
                }
            },
            Capture::Area => match picker::pick(false) {
                picker::Pick::Region(r) => region_target(r),
                _ => {
                    self.status = "Cancelled".into();
                    return;
                }
            },
        };
        let audio = match self.audio {
            Audio::Computer => recorder::AudioMode::System,
            Audio::Mic => recorder::AudioMode::SystemAndMic,
            Audio::Off => recorder::AudioMode::None,
        };
        let opts = recorder::Options { audio, fragmented: self.crash_safe, compat: self.compat, hevc: false, small: self.smaller };
        let stop = Arc::new(AtomicBool::new(false));
        let slot = self.outcome.clone();
        *slot.lock().unwrap() = None;
        let path = output_path(&self.folder);
        self.current_out = Some(path.clone());
        recorder::spawn(target, opts, path, stop.clone(), move |res| {
            *slot.lock().unwrap() = Some(res);
        });
        self.stop = Some(stop);
        self.recording = true;
        self.started = Some(Instant::now());
        self.status = "Recording".into();
    }

    fn stop_recording(&mut self) {
        if let Some(s) = &self.stop {
            s.store(true, Ordering::Relaxed);
        }
        self.status = "Saving…".into();
    }

    fn poll_outcome(&mut self) {
        let done = self.outcome.lock().unwrap().take();
        if let Some(res) = done {
            self.recording = false;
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
        }
    }

    fn save_settings(&self) {
        if let Some(path) = settings::path() {
            if let Some(dir) = path.parent() {
                let _ = std::fs::create_dir_all(dir);
            }
            let _ = std::fs::write(path, format!("folder={}\nmax_fps={}\nmax_height={}\n", self.folder, self.max_fps, self.max_height));
        }
    }

    fn open_folder(&self) {
        let _ = std::process::Command::new("explorer").arg(&self.folder).spawn();
    }

    fn draw_doodles(&mut self, ctx: &egui::Context, p: &Painter, glass: Rect, t: f64) {
        let (a, b) = art::doodles_for(self.accent_name());
        let accent = self.accent;
        let hex = format!("#{:02x}{:02x}{:02x}", accent.r(), accent.g(), accent.b());
        let corners = [
            (Pos2::new(glass.left() - 22.0, glass.top() - 22.0), a, b),
            (Pos2::new(glass.right() - 98.0, glass.top() - 22.0), b, a),
            (Pos2::new(glass.left() - 22.0, glass.bottom() - 98.0), a, b),
            (Pos2::new(glass.right() - 98.0, glass.bottom() - 98.0), b, a),
        ];
        for (i, (origin, big, small)) in corners.into_iter().enumerate() {
            let bob = 8.0 * (t as f32 * TAU / 6.0 + i as f32).sin();
            let tb = self.art.get(ctx, format!("doodle:{hex}:{big}"), || art::motif_svg(big, &hex));
            let ts = self.art.get(ctx, format!("doodle:{hex}:{small}"), || art::motif_svg(small, &hex));
            let rb = Rect::from_min_size(origin + Vec2::new(8.0, 8.0 + bob), Vec2::splat(74.0));
            let rs = Rect::from_min_size(origin + Vec2::new(80.0, 74.0 - bob), Vec2::splat(34.0));
            img(p, &tb, rb, Color32::from_white_alpha(220));
            img(p, &ts, rs, Color32::from_white_alpha(220));
        }
    }

    fn draw_window(&mut self, ctx: &egui::Context, ui: &mut egui::Ui, t: f64, dark: bool) {
        let glass_rect = ui.max_rect().shrink(10.0);
        let p = ui.painter().clone();
        let ink = if dark { Color32::WHITE } else { Color32::from_rgb(13, 42, 87) };
        let muted = Color32::from_rgba_unmultiplied(ink.r(), ink.g(), ink.b(), 153);
        let glass = if dark { Color32::from_rgba_unmultiplied(255, 255, 255, 18) } else { Color32::from_rgba_unmultiplied(255, 255, 255, 140) };
        let edge = if dark { Color32::from_rgba_unmultiplied(255, 255, 255, 36) } else { Color32::from_rgba_unmultiplied(20, 60, 130, 46) };
        let accent = self.accent;
        let pink = self.accent_name() == "Pink";

        self.draw_doodles(ctx, &p, glass_rect, t);
        p.rect_filled(glass_rect, 34.0, glass);
        let border = if self.recording { Color32::from_rgba_unmultiplied(255, 77, 94, 150) } else { edge };
        p.rect_stroke(glass_rect, 34.0, Stroke::new(1.0, border));
        if self.recording {
            let col = Color32::from_rgba_unmultiplied(accent.r(), accent.g(), accent.b(), 255);
            p.add(Shape::mesh(wave_mesh(glass_rect, 10.0, 0.9, 0.0, t as f32, col)));
            p.add(Shape::mesh(wave_mesh(glass_rect, 14.0, -0.6, 1.7, t as f32, Color32::from_rgba_unmultiplied(accent.r(), accent.g(), accent.b(), 140))));
            p.add(Shape::mesh(wave_mesh(glass_rect, 18.0, 0.4, 3.1, t as f32, Color32::from_rgba_unmultiplied(accent.r(), accent.g(), accent.b(), 80))));
        }

        let inner = glass_rect.shrink(18.0);
        let (x0, w) = (inner.left(), inner.width());
        let mut y = inner.top();

        // ----- header -----
        let squircle = self.art.get(ctx, "squircle".into(), || SQUIRCLE.to_string());
        img(&p, &squircle, Rect::from_min_size(Pos2::new(x0, y), Vec2::splat(44.0)), Color32::WHITE);
        p.text(Pos2::new(x0 + 54.0, y + 4.0), Align2::LEFT_TOP, "LightRec", bold(26.0), ink);
        p.text(Pos2::new(x0 + 54.0, y + 30.0), Align2::LEFT_TOP, "Fast, clean screen recording", medium(15.0), muted);

        let ctl = [("min", art::ICON_MIN), ("max", if ui.ctx().input(|i| i.viewport().maximized.unwrap_or(false)) { art::ICON_RESTORE } else { art::ICON_MAX }), ("close", art::ICON_CLOSE)];
        for (i, (key, icon)) in ctl.into_iter().enumerate() {
            let r = Rect::from_min_size(Pos2::new(inner.right() - 3.0 * 32.0 + i as f32 * 32.0, y + 2.0), Vec2::splat(30.0));
            let hovered = ui.rect_contains_pointer(r);
            let fill = if key == "close" && hovered { REC_RED } else if hovered { Color32::from_rgba_unmultiplied(255, 255, 255, 50) } else { glass };
            p.rect_filled(r, 10.0, fill);
            p.rect_stroke(r, 10.0, Stroke::new(1.0, edge));
            let tex = self.art.get(ctx, format!("icon:{key}:{}", if dark { "w" } else { "d" }), || art::icon(icon, &hex_of(ink)));
            img(&p, &tex, r.shrink(7.0), Color32::WHITE);
            if ui.interact(r, ui.id().with(key), Sense::click()).clicked() {
                match key {
                    "min" => ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(true)),
                    "max" => {
                        let max = ctx.input(|i| i.viewport().maximized.unwrap_or(false));
                        ctx.send_viewport_cmd(egui::ViewportCommand::Maximized(!max));
                    }
                    _ => ctx.send_viewport_cmd(egui::ViewportCommand::Close),
                }
            }
        }
        // drag the window from the header's empty area
        let drag = ui.interact(Rect::from_min_size(Pos2::new(x0, y), Vec2::new(w - 110.0, 44.0)), ui.id().with("drag"), Sense::drag());
        if drag.dragged() {
            ctx.send_viewport_cmd(egui::ViewportCommand::StartDrag);
        }
        y += 54.0;

        // ----- characters in the top row (pink only) -----
        if pink {
            for i in 0..6 {
                let cx = x0 + 29.0 + i as f32 * (w - 58.0) / 5.0;
                let kw = &self.kws[i];
                draw_char(&mut self.art, ctx, &p, kw, i, Pos2::new(cx, y + 30.0), Vec2::new(58.0, 60.0), t);
            }
            y += 64.0;
        }

        // ----- capture -----
        label(&p, x0, y + 12.0, "CAPTURE", muted);
        y += 31.0;
        let tile_w = (w - 20.0) / 3.0;
        for (i, (text, icon, value)) in [("Selected area", art::ICON_AREA, Capture::Area), ("Window", art::ICON_WINDOW, Capture::Window), ("Full screen", art::ICON_SCREEN, Capture::Screen)]
            .into_iter()
            .enumerate()
        {
            let r = Rect::from_min_size(Pos2::new(x0 + i as f32 * (tile_w + 10.0), y), Vec2::new(tile_w, 82.0));
            let sel = self.capture == value;
            let fill = if sel { accent } else { glass };
            p.rect_filled(r, 22.0, fill);
            p.rect_stroke(r, 22.0, Stroke::new(1.0, edge));
            let col = if sel { Color32::WHITE } else { ink };
            let tex = self.art.get(ctx, format!("tile:{i}:{}", hex_of(col)), || art::icon(icon, &hex_of(col)));
            img(&p, &tex, Rect::from_center_size(Pos2::new(r.center().x, r.top() + 27.0), Vec2::splat(30.0)), Color32::WHITE);
            p.text(Pos2::new(r.center().x, r.top() + 58.0), Align2::CENTER_CENTER, text, medium(16.0), col);
            if sel {
                p.circle_filled(Pos2::new(r.center().x, r.bottom() + 6.0), 3.0, ink);
            }
            if ui.interact(r, ui.id().with(("cap", i)), Sense::click()).clicked() {
                self.capture = value;
            }
        }
        y += 82.0 + 12.0;

        // ----- audio -----
        label(&p, x0, y + 12.0, "AUDIO", muted);
        y += 31.0;
        let bar = Rect::from_min_size(Pos2::new(x0, y), Vec2::new(w, 48.0));
        p.rect_filled(bar, 20.0, glass);
        p.rect_stroke(bar, 20.0, Stroke::new(1.0, edge));
        let options = [("Computer", Audio::Computer), ("Comp + Mic", Audio::Mic), ("No sound", Audio::Off)];
        let slot = (w - 10.0) / 3.0;
        let pop = (1.0 - ((t - self.audio_picked_at) / 0.6).clamp(0.0, 1.0)) as f32;
        for (i, (text, value)) in options.into_iter().enumerate() {
            let r = Rect::from_min_size(Pos2::new(x0 + 5.0 + i as f32 * slot, y + 5.0), Vec2::new(slot, 38.0));
            if self.audio == value {
                p.rect_filled(r.shrink(0.0), 16.0, Color32::from_rgba_unmultiplied(255, 255, 255, if dark { 180 } else { 230 }));
                glow_text(&p, r.center(), text, 16.0, accent, pop);
            } else {
                p.text(r.center(), Align2::CENTER_CENTER, text, medium(16.0), ink);
            }
            if ui.interact(r, ui.id().with(("aud", i)), Sense::click()).clicked() && self.audio != value {
                self.audio = value;
                self.audio_picked_at = t;
            }
        }
        y += 48.0 + 12.0;

        // ----- options -----
        label(&p, x0, y + 12.0, "OPTIONS", muted);
        y += 31.0;
        let rows = [
            ("Smaller files", "About 60% less size, slightly softer", 0),
            ("Compatibility mode", "Use if the video comes out empty", 1),
            ("Crash-safe file", "Survives a crash or power cut", 2),
        ];
        for (name, hint, idx) in rows {
            let r = Rect::from_min_size(Pos2::new(x0, y), Vec2::new(w, 53.0));
            p.rect_filled(r, 18.0, glass);
            p.rect_stroke(r, 18.0, Stroke::new(1.0, edge));
            p.text(Pos2::new(r.left() + 16.0, r.top() + 11.0), Align2::LEFT_TOP, name, medium(16.0), ink);
            p.text(Pos2::new(r.left() + 16.0, r.top() + 31.0), Align2::LEFT_TOP, hint, medium(13.0), muted);
            let value = match idx { 0 => self.smaller, 1 => self.compat, _ => self.crash_safe };
            let sw = Rect::from_min_size(Pos2::new(r.right() - 62.0, r.center().y - 13.0), Vec2::new(46.0, 26.0));
            let on_col = if value { accent } else { Color32::from_rgba_unmultiplied(0, 30, 90, 80) };
            p.rect_filled(sw, 13.0, on_col);
            let kx = if value { sw.right() - 23.0 } else { sw.left() + 13.0 };
            p.circle_filled(Pos2::new(kx, sw.center().y), 10.0, Color32::WHITE);
            if ui.interact(r, ui.id().with(("row", idx)), Sense::click()).clicked() {
                match idx {
                    0 => self.smaller = !self.smaller,
                    1 => self.compat = !self.compat,
                    _ => self.crash_safe = !self.crash_safe,
                }
            }
            y += 53.0 + 5.0;
        }

        // ----- record -----
        y += 30.0;
        let rec_center = Pos2::new(x0 + w / 2.0, y + 36.0);
        if self.recording {
            for k in 0..2 {
                let ph = ((t as f32 + k as f32 * 0.9) % 1.8) / 1.8;
                let a = ((1.0 - ph) * 170.0) as u8;
                p.circle_stroke(rec_center, 36.0 + 18.0 * ph, Stroke::new(2.0, Color32::from_rgba_unmultiplied(255, 77, 94, a)));
            }
        }
        p.circle_filled(rec_center, 36.0, Color32::from_rgba_unmultiplied(255, 255, 255, 90));
        p.circle_stroke(rec_center, 36.0, Stroke::new(1.0, edge));
        if self.recording {
            p.rect_filled(Rect::from_center_size(rec_center, Vec2::splat(34.0)), 12.0, REC_RED);
        } else {
            p.circle_filled(rec_center, 28.0, REC_RED);
        }
        let rec_resp = ui.interact(Rect::from_center_size(rec_center, Vec2::splat(72.0)), ui.id().with("rec"), Sense::click());
        let elapsed = self.started.map(|s| s.elapsed().as_secs()).unwrap_or(0);
        p.text(Pos2::new(rec_center.x, y + 80.0), Align2::CENTER_CENTER, format!("{:02}:{:02}", elapsed / 60, elapsed % 60), bold(40.0), ink);
        p.text(Pos2::new(rec_center.x, y + 126.0), Align2::CENTER_CENTER, &self.status, medium(15.0), muted);
        if self.recording {
            let size_mb = self.current_out.as_ref().and_then(|p| std::fs::metadata(p).ok()).map(|m| m.len()).unwrap_or(0) as f64 / 1_048_576.0;
            let chips = [format!("{} fps", recorder::STATS.target_fps()), format!("{size_mb:.1} MB")];
            for (i, c) in chips.iter().enumerate() {
                let cw = 80.0;
                let r = Rect::from_center_size(Pos2::new(rec_center.x + (i as f32 - 0.5) * (cw + 8.0), y + 150.0), Vec2::new(cw, 24.0));
                p.rect_filled(r, 12.0, glass);
                p.rect_stroke(r, 12.0, Stroke::new(1.0, edge));
                p.text(r.center(), Align2::CENTER_CENTER, c, medium(14.0), ink);
            }
        }
        if rec_resp.clicked() {
            if self.recording { self.stop_recording(); } else { self.start_recording(); }
        }
        let big_y = rec_center.y;
        // big characters beside the record button (pink only)
        if pink {
            let (lc, rc) = (Pos2::new(x0 + 38.0, big_y), Pos2::new(inner.right() - 38.0, big_y));
            draw_char(&mut self.art, ctx, &p, &self.kws[6], 6, lc, Vec2::new(76.0, 72.0), t);
            draw_char(&mut self.art, ctx, &p, &self.kws[7], 7, rc, Vec2::new(76.0, 72.0), t);
            let mid = Pos2::new(x0 + w / 2.0, y + 172.0 + 8.0 + 36.0);
            draw_char(&mut self.art, ctx, &p, &self.kws[8], 8, mid, Vec2::new(76.0, 72.0), t);
        }
        y += 172.0 + if pink { 80.0 + 6.0 } else { 0.0 };

        // ----- bottom bar -----
        let bottom = Rect::from_min_size(Pos2::new(x0, inner.bottom() - 52.0), Vec2::new(w, 52.0));
        p.rect_filled(bottom, 22.0, glass);
        p.rect_stroke(bottom, 22.0, Stroke::new(1.0, edge));
        for (i, (icon, key)) in [(art::ICON_FOLDER, "folder"), (art::ICON_GEAR, "gear"), (art::ICON_INFO, "info")].into_iter().enumerate() {
            let c = Pos2::new(bottom.left() + bottom.width() * (1.0 + 2.0 * i as f32) / 6.0, bottom.center().y);
            let r = Rect::from_center_size(c, Vec2::splat(40.0));
            let tex = self.art.get(ctx, format!("icon:{key}:{}", hex_of(ink)), || art::icon(icon, &hex_of(ink)));
            img(&p, &tex, Rect::from_center_size(c, Vec2::splat(22.0)), Color32::WHITE);
            if ui.interact(r, ui.id().with(key), Sense::click()).clicked() {
                match key {
                    "folder" => self.open_folder(),
                    "gear" => self.settings_open = true,
                    _ => self.about_open = true,
                }
            }
        }
        let _ = y;
    }

    fn draw_settings(&mut self, ctx: &egui::Context, glass: Rect, a: f32, dark: bool) {
        let ink = if dark { Color32::WHITE } else { Color32::from_rgb(13, 42, 87) };
        let muted = Color32::from_rgba_unmultiplied(ink.r(), ink.g(), ink.b(), 153);
        let panel_bg = if dark { Color32::from_rgba_unmultiplied(8, 12, 20, 247) } else { Color32::from_rgba_unmultiplied(244, 249, 255, 247) };
        let glass_chip = if dark { Color32::from_rgba_unmultiplied(255, 255, 255, 18) } else { Color32::from_rgba_unmultiplied(255, 255, 255, 140) };
        let edge = if dark { Color32::from_rgba_unmultiplied(255, 255, 255, 36) } else { Color32::from_rgba_unmultiplied(20, 60, 130, 46) };
        let accent = self.accent;

        egui::Area::new(Id::new("settings_overlay"))
            .order(Order::Foreground)
            .fixed_pos(glass.min)
            .show(ctx, |ui| {
                ui.set_min_size(glass.size());
                ui.set_max_size(glass.size());
                let p = ui.painter().clone();
                p.rect_filled(glass, 34.0, Color32::from_rgba_unmultiplied(0, 6, 20, (150.0 * a) as u8));
                let s = 0.9 + 0.1 * a;
                let r = Rect::from_center_size(glass.center() + Vec2::new(0.0, (1.0 - a) * 40.0), glass.size() * s);
                p.rect_filled(r, 34.0, panel_bg);
                p.rect_stroke(r, 34.0, Stroke::new(1.0, edge));
                if a < 0.6 {
                    return;
                }
                let inner = r.shrink(18.0);
                let x0 = inner.left();
                let mut y = inner.top();
                let back = Rect::from_min_size(Pos2::new(x0, y), Vec2::splat(30.0));
                p.rect_filled(back, 10.0, glass_chip);
                let tex = self.art.get(ctx, format!("icon:back:{}", hex_of(ink)), || art::icon(art::ICON_BACK, &hex_of(ink)));
                img(&p, &tex, back.shrink(7.0), Color32::WHITE);
                p.text(Pos2::new(x0 + 40.0, y + 15.0), Align2::LEFT_CENTER, "Settings", bold(26.0), ink);
                if ui.interact(back, ui.id().with("back"), Sense::click()).clicked() {
                    self.settings_open = false;
                }
                y += 50.0;

                p.text(Pos2::new(x0, y), Align2::LEFT_TOP, "Accent color", bold(15.0), muted);
                y += 22.0;
                for (i, (name, c)) in ACCENTS.into_iter().enumerate() {
                    let center = Pos2::new(x0 + 19.0 + i as f32 * 50.0, y + 19.0);
                    p.circle_filled(center, 19.0, c);
                    if accent == c {
                        p.circle_stroke(center, 23.0, Stroke::new(2.0, ink));
                    }
                    if ui.interact(Rect::from_center_size(center, Vec2::splat(38.0)), ui.id().with(("sw", name)), Sense::click()).clicked() {
                        self.accent = c;
                    }
                }
                y += 50.0;

                p.text(Pos2::new(x0, y), Align2::LEFT_TOP, "Mode", bold(15.0), muted);
                y += 22.0;
                for (i, (label, m)) in [("Dark", Mode::Dark), ("Light", Mode::Light)].into_iter().enumerate() {
                    let r = Rect::from_min_size(Pos2::new(x0 + i as f32 * 96.0, y), Vec2::new(88.0, 36.0));
                    chip(&p, r, label, self.mode == m, accent, glass_chip, ink);
                    if ui.interact(r, ui.id().with(("mode", i)), Sense::click()).clicked() {
                        self.mode = m;
                    }
                }
                y += 50.0;

                p.text(Pos2::new(x0, y), Align2::LEFT_TOP, "Frame rate", bold(15.0), muted);
                y += 22.0;
                for (i, fps) in [30u32, 60, 120, 144].into_iter().enumerate() {
                    let r = Rect::from_min_size(Pos2::new(x0 + i as f32 * 80.0, y), Vec2::new(72.0, 36.0));
                    chip(&p, r, &fps.to_string(), self.max_fps == fps, accent, glass_chip, ink);
                    if ui.interact(r, ui.id().with(("fps", i)), Sense::click()).clicked() {
                        self.max_fps = fps;
                    }
                }
                y += 50.0;

                p.text(Pos2::new(x0, y), Align2::LEFT_TOP, "Maximum resolution", bold(15.0), muted);
                y += 22.0;
                for (i, (label, h)) in [("720p", 720u32), ("1080p", 1080), ("1440p", 1440), ("Native", 0)].into_iter().enumerate() {
                    let r = Rect::from_min_size(Pos2::new(x0 + i as f32 * 84.0, y), Vec2::new(76.0, 36.0));
                    chip(&p, r, label, self.max_height == h, accent, glass_chip, ink);
                    if ui.interact(r, ui.id().with(("res", i)), Sense::click()).clicked() {
                        self.max_height = h;
                    }
                }
                y += 50.0;

                p.text(Pos2::new(x0, y), Align2::LEFT_TOP, "Save recordings to", bold(15.0), muted);
                y += 22.0;
                ui.put(Rect::from_min_size(Pos2::new(x0, y), Vec2::new(inner.width(), 34.0)), egui::TextEdit::singleline(&mut self.folder));
                y += 50.0;

                let reset = Rect::from_min_size(Pos2::new(inner.right() - 176.0, y), Vec2::new(80.0, 36.0));
                let save = Rect::from_min_size(Pos2::new(inner.right() - 90.0, y), Vec2::new(90.0, 36.0));
                chip(&p, reset, "Reset", false, accent, glass_chip, ink);
                chip(&p, save, "Save", true, accent, glass_chip, ink);
                if ui.interact(reset, ui.id().with("reset"), Sense::click()).clicked() {
                    self.accent = ACCENTS[0].1;
                    self.mode = Mode::Dark;
                    self.max_fps = 120;
                    self.max_height = 0;
                }
                if ui.interact(save, ui.id().with("save"), Sense::click()).clicked() {
                    self.save_settings();
                    self.status = "Settings saved".into();
                    self.settings_open = false;
                }
            });
    }

    fn draw_about(&mut self, ctx: &egui::Context, glass: Rect, a: f32, t: f64, dark: bool) {
        let ink = if dark { Color32::WHITE } else { Color32::from_rgb(13, 42, 87) };
        let muted = Color32::from_rgba_unmultiplied(ink.r(), ink.g(), ink.b(), 180);
        let panel_bg = if dark { Color32::from_rgba_unmultiplied(8, 12, 20, 247) } else { Color32::from_rgba_unmultiplied(244, 249, 255, 247) };
        let glass_chip = if dark { Color32::from_rgba_unmultiplied(255, 255, 255, 18) } else { Color32::from_rgba_unmultiplied(255, 255, 255, 140) };
        let edge = if dark { Color32::from_rgba_unmultiplied(255, 255, 255, 36) } else { Color32::from_rgba_unmultiplied(20, 60, 130, 46) };
        let accent = self.accent;
        let beat = 1.0 + 0.18 * (((t as f32 * TAU / 1.4).sin()).max(0.0));

        egui::Area::new(Id::new("about_overlay"))
            .order(Order::Foreground)
            .fixed_pos(glass.min)
            .show(ctx, |ui| {
                ui.set_min_size(glass.size());
                ui.set_max_size(glass.size());
                let p = ui.painter().clone();
                p.rect_filled(glass, 34.0, Color32::from_rgba_unmultiplied(0, 6, 20, (150.0 * a) as u8));
                let card_size = Vec2::new(320.0, 260.0) * ease_out_back(a.clamp(0.0, 1.0)).max(0.0);
                let card = Rect::from_center_size(glass.center(), card_size);
                p.rect_filled(card, 30.0, panel_bg);
                p.rect_stroke(card, 30.0, Stroke::new(1.0, edge));
                if a < 0.6 {
                    return;
                }
                let heart = self.art.get(ctx, format!("heart:{}", hex_of(accent)), || art::heart_svg(&hex_of(accent)));
                let hs = 58.0 * beat;
                img(&p, &heart, Rect::from_center_size(Pos2::new(card.center().x, card.top() + 56.0), Vec2::splat(hs)), Color32::WHITE);
                p.text(Pos2::new(card.center().x, card.top() + 110.0), Align2::CENTER_CENTER, "LightRec", bold(26.0), ink);
                p.text(Pos2::new(card.center().x, card.top() + 146.0), Align2::CENTER_CENTER, "Made with pure fustration and love,", medium(17.0), muted);
                p.text(Pos2::new(card.center().x, card.top() + 168.0), Align2::CENTER_CENTER, "by claude and me", medium(17.0), muted);
                let close = Rect::from_center_size(Pos2::new(card.center().x, card.bottom() - 42.0), Vec2::new(110.0, 36.0));
                chip(&p, close, "Close", true, accent, glass_chip, ink);
                if ui.interact(close, ui.id().with("close_about"), Sense::click()).clicked() {
                    self.about_open = false;
                }
            });
    }
}

/// Simple rounded chip (used by the settings panel and About).
fn chip(p: &Painter, r: Rect, label: &str, selected: bool, accent: Color32, glass: Color32, ink: Color32) {
    if selected {
        p.rect_filled(r, 14.0, accent);
    } else {
        p.rect_filled(r, 14.0, glass);
    }
    let col = if selected { Color32::WHITE } else { ink };
    p.text(r.center(), Align2::CENTER_CENTER, label, medium(15.0), col);
}

fn label(p: &Painter, x: f32, y: f32, text: &str, col: Color32) {
    p.text(Pos2::new(x + 4.0, y), Align2::LEFT_CENTER, text, bold(15.0), col);
}

fn hex_of(c: Color32) -> String {
    format!("#{:02x}{:02x}{:02x}", c.r(), c.g(), c.b())
}

impl eframe::App for LightRec {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.poll_outcome();
        ctx.request_repaint_after(Duration::from_millis(33));
        let t = ctx.input(|i| i.time);
        let dark = self.mode == Mode::Dark;
        let ink = if dark { Color32::WHITE } else { Color32::from_rgb(13, 42, 87) };
        let mut visuals = if dark { egui::Visuals::dark() } else { egui::Visuals::light() };
        visuals.override_text_color = Some(ink);
        ctx.set_visuals(visuals);

        for i in 0..self.kws.len() {
            let mut kw = std::mem::replace(&mut self.kws[i], Kw { ex: Ex::Open, ex_until: 0.0, chain: false, next_ex: 0.0, blink_next: 0.0, blink_until: 0.0, squish_until: 0.0, talk_until: 0.0, bursts: Vec::new(), phase: 0.0 });
            kw.tick(t, &mut self.rng);
            self.kws[i] = kw;
        }

        egui::CentralPanel::default().frame(egui::Frame::none()).show(ctx, |ui| {
            self.draw_window(ctx, ui, t, dark);
        });

        let glass = ctx.screen_rect().shrink(10.0);
        let sa = ctx.animate_bool_with_time(Id::new("settings_anim"), self.settings_open, 0.45);
        if sa > 0.001 {
            self.draw_settings(ctx, glass, sa, dark);
        }
        let aa = ctx.animate_bool_with_time(Id::new("about_anim"), self.about_open, 0.45);
        if aa > 0.001 {
            self.draw_about(ctx, glass, aa, t, dark);
        }
    }
}

fn main() -> eframe::Result<()> {
    log::init();
    sys::init_process();
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([440.0, 900.0])
            .with_decorations(false)
            .with_transparent(true)
            .with_title("LightRec"),
        ..Default::default()
    };
    eframe::run_native("LightRec", options, Box::new(|cc| Ok(Box::new(LightRec::new(cc)))))
}
