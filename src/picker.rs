//! Full-screen dimmed overlay used to pick a region (drag) or a window (hover + click),
//! just like the Windows snipping tool.

use std::sync::Mutex;

use windows::core::w;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Dwm::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, ReleaseCapture, SetCapture, SetFocus, VK_ESCAPE, VK_LBUTTON,
};
use windows::Win32::UI::WindowsAndMessaging::*;

#[derive(Clone, Copy)]
pub enum Pick {
    /// Rectangle in virtual-screen coordinates.
    Region(RECT),
    /// Window handle (raw value).
    Window(isize),
    Cancelled,
}

struct State {
    window_mode: bool,
    dragging: bool,
    a: POINT,
    b: POINT,
    origin: POINT,
    overlay: isize,
    hover: Option<(isize, RECT)>,
    result: Pick,
    prev_down: bool,
}

static STATE: Mutex<State> = Mutex::new(State {
    window_mode: false,
    dragging: false,
    a: POINT { x: 0, y: 0 },
    b: POINT { x: 0, y: 0 },
    origin: POINT { x: 0, y: 0 },
    overlay: 0,
    hover: None,
    result: Pick::Cancelled,
    prev_down: false,
});

const KEY: u32 = 0x00FF00FF; // magenta = fully transparent hole

fn norm(a: POINT, b: POINT) -> RECT {
    RECT { left: a.x.min(b.x), top: a.y.min(b.y), right: a.x.max(b.x), bottom: a.y.max(b.y) }
}

fn lparam_pt(lp: LPARAM) -> POINT {
    POINT { x: (lp.0 & 0xFFFF) as i16 as i32, y: ((lp.0 >> 16) & 0xFFFF) as i16 as i32 }
}

pub fn pick(window_mode: bool) -> Pick {
    unsafe {
        let hinst = GetModuleHandleW(None).unwrap_or_default();
        let class = w!("LightRecOverlay");
        let wc = WNDCLASSW {
            lpfnWndProc: Some(proc),
            hInstance: hinst.into(),
            lpszClassName: class,
            hCursor: LoadCursorW(None, IDC_CROSS).unwrap_or_default(),
            ..Default::default()
        };
        RegisterClassW(&wc); // fails harmlessly if already registered

        let vx = GetSystemMetrics(SM_XVIRTUALSCREEN);
        let vy = GetSystemMetrics(SM_YVIRTUALSCREEN);
        let vw = GetSystemMetrics(SM_CXVIRTUALSCREEN);
        let vh = GetSystemMetrics(SM_CYVIRTUALSCREEN);
        {
            let mut s = STATE.lock().unwrap();
            s.window_mode = window_mode;
            s.dragging = false;
            s.hover = None;
            s.result = Pick::Cancelled;
            s.origin = POINT { x: vx, y: vy };
            s.prev_down = (GetAsyncKeyState(VK_LBUTTON.0 as i32) as u16 & 0x8000) != 0;
        }
        let hwnd = match CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_LAYERED | WS_EX_TOOLWINDOW,
            class,
            w!(""),
            WS_POPUP,
            vx,
            vy,
            vw,
            vh,
            None,
            None,
            hinst,
            None,
        ) {
            Ok(h) => h,
            Err(_) => return Pick::Cancelled,
        };
        STATE.lock().unwrap().overlay = hwnd.0 as isize;
        let _ = SetLayeredWindowAttributes(hwnd, COLORREF(KEY), 120, LWA_ALPHA | LWA_COLORKEY);
        let _ = ShowWindow(hwnd, SW_SHOW);
        // Never leave the overlay stuck on screen: it cancels itself after 30 seconds.
        SetTimer(hwnd, 2, 30_000, None);
        SetTimer(hwnd, 1, 25, None); // poll the mouse ~40 times a second
        crate::log!("picker opened (window mode: {window_mode})");
        let _ = SetForegroundWindow(hwnd);
        let _ = SetFocus(hwnd);

        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        let r = STATE.lock().unwrap().result;
        r
    }
}

unsafe fn finish(hwnd: HWND, r: Pick) {
    let _ = KillTimer(hwnd, 1);
    let _ = KillTimer(hwnd, 2);
    STATE.lock().unwrap().result = r;
    let _ = ReleaseCapture();
    let _ = DestroyWindow(hwnd);
}

