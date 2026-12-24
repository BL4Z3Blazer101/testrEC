#![windows_subsystem = "windows"]

//! LightRec UI (egui). Draws the window and animations, and drives the recording engine.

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

use eframe::egui::{
    self, Align2, Color32, FontData, FontDefinitions, FontFamily, FontId, Pos2, Rect, RichText, Sense, Stroke, Vec2,
};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use windows::Win32::Foundation::{POINT, RECT};
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MonitorFromPoint, MonitorFromRect, MONITORINFO, MONITOR_DEFAULTTONEAREST, MONITOR_DEFAULTTOPRIMARY,
};
use windows::Win32::System::SystemInformation::GetLocalTime;
use windows::Win32::UI::WindowsAndMessaging::GetCursorPos;

const BOLD: &[u8] = include_bytes!("../assets/Satoshi-Bold.otf");
const MEDIUM: &[u8] = include_bytes!("../assets/Satoshi-Medium.otf");

const ACCENTS: [(&str, Color32); 7] = [
    ("Blue", Color32::from_rgb(47, 134, 240)),
    ("Teal", Color32::from_rgb(20, 184, 166)),
    ("Purple", Color32::from_rgb(139, 92, 246)),
    ("Pink", Color32::from_rgb(236, 72, 153)),
    ("Orange", Color32::from_rgb(249, 115, 22)),
    ("Green", Color32::from_rgb(34, 197, 94)),
    ("Red", Color32::from_rgb(239, 68, 68)),
];

#[derive(PartialEq, Clone, Copy)]
enum Capture { Area, Window, Screen }

#[derive(PartialEq, Clone, Copy)]
enum Audio { Computer, Mic, Off }

#[derive(PartialEq, Clone, Copy)]
enum Mode { Dark, Light }

type Outcome = Arc<Mutex<Option<Result<PathBuf, String>>>>;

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
    settings_open: bool,
    about_open: bool,
    max_fps: u32,
    max_height: u32,
    folder: String,
    status: String,
}

fn heavy() -> FontFamily { FontFamily::Name("bold".into()) }
fn regular() -> FontFamily { FontFamily::Name("medium".into()) }

fn setup_fonts(ctx: &egui::Context) {
    let mut fonts = FontDefinitions::default();
    fonts.font_data.insert("medium".into(), FontData::from_static(MEDIUM));
    fonts.font_data.insert("bold".into(), FontData::from_static(BOLD));
    fonts.families.entry(FontFamily::Proportional).or_default().insert(0, "medium".into());
    fonts.families.insert(heavy(), vec!["bold".into(), "medium".into()]);
    fonts.families.insert(regular(), vec!["medium".into()]);
    ctx.set_fonts(fonts);
}

/// Soft wave bands rolling across the bottom of the window while recording.
fn draw_waves(p: &egui::Painter, win: Rect, accent: Color32, t: f32) {
    let base = win.bottom() - win.height() * 0.46;
    let layers = [(10.0_f32, 0.9_f32, 0.0_f32, 255u8), (14.0, -0.6, 1.7, 140), (18.0, 0.4, 3.1, 80)];
    for (amp, speed, phase, alpha) in layers {
        let col = Color32::from_rgba_unmultiplied(accent.r(), accent.g(), accent.b(), alpha);
        let mut x = win.left();
        while x < win.right() {
            let y = base + amp * ((x * 0.02) + t * speed + phase).sin();
            p.rect_filled(Rect::from_min_max(Pos2::new(x, y), Pos2::new(x + 3.0, win.bottom())), 0.0, col);
            x += 3.0;
        }
    }
}

/// Selected text pops slightly and glows in the accent colour.
fn glow_text(p: &egui::Painter, pos: Pos2, text: &str, size: f32, accent: Color32, pop: f32) {
    let font = FontId::new(size * (1.0 + 0.2 * pop), regular());
    for k in 0..8 {
        let a = k as f32 * std::f32::consts::TAU / 8.0;
        let off = Vec2::new(a.cos(), a.sin()) * (2.0 + 4.0 * pop);
        p.text(pos + off, Align2::CENTER_CENTER, text, font.clone(), accent.gamma_multiply(0.35));
    }
    p.text(pos, Align2::CENTER_CENTER, text, font, accent);
}

