use core::ffi::c_void;
use core::mem::size_of;
use core::ptr::{null, null_mut};
use core::sync::atomic::{AtomicBool, AtomicIsize, AtomicU8, Ordering};
use std::ffi::OsString;
use std::os::windows::ffi::OsStringExt;
use std::path::PathBuf;
use std::sync::Mutex;
use slint::winit_030::{WinitWindowAccessor, winit};
use windows_sys::Win32::Foundation::{
    CloseHandle, ERROR_ACCESS_DENIED, ERROR_ALREADY_EXISTS, ERROR_FILE_NOT_FOUND, ERROR_SUCCESS,
    GetLastError, HANDLE, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM,
};
use windows_sys::Win32::Graphics::Dwm::{
    DWMWA_BORDER_COLOR, DWMWA_COLOR_NONE, DWMWA_TRANSITIONS_FORCEDISABLED,
    DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_DONOTROUND, DwmExtendFrameIntoClientArea,
    DwmSetWindowAttribute,
};
use windows_sys::Win32::Graphics::Gdi::{
    CreateRectRgn, DeleteObject, GetMonitorInfoW, MONITOR_DEFAULTTONEAREST,
    MONITOR_DEFAULTTONULL, MONITOR_DEFAULTTOPRIMARY, MONITORINFO, MonitorFromPoint,
    MonitorFromWindow, SetWindowRgn,
};
use windows_sys::Win32::Security::{
    GetTokenInformation, TOKEN_ELEVATION, TOKEN_QUERY, TokenElevation,
};
use windows_sys::Win32::System::DataExchange::{
    AddClipboardFormatListener, RemoveClipboardFormatListener,
};
use windows_sys::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, KEY_READ, KEY_SET_VALUE, REG_SZ, REG_VALUE_TYPE, RegCloseKey,
    RegDeleteValueW, RegOpenKeyExW, RegQueryValueExW, RegSetValueExW,
};
use windows_sys::Win32::System::Threading::{
    CreateMutexW, GetCurrentProcess, OpenProcess, OpenProcessToken,
    PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW, SetProcessWorkingSetSize,
};
use windows_sys::Win32::UI::Controls::MARGINS;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYEVENTF_EXTENDEDKEY,
    KEYEVENTF_KEYUP, SendInput, VK_CONTROL, VK_LBUTTON, VK_LSHIFT, VK_LWIN, VK_R, VK_V,
};
use windows_sys::Win32::UI::Shell::{
    DragAcceptFiles, DragFinish, DragQueryFileW, HDROP, QUNS_PRESENTATION_MODE,
    QUNS_RUNNING_D3D_FULL_SCREEN, QUERY_USER_NOTIFICATION_STATE, SHQueryUserNotificationState,
    ShellExecuteW,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CallWindowProcW, ChangeWindowMessageFilterEx, DefWindowProcW, GA_ROOT, GWL_EXSTYLE, GWL_STYLE,
    GWLP_WNDPROC, GetAncestor, GetClassNameW, GetCursorPos, GetDesktopWindow, GetForegroundWindow,
    GetShellWindow, GetSystemMetrics, GetWindowLongPtrW, GetWindowRect, GetWindowThreadProcessId,
    HWND_TOPMOST, IsIconic, IsWindowVisible, MA_NOACTIVATE, MSGFLT_ALLOW, SM_CXSCREEN, SM_CYSCREEN,
    SW_HIDE, SW_SHOWNORMAL, SW_SHOWNOACTIVATE, SWP_FRAMECHANGED, SWP_NOACTIVATE, SWP_NOMOVE,
    SWP_NOSIZE, SWP_NOZORDER, SetWindowLongPtrW, SetWindowPos, ShowWindow, WM_CLIPBOARDUPDATE,
    WM_DROPFILES, WM_MOUSEACTIVATE, WM_NCACTIVATE, WM_NCPAINT, WNDPROC, WS_BORDER, WS_CAPTION,
    WS_CLIPCHILDREN, WS_CLIPSIBLINGS, WS_DLGFRAME, WS_EX_APPWINDOW, WS_EX_NOACTIVATE,
    WS_EX_TOOLWINDOW, WS_MAXIMIZEBOX, WS_MINIMIZEBOX, WS_POPUP, WS_SYSMENU, WS_THICKFRAME,
    WS_VISIBLE,
};
use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};

