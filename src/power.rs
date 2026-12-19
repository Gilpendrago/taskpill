use core::ffi::c_void;
use core::mem::transmute;
use core::ptr::null_mut;
use std::os::windows::process::CommandExt;
use std::process::Command;
use std::sync::OnceLock;

use windows_sys::Win32::Foundation::LocalFree;
use windows_sys::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
use windows_sys::Win32::System::Power::SetSuspendState;
use windows_sys::Win32::System::Shutdown::LockWorkStation;

const CREATE_NO_WINDOW: u32 = 0x0800_0000;

#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Guid {
    pub data1: u32,
    pub data2: u16,
    pub data3: u16,
    pub data4: [u8; 8],
}

// Official Windows 11 Power Mode Overlay GUIDs:
// Best Power Efficiency: {961CC777-2547-4F9D-8174-7D86181B8A7A}
const GUID_OVERLAY_EFFICIENCY: Guid = Guid {
    data1: 0x961CC777,
    data2: 0x2547,
    data3: 0x4F9D,
    data4: [0x81, 0x74, 0x7D, 0x86, 0x18, 0x1B, 0x8A, 0x7A],
};

// Balanced overlay (primary): {381B4222-F694-41F0-9685-FF5BB260DF2E}
const GUID_OVERLAY_BALANCED_PRIMARY: Guid = Guid {
    data1: 0x381B4222,
    data2: 0xF694,
    data3: 0x41F0,
    data4: [0x96, 0x85, 0xFF, 0x5B, 0xB2, 0x60, 0xDF, 0x2E],
};

// Balanced overlay (secondary fallback): {00000000-0000-0000-0000-000000000000}
const GUID_OVERLAY_BALANCED_ZERO: Guid = Guid {
    data1: 0x00000000,
    data2: 0x0000,
    data3: 0x0000,
    data4: [0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00],
};

// Best Performance: {DED574B5-45A0-4F42-8737-46345C09C238}
const GUID_OVERLAY_PERFORMANCE: Guid = Guid {
    data1: 0xDED574B5,
    data2: 0x45A0,
    data3: 0x4F42,
    data4: [0x87, 0x37, 0x46, 0x34, 0x5C, 0x09, 0xC2, 0x38],
};

// Classic Windows Base Power Scheme GUIDs (fallback for OEM / non-overlay machines):
// Power Saver: {A1841308-3541-4FAB-BC81-F71556F20B4A}
const GUID_SCHEME_POWER_SAVER: Guid = Guid {
    data1: 0xA1841308,
    data2: 0x3541,
    data3: 0x4FAB,
    data4: [0xBC, 0x81, 0xF7, 0x15, 0x56, 0xF2, 0x0B, 0x4A],
};

// Balanced: {381B4222-F694-41F0-9685-FF5BB260DF2E}
const GUID_SCHEME_BALANCED: Guid = GUID_OVERLAY_BALANCED_PRIMARY;

// High Performance: {8C5E7FDA-E8BF-4A96-9A85-A6E23A8C635C}
const GUID_SCHEME_HIGH_PERFORMANCE: Guid = Guid {
    data1: 0x8C5E7FDA,
    data2: 0xE8BF,
    data3: 0x4A96,
    data4: [0x9A, 0x85, 0xA6, 0xE2, 0x3A, 0x8C, 0x63, 0x5C],
};

type PowerGetEffectiveOverlaySchemeFn = unsafe extern "system" fn(*mut Guid) -> u32;
type PowerSetActiveOverlaySchemeFn = unsafe extern "system" fn(*const Guid) -> u32;
type PowerGetActiveSchemeFn = unsafe extern "system" fn(*mut c_void, *mut *mut Guid) -> u32;
type PowerSetActiveSchemeFn = unsafe extern "system" fn(*mut c_void, *const Guid) -> u32;

struct PowerApiFns {
    get_overlay: Option<PowerGetEffectiveOverlaySchemeFn>,
    set_overlay: Option<PowerSetActiveOverlaySchemeFn>,
    get_scheme: Option<PowerGetActiveSchemeFn>,
    set_scheme: Option<PowerSetActiveSchemeFn>,
}

