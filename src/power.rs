use core::ffi::c_void;
use core::mem::transmute;
use core::ptr::null_mut;
use core::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::os::windows::process::CommandExt;
use std::process::Command;
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::LocalFree;
use windows_sys::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
use windows_sys::Win32::System::Power::{GetSystemPowerStatus, SYSTEM_POWER_STATUS, SetSuspendState};
use windows_sys::Win32::System::Shutdown::LockWorkStation;

const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const UNSET_THRESHOLD: u32 = u32::MAX;
const DEFAULT_ES_THRESHOLD: u32 = 20;

static SAVED_ES_THRESHOLD: AtomicU32 = AtomicU32::new(UNSET_THRESHOLD);
static BATTERY_SAVER_BUSY: AtomicBool = AtomicBool::new(false);

#[repr(C)]
#[derive(Clone, Copy)]
struct Guid {
    data1: u32,
    data2: u16,
    data3: u16,
    data4: [u8; 8],
}

// {de830923-a562-41af-a086-e3a2c6bad2da}
const GUID_ENERGY_SAVER_SUBGROUP: Guid = Guid {
    data1: 0xDE83_0923,
    data2: 0xA562,
    data3: 0x41AF,
    data4: [0xA0, 0x86, 0xE3, 0xA2, 0xC6, 0xBA, 0xD2, 0xDA],
};

// {e69653ca-cf7f-4f05-aa73-cb833fa90ad4}
const GUID_ENERGY_SAVER_BATTERY_THRESHOLD: Guid = Guid {
    data1: 0xE696_53CA,
    data2: 0xCF7F,
    data3: 0x4F05,
    data4: [0xAA, 0x73, 0xCB, 0x83, 0x3F, 0xA9, 0x0A, 0xD4],
};

type PowerGetActiveSchemeFn = unsafe extern "system" fn(*mut c_void, *mut *mut Guid) -> u32;
type PowerSetActiveSchemeFn = unsafe extern "system" fn(*mut c_void, *const Guid) -> u32;
type PowerReadDCValueIndexFn =
    unsafe extern "system" fn(*mut c_void, *const Guid, *const Guid, *const Guid, *mut u32) -> u32;
type PowerWriteValueIndexFn =
    unsafe extern "system" fn(*mut c_void, *const Guid, *const Guid, *const Guid, u32) -> u32;

struct PowrProfApi {
    get_active_scheme: Option<PowerGetActiveSchemeFn>,
    set_active_scheme: Option<PowerSetActiveSchemeFn>,
    read_dc_index: Option<PowerReadDCValueIndexFn>,
    write_dc_index: Option<PowerWriteValueIndexFn>,
    write_ac_index: Option<PowerWriteValueIndexFn>,
}

fn powrprof_api() -> &'static PowrProfApi {
    static API: OnceLock<PowrProfApi> = OnceLock::new();
    API.get_or_init(|| unsafe {
        const POWRPROF: [u16; 13] = [
            b'p' as u16, b'o' as u16, b'w' as u16, b'r' as u16, b'p' as u16, b'r' as u16,
            b'o' as u16, b'f' as u16, b'.' as u16, b'd' as u16, b'l' as u16, b'l' as u16, 0,
        ];
        let module = LoadLibraryW(POWRPROF.as_ptr());
        if module.is_null() {
            return PowrProfApi {
                get_active_scheme: None,
                set_active_scheme: None,
                read_dc_index: None,
                write_dc_index: None,
                write_ac_index: None,
            };
        }
        PowrProfApi {
            get_active_scheme: GetProcAddress(module, c"PowerGetActiveScheme".as_ptr().cast())
                .map(|p| transmute::<_, PowerGetActiveSchemeFn>(p)),
            set_active_scheme: GetProcAddress(module, c"PowerSetActiveScheme".as_ptr().cast())
                .map(|p| transmute::<_, PowerSetActiveSchemeFn>(p)),
            read_dc_index: GetProcAddress(module, c"PowerReadDCValueIndex".as_ptr().cast())
                .map(|p| transmute::<_, PowerReadDCValueIndexFn>(p)),
            write_dc_index: GetProcAddress(module, c"PowerWriteDCValueIndex".as_ptr().cast())
                .map(|p| transmute::<_, PowerWriteValueIndexFn>(p)),
            write_ac_index: GetProcAddress(module, c"PowerWriteACValueIndex".as_ptr().cast())
                .map(|p| transmute::<_, PowerWriteValueIndexFn>(p)),
        }
    })
}

