use core::ffi::c_void;
use core::mem::{size_of, transmute, zeroed};
use core::ptr::{null, null_mut};
use core::sync::atomic::{AtomicBool, AtomicI32, AtomicIsize, AtomicPtr, AtomicU8, AtomicU32, Ordering};
use std::os::windows::process::CommandExt;
use std::path::PathBuf;
use std::process::Command;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, HWND, LPARAM};
use windows_sys::Win32::Graphics::Dwm::{DWMWA_CLOAKED, DwmGetWindowAttribute};
use windows_sys::Win32::Graphics::Gdi::{
    MONITOR_DEFAULTTOPRIMARY, MonitorFromPoint, MonitorFromWindow,
};
use windows_sys::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
use windows_sys::Win32::System::Memory::{
    CreateFileMappingW, FILE_MAP_ALL_ACCESS, MEMORY_MAPPED_VIEW_ADDRESS, MapViewOfFile,
    OpenFileMappingW, PAGE_READWRITE,
};
use windows_sys::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, KEY_READ, KEY_WRITE, REG_SZ, RegCloseKey, RegCreateKeyExW,
    RegDeleteTreeW, RegOpenKeyExW, RegQueryValueExW, RegSetValueExW,
};
use windows_sys::Win32::System::Threading::{
    CreateEventW, GetCurrentProcessId, OpenEventW, SetEvent,
};
use windows_sys::Win32::UI::Shell::{
    ABM_GETSTATE, ABM_SETSTATE, ABS_AUTOHIDE, APPBARDATA, SHAppBarMessage,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    EnumWindows, FindWindowExW, FindWindowW, GWL_EXSTYLE, GetClassNameW, GetDesktopWindow,
    GetShellWindow, GetWindowLongPtrW, GetWindowThreadProcessId, IsIconic, IsWindowVisible,
    IsZoomed, WS_EX_TOOLWINDOW,
};

const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const INVALID_HANDLE: HANDLE = (-1isize) as HANDLE;
const EVENT_MODIFY_STATE_ACCESS: u32 = 0x0002;
const SYNCHRONIZE_ACCESS: u32 = 0x0010_0000;

const WCA_ACCENT_POLICY: u32 = 19;
const ACCENT_DISABLED: u32 = 0;
const ACCENT_ENABLE_TRANSPARENTGRADIENT: u32 = 2;
const ACCENT_ENABLE_BLURBEHIND: u32 = 3;
const ACCENT_ENABLE_ACRYLICBLURBEHIND: u32 = 4;
const ACCENT_FLAG_ENABLE_FULL_GLASS: u32 = 2;
const CLEAR_GRADIENT_COLOR: u32 = 0x0100_0000;

// Shared state constants (must match crates/tb-tap/src/lib.rs byte-for-byte)
const STATE_MAGIC: u32 = 0x4E54_4231; // "NTB1"
const STATE_VERSION: u32 = 2;
const MODE_DEFAULT: u32 = 0;
const MODE_CLEAR: u32 = 1;
const MODE_BLUR: u32 = 2;
const MODE_ACRYLIC: u32 = 3;
const E_UNEXPECTED: i32 = 0x8000_FFFFu32 as i32;
const STATE_MAP_NAME: &str = "Local\\taskpill_tb_tap_state";
const STATE_EVENT_NAME: &str = "Local\\taskpill_tb_tap_event";
const TAP_DLL_FILENAME: &str = "taskpill_tb_tap.dll";
const BOOTSTRAP_WINDOW: Duration = Duration::from_secs(15);
const BOOTSTRAP_POLL_INTERVAL: Duration = Duration::from_millis(200);

fn alive_event_name(explorer_pid: u32) -> String {
    format!("Local\\taskpill_tb_tap_alive_{explorer_pid}")
}

#[repr(C)]
struct SharedTbState {
    magic: AtomicU32,
    version: AtomicU32,
    mode: AtomicU32,
    generation: AtomicU32,
    host_pid: AtomicU32,
    explorer_pid: AtomicU32,
    tap_alive: AtomicU32,
    matched_count: AtomicU32,
    applied_mode: AtomicU32,
    last_hr: AtomicI32,
    advised: AtomicU32,
    rescan_gen: AtomicU32,
    host_connected: AtomicU32,
    reserved: [u32; 3],
}

const _: () = assert!(size_of::<SharedTbState>() == 64);

#[repr(C)]
#[derive(Clone, Copy)]
struct Guid {
    data1: u32,
    data2: u16,
    data3: u16,
    data4: [u8; 8],
}

// {7A4C9E21-5B38-4F62-9D14-2E8C6B0F3A71}
const CLSID_TASKPILL_TB_TAP: Guid = Guid {
    data1: 0x7A4C_9E21,
    data2: 0x5B38,
    data3: 0x4F62,
    data4: [0x9D, 0x14, 0x2E, 0x8C, 0x6B, 0x0F, 0x3A, 0x71],
};

// On x64 Windows MSVC ABI, 16-byte CLSID passed by value is passed via hidden pointer.
type InitializeXamlDiagnosticsExFn =
    unsafe extern "system" fn(*const u16, u32, *const u16, *const u16, *const Guid, *const u16) -> i32;

#[repr(C)]
struct AccentPolicy {
    accent_state: u32,
    accent_flags: u32,
    gradient_color: u32,
    animation_id: u32,
}

#[repr(C)]
struct WindowCompositionAttribData {
    attrib: u32,
    pv_data: *mut c_void,
    cb_data: usize,
}

type SetWindowCompositionAttributeFn =
    unsafe extern "system" fn(HWND, *mut WindowCompositionAttribData) -> i32;

fn set_wca_fn() -> Option<SetWindowCompositionAttributeFn> {
    static FN_CELL: OnceLock<Option<SetWindowCompositionAttributeFn>> = OnceLock::new();
    *FN_CELL.get_or_init(|| unsafe {
        let dll = to_wide_null("user32.dll");
        let hmod = LoadLibraryW(dll.as_ptr());
        if hmod.is_null() {
            return None;
        }
        let proc = GetProcAddress(hmod, c"SetWindowCompositionAttribute".as_ptr().cast())?;
        Some(transmute::<_, SetWindowCompositionAttributeFn>(proc))
    })
}