unsafe fn load_power_api_fns() -> PowerApiFns {
    const POWRPROF: [u16; 13] = [
        b'p' as u16, b'o' as u16, b'w' as u16, b'r' as u16, b'p' as u16, b'r' as u16, b'o' as u16,
        b'f' as u16, b'.' as u16, b'd' as u16, b'l' as u16, b'l' as u16, 0,
    ];
    let module = unsafe { LoadLibraryW(POWRPROF.as_ptr()) };
    if module.is_null() {
        return PowerApiFns {
            get_overlay: None,
            set_overlay: None,
            get_scheme: None,
            set_scheme: None,
        };
    }

    let get_overlay = unsafe {
        GetProcAddress(module, c"PowerGetEffectiveOverlayScheme".as_ptr().cast())
            .map(|p| transmute::<_, PowerGetEffectiveOverlaySchemeFn>(p))
    };
    let set_overlay = unsafe {
        GetProcAddress(module, c"PowerSetActiveOverlayScheme".as_ptr().cast())
            .map(|p| transmute::<_, PowerSetActiveOverlaySchemeFn>(p))
    };
    let get_scheme = unsafe {
        GetProcAddress(module, c"PowerGetActiveScheme".as_ptr().cast())
            .map(|p| transmute::<_, PowerGetActiveSchemeFn>(p))
    };
    let set_scheme = unsafe {
        GetProcAddress(module, c"PowerSetActiveScheme".as_ptr().cast())
            .map(|p| transmute::<_, PowerSetActiveSchemeFn>(p))
    };

    PowerApiFns {
        get_overlay,
        set_overlay,
        get_scheme,
        set_scheme,
    }
}

fn power_api() -> &'static PowerApiFns {
    static FNS: OnceLock<PowerApiFns> = OnceLock::new();
    FNS.get_or_init(|| unsafe { load_power_api_fns() })
}

fn read_active_scheme_guid(fns: &PowerApiFns) -> Option<Guid> {
    let get_scheme = fns.get_scheme?;
    let mut ptr: *mut Guid = null_mut();
    let status = unsafe { get_scheme(null_mut(), &mut ptr) };
    if status != 0 || ptr.is_null() {
        return None;
    }
    let guid = unsafe { *ptr };
    unsafe {
        let _ = LocalFree(ptr.cast::<c_void>());
    }
    Some(guid)
}

fn read_effective_overlay_mode(fns: &PowerApiFns) -> Option<i32> {
    let get_overlay = fns.get_overlay?;
    let mut active = GUID_OVERLAY_BALANCED_ZERO;
    let status = unsafe { get_overlay(&mut active) };
    if status != 0 {
        return None;
    }
    if active == GUID_OVERLAY_EFFICIENCY {
        Some(0)
    } else if active == GUID_OVERLAY_BALANCED_PRIMARY || active == GUID_OVERLAY_BALANCED_ZERO {
        Some(1)
    } else if active == GUID_OVERLAY_PERFORMANCE {
        Some(2)
    } else {
        None
    }
}

/// Human-readable active status text for the Battery Modes popover.
pub fn mode_status_label(mode: i32) -> &'static str {
    match mode {
        0 => "Active: Best Power Efficiency",
        1 => "Active: Balanced",
        2 => "Active: Best Performance",
        _ => "Active: Custom Power Plan",
    }
}

/// Reads the current Windows power mode by combining the active overlay scheme
/// (`PowerGetEffectiveOverlayScheme`) and base power plan (`PowerGetActiveScheme`).
/// Returns `0` (Efficiency), `1` (Balanced), `2` (Performance), or `-1` (custom/unknown).
pub fn get_power_mode() -> i32 {
    let fns = power_api();

    if let Some(scheme) = read_active_scheme_guid(fns) {
        if scheme == GUID_SCHEME_POWER_SAVER {
            return 0;
        }
        if scheme == GUID_SCHEME_HIGH_PERFORMANCE {
            return 2;
        }
        if scheme == GUID_SCHEME_BALANCED {
            return read_effective_overlay_mode(fns).unwrap_or(1);
        }
        // Custom OEM base scheme: still trust known overlay GUID if reported
        return read_effective_overlay_mode(fns).unwrap_or(-1);
    }

    // If PowerGetActiveScheme isn't available, fall back directly to overlay query
    read_effective_overlay_mode(fns).unwrap_or(-1)
}

