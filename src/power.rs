use core::ffi::c_void;
use core::mem::transmute;
use core::ptr::null_mut;
use core::sync::atomic::{AtomicBool, Ordering};
use std::os::windows::process::CommandExt;
use std::process::Command;
use std::sync::OnceLock;
use std::time::Duration;

use windows_sys::Win32::Foundation::LocalFree;
use windows_sys::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
use windows_sys::Win32::System::Power::{GetSystemPowerStatus, SYSTEM_POWER_STATUS, SetSuspendState};
use windows_sys::Win32::System::Shutdown::LockWorkStation;

const CREATE_NO_WINDOW: u32 = 0x0800_0000;

static TOGGLE_IN_FLIGHT: AtomicBool = AtomicBool::new(false);

pub fn is_toggle_in_flight() -> bool {
    TOGGLE_IN_FLIGHT.load(Ordering::Acquire)
}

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
type PowerReadValueIndexFn =
    unsafe extern "system" fn(*mut c_void, *const Guid, *const Guid, *const Guid, *mut u32) -> u32;
type PowerWriteValueIndexFn =
    unsafe extern "system" fn(*mut c_void, *const Guid, *const Guid, *const Guid, u32) -> u32;

struct PowrProfApi {
    get_active_scheme: Option<PowerGetActiveSchemeFn>,
    set_active_scheme: Option<PowerSetActiveSchemeFn>,
    read_dc_index: Option<PowerReadValueIndexFn>,
    read_ac_index: Option<PowerReadValueIndexFn>,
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
                read_ac_index: None,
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
                .map(|p| transmute::<_, PowerReadValueIndexFn>(p)),
            read_ac_index: GetProcAddress(module, c"PowerReadACValueIndex".as_ptr().cast())
                .map(|p| transmute::<_, PowerReadValueIndexFn>(p)),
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

fn read_es_threshold_for_source(api: &PowrProfApi, scheme: &Guid, ac_online: bool) -> Option<u32> {
    let read_fn = if ac_online {
        api.read_ac_index?
    } else {
        api.read_dc_index?
    };
    let mut val: u32 = 0;
    let status = unsafe {
        read_fn(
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
    let active_rc = unsafe { set_active(null_mut(), scheme) };
    dc_rc == 0 && ac_rc == 0 && active_rc == 0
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

fn read_raw_system_power() -> Option<SYSTEM_POWER_STATUS> {
    let mut sps = SYSTEM_POWER_STATUS::default();
    let ok = unsafe { GetSystemPowerStatus(&mut sps) };
    if ok == 0 { None } else { Some(sps) }
}

/// Single authoritative source of truth for Windows Battery Saver / Energy Saver state:
/// (a) `GUID_POWER_SAVING_STATUS` kernel notification payload (`win32::power_saving_notify_state()`),
/// (b) `GetSystemPowerStatus().SystemStatusFlag != 0`,
/// (c) active scheme's actual `ESBATTTHRESHOLD` for the current power source (AC or DC):
///     ON if `threshold == 100` (Always On) OR (`ACLineStatus == 0 && threshold > 0 && battery_pct <= threshold`).
/// Returns `true` if ANY of (a), (b), or (c) reports active.
pub fn is_battery_saver_active() -> bool {
    if crate::win32::power_saving_notify_state() == Some(true) {
        return true;
    }

    let Some(sps) = read_raw_system_power() else {
        return false;
    };
    if sps.SystemStatusFlag != 0 {
        return true;
    }

    let ac_online = sps.ACLineStatus == 1;
    let has_battery = sps.BatteryLifePercent != 255;
    let battery_pct = if has_battery {
        sps.BatteryLifePercent.min(100) as u32
    } else {
        100
    };

    let api = powrprof_api();
    if let Some(scheme) = read_active_scheme(api) {
        if let Some(threshold) = read_es_threshold_for_source(api, &scheme, ac_online) {
            if threshold == 100 || (!ac_online && threshold > 0 && battery_pct <= threshold) {
                return true;
            }
        }
    }

    false
}

/// Reads real Windows Battery Saver / Energy Saver status using `is_battery_saver_active()`.
pub fn read_battery_saver_status() -> Option<BatterySaverStatus> {
    let sps = read_raw_system_power()?;
    let has_battery = sps.BatteryLifePercent != 255;
    let battery_percent = if has_battery {
        sps.BatteryLifePercent.min(100)
    } else {
        0
    };
    Some(BatterySaverStatus {
        is_on: is_battery_saver_active(),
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

    if !dc_ok || !ac_ok {
        return Err("Could not update Battery Saver setting".to_string());
    }
    if !active_ok {
        return Err("Could not apply active power scheme".to_string());
    }
    Ok(())
}

/// Toggles native Windows Battery Saver / Energy Saver on a background worker thread:
/// - Guards against concurrent toggles and periodic poll overwrites via `TOGGLE_IN_FLIGHT`.
/// - ON writes `100` to both DC and AC `ESBATTTHRESHOLD`; OFF writes `0` (or `20` only if `battery_pct > 25`).
/// - Prefers direct `powrprof.dll` calls, falling back to silent `powercfg` if any Win32 call returns non-zero.
/// - Waits ~250ms, re-reads `is_battery_saver_active()`, clears `TOGGLE_IN_FLIGHT`, and reports verified state.
pub fn set_battery_saver_async(
    enable: bool,
    on_done: impl FnOnce(Result<BatterySaverApplyResult, String>) + Send + 'static,
) {
    if TOGGLE_IN_FLIGHT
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
                100
            } else {
                let cur_pct = read_raw_system_power()
                    .filter(|s| s.BatteryLifePercent != 255)
                    .map(|s| s.BatteryLifePercent.min(100))
                    .unwrap_or(100);
                if cur_pct > 25 { 20 } else { 0 }
            };

            let native_ok = active_scheme
                .as_ref()
                .map(|s| apply_es_threshold_native(api, s, target))
                .unwrap_or(false);

            if !native_ok {
                apply_es_threshold_powercfg(target)?;
            }

            std::thread::sleep(Duration::from_millis(250));

            let sps = read_raw_system_power()
                .ok_or_else(|| "Could not read system power status".to_string())?;
            let is_on = is_battery_saver_active();
            let has_battery = sps.BatteryLifePercent != 255;
            let battery_percent = if has_battery {
                sps.BatteryLifePercent.min(100)
            } else {
                0
            };
            let status_note = if is_on { "Active" } else { "Off" };

            Ok(BatterySaverApplyResult {
                is_on,
                ac_online: sps.ACLineStatus == 1,
                has_battery,
                battery_percent,
                status_note,
            })
        })();

        TOGGLE_IN_FLIGHT.store(false, Ordering::Release);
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
