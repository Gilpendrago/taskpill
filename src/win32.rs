use core::ffi::c_void;
use core::mem::{size_of, transmute};
use core::ptr::{null, null_mut};
use core::sync::atomic::{AtomicBool, AtomicI32, AtomicIsize, AtomicU8, AtomicU64, Ordering};
use std::ffi::OsString;
use std::os::windows::ffi::OsStringExt;
use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};
use slint::winit_030::{WinitWindowAccessor, winit};
use windows_sys::Win32::Foundation::{
    CloseHandle, ERROR_ACCESS_DENIED, ERROR_ALREADY_EXISTS, ERROR_FILE_NOT_FOUND, ERROR_SUCCESS,
    GetLastError, HANDLE, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM,
};
use windows_sys::Win32::Graphics::Dwm::{
    DWMNCRP_DISABLED, DWMWA_BORDER_COLOR, DWMWA_COLOR_NONE, DWMWA_NCRENDERING_POLICY,
    DWMWA_TRANSITIONS_FORCEDISABLED, DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_DONOTROUND,
    DwmExtendFrameIntoClientArea, DwmSetWindowAttribute,
};
use windows_sys::Win32::Graphics::Gdi::{
    CreateRectRgn, CreateRoundRectRgn, DeleteObject, GetMonitorInfoW, MONITOR_DEFAULTTONEAREST,
    MONITOR_DEFAULTTONULL, MONITOR_DEFAULTTOPRIMARY, MONITORINFO, MonitorFromPoint,
    MonitorFromWindow, SetWindowRgn,
};
use windows_sys::Win32::Security::{
    GetTokenInformation, TOKEN_ELEVATION, TOKEN_QUERY, TokenElevation,
};
use windows_sys::Win32::System::DataExchange::{
    AddClipboardFormatListener, RemoveClipboardFormatListener,
};
use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress, LoadLibraryW};
use windows_sys::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, KEY_READ, KEY_SET_VALUE, REG_SZ, REG_VALUE_TYPE, RegCloseKey,
    RegDeleteValueW, RegOpenKeyExW, RegQueryValueExW, RegSetValueExW,
};
use windows_sys::Win32::System::Threading::{
    AttachThreadInput, CreateMutexW, GetCurrentProcess, GetCurrentThreadId, GetExitCodeProcess,
    OpenProcess, OpenProcessToken, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
    SetProcessWorkingSetSize,
};
use windows_sys::Win32::UI::Controls::MARGINS;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYEVENTF_EXTENDEDKEY,
    KEYEVENTF_KEYUP, SendInput, VK_CONTROL, VK_LBUTTON, VK_LSHIFT, VK_LWIN, VK_R, VK_RBUTTON, VK_V,
};
use windows_sys::Win32::UI::Shell::{
    DragAcceptFiles, DragFinish, DragQueryFileW, HDROP, QUNS_PRESENTATION_MODE,
    QUNS_RUNNING_D3D_FULL_SCREEN, QUERY_USER_NOTIFICATION_STATE, SHQueryUserNotificationState,
    ShellExecuteW,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CallWindowProcW, ChangeWindowMessageFilterEx, CreatePopupMenu, CreateWindowExW,
    DefWindowProcW, DestroyMenu, DestroyWindow, GA_ROOT, GWL_EXSTYLE, GWL_STYLE, GWLP_WNDPROC,
    GetAncestor, GetClassNameW, GetCursorPos, GetDesktopWindow, GetForegroundWindow,
    GetShellWindow, GetSystemMetrics, GetWindowLongPtrW, GetWindowRect, GetWindowThreadProcessId,
    HWND_TOPMOST, IsIconic, IsWindow, IsWindowVisible, MA_ACTIVATE, MA_NOACTIVATE, MF_SEPARATOR, MF_STRING, MSGFLT_ALLOW,
    PostMessageW,
    RegisterClassW, SM_CXICON, SM_CXSCREEN, SM_CXSMICON, SM_CYICON, SM_CYSMICON, SM_CYSCREEN,
    SPI_GETDESKWALLPAPER, SW_HIDE, SW_RESTORE,
    SW_SHOWNORMAL, SW_SHOWNOACTIVATE, SWP_FRAMECHANGED, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOREDRAW,
    SWP_NOSIZE, SWP_NOZORDER, SetForegroundWindow, SetWindowDisplayAffinity, SetWindowLongPtrW,
    SetWindowPos, ShowWindow, SystemParametersInfoW, TPM_NONOTIFY,
    TPM_RETURNCMD, TPM_RIGHTBUTTON, TrackPopupMenuEx, WM_CLIPBOARDUPDATE, WM_DROPFILES,
    WM_MOUSEACTIVATE, WM_NCACTIVATE, WM_NCPAINT, WM_NULL, WNDCLASSW, WNDPROC, WS_BORDER,
    WS_CAPTION, WS_CLIPCHILDREN, WS_CLIPSIBLINGS, WS_DLGFRAME, WS_EX_APPWINDOW, WS_EX_NOACTIVATE,
    WS_EX_TOOLWINDOW, WS_MAXIMIZEBOX, WS_MINIMIZEBOX, WS_POPUP, WS_SYSMENU, WS_THICKFRAME,
    WS_VISIBLE,
};
use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};

pub const WINDOW_W: f64 = 840.0;
pub const WINDOW_H: f64 = 460.0;

pub const COLLAPSED_PILL_W: f64 = 220.0;
pub const COLLAPSED_PILL_H: f64 = 36.0;
const COLLAPSED_CORNER_RADIUS: f64 = 18.0;
pub const WIDE_PILL_W: f64 = 348.0;
pub const WIDE_PILL_H: f64 = 46.0;
const WIDE_CORNER_RADIUS: f64 = 23.0;
pub const EXPANDED_CARD_W: f64 = 820.0;
pub const EXPANDED_CARD_H: f64 = 440.0;
const EXPANDED_CORNER_RADIUS: f64 = 28.0;

const COLLAPSED_HITBOX_PAD: f64 = 6.0;
const EXPANDED_HITBOX_PAD: f64 = 10.0;
const MAGNETIC_SNAP_LOGICAL: f64 = 24.0;

/// Window top offset in logical pixels; combined with the card's 4px inner top
/// padding this places the notch ~8px below the top edge of the monitor.
const WINDOW_TOP_MARGIN_LOGICAL: f64 = 4.0;
pub const CARD_INNER_TOP_LOGICAL: f64 = 4.0;

#[derive(Clone, Copy, Debug)]
pub struct ScreenRect {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

impl ScreenRect {
    pub fn contains(&self, x: i32, y: i32) -> bool {
        x >= self.left && x <= self.right && y >= self.top && y <= self.bottom
    }
}

fn extract_hwnd(winit_win: &winit::window::Window) -> Option<HWND> {
    let handle = winit_win.window_handle().ok()?;
    match handle.as_raw() {
        RawWindowHandle::Win32(win32) => Some(win32.hwnd.get() as HWND),
        _ => None,
    }
}

fn work_area_at_point(x: i32, y: i32, default_to_primary: bool) -> RECT {
    let flags = if default_to_primary {
        MONITOR_DEFAULTTOPRIMARY
    } else {
        MONITOR_DEFAULTTONEAREST
    };
    let hmon = unsafe { MonitorFromPoint(POINT { x, y }, flags) };
    if !hmon.is_null() {
        let mut info: MONITORINFO = unsafe { std::mem::zeroed() };
        info.cbSize = std::mem::size_of::<MONITORINFO>() as u32;
        if unsafe { GetMonitorInfoW(hmon, &mut info) } != 0 {
            return info.rcWork;
        }
    }
    RECT {
        left: 0,
        top: 0,
        right: unsafe { GetSystemMetrics(SM_CXSCREEN) },
        bottom: unsafe { GetSystemMetrics(SM_CYSCREEN) },
    }
}

fn primary_anchor_geometry(winit_win: &winit::window::Window) -> (i32, i32, f64) {
    let (mon_x, mon_w, scale) = match winit_win.primary_monitor() {
        Some(mon) => (mon.position().x, mon.size().width as i32, mon.scale_factor()),
        None => (0, unsafe { GetSystemMetrics(SM_CXSCREEN) }, winit_win.scale_factor()),
    };
    let work = work_area_at_point(mon_x + mon_w / 2, 0, true);
    let default_x = mon_x + mon_w / 2;
    let default_y = work.top + (WINDOW_TOP_MARGIN_LOGICAL * scale).round() as i32;
    (default_x, default_y, scale)
}

/// Returns the default top-center `(anchor_x, anchor_y)` in physical pixels.
pub fn default_anchor(window: &slint::Window) -> (i32, i32) {
    window
        .with_winit_window(|winit_win| {
            let (dx, dy, _) = primary_anchor_geometry(winit_win);
            (dx, dy)
        })
        .unwrap_or((960, 4))
}

/// Converts an internal center-top anchor `(anchor_x, anchor_y)` to the physical
/// top-left corner `(px_x, px_y)` of the constant `840x460` OS window.
pub fn anchor_to_window_top_left(
    window: &slint::Window,
    anchor_x: i32,
    anchor_y: i32,
) -> (i32, i32) {
    window
        .with_winit_window(|winit_win| {
            let scale = winit_win.scale_factor();
            let px_w = (WINDOW_W * scale).round() as i32;
            (anchor_x - px_w / 2, anchor_y)
        })
        .unwrap_or((anchor_x - (WINDOW_W as i32) / 2, anchor_y))
}

/// Validates saved physical top-left `(saved_x, saved_y)` window coordinates against
/// active monitor bounds (`MonitorFromPoint` + `GetMonitorInfoW` `rcMonitor` / `rcWork`).
/// Returns a safe `(anchor_x, anchor_y)` — snapping back to primary monitor top-center
/// if the saved position is off-screen (e.g. external monitor unplugged or DPI changed).
pub fn resolve_saved_anchor(window: &slint::Window, saved_x: i32, saved_y: i32) -> (i32, i32) {
    window
        .with_winit_window(|winit_win| {
            let (default_x, default_y, _) = primary_anchor_geometry(winit_win);
            let scale = winit_win.scale_factor();
            let px_w = (WINDOW_W * scale).round() as i32;
            let anchor_x = saved_x.saturating_add(px_w / 2);
            let anchor_y = saved_y;

            let pill_w = (COLLAPSED_PILL_W * scale).round() as i32;
            let pill_h = (COLLAPSED_PILL_H * scale).round() as i32;
            let pill_left = anchor_x - pill_w / 2;
            let pill_right = pill_left + pill_w;
            let pill_top = anchor_y + (CARD_INNER_TOP_LOGICAL * scale).round() as i32;
            let pill_bottom = pill_top + pill_h;
            let pill_center = POINT {
                x: anchor_x,
                y: pill_top + pill_h / 2,
            };

            let hmon = unsafe { MonitorFromPoint(pill_center, MONITOR_DEFAULTTONULL) };
            if hmon.is_null() {
                return (default_x, default_y);
            }

            let mut info: MONITORINFO = unsafe { std::mem::zeroed() };
            info.cbSize = size_of::<MONITORINFO>() as u32;
            if unsafe { GetMonitorInfoW(hmon, &mut info) } == 0 {
                return (default_x, default_y);
            }

            let mon = info.rcMonitor;
            let work = info.rcWork;
            let inside_monitor = pill_left >= mon.left
                && pill_right <= mon.right
                && pill_top >= mon.top
                && pill_bottom <= mon.bottom;
            let inside_work = pill_left >= work.left
                && pill_right <= work.right
                && pill_top >= work.top
                && pill_bottom <= work.bottom;

            if inside_monitor && inside_work {
                (anchor_x, anchor_y)
            } else {
                (default_x, default_y)
            }
        })
        .unwrap_or((960, 4))
}

/// Clamps `(raw_x, raw_y)` inside the nearest monitor's work-area bounds and
/// applies a gentle magnetic snap when within ~24px of top-center.
pub fn clamp_and_snap_anchor(window: &slint::Window, raw_x: i32, raw_y: i32) -> (i32, i32) {
    window
        .with_winit_window(|winit_win| {
            let (default_x, default_y, primary_scale) = primary_anchor_geometry(winit_win);
            let scale = winit_win.scale_factor();
            let work = work_area_at_point(raw_x, raw_y, false);

            let half_pill = ((COLLAPSED_PILL_W * 0.5 + 10.0) * scale).round() as i32;
            let pill_win_h = ((COLLAPSED_PILL_H + 12.0) * scale).round() as i32;

            let min_x = work.left + half_pill;
            let max_x = (work.right - half_pill).max(min_x);
            let min_y = work.top;
            let max_y = (work.bottom - pill_win_h).max(min_y);

            let clamped_x = raw_x.clamp(min_x, max_x);
            let clamped_y = raw_y.clamp(min_y, max_y);

            let snap_px = (MAGNETIC_SNAP_LOGICAL * primary_scale).round() as i32;
            if (clamped_x - default_x).abs() <= snap_px
                && (clamped_y - default_y).abs() <= snap_px
            {
                (default_x, default_y)
            } else {
                (clamped_x, clamped_y)
            }
        })
        .unwrap_or((raw_x, raw_y))
}

static PREV_WNDPROC: AtomicIsize = AtomicIsize::new(0);
static FOCUS_HANDOFF_ACTIVE: AtomicBool = AtomicBool::new(false);
static DRAG_ACTIVE: AtomicBool = AtomicBool::new(false);
static DRAG_RELEASED_SIGNAL: AtomicBool = AtomicBool::new(false);
static CLIPBOARD_DIRTY: AtomicBool = AtomicBool::new(false);
static CLIPBOARD_LISTENER_HWND: AtomicIsize = AtomicIsize::new(0);
static WTS_LISTENER_HWND: AtomicIsize = AtomicIsize::new(0);
static POWER_NOTIFY_HANDLE: AtomicIsize = AtomicIsize::new(0);
static MENU_HELPER_HWND: AtomicIsize = AtomicIsize::new(0);
static HOTKEY_OVERLAY_DIRTY: AtomicBool = AtomicBool::new(false);
static HOTKEY_HUD_DIRTY: AtomicBool = AtomicBool::new(false);
static HUD_PREV_WNDPROC: AtomicIsize = AtomicIsize::new(0);
static CONTEXT_MENU_DIRTY: AtomicBool = AtomicBool::new(false);
static CONTEXT_MENU_X: AtomicI32 = AtomicI32::new(0);
static CONTEXT_MENU_Y: AtomicI32 = AtomicI32::new(0);
static COLLAPSED_SCROLL_INTERCEPT: AtomicBool = AtomicBool::new(false);
static PILL_RECT_LEFT: AtomicI32 = AtomicI32::new(0);
static PILL_RECT_TOP: AtomicI32 = AtomicI32::new(0);
static PILL_RECT_RIGHT: AtomicI32 = AtomicI32::new(0);
static PILL_RECT_BOTTOM: AtomicI32 = AtomicI32::new(0);
static PILL_WHEEL_ACCUM: AtomicI32 = AtomicI32::new(0);
static PILL_WHEEL_STEPS: AtomicI32 = AtomicI32::new(0);
static LAST_PILL_SCROLL_MS: AtomicU64 = AtomicU64::new(0);
static LAST_WIN32_SCROLL_MS: AtomicU64 = AtomicU64::new(0);
static EXPANDED_CORNER_RADIUS_TENTHS: AtomicI32 = AtomicI32::new(280); // 28.0px * 10
static SHELF_DIRTY: AtomicBool = AtomicBool::new(false);
static POWER_DIRTY: AtomicBool = AtomicBool::new(false);
static POWER_SAVING_NOTIFY_STATE: AtomicU8 = AtomicU8::new(0); // 0 = unknown, 1 = OFF, 2 = ON
static SESSION_LOCKED_DIRTY: AtomicBool = AtomicBool::new(false);
static WAKE_RECOVERY_DIRTY: AtomicBool = AtomicBool::new(false);
static DISPLAY_CHANGE_DIRTY: AtomicBool = AtomicBool::new(false);
static FOREGROUND_FULLSCREEN: AtomicBool = AtomicBool::new(false);

pub fn set_foreground_fullscreen_cached(active: bool) {
    FOREGROUND_FULLSCREEN.store(active, Ordering::Release);
}

pub fn is_foreground_fullscreen_cached() -> bool {
    FOREGROUND_FULLSCREEN.load(Ordering::Acquire)
}

pub fn primary_monitor_rect() -> (i32, i32, i32, i32) {
    unsafe {
        (
            0,
            0,
            GetSystemMetrics(SM_CXSCREEN).max(1),
            GetSystemMetrics(SM_CYSCREEN).max(1),
        )
    }
}

/// Reads the current desktop wallpaper file path via `SystemParametersInfoW(SPI_GETDESKWALLPAPER)`.
pub fn get_wallpaper_path() -> Option<String> {
    let mut buf = vec![0u16; 520];
    let ok = unsafe {
        SystemParametersInfoW(
            SPI_GETDESKWALLPAPER,
            buf.len() as u32,
            buf.as_mut_ptr().cast::<c_void>(),
            0,
        )
    };
    if ok == 0 {
        return None;
    }
    let nul = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    if nul == 0 {
        return None;
    }
    let path = String::from_utf16_lossy(&buf[..nul]);
    let trimmed = path.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_string())
}
static DROPPED_PATHS: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());

