use std::os::windows::ffi::OsStrExt;
use std::path::Path;
use windows::core::{w, Result};
use windows::Win32::Foundation::{HANDLE, HGLOBAL};
use windows::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, OpenClipboard, RegisterClipboardFormatW, SetClipboardData,
};
use windows::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE, GMEM_ZEROINIT};
use windows::Win32::UI::Shell::DROPFILES;

const CF_HDROP: u32 = 15;

unsafe fn alloc(bytes: usize) -> Result<(HGLOBAL, *mut u8)> {
    let h = GlobalAlloc(GMEM_MOVEABLE | GMEM_ZEROINIT, bytes)?;
    let p = GlobalLock(h) as *mut u8;
    Ok((h, p))
}

/// Puts the file on the clipboard exactly like Explorer's "Copy" does, so it can be
/// pasted into Explorer, Discord, WhatsApp Web, Telegram, e-mail, etc.
pub fn copy_file(path: &Path) -> Result<()> {
    let wide: Vec<u16> = path.as_os_str().encode_wide().chain([0u16, 0u16]).collect();
    let header = std::mem::size_of::<DROPFILES>();
    unsafe {
        let (h_files, p) = alloc(header + wide.len() * 2)?;
        let df = p as *mut DROPFILES;
        (*df).pFiles = header as u32;
        (*df).fWide = true.into();
        std::ptr::copy_nonoverlapping(wide.as_ptr() as *const u8, p.add(header), wide.len() * 2);
        let _ = GlobalUnlock(h_files);

        let (h_effect, pe) = alloc(4)?;
        *(pe as *mut u32) = 1; // DROPEFFECT_COPY
        let _ = GlobalUnlock(h_effect);

        // The clipboard can be briefly locked by another app; retry a few times.
        let mut opened = false;
        for _ in 0..20 {
            if OpenClipboard(None).is_ok() {
                opened = true;
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(25));
        }
        if !opened {
            return Err(windows::core::Error::from_win32());
        }
        let _ = EmptyClipboard();
        let r1 = SetClipboardData(CF_HDROP, HANDLE(h_files.0));
        let fmt = RegisterClipboardFormatW(w!("Preferred DropEffect"));
        let _ = SetClipboardData(fmt, HANDLE(h_effect.0));
        let _ = CloseClipboard();
        r1.map(|_| ())
    }
}
