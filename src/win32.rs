use slint::winit_030::{WinitWindowAccessor, winit};
use windows_sys::Win32::Foundation::{HWND, POINT, RECT};
use windows_sys::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITOR_DEFAULTTOPRIMARY, MONITORINFO,
    MonitorFromPoint,
};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_LBUTTON};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    GWL_EXSTYLE, GetCursorPos, GetSystemMetrics, GetWindowLongPtrW, HWND_TOPMOST, SM_CXSCREEN,
    SM_CYSCREEN, SW_HIDE, SW_SHOWNOACTIVATE, SWP_FRAMECHANGED, SWP_NOACTIVATE, SWP_NOMOVE,
    SWP_NOSIZE, SWP_NOZORDER, SetWindowLongPtrW, SetWindowPos, ShowWindow, WS_EX_APPWINDOW,
    WS_EX_TOOLWINDOW,
};
use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};

pub const COLLAPSED_WIN_W: f64 = 240.0;
pub const COLLAPSED_WIN_H: f64 = 48.0;
pub const EXPANDED_WIN_W: f64 = 580.0;
pub const EXPANDED_WIN_H: f64 = 330.0;

const COLLAPSED_PILL_W: f64 = 220.0;
const COLLAPSED_PILL_H: f64 = 36.0;
const EXPANDED_CARD_W: f64 = 560.0;
const EXPANDED_CARD_H: f64 = 310.0;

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

/// Clamps `(raw_x, raw_y)` inside the nearest monitor's work-area bounds and
/// applies a gentle magnetic snap when within ~24px of top-center.
pub fn clamp_and_snap_anchor(window: &slint::Window, raw_x: i32, raw_y: i32) -> (i32, i32) {
    window
        .with_winit_window(|winit_win| {
            let (default_x, default_y, primary_scale) = primary_anchor_geometry(winit_win);
            let scale = winit_win.scale_factor();
            let work = work_area_at_point(raw_x, raw_y, false);

            let half_pill = ((COLLAPSED_WIN_W * 0.5) * scale).round() as i32;
            let pill_win_h = (COLLAPSED_WIN_H * scale).round() as i32;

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

/// Computes `(px_x, px_y, px_w, px_h)` for the OS window around `(anchor_x, anchor_y)`,
/// keeping the expanded window inside the monitor work-area bounds without clipping.
fn compute_window_rect(
    winit_win: &winit::window::Window,
    anchor_x: i32,
    anchor_y: i32,
    is_large: bool,
) -> (i32, i32, i32, i32) {
    let scale = winit_win.scale_factor();
    let (logical_w, logical_h) = if is_large {
        (EXPANDED_WIN_W, EXPANDED_WIN_H)
    } else {
        (COLLAPSED_WIN_W, COLLAPSED_WIN_H)
    };
    let px_w = (logical_w * scale).round() as i32;
    let px_h = (logical_h * scale).round() as i32;

    let work = work_area_at_point(anchor_x, anchor_y, false);
    let raw_x = anchor_x - px_w / 2;
    let raw_y = anchor_y;

    let min_x = work.left;
    let max_x = (work.right - px_w).max(min_x);
    let min_y = work.top;
    let max_y = (work.bottom - px_h).max(min_y);

    (raw_x.clamp(min_x, max_x), raw_y.clamp(min_y, max_y), px_w, px_h)
}

/// Applies `WS_EX_TOOLWINDOW` (and clears `WS_EX_APPWINDOW`) so the floating
/// notch never appears in the Windows taskbar or Alt+Tab switcher.
/// Returns `Some((anchor_x, anchor_y))` once the underlying winit window exists.
pub fn try_configure_floating_window(window: &slint::Window) -> Option<(i32, i32)> {
    let mut configured = false;
    window.with_winit_window(|winit_win| {
        if let Some(hwnd) = extract_hwnd(winit_win) {
            unsafe {
                let ex_style = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
                let new_style = (ex_style | WS_EX_TOOLWINDOW as isize) & !(WS_EX_APPWINDOW as isize);
                SetWindowLongPtrW(hwnd, GWL_EXSTYLE, new_style);
                SetWindowPos(
                    hwnd,
                    HWND_TOPMOST,
                    0,
                    0,
                    0,
                    0,
                    SWP_NOACTIVATE | SWP_NOMOVE | SWP_NOSIZE | SWP_FRAMECHANGED,
                );
            }
            configured = true;
        }
    });
    if !configured {
        return None;
    }
    let anchor = default_anchor(window);
    position_and_resize_window(window, anchor.0, anchor.1, false);
    Some(anchor)
}

/// Atomically resizes and positions the OS window at `(anchor_x, anchor_y)` in
/// a single `SetWindowPos` call to avoid frame-to-frame flicker.
pub fn position_and_resize_window(
    window: &slint::Window,
    anchor_x: i32,
    anchor_y: i32,
    is_large: bool,
) {
    window.with_winit_window(|winit_win| {
        let Some(hwnd) = extract_hwnd(winit_win) else {
            return;
        };

        let (px_x, px_y, px_w, px_h) =
            compute_window_rect(winit_win, anchor_x, anchor_y, is_large);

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

/// Computes the exact physical-pixel hitboxes at `(anchor_x, anchor_y)` for both
/// the collapsed pill (`220x36` + ~6px pad) and expanded card (`460x250` + ~10px pad).
pub fn notch_hitboxes(
    window: &slint::Window,
    anchor_x: i32,
    anchor_y: i32,
) -> Option<(ScreenRect, ScreenRect)> {
    window.with_winit_window(|winit_win| {
        let scale = winit_win.scale_factor();
        let work = work_area_at_point(anchor_x, anchor_y, false);

        // Collapsed pill rect inside the 240x48 window
        let (col_win_x, col_win_y, col_win_w, _) =
            compute_window_rect(winit_win, anchor_x, anchor_y, false);
        let pill_w = (COLLAPSED_PILL_W * scale).round() as i32;
        let pill_h = (COLLAPSED_PILL_H * scale).round() as i32;
        let pill_pad = (COLLAPSED_HITBOX_PAD * scale).round() as i32;
        let pill_left = col_win_x + (col_win_w - pill_w) / 2;
        let pill_top = col_win_y + (CARD_INNER_TOP_LOGICAL * scale).round() as i32;
        let collapsed_rect = ScreenRect {
            left: pill_left - pill_pad,
            top: (pill_top - pill_pad).max(work.top),
            right: pill_left + pill_w + pill_pad,
            bottom: pill_top + pill_h + pill_pad,
        };

        // Expanded card rect inside the 480x280 window
        let (exp_win_x, exp_win_y, exp_win_w, _) =
            compute_window_rect(winit_win, anchor_x, anchor_y, true);
        let card_w = (EXPANDED_CARD_W * scale).round() as i32;
        let card_h = (EXPANDED_CARD_H * scale).round() as i32;
        let card_pad = (EXPANDED_HITBOX_PAD * scale).round() as i32;
        let card_left = exp_win_x + (exp_win_w - card_w) / 2;
        let card_top = exp_win_y + (CARD_INNER_TOP_LOGICAL * scale).round() as i32;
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