#[repr(C)]
#[derive(Clone, Copy, PartialEq, Eq)]
struct WinGuid {
    data1: u32,
    data2: u16,
    data3: u16,
    data4: [u8; 8],
}

#[repr(C)]
struct PowerBroadcastSetting {
    power_setting: WinGuid,
    data_length: u32,
    data: [u8; 4],
}

// {E00958C0-C213-4ACE-AC77-FECCED2EEEA5}
const GUID_POWER_SAVING_STATUS: WinGuid = WinGuid {
    data1: 0xE009_58C0,
    data2: 0xC213,
    data3: 0x4ACE,
    data4: [0xAC, 0x77, 0xFE, 0xCC, 0xED, 0x2E, 0xEE, 0xA5],
};

const WDA_NONE: u32 = 0x0000_0000;
const WDA_EXCLUDEFROMCAPTURE: u32 = 0x0000_0011;

/// Cached display-affinity state (`0 = unknown, 1 = WDA_NONE, 2 = WDA_EXCLUDEFROMCAPTURE`).
static EXCLUDE_CAPTURE_CACHE: AtomicU8 = AtomicU8::new(0);

/// Excludes or includes `hwnd` in Windows screen capture / GDI `GetDC(0)` reads.
/// Used strictly when `theme == "glass"` so live Liquid Glass can sample behind the notch
/// without capturing itself, while all other themes remain 100% capturable in screenshots.
pub fn set_hwnd_exclude_from_capture(hwnd: HWND, exclude: bool) {
    if hwnd.is_null() {
        return;
    }
    let affinity = if exclude {
        WDA_EXCLUDEFROMCAPTURE
    } else {
        WDA_NONE
    };
    let ok = unsafe { SetWindowDisplayAffinity(hwnd, affinity) };
    if ok != 0 {
        EXCLUDE_CAPTURE_CACHE.store(if exclude { 2 } else { 1 }, Ordering::Relaxed);
    }
}

/// Cached wrapper around `SetWindowDisplayAffinity` for `slint::Window`.
pub fn set_exclude_from_capture(window: &slint::Window, exclude: bool) {
    let target = if exclude { 2 } else { 1 };
    if EXCLUDE_CAPTURE_CACHE.load(Ordering::Relaxed) == target {
        return;
    }
    window.with_winit_window(|winit_win| {
        if let Some(hwnd) = extract_hwnd(winit_win) {
            set_hwnd_exclude_from_capture(hwnd, exclude);
        }
    });
}

/// Forces `SetWindowDisplayAffinity` regardless of cached state.
pub fn force_exclude_from_capture(window: &slint::Window, exclude: bool) {
    EXCLUDE_CAPTURE_CACHE.store(0, Ordering::Relaxed);
    set_exclude_from_capture(window, exclude);
}

/// Returns the current physical screen rectangle `(left, top, width, height)` for a
/// centered card/pill of logical dimensions `(logical_w, logical_h)` inside the `840x460` HWND.
pub fn card_screen_rect_for_logical_size(
    window: &slint::Window,
    logical_w: f64,
    logical_h: f64,
) -> Option<(i32, i32, i32, i32)> {
    window
        .with_winit_window(|winit_win| {
            let hwnd = extract_hwnd(winit_win)?;
            let scale = winit_win.scale_factor();
            let mut wr = RECT {
                left: 0,
                top: 0,
                right: 0,
                bottom: 0,
            };
            if unsafe { GetWindowRect(hwnd, &mut wr) } == 0 {
                return None;
            }
            let pad_x = ((WINDOW_W - logical_w) * 0.5 * scale).round() as i32;
            let pad_top = (CARD_INNER_TOP_LOGICAL * scale).round() as i32;
            let card_w = (logical_w * scale).round().max(1.0) as i32;
            let card_h = (logical_h * scale).round().max(1.0) as i32;
            Some((wr.left + pad_x, wr.top + pad_top, card_w, card_h))
        })
        .flatten()
}

type WtsRegisterSessionNotificationFn = unsafe extern "system" fn(HWND, u32) -> i32;
type WtsUnRegisterSessionNotificationFn = unsafe extern "system" fn(HWND) -> i32;
type RegisterPowerSettingNotificationFn =
    unsafe extern "system" fn(HANDLE, *const WinGuid, u32) -> HANDLE;
type UnregisterPowerSettingNotificationFn = unsafe extern "system" fn(HANDLE) -> i32;
type SetPreferredAppModeFn = unsafe extern "system" fn(i32) -> i32;
type FlushMenuThemesFn = unsafe extern "system" fn();

struct WtsApiFns {
    register: Option<WtsRegisterSessionNotificationFn>,
    unregister: Option<WtsUnRegisterSessionNotificationFn>,
}

struct PowerNotifyFns {
    register: Option<RegisterPowerSettingNotificationFn>,
    unregister: Option<UnregisterPowerSettingNotificationFn>,
}

fn wts_api() -> &'static WtsApiFns {
    static FNS: OnceLock<WtsApiFns> = OnceLock::new();
    FNS.get_or_init(|| unsafe {
        const WTSAPI32: [u16; 13] = [
            b'w' as u16, b't' as u16, b's' as u16, b'a' as u16, b'p' as u16, b'i' as u16,
            b'3' as u16, b'2' as u16, b'.' as u16, b'd' as u16, b'l' as u16, b'l' as u16, 0,
        ];
        let module = LoadLibraryW(WTSAPI32.as_ptr());
        if module.is_null() {
            return WtsApiFns {
                register: None,
                unregister: None,
            };
        }
        let register = GetProcAddress(module, c"WTSRegisterSessionNotification".as_ptr().cast())
            .map(|p| transmute::<_, WtsRegisterSessionNotificationFn>(p));
        let unregister =
            GetProcAddress(module, c"WTSUnRegisterSessionNotification".as_ptr().cast())
                .map(|p| transmute::<_, WtsUnRegisterSessionNotificationFn>(p));
        WtsApiFns {
            register,
            unregister,
        }
    })
}

fn power_notify_api() -> &'static PowerNotifyFns {
    static FNS: OnceLock<PowerNotifyFns> = OnceLock::new();
    FNS.get_or_init(|| unsafe {
        const USER32: [u16; 11] = [
            b'u' as u16, b's' as u16, b'e' as u16, b'r' as u16, b'3' as u16, b'2' as u16,
            b'.' as u16, b'd' as u16, b'l' as u16, b'l' as u16, 0,
        ];
        let module = LoadLibraryW(USER32.as_ptr());
        if module.is_null() {
            return PowerNotifyFns {
                register: None,
                unregister: None,
            };
        }
        let register = GetProcAddress(module, c"RegisterPowerSettingNotification".as_ptr().cast())
            .map(|p| transmute::<_, RegisterPowerSettingNotificationFn>(p));
        let unregister =
            GetProcAddress(module, c"UnregisterPowerSettingNotification".as_ptr().cast())
                .map(|p| transmute::<_, UnregisterPowerSettingNotificationFn>(p));
        PowerNotifyFns {
            register,
            unregister,
        }
    })
}

/// Enables Windows 10/11 dark-mode native popup menus via `uxtheme.dll` ordinals 135 & 136.
/// Safely ignored if unavailable.
pub fn enable_dark_mode_menus() {
    static INIT: OnceLock<()> = OnceLock::new();
    INIT.get_or_init(|| unsafe {
        const UXTHEME: [u16; 12] = [
            b'u' as u16, b'x' as u16, b't' as u16, b'h' as u16, b'e' as u16, b'm' as u16,
            b'e' as u16, b'.' as u16, b'd' as u16, b'l' as u16, b'l' as u16, 0,
        ];
        let module = LoadLibraryW(UXTHEME.as_ptr());
        if module.is_null() {
            return;
        }
        if let Some(p) = GetProcAddress(module, 135usize as *const u8) {
            let set_mode: SetPreferredAppModeFn = transmute(p);
            let _ = set_mode(2); // ForceDark
        }
        if let Some(p) = GetProcAddress(module, 136usize as *const u8) {
            let flush: FlushMenuThemesFn = transmute(p);
            flush();
        }
    });
}

const WM_HOTKEY_MSG: u32 = 0x0312;
const HOTKEY_ID_OVERLAY_MSG: usize = 101;
const HOTKEY_ID_HUD_MSG: usize = 102;
const WS_EX_TRANSPARENT_STYLE: isize = 0x0000_0020;
const WS_EX_LAYERED_STYLE: isize = 0x0008_0000;
const WS_EX_ACCEPTFILES_STYLE: isize = 0x0000_0010;
const WS_EX_TOPMOST_STYLE: isize = 0x0000_0008;
const LWA_ALPHA_FLAG: u32 = 0x0000_0002;
const DWMWCP_ROUND_VAL: u32 = 2;
const HUD_CLICKTHROUGH_MASK: isize = WS_EX_LAYERED_STYLE | WS_EX_TRANSPARENT_STYLE; // 0x0008_0020
const HUD_EX_STYLE_TARGET: isize = (WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE) as isize
    | WS_EX_TOPMOST_STYLE
    | WS_EX_LAYERED_STYLE
    | WS_EX_TRANSPARENT_STYLE; // 0x0808_00A8
const WM_NCHITTEST_MSG: u32 = 0x0084;
const WM_WINDOWPOSCHANGING_MSG: u32 = 0x0046;
const WM_SYSCOMMAND_MSG: u32 = 0x0112;
const SC_MINIMIZE_CMD: usize = 0xF020;
const SWP_SHOWWINDOW_FLAG: u32 = 0x0040;
const SWP_HIDEWINDOW_FLAG: u32 = 0x0080;
const GWLP_HWNDPARENT_IDX: i32 = -8;
const HTTRANSPARENT_VAL: LRESULT = -1;
static HUD_PIN_TOPMOST: AtomicBool = AtomicBool::new(false);
static EXPANDED_FOCUS_ACTIVE: AtomicBool = AtomicBool::new(false);
/// Cached `(hwnd, x, y, w, h, ellipse)` so unchanged HUD geometry never triggers DWM/MPO blink.
static HUD_LAST_GEOM: Mutex<Option<(isize, i32, i32, i32, i32, i32)>> = Mutex::new(None);
/// Cached `(hwnd, alpha_u8)` so unchanged HUD opacity never re-calls `SetLayeredWindowAttributes`.
static HUD_LAST_ALPHA: Mutex<Option<(isize, u8)>> = Mutex::new(None);

