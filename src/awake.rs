use std::cell::Cell;
use std::rc::Rc;
use std::time::{Duration, Instant};

use slint::{ComponentHandle, SharedString, Timer, TimerMode};
use windows_sys::Win32::System::Power::{
    ES_CONTINUOUS, ES_DISPLAY_REQUIRED, ES_SYSTEM_REQUIRED, SetThreadExecutionState,
};

use crate::AppWindow;

/// Returns the duration in seconds for a Keep Awake mode chip, or `None` for indefinite (`∞`).
pub fn mode_duration_secs(mode: i32) -> Option<u64> {
    match mode {
        1 => Some(30 * 60),
        2 => Some(60 * 60),
        3 => Some(120 * 60),
        _ => None, // 0 = Indefinite (∞)
    }
}

pub fn format_remaining(secs: u64) -> String {
    if secs >= 3600 {
        let h = secs / 3600;
        let m = (secs % 3600).div_ceil(60);
        if m == 60 {
            format!("{}h left", h + 1)
        } else if m == 0 {
            format!("{h}h left")
        } else {
            format!("{h}h {m}m left")
        }
    } else if secs >= 60 {
        format!("{}m left", secs.div_ceil(60))
    } else {
        format!("{secs}s left")
    }
}

fn apply_execution_state(active: bool) {
    let flags = if active {
        ES_CONTINUOUS | ES_DISPLAY_REQUIRED | ES_SYSTEM_REQUIRED
    } else {
        ES_CONTINUOUS
    };
    unsafe {
        SetThreadExecutionState(flags);
    }
}

/// Native Win32 Caffeine utility (`SetThreadExecutionState`, zero CPU when idle).
pub struct KeepAwakeController {
    active: Cell<bool>,
    mode: Cell<i32>, // 0 = ∞, 1 = 30m, 2 = 1h, 3 = 2h
    deadline: Cell<Option<Instant>>,
    timer: Timer,
}

impl KeepAwakeController {
    pub fn new() -> Rc<Self> {
        Rc::new(Self {
            active: Cell::new(false),
            mode: Cell::new(0),
            deadline: Cell::new(None),
            timer: Timer::default(),
        })
    }

    pub fn sync_ui(&self, app: &AppWindow) {
        let active = self.active.get();
        let mode = self.mode.get();
        app.set_keep_awake_on(active);
        app.set_keep_awake_mode(mode);

        let status_text = if !active {
            "Normal sleep".to_string()
        } else if let Some(dl) = self.deadline.get() {
            let now = Instant::now();
            if now >= dl {
                "Normal sleep".to_string()
            } else {
                let secs = dl.duration_since(now).as_secs();
                format!("Screen stays on · {}", format_remaining(secs))
            }
        } else {
            "Screen stays on · Indefinite".to_string()
        };
        app.set_keep_awake_status(SharedString::from(status_text));
    }

    fn arm_timer(self: &Rc<Self>, app: &AppWindow) {
        self.timer.stop();
        if !self.active.get() || self.deadline.get().is_none() {
            return;
        }
        let weak = app.as_weak();
        let ctrl = Rc::clone(self);
        self.timer
            .start(TimerMode::Repeated, Duration::from_secs(1), move || {
                let Some(app) = weak.upgrade() else {
                    ctrl.timer.stop();
                    return;
                };
                if !ctrl.active.get() {
                    ctrl.timer.stop();
                    return;
                }
                if let Some(dl) = ctrl.deadline.get() {
                    if Instant::now() >= dl {
                        ctrl.set_off(&app);
                        return;
                    }
                }
                ctrl.sync_ui(&app);
            });
    }

    fn set_on(self: &Rc<Self>, app: &AppWindow) {
        self.active.set(true);
        let dl = mode_duration_secs(self.mode.get())
            .map(|secs| Instant::now() + Duration::from_secs(secs));
        self.deadline.set(dl);
        apply_execution_state(true);
        self.sync_ui(app);
        self.arm_timer(app);
    }

    fn set_off(&self, app: &AppWindow) {
        self.active.set(false);
        self.deadline.set(None);
        self.timer.stop();
        apply_execution_state(false);
        self.sync_ui(app);
    }

    pub fn toggle(self: &Rc<Self>, app: &AppWindow) {
        if self.active.get() {
            self.set_off(app);
        } else {
            self.set_on(app);
        }
    }

    pub fn select_mode(self: &Rc<Self>, app: &AppWindow, mode: i32) {
        let clamped = mode.clamp(0, 3);
        self.mode.set(clamped);
        if self.active.get() {
            // Restart timer immediately for the newly chosen duration
            let dl = mode_duration_secs(clamped)
                .map(|secs| Instant::now() + Duration::from_secs(secs));
            self.deadline.set(dl);
            apply_execution_state(true);
            self.arm_timer(app);
        }
        self.sync_ui(app);
    }

    /// Restores normal Windows sleep behavior immediately (called on Quit/shutdown).
    pub fn release(&self) {
        self.active.set(false);
        self.deadline.set(None);
        self.timer.stop();
        apply_execution_state(false);
    }
}

impl Drop for KeepAwakeController {
    fn drop(&mut self) {
        if self.active.get() {
            apply_execution_state(false);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn modes_and_remaining_format() {
        assert_eq!(mode_duration_secs(0), None);
        assert_eq!(mode_duration_secs(1), Some(1800));
        assert_eq!(mode_duration_secs(2), Some(3600));
        assert_eq!(mode_duration_secs(3), Some(7200));

        assert_eq!(format_remaining(45), "45s left");
        assert_eq!(format_remaining(3480), "58m left");
        assert_eq!(format_remaining(3600), "1h left");
        assert_eq!(format_remaining(4320), "1h 12m left");
    }
}