/// Topmost real application window under a screen point.
unsafe fn window_at(pt: POINT, overlay: isize) -> Option<(isize, RECT)> {
    let mut h = GetWindow(GetDesktopWindow(), GW_CHILD).ok()?;
    loop {
        if h.0 as isize != overlay && IsWindowVisible(h).as_bool() && !IsIconic(h).as_bool() && GetWindowTextLengthW(h) > 0 {
            let mut cloaked = 0u32;
            let _ = DwmGetWindowAttribute(h, DWMWA_CLOAKED, &mut cloaked as *mut _ as *mut _, 4);
            if cloaked == 0 {
                let mut r = RECT::default();
                if DwmGetWindowAttribute(
                    h,
                    DWMWA_EXTENDED_FRAME_BOUNDS,
                    &mut r as *mut _ as *mut _,
                    std::mem::size_of::<RECT>() as u32,
                )
                .is_err()
                {
                    let _ = GetWindowRect(h, &mut r);
                }
                let mut cls = [0u16; 64];
                let n = GetClassNameW(h, &mut cls) as usize;
                let name = String::from_utf16_lossy(&cls[..n]);
                if name != "Progman" && name != "WorkerW" && PtInRect(&r, pt).as_bool() {
                    return Some((h.0 as isize, r));
                }
            }
        }
        h = GetWindow(h, GW_HWNDNEXT).ok()?;
    }
}

unsafe fn paint(hwnd: HWND) {
    let mut ps = PAINTSTRUCT::default();
    let hdc = BeginPaint(hwnd, &mut ps);
    let mut rc = RECT::default();
    let _ = GetClientRect(hwnd, &mut rc);
    let mem = CreateCompatibleDC(hdc);
    let bmp = CreateCompatibleBitmap(hdc, rc.right, rc.bottom);
    let old = SelectObject(mem, bmp);

    let dark = CreateSolidBrush(COLORREF(0));
    let key = CreateSolidBrush(COLORREF(KEY));
    let white = CreateSolidBrush(COLORREF(0x00FFFFFF));
    FillRect(mem, &rc, dark);

    let (sel, origin) = {
        let s = STATE.lock().unwrap();
        let sel = if s.window_mode {
            s.hover.map(|h| h.1)
        } else if s.dragging {
            Some(norm(s.a, s.b))
        } else {
            None
        };
        // Region points are already client coords; window rects are screen coords.
        (sel, if s.window_mode { s.origin } else { POINT { x: 0, y: 0 } })
    };
    if let Some(mut r) = sel {
        let _ = OffsetRect(&mut r, -origin.x, -origin.y);
        FillRect(mem, &r, key);
        FrameRect(mem, &r, white);
        let mut o = r;
        let _ = InflateRect(&mut o, 1, 1);
        FrameRect(mem, &o, white);
    }

    SetBkMode(mem, TRANSPARENT);
    SetTextColor(mem, COLORREF(0x00FFFFFF));
    let mut hint: Vec<u16> = if STATE.lock().unwrap().window_mode {
        "Click a window to record it  -  Esc to cancel"
    } else {
        "Drag to select the area to record  -  Esc to cancel"
    }
    .encode_utf16()
    .collect();
    let mut tr = RECT { left: 0, top: 24, right: rc.right, bottom: 80 };
    DrawTextW(mem, &mut hint, &mut tr, DT_CENTER | DT_SINGLELINE);

    let _ = BitBlt(hdc, 0, 0, rc.right, rc.bottom, mem, 0, 0, SRCCOPY);
    SelectObject(mem, old);
    let _ = DeleteObject(bmp);
    let _ = DeleteDC(mem);
    let _ = DeleteObject(dark);
    let _ = DeleteObject(key);
    let _ = DeleteObject(white);
    let _ = EndPaint(hwnd, &ps);
}

