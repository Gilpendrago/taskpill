use core::mem::size_of;
use core::ptr::{null, null_mut};
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::Duration;

use slint::{ComponentHandle, Timer, TimerMode};
use windows_sys::Win32::Foundation::{ERROR_NO_MORE_ITEMS, ERROR_SUCCESS};
use windows_sys::Win32::System::Power::{GetSystemPowerStatus, SYSTEM_POWER_STATUS};
use windows_sys::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, KEY_READ, REG_QWORD, REG_VALUE_TYPE, RegCloseKey, RegEnumKeyExW,
    RegOpenKeyExW, RegQueryValueExW,
};

use crate::{AppWindow, win32};

// Helper macro to keep UTF-16 literals compact without runtime allocations.
macro_rules! wide_null {
    ($s:literal) => {
        const {
            let bytes = $s.as_bytes();
            let mut buf = [0u16; $s.len() + 1];
            let mut i = 0;
            while i < bytes.len() {
                buf[i] = bytes[i] as u16;
                i += 1;
            }
            buf
        }
    };
}

const MIC_CONSENT_SUBKEY: &[u16] = &wide_null!(
    "SOFTWARE\\Microsoft\\Windows\\CurrentVersion\\CapabilityAccessManager\\ConsentStore\\microphone"
);
const MIC_NONPACKAGED_SUBKEY: &[u16] = &wide_null!(
    "SOFTWARE\\Microsoft\\Windows\\CurrentVersion\\CapabilityAccessManager\\ConsentStore\\microphone\\NonPackaged"
);
const NONPACKAGED_NAME: &str = "NonPackaged";
const VAL_LAST_START: &[u16] = &wide_null!("LastUsedTimeStart");
const VAL_LAST_STOP: &[u16] = &wide_null!("LastUsedTimeStop");

const BANNER_DURATION: Duration = Duration::from_millis(3500);

/// Checks a single microphone ConsentStore subkey for `LastUsedTimeStart > 0 && LastUsedTimeStop == 0`.
unsafe fn subkey_has_active_mic(parent: HKEY, name_ptr: *const u16) -> bool {
    let mut child: HKEY = null_mut();
    if unsafe { RegOpenKeyExW(parent, name_ptr, 0, KEY_READ, &mut child) } != ERROR_SUCCESS {
        return false;
    }

    let start = unsafe { query_u64_value(child, VAL_LAST_START) }.unwrap_or(0);
    let active = if start > 0 {
        let stop = unsafe { query_u64_value(child, VAL_LAST_STOP) }.unwrap_or(0);
        stop == 0
    } else {
        false
    };

    unsafe {
        RegCloseKey(child);
    }
    active
}

unsafe fn query_u64_value(hkey: HKEY, name: &[u16]) -> Option<u64> {
    let mut val_type: REG_VALUE_TYPE = 0;
    let mut value: u64 = 0;
    let mut cb_data: u32 = size_of::<u64>() as u32;
    let err = unsafe {
        RegQueryValueExW(
            hkey,
            name.as_ptr(),
            null(),
            &mut val_type,
            (&mut value as *mut u64).cast::<u8>(),
            &mut cb_data,
        )
    };
    if err == ERROR_SUCCESS && val_type == REG_QWORD && cb_data == size_of::<u64>() as u32 {
        Some(value)
    } else {
        None
    }
}

/// Scans a ConsentStore microphone registry key's immediate subkeys without heap allocations.
unsafe fn scan_consent_key(subkey_wide: &[u16], skip_nonpackaged: bool) -> bool {
    let mut hkey: HKEY = null_mut();
    if unsafe { RegOpenKeyExW(HKEY_CURRENT_USER, subkey_wide.as_ptr(), 0, KEY_READ, &mut hkey) }
        != ERROR_SUCCESS
    {
        return false;
    }

    let mut name_buf = [0u16; 260];
    let mut index: u32 = 0;
    let mut active = false;

    loop {
        let mut name_len: u32 = name_buf.len() as u32;
        let err = unsafe {
            RegEnumKeyExW(
                hkey,
                index,
                name_buf.as_mut_ptr(),
                &mut name_len,
                null(),
                null_mut(),
                null_mut(),
                null_mut(),
            )
        };
        index += 1;

        if err == ERROR_NO_MORE_ITEMS {
            break;
        }
        if err != ERROR_SUCCESS {
            continue;
        }

        if skip_nonpackaged && eq_utf16_ascii(&name_buf[..name_len as usize], NONPACKAGED_NAME) {
            continue;
        }

        if unsafe { subkey_has_active_mic(hkey, name_buf.as_ptr()) } {
            active = true;
            break;
        }
    }

    unsafe {
        RegCloseKey(hkey);
    }
    active
}

fn eq_utf16_ascii(slice: &[u16], ascii: &str) -> bool {
    if slice.len() != ascii.len() {
        return false;
    }
    slice
        .iter()
        .zip(ascii.bytes())
        .all(|(&w, b)| w < 128 && (w as u8).eq_ignore_ascii_case(&b))
}

/// Returns true if any packaged or non-packaged app currently holds an active microphone session.
pub fn is_mic_active() -> bool {
    unsafe {
        scan_consent_key(MIC_CONSENT_SUBKEY, true) || scan_consent_key(MIC_NONPACKAGED_SUBKEY, false)
    }
}

#[derive(Clone, Copy, Debug)]
pub struct PowerStatus {
    pub is_charging: bool,
    pub battery_percent: u8,
    pub has_battery: bool,
}

