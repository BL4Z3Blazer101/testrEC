//! Tiny append-only log in %LOCALAPPDATA%\LightRec\lightrec.log (the app has no console).
use std::io::Write;
use std::path::PathBuf;
use std::sync::OnceLock;

use windows::Win32::System::SystemInformation::GetLocalTime;

static PATH: OnceLock<PathBuf> = OnceLock::new();

#[macro_export]
macro_rules! log {
    ($($arg:tt)*) => { $crate::log::write(&format!($($arg)*)) };
}

pub fn init() {
    let base = std::env::var_os("LOCALAPPDATA").map(PathBuf::from).unwrap_or_else(std::env::temp_dir);
    let dir = base.join("LightRec");
    let _ = std::fs::create_dir_all(&dir);
    let p = dir.join("lightrec.log");
    if std::fs::metadata(&p).map(|m| m.len() > 512 * 1024).unwrap_or(false) {
        let _ = std::fs::remove_file(&p);
    }
    let _ = PATH.set(p);
    write(&format!("---- LightRec {} started ----", env!("CARGO_PKG_VERSION")));
    std::panic::set_hook(Box::new(|info| {
        write(&format!("PANIC: {info}"));
    }));
}

pub fn path() -> Option<PathBuf> {
    PATH.get().cloned()
}

pub fn write(msg: &str) {
    let Some(p) = PATH.get() else { return };
    let t = unsafe { GetLocalTime() };
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(p) {
        let _ = writeln!(
            f,
            "[{:02}:{:02}:{:02}.{:03}] {}",
            t.wHour, t.wMinute, t.wSecond, t.wMilliseconds, msg
        );
    }
}

/// Logs the name of the setup step that failed, then passes the result through.
pub fn step<T>(r: windows::core::Result<T>, what: &str) -> windows::core::Result<T> {
    if let Err(e) = &r {
        write(&format!("step failed: {what}: {e}"));
    }
    r
}