unsafe extern "system" {
    fn SetLayeredWindowAttributes(hwnd: HWND, cr_key: u32, b_alpha: u8, dw_flags: u32) -> i32;
}

/// Maps `hud_opacity` (`0.50..=1.00`) smoothly to `LWA_ALPHA` (`195..=252`,
/// default `0.90` -> ~`241`) so HUD text stays crisp and never looks washed out.
pub fn hud_alpha_u8(hud_opacity_01: f32) -> u8 {
    let t = ((hud_opacity_01 - 0.50) / 0.50).clamp(0.0, 1.0);
    (195.0 + t * (252.0 - 195.0)).round() as u8
}

#[repr(C)]
struct WinWindowPos {
    hwnd: HWND,
    hwnd_insert_after: HWND,
    x: i32,
    y: i32,
    cx: i32,
    cy: i32,
    flags: u32,
}

unsafe extern "system" fn helper_wndproc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if msg == WM_HOTKEY_MSG {
        match wparam {
            HOTKEY_ID_OVERLAY_MSG => {
                HOTKEY_OVERLAY_DIRTY.store(true, Ordering::Release);
                return 0;
            }
            HOTKEY_ID_HUD_MSG => {
                HOTKEY_HUD_DIRTY.store(true, Ordering::Release);
                return 0;
            }
            _ => {}
        }
    }
    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
}

pub fn ensure_hotkey_helper_hwnd() -> HWND {
    ensure_menu_helper_hwnd()
}

pub fn take_hotkey_overlay_dirty() -> bool {
    HOTKEY_OVERLAY_DIRTY.swap(false, Ordering::AcqRel)
}

pub fn take_hotkey_hud_dirty() -> bool {
    HOTKEY_HUD_DIRTY.swap(false, Ordering::AcqRel)
}

fn ensure_menu_helper_hwnd() -> HWND {
    let existing = MENU_HELPER_HWND.load(Ordering::Acquire);
    if existing != 0 {
        return existing as HWND;
    }
    unsafe {
        let hinst = GetModuleHandleW(null());
        let class_name = to_wide_null("taskpill_menu_owner");
        let wc = WNDCLASSW {
            style: 0,
            lpfnWndProc: Some(helper_wndproc),
            cbClsExtra: 0,
            cbWndExtra: 0,
            hInstance: hinst,
            hIcon: null_mut(),
            hCursor: null_mut(),
            hbrBackground: null_mut(),
            lpszMenuName: null(),
            lpszClassName: class_name.as_ptr(),
        };
        let _ = RegisterClassW(&wc);
        let hwnd = CreateWindowExW(
            WS_EX_TOOLWINDOW,
            class_name.as_ptr(),
            class_name.as_ptr(),
            WS_POPUP,
            0,
            0,
            0,
            0,
            null_mut(),
            null_mut(),
            hinst,
            null(),
        );
        if !hwnd.is_null() {
            MENU_HELPER_HWND.store(hwnd as isize, Ordering::Release);
        }
        hwnd
    }
}

unsafe extern "system" fn hud_wndproc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_ERASEBKGND_MSG => 1,
        WM_NCACTIVATE => 1,
        WM_NCPAINT => 0,
        WM_MOUSEACTIVATE => MA_NOACTIVATE as LRESULT,
        WM_NCHITTEST_MSG => HTTRANSPARENT_VAL,
        WM_SYSCOMMAND_MSG if (wparam & 0xFFF0) == SC_MINIMIZE_CMD => 0,
        WM_WINDOWPOSCHANGING_MSG if HUD_PIN_TOPMOST.load(Ordering::Acquire) && lparam != 0 => {
            unsafe {
                let wp = &mut *(lparam as *mut WinWindowPos);
                // Prevent Win+D / Show Desktop from dropping the HUD behind WorkerW or hiding it
                wp.hwnd_insert_after = HWND_TOPMOST;
                wp.flags &= !SWP_HIDEWINDOW_FLAG;
                wp.flags &= !SWP_NOZORDER;
            }
            let prev = HUD_PREV_WNDPROC.load(Ordering::Relaxed);
            if prev != 0 {
                let prev_fn: unsafe extern "system" fn(HWND, u32, WPARAM, LPARAM) -> LRESULT =
                    unsafe { core::mem::transmute(prev) };
                unsafe { CallWindowProcW(Some(prev_fn), hwnd, msg, wparam, lparam) }
            } else {
                unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
            }
        }
        _ => {
            let prev = HUD_PREV_WNDPROC.load(Ordering::Relaxed);
            if prev != 0 {
                let prev_fn: unsafe extern "system" fn(HWND, u32, WPARAM, LPARAM) -> LRESULT =
                    unsafe { core::mem::transmute(prev) };
                unsafe { CallWindowProcW(Some(prev_fn), hwnd, msg, wparam, lparam) }
            } else {
                unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
            }
        }
    }
}

/// Configures `GameHudWindow` as a 100% cross-process click-through, frameless, non-activating
/// topmost HUD using `WS_EX_LAYERED | WS_EX_TRANSPARENT` + `SetLayeredWindowAttributes(LWA_ALPHA)`
/// (no `DwmExtendFrameIntoClientArea(-1)` so OpenGL/femtovg never produces black corner halos).
pub fn configure_clickthrough_hud_window(window: &slint::Window, hud_opacity_01: f32) -> bool {
    let mut ok = false;
    let alpha_u8 = hud_alpha_u8(hud_opacity_01);
    window.with_winit_window(|winit_win| {
        if let Some(hwnd) = extract_hwnd(winit_win) {
            unsafe {
                // Ensure unowned so Show Desktop / Settings close never minimizes or hides the HUD
                SetWindowLongPtrW(hwnd, GWLP_HWNDPARENT_IDX, 0);

                let style = GetWindowLongPtrW(hwnd, GWL_STYLE);
                let strip_mask = (WS_CAPTION
                    | WS_THICKFRAME
                    | WS_BORDER
                    | WS_DLGFRAME
                    | WS_SYSMENU
                    | WS_MINIMIZEBOX
                    | WS_MAXIMIZEBOX) as isize;
                let new_style = (style & !strip_mask)
                    | ((WS_POPUP | WS_VISIBLE | WS_CLIPSIBLINGS | WS_CLIPCHILDREN) as isize);
                SetWindowLongPtrW(hwnd, GWL_STYLE, new_style);

                // Exact required extended style: 0x080800A8
                let ex_style = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
                let new_ex_style = (ex_style | HUD_EX_STYLE_TARGET)
                    & !((WS_EX_APPWINDOW as isize) | WS_EX_ACCEPTFILES_STYLE);
                SetWindowLongPtrW(hwnd, GWL_EXSTYLE, new_ex_style);

                let _ = SetLayeredWindowAttributes(hwnd, 0, alpha_u8, LWA_ALPHA_FLAG);

                HUD_PIN_TOPMOST.store(true, Ordering::Release);

                if HUD_PREV_WNDPROC.load(Ordering::Relaxed) == 0 {
                    let proc_ptr: WNDPROC = Some(hud_wndproc);
                    let proc_addr = core::mem::transmute::<WNDPROC, isize>(proc_ptr);
                    let prev = SetWindowLongPtrW(hwnd, GWLP_WNDPROC, proc_addr);
                    if prev != 0 {
                        HUD_PREV_WNDPROC.store(prev, Ordering::Relaxed);
                    }
                }

                let border_color: u32 = DWMWA_COLOR_NONE;
                let corner_pref: u32 = DWMWCP_ROUND_VAL;
                let nc_policy: u32 = DWMNCRP_DISABLED as u32;
                let disable_transitions: i32 = 1;
                DwmSetWindowAttribute(
                    hwnd,
                    DWMWA_NCRENDERING_POLICY as u32,
                    (&raw const nc_policy).cast::<c_void>(),
                    size_of::<u32>() as u32,
                );
                DwmSetWindowAttribute(
                    hwnd,
                    DWMWA_BORDER_COLOR as u32,
                    (&raw const border_color).cast::<c_void>(),
                    size_of::<u32>() as u32,
                );
                DwmSetWindowAttribute(
                    hwnd,
                    DWMWA_WINDOW_CORNER_PREFERENCE as u32,
                    (&raw const corner_pref).cast::<c_void>(),
                    size_of::<u32>() as u32,
                );
                DwmSetWindowAttribute(
                    hwnd,
                    DWMWA_TRANSITIONS_FORCEDISABLED as u32,
                    (&raw const disable_transitions).cast::<c_void>(),
                    size_of::<i32>() as u32,
                );

                // Commit WS_EX_LAYERED | WS_EX_TRANSPARENT immediately (once at creation)
                SetWindowPos(
                    hwnd,
                    HWND_TOPMOST,
                    0,
                    0,
                    0,
                    0,
                    SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_FRAMECHANGED,
                );
                if let Ok(mut g) = HUD_LAST_ALPHA.lock() {
                    *g = Some((hwnd as isize, alpha_u8));
                }
                if let Ok(mut g) = HUD_LAST_GEOM.lock() {
                    *g = None;
                }
            }
            ok = true;
        }
    });
    ok
}

/// Updates `SetLayeredWindowAttributes(LWA_ALPHA)` only when `alpha_u8` actually changed
/// (and restores `WS_EX_LAYERED | WS_EX_TRANSPARENT` only if `winit` cleared them).
pub fn sync_hud_layered_style(window: &slint::Window, hud_opacity_01: f32) {
    let alpha_u8 = hud_alpha_u8(hud_opacity_01);
    window.with_winit_window(|winit_win| {
        if let Some(hwnd) = extract_hwnd(winit_win) {
            unsafe {
                let raw = hwnd as isize;
                let ex_style = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
                let style_missing = (ex_style & HUD_CLICKTHROUGH_MASK) != HUD_CLICKTHROUGH_MASK
                    || (ex_style & WS_EX_TOPMOST_STYLE) == 0;
                let alpha_changed = HUD_LAST_ALPHA
                    .lock()
                    .map(|g| *g != Some((raw, alpha_u8)))
                    .unwrap_or(true);
                if style_missing {
                    let new_ex_style = (ex_style | HUD_EX_STYLE_TARGET)
                        & !((WS_EX_APPWINDOW as isize) | WS_EX_ACCEPTFILES_STYLE);
                    SetWindowLongPtrW(hwnd, GWL_EXSTYLE, new_ex_style);
                    let _ = SetLayeredWindowAttributes(hwnd, 0, alpha_u8, LWA_ALPHA_FLAG);
                    if let Ok(mut g) = HUD_LAST_ALPHA.lock() {
                        *g = Some((raw, alpha_u8));
                    }
                    SetWindowPos(
                        hwnd,
                        HWND_TOPMOST,
                        0,
                        0,
                        0,
                        0,
                        SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_FRAMECHANGED,
                    );
                } else if alpha_changed {
                    let _ = SetLayeredWindowAttributes(hwnd, 0, alpha_u8, LWA_ALPHA_FLAG);
                    if let Ok(mut g) = HUD_LAST_ALPHA.lock() {
                        *g = Some((raw, alpha_u8));
                    }
                }
            }
        }
    });
}

pub fn uninstall_hud_wndproc(window: &slint::Window) {
    HUD_PIN_TOPMOST.store(false, Ordering::Release);
    if let Ok(mut g) = HUD_LAST_GEOM.lock() {
        *g = None;
    }
    if let Ok(mut g) = HUD_LAST_ALPHA.lock() {
        *g = None;
    }
    let prev = HUD_PREV_WNDPROC.swap(0, Ordering::AcqRel);
    if prev != 0 {
        window.with_winit_window(|winit_win| {
            if let Some(hwnd) = extract_hwnd(winit_win) {
                unsafe {
                    SetWindowLongPtrW(hwnd, GWLP_WNDPROC, prev);
                }
            }
        });
    }
}

pub fn window_screen_rect(window: &slint::Window) -> Option<(i32, i32, i32, i32)> {
    window
        .with_winit_window(|winit_win| {
            let hwnd = extract_hwnd(winit_win)?;
            let mut wr = RECT {
                left: 0,
                top: 0,
                right: 0,
                bottom: 0,
            };
            if unsafe { GetWindowRect(hwnd, &mut wr) } == 0 {
                return None;
            }
            Some((wr.left, wr.top, wr.right, wr.bottom))
        })
        .flatten()
}