fn init_xaml_diag_fn() -> Option<InitializeXamlDiagnosticsExFn> {
    static FN_CELL: OnceLock<Option<InitializeXamlDiagnosticsExFn>> = OnceLock::new();
    *FN_CELL.get_or_init(|| unsafe {
        let dll = to_wide_null("Windows.UI.Xaml.dll");
        let hmod = LoadLibraryW(dll.as_ptr());
        if hmod.is_null() {
            return None;
        }
        let proc = GetProcAddress(hmod, c"InitializeXamlDiagnosticsEx".as_ptr().cast())?;
        Some(transmute::<_, InitializeXamlDiagnosticsExFn>(proc))
    })
}

fn to_wide_null(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(core::iter::once(0)).collect()
}

/// Lock-free global restore state so `std::panic::set_hook` and shutdown can ALWAYS
/// safely restore the taskbar's original auto-hide state and XAML opacity even if a mutex elsewhere is poisoned.
static AUTOHIDE_CAPTURED: AtomicBool = AtomicBool::new(false);
static ORIG_AUTOHIDE_BITS: AtomicU8 = AtomicU8::new(0);
static LAST_APPLIED_AUTOHIDE: AtomicU8 = AtomicU8::new(0); // 0=unknown, 1=off, 2=on
static NOTCH_HWND_CACHE: AtomicIsize = AtomicIsize::new(0);

static IPC_MAP_HANDLE: AtomicPtr<c_void> = AtomicPtr::new(null_mut());
static IPC_STATE_VIEW: AtomicPtr<SharedTbState> = AtomicPtr::new(null_mut());
static IPC_EVENT_HANDLE: AtomicPtr<c_void> = AtomicPtr::new(null_mut());

static INJECT_IN_FLIGHT: AtomicBool = AtomicBool::new(false);
static INJECTED_EXPLORER_PID: AtomicU32 = AtomicU32::new(0);
static INJECT_FAILED_PID: AtomicU32 = AtomicU32::new(0);
static INJECT_ATTEMPTS_FOR_PID: AtomicU32 = AtomicU32::new(0);
static BOOTSTRAP_ACTIVE: AtomicBool = AtomicBool::new(false);
static BOOTSTRAP_CANCEL: AtomicBool = AtomicBool::new(false);
static BOOTSTRAP_DESIRED: Mutex<Option<(u32, f32)>> = Mutex::new(None);
static LAST_STATUS_NOTE: Mutex<String> = Mutex::new(String::new());

fn set_status_note(msg: impl Into<String>) {
    let mut guard = LAST_STATUS_NOTE.lock().unwrap_or_else(|e| e.into_inner());
    *guard = msg.into();
}

pub fn last_status_note() -> String {
    let guard = LAST_STATUS_NOTE.lock().unwrap_or_else(|e| e.into_inner());
    if !guard.is_empty() {
        return guard.clone();
    }
    let (alive, _, matched, applied, last_hr) = read_tap_telemetry();
    if alive {
        if last_hr < 0 {
            format!("TAP active ({matched} elements, last HR 0x{:08X})", last_hr as u32)
        } else if applied == MODE_DEFAULT {
            format!("TAP ready ({matched} taskbar elements tracked)")
        } else {
            format!("TAP active — {matched} taskbar elements transparent")
        }
    } else {
        String::new()
    }
}

