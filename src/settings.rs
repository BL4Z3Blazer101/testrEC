//! Simple `key=value` settings in %APPDATA%\LightRec\settings.ini.
//! Keys: hotkey, folder, max_fps, max_height. Missing or bad values fall back to defaults.
use std::path::PathBuf;

pub fn path() -> Option<PathBuf> {
    std::env::var_os("APPDATA").map(|d| PathBuf::from(d).join("LightRec").join("settings.ini"))
}

pub fn value(key: &str) -> Option<String> {
    let text = std::fs::read_to_string(path()?).ok()?;
    text.lines().find_map(|l| {
        let (k, v) = l.split_once('=')?;
        k.trim().eq_ignore_ascii_case(key).then(|| v.trim().to_string())
    })
    .filter(|v| !v.is_empty())
}

pub fn number(key: &str, default: u32) -> u32 {
    value(key).and_then(|v| v.parse().ok()).unwrap_or(default)
}