pub const WINDOW_W: f64 = 740.0;
pub const WINDOW_H: f64 = 380.0;

const COLLAPSED_PILL_W: f64 = 256.0;
const COLLAPSED_PILL_H: f64 = 40.0;
const COLLAPSED_REGION_W: f64 = 276.0;
const COLLAPSED_REGION_H: f64 = 54.0;
const WIDE_PILL_W: f64 = 330.0;
const WIDE_PILL_H: f64 = 44.0;
const WIDE_REGION_W: f64 = 350.0;
const WIDE_REGION_H: f64 = 58.0;
const EXPANDED_CARD_W: f64 = 720.0;
const EXPANDED_CARD_H: f64 = 360.0;

const COLLAPSED_HITBOX_PAD: f64 = 6.0;
const EXPANDED_HITBOX_PAD: f64 = 10.0;
const MAGNETIC_SNAP_LOGICAL: f64 = 24.0;

/// Window top offset in logical pixels; combined with the card's 4px inner top
/// padding this places the notch ~8px below the top edge of the monitor.
const WINDOW_TOP_MARGIN_LOGICAL: f64 = 4.0;
const CARD_INNER_TOP_LOGICAL: f64 = 4.0;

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
/// top-left corner `(px_x, px_y)` of the constant `740x380` OS window.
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
static DRAG_ACTIVE: AtomicBool = AtomicBool::new(false);
static DRAG_RELEASED_SIGNAL: AtomicBool = AtomicBool::new(false);
static CLIPBOARD_DIRTY: AtomicBool = AtomicBool::new(false);
static CLIPBOARD_LISTENER_HWND: AtomicIsize = AtomicIsize::new(0);
static SHELF_DIRTY: AtomicBool = AtomicBool::new(false);
static POWER_DIRTY: AtomicBool = AtomicBool::new(false);
static WAKE_RECOVERY_DIRTY: AtomicBool = AtomicBool::new(false);
static DROPPED_PATHS: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());

const WM_COPYGLOBALDATA: u32 = 0x0049;
const WM_DISPLAYCHANGE_MSG: u32 = 0x007E;
const WM_MOUSEMOVE_MSG: u32 = 0x0200;
const WM_LBUTTONUP_MSG: u32 = 0x0202;
const WM_POWERBROADCAST_MSG: u32 = 0x0218;
const PBT_APMRESUMESUSPEND_FLAG: usize = 0x0007;
const PBT_APMPOWERSTATUSCHANGE_FLAG: usize = 0x000A;
const PBT_APMRESUMEAUTOMATIC_FLAG: usize = 0x0012;
const MK_LBUTTON_FLAG: usize = 0x0001;

pub fn take_power_dirty() -> bool {
    POWER_DIRTY.swap(false, Ordering::AcqRel)
}