/// Monitor-relative crop for a region picked on the virtual desktop.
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

impl LightRec {
    fn new(cc: &eframe::CreationContext<'_>) -> Self {
        setup_fonts(&cc.egui_ctx);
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
            settings_open: false,
            about_open: false,
            max_fps: settings::number("max_fps", 120),
            max_height: settings::number("max_height", 0),
            folder: settings::value("folder").unwrap_or_else(default_folder),
            status: "Ready  ·  Ctrl + Alt + R".into(),
        }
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
        let opts = recorder::Options {
            audio,
            fragmented: self.crash_safe,
            compat: self.compat,
            hevc: false,
            small: self.smaller,
        };
        let stop = Arc::new(AtomicBool::new(false));
        let slot = self.outcome.clone();
        *slot.lock().unwrap() = None;
        recorder::spawn(target, opts, output_path(&self.folder), stop.clone(), move |res| {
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

    /// Picks up the result from the recorder thread once the file is finished.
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
                    if copied {
                        format!("Saved {name} · copied to clipboard")
                    } else {
                        format!("Saved {name}")
                    }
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
            let text = format!(
                "folder={}\nmax_fps={}\nmax_height={}\n",
                self.folder, self.max_fps, self.max_height
            );
            let _ = std::fs::write(path, text);
        }
    }
}

impl eframe::App for LightRec {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.poll_outcome();
        let t = ctx.input(|i| i.time);
        if self.recording {
            ctx.request_repaint();
        } else {
            ctx.request_repaint_after(std::time::Duration::from_millis(250));
        }

        let dark = self.mode == Mode::Dark;
        let ink = if dark { Color32::WHITE } else { Color32::from_rgb(13, 42, 87) };
        let mut visuals = if dark { egui::Visuals::dark() } else { egui::Visuals::light() };
        visuals.override_text_color = Some(ink);
        ctx.set_visuals(visuals);

        let glass = if dark {
            Color32::from_rgba_unmultiplied(255, 255, 255, 22)
        } else {
            Color32::from_rgba_unmultiplied(255, 255, 255, 150)
        };
        let edge = if dark {
            Color32::from_rgba_unmultiplied(255, 255, 255, 60)
        } else {
            Color32::from_rgba_unmultiplied(20, 60, 130, 45)
        };
        let muted = Color32::from_rgba_unmultiplied(ink.r(), ink.g(), ink.b(), 170);

