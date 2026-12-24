use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::Media::timeBeginPeriod;
use windows::Win32::System::Threading::{
    CreateEventW, CreateWaitableTimerExW, SetEvent, SetWaitableTimer, WaitForSingleObject, INFINITE,
};

const CREATE_WAITABLE_TIMER_HIGH_RESOLUTION: u32 = 0x2;
const TIMER_ALL_ACCESS: u32 = 0x1F0003;

/// Sub-millisecond waitable timer (high-resolution timer on Windows 10 1803+, otherwise a
/// normal timer with the system tick raised to 1 ms).
pub struct Timer(HANDLE);
unsafe impl Send for Timer {}
unsafe impl Sync for Timer {}

impl Timer {
    pub fn new() -> Option<Self> {
        unsafe {
            if let Ok(h) = CreateWaitableTimerExW(None, None, CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, TIMER_ALL_ACCESS) {
                return Some(Timer(h));
            }
            let _ = timeBeginPeriod(1);
            CreateWaitableTimerExW(None, None, 0, TIMER_ALL_ACCESS).ok().map(Timer)
        }
    }

    pub fn handle(&self) -> HANDLE {
        self.0
    }

    /// Arms the timer to fire once in `t` x 100 ns.
    pub fn arm(&self, t: i64) {
        let due = -(t.max(1));
        unsafe {
            let _ = SetWaitableTimer(self.0, &due, 0, None, None, false);
        }
    }

    pub fn sleep_100ns(&self, t: i64) {
        if t <= 0 {
            return;
        }
        self.arm(t);
        unsafe {
            WaitForSingleObject(self.0, INFINITE);
        }
    }
}

impl Drop for Timer {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

/// Auto-reset event.
pub struct Event(HANDLE);
unsafe impl Send for Event {}
unsafe impl Sync for Event {}

impl Event {
    pub fn new() -> windows::core::Result<Self> {
        unsafe { CreateEventW(None, false, false, None).map(Event) }
    }
    pub fn handle(&self) -> HANDLE {
        self.0
    }
    pub fn set(&self) {
        unsafe {
            let _ = SetEvent(self.0);
        }
    }
}

impl Drop for Event {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

pub fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}