/// Positions `GameHudWindow` with a 14px inset at the chosen corner
/// (`0 = top-left`, `1 = top-right`, `2 = bottom-left`, `3 = bottom-right`)
/// and applies a `+3px` anti-aliased `CreateRoundRectRgn` matching its pill/card.
pub fn position_hud_window(
    window: &slint::Window,
    corner_id: i32,
    logical_w: f64,
    logical_h: f64,
    corner_r: f64,
    use_full_monitor: bool,
) {
    window.with_winit_window(|winit_win| {
        let Some(hwnd) = extract_hwnd(winit_win) else {
            return;
        };
        let (mon_x, mon_w, scale) = match winit_win.primary_monitor() {
            Some(mon) => (mon.position().x, mon.size().width as i32, mon.scale_factor()),
            None => (
                0,
                unsafe { GetSystemMetrics(SM_CXSCREEN) },
                winit_win.scale_factor(),
            ),
        };
        let hmon = unsafe {
            MonitorFromPoint(
                POINT {
                    x: mon_x + mon_w / 2,
                    y: 0,
                },
                MONITOR_DEFAULTTOPRIMARY,
            )
        };
        let bounds = if !hmon.is_null() {
            let mut info: MONITORINFO = unsafe { std::mem::zeroed() };
            info.cbSize = size_of::<MONITORINFO>() as u32;
            if unsafe { GetMonitorInfoW(hmon, &mut info) } != 0 {
                if use_full_monitor {
                    info.rcMonitor
                } else {
                    info.rcWork
                }
            } else {
                RECT {
                    left: 0,
                    top: 0,
                    right: unsafe { GetSystemMetrics(SM_CXSCREEN) },
                    bottom: unsafe { GetSystemMetrics(SM_CYSCREEN) },
                }
            }
        } else {
            RECT {
                left: 0,
                top: 0,
                right: unsafe { GetSystemMetrics(SM_CXSCREEN) },
                bottom: unsafe { GetSystemMetrics(SM_CYSCREEN) },
            }
        };

        let inset = (14.0 * scale).round() as i32;
        let px_w = (logical_w * scale).round().max(1.0) as i32;
        let px_h = (logical_h * scale).round().max(1.0) as i32;

        let (px_x, px_y) = match corner_id {
            1 => (bounds.right - px_w - inset, bounds.top + inset),
            2 => (bounds.left + inset, bounds.bottom - px_h - inset),
            3 => (bounds.right - px_w - inset, bounds.bottom - px_h - inset),
            _ => (bounds.left + inset, bounds.top + inset),
        };

        let mut changed = false;
        unsafe {
            let ellipse = (corner_r * 2.0 * scale).round() as i32;
            let raw = hwnd as isize;
            let geom_key = (raw, px_x, px_y, px_w, px_h, ellipse);
            let same = HUD_LAST_GEOM
                .lock()
                .map(|g| *g == Some(geom_key))
                .unwrap_or(false);
            if !same {
                let rgn = CreateRoundRectRgn(0, 0, px_w, px_h, ellipse, ellipse);
                if !rgn.is_null() && SetWindowRgn(hwnd, rgn, 1) == 0 {
                    DeleteObject(rgn);
                }
                SetWindowPos(
                    hwnd,
                    HWND_TOPMOST,
                    px_x,
                    px_y,
                    px_w,
                    px_h,
                    SWP_NOACTIVATE | SWP_NOREDRAW,
                );
                if let Ok(mut g) = HUD_LAST_GEOM.lock() {
                    *g = Some(geom_key);
                }
                changed = true;
            }
        }
        if changed {
            window.request_redraw();
        }
    });
}

/// Silently re-asserts `HWND_TOPMOST` without moving, resizing, activating, or erasing.
pub fn assert_window_topmost(window: &slint::Window) {
    window.with_winit_window(|winit_win| {
        if let Some(hwnd) = extract_hwnd(winit_win) {
            unsafe {
                SetWindowPos(
                    hwnd,
                    HWND_TOPMOST,
                    0,
                    0,
                    0,
                    0,
                    SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOREDRAW,
                );
            }
        }
    });
}

/// Ensures `GameHudWindow` stays visible, click-through (`WS_EX_LAYERED | WS_EX_TRANSPARENT`),
/// and topmost even after `Win + D` / Show Desktop or winit style resets on resize.
/// Never pokes `SetWindowPos` / `HWND_TOPMOST` / `ShowWindow` while a fullscreen game is active
/// or when the HUD is already visible, un-minimized, and properly styled.
pub fn ensure_hud_visible_topmost(window: &slint::Window, hud_opacity_01: f32) {
    if FOREGROUND_FULLSCREEN.load(Ordering::Acquire) {
        return;
    }
    let alpha_u8 = hud_alpha_u8(hud_opacity_01);
    window.with_winit_window(|winit_win| {
        if let Some(hwnd) = extract_hwnd(winit_win) {
            unsafe {
                let ex_style = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
                let style_missing = (ex_style & HUD_CLICKTHROUGH_MASK) != HUD_CLICKTHROUGH_MASK
                    || (ex_style & WS_EX_TOPMOST_STYLE) == 0;
                let needs_show = IsIconic(hwnd) != 0 || IsWindowVisible(hwnd) == 0;
                if !style_missing && !needs_show {
                    return;
                }
                if style_missing {
                    let new_ex_style = (ex_style | HUD_EX_STYLE_TARGET)
                        & !((WS_EX_APPWINDOW as isize) | WS_EX_ACCEPTFILES_STYLE);
                    SetWindowLongPtrW(hwnd, GWL_EXSTYLE, new_ex_style);
                    let _ = SetLayeredWindowAttributes(hwnd, 0, alpha_u8, LWA_ALPHA_FLAG);
                    if let Ok(mut g) = HUD_LAST_ALPHA.lock() {
                        *g = Some((hwnd as isize, alpha_u8));
                    }
                }
                if needs_show {
                    let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
                }
                let flags = SWP_NOMOVE
                    | SWP_NOSIZE
                    | SWP_NOACTIVATE
                    | if needs_show { SWP_SHOWWINDOW_FLAG } else { SWP_NOREDRAW }
                    | if style_missing { SWP_FRAMECHANGED } else { 0 };
                SetWindowPos(hwnd, HWND_TOPMOST, 0, 0, 0, 0, flags);
            }
        }
    });
}

pub fn destroy_menu_helper() {
    let raw = MENU_HELPER_HWND.swap(0, Ordering::AcqRel);
    if raw != 0 {
        unsafe {
            let _ = DestroyWindow(raw as HWND);
        }
    }
}

pub fn take_context_menu_request() -> Option<(i32, i32)> {
    if !CONTEXT_MENU_DIRTY.swap(false, Ordering::AcqRel) {
        return None;
    }
    Some((
        CONTEXT_MENU_X.load(Ordering::Acquire),
        CONTEXT_MENU_Y.load(Ordering::Acquire),
    ))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ContextMenuAction {
    None,
    Quit,
    Settings,
}

/// Shows a native dark-mode Win32 context menu at `(x, y)` owned by a hidden 0x0 helper HWND
/// so the visible `WS_EX_NOACTIVATE` notch window never activates or flashes.
pub fn show_notch_context_menu(x: i32, y: i32) -> ContextMenuAction {
    let helper = ensure_menu_helper_hwnd();
    if helper.is_null() {
        return ContextMenuAction::None;
    }
    unsafe {
        let hmenu = CreatePopupMenu();
        if hmenu.is_null() {
            return ContextMenuAction::None;
        }
        let settings_label = to_wide_null("Settings...");
        let quit_label = to_wide_null("Quit Taskpill");
        let _ = AppendMenuW(hmenu, MF_STRING, 2, settings_label.as_ptr());
        let _ = AppendMenuW(hmenu, MF_SEPARATOR, 0, null());
        let _ = AppendMenuW(hmenu, MF_STRING, 1, quit_label.as_ptr());
        let _ = SetForegroundWindow(helper);
        let cmd = TrackPopupMenuEx(
            hmenu,
            TPM_RETURNCMD | TPM_RIGHTBUTTON | TPM_NONOTIFY,
            x,
            y,
            helper,
            null(),
        );
        let _ = PostMessageW(helper, WM_NULL, 0, 0);
        let _ = DestroyMenu(hmenu);
        match cmd {
            2 => ContextMenuAction::Settings,
            1 => ContextMenuAction::Quit,
            _ => ContextMenuAction::None,
        }
    }
}

fn now_epoch_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

pub fn set_pill_scroll_intercept(enabled: bool) {
    COLLAPSED_SCROLL_INTERCEPT.store(enabled, Ordering::Release);
    if !enabled {
        PILL_WHEEL_ACCUM.store(0, Ordering::Release);
        PILL_WHEEL_STEPS.store(0, Ordering::Release);
    }
}

pub fn set_pill_scroll_state(enabled: bool, rect: Option<ScreenRect>) {
    if let Some(r) = rect {
        PILL_RECT_LEFT.store(r.left, Ordering::Release);
        PILL_RECT_TOP.store(r.top, Ordering::Release);
        PILL_RECT_RIGHT.store(r.right, Ordering::Release);
        PILL_RECT_BOTTOM.store(r.bottom, Ordering::Release);
    }
    set_pill_scroll_intercept(enabled);
}

fn is_cursor_in_cached_pill_rect() -> bool {
    let mut pt = POINT { x: 0, y: 0 };
    if unsafe { GetCursorPos(&mut pt) } == 0 {
        return false;
    }
    let l = PILL_RECT_LEFT.load(Ordering::Acquire);
    let t = PILL_RECT_TOP.load(Ordering::Acquire);
    let r = PILL_RECT_RIGHT.load(Ordering::Acquire);
    let b = PILL_RECT_BOTTOM.load(Ordering::Acquire);
    if r <= l || b <= t {
        return false;
    }
    pt.x >= l && pt.x <= r && pt.y >= t && pt.y <= b
}

pub fn take_pill_wheel_notches() -> i32 {
    PILL_WHEEL_STEPS.swap(0, Ordering::AcqRel)
}

/// 30ms dedupe guard so Slint `scroll-event` and Win32 `WM_MOUSEWHEEL` never double-step one wheel tick.
pub fn allow_slint_pill_scroll() -> bool {
    let now = now_epoch_ms();
    let last_w = LAST_WIN32_SCROLL_MS.load(Ordering::Acquire);
    if now.saturating_sub(last_w) < 30 {
        return false;
    }
    let last = LAST_PILL_SCROLL_MS.load(Ordering::Acquire);
    if now.saturating_sub(last) < 20 {
        return false;
    }
    LAST_PILL_SCROLL_MS.store(now, Ordering::Release);
    true
}

pub fn set_expanded_corner_radius(window: &slint::Window, radius_px: f64) {
    let clamped = radius_px.clamp(14.0, 28.0);
    EXPANDED_CORNER_RADIUS_TENTHS.store((clamped * 10.0).round() as i32, Ordering::Release);
    if HIT_REGION_STATE.load(Ordering::Relaxed) == (HitRegionMode::Expanded as u8) {
        apply_hit_region_force(window, HitRegionMode::Expanded, false);
    }
}

pub fn get_window_hwnd_raw(window: &slint::Window) -> Option<isize> {
    window
        .with_winit_window(|winit_win| extract_hwnd(winit_win).map(|h| h as isize))
        .flatten()
}

pub fn set_window_dark_titlebar(window: &slint::Window) {
    const DWMWA_USE_IMMERSIVE_DARK_MODE: u32 = 20;
    window.with_winit_window(|winit_win| {
        if let Some(hwnd) = extract_hwnd(winit_win) {
            unsafe {
                let dark: i32 = 1;
                let _ = DwmSetWindowAttribute(
                    hwnd,
                    DWMWA_USE_IMMERSIVE_DARK_MODE,
                    (&raw const dark).cast::<c_void>(),
                    size_of::<i32>() as u32,
                );
            }
        }
    });
}

/// Loads the embedded main EXE icon resource (`assets/taskpill.ico`, ID 1) via `LoadImageW`
/// and applies both `ICON_SMALL` and `ICON_BIG` via `WM_SETICON` so the titlebar, taskbar,
/// and Alt-Tab always display the sharp native icon.
pub fn apply_app_icon(hwnd: isize) {
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        IMAGE_ICON, LR_SHARED, LoadImageW, SendMessageW,
    };

    const WM_SETICON: u32 = 0x0080;
    const ICON_SMALL: usize = 0;
    const ICON_BIG: usize = 1;

    if hwnd == 0 {
        return;
    }
    let hwnd = hwnd as HWND;
    unsafe {
        let hinst = GetModuleHandleW(null());
        let sm_cx = GetSystemMetrics(SM_CXSMICON).max(16);
        let sm_cy = GetSystemMetrics(SM_CYSMICON).max(16);
        let bg_cx = GetSystemMetrics(SM_CXICON).max(32);
        let bg_cy = GetSystemMetrics(SM_CYICON).max(32);

        let h_small = LoadImageW(hinst, 1usize as *const u16, IMAGE_ICON, sm_cx, sm_cy, LR_SHARED);
        if !h_small.is_null() {
            SendMessageW(hwnd, WM_SETICON, ICON_SMALL, h_small as LPARAM);
        }
        let h_big = LoadImageW(hinst, 1usize as *const u16, IMAGE_ICON, bg_cx, bg_cy, LR_SHARED);
        if !h_big.is_null() {
            SendMessageW(hwnd, WM_SETICON, ICON_BIG, h_big as LPARAM);
        }
    }
}

pub fn apply_window_app_icon(window: &slint::Window) {
    if let Some(hwnd) = get_window_hwnd_raw(window) {
        apply_app_icon(hwnd);
    }
}

pub fn bring_window_to_foreground(window: &slint::Window) {
    window.with_winit_window(|winit_win| {
        if let Some(hwnd) = extract_hwnd(winit_win) {
            unsafe {
                if IsIconic(hwnd) != 0 {
                    let _ = ShowWindow(hwnd, SW_RESTORE);
                }
                let _ = SetForegroundWindow(hwnd);
            }
        }
    });
}

pub fn open_url(url: &str) {
    let trimmed = url.trim();
    if trimmed.starts_with("https://")
        || trimmed.starts_with("http://")
        || trimmed.starts_with("ms-settings:")
    {
        open_ms_settings(trimmed);
    }
}

const NOTIFY_FOR_THIS_SESSION: u32 = 0;
const DEVICE_NOTIFY_WINDOW_HANDLE: u32 = 0;
const WM_ERASEBKGND_MSG: u32 = 0x0014;
const WM_COPYGLOBALDATA: u32 = 0x0049;
const WM_DISPLAYCHANGE_MSG: u32 = 0x007E;
const WM_MOUSEMOVE_MSG: u32 = 0x0200;
const WM_LBUTTONUP_MSG: u32 = 0x0202;
const WM_RBUTTONUP_MSG: u32 = 0x0205;
const WM_MOUSEWHEEL_MSG: u32 = 0x020A;
const WM_POWERBROADCAST_MSG: u32 = 0x0218;
const WM_WTSSESSION_CHANGE_MSG: u32 = 0x02B1;
const WTS_SESSION_LOCK_FLAG: usize = 0x7;
const WTS_SESSION_UNLOCK_FLAG: usize = 0x8;
const PBT_APMRESUMESUSPEND_FLAG: usize = 0x0007;
const PBT_APMPOWERSTATUSCHANGE_FLAG: usize = 0x000A;
const PBT_APMRESUMEAUTOMATIC_FLAG: usize = 0x0012;
const PBT_POWERSETTINGCHANGE_FLAG: usize = 0x8013;
const MK_LBUTTON_FLAG: usize = 0x0001;