/// Reads Windows AC & battery state with zero overhead.
pub fn read_power_status() -> Option<PowerStatus> {
    let mut sps = SYSTEM_POWER_STATUS::default();
    let ok = unsafe { GetSystemPowerStatus(&mut sps) };
    if ok == 0 {
        return None;
    }
    let has_battery = sps.BatteryLifePercent != 255;
    let is_charging = sps.ACLineStatus == 1;
    let battery_percent = if has_battery {
        sps.BatteryLifePercent.min(100)
    } else {
        0
    };
    Some(PowerStatus {
        is_charging,
        battery_percent,
        has_battery,
    })
}

/// Lightweight UI-thread controller for live mic privacy dot & instant iPhone-style
/// charging / low-battery Dynamic Island banners (`WM_POWERBROADCAST` + 3s fallback).
pub struct StatusController {
    mic_timer: Timer,
    battery_timer: Timer,
    banner_timer: Rc<Timer>,
    last_mic_active: Cell<bool>,
    last_battery_pct: Cell<Option<u8>>,
    last_battery_low: Cell<bool>,
    prev_is_charging: Cell<Option<bool>>,
    low_banner_shown: Cell<bool>,
    on_live_state_changed: RefCell<Option<Rc<dyn Fn(&AppWindow)>>>,
}

impl StatusController {
    pub fn start(app: &AppWindow) -> Rc<Self> {
        let ctrl = Rc::new(Self {
            mic_timer: Timer::default(),
            battery_timer: Timer::default(),
            banner_timer: Rc::new(Timer::default()),
            last_mic_active: Cell::new(false),
            last_battery_pct: Cell::new(None),
            last_battery_low: Cell::new(false),
            prev_is_charging: Cell::new(None),
            low_banner_shown: Cell::new(false),
            on_live_state_changed: RefCell::new(None),
        });

        // Perform initial read immediately so dots/percent reflect real state right away
        ctrl.poll_mic(app);
        ctrl.poll_battery(app);

        {
            let weak = app.as_weak();
            let c = Rc::clone(&ctrl);
            ctrl.mic_timer
                .start(TimerMode::Repeated, Duration::from_millis(1500), move || {
                    if let Some(app) = weak.upgrade() {
                        if app.get_is_notch_visible() {
                            c.poll_mic(&app);
                        }
                    }
                });
        }

        {
            let weak = app.as_weak();
            let c = Rc::clone(&ctrl);
            ctrl.battery_timer
                .start(TimerMode::Repeated, Duration::from_secs(3), move || {
                    if let Some(app) = weak.upgrade() {
                        if app.get_is_notch_visible() {
                            c.poll_battery(&app);
                        }
                    }
                });
        }

        ctrl
    }

    pub fn set_on_live_state_changed(&self, cb: Rc<dyn Fn(&AppWindow)>) {
        *self.on_live_state_changed.borrow_mut() = Some(cb);
    }

    fn notify_live_changed(&self, app: &AppWindow) {
        if let Some(cb) = self.on_live_state_changed.borrow().as_ref() {
            cb(app);
        }
    }

    /// Called from the fast 24ms cursor poll loop to react immediately (0ms wait)
    /// whenever `WM_POWERBROADCAST (PBT_APMPOWERSTATUSCHANGE)` fires.
    pub fn poll_power_dirty(self: &Rc<Self>, app: &AppWindow) {
        if win32::take_power_dirty() {
            self.poll_battery(app);
        }
    }

    fn poll_mic(&self, app: &AppWindow) {
        let active = is_mic_active();
        if active != self.last_mic_active.replace(active) {
            app.set_mic_active(active);
        }
    }

    fn trigger_banner(self: &Rc<Self>, app: &AppWindow, charging: bool) {
        app.set_charging_banner_active(charging);
        app.set_low_battery_banner_active(!charging);
        self.notify_live_changed(app);

        let weak = app.as_weak();
        let ctrl = Rc::clone(self);
        self.banner_timer
            .start(TimerMode::SingleShot, BANNER_DURATION, move || {
                if let Some(app) = weak.upgrade() {
                    app.set_charging_banner_active(false);
                    app.set_low_battery_banner_active(false);
                    ctrl.notify_live_changed(&app);
                }
            });
    }

    fn poll_battery(self: &Rc<Self>, app: &AppWindow) {
        let Some(status) = read_power_status() else {
            return;
        };

        if !status.has_battery {
            if self.last_battery_low.replace(false) {
                app.set_battery_low(false);
            }
            self.prev_is_charging.set(Some(status.is_charging));
            return;
        }

        if self.last_battery_pct.replace(Some(status.battery_percent))
            != Some(status.battery_percent)
        {
            app.set_battery_percent(status.battery_percent as i32);
        }

        let low = !status.is_charging && status.battery_percent <= 20;
        if low != self.last_battery_low.replace(low) {
            app.set_battery_low(low);
        }

        let prev_charging = self.prev_is_charging.replace(Some(status.is_charging));

        // Reset low-battery one-shot when plugged in or charged above 20%
        if status.is_charging || status.battery_percent > 20 {
            self.low_banner_shown.set(false);
        }

        // Instant rising-edge charging banner (charger newly plugged in)
        if prev_charging == Some(false) && status.is_charging {
            self.trigger_banner(app, true);
            return;
        }

        // One-shot "Low Battery" banner when battery drops to <= 20% while unplugged
        if low && !self.low_banner_shown.replace(true) {
            self.trigger_banner(app, false);
        }
    }
}