        egui::CentralPanel::default().frame(egui::Frame::none()).show(ctx, |ui| {
            let win = ui.max_rect().shrink(10.0);
            let p = ui.painter().clone();
            p.rect_filled(win, 34.0, glass);
            p.rect_stroke(win, 34.0, Stroke::new(1.0_f32, edge));
            if self.recording {
                draw_waves(&p, win, self.accent, t as f32);
            }

            let drag = ui.interact(
                Rect::from_min_size(win.min, Vec2::new(win.width(), 56.0)),
                ui.id().with("drag"),
                Sense::drag(),
            );
            if drag.dragged() {
                ctx.send_viewport_cmd(egui::ViewportCommand::StartDrag);
            }

            ui.allocate_new_ui(egui::UiBuilder::new().max_rect(win.shrink(20.0)), |ui| {
                ui.spacing_mut().item_spacing = Vec2::new(8.0, 8.0);

                ui.horizontal(|ui| {
                    ui.label(RichText::new("LightRec").font(FontId::new(26.0, heavy())));
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.add(egui::Button::new("×").min_size(Vec2::splat(26.0))).on_hover_text("Close").clicked() {
                            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                        }
                        if ui.add(egui::Button::new("□").min_size(Vec2::splat(26.0))).on_hover_text("Maximize").clicked() {
                            let max = ctx.input(|i| i.viewport().maximized.unwrap_or(false));
                            ctx.send_viewport_cmd(egui::ViewportCommand::Maximized(!max));
                        }
                        if ui.add(egui::Button::new("–").min_size(Vec2::splat(26.0))).on_hover_text("Minimize").clicked() {
                            ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(true));
                        }
                    });
                });
                ui.label(RichText::new("Fast, clean screen recording").font(FontId::new(15.0, regular())).color(muted));

                ui.label(RichText::new("CAPTURE").font(FontId::new(15.0, heavy())).color(muted));
                ui.horizontal(|ui| {
                    for (label, value) in [("Selected area", Capture::Area), ("Window", Capture::Window), ("Full screen", Capture::Screen)] {
                        if capture_tile(ui, label, self.capture == value, self.accent, glass, edge) {
                            self.capture = value;
                        }
                    }
                });

                ui.label(RichText::new("AUDIO").font(FontId::new(15.0, heavy())).color(muted));
                if let Some(a) = audio_segment(ui, self.audio, self.accent, glass, edge, t, self.audio_picked_at) {
                    self.audio = a;
                    self.audio_picked_at = t;
                }

                ui.label(RichText::new("OPTIONS").font(FontId::new(15.0, heavy())).color(muted));
                ui.checkbox(&mut self.smaller, "Smaller files (about 60% less size, slightly softer)");
                ui.checkbox(&mut self.compat, "Compatibility mode (use if the video comes out empty)");
                ui.checkbox(&mut self.crash_safe, "Crash-safe file (survives a crash or power cut)");

                ui.add_space(14.0);
                ui.vertical_centered(|ui| {
                    if record_button(ui, self.recording, self.accent) {
                        if self.recording {
                            self.stop_recording();
                        } else {
                            self.start_recording();
                        }
                    }
                    let elapsed = self.started.map(|s| s.elapsed().as_secs()).unwrap_or(0);
                    ui.label(RichText::new(format!("{:02}:{:02}", elapsed / 60, elapsed % 60)).font(FontId::new(40.0, heavy())));
                    ui.label(RichText::new(&self.status).font(FontId::new(15.0, regular())).color(muted));
                });

                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    if ui.button("Folder").clicked() {
                        let _ = std::process::Command::new("explorer").arg(&self.folder).spawn();
                    }
                    if ui.button("Settings").clicked() {
                        self.settings_open = true;
                    }
                    if ui.button("About").clicked() {
                        self.about_open = true;
                    }
                });
            });
        });

        // ----- settings -----
        let mut open = self.settings_open;
        egui::Window::new("Settings").open(&mut open).collapsible(false).show(ctx, |ui| {
            ui.label(RichText::new("Accent color").font(FontId::new(15.0, heavy())));
            ui.horizontal(|ui| {
                for (name, c) in ACCENTS {
                    let (rect, resp) = ui.allocate_exact_size(Vec2::splat(30.0), Sense::click());
                    ui.painter().circle_filled(rect.center(), 13.0, c);
                    if self.accent == c {
                        ui.painter().circle_stroke(rect.center(), 16.0, Stroke::new(2.0_f32, ink));
                    }
                    if resp.on_hover_text(name).clicked() {
                        self.accent = c;
                    }
                }
            });
            ui.separator();
            ui.label(RichText::new("Mode").font(FontId::new(15.0, heavy())));
            ui.horizontal(|ui| {
                ui.radio_value(&mut self.mode, Mode::Dark, "Dark");
                ui.radio_value(&mut self.mode, Mode::Light, "Light");
            });
            ui.separator();
            ui.label(RichText::new("Frame rate").font(FontId::new(15.0, heavy())));
            ui.add(egui::Slider::new(&mut self.max_fps, 30..=144).text("max fps"));
            ui.label(RichText::new("Maximum resolution").font(FontId::new(15.0, heavy())));
            egui::ComboBox::from_id_salt("res")
                .selected_text(if self.max_height == 0 { "Native".to_string() } else { format!("{}p", self.max_height) })
                .show_ui(ui, |ui| {
                    ui.selectable_value(&mut self.max_height, 0, "Native");
                    ui.selectable_value(&mut self.max_height, 720, "720p");
                    ui.selectable_value(&mut self.max_height, 1080, "1080p");
                    ui.selectable_value(&mut self.max_height, 1440, "1440p");
                });
            ui.separator();
            ui.label(RichText::new("Save recordings to").font(FontId::new(15.0, heavy())));
            ui.text_edit_singleline(&mut self.folder);
            if ui.button("Save settings").clicked() {
                self.save_settings();
                self.status = "Settings saved".into();
            }
        });
        self.settings_open = open;

        // ----- about -----
        let mut about = self.about_open;
        egui::Window::new("About").open(&mut about).collapsible(false).resizable(false).show(ctx, |ui| {
            ui.vertical_centered(|ui| {
                ui.label(RichText::new("LightRec").font(FontId::new(26.0, heavy())));
                ui.label("Made with pure fustration and love, by claude and me");
            });
        });
        self.about_open = about;
    }
}

