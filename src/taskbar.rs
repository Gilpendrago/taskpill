use core::ffi::c_void;
use core::mem::{size_of, transmute, zeroed};
use core::ptr::{null, null_mut};
use core::sync::atomic::{AtomicBool, AtomicIsize, AtomicU8, Ordering};
use std::os::windows::process::CommandExt;
use std::process::Command;
use std::sync::OnceLock;

use windows_sys::Win32::Foundation::{HWND, LPARAM};
use windows_sys::Win32::Graphics::Dwm::{DWMWA_CLOAKED, DwmGetWindowAttribute};
use windows_sys::Win32::Graphics::Gdi::{
    MONITOR_DEFAULTTOPRIMARY, MonitorFromPoint, MonitorFromWindow,
};
use windows_sys::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
use windows_sys::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, KEY_READ, KEY_WRITE, REG_SZ, RegCloseKey, RegCreateKeyExW,
    RegDeleteTreeW, RegOpenKeyExW, RegQueryValueExW, RegSetValueExW,
};
use windows_sys::Win32::UI::Shell::{
    ABM_GETSTATE, ABM_SETSTATE, ABS_AUTOHIDE, APPBARDATA, SHAppBarMessage,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    EnumWindows, FindWindowExW, FindWindowW, GWL_EXSTYLE, GetClassNameW, GetDesktopWindow,
    GetShellWindow, GetWindowLongPtrW, IsIconic, IsWindowVisible, IsZoomed, WS_EX_TOOLWINDOW,
};

const CREATE_NO_WINDOW: u32 = 0x0800_0000;

const WCA_ACCENT_POLICY: u32 = 19;
const ACCENT_DISABLED: u32 = 0;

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

fn to_wide_null(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(core::iter::once(0)).collect()
}

/// Lock-free global restore state so `std::panic::set_hook` and shutdown can ALWAYS
/// safely restore the taskbar's original auto-hide state even if a mutex elsewhere is poisoned.
static AUTOHIDE_CAPTURED: AtomicBool = AtomicBool::new(false);
static ORIG_AUTOHIDE_BITS: AtomicU8 = AtomicU8::new(0);
static LAST_APPLIED_AUTOHIDE: AtomicU8 = AtomicU8::new(0); // 0=unknown, 1=off, 2=on
static NOTCH_HWND_CACHE: AtomicIsize = AtomicIsize::new(0);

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

/// Leaves `Shell_TrayWnd` and secondary taskbars cleanly at native Windows 11 styling
/// (`ACCENT_DISABLED`). Called only on startup/exit so any prior accent override is cleared.
pub fn reset_taskbar_accent_to_default() {
    let Some(f) = set_wca_fn() else {
        return;
    };
    let policy = AccentPolicy {
        accent_state: ACCENT_DISABLED,
        accent_flags: 0,
        gradient_color: 0,
        animation_id: 0,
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
pub struct TaskbarSettings {
    pub autohide_maximized: bool,
}

pub struct TaskbarController {
    last_maximized: Option<bool>,
}

impl TaskbarController {
    pub fn new() -> Self {
        Self {
            last_maximized: None,
        }
    }

    /// Evaluates whether the taskbar monitor timer needs to run.
    /// Returns `false` (0% CPU) when `autohide_maximized` is OFF.
    pub fn is_active(settings: &TaskbarSettings) -> bool {
        settings.autohide_maximized
    }

    /// Called on settings change, resume/unlock, or every ~250ms strictly while active.
    pub fn tick(&mut self, settings: &TaskbarSettings, force_reapply: bool) {
        if !settings.autohide_maximized {
            if AUTOHIDE_CAPTURED.load(Ordering::Acquire) {
                restore_autohide_if_captured();
            }
            self.last_maximized = None;
            return;
        }

        ensure_autohide_captured();
        let is_max = is_any_window_maximized_on_primary();
        if force_reapply || self.last_maximized != Some(is_max) {
            set_appbar_autohide(is_max);
        }
        self.last_maximized = Some(is_max);
    }

    pub fn restore_all(&mut self) {
        self.last_maximized = None;
        emergency_restore();
    }
}

/// Panic-safe & shutdown-safe lock-free taskbar restore.
/// Clears any stale accent override and restores the original `SHAppBarMessage` auto-hide state.
pub fn emergency_restore() {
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

const CLASSIC_MENU_CLSID_KEY: &str =
    "Software\\Classes\\CLSID\\{86ca1aa0-34aa-4e8b-a509-50c905bae2a2}";
const CLASSIC_MENU_INPROC_KEY: &str =
    "Software\\Classes\\CLSID\\{86ca1aa0-34aa-4e8b-a509-50c905bae2a2}\\InprocServer32";

pub fn is_classic_context_menu_enabled() -> bool {
    let subkey = to_wide_null(CLASSIC_MENU_INPROC_KEY);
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

pub fn set_classic_context_menu_enabled(enable: bool) -> bool {
    if enable {
        let subkey = to_wide_null(CLASSIC_MENU_INPROC_KEY);
        let empty_name = to_wide_null("");
        let empty_val = to_wide_null("");
        unsafe {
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
                return false;
            }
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
    } else {
        let clsid = to_wide_null(CLASSIC_MENU_CLSID_KEY);
        unsafe {
            let err = RegDeleteTreeW(HKEY_CURRENT_USER, clsid.as_ptr());
            err == 0 || err == 2
        }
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