pub fn take_power_dirty() -> bool {
    POWER_DIRTY.swap(false, Ordering::AcqRel)
}

/// Returns the latest Energy/Battery Saver payload delivered by `GUID_POWER_SAVING_STATUS`:
/// `Some(true)` = ON, `Some(false)` = OFF, `None` = not yet received.
pub fn power_saving_notify_state() -> Option<bool> {
    match POWER_SAVING_NOTIFY_STATE.load(Ordering::Acquire) {
        2 => Some(true),
        1 => Some(false),
        _ => None,
    }
}

pub fn take_session_locked_dirty() -> bool {
    SESSION_LOCKED_DIRTY.swap(false, Ordering::AcqRel)
}

pub fn take_wake_recovery_dirty() -> bool {
    WAKE_RECOVERY_DIRTY.swap(false, Ordering::AcqRel)
}

pub fn take_display_change_dirty() -> bool {
    DISPLAY_CHANGE_DIRTY.swap(false, Ordering::AcqRel)
}

pub fn set_drag_active(active: bool) {
    DRAG_RELEASED_SIGNAL.store(false, Ordering::Release);
    DRAG_ACTIVE.store(active, Ordering::Release);
}

pub fn take_drag_released_signal() -> bool {
    DRAG_RELEASED_SIGNAL.swap(false, Ordering::AcqRel)
}

pub fn take_clipboard_dirty() -> bool {
    CLIPBOARD_DIRTY.swap(false, Ordering::AcqRel)
}

pub fn take_dropped_paths() -> Vec<PathBuf> {
    if !SHELF_DIRTY.swap(false, Ordering::AcqRel) {
        return Vec::new();
    }
    match DROPPED_PATHS.lock() {
        Ok(mut queue) => core::mem::take(&mut *queue),
        Err(poisoned) => {
            let mut queue = poisoned.into_inner();
            core::mem::take(&mut *queue)
        }
    }
}

pub fn registered_clipboard_hwnd() -> HWND {
    CLIPBOARD_LISTENER_HWND.load(Ordering::Acquire) as HWND
}

pub fn unregister_clipboard_listener() {
    let raw = CLIPBOARD_LISTENER_HWND.swap(0, Ordering::AcqRel);
    if raw != 0 {
        unsafe {
            let _ = RemoveClipboardFormatListener(raw as HWND);
        }
    }
}

pub fn unregister_session_notification() {
    let raw = WTS_LISTENER_HWND.swap(0, Ordering::AcqRel);
    if raw != 0 {
        if let Some(unregister) = wts_api().unregister {
            unsafe {
                let _ = unregister(raw as HWND);
            }
        }
    }
}

pub fn unregister_power_setting_notification() {
    let raw = POWER_NOTIFY_HANDLE.swap(0, Ordering::AcqRel);
    if raw != 0 {
        if let Some(unregister) = power_notify_api().unregister {
            unsafe {
                let _ = unregister(raw as HANDLE);
            }
        }
    }
}

unsafe extern "system" fn notch_wndproc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_ERASEBKGND_MSG => 1,
        WM_NCACTIVATE => 1,
        WM_NCPAINT => 0,
        WM_MOUSEACTIVATE => {
            if EXPANDED_FOCUS_ACTIVE.load(Ordering::Acquire)
                || FOCUS_HANDOFF_ACTIVE.load(Ordering::Acquire)
            {
                MA_ACTIVATE as LRESULT
            } else {
                MA_NOACTIVATE as LRESULT
            }
        }
        WM_MOUSEWHEEL_MSG => {
            if COLLAPSED_SCROLL_INTERCEPT.load(Ordering::Acquire) && is_cursor_in_cached_pill_rect() {
                let delta = ((wparam >> 16) as u16) as i16 as i32;
                if delta != 0 {
                    let now = now_epoch_ms();
                    LAST_WIN32_SCROLL_MS.store(now, Ordering::Release);
                    LAST_PILL_SCROLL_MS.store(now, Ordering::Release);
                    let prev_accum = PILL_WHEEL_ACCUM.fetch_add(delta, Ordering::AcqRel);
                    let total = prev_accum + delta;
                    if total.abs() >= 120 {
                        let steps = total / 120;
                        PILL_WHEEL_ACCUM.store(total - steps * 120, Ordering::Release);
                        PILL_WHEEL_STEPS.fetch_add(steps, Ordering::AcqRel);
                    } else if delta.abs() < 120 && total.abs() >= 30 {
                        PILL_WHEEL_ACCUM.store(0, Ordering::Release);
                        PILL_WHEEL_STEPS.fetch_add(total.signum(), Ordering::AcqRel);
                    }
                    return 0;
                }
            }
            let prev = PREV_WNDPROC.load(Ordering::Relaxed);
            if prev != 0 {
                let prev_fn: unsafe extern "system" fn(HWND, u32, WPARAM, LPARAM) -> LRESULT =
                    unsafe { core::mem::transmute(prev) };
                unsafe { CallWindowProcW(Some(prev_fn), hwnd, msg, wparam, lparam) }
            } else {
                unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
            }
        }
        WM_RBUTTONUP_MSG => {
            let mut pt = POINT { x: 0, y: 0 };
            if unsafe { GetCursorPos(&mut pt) } != 0 {
                CONTEXT_MENU_X.store(pt.x, Ordering::Release);
                CONTEXT_MENU_Y.store(pt.y, Ordering::Release);
                CONTEXT_MENU_DIRTY.store(true, Ordering::Release);
            }
            0
        }
        WM_CLIPBOARDUPDATE => {
            CLIPBOARD_DIRTY.store(true, Ordering::Release);
            0
        }
        WM_POWERBROADCAST_MSG => {
            if wparam == PBT_POWERSETTINGCHANGE_FLAG {
                if lparam != 0 {
                    let pbs = unsafe { &*(lparam as *const PowerBroadcastSetting) };
                    if pbs.power_setting == GUID_POWER_SAVING_STATUS && pbs.data_length >= 1 {
                        let encoded = if pbs.data[0] != 0 { 2 } else { 1 };
                        POWER_SAVING_NOTIFY_STATE.store(encoded, Ordering::Release);
                    }
                }
                POWER_DIRTY.store(true, Ordering::Release);
            } else if wparam == PBT_APMPOWERSTATUSCHANGE_FLAG {
                POWER_DIRTY.store(true, Ordering::Release);
            } else if wparam == PBT_APMRESUMEAUTOMATIC_FLAG || wparam == PBT_APMRESUMESUSPEND_FLAG {
                WAKE_RECOVERY_DIRTY.store(true, Ordering::Release);
                POWER_DIRTY.store(true, Ordering::Release);
            }
            let prev = PREV_WNDPROC.load(Ordering::Relaxed);
            if prev != 0 {
                let prev_fn: unsafe extern "system" fn(HWND, u32, WPARAM, LPARAM) -> LRESULT =
                    unsafe { core::mem::transmute(prev) };
                unsafe { CallWindowProcW(Some(prev_fn), hwnd, msg, wparam, lparam) }
            } else {
                1
            }
        }
        WM_WTSSESSION_CHANGE_MSG => {
            if wparam == WTS_SESSION_LOCK_FLAG {
                SESSION_LOCKED_DIRTY.store(true, Ordering::Release);
            } else if wparam == WTS_SESSION_UNLOCK_FLAG {
                WAKE_RECOVERY_DIRTY.store(true, Ordering::Release);
                POWER_DIRTY.store(true, Ordering::Release);
            }
            let prev = PREV_WNDPROC.load(Ordering::Relaxed);
            if prev != 0 {
                let prev_fn: unsafe extern "system" fn(HWND, u32, WPARAM, LPARAM) -> LRESULT =
                    unsafe { core::mem::transmute(prev) };
                unsafe { CallWindowProcW(Some(prev_fn), hwnd, msg, wparam, lparam) }
            } else {
                unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
            }
        }
        WM_DISPLAYCHANGE_MSG => {
            DISPLAY_CHANGE_DIRTY.store(true, Ordering::Release);
            let prev = PREV_WNDPROC.load(Ordering::Relaxed);
            if prev != 0 {
                let prev_fn: unsafe extern "system" fn(HWND, u32, WPARAM, LPARAM) -> LRESULT =
                    unsafe { core::mem::transmute(prev) };
                unsafe { CallWindowProcW(Some(prev_fn), hwnd, msg, wparam, lparam) }
            } else {
                unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
            }
        }
        WM_DROPFILES => {
            let hdrop = wparam as HDROP;
            let count = unsafe { DragQueryFileW(hdrop, u32::MAX, null_mut(), 0) };
            let mut paths = Vec::with_capacity(count as usize);
            for i in 0..count {
                let len = unsafe { DragQueryFileW(hdrop, i, null_mut(), 0) };
                if len > 0 {
                    let mut buf = vec![0u16; (len as usize) + 1];
                    let copied =
                        unsafe { DragQueryFileW(hdrop, i, buf.as_mut_ptr(), buf.len() as u32) };
                    if copied > 0 {
                        let os = OsString::from_wide(&buf[..copied as usize]);
                        paths.push(PathBuf::from(os));
                    }
                }
            }
            unsafe {
                DragFinish(hdrop);
            }
            if !paths.is_empty() {
                if let Ok(mut queue) = DROPPED_PATHS.lock() {
                    queue.extend(paths);
                }
                SHELF_DIRTY.store(true, Ordering::Release);
            }
            0
        }
        _ => {
            if DRAG_ACTIVE.load(Ordering::Acquire)
                && (msg == WM_LBUTTONUP_MSG
                    || (msg == WM_MOUSEMOVE_MSG && (wparam & MK_LBUTTON_FLAG) == 0))
            {
                DRAG_RELEASED_SIGNAL.store(true, Ordering::Release);
            }
            let prev = PREV_WNDPROC.load(Ordering::Relaxed);
            if prev != 0 {
                let prev_fn: unsafe extern "system" fn(HWND, u32, WPARAM, LPARAM) -> LRESULT =
                    unsafe { core::mem::transmute(prev) };
                unsafe { CallWindowProcW(Some(prev_fn), hwnd, msg, wparam, lparam) }
            } else {
                unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
            }
        }
    }
}

/// Captures the current foreground HWND if it is non-null and does not belong to Taskpill.
pub fn capture_external_foreground_hwnd() -> Option<isize> {
    unsafe {
        let fg = GetForegroundWindow();
        if fg.is_null() {
            return None;
        }
        let mut pid: u32 = 0;
        GetWindowThreadProcessId(fg, &mut pid);
        if pid == 0 || pid == std::process::id() {
            return None;
        }
        Some(fg as isize)
    }
}

/// Strips `WS_EX_NOACTIVATE` while the notch is expanded and cleanly promotes the notch HWND
/// to foreground focus (using a brief `AttachThreadInput` fallback if `SetForegroundWindow`
/// returns 0 from a borderless/fullscreen game), so clicks never bleed through via Raw Input.
pub fn activate_notch_on_expand(window: &slint::Window) {
    EXPANDED_FOCUS_ACTIVE.store(true, Ordering::Release);
    window.with_winit_window(|winit_win| {
        if let Some(hwnd) = extract_hwnd(winit_win) {
            unsafe {
                let ex_style = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
                if (ex_style & (WS_EX_NOACTIVATE as isize)) != 0 {
                    SetWindowLongPtrW(hwnd, GWL_EXSTYLE, ex_style & !(WS_EX_NOACTIVATE as isize));
                }
                if SetForegroundWindow(hwnd) == 0 {
                    let fg = GetForegroundWindow();
                    if !fg.is_null() && fg != hwnd {
                        let fg_tid = GetWindowThreadProcessId(fg, null_mut());
                        let cur_tid = GetCurrentThreadId();
                        if fg_tid != 0 && fg_tid != cur_tid {
                            let attached = AttachThreadInput(cur_tid, fg_tid, 1) != 0;
                            let _ = SetForegroundWindow(hwnd);
                            if attached {
                                let _ = AttachThreadInput(cur_tid, fg_tid, 0);
                            }
                        }
                    }
                }
            }
        }
    });
}

/// Re-applies `WS_EX_NOACTIVATE` on collapse so the passive pill never steals focus.
/// If Taskpill's notch HWND is still foreground and `prev_hwnd` is valid & visible,
/// hands focus seamlessly back to the game/app that was active before expanding.
pub fn deactivate_notch_on_collapse(window: &slint::Window, prev_hwnd: Option<isize>) {
    EXPANDED_FOCUS_ACTIVE.store(false, Ordering::Release);
    window.with_winit_window(|winit_win| {
        if let Some(hwnd) = extract_hwnd(winit_win) {
            unsafe {
                if !FOCUS_HANDOFF_ACTIVE.load(Ordering::Acquire) {
                    let ex_style = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
                    if (ex_style & (WS_EX_NOACTIVATE as isize)) == 0 {
                        SetWindowLongPtrW(hwnd, GWL_EXSTYLE, ex_style | (WS_EX_NOACTIVATE as isize));
                    }
                }
                if let Some(prev_raw) = prev_hwnd {
                    let prev = prev_raw as HWND;
                    if !prev.is_null()
                        && GetForegroundWindow() == hwnd
                        && IsWindow(prev) != 0
                        && IsWindowVisible(prev) != 0
                    {
                        let _ = SetForegroundWindow(prev);
                    }
                }
            }
        }
    });
}