fn ensure_ipc_open() -> Option<*mut SharedTbState> {
    let existing = IPC_STATE_VIEW.load(Ordering::Acquire);
    if !existing.is_null() {
        return Some(existing);
    }
    unsafe {
        let map_name = to_wide_null(STATE_MAP_NAME);
        let mut hmap = OpenFileMappingW(FILE_MAP_ALL_ACCESS, 0, map_name.as_ptr());
        if hmap.is_null() {
            hmap = CreateFileMappingW(
                INVALID_HANDLE,
                null(),
                PAGE_READWRITE,
                0,
                size_of::<SharedTbState>() as u32,
                map_name.as_ptr(),
            );
        }
        if hmap.is_null() {
            return None;
        }
        let view_addr: MEMORY_MAPPED_VIEW_ADDRESS =
            MapViewOfFile(hmap, FILE_MAP_ALL_ACCESS, 0, 0, size_of::<SharedTbState>());
        let view = view_addr.Value.cast::<SharedTbState>();
        if view.is_null() {
            CloseHandle(hmap);
            return None;
        }
        if IPC_STATE_VIEW
            .compare_exchange(null_mut(), view, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
        {
            IPC_MAP_HANDLE.store(hmap, Ordering::Release);
            if (*view).magic.load(Ordering::Acquire) != STATE_MAGIC {
                (*view).magic.store(STATE_MAGIC, Ordering::Release);
                (*view).version.store(STATE_VERSION, Ordering::Release);
                (*view).mode.store(MODE_DEFAULT, Ordering::Release);
                (*view).applied_mode.store(MODE_DEFAULT, Ordering::Release);
            }
            // Note: do NOT overwrite host_pid when simply opening IPC to inspect live TAP state.
        } else {
            windows_sys::Win32::System::Memory::UnmapViewOfFile(view_addr);
            CloseHandle(hmap);
        }

        if IPC_EVENT_HANDLE.load(Ordering::Acquire).is_null() {
            let ev_name = to_wide_null(STATE_EVENT_NAME);
            let mut hev = OpenEventW(
                EVENT_MODIFY_STATE_ACCESS | SYNCHRONIZE_ACCESS,
                0,
                ev_name.as_ptr(),
            );
            if hev.is_null() {
                hev = CreateEventW(null(), 0, 0, ev_name.as_ptr());
            }
            if !hev.is_null() {
                if IPC_EVENT_HANDLE
                    .compare_exchange(null_mut(), hev, Ordering::AcqRel, Ordering::Acquire)
                    .is_err()
                {
                    CloseHandle(hev);
                }
            }
        }
    }
    let ptr = IPC_STATE_VIEW.load(Ordering::Acquire);
    if ptr.is_null() { None } else { Some(ptr) }
}

fn write_tap_mode_with_options(mode: u32, claim_host: bool, request_rescan: bool) {
    let Some(view) = ensure_ipc_open() else {
        return;
    };
    unsafe {
        (*view).magic.store(STATE_MAGIC, Ordering::Release);
        (*view).version.store(STATE_VERSION, Ordering::Release);
        if claim_host {
            (*view).host_pid.store(GetCurrentProcessId(), Ordering::Release);
            (*view).host_connected.store(1, Ordering::Release);
        }
        (*view).mode.store(mode, Ordering::Release);
        (*view).generation.fetch_add(1, Ordering::AcqRel);
        if request_rescan {
            (*view).rescan_gen.fetch_add(1, Ordering::AcqRel);
        }
        let ev = IPC_EVENT_HANDLE.load(Ordering::Acquire);
        if !ev.is_null() {
            let _ = SetEvent(ev);
        }
    }
}

fn request_tap_rescan() {
    let Some(view) = ensure_ipc_open() else {
        return;
    };
    unsafe {
        (*view).rescan_gen.fetch_add(1, Ordering::AcqRel);
        let ev = IPC_EVENT_HANDLE.load(Ordering::Acquire);
        if !ev.is_null() {
            let _ = SetEvent(ev);
        }
    }
}

/// Probes kernel alive event `Local\taskpill_tb_tap_alive_<explorer_pid>` AND shared memory
/// version/advised flags to confirm our live v2 TAP is already attached inside `explorer_pid`.
pub fn is_live_tap_attached_for_explorer(explorer_pid: u32) -> bool {
    if explorer_pid == 0 {
        return false;
    }
    let Some(view) = ensure_ipc_open() else {
        return false;
    };
    let name = to_wide_null(&alive_event_name(explorer_pid));
    let ev = unsafe { OpenEventW(SYNCHRONIZE_ACCESS, 0, name.as_ptr()) };
    if ev.is_null() {
        return false;
    }
    unsafe { CloseHandle(ev) };
    unsafe {
        (*view).magic.load(Ordering::Acquire) == STATE_MAGIC
            && (*view).version.load(Ordering::Acquire) == STATE_VERSION
            && (*view).explorer_pid.load(Ordering::Acquire) == explorer_pid
            && (*view).tap_alive.load(Ordering::Acquire) != 0
            && (*view).advised.load(Ordering::Acquire) != 0
    }
}

fn reconnect_to_live_tap(mode: u32) -> bool {
    let Some(view) = ensure_ipc_open() else {
        return false;
    };
    let (matched, last_hr) = unsafe {
        (
            (*view).matched_count.load(Ordering::Acquire),
            (*view).last_hr.load(Ordering::Acquire),
        )
    };
    let need_rescan = mode != MODE_DEFAULT && (matched == 0 || last_hr == E_UNEXPECTED);
    write_tap_mode_with_options(mode, true, need_rescan);
    true
}

/// Returns `(tap_alive, explorer_pid, matched_count, applied_mode, last_hr)`.
pub fn read_tap_telemetry() -> (bool, u32, u32, u32, i32) {
    let view = IPC_STATE_VIEW.load(Ordering::Acquire);
    if view.is_null() {
        return (false, 0, 0, MODE_DEFAULT, 0);
    }
    unsafe {
        (
            (*view).tap_alive.load(Ordering::Acquire) != 0,
            (*view).explorer_pid.load(Ordering::Acquire),
            (*view).matched_count.load(Ordering::Acquire),
            (*view).applied_mode.load(Ordering::Acquire),
            (*view).last_hr.load(Ordering::Acquire),
        )
    }
}

fn is_taskbar_xaml_ready(primary_hwnd: HWND) -> bool {
    if primary_hwnd.is_null() {
        return false;
    }
    let bridge = to_wide_null("Windows.UI.Composition.DesktopWindowContentBridge");
    unsafe {
        if !FindWindowExW(primary_hwnd, null_mut(), bridge.as_ptr(), null()).is_null() {
            return true;
        }
        let island = to_wide_null("DesktopWindowXamlSource");
        !FindWindowExW(primary_hwnd, null_mut(), island.as_ptr(), null()).is_null()
    }
}

fn get_primary_tray_hwnd() -> HWND {
    let primary_class = to_wide_null("Shell_TrayWnd");
    unsafe { FindWindowW(primary_class.as_ptr(), null()) }
}

fn tap_dll_path() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let dir = exe.parent()?;
    Some(dir.join(TAP_DLL_FILENAME))
}

fn is_retryable_diag_hr(hr: i32) -> bool {
    matches!(
        hr as u32,
        0x8007_00B7 // ERROR_ALREADY_EXISTS
            | 0x8007_0005 // E_ACCESSDENIED
            | 0x8000_4005 // E_FAIL
            | 0x8007_0580 // ERROR_INVALID_INDEX
            | 0x8000_FFFF // E_UNEXPECTED
    )
}