fn read_active_scheme(api: &PowrProfApi) -> Option<Guid> {
    let get_fn = api.get_active_scheme?;
    let mut ptr: *mut Guid = null_mut();
    let status = unsafe { get_fn(null_mut(), &mut ptr) };
    if status != 0 || ptr.is_null() {
        return None;
    }
    let guid = unsafe { *ptr };
    unsafe {
        let _ = LocalFree(ptr.cast::<c_void>());
    }
    Some(guid)
}

fn read_es_threshold_native(api: &PowrProfApi, scheme: &Guid) -> Option<u32> {
    let read_dc = api.read_dc_index?;
    let mut val: u32 = 0;
    let status = unsafe {
        read_dc(
            null_mut(),
            scheme,
            &GUID_ENERGY_SAVER_SUBGROUP,
            &GUID_ENERGY_SAVER_BATTERY_THRESHOLD,
            &mut val,
        )
    };
    if status == 0 { Some(val.min(100)) } else { None }
}

fn apply_es_threshold_native(api: &PowrProfApi, scheme: &Guid, target: u32) -> bool {
    let (Some(write_dc), Some(write_ac), Some(set_active)) =
        (api.write_dc_index, api.write_ac_index, api.set_active_scheme)
    else {
        return false;
    };
    let dc_rc = unsafe {
        write_dc(
            null_mut(),
            scheme,
            &GUID_ENERGY_SAVER_SUBGROUP,
            &GUID_ENERGY_SAVER_BATTERY_THRESHOLD,
            target,
        )
    };
    let ac_rc = unsafe {
        write_ac(
            null_mut(),
            scheme,
            &GUID_ENERGY_SAVER_SUBGROUP,
            &GUID_ENERGY_SAVER_BATTERY_THRESHOLD,
            target,
        )
    };
    if dc_rc != 0 && ac_rc != 0 {
        return false;
    }
    let active_rc = unsafe { set_active(null_mut(), scheme) };
    active_rc == 0
}

#[derive(Clone, Copy, Debug)]
pub struct BatterySaverStatus {
    pub is_on: bool,
    pub ac_online: bool,
    pub has_battery: bool,
    pub battery_percent: u8,
}

#[derive(Clone, Debug)]
pub struct BatterySaverApplyResult {
    pub is_on: bool,
    pub ac_online: bool,
    pub has_battery: bool,
    pub battery_percent: u8,
    pub status_note: &'static str,
}

/// Reads real Windows Battery Saver / Energy Saver status via `GetSystemPowerStatus`.
pub fn read_battery_saver_status() -> Option<BatterySaverStatus> {
    let mut sps = SYSTEM_POWER_STATUS::default();
    let ok = unsafe { GetSystemPowerStatus(&mut sps) };
    if ok == 0 {
        return None;
    }
    let has_battery = sps.BatteryLifePercent != 255;
    let battery_percent = if has_battery {
        sps.BatteryLifePercent.min(100)
    } else {
        0
    };
    Some(BatterySaverStatus {
        is_on: sps.SystemStatusFlag != 0,
        ac_online: sps.ACLineStatus == 1,
        has_battery,
        battery_percent,
    })
}

fn run_powercfg(args: &[&str]) -> bool {
    Command::new("powercfg")
        .args(args)
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

fn query_es_dc_threshold_powercfg() -> Option<u32> {
    let out = Command::new("powercfg")
        .args(["/query", "SCHEME_CURRENT", "SUB_ENERGYSAVER", "ESBATTTHRESHOLD"])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&out.stdout);
    for line in text.lines() {
        let lower = line.to_ascii_lowercase();
        if lower.contains("dc") && lower.contains("0x") {
            if let Some(hex_start) = line.rfind("0x").or_else(|| line.rfind("0X")) {
                let hex_str = line[hex_start + 2..].trim();
                if let Ok(val) = u32::from_str_radix(hex_str, 16) {
                    return Some(val.min(100));
                }
            }
        }
    }
    None
}