fn try_set_overlay(set_overlay: PowerSetActiveOverlaySchemeFn, mode: i32) -> Result<(), u32> {
    match mode {
        0 => {
            let status = unsafe { set_overlay(&GUID_OVERLAY_EFFICIENCY) };
            if status == 0 { Ok(()) } else { Err(status) }
        }
        1 => {
            // Try Windows Balanced GUID first, then zero GUID fallback for older/newer builds
            let status1 = unsafe { set_overlay(&GUID_OVERLAY_BALANCED_PRIMARY) };
            if status1 == 0 {
                return Ok(());
            }
            let status2 = unsafe { set_overlay(&GUID_OVERLAY_BALANCED_ZERO) };
            if status2 == 0 {
                Ok(())
            } else {
                Err(status1)
            }
        }
        2 => {
            let status = unsafe { set_overlay(&GUID_OVERLAY_PERFORMANCE) };
            if status == 0 { Ok(()) } else { Err(status) }
        }
        _ => Err(87), // ERROR_INVALID_PARAMETER
    }
}

/// Switches the active Windows power mode (`0` = Efficiency, `1` = Balanced, `2` = Performance).
///
/// Strategy for full Windows 11 + OEM laptop compatibility:
/// 1. Try `PowerSetActiveOverlayScheme` (passing `*const Guid`).
/// 2. If non-zero (e.g., OEM custom base plan overriding overlays), activate Windows' Balanced
///    base scheme via `PowerSetActiveScheme(null, &GUID_SCHEME_BALANCED)` and retry overlay.
/// 3. If overlays still fail, fall back to classic `PowerSetActiveScheme` (Power Saver / Balanced /
///    High Performance).
pub fn set_power_mode(mode: i32) -> Result<String, String> {
    let classic_guid = match mode {
        0 => &GUID_SCHEME_POWER_SAVER,
        1 => &GUID_SCHEME_BALANCED,
        2 => &GUID_SCHEME_HIGH_PERFORMANCE,
        _ => return Err("Invalid power mode".to_string()),
    };

    let fns = power_api();
    let mut last_err: u32 = 0;

    if let Some(set_overlay) = fns.set_overlay {
        // Attempt 1: direct overlay switch
        match try_set_overlay(set_overlay, mode) {
            Ok(()) => return Ok(mode_status_label(mode).to_string()),
            Err(status) => last_err = status,
        }

        // Attempt 2: switch base scheme to Windows Balanced, then retry overlay
        if let Some(set_scheme) = fns.set_scheme {
            let base_status = unsafe { set_scheme(null_mut(), &GUID_SCHEME_BALANCED) };
            if base_status == 0 {
                match try_set_overlay(set_overlay, mode) {
                    Ok(()) => return Ok(mode_status_label(mode).to_string()),
                    Err(status) => last_err = status,
                }
            } else {
                last_err = base_status;
            }
        }
    }

    // Attempt 3: classic base scheme fallback
    if let Some(set_scheme) = fns.set_scheme {
        let status = unsafe { set_scheme(null_mut(), classic_guid) };
        if status == 0 {
            return Ok(mode_status_label(mode).to_string());
        }
        last_err = status;
    }

    if last_err != 0 {
        Err(format!("Power mode blocked (error {last_err})"))
    } else {
        Err("Managed by custom power plan".to_string())
    }
}

/// Locks the Windows session immediately.
pub fn lock_workstation() {
    unsafe {
        let _ = LockWorkStation();
    }
}

/// Suspends the system to Sleep (non-hibernate, graceful).
pub fn sleep() {
    unsafe {
        let _ = SetSuspendState(0, 0, 0);
    }
}

/// Restarts Windows immediately with no console window flash.
pub fn restart() {
    let _ = Command::new("shutdown.exe")
        .args(["/r", "/t", "0"])
        .creation_flags(CREATE_NO_WINDOW)
        .spawn();
}

/// Shuts down Windows immediately with no console window flash.
pub fn shutdown() {
    let _ = Command::new("shutdown.exe")
        .args(["/s", "/t", "0"])
        .creation_flags(CREATE_NO_WINDOW)
        .spawn();
}