/// Reads the mouse button and cursor directly. Click messages aren't reliably reaching the
/// overlay, so this works from hardware state instead of window messages.
unsafe fn poll(hwnd: HWND) {
    let mut cur = POINT::default();
    let _ = GetCursorPos(&mut cur);
    let down = (GetAsyncKeyState(VK_LBUTTON.0 as i32) as u16 & 0x8000) != 0;
    let esc = (GetAsyncKeyState(VK_ESCAPE.0 as i32) as u16 & 0x8000) != 0;
    if esc {
        crate::log!("picker cancelled with Esc");
        finish(hwnd, Pick::Cancelled);
        return;
    }
    let (window_mode, origin, overlay, prev) = {
        let s = STATE.lock().unwrap();
        (s.window_mode, s.origin, s.overlay, s.prev_down)
    };
    let pressed = down && !prev;
    let released = !down && prev;
    if window_mode {
        let hover = window_at(cur, overlay);
        STATE.lock().unwrap().hover = hover;
        let _ = InvalidateRect(hwnd, None, false);
        if pressed {
            if let Some((h, _)) = hover {
                crate::log!("window click (polling): handle {h:#x}");
                finish(hwnd, Pick::Window(h));
                return;
            }
        }
    } else {
        let client = POINT { x: cur.x - origin.x, y: cur.y - origin.y };
        let mut done = None;
        {
            let mut s = STATE.lock().unwrap();
            if pressed {
                s.dragging = true;
                s.a = client;
                s.b = client;
            } else if down && s.dragging {
                s.b = client;
            } else if released && s.dragging {
                s.dragging = false;
                let mut r = norm(s.a, s.b);
                let _ = OffsetRect(&mut r, origin.x, origin.y);
                if r.right - r.left >= 16 && r.bottom - r.top >= 16 {
                    done = Some(r);
                }
            }
        }
        let _ = InvalidateRect(hwnd, None, false);
        if let Some(r) = done {
            crate::log!("region selected (polling): {}x{}", r.right - r.left, r.bottom - r.top);
            finish(hwnd, Pick::Region(r));
            return;
        }
    }
    STATE.lock().unwrap().prev_down = down;
}

unsafe extern "system" fn proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_ERASEBKGND => LRESULT(1),
        WM_PAINT => {
            paint(hwnd);
            LRESULT(0)
        }
        WM_TIMER => {
            if wp.0 == 1 {
                poll(hwnd);
            }
            if wp.0 == 2 {
                crate::log!("picker timed out after 30 s; cancelled");
                finish(hwnd, Pick::Cancelled);
            }
            LRESULT(0)
        }
        WM_LBUTTONDOWN => {
            crate::log!("mouse click received by picker");
            let p = lparam_pt(lp);
            let mut s = STATE.lock().unwrap();
            if s.window_mode {
                // Look up the window under the click itself, so a click without a prior mouse
                // move still works (the hover value is only updated on mouse movement).
                let sp = POINT { x: p.x + s.origin.x, y: p.y + s.origin.y };
                let ov = s.overlay;
                drop(s);
                let pick = match window_at(sp, ov) {
                    Some((h, _)) => {
                        crate::log!("window picked: handle {h:#x}");
                        Pick::Window(h)
                    }
                    None => {
                        crate::log!("window pick: no capturable window under the cursor");
                        Pick::Cancelled
                    }
                };
                finish(hwnd, pick);
            } else {
                s.dragging = true;
                s.a = p;
                s.b = p;
                drop(s);
                SetCapture(hwnd);
            }
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            let p = lparam_pt(lp);
            let mut s = STATE.lock().unwrap();
            if s.window_mode {
                let sp = POINT { x: p.x + s.origin.x, y: p.y + s.origin.y };
                let ov = s.overlay;
                s.hover = window_at(sp, ov);
            } else if s.dragging {
                s.b = p;
            }
            drop(s);
            let _ = InvalidateRect(hwnd, None, false);
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            let mut s = STATE.lock().unwrap();
            if !s.window_mode && s.dragging {
                s.dragging = false;
                let mut r = norm(s.a, s.b);
                let _ = OffsetRect(&mut r, s.origin.x, s.origin.y);
                drop(s);
                if r.right - r.left >= 16 && r.bottom - r.top >= 16 {
                    finish(hwnd, Pick::Region(r));
                } else {
                    let _ = ReleaseCapture();
                    let _ = InvalidateRect(hwnd, None, false);
                }
            }
            LRESULT(0)
        }
        WM_RBUTTONDOWN => {
            finish(hwnd, Pick::Cancelled);
            LRESULT(0)
        }
        WM_KEYDOWN => {
            if wp.0 as u16 == VK_ESCAPE.0 {
                finish(hwnd, Pick::Cancelled);
            }
            LRESULT(0)
        }
        WM_DESTROY => {
            PostQuitMessage(0);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}
