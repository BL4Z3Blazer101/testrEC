//! Artwork: characters, expressions, doodles and icons, all drawn from SVG.
//! Each SVG is rasterised once into a texture and cached.

use eframe::egui::{self, ColorImage, TextureHandle, TextureOptions};
use std::collections::HashMap;

#[derive(Clone, Copy, PartialEq)]
pub enum Ex { Open, Happy, Wink, Surp, Blink }

impl Ex {
    pub fn name(self) -> &'static str {
        match self {
            Ex::Open => "open", Ex::Happy => "happy", Ex::Wink => "wink", Ex::Surp => "surp", Ex::Blink => "blink",
        }
    }
}

pub struct Ch {
    pub name: &'static str,
    pub sp: f32,
    pub eyes: [(f32, f32); 2],
    pub mouth: (f32, f32),
    pub blush: [(f32, f32); 2],
    pub body: &'static str,
    pub say: &'static str,
}

/// Indices 0..6: the top row. 6..9: the three big ones (left, right, middle).
pub static CHARS: [Ch; 9] = [
    Ch { name: "bunny", sp: 2.2, eyes: [(24.0, 38.0), (40.0, 38.0)], mouth: (32.0, 46.0), blush: [(18.0, 46.0), (46.0, 46.0)], say: "kyaa~",
         body: r##"<ellipse cx="22" cy="12" rx="5" ry="13" fill="#ffd1e6" stroke="#f08ab8" stroke-width="2"/><ellipse cx="42" cy="12" rx="5" ry="13" fill="#ffd1e6" stroke="#f08ab8" stroke-width="2"/><ellipse cx="32" cy="40" rx="22" ry="19" fill="#fff" stroke="#f08ab8" stroke-width="2"/><path d="M46 6 l4 4 l4 -4 l-1 5 l-3 1 z" fill="#ff6fa8"/>"## },
    Ch { name: "cloud", sp: 3.2, eyes: [(24.0, 36.0), (40.0, 36.0)], mouth: (32.0, 42.0), blush: [(18.0, 42.0), (46.0, 42.0)], say: "♡ hi!",
         body: r##"<path d="M16 46 Q4 46 6 36 Q8 28 18 30 Q20 18 32 18 Q42 16 46 26 Q58 26 58 38 Q58 46 46 46 Z" fill="#fff" stroke="#c9b3ff" stroke-width="2"/>"## },
    Ch { name: "tea", sp: 2.6, eyes: [(27.0, 38.0), (37.0, 38.0)], mouth: (32.0, 45.0), blush: [(24.0, 46.0), (40.0, 46.0)], say: "nya~",
         body: r##"<path d="M38 18 L46 4" stroke="#ff6fa8" stroke-width="4" stroke-linecap="round"/><rect x="14" y="18" width="36" height="6" rx="3" fill="#f08ab8"/><path d="M16 24 L48 24 L44 58 Q44 60 42 60 L22 60 Q20 60 20 58 Z" fill="#ffd1e6" stroke="#f08ab8" stroke-width="2"/><circle cx="26" cy="54" r="2.6" fill="#6b3f5a"/><circle cx="36" cy="54" r="2.6" fill="#6b3f5a"/><circle cx="31" cy="52" r="2.2" fill="#6b3f5a"/>"## },
    Ch { name: "mochi", sp: 1.8, eyes: [(24.0, 36.0), (40.0, 36.0)], mouth: (32.0, 44.0), blush: [(16.0, 44.0), (48.0, 44.0)], say: "yay!!",
         body: r##"<path d="M24 14 L32 20 L40 14 L36 8 L28 8Z" fill="#ff7eb6"/><circle cx="32" cy="36" r="22" fill="#e8d9ff" stroke="#b8a0e8" stroke-width="2"/><ellipse cx="22" cy="24" rx="5" ry="3" fill="#fff" opacity=".7" transform="rotate(-25 22 24)"/>"## },
    Ch { name: "heart", sp: 1.4, eyes: [(24.0, 34.0), (40.0, 34.0)], mouth: (32.0, 41.0), blush: [(18.0, 40.0), (46.0, 40.0)], say: "hehe",
         body: r##"<path d="M32 56 C10 42 4 30 10 20 C16 10 28 12 32 22 C36 12 48 10 54 20 C60 30 54 42 32 56Z" fill="#ff8fbf" stroke="#e0588f" stroke-width="2"/><ellipse cx="20" cy="24" rx="4" ry="2.5" fill="#fff" opacity=".8" transform="rotate(-25 20 24)"/>"## },
    Ch { name: "star", sp: 2.0, eyes: [(27.0, 34.0), (37.0, 34.0)], mouth: (32.0, 41.0), blush: [(21.0, 38.0), (43.0, 38.0)], say: "sparkle!",
         body: r##"<path d="M32 6 L38.8 24.7 L58.6 25.4 L42.9 37.6 L48.5 56.7 L32 45.5 L15.5 56.7 L21.1 37.6 L5.4 25.4 L25.2 24.7 Z" fill="#ffe3a3" stroke="#ffb347" stroke-width="2" stroke-linejoin="round"/>"## },
    Ch { name: "cupcake", sp: 2.4, eyes: [(25.0, 40.0), (39.0, 40.0)], mouth: (32.0, 46.0), blush: [(19.0, 46.0), (45.0, 46.0)], say: "yum~",
         body: r##"<path d="M14 34 L50 34 L46 58 Q46 60 44 60 L20 60 Q18 60 18 58 Z" fill="#c9f0ff" stroke="#7fc8e8" stroke-width="2"/><path d="M10 36 Q8 20 20 18 Q22 6 32 8 Q42 6 44 18 Q56 20 54 36 Z" fill="#fff" stroke="#ff9fc8" stroke-width="2"/><path d="M14 34 Q32 42 50 34" fill="none" stroke="#ff9fc8" stroke-width="2"/><circle cx="32" cy="7" r="4.5" fill="#ff4d7a"/><path d="M32 3 Q34 0 37 1" fill="none" stroke="#4fae62" stroke-width="1.5"/>"## },
    Ch { name: "jelly", sp: 2.8, eyes: [(25.0, 27.0), (39.0, 27.0)], mouth: (32.0, 33.0), blush: [(19.0, 31.0), (45.0, 31.0)], say: "wheee",
         body: r##"<path d="M10 34 Q10 6 32 6 Q54 6 54 34 Z" fill="#d9c4ff" stroke="#a983f0" stroke-width="2"/><path d="M16 34 q-3 8 0 14 q3 6 0 12 M26 34 q-3 8 0 14 q3 6 0 12 M38 34 q3 8 0 14 q-3 6 0 12 M48 34 q3 8 0 14 q-3 6 0 12" fill="none" stroke="#a983f0" stroke-width="2.5" stroke-linecap="round"/>"## },
    Ch { name: "berry", sp: 1.9, eyes: [(25.0, 34.0), (39.0, 34.0)], mouth: (32.0, 42.0), blush: [(18.0, 42.0), (46.0, 42.0)], say: "ooh!",
         body: r##"<path d="M32 58 C16 56 8 40 10 28 C12 18 22 14 32 16 C42 14 52 18 54 28 C56 40 48 56 32 58Z" fill="#ff6f8f" stroke="#d94a6e" stroke-width="2"/><path d="M22 15 L26 8 L32 15 L38 8 L42 15 Z" fill="#7fd68f" stroke="#4fae62" stroke-width="1.5"/><circle cx="18" cy="32" r="1.2" fill="#ffe4ea"/><circle cx="46" cy="32" r="1.2" fill="#ffe4ea"/><circle cx="24" cy="50" r="1.2" fill="#ffe4ea"/><circle cx="40" cy="50" r="1.2" fill="#ffe4ea"/>"## },
];

fn svg_open(vb: &str, size: u32) -> String {
    format!(r#"<svg xmlns="http://www.w3.org/2000/svg" width="{size}" height="{size}" viewBox="{vb}">"#)
}

/// One character with one expression: body plus face, as a complete SVG.
pub fn char_svg(c: &Ch, ex: Ex) -> String {
    let (e1, e2) = (c.eyes[0], c.eyes[1]);
    let (mx, my) = c.mouth;
    let eye = |(x, y): (f32, f32)| format!(r##"<ellipse cx="{x}" cy="{y}" rx="2.8" ry="3.8" fill="#4a2c40"/><circle cx="{}" cy="{}" r="1" fill="#fff"/>"##, x + 1.0, y - 1.5);
    let big = |(x, y): (f32, f32)| format!(r##"<circle cx="{x}" cy="{y}" r="3.4" fill="#4a2c40"/><circle cx="{}" cy="{}" r="1.2" fill="#fff"/>"##, x + 1.2, y - 1.4);
    let arc = |(x, y): (f32, f32)| format!(r##"<path d="M{} {} Q{x} {} {} {}" fill="none" stroke="#4a2c40" stroke-width="1.8" stroke-linecap="round"/>"##, x - 3.2, y + 1.0, y - 3.6, x + 3.2, y + 1.0);
    let flat = |(x, y): (f32, f32)| format!(r##"<path d="M{} {} H{}" stroke="#4a2c40" stroke-width="1.8" stroke-linecap="round"/>"##, x - 3.0, y, x + 3.0);
    let wink = |(x, y): (f32, f32)| format!(r##"<path d="M{} {} Q{x} {} {} {}" fill="none" stroke="#4a2c40" stroke-width="1.8" stroke-linecap="round"/>"##, x - 3.0, y, y - 3.0, x + 3.0, y);
    let smile = format!(r##"<path d="M{} {} Q{mx} {} {} {}" fill="none" stroke="#4a2c40" stroke-width="1.8" stroke-linecap="round"/>"##, mx - 3.0, my, my + 3.2, mx + 3.0, my);
    let dmouth = format!(r##"<ellipse cx="{mx}" cy="{}" rx="3" ry="2.6" fill="#7a2e4f"/><ellipse cx="{mx}" cy="{}" rx="1.8" ry="1.2" fill="#ff6f9c"/>"##, my + 1.0, my + 2.4);
    let omouth = format!(r##"<ellipse cx="{mx}" cy="{}" rx="2" ry="2.4" fill="#7a2e4f"/>"##, my + 1.0);
    let tongue = format!(r##"<path d="M{} {} Q{mx} {} {} {}" fill="none" stroke="#4a2c40" stroke-width="1.6"/><ellipse cx="{mx}" cy="{}" rx="1.6" ry="1.6" fill="#ff6f9c"/>"##, mx - 2.5, my, my + 3.4, mx + 2.5, my, my + 2.8);
    let blush = c.blush.iter().map(|(x, y)| format!(r##"<ellipse cx="{x}" cy="{y}" rx="3.6" ry="2.2" fill="#ff9fc8" opacity=".7"/>"##)).collect::<String>();
    let face = match ex {
        Ex::Open => format!("{}{}{}", eye(e1), eye(e2), smile),
        Ex::Happy => format!("{}{}{}", arc(e1), arc(e2), dmouth),
        Ex::Wink => format!("{}{}{}", wink(e1), eye(e2), tongue),
        Ex::Surp => format!("{}{}{}", big(e1), big(e2), omouth),
        Ex::Blink => format!("{}{}{}", flat(e1), flat(e2), smile),
    };
    format!("{}<g>{}{}{}</g></svg>", svg_open("0 0 64 64", 128), c.body, face, blush)
}

/// Doodle motifs used in the window corners, tinted per accent.
fn motif(name: &str, col: &str) -> String {
    let inner = match name {
        "bubble" => format!(r##"<circle cx="32" cy="32" r="28" fill="{col}" fill-opacity=".16" stroke="{col}" stroke-width="2.5"/><ellipse cx="21" cy="19" rx="8" ry="4.5" fill="#fff" opacity=".85" transform="rotate(-30 21 19)"/><circle cx="46" cy="45" r="3" fill="#fff" opacity=".6"/>"##),
        "duck" => format!(r##"<path d="M6 38 Q6 56 32 56 Q58 56 58 38 Q58 31 46 31 L16 31 Q6 31 6 38Z" fill="{col}"/><circle cx="42" cy="20" r="14" fill="{col}"/><path d="M53 19 L63 23 L53 27Z" fill="#fff" opacity=".9"/><circle cx="44" cy="16" r="3" fill="#fff"/><circle cx="45" cy="16" r="1.4" fill="#1a1a2e"/><ellipse cx="22" cy="44" rx="9" ry="3" fill="#fff" opacity=".45"/>"##),
        "heart" => format!(r##"<path d="M32 54 C10 40 4 28 10 18 C16 8 28 10 32 20 C36 10 48 8 54 18 C60 28 54 40 32 54Z" fill="{col}" fill-opacity=".4" stroke="{col}" stroke-width="2.5"/><ellipse cx="20" cy="22" rx="5" ry="3" fill="#fff" opacity=".85" transform="rotate(-25 20 22)"/>"##),
        "sparkle" => format!(r##"<path d="M32 4 Q34 30 60 32 Q34 34 32 60 Q30 34 4 32 Q30 30 32 4Z" fill="{col}"/><circle cx="54" cy="10" r="3.5" fill="{col}"/><circle cx="10" cy="54" r="2.5" fill="{col}"/>"##),
        "flower" => format!(r##"<g fill="{col}" fill-opacity=".45" stroke="{col}" stroke-width="2"><circle cx="46" cy="32" r="11"/><circle cx="36.3" cy="45.3" r="11"/><circle cx="20.7" cy="40.2" r="11"/><circle cx="20.7" cy="23.8" r="11"/><circle cx="36.3" cy="18.7" r="11"/></g><circle cx="32" cy="32" r="7" fill="#fff" opacity=".85"/>"##),
        "moon" => format!(r##"<path d="M40 6 A26 26 0 1 0 58 44 A20 20 0 1 1 40 6Z" fill="{col}"/><circle cx="20" cy="22" r="3" fill="#fff" opacity=".7"/>"##),
        "sun" => {
            let mut rays = format!(r##"<circle cx="32" cy="32" r="12" fill="{col}"/>"##);
            for i in 0..8 {
                let a = i as f32 * std::f32::consts::PI / 4.0;
                rays += &format!(r##"<line x1="{:.1}" y1="{:.1}" x2="{:.1}" y2="{:.1}" stroke="{col}" stroke-width="4" stroke-linecap="round"/>"##,
                    32.0 + 18.0 * a.cos(), 32.0 + 18.0 * a.sin(), 32.0 + 28.0 * a.cos(), 32.0 + 28.0 * a.sin());
            }
            rays
        }
        "leaf" => format!(r##"<path d="M10 54 C10 20 30 8 56 8 C56 34 44 54 10 54Z" fill="{col}" fill-opacity=".5" stroke="{col}" stroke-width="2.5"/><path d="M12 52 Q32 34 52 12" fill="none" stroke="#fff" stroke-width="2" opacity=".7"/>"##),
        "star" => format!(r##"<path d="M32 6 L38.8 24.7 L58.6 25.4 L42.9 37.6 L48.5 56.7 L32 45.5 L15.5 56.7 L21.1 37.6 L5.4 25.4 L25.2 24.7 Z" fill="{col}" stroke="{col}" stroke-width="2" stroke-linejoin="round"/><circle cx="27" cy="31" r="2" fill="#fff" opacity=".7"/>"##),
        "cherry" => format!(r##"<path d="M22 33 Q26 14 38 8 M44 29 Q44 16 38 8" fill="none" stroke="{col}" stroke-width="2.5"/><circle cx="22" cy="44" r="11" fill="{col}" fill-opacity=".6" stroke="{col}" stroke-width="2"/><circle cx="44" cy="40" r="11" fill="{col}" fill-opacity=".6" stroke="{col}" stroke-width="2"/><circle cx="18" cy="40" r="2.5" fill="#fff" opacity=".8"/><circle cx="40" cy="36" r="2.5" fill="#fff" opacity=".8"/>"##),
        _ => String::new(),
    };
    format!("{}{}</svg>", svg_open("0 0 64 64", 128), inner)
}

/// The motif pair for each accent: (first, second).
pub fn doodles_for(accent: &str) -> (&'static str, &'static str) {
    match accent {
        "Teal" => ("bubble", "leaf"),
        "Purple" => ("star", "moon"),
        "Pink" => ("heart", "flower"),
        "Orange" => ("sun", "flower"),
        "Green" => ("leaf", "flower"),
        "Red" => ("cherry", "heart"),
        _ => ("bubble", "duck"),
    }
}

/// Glyph icons (stroke-based, 24-unit grid). `inner` is the path markup.
pub fn icon(inner: &str, col: &str) -> String {
    format!(r##"<svg xmlns="http://www.w3.org/2000/svg" width="96" height="96" viewBox="0 0 24 24" fill="none" stroke="{col}" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round">{inner}</svg>"##)
}

pub const ICON_FOLDER: &str = r#"<path d="M3 7a2 2 0 0 1 2-2h4l2 2h8a2 2 0 0 1 2 2v8a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2z"/>"#;
pub const ICON_GEAR: &str = r#"<circle cx="12" cy="12" r="3"/><path d="M12 2v3M12 19v3M2 12h3M19 12h3M4.9 4.9l2.1 2.1M17 17l2.1 2.1M4.9 19.1 7 17M17 7l2.1-2.1"/>"#;
pub const ICON_INFO: &str = r#"<circle cx="12" cy="12" r="9"/><path d="M12 11v5M12 8v.01"/>"#;
pub const ICON_MIN: &str = r#"<path d="M5 12h14"/>"#;
pub const ICON_MAX: &str = r#"<rect x="5" y="5" width="14" height="14" rx="2"/>"#;
pub const ICON_RESTORE: &str = r#"<path d="M9 5h10v10M5 9h10v10H5z"/>"#;
pub const ICON_CLOSE: &str = r#"<path d="M6 6l12 12M18 6L6 18"/>"#;
pub const ICON_BACK: &str = r#"<path d="M15 6l-6 6 6 6"/>"#;
pub const ICON_AREA: &str = r#"<path d="M4 8V5a1 1 0 0 1 1-1h3M16 4h3a1 1 0 0 1 1 1v3M20 16v3a1 1 0 0 1-1 1h-3M8 20H5a1 1 0 0 1-1-1v-3"/><path d="M8 9h8v6H8z" stroke-dasharray="2 2"/>"#;
pub const ICON_WINDOW: &str = r#"<rect x="3" y="4" width="18" height="16" rx="2.5"/><path d="M3 9h18"/>"#;
pub const ICON_SCREEN: &str = r#"<rect x="2.5" y="4" width="19" height="13" rx="2"/><path d="M8 21h8M12 17v4"/>"#;

pub const HEART_PATH: &str = "M12 21 C5 15 2 11 2 7.5 C2 4.5 4.5 2.5 7 2.5 C9 2.5 11 3.8 12 5.5 C13 3.8 15 2.5 17 2.5 C19.5 2.5 22 4.5 22 7.5 C22 11 19 15 12 21Z";

pub fn heart_svg(col: &str) -> String {
    format!(r##"<svg xmlns="http://www.w3.org/2000/svg" width="96" height="96" viewBox="0 0 24 24"><path d="{HEART_PATH}" fill="{col}"/></svg>"##)
}

pub fn sparkle_svg(col: &str) -> String {
    format!(r##"<svg xmlns="http://www.w3.org/2000/svg" width="64" height="64" viewBox="0 0 64 64"><path d="M32 4 Q34 30 60 32 Q34 34 32 60 Q30 34 4 32 Q30 30 32 4Z" fill="{col}"/></svg>"##)
}

/// Rasterised SVG cache. Each key is rendered once.
#[derive(Default)]
pub struct Art {
    cache: HashMap<String, TextureHandle>,
}

impl Art {
    pub fn get(&mut self, ctx: &egui::Context, key: String, svg: impl FnOnce() -> String) -> TextureHandle {
        if let Some(t) = self.cache.get(&key) {
            return t.clone();
        }
        let image = egui_extras::image::load_svg_bytes(svg().as_bytes())
            .unwrap_or_else(|_| ColorImage::new([1, 1], egui::Color32::TRANSPARENT));
        let tex = ctx.load_texture(key.clone(), image, TextureOptions::LINEAR);
        self.cache.insert(key, tex.clone());
        tex
    }
}

/// Doodle motif with a given tint colour (used for the window corners).
pub fn motif_svg(name: &str, hex: &str) -> String {
    motif(name, hex)
}
