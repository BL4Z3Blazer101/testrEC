//! OS-level tuning so the recorder is never starved by the app being recorded, and never
//! throttled by Windows power management.
use std::ffi::c_void;

use windows::core::{s, w, PCWSTR};
use windows::Win32::Foundation::HANDLE;
use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
use windows::Win32::System::Power::{
    SetThreadExecutionState, ES_CONTINUOUS, ES_DISPLAY_REQUIRED, ES_SYSTEM_REQUIRED,
};
use windows::Win32::System::Threading::*;

/// Call once at start-up.
pub fn init_process() {
    unsafe {
        let p = GetCurrentProcess();

        // Slightly above normal so the capture/encode threads win against busy games, but
        // never "high"/"realtime" (that can starve the very app we record).
        let _ = SetPriorityClass(p, ABOVE_NORMAL_PRIORITY_CLASS);

        // Opt out of EcoQoS ("efficiency mode") and of Windows 11 ignoring our timer
        // resolution when the window is minimised/occluded - both would hurt a recorder
        // that lives in the background.
        let st = PROCESS_POWER_THROTTLING_STATE {
            Version: PROCESS_POWER_THROTTLING_CURRENT_VERSION,
            ControlMask: PROCESS_POWER_THROTTLING_EXECUTION_SPEED | PROCESS_POWER_THROTTLING_IGNORE_TIMER_RESOLUTION,
            StateMask: 0,
        };
        let r = SetProcessInformation(
            p,
            ProcessPowerThrottling,
            &st as *const _ as *const c_void,
            std::mem::size_of::<PROCESS_POWER_THROTTLING_STATE>() as u32,
        );
        crate::log!("power throttling opt-out: {:?}", r.is_ok());

        // GPU scheduling class "HIGH" (what OBS does) so our tiny copy/convert jobs are not
        // starved when a game uses 100% of the GPU. Needs no admin on most systems; if it is
        // refused we simply continue. We deliberately do NOT use REALTIME: it needs admin and
        // has known NVIDIA driver freezes.
        set_gpu_priority_high();
    }
}

unsafe fn set_gpu_priority_high() {
    type Fn = unsafe extern "system" fn(HANDLE, i32) -> i32;
    if let Ok(lib) = LoadLibraryW(w!("gdi32.dll")) {
        if let Some(f) = GetProcAddress(lib, s!("D3DKMTSetProcessSchedulingPriorityClass")) {
            let f: Fn = std::mem::transmute(f);
            const HIGH: i32 = 4; // D3DKMT_SCHEDULINGPRIORITYCLASS_HIGH
            let status = f(GetCurrentProcess(), HIGH);
            crate::log!("gpu scheduling class HIGH: NTSTATUS {status:#x}");
        }
    }
}

/// MMCSS registration for the calling thread ("Capture", "Audio", ...). Reverts on drop.
pub struct Mmcss(HANDLE);

pub fn mmcss(task: PCWSTR) -> Option<Mmcss> {
    unsafe {
        let mut idx = 0u32;
        AvSetMmThreadCharacteristicsW(task, &mut idx).ok().map(Mmcss)
    }
}

impl Drop for Mmcss {
    fn drop(&mut self) {
        unsafe {
            let _ = AvRevertMmThreadCharacteristics(self.0);
        }
    }
}

/// Keep the PC (and screen) awake while recording. Applies to the calling thread.
pub fn keep_awake(on: bool) {
    unsafe {
        if on {
            SetThreadExecutionState(ES_CONTINUOUS | ES_SYSTEM_REQUIRED | ES_DISPLAY_REQUIRED);
        } else {
            SetThreadExecutionState(ES_CONTINUOUS);
        }
    }
}