fn attach_tap_once(explorer_pid: u32, desired_mode: u32, opacity_pct: f32) -> Result<(), String> {
    if is_live_tap_attached_for_explorer(explorer_pid) {
        INJECTED_EXPLORER_PID.store(explorer_pid, Ordering::Release);
        INJECT_FAILED_PID.store(0, Ordering::Release);
        INJECT_ATTEMPTS_FOR_PID.store(0, Ordering::Release);
        let _ = reconnect_to_live_tap(desired_mode);
        set_status_note("");
        return Ok(());
    }

    let Some(dll_path) = tap_dll_path() else {
        apply_taskbar_accent(TaskbarStyle::Default, opacity_pct);
        return Err("Unable to resolve Taskpill executable directory.".to_string());
    };
    if !dll_path.is_file() {
        INJECT_FAILED_PID.store(explorer_pid, Ordering::Release);
        apply_taskbar_accent(TaskbarStyle::Default, opacity_pct);
        return Err("taskpill_tb_tap.dll not found next to taskpill.exe.".to_string());
    }
    let Some(init_fn) = init_xaml_diag_fn() else {
        INJECT_FAILED_PID.store(explorer_pid, Ordering::Release);
        apply_taskbar_accent(TaskbarStyle::Default, opacity_pct);
        return Err("InitializeXamlDiagnosticsEx unavailable in Windows.UI.Xaml.dll.".to_string());
    };

    // Ensure shared state already carries our mode + PID before SetSite runs inside explorer.exe
    write_tap_mode_with_options(desired_mode, true, false);
    set_status_note("Attaching XAML taskbar hook...");

    let dll_str = dll_path.to_string_lossy().into_owned();
    let dll_wide = to_wide_null(&dll_str);
    let empty_wide = to_wide_null("");
    let clsid = CLSID_TASKPILL_TB_TAP;

    let mut final_hr: i32 = -1;
    for idx in 1..=8u32 {
        let endpoint = format!("VisualDiagConnection{idx}");
        let endpoint_wide = to_wide_null(&endpoint);
        let hr = unsafe {
            init_fn(
                endpoint_wide.as_ptr(),
                explorer_pid,
                empty_wide.as_ptr(),
                dll_wide.as_ptr(),
                &clsid,
                empty_wide.as_ptr(),
            )
        };
        final_hr = hr;
        if hr >= 0 {
            break;
        }
        if !is_retryable_diag_hr(hr) {
            break;
        }
    }

    if final_hr >= 0 {
        INJECTED_EXPLORER_PID.store(explorer_pid, Ordering::Release);
        INJECT_FAILED_PID.store(0, Ordering::Release);
        INJECT_ATTEMPTS_FOR_PID.store(0, Ordering::Release);
        set_status_note("");
        let cur_mode = IPC_STATE_VIEW.load(Ordering::Acquire);
        if !cur_mode.is_null() {
            let m = unsafe { (*cur_mode).mode.load(Ordering::Acquire) };
            let _ = reconnect_to_live_tap(m);
        }
        Ok(())
    } else {
        Err(format!(
            "XAML Diagnostics attach failed (0x{:08X}). Taskbar left native.",
            final_hr as u32
        ))
    }
}

fn spawn_tap_injection(explorer_pid: u32, desired_mode: u32, opacity_pct: f32) {
    if is_live_tap_attached_for_explorer(explorer_pid) {
        INJECTED_EXPLORER_PID.store(explorer_pid, Ordering::Release);
        INJECT_FAILED_PID.store(0, Ordering::Release);
        INJECT_ATTEMPTS_FOR_PID.store(0, Ordering::Release);
        let _ = reconnect_to_live_tap(desired_mode);
        set_status_note("");
        return;
    }
    if INJECT_IN_FLIGHT.swap(true, Ordering::AcqRel) {
        return;
    }

    std::thread::spawn(move || {
        match attach_tap_once(explorer_pid, desired_mode, opacity_pct) {
            Ok(()) => {}
            Err(msg) => {
                let attempts = INJECT_ATTEMPTS_FOR_PID.fetch_add(1, Ordering::AcqRel) + 1;
                if attempts >= 6 {
                    INJECT_FAILED_PID.store(explorer_pid, Ordering::Release);
                    apply_taskbar_accent(TaskbarStyle::Default, opacity_pct);
                }
                set_status_note(msg);
            }
        }
        INJECT_IN_FLIGHT.store(false, Ordering::Release);
    });
}

fn style_from_mode(mode: u32) -> TaskbarStyle {
    match mode {
        MODE_CLEAR => TaskbarStyle::Clear,
        MODE_BLUR => TaskbarStyle::Blur,
        MODE_ACRYLIC => TaskbarStyle::Acrylic,
        _ => TaskbarStyle::Default,
    }
}