/// Temporarily strips or restores `WS_EX_NOACTIVATE` strictly while typing a Wi-Fi password.
/// Never passes `SWP_FRAMECHANGED`, keeping zero-flash stability intact.
pub fn set_focus_handoff(window: &slint::Window, active: bool) {
    let prev = FOCUS_HANDOFF_ACTIVE.swap(active, Ordering::AcqRel);
    if prev == active {
        if active {
            window.with_winit_window(|winit_win| {
                if let Some(hwnd) = extract_hwnd(winit_win) {
                    unsafe {
                        let _ = SetForegroundWindow(hwnd);
                    }
                }
            });
        }
        return;
    }
    window.with_winit_window(|winit_win| {
        if let Some(hwnd) = extract_hwnd(winit_win) {
            unsafe {
                let ex_style = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
                let new_ex_style = if active || EXPANDED_FOCUS_ACTIVE.load(Ordering::Acquire) {
                    ex_style & !(WS_EX_NOACTIVATE as isize)
                } else {
                    ex_style | (WS_EX_NOACTIVATE as isize)
                };
                if new_ex_style != ex_style {
                    SetWindowLongPtrW(hwnd, GWL_EXSTYLE, new_ex_style);
                }
                if active {
                    let _ = SetForegroundWindow(hwnd);
                }
            }
        }
    });
}

/// Opens a Windows `ms-settings:` URI safely via `ShellExecuteW`.
pub fn open_ms_settings(uri: &str) {
    let verb = to_wide_null("open");
    let target = to_wide_null(uri);
    unsafe {
        ShellExecuteW(
            null_mut(),
            verb.as_ptr(),
            target.as_ptr(),
            null(),
            null(),
            SW_SHOWNORMAL,
        );
    }
}

/// Applies `WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE` (clears `WS_EX_APPWINDOW`),
/// strips native caption/border styles from `GWL_STYLE`, subclasses `GWLP_WNDPROC`
/// to suppress `WM_NCACTIVATE`/`WM_NCPAINT` title-bar flashes, disables Windows 11
/// DWM border/rounding/transitions, and positions the constant-size `840x460` window.
/// Returns `Some((anchor_x, anchor_y))` once the underlying winit window exists.
pub fn try_configure_floating_window(
    window: &slint::Window,
    saved_top_left: Option<(i32, i32)>,
) -> Option<(i32, i32)> {
    let mut configured = false;
    window.with_winit_window(|winit_win| {
        if let Some(hwnd) = extract_hwnd(winit_win) {
            unsafe {
                let style = GetWindowLongPtrW(hwnd, GWL_STYLE);
                let strip_mask = (WS_CAPTION
                    | WS_THICKFRAME
                    | WS_BORDER
                    | WS_DLGFRAME
                    | WS_SYSMENU
                    | WS_MINIMIZEBOX
                    | WS_MAXIMIZEBOX) as isize;
                let new_style = (style & !strip_mask)
                    | ((WS_POPUP | WS_VISIBLE | WS_CLIPSIBLINGS | WS_CLIPCHILDREN) as isize);
                SetWindowLongPtrW(hwnd, GWL_STYLE, new_style);

                let ex_style = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
                let new_ex_style = (ex_style | (WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE) as isize)
                    & !(WS_EX_APPWINDOW as isize);
                SetWindowLongPtrW(hwnd, GWL_EXSTYLE, new_ex_style);

                // Flush cached non-client frame immediately after style changes
                SetWindowPos(
                    hwnd,
                    null_mut(),
                    0,
                    0,
                    0,
                    0,
                    SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_FRAMECHANGED,
                );

                // Subclass once to intercept WM_NCACTIVATE, WM_NCPAINT, and WM_MOUSEACTIVATE
                if PREV_WNDPROC.load(Ordering::Relaxed) == 0 {
                    let proc_ptr: WNDPROC = Some(notch_wndproc);
                    let proc_addr = core::mem::transmute::<WNDPROC, isize>(proc_ptr);
                    let prev = SetWindowLongPtrW(hwnd, GWLP_WNDPROC, proc_addr);
                    if prev != 0 {
                        PREV_WNDPROC.store(prev, Ordering::Relaxed);
                    }
                }

                // Register event-driven clipboard format listener once at startup
                if CLIPBOARD_LISTENER_HWND.load(Ordering::Relaxed) == 0
                    && AddClipboardFormatListener(hwnd) != 0
                {
                    CLIPBOARD_LISTENER_HWND.store(hwnd as isize, Ordering::Release);
                }

                // Register Windows session lock/unlock notification once at startup
                if WTS_LISTENER_HWND.load(Ordering::Relaxed) == 0 {
                    if let Some(register) = wts_api().register {
                        if register(hwnd, NOTIFY_FOR_THIS_SESSION) != 0 {
                            WTS_LISTENER_HWND.store(hwnd as isize, Ordering::Release);
                        }
                    }
                }

                // Register real-time Energy/Battery Saver status change notification once at startup
                if POWER_NOTIFY_HANDLE.load(Ordering::Relaxed) == 0 {
                    if let Some(register) = power_notify_api().register {
                        let handle =
                            register(hwnd, &GUID_POWER_SAVING_STATUS, DEVICE_NOTIFY_WINDOW_HANDLE);
                        if !handle.is_null() {
                            POWER_NOTIFY_HANDLE.store(handle as isize, Ordering::Release);
                        }
                    }
                }

                // Pre-create hidden 0x0 context-menu owner window and enable dark-mode menus once
                enable_dark_mode_menus();
                let _ = ensure_menu_helper_hwnd();

                // Enable native WM_DROPFILES intake + UIPI-safe message filter
                DragAcceptFiles(hwnd, 1);
                ChangeWindowMessageFilterEx(hwnd, WM_DROPFILES, MSGFLT_ALLOW, null_mut());
                ChangeWindowMessageFilterEx(hwnd, WM_COPYGLOBALDATA, MSGFLT_ALLOW, null_mut());

                let border_color: u32 = DWMWA_COLOR_NONE;
                let corner_pref: u32 = DWMWCP_DONOTROUND as u32;
                let nc_policy: u32 = DWMNCRP_DISABLED as u32;
                let disable_transitions: i32 = 1;
                DwmSetWindowAttribute(
                    hwnd,
                    DWMWA_NCRENDERING_POLICY as u32,
                    (&raw const nc_policy).cast::<c_void>(),
                    size_of::<u32>() as u32,
                );
                DwmSetWindowAttribute(
                    hwnd,
                    DWMWA_BORDER_COLOR as u32,
                    (&raw const border_color).cast::<c_void>(),
                    size_of::<u32>() as u32,
                );
                DwmSetWindowAttribute(
                    hwnd,
                    DWMWA_WINDOW_CORNER_PREFERENCE as u32,
                    (&raw const corner_pref).cast::<c_void>(),
                    size_of::<u32>() as u32,
                );
                DwmSetWindowAttribute(
                    hwnd,
                    DWMWA_TRANSITIONS_FORCEDISABLED as u32,
                    (&raw const disable_transitions).cast::<c_void>(),
                    size_of::<i32>() as u32,
                );
                let margins = MARGINS {
                    cxLeftWidth: -1,
                    cxRightWidth: -1,
                    cyTopHeight: -1,
                    cyBottomHeight: -1,
                };
                let _ = DwmExtendFrameIntoClientArea(hwnd, &margins);
            }
            configured = true;
        }
    });
    if !configured {
        return None;
    }
    let anchor = match saved_top_left {
        Some((sx, sy)) => resolve_saved_anchor(window, sx, sy),
        None => default_anchor(window),
    };
    position_window(window, anchor.0, anchor.1);
    set_collapsed_hit_region(window, true);
    Some(anchor)
}

/// Positions the constant `840x460` OS window centered horizontally at `anchor_x`
/// and vertically at `anchor_y`. Only called on startup, drag, or reset—never
/// during expand or collapse.
pub fn position_window(window: &slint::Window, anchor_x: i32, anchor_y: i32) {
    window.with_winit_window(|winit_win| {
        let Some(hwnd) = extract_hwnd(winit_win) else {
            return;
        };

        let scale = winit_win.scale_factor();
        let px_w = (WINDOW_W * scale).round() as i32;
        let px_h = (WINDOW_H * scale).round() as i32;
        let px_x = anchor_x - px_w / 2;
        let px_y = anchor_y;

        unsafe {
            SetWindowPos(
                hwnd,
                HWND_TOPMOST,
                px_x,
                px_y,
                px_w,
                px_h,
                SWP_NOACTIVATE | SWP_NOZORDER,
            );
        }
    });
}

/// Discrete Win32 `SetWindowRgn` states so `SetWindowRgn` is never called per-frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum HitRegionMode {
    CompactPill = 1,
    Full = 2,
    WidePill = 3,
    Hidden = 4,
    Expanded = 5,
}

/// Tracks the current Win32 `SetWindowRgn` state (`0 = unset, 1 = compact, 2 = full, 3 = wide, 4 = hidden, 5 = expanded`)
/// so `SetWindowRgn` is strictly invoked only on actual state transitions.
static HIT_REGION_STATE: AtomicU8 = AtomicU8::new(0);

/// Clears the hit-test region so the full `840x460` transparent window accepts input,
/// passing `bRedraw = 1` so an expanding card is never clipped to a stale pill strip.
pub fn clear_hit_region(window: &slint::Window) {
    set_hit_region_mode_ex(window, HitRegionMode::Full, true);
}

/// Backwards-compatible helper mapping `true -> CompactPill`, `false -> Full`.
pub fn set_collapsed_hit_region(window: &slint::Window, collapsed_only: bool) {
    set_hit_region_mode(
        window,
        if collapsed_only {
            HitRegionMode::CompactPill
        } else {
            HitRegionMode::Full
        },
    );
}

/// Applies a discrete rounded region (`CompactPill` 216x36 r=18, `WidePill` 348x46 r=23,
/// `Expanded` 820x440 r=28, `Full` unclipped transit, or empty `Hidden` `0x0`).
/// Passes `bRedraw = 0` to `SetWindowRgn` and guards against redundant updates.
pub fn set_hit_region_mode(window: &slint::Window, mode: HitRegionMode) {
    set_hit_region_mode_ex(window, mode, false);
}

/// Forces `SetWindowRgn` even if the cached state already matches `mode`, passing `bRedraw = redraw`.
pub fn apply_hit_region_force(window: &slint::Window, mode: HitRegionMode, redraw: bool) {
    HIT_REGION_STATE.store(0, Ordering::Relaxed);
    set_hit_region_mode_ex(window, mode, redraw);
}

fn create_card_round_rgn(scale: f64, logical_w: f64, logical_h: f64, corner_r: f64) -> *mut c_void {
    let win_w = (WINDOW_W * scale).round() as i32;
    let card_w = (logical_w * scale).round() as i32;
    let card_h = (logical_h * scale).round() as i32;
    // Expand region outward by +3px (DPI-scaled) on all 4 sides so Win32's 1-bit pixel mask
    // never clips or stair-steps Slint's GPU-anti-aliased rounded border.
    let pad = (3.0 * scale).round().max(3.0) as i32;
    let left = ((win_w - card_w) / 2 - pad).max(0);
    let top = ((CARD_INNER_TOP_LOGICAL * scale).round() as i32 - pad).max(0);
    let right = ((win_w - card_w) / 2 + card_w + 1 + pad).min(win_w);
    let bottom = (CARD_INNER_TOP_LOGICAL * scale).round() as i32 + card_h + 1 + pad;
    let ellipse_w = ((corner_r + 3.0) * 2.0 * scale).round() as i32;
    let ellipse_h = ((corner_r + 3.0) * 2.0 * scale).round() as i32;
    unsafe { CreateRoundRectRgn(left, top, right, bottom, ellipse_w, ellipse_h) }
}

fn set_hit_region_mode_ex(window: &slint::Window, mode: HitRegionMode, redraw: bool) {
    let target_state = mode as u8;
    if HIT_REGION_STATE.load(Ordering::Relaxed) == target_state {
        return;
    }
    let b_redraw = if redraw { 1 } else { 0 };

    window.with_winit_window(|winit_win| {
        let Some(hwnd) = extract_hwnd(winit_win) else {
            return;
        };
        let scale = winit_win.scale_factor();

        unsafe {
            match mode {
                HitRegionMode::CompactPill => {
                    let rgn = create_card_round_rgn(
                        scale,
                        COLLAPSED_PILL_W,
                        COLLAPSED_PILL_H,
                        COLLAPSED_CORNER_RADIUS,
                    );
                    if !rgn.is_null() {
                        if SetWindowRgn(hwnd, rgn, b_redraw) == 0 {
                            DeleteObject(rgn);
                        } else {
                            HIT_REGION_STATE.store(target_state, Ordering::Relaxed);
                        }
                    }
                }
                HitRegionMode::WidePill => {
                    let rgn = create_card_round_rgn(
                        scale,
                        WIDE_PILL_W,
                        WIDE_PILL_H,
                        WIDE_CORNER_RADIUS,
                    );
                    if !rgn.is_null() {
                        if SetWindowRgn(hwnd, rgn, b_redraw) == 0 {
                            DeleteObject(rgn);
                        } else {
                            HIT_REGION_STATE.store(target_state, Ordering::Relaxed);
                        }
                    }
                }
                HitRegionMode::Expanded => {
                    let radius = (EXPANDED_CORNER_RADIUS_TENTHS.load(Ordering::Acquire) as f64)
                        / 10.0;
                    let rgn = create_card_round_rgn(
                        scale,
                        EXPANDED_CARD_W,
                        EXPANDED_CARD_H,
                        radius.clamp(14.0, EXPANDED_CORNER_RADIUS),
                    );
                    if !rgn.is_null() {
                        if SetWindowRgn(hwnd, rgn, b_redraw) == 0 {
                            DeleteObject(rgn);
                        } else {
                            HIT_REGION_STATE.store(target_state, Ordering::Relaxed);
                        }
                    }
                }
                HitRegionMode::Full => {
                    SetWindowRgn(hwnd, null_mut(), b_redraw);
                    HIT_REGION_STATE.store(target_state, Ordering::Relaxed);
                }
                HitRegionMode::Hidden => {
                    let rgn = CreateRectRgn(0, 0, 0, 0);
                    if !rgn.is_null() {
                        if SetWindowRgn(hwnd, rgn, b_redraw) == 0 {
                            DeleteObject(rgn);
                        } else {
                            HIT_REGION_STATE.store(target_state, Ordering::Relaxed);
                        }
                    }
                }
            }
        }
    });
}