pub fn take_wake_recovery_dirty() -> bool {
    WAKE_RECOVERY_DIRTY.swap(false, Ordering::AcqRel)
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

unsafe extern "system" fn notch_wndproc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_NCACTIVATE => 1,
        WM_NCPAINT => 0,
        WM_MOUSEACTIVATE => MA_NOACTIVATE as LRESULT,
        WM_CLIPBOARDUPDATE => {
            CLIPBOARD_DIRTY.store(true, Ordering::Release);
            0
        }
        WM_POWERBROADCAST_MSG => {
            if wparam == PBT_APMPOWERSTATUSCHANGE_FLAG {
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
        WM_DISPLAYCHANGE_MSG => {
            WAKE_RECOVERY_DIRTY.store(true, Ordering::Release);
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

/// Applies `WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE` (clears `WS_EX_APPWINDOW`),
/// strips native caption/border styles from `GWL_STYLE`, subclasses `GWLP_WNDPROC`
/// to suppress `WM_NCACTIVATE`/`WM_NCPAINT` title-bar flashes, disables Windows 11
/// DWM border/rounding/transitions, and positions the constant-size `740x380` window.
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

                // Enable native WM_DROPFILES intake + UIPI-safe message filter
                DragAcceptFiles(hwnd, 1);
                ChangeWindowMessageFilterEx(hwnd, WM_DROPFILES, MSGFLT_ALLOW, null_mut());
                ChangeWindowMessageFilterEx(hwnd, WM_COPYGLOBALDATA, MSGFLT_ALLOW, null_mut());

                let border_color: u32 = DWMWA_COLOR_NONE;
                let corner_pref: u32 = DWMWCP_DONOTROUND as u32;
                let disable_transitions: i32 = 1;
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

/// Positions the constant `740x380` OS window centered horizontally at `anchor_x`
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
}

/// Tracks the current Win32 `SetWindowRgn` state (`0 = unset, 1 = compact, 2 = full, 3 = wide, 4 = hidden`)
/// so `SetWindowRgn` is strictly invoked only on actual state transitions.
static HIT_REGION_STATE: AtomicU8 = AtomicU8::new(0);

/// Clears the hit-test region so the full `740x380` transparent window accepts input.
pub fn clear_hit_region(window: &slint::Window) {
    set_hit_region_mode(window, HitRegionMode::Full);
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

/// Applies a discrete hit-test region (`CompactPill` ~276x54, `WidePill` ~350x58, `Full`, or empty `Hidden` `0x0`).
/// Passes `bRedraw = 0` to `SetWindowRgn` and guards against redundant updates.
pub fn set_hit_region_mode(window: &slint::Window, mode: HitRegionMode) {
    let target_state = mode as u8;
    if HIT_REGION_STATE.load(Ordering::Relaxed) == target_state {
        return;
    }

    window.with_winit_window(|winit_win| {
        let Some(hwnd) = extract_hwnd(winit_win) else {
            return;
        };

        unsafe {
            match mode {
                HitRegionMode::CompactPill | HitRegionMode::WidePill => {
                    let scale = winit_win.scale_factor();
                    let win_w = (WINDOW_W * scale).round() as i32;
                    let (rw, rh) = if mode == HitRegionMode::WidePill {
                        (WIDE_REGION_W, WIDE_REGION_H)
                    } else {
                        (COLLAPSED_REGION_W, COLLAPSED_REGION_H)
                    };
                    let reg_w = (rw * scale).round() as i32;
                    let reg_h = (rh * scale).round() as i32;
                    let left = (win_w - reg_w) / 2;
                    let rgn = CreateRectRgn(left, 0, left + reg_w, reg_h);
                    if !rgn.is_null() {
                        if SetWindowRgn(hwnd, rgn, 0) == 0 {
                            DeleteObject(rgn);
                        } else {
                            HIT_REGION_STATE.store(target_state, Ordering::Relaxed);
                        }
                    }
                }
                HitRegionMode::Full => {
                    SetWindowRgn(hwnd, null_mut(), 0);
                    HIT_REGION_STATE.store(target_state, Ordering::Relaxed);
                }
                HitRegionMode::Hidden => {
                    let rgn = CreateRectRgn(0, 0, 0, 0);
                    if !rgn.is_null() {
                        if SetWindowRgn(hwnd, rgn, 0) == 0 {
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

/// Recovers DWM glass frame, topmost z-order, discrete `CompactPill` hit region,
/// and `femtovg` surface repaint after system sleep resume or display change.
pub fn recover_window_after_wake(window: &slint::Window) {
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
                    SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_FRAMECHANGED,
                );
            }
        }
    });
    HIT_REGION_STATE.store(0, Ordering::Relaxed);
    set_hit_region_mode(window, HitRegionMode::CompactPill);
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

/// Computes the exact physical-pixel hitboxes centered at `(anchor_x, anchor_y)`
/// for the collapsed pill (compact `256x40` or wide `330x44`, + ~6px pad) and expanded card (`720x360` + ~10px pad).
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
/// Returns `None` if another instance of NotchRS is already running.
pub fn acquire_single_instance_guard() -> Option<SingleInstanceGuard> {
    let name: Vec<u16> = "Local\\notchrs_single_instance_mutex\0"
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
const RUN_VALUE_NAME: &str = "notchrs";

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