/// Launches a dedicated fast-path bootstrap thread at the very start of `main()`
/// (before Slint, Liquid Glass, Weather, Bluetooth, Media, or Hotkeys initialize).
/// Applies `SetWindowCompositionAttribute` immediately as soon as `Shell_TrayWnd` exists,
/// reuses an already-live TAP when relaunched without restarting `explorer.exe`,
/// and polls every `200ms` during the first 15s until attached with `matched_count > 0`.
pub fn spawn_startup_bootstrap(settings: TaskbarSettings) {
    if settings.style == TaskbarStyle::Default {
        return;
    }
    BOOTSTRAP_CANCEL.store(false, Ordering::Release);
    {
        let mut guard = BOOTSTRAP_DESIRED.lock().unwrap_or_else(|e| e.into_inner());
        *guard = Some((settings.style.as_mode(), settings.opacity_pct));
    }
    if BOOTSTRAP_ACTIVE.swap(true, Ordering::AcqRel) {
        return;
    }

    let _ = std::thread::Builder::new()
        .name("taskpill-tb-boot".to_string())
        .spawn(move || {
            let deadline = Instant::now() + BOOTSTRAP_WINDOW;
            let mut tray_seen_at: Option<Instant> = None;
            let mut last_wca: Option<(u32, u32, u32)> = None;

            loop {
                if BOOTSTRAP_CANCEL.load(Ordering::Acquire) {
                    break;
                }
                let Some((desired_mode, opacity_pct)) =
                    *BOOTSTRAP_DESIRED.lock().unwrap_or_else(|e| e.into_inner())
                else {
                    break;
                };
                if desired_mode == MODE_DEFAULT {
                    break;
                }

                let tray_hwnd = get_primary_tray_hwnd();
                if !tray_hwnd.is_null() {
                    let mut exp_pid: u32 = 0;
                    unsafe {
                        GetWindowThreadProcessId(tray_hwnd, &mut exp_pid);
                    }
                    if exp_pid != 0 {
                        let first_seen = *tray_seen_at.get_or_insert_with(Instant::now);
                        let wca_key = (exp_pid, desired_mode, opacity_pct.to_bits());
                        if last_wca != Some(wca_key) {
                            apply_taskbar_accent(style_from_mode(desired_mode), opacity_pct);
                            last_wca = Some(wca_key);
                        }

                        if is_live_tap_attached_for_explorer(exp_pid) {
                            INJECTED_EXPLORER_PID.store(exp_pid, Ordering::Release);
                            INJECT_FAILED_PID.store(0, Ordering::Release);
                            INJECT_ATTEMPTS_FOR_PID.store(0, Ordering::Release);
                            let _ = reconnect_to_live_tap(desired_mode);
                            set_status_note("");

                            // Confirm the live TAP reports healthy elements with no E_UNEXPECTED
                            let mut healthy = false;
                            for _ in 0..5 {
                                if BOOTSTRAP_CANCEL.load(Ordering::Acquire) {
                                    break;
                                }
                                let (alive, _, matched, applied, last_hr) = read_tap_telemetry();
                                if alive && applied == desired_mode && matched > 0 && last_hr >= 0 {
                                    healthy = true;
                                    break;
                                }
                                std::thread::sleep(Duration::from_millis(25));
                            }
                            if healthy {
                                break;
                            }
                        } else if is_taskbar_xaml_ready(tray_hwnd)
                            || first_seen.elapsed() >= Duration::from_millis(1200)
                        {
                            if !INJECT_IN_FLIGHT.swap(true, Ordering::AcqRel) {
                                let res = attach_tap_once(exp_pid, desired_mode, opacity_pct);
                                INJECT_IN_FLIGHT.store(false, Ordering::Release);
                                match res {
                                    Ok(()) => {
                                        // Wait briefly for initial tree replay & opacity apply
                                        let mut healthy = false;
                                        for _ in 0..8 {
                                            if BOOTSTRAP_CANCEL.load(Ordering::Acquire) {
                                                break;
                                            }
                                            let (alive, _, matched, applied, last_hr) =
                                                read_tap_telemetry();
                                            if alive
                                                && applied == desired_mode
                                                && matched > 0
                                                && last_hr >= 0
                                            {
                                                healthy = true;
                                                break;
                                            }
                                            std::thread::sleep(Duration::from_millis(25));
                                        }
                                        if healthy {
                                            break;
                                        }
                                    }
                                    Err(msg) => {
                                        set_status_note(msg);
                                        if INJECT_FAILED_PID.load(Ordering::Acquire) == exp_pid {
                                            break;
                                        }
                                    }
                                }
                            }
                        }
                    }
                }

                if Instant::now() >= deadline {
                    break;
                }
                std::thread::sleep(BOOTSTRAP_POLL_INTERVAL);
            }

            BOOTSTRAP_ACTIVE.store(false, Ordering::Release);
        });
}

pub fn set_notch_hwnd(hwnd: isize) {
    NOTCH_HWND_CACHE.store(hwnd, Ordering::Release);
}

fn collect_taskbar_hwnds() -> Vec<HWND> {
    let mut list = Vec::with_capacity(4);
    let primary_class = to_wide_null("Shell_TrayWnd");
    let secondary_class = to_wide_null("Shell_SecondaryTrayWnd");
    unsafe {
        let primary = FindWindowW(primary_class.as_ptr(), null());
        if !primary.is_null() {
            list.push(primary);
        }
        let mut prev: HWND = null_mut();
        loop {
            let sec = FindWindowExW(null_mut(), prev, secondary_class.as_ptr(), null());
            if sec.is_null() {
                break;
            }
            list.push(sec);
            prev = sec;
            if list.len() >= 16 {
                break;
            }
        }
    }
    list
}

fn acrylic_gradient_color(opacity_pct: f32) -> u32 {
    let clamped = if opacity_pct.is_finite() {
        opacity_pct.clamp(0.0, 100.0)
    } else {
        55.0
    };
    let alpha = ((clamped / 100.0) * 255.0).round().clamp(1.0, 255.0) as u32;
    // ABGR dark obsidian tint (#121216) scaled by user opacity
    (alpha << 24) | 0x0016_1212
}

fn apply_taskbar_accent(style: TaskbarStyle, opacity_pct: f32) {
    let Some(f) = set_wca_fn() else {
        return;
    };
    let policy = match style {
        TaskbarStyle::Default => AccentPolicy {
            accent_state: ACCENT_DISABLED,
            accent_flags: 0,
            gradient_color: 0,
            animation_id: 0,
        },
        TaskbarStyle::Clear => AccentPolicy {
            accent_state: ACCENT_ENABLE_TRANSPARENTGRADIENT,
            accent_flags: ACCENT_FLAG_ENABLE_FULL_GLASS,
            gradient_color: CLEAR_GRADIENT_COLOR,
            animation_id: 0,
        },
        TaskbarStyle::Blur => AccentPolicy {
            accent_state: ACCENT_ENABLE_BLURBEHIND,
            accent_flags: ACCENT_FLAG_ENABLE_FULL_GLASS,
            gradient_color: CLEAR_GRADIENT_COLOR,
            animation_id: 0,
        },
        TaskbarStyle::Acrylic => AccentPolicy {
            accent_state: ACCENT_ENABLE_ACRYLICBLURBEHIND,
            accent_flags: ACCENT_FLAG_ENABLE_FULL_GLASS,
            gradient_color: acrylic_gradient_color(opacity_pct),
            animation_id: 0,
        },
    };
    for hwnd in collect_taskbar_hwnds() {
        let mut data = WindowCompositionAttribData {
            attrib: WCA_ACCENT_POLICY,
            pv_data: (&policy as *const AccentPolicy).cast_mut().cast::<c_void>(),
            cb_data: size_of::<AccentPolicy>(),
        };
        unsafe {
            let _ = f(hwnd, &mut data);
        }
    }
}