fn capture_tile(ui: &mut egui::Ui, label: &str, selected: bool, accent: Color32, glass: Color32, edge: Color32) -> bool {
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(116.0, 52.0), Sense::click());
    let fill = if selected { accent } else { glass };
    ui.painter().rect_filled(rect, 18.0, fill);
    ui.painter().rect_stroke(rect, 18.0, Stroke::new(1.0_f32, edge));
    let text_col = if selected { Color32::WHITE } else { ui.visuals().text_color() };
    ui.painter().text(rect.center(), Align2::CENTER_CENTER, label, FontId::new(16.0, regular()), text_col);
    resp.clicked()
}

fn audio_segment(
    ui: &mut egui::Ui,
    current: Audio,
    accent: Color32,
    glass: Color32,
    edge: Color32,
    t: f64,
    picked_at: f64,
) -> Option<Audio> {
    let options = [("Computer", Audio::Computer), ("Comp + Mic", Audio::Mic), ("No sound", Audio::Off)];
    let width = 312.0;
    let (bar, _) = ui.allocate_exact_size(Vec2::new(width, 40.0), Sense::hover());
    let p = ui.painter().clone();
    p.rect_filled(bar, 20.0, glass);
    p.rect_stroke(bar, 20.0, Stroke::new(1.0_f32, edge));
    let slot = width / 3.0;
    let pop = (1.0 - ((t - picked_at) / 0.6).clamp(0.0, 1.0)) as f32;
    let mut clicked = None;
    for (i, (label, value)) in options.into_iter().enumerate() {
        let r = Rect::from_min_size(bar.min + Vec2::new(slot * i as f32, 0.0), Vec2::new(slot, 40.0));
        let resp = ui.interact(r, ui.id().with(("audio", i)), Sense::click());
        if resp.clicked() {
            clicked = Some(value);
        }
        if value == current {
            p.rect_filled(r.shrink2(Vec2::new(4.0, 4.0)), 16.0, Color32::from_rgba_unmultiplied(255, 255, 255, 180));
            glow_text(&p, r.center(), label, 16.0, accent, pop);
        } else {
            p.text(r.center(), Align2::CENTER_CENTER, label, FontId::new(16.0, regular()), ui.visuals().text_color());
        }
    }
    clicked
}

fn record_button(ui: &mut egui::Ui, recording: bool, accent: Color32) -> bool {
    let (rect, resp) = ui.allocate_exact_size(Vec2::splat(84.0), Sense::click());
    let p = ui.painter();
    p.circle_filled(rect.center(), 42.0, Color32::from_rgba_unmultiplied(255, 255, 255, 40));
    p.circle_stroke(rect.center(), 42.0, Stroke::new(1.0_f32, accent.gamma_multiply(0.8)));
    let red = Color32::from_rgb(255, 77, 94);
    if recording {
        p.rect_filled(Rect::from_center_size(rect.center(), Vec2::splat(30.0)), 10.0, red);
    } else {
        p.circle_filled(rect.center(), 25.0, red);
    }
    resp.clicked()
}

fn main() -> eframe::Result<()> {
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([420.0, 760.0])
            .with_decorations(false)
            .with_transparent(true)
            .with_title("LightRec"),
        ..Default::default()
    };
    log::init();
    sys::init_process();
    eframe::run_native("LightRec", options, Box::new(|cc| Ok(Box::new(LightRec::new(cc)))))
}