/// Requests a non-erasing Slint + `femtovg` repaint (zero `RDW_ERASE` square flash).
pub fn force_redraw_now(window: &slint::Window) {
    window.request_redraw();
}

/// Atomically recovers the window after unlock / sleep / display change with zero square flash:
/// - Never clears the region with `SetWindowRgn(hwnd, null, 1)`.
/// - Never passes `SWP_FRAMECHANGED` or `RDW_ERASE`.
/// - Never pokes `HWND_TOPMOST` / `SetWindowRgn` while a fullscreen game is active.
/// - Applies the exact rounded `CompactPill` or `WidePill` region in ONE call (`bRedraw = 0`),
///   re-asserts topmost silently (`SWP_NOREDRAW`), re-extends DWM margins, syncs
///   `SetWindowDisplayAffinity` (`WDA_EXCLUDEFROMCAPTURE` iff `exclude_from_capture`), and requests repaint.
pub fn recover_window_after_wake(
    window: &slint::Window,
    mode: HitRegionMode,
    exclude_from_capture: bool,
) {
    if FOREGROUND_FULLSCREEN.load(Ordering::Acquire) {
        return;
    }
    HIT_REGION_STATE.store(0, Ordering::Relaxed);
    set_hit_region_mode_ex(window, mode, false);

    window.with_winit_window(|winit_win| {
        if let Some(hwnd) = extract_hwnd(winit_win) {
            unsafe {
                let margins = MARGINS {
                    cxLeftWidth: -1,
                    cxRightWidth: -1,
                    cyTopHeight: -1,
                    cyBottomHeight: -1,
                };
                let _ = DwmExtendFrameIntoClientArea(hwnd, &margins);
                SetWindowPos(
                    hwnd,
                    HWND_TOPMOST,
                    0,
                    0,
                    0,
                    0,
                    SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOREDRAW,
                );
            }
            EXCLUDE_CAPTURE_CACHE.store(0, Ordering::Relaxed);
            set_hwnd_exclude_from_capture(hwnd, exclude_from_capture);
        }
    });
    window.request_redraw();
}

unsafe fn process_exe_name(hwnd: HWND) -> Option<String> {
    let mut pid: u32 = 0;
    unsafe {
        GetWindowThreadProcessId(hwnd, &mut pid);
    }
    if pid == 0 {
        return None;
    }
    let proc_handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
    if proc_handle.is_null() {
        return None;
    }
    let mut path_buf = [0u16; 260];
    let mut len: u32 = path_buf.len() as u32;
    let ok = unsafe { QueryFullProcessImageNameW(proc_handle, 0, path_buf.as_mut_ptr(), &mut len) };
    unsafe {
        CloseHandle(proc_handle);
    }
    if ok == 0 || len == 0 {
        return None;
    }
    let full_path = String::from_utf16_lossy(&path_buf[..len as usize]);
    let exe_name = full_path
        .rsplit(['\\', '/'])
        .next()
        .unwrap_or(&full_path);
    Some(exe_name.to_string())
}

unsafe fn is_lock_screen_process(hwnd: HWND) -> bool {
    let Some(exe) = (unsafe { process_exe_name(hwnd) }) else {
        return false;
    };
    exe.eq_ignore_ascii_case("LockApp.exe") || exe.eq_ignore_ascii_case("LogonUI.exe")
}

unsafe fn is_explorer_process(hwnd: HWND) -> bool {
    let Some(exe) = (unsafe { process_exe_name(hwnd) }) else {
        return false;
    };
    exe.eq_ignore_ascii_case("explorer.exe")
}

/// Detects whether a fullscreen game, presentation, or borderless fullscreen video
/// (such as Firefox YouTube fullscreen) is currently active without ever disturbing DWM
/// or falsely hiding on the desktop, taskbar, Start Menu, Search, Lock Screen, or maximized windows.
pub fn is_fullscreen_app_active(window: &slint::Window) -> bool {
    let own_hwnd = window
        .with_winit_window(|winit_win| extract_hwnd(winit_win))
        .flatten();

    // Check 0: Never stay hidden for Windows Lock Screen / Logon UI
    let target = unsafe {
        let fg = GetForegroundWindow();
        if !fg.is_null() {
            let root = GetAncestor(fg, GA_ROOT);
            let t = if root.is_null() { fg } else { root };
            if is_lock_screen_process(t) {
                return false;
            }
            Some(t)
        } else {
            None
        }
    };

    // Check 1: Exclusive D3D / Presentation fullscreen state (never QUNS_BUSY)
    unsafe {
        let mut state: QUERY_USER_NOTIFICATION_STATE = 0;
        if SHQueryUserNotificationState(&mut state) == 0
            && (state == QUNS_RUNNING_D3D_FULL_SCREEN || state == QUNS_PRESENTATION_MODE)
        {
            return true;
        }
    }

    // Check 2: Borderless fullscreen games & browser fullscreen videos
    unsafe {
        let Some(target) = target else {
            return false;
        };

        if target.is_null()
            || Some(target) == own_hwnd
            || target == GetDesktopWindow()
            || target == GetShellWindow()
        {
            return false;
        }
        if IsWindowVisible(target) == 0 || IsIconic(target) != 0 {
            return false;
        }

        let mut class_buf = [0u16; 128];
        let class_len = GetClassNameW(target, class_buf.as_mut_ptr(), class_buf.len() as i32);
        let class_name = if class_len > 0 {
            String::from_utf16_lossy(&class_buf[..class_len as usize])
        } else {
            String::new()
        };

        if matches!(
            class_name.as_str(),
            "Progman"
                | "WorkerW"
                | "Shell_TrayWnd"
                | "Shell_SecondaryTrayWnd"
                | "NotifyIconOverflowWindow"
                | "Windows.UI.Core.CoreWindow"
                | "XamlExplorerHostIslandWindow"
        ) {
            return false;
        }

        // Ignore explorer.exe shell surfaces (desktop, Start, Search, Taskbar, etc.);
        // only allow real File Explorer app windows through to the style & rect checks below.
        if is_explorer_process(target)
            && !matches!(class_name.as_str(), "CabinetWClass" | "ExploreWClass")
        {
            return false;
        }

        // Require borderless / popup window style so normal maximized windows never trigger auto-hide.
        let style = GetWindowLongPtrW(target, GWL_STYLE) as u32;
        let is_popup_or_captionless = (style & WS_POPUP) != 0 || (style & WS_CAPTION) != WS_CAPTION;
        if !is_popup_or_captionless {
            return false;
        }

        let mut fg_rect = RECT {
            left: 0,
            top: 0,
            right: 0,
            bottom: 0,
        };
        if GetWindowRect(target, &mut fg_rect) == 0 {
            return false;
        }

        let hmon = MonitorFromWindow(target, MONITOR_DEFAULTTONEAREST);
        if hmon.is_null() {
            return false;
        }

        let mut info: MONITORINFO = std::mem::zeroed();
        info.cbSize = size_of::<MONITORINFO>() as u32;
        if GetMonitorInfoW(hmon, &mut info) == 0 {
            return false;
        }

        let mon = info.rcMonitor;
        fg_rect.left <= mon.left
            && fg_rect.top <= mon.top
            && fg_rect.right >= mon.right
            && fg_rect.bottom >= mon.bottom
    }
}

/// Returns the PID of the active fullscreen foreground window, if any.
pub fn foreground_fullscreen_pid(window: &slint::Window) -> Option<u32> {
    if !is_fullscreen_app_active(window) {
        return None;
    }
    unsafe {
        let fg = GetForegroundWindow();
        if fg.is_null() {
            return None;
        }
        let root = GetAncestor(fg, GA_ROOT);
        let target = if root.is_null() { fg } else { root };
        let mut pid: u32 = 0;
        GetWindowThreadProcessId(target, &mut pid);
        (pid != 0).then_some(pid)
    }
}

/// Lightweight check for whether a process ID is still running.
/// Closes the handle immediately and treats `ERROR_ACCESS_DENIED` as alive (protected/elevated games).
pub fn is_process_alive(pid: u32) -> bool {
    const STILL_ACTIVE: u32 = 259;
    if pid == 0 {
        return false;
    }
    unsafe {
        let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if handle.is_null() {
            return GetLastError() == ERROR_ACCESS_DENIED;
        }
        let mut exit_code: u32 = 0;
        let ok = GetExitCodeProcess(handle, &mut exit_code);
        CloseHandle(handle);
        ok != 0 && exit_code == STILL_ACTIVE
    }
}

/// Computes the exact physical-pixel hitboxes centered at `(anchor_x, anchor_y)`
/// for the collapsed pill (compact `216x36` or wide `348x46`, + ~6px pad) and expanded card (`820x440` + ~10px pad).
pub fn notch_hitboxes(
    window: &slint::Window,
    anchor_x: i32,
    anchor_y: i32,
    wide_pill: bool,
) -> Option<(ScreenRect, ScreenRect)> {
    window.with_winit_window(|winit_win| {
        let scale = winit_win.scale_factor();
        let work = work_area_at_point(anchor_x, anchor_y, false);
        let card_top = anchor_y + (CARD_INNER_TOP_LOGICAL * scale).round() as i32;

        let (pw, ph) = if wide_pill {
            (WIDE_PILL_W, WIDE_PILL_H)
        } else {
            (COLLAPSED_PILL_W, COLLAPSED_PILL_H)
        };
        let pill_w = (pw * scale).round() as i32;
        let pill_h = (ph * scale).round() as i32;
        let pill_pad = (COLLAPSED_HITBOX_PAD * scale).round() as i32;
        let pill_left = anchor_x - pill_w / 2;
        let collapsed_rect = ScreenRect {
            left: pill_left - pill_pad,
            top: (card_top - pill_pad).max(work.top),
            right: pill_left + pill_w + pill_pad,
            bottom: card_top + pill_h + pill_pad,
        };

        let card_w = (EXPANDED_CARD_W * scale).round() as i32;
        let card_h = (EXPANDED_CARD_H * scale).round() as i32;
        let card_pad = (EXPANDED_HITBOX_PAD * scale).round() as i32;
        let card_left = anchor_x - card_w / 2;
        let expanded_rect = ScreenRect {
            left: card_left - card_pad,
            top: (card_top - card_pad).max(work.top),
            right: card_left + card_w + card_pad,
            bottom: card_top + card_h + card_pad,
        };

        (collapsed_rect, expanded_rect)
    })
}

/// Returns the current global cursor position in physical screen coordinates.
pub fn cursor_pos() -> Option<(i32, i32)> {
    let mut pt = POINT { x: 0, y: 0 };
    let ok = unsafe { GetCursorPos(&mut pt) };
    if ok != 0 { Some((pt.x, pt.y)) } else { None }
}

/// Returns true while the physical left mouse button is held down.
pub fn is_left_mouse_down() -> bool {
    unsafe { (GetAsyncKeyState(VK_LBUTTON as i32) as u16 & 0x8000) != 0 }
}

/// Returns true while the physical right mouse button is held down.
pub fn is_right_mouse_down() -> bool {
    unsafe { (GetAsyncKeyState(VK_RBUTTON as i32) as u16 & 0x8000) != 0 }
}

/// Returns the actual physical screen rect of the enlarged `820x440` card,
/// derived from `GetWindowRect(hwnd)` adjusted by DPI-scaled transparent canvas padding.
pub fn expanded_card_screen_rect(window: &slint::Window) -> Option<ScreenRect> {
    window
        .with_winit_window(|winit_win| {
            let hwnd = extract_hwnd(winit_win)?;
            let scale = winit_win.scale_factor();
            let mut wr = RECT {
                left: 0,
                top: 0,
                right: 0,
                bottom: 0,
            };
            if unsafe { GetWindowRect(hwnd, &mut wr) } == 0 {
                return None;
            }
            let pad_x = ((WINDOW_W - EXPANDED_CARD_W) * 0.5 * scale).round() as i32;
            let pad_top = (CARD_INNER_TOP_LOGICAL * scale).round() as i32;
            let card_w = (EXPANDED_CARD_W * scale).round() as i32;
            let card_h = (EXPANDED_CARD_H * scale).round() as i32;
            Some(ScreenRect {
                left: wr.left + pad_x,
                top: wr.top + pad_top,
                right: wr.left + pad_x + card_w,
                bottom: wr.top + pad_top + card_h,
            })
        })
        .flatten()
}

pub fn is_foreground_window_elevated() -> bool {
    unsafe {
        let hwnd = GetForegroundWindow();
        if hwnd.is_null() {
            return false;
        }
        let mut pid: u32 = 0;
        GetWindowThreadProcessId(hwnd, &mut pid);
        if pid == 0 {
            return false;
        }

        let proc_handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if proc_handle.is_null() {
            return GetLastError() == ERROR_ACCESS_DENIED;
        }

        let mut token: HANDLE = null_mut();
        let opened = OpenProcessToken(proc_handle, TOKEN_QUERY, &mut token);
        CloseHandle(proc_handle);
        if opened == 0 || token.is_null() {
            return GetLastError() == ERROR_ACCESS_DENIED;
        }

        let mut elevation = TOKEN_ELEVATION::default();
        let mut ret_len: u32 = 0;
        let ok = GetTokenInformation(
            token,
            TokenElevation,
            (&raw mut elevation).cast::<c_void>(),
            size_of::<TOKEN_ELEVATION>() as u32,
            &mut ret_len,
        );
        CloseHandle(token);
        ok != 0 && elevation.TokenIsElevated != 0
    }
}