/// Leaves `Shell_TrayWnd` and secondary taskbars cleanly at native Windows 11 styling
/// (`ACCENT_DISABLED`). Called only on startup/exit so any prior accent override is cleared.
pub fn reset_taskbar_accent_to_default() {
    apply_taskbar_accent(TaskbarStyle::Default, 55.0);
}

fn get_appbar_state() -> Option<usize> {
    unsafe {
        let mut abd: APPBARDATA = zeroed();
        abd.cbSize = size_of::<APPBARDATA>() as u32;
        let state = SHAppBarMessage(ABM_GETSTATE, &mut abd);
        Some(state)
    }
}

fn set_appbar_autohide(enable: bool) {
    let encoded = if enable { 2 } else { 1 };
    if LAST_APPLIED_AUTOHIDE.load(Ordering::Acquire) == encoded {
        return;
    }
    unsafe {
        let mut abd: APPBARDATA = zeroed();
        abd.cbSize = size_of::<APPBARDATA>() as u32;
        let cur = SHAppBarMessage(ABM_GETSTATE, &mut abd);
        let next = if enable {
            cur | (ABS_AUTOHIDE as usize)
        } else {
            cur & !(ABS_AUTOHIDE as usize)
        };
        if next != cur {
            abd.lParam = next as isize;
            SHAppBarMessage(ABM_SETSTATE, &mut abd);
        }
        LAST_APPLIED_AUTOHIDE.store(encoded, Ordering::Release);
    }
}

fn ensure_autohide_captured() {
    if !AUTOHIDE_CAPTURED.swap(true, Ordering::AcqRel) {
        if let Some(state) = get_appbar_state() {
            let is_auto = (state & (ABS_AUTOHIDE as usize)) != 0;
            ORIG_AUTOHIDE_BITS.store(if is_auto { 1 } else { 0 }, Ordering::Release);
        } else {
            AUTOHIDE_CAPTURED.store(false, Ordering::Release);
        }
    }
}

fn restore_autohide_if_captured() {
    if AUTOHIDE_CAPTURED.swap(false, Ordering::AcqRel) {
        let orig_on = ORIG_AUTOHIDE_BITS.load(Ordering::Acquire) != 0;
        LAST_APPLIED_AUTOHIDE.store(0, Ordering::Release);
        set_appbar_autohide(orig_on);
        LAST_APPLIED_AUTOHIDE.store(0, Ordering::Release);
    }
}

struct EnumMaxCtx {
    primary_mon: isize,
    own_hwnd: isize,
    desktop: isize,
    shell: isize,
    found_maximized: bool,
}

unsafe extern "system" fn enum_maximized_cb(hwnd: HWND, lparam: LPARAM) -> i32 {
    let ctx = unsafe { &mut *(lparam as *mut EnumMaxCtx) };
    if ctx.found_maximized || hwnd.is_null() {
        return 0;
    }
    let raw = hwnd as isize;
    if raw == ctx.own_hwnd || raw == ctx.desktop || raw == ctx.shell {
        return 1;
    }
    unsafe {
        if IsWindowVisible(hwnd) == 0 || IsIconic(hwnd) != 0 || IsZoomed(hwnd) == 0 {
            return 1;
        }
        let ex_style = GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32;
        if (ex_style & WS_EX_TOOLWINDOW) != 0 {
            return 1;
        }
        let mut cloaked: u32 = 0;
        let _ = DwmGetWindowAttribute(
            hwnd,
            DWMWA_CLOAKED as u32,
            (&raw mut cloaked).cast::<c_void>(),
            size_of::<u32>() as u32,
        );
        if cloaked != 0 {
            return 1;
        }

        let mut class_buf = [0u16; 64];
        let len = GetClassNameW(hwnd, class_buf.as_mut_ptr(), class_buf.len() as i32);
        if len > 0 {
            let name = String::from_utf16_lossy(&class_buf[..len as usize]);
            if matches!(
                name.as_str(),
                "Progman"
                    | "WorkerW"
                    | "Shell_TrayWnd"
                    | "Shell_SecondaryTrayWnd"
                    | "NotifyIconOverflowWindow"
            ) {
                return 1;
            }
        }

        let hmon = MonitorFromWindow(hwnd, MONITOR_DEFAULTTOPRIMARY);
        if (hmon as isize) == ctx.primary_mon {
            ctx.found_maximized = true;
            return 0;
        }
    }
    1
}