fn apply_es_threshold_powercfg(target: u32) -> Result<(), String> {
    let target_str = target.to_string();
    let dc_ok = run_powercfg(&[
        "/setdcvalueindex",
        "SCHEME_CURRENT",
        "SUB_ENERGYSAVER",
        "ESBATTTHRESHOLD",
        &target_str,
    ]);
    let ac_ok = run_powercfg(&[
        "/setacvalueindex",
        "SCHEME_CURRENT",
        "SUB_ENERGYSAVER",
        "ESBATTTHRESHOLD",
        &target_str,
    ]);
    let active_ok = run_powercfg(&["/setactive", "SCHEME_CURRENT"]);

    if !dc_ok && !ac_ok {
        return Err("Could not update Battery Saver setting".to_string());
    }
    if !active_ok {
        return Err("Could not apply active power scheme".to_string());
    }
    Ok(())
}

/// Toggles native Windows Battery Saver / Energy Saver on a background thread:
/// - Prefers direct `powrprof.dll` calls (`PowerGetActiveScheme`, `PowerReadDCValueIndex`,
///   `PowerWriteDCValueIndex`, `PowerWriteACValueIndex`, `PowerSetActiveScheme`, `LocalFree`),
///   falling back to silent `powercfg` (`CREATE_NO_WINDOW`) only if Win32 fails.
/// - Polls `GetSystemPowerStatus()` every `100ms` up to `1200ms` until `SystemStatusFlag`
///   matches the requested state, then reports the verified state back through `on_done`.
pub fn set_battery_saver_async(
    enable: bool,
    on_done: impl FnOnce(Result<BatterySaverApplyResult, String>) + Send + 'static,
) {
    if BATTERY_SAVER_BUSY
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .is_err()
    {
        return;
    }

    std::thread::spawn(move || {
        let result = (|| -> Result<BatterySaverApplyResult, String> {
            let api = powrprof_api();
            let active_scheme = read_active_scheme(api);

            let target: u32 = if enable {
                // Save existing non-100 DC threshold once (default 20)
                if SAVED_ES_THRESHOLD.load(Ordering::Acquire) == UNSET_THRESHOLD {
                    let prev = active_scheme
                        .as_ref()
                        .and_then(|s| read_es_threshold_native(api, s))
                        .or_else(query_es_dc_threshold_powercfg)
                        .unwrap_or(DEFAULT_ES_THRESHOLD);
                    if prev < 100 {
                        SAVED_ES_THRESHOLD.store(prev, Ordering::Release);
                    } else {
                        SAVED_ES_THRESHOLD.store(DEFAULT_ES_THRESHOLD, Ordering::Release);
                    }
                }
                100
            } else {
                let cur_pct = read_battery_saver_status()
                    .filter(|s| s.has_battery)
                    .map(|s| s.battery_percent)
                    .unwrap_or(100);
                let saved = SAVED_ES_THRESHOLD.load(Ordering::Acquire);
                let base = if saved == UNSET_THRESHOLD {
                    DEFAULT_ES_THRESHOLD
                } else {
                    saved
                };
                if cur_pct <= 20 { 0 } else { base.clamp(0, 20) }
            };

            let native_ok = active_scheme
                .as_ref()
                .map(|s| apply_es_threshold_native(api, s, target))
                .unwrap_or(false);

            if !native_ok {
                apply_es_threshold_powercfg(target)?;
            }

            // Poll GetSystemPowerStatus() every 100ms up to 1200ms until real flag matches target
            let deadline = Instant::now() + Duration::from_millis(1200);
            let mut real = read_battery_saver_status()
                .ok_or_else(|| "Could not read system power status".to_string())?;
            while real.is_on != enable && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(100));
                if let Some(next) = read_battery_saver_status() {
                    real = next;
                }
            }

            let status_note = if real.is_on {
                "Active"
            } else if enable && real.ac_online {
                "Plugged in — applies on battery"
            } else {
                "Off"
            };

            Ok(BatterySaverApplyResult {
                is_on: real.is_on,
                ac_online: real.ac_online,
                has_battery: real.has_battery,
                battery_percent: real.battery_percent,
                status_note,
            })
        })();

        BATTERY_SAVER_BUSY.store(false, Ordering::Release);
        on_done(result);
    });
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