fn launch_screen_clip_uri() {
    let verb: Vec<u16> = "open\0".encode_utf16().collect();
    let uri: Vec<u16> = "ms-screenclip:\0".encode_utf16().collect();
    unsafe {
        ShellExecuteW(
            null_mut(),
            verb.as_ptr(),
            uri.as_ptr(),
            null(),
            null(),
            SW_SHOWNORMAL,
        );
    }
}

/// Triggers Windows screen capture reliably on a background thread:
/// - If the active foreground window is elevated (e.g. Task Manager), or if `SendInput`
///   is blocked by UIPI (`0` events inserted), launches `ms-screenclip:` via `ShellExecuteW`.
/// - Otherwise sends `Win + Shift + R` with `KEYEVENTF_EXTENDEDKEY` on `VK_LWIN` and a
///   45ms hold between key-down and key-up so Windows Shell reliably registers the chord.
pub fn trigger_screen_record_capture() {
    std::thread::spawn(|| {
        if is_foreground_window_elevated() {
            launch_screen_clip_uri();
            return;
        }

        let make_key = |vk: u16, flags: u32| INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: vk,
                    wScan: 0,
                    dwFlags: flags,
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        };

        let downs = [
            make_key(VK_LWIN, KEYEVENTF_EXTENDEDKEY),
            make_key(VK_LSHIFT, 0),
            make_key(VK_R, 0),
        ];

        let down_sent = unsafe {
            SendInput(
                downs.len() as u32,
                downs.as_ptr(),
                size_of::<INPUT>() as i32,
            )
        };
        if down_sent == 0 {
            launch_screen_clip_uri();
            return;
        }

        std::thread::sleep(std::time::Duration::from_millis(45));

        let ups = [
            make_key(VK_R, KEYEVENTF_KEYUP),
            make_key(VK_LSHIFT, KEYEVENTF_KEYUP),
            make_key(VK_LWIN, KEYEVENTF_EXTENDEDKEY | KEYEVENTF_KEYUP),
        ];

        let up_sent = unsafe {
            SendInput(
                ups.len() as u32,
                ups.as_ptr(),
                size_of::<INPUT>() as i32,
            )
        };
        if up_sent == 0 {
            launch_screen_clip_uri();
        }
    });
}

/// Sends `Ctrl + V` on a background thread after ~120ms for mouse release so the
/// clicked clipboard entry pastes into the active cursor without stealing focus.
/// Skips `SendInput` if the active foreground window is elevated (UIPI-protected).
pub fn trigger_ctrl_v_paste() {
    if is_foreground_window_elevated() {
        return;
    }

    std::thread::spawn(|| {
        std::thread::sleep(std::time::Duration::from_millis(120));
        if is_foreground_window_elevated() {
            return;
        }

        let make_key = |vk: u16, flags: u32| INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: vk,
                    wScan: 0,
                    dwFlags: flags,
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        };

        let downs = [make_key(VK_CONTROL, 0), make_key(VK_V, 0)];
        let down_sent = unsafe {
            SendInput(
                downs.len() as u32,
                downs.as_ptr(),
                size_of::<INPUT>() as i32,
            )
        };
        if down_sent == 0 {
            return;
        }

        std::thread::sleep(std::time::Duration::from_millis(35));

        let ups = [
            make_key(VK_V, KEYEVENTF_KEYUP),
            make_key(VK_CONTROL, KEYEVENTF_KEYUP),
        ];
        unsafe {
            SendInput(
                ups.len() as u32,
                ups.as_ptr(),
                size_of::<INPUT>() as i32,
            );
        }
    });
}

/// Launches Windows Task Manager cleanly via `ShellExecuteW` on a background thread
/// so UAC elevation is handled natively with zero console window flash.
pub fn open_task_manager() {
    std::thread::spawn(|| {
        let verb = to_wide_null("open");
        let target = to_wide_null("taskmgr.exe");
        unsafe {
            ShellExecuteW(
                null_mut(),
                verb.as_ptr(),
                target.as_ptr(),
                null(),
                null(),
                SW_SHOWNORMAL,
            );
        }
    });
}

/// Triggers the native Windows 11 Sound Output switcher flyout (`Win + Ctrl + V`),
/// falling back to `ms-settings:sound` if the foreground window is elevated or UIPI blocks `SendInput`.
pub fn trigger_sound_output_flyout() {
    std::thread::spawn(|| {
        if is_foreground_window_elevated() {
            open_ms_settings("ms-settings:sound");
            return;
        }
        let make_key = |vk: u16, flags: u32| INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: vk,
                    wScan: 0,
                    dwFlags: flags,
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        };
        let downs = [
            make_key(VK_LWIN, KEYEVENTF_EXTENDEDKEY),
            make_key(VK_CONTROL, 0),
            make_key(VK_V, 0),
        ];
        let down_sent = unsafe {
            SendInput(
                downs.len() as u32,
                downs.as_ptr(),
                size_of::<INPUT>() as i32,
            )
        };
        if down_sent == 0 {
            open_ms_settings("ms-settings:sound");
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(40));
        let ups = [
            make_key(VK_V, KEYEVENTF_KEYUP),
            make_key(VK_CONTROL, KEYEVENTF_KEYUP),
            make_key(VK_LWIN, KEYEVENTF_EXTENDEDKEY | KEYEVENTF_KEYUP),
        ];
        let up_sent = unsafe {
            SendInput(
                ups.len() as u32,
                ups.as_ptr(),
                size_of::<INPUT>() as i32,
            )
        };
        if up_sent == 0 {
            open_ms_settings("ms-settings:sound");
        }
    });
}

/// Triggers the native Windows 11 Notification Center flyout (`Win + N`),
/// skipping `SendInput` safely if the foreground window is elevated (UIPI-protected).
pub fn open_windows_notifications() {
    const VK_N: u16 = 0x4E;
    std::thread::spawn(|| {
        std::thread::sleep(std::time::Duration::from_millis(120));
        if is_foreground_window_elevated() {
            return;
        }
        let make_key = |vk: u16, flags: u32| INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: vk,
                    wScan: 0,
                    dwFlags: flags,
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        };
        let downs = [
            make_key(VK_LWIN, KEYEVENTF_EXTENDEDKEY),
            make_key(VK_N, 0),
        ];
        let down_sent = unsafe {
            SendInput(
                downs.len() as u32,
                downs.as_ptr(),
                size_of::<INPUT>() as i32,
            )
        };
        if down_sent == 0 {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(40));
        let ups = [
            make_key(VK_N, KEYEVENTF_KEYUP),
            make_key(VK_LWIN, KEYEVENTF_EXTENDEDKEY | KEYEVENTF_KEYUP),
        ];
        let _ = unsafe {
            SendInput(
                ups.len() as u32,
                ups.as_ptr(),
                size_of::<INPUT>() as i32,
            )
        };
    });
}

/// Shows or hides the OS window without stealing keyboard focus.
pub fn set_window_visible(window: &slint::Window, visible: bool) {
    window.with_winit_window(|winit_win| {
        if let Some(hwnd) = extract_hwnd(winit_win) {
            unsafe {
                ShowWindow(hwnd, if visible { SW_SHOWNOACTIVATE } else { SW_HIDE });
            }
        }
    });
}

/// Full Reset-Position-equivalent restore pipeline for tray `Show Pill`, tray left-click,
/// and `Alt + N` while preserving the user's saved on-screen anchor (clamping only if off-screen):
/// 1. Ensures `WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE` (clears `WS_EX_APPWINDOW`).
/// 2. Re-extends DWM `-1` margins.
/// 3. Shows with `SW_SHOWNOACTIVATE` + `SetWindowPos(HWND_TOPMOST, x, y, w, h, SWP_NOACTIVATE | SWP_SHOWWINDOW | SWP_FRAMECHANGED)`.
/// 4. Force-reapplies rounded `SetWindowRgn` (bypassing `HIT_REGION_STATE` cache).
/// 5. Syncs `SetWindowDisplayAffinity` and requests immediate Slint repaint.
pub fn restore_pill_window(
    window: &slint::Window,
    anchor_x: i32,
    anchor_y: i32,
    mode: HitRegionMode,
    exclude_from_capture: bool,
) -> (i32, i32) {
    let (clamped_x, clamped_y) = clamp_and_snap_anchor(window, anchor_x, anchor_y);
    EXPANDED_FOCUS_ACTIVE.store(false, Ordering::Release);

    window.with_winit_window(|winit_win| {
        let Some(hwnd) = extract_hwnd(winit_win) else {
            return;
        };
        let scale = winit_win.scale_factor();
        let px_w = (WINDOW_W * scale).round() as i32;
        let px_h = (WINDOW_H * scale).round() as i32;
        let px_x = clamped_x - px_w / 2;
        let px_y = clamped_y;

        unsafe {
            let ex_style = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
            let new_ex_style = (ex_style | (WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE) as isize)
                & !(WS_EX_APPWINDOW as isize);
            if new_ex_style != ex_style {
                SetWindowLongPtrW(hwnd, GWL_EXSTYLE, new_ex_style);
            }
            let margins = MARGINS {
                cxLeftWidth: -1,
                cxRightWidth: -1,
                cyTopHeight: -1,
                cyBottomHeight: -1,
            };
            let _ = DwmExtendFrameIntoClientArea(hwnd, &margins);
            let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
            SetWindowPos(
                hwnd,
                HWND_TOPMOST,
                px_x,
                px_y,
                px_w,
                px_h,
                SWP_NOACTIVATE | SWP_SHOWWINDOW_FLAG | SWP_FRAMECHANGED,
            );
            EXCLUDE_CAPTURE_CACHE.store(0, Ordering::Relaxed);
            set_hwnd_exclude_from_capture(hwnd, exclude_from_capture);
        }
    });

    HIT_REGION_STATE.store(0, Ordering::Relaxed);
    apply_hit_region_force(window, mode, true);
    window.request_redraw();
    (clamped_x, clamped_y)
}

/// Releases unused startup and WinRT DLL pages from the process working set.
pub fn trim_working_set() {
    unsafe {
        let proc = GetCurrentProcess();
        let _ = SetProcessWorkingSetSize(proc, usize::MAX, usize::MAX);
    }
}

pub struct SingleInstanceGuard(HANDLE);

impl Drop for SingleInstanceGuard {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                CloseHandle(self.0);
            }
        }
    }
}

/// Acquires the process-wide single-instance named mutex.
/// Returns `None` if another instance of Taskpill is already running.
pub fn acquire_single_instance_guard() -> Option<SingleInstanceGuard> {
    let name: Vec<u16> = "Local\\taskpill_single_instance_mutex\0"
        .encode_utf16()
        .collect();
    unsafe {
        let handle = CreateMutexW(null(), 0, name.as_ptr());
        if handle.is_null() {
            return None;
        }
        if GetLastError() == ERROR_ALREADY_EXISTS {
            CloseHandle(handle);
            return None;
        }
        Some(SingleInstanceGuard(handle))
    }
}

const RUN_SUBKEY: &str = "Software\\Microsoft\\Windows\\CurrentVersion\\Run";
const RUN_VALUE_NAME: &str = "Taskpill";
const LEGACY_RUN_VALUE_NAME: &str = "notchrs";

fn to_wide_null(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(core::iter::once(0)).collect()
}

pub fn is_autostart_enabled() -> bool {
    let subkey = to_wide_null(RUN_SUBKEY);
    let val_name = to_wide_null(RUN_VALUE_NAME);
    unsafe {
        let mut hkey: HKEY = null_mut();
        if RegOpenKeyExW(HKEY_CURRENT_USER, subkey.as_ptr(), 0, KEY_READ, &mut hkey) != ERROR_SUCCESS
        {
            return false;
        }
        let mut val_type: REG_VALUE_TYPE = 0;
        let mut cb_data: u32 = 0;
        let err = RegQueryValueExW(
            hkey,
            val_name.as_ptr(),
            null(),
            &mut val_type,
            null_mut(),
            &mut cb_data,
        );
        let mut enabled = false;
        if err == ERROR_SUCCESS && val_type == REG_SZ && cb_data >= size_of::<u16>() as u32 {
            let mut buf = vec![0u16; (cb_data as usize).div_ceil(size_of::<u16>())];
            let err2 = RegQueryValueExW(
                hkey,
                val_name.as_ptr(),
                null(),
                &mut val_type,
                buf.as_mut_ptr().cast::<u8>(),
                &mut cb_data,
            );
            if err2 == ERROR_SUCCESS {
                let nul = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
                let val = String::from_utf16_lossy(&buf[..nul]);
                enabled = !val.trim().is_empty();
            }
        }
        RegCloseKey(hkey);
        enabled
    }
}

pub fn set_autostart_enabled(enable: bool) -> bool {
    let subkey = to_wide_null(RUN_SUBKEY);
    let val_name = to_wide_null(RUN_VALUE_NAME);
    unsafe {
        let mut hkey: HKEY = null_mut();
        if RegOpenKeyExW(
            HKEY_CURRENT_USER,
            subkey.as_ptr(),
            0,
            KEY_SET_VALUE,
            &mut hkey,
        ) != ERROR_SUCCESS
        {
            return false;
        }

        let legacy_name = to_wide_null(LEGACY_RUN_VALUE_NAME);
        let _ = RegDeleteValueW(hkey, legacy_name.as_ptr());

        let ok = if enable {
            if let Ok(exe) = std::env::current_exe() {
                let quoted = format!("\"{}\"", exe.display());
                let wide = to_wide_null(&quoted);
                let byte_len = (wide.len() * size_of::<u16>()) as u32;
                RegSetValueExW(
                    hkey,
                    val_name.as_ptr(),
                    0,
                    REG_SZ,
                    wide.as_ptr().cast::<u8>(),
                    byte_len,
                ) == ERROR_SUCCESS
            } else {
                false
            }
        } else {
            let err = RegDeleteValueW(hkey, val_name.as_ptr());
            err == ERROR_SUCCESS || err == ERROR_FILE_NOT_FOUND
        };

        RegCloseKey(hkey);
        ok
    }
}