/// Checks if any visible, non-minimized, non-cloaked top-level window on the primary
/// monitor is currently maximized (`IsZoomed(hwnd) != 0`).
pub fn is_any_window_maximized_on_primary() -> bool {
    let primary_mon = unsafe {
        MonitorFromPoint(
            windows_sys::Win32::Foundation::POINT { x: 0, y: 0 },
            MONITOR_DEFAULTTOPRIMARY,
        ) as isize
    };
    let mut ctx = EnumMaxCtx {
        primary_mon,
        own_hwnd: NOTCH_HWND_CACHE.load(Ordering::Acquire),
        desktop: unsafe { GetDesktopWindow() as isize },
        shell: unsafe { GetShellWindow() as isize },
        found_maximized: false,
    };
    unsafe {
        let _ = EnumWindows(Some(enum_maximized_cb), (&raw mut ctx) as LPARAM);
    }
    ctx.found_maximized
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
#[repr(u32)]
pub enum TaskbarStyle {
    #[default]
    Default = 0,
    Clear = 1,
    Blur = 2,
    Acrylic = 3,
}

impl TaskbarStyle {
    pub fn from_slug(s: &str) -> Self {
        if s.eq_ignore_ascii_case("clear") {
            Self::Clear
        } else if s.eq_ignore_ascii_case("blur") {
            Self::Blur
        } else if s.eq_ignore_ascii_case("acrylic") {
            Self::Acrylic
        } else {
            Self::Default
        }
    }

    pub fn as_mode(self) -> u32 {
        match self {
            Self::Default => MODE_DEFAULT,
            Self::Clear => MODE_CLEAR,
            Self::Blur => MODE_BLUR,
            Self::Acrylic => MODE_ACRYLIC,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TaskbarSettings {
    pub autohide_maximized: bool,
    pub style: TaskbarStyle,
    pub opacity_pct: f32,
}

impl Default for TaskbarSettings {
    fn default() -> Self {
        Self {
            autohide_maximized: false,
            style: TaskbarStyle::Default,
            opacity_pct: 55.0,
        }
    }
}

pub struct TaskbarController {
    last_maximized: Option<bool>,
    last_effective_style: Option<TaskbarStyle>,
    last_opacity_bits: u32,
    last_inject_attempt: Option<Instant>,
    last_rescan_attempt: Option<Instant>,
    last_seen_explorer_pid: u32,
    fast_poll_until: Instant,
}

impl TaskbarController {
    pub fn new() -> Self {
        Self {
            last_maximized: None,
            last_effective_style: None,
            last_opacity_bits: 55.0_f32.to_bits(),
            last_inject_attempt: None,
            last_rescan_attempt: None,
            last_seen_explorer_pid: 0,
            fast_poll_until: Instant::now() + BOOTSTRAP_WINDOW,
        }
    }

    /// Evaluates whether the taskbar monitor timer needs to run.
    /// Returns `false` (0% CPU) when auto-hide is OFF and style is `Default`.
    pub fn is_active(settings: &TaskbarSettings) -> bool {
        settings.autohide_maximized || settings.style != TaskbarStyle::Default
    }

    /// Clears retry backoff so a fresh user selection in Settings re-tries attach if needed.
    pub fn reset_inject_backoff(&mut self) {
        INJECT_FAILED_PID.store(0, Ordering::Release);
        INJECT_ATTEMPTS_FOR_PID.store(0, Ordering::Release);
        self.last_inject_attempt = None;
        self.last_rescan_attempt = None;
    }

    /// Called on settings change, resume/unlock, display change, or every ~250ms strictly while active.
    pub fn tick(&mut self, settings: &TaskbarSettings, force_reapply: bool) {
        // Never send ABM_SETSTATE or reactivate/re-apply taskbar chrome while a fullscreen game is foreground.
        if !force_reapply && crate::win32::is_foreground_fullscreen_cached() {
            return;
        }

        // Keep startup bootstrap thread aligned with the latest user choice.
        {
            let mut guard = BOOTSTRAP_DESIRED.lock().unwrap_or_else(|e| e.into_inner());
            *guard = Some((settings.style.as_mode(), settings.opacity_pct));
        }

        // 1) Auto-hide taskbar when maximized
        if !settings.autohide_maximized {
            if AUTOHIDE_CAPTURED.load(Ordering::Acquire) {
                restore_autohide_if_captured();
            }
            self.last_maximized = None;
        } else {
            ensure_autohide_captured();
            let is_max = is_any_window_maximized_on_primary();
            if force_reapply || self.last_maximized != Some(is_max) {
                set_appbar_autohide(is_max);
            }
            self.last_maximized = Some(is_max);
        }

        // 2) XAML Diagnostics TAP + SetWindowCompositionAttribute (reuses live TAP across restarts)
        let eff_style = settings.style;
        let opacity_bits = settings.opacity_pct.to_bits();
        let style_changed = force_reapply
            || self.last_effective_style != Some(eff_style)
            || self.last_opacity_bits != opacity_bits;

        if settings.style == TaskbarStyle::Default {
            BOOTSTRAP_CANCEL.store(true, Ordering::Release);
            if !IPC_STATE_VIEW.load(Ordering::Acquire).is_null() {
                write_tap_mode_with_options(MODE_DEFAULT, false, false);
            }
            if style_changed {
                apply_taskbar_accent(TaskbarStyle::Default, settings.opacity_pct);
                set_status_note("");
            }
            self.last_effective_style = Some(TaskbarStyle::Default);
            self.last_opacity_bits = opacity_bits;
            return;
        }

        if force_reapply {
            self.reset_inject_backoff();
        }

        let tray_hwnd = get_primary_tray_hwnd();
        if tray_hwnd.is_null() {
            return;
        }
        let mut explorer_pid: u32 = 0;
        unsafe {
            GetWindowThreadProcessId(tray_hwnd, &mut explorer_pid);
        }
        if explorer_pid == 0 {
            return;
        }

        let explorer_restarted =
            self.last_seen_explorer_pid != 0 && self.last_seen_explorer_pid != explorer_pid;
        if explorer_restarted {
            INJECTED_EXPLORER_PID.store(0, Ordering::Release);
            self.reset_inject_backoff();
            self.fast_poll_until = Instant::now() + BOOTSTRAP_WINDOW;
        }
        self.last_seen_explorer_pid = explorer_pid;

        // If the dedicated startup bootstrap thread is already handling this PID, just avoid
        // racing with it (except on explicit user style changes).
        if BOOTSTRAP_ACTIVE.load(Ordering::Acquire) && !force_reapply {
            self.last_effective_style = Some(eff_style);
            self.last_opacity_bits = opacity_bits;
            return;
        }

        let tap_live = is_live_tap_attached_for_explorer(explorer_pid);
        if tap_live {
            let (_, _, matched, applied, last_hr) = read_tap_telemetry();
            INJECTED_EXPLORER_PID.store(explorer_pid, Ordering::Release);
            if style_changed || applied != eff_style.as_mode() {
                let _ = reconnect_to_live_tap(eff_style.as_mode());
                apply_taskbar_accent(eff_style, settings.opacity_pct);
            } else if matched == 0 || last_hr == E_UNEXPECTED {
                let can_rescan = self
                    .last_rescan_attempt
                    .map(|t| t.elapsed() >= Duration::from_millis(2000))
                    .unwrap_or(true);
                if can_rescan {
                    self.last_rescan_attempt = Some(Instant::now());
                    request_tap_rescan();
                }
            }
        } else {
            // Apply immediate WCA pass while TAP attaches in parallel.
            if style_changed || explorer_restarted {
                apply_taskbar_accent(eff_style, settings.opacity_pct);
            }
            let failed_for_this_pid = INJECT_FAILED_PID.load(Ordering::Acquire) == explorer_pid;
            let cooldown = if Instant::now() < self.fast_poll_until {
                BOOTSTRAP_POLL_INTERVAL
            } else {
                Duration::from_millis(2000)
            };
            let cooldown_elapsed = self
                .last_inject_attempt
                .map(|t| t.elapsed() >= cooldown)
                .unwrap_or(true);
            let xaml_ready = is_taskbar_xaml_ready(tray_hwnd)
                || Instant::now() >= self.fast_poll_until
                || force_reapply;
            if xaml_ready
                && !failed_for_this_pid
                && !INJECT_IN_FLIGHT.load(Ordering::Acquire)
                && cooldown_elapsed
            {
                self.last_inject_attempt = Some(Instant::now());
                spawn_tap_injection(explorer_pid, eff_style.as_mode(), settings.opacity_pct);
            }
        }

        self.last_effective_style = Some(eff_style);
        self.last_opacity_bits = opacity_bits;
    }

    pub fn restore_all(&mut self) {
        self.last_maximized = None;
        self.last_effective_style = None;
        emergency_restore();
        // Give the in-process TAP DLL a brief moment to apply Opacity = 1.0 cleanly before exit
        let start = Instant::now();
        while start.elapsed() < Duration::from_millis(120) {
            let (alive, _, _, applied, _) = read_tap_telemetry();
            if !alive || applied == MODE_DEFAULT {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    }
}

/// Panic-safe & shutdown-safe lock-free taskbar restore.
/// Signals the TAP DLL to restore XAML `Opacity = 1.0`, clears `SetWindowCompositionAttribute`,
/// and restores the original `SHAppBarMessage` auto-hide state.
pub fn emergency_restore() {
    BOOTSTRAP_CANCEL.store(true, Ordering::Release);
    if !IPC_STATE_VIEW.load(Ordering::Acquire).is_null() {
        write_tap_mode_with_options(MODE_DEFAULT, false, false);
    }
    restore_autohide_if_captured();
    reset_taskbar_accent_to_default();
}

/// Installs a chained panic hook so even an unexpected panic restores the taskbar cleanly.
pub fn install_panic_restore_hook() {
    let prev = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        emergency_restore();
        prev(info);
    }));
}

// =========================================================================
// Classic Windows 11 Context Menu Tweak (HKCU CLSID InprocServer32)
// =========================================================================

const CLASSIC_MENU_CLSID_KEYS: &[&str] = &[
    "Software\\Classes\\CLSID\\{86ca1aa0-34aa-4e8b-a509-50c905bae2a2}",
    "Software\\Classes\\CLSID\\{51668040-5e31-4023-bbe3-149163bd80f1}",
];
const CLASSIC_MENU_INPROC_KEYS: &[&str] = &[
    "Software\\Classes\\CLSID\\{86ca1aa0-34aa-4e8b-a509-50c905bae2a2}\\InprocServer32",
    "Software\\Classes\\CLSID\\{51668040-5e31-4023-bbe3-149163bd80f1}\\InprocServer32",
];

fn is_classic_inproc_key_set(subkey_str: &str) -> bool {
    let subkey = to_wide_null(subkey_str);
    let empty_name = to_wide_null("");
    unsafe {
        let mut hkey: HKEY = null_mut();
        if RegOpenKeyExW(HKEY_CURRENT_USER, subkey.as_ptr(), 0, KEY_READ, &mut hkey) != 0 {
            return false;
        }
        let mut val_type: u32 = 0;
        let mut cb_data: u32 = 0;
        let err = RegQueryValueExW(
            hkey,
            empty_name.as_ptr(),
            null(),
            &mut val_type,
            null_mut(),
            &mut cb_data,
        );
        let _ = RegCloseKey(hkey);
        err == 0 && val_type == REG_SZ
    }
}

pub fn is_classic_context_menu_enabled() -> bool {
    CLASSIC_MENU_INPROC_KEYS
        .iter()
        .all(|k| is_classic_inproc_key_set(k))
}

pub fn set_classic_context_menu_enabled(enable: bool) -> bool {
    if enable {
        let empty_name = to_wide_null("");
        let empty_val = to_wide_null("");
        let mut all_ok = true;
        for key_str in CLASSIC_MENU_INPROC_KEYS {
            let subkey = to_wide_null(key_str);
            let ok = unsafe {
                let mut hkey: HKEY = null_mut();
                let mut disp: u32 = 0;
                if RegCreateKeyExW(
                    HKEY_CURRENT_USER,
                    subkey.as_ptr(),
                    0,
                    null(),
                    0,
                    KEY_WRITE,
                    null(),
                    &mut hkey,
                    &mut disp,
                ) != 0
                {
                    false
                } else {
                    let err = RegSetValueExW(
                        hkey,
                        empty_name.as_ptr(),
                        0,
                        REG_SZ,
                        empty_val.as_ptr().cast::<u8>(),
                        (empty_val.len() * size_of::<u16>()) as u32,
                    );
                    let _ = RegCloseKey(hkey);
                    err == 0
                }
            };
            all_ok &= ok;
        }
        all_ok
    } else {
        let mut all_ok = true;
        for clsid_str in CLASSIC_MENU_CLSID_KEYS {
            let clsid = to_wide_null(clsid_str);
            let ok = unsafe {
                let err = RegDeleteTreeW(HKEY_CURRENT_USER, clsid.as_ptr());
                err == 0 || err == 2
            };
            all_ok &= ok;
        }
        all_ok
    }
}

/// Explicitly restarts `explorer.exe` on a background thread (ONLY when user clicks the button).
pub fn restart_explorer() {
    std::thread::spawn(|| {
        let _ = Command::new("taskkill")
            .args(["/F", "/IM", "explorer.exe"])
            .creation_flags(CREATE_NO_WINDOW)
            .status();
        std::thread::sleep(std::time::Duration::from_millis(450));
        let _ = Command::new("explorer.exe")
            .creation_flags(CREATE_NO_WINDOW)
            .spawn();
    });
}
