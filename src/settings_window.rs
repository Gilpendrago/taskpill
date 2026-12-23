use std::cell::RefCell;
use std::rc::Rc;

use slint::{CloseRequestResponse, ComponentHandle, SharedString, Timer, TimerMode};

use crate::{AppWindow, SettingsWindow, config, stats, taskbar, win32};

pub struct SettingsCallbacks {
    pub on_select_theme: Rc<dyn Fn(i32)>,
    pub on_corner_roundness: Rc<dyn Fn(f32)>,
    pub on_glass_tint: Rc<dyn Fn(f32)>,
    pub on_fullscreen_auto_hide: Rc<dyn Fn(bool)>,
    pub on_pill_scroll_mode: Rc<dyn Fn(i32)>,
    pub on_pill_media_art: Rc<dyn Fn(bool)>,
    pub on_charging_animation: Rc<dyn Fn(bool)>,
    pub on_reset_pill_position: Rc<dyn Fn()>,
    pub on_taskbar_changed: Rc<dyn Fn()>,
    pub on_start_with_windows: Rc<dyn Fn(bool)>,
    pub on_weather_set_city: Rc<dyn Fn(String)>,
    pub on_weather_auto_detect: Rc<dyn Fn()>,
    pub on_weather_unit_changed: Rc<dyn Fn(bool)>,
    pub on_show_notifications: Rc<dyn Fn(bool)>,
    pub on_request_quit: Rc<dyn Fn()>,
}

/// On-demand Settings window controller.
/// Holds `Option<SettingsWindow>` which is strictly `None` at startup and dropped immediately
/// when closed, ensuring 0 MB idle RAM overhead.
pub struct SettingsWindowController {
    handle: RefCell<Option<SettingsWindow>>,
    ram_timer: Timer,
    config_state: Rc<RefCell<config::AppConfig>>,
    app_weak: slint::Weak<AppWindow>,
}

impl SettingsWindowController {
    pub fn new(
        app_weak: slint::Weak<AppWindow>,
        config_state: Rc<RefCell<config::AppConfig>>,
    ) -> Rc<Self> {
        Rc::new(Self {
            handle: RefCell::new(None),
            ram_timer: Timer::default(),
            config_state,
            app_weak,
        })
    }

    pub fn open_or_focus(self: &Rc<Self>, cbs: &SettingsCallbacks) {
        if let Some(existing) = self.handle.borrow().as_ref() {
            self.sync_from_state(existing);
            win32::bring_window_to_foreground(existing.window());
            return;
        }

        let Ok(win) = SettingsWindow::new() else {
            return;
        };

        self.sync_from_state(&win);

        // Wire callbacks
        {
            let cb = cbs.on_select_theme.clone();
            win.on_select_theme(move |id| cb(id));
        }
        {
            let cb = cbs.on_corner_roundness.clone();
            win.on_corner_roundness_changed(move |v| cb(v));
        }
        {
            let cb = cbs.on_glass_tint.clone();
            win.on_glass_tint_changed(move |v| cb(v));
        }
        {
            let cb = cbs.on_fullscreen_auto_hide.clone();
            win.on_fullscreen_auto_hide_toggled(move |v| cb(v));
        }
        {
            let cb = cbs.on_pill_scroll_mode.clone();
            win.on_pill_scroll_mode_changed(move |id| cb(id));
        }
        {
            let cb = cbs.on_pill_media_art.clone();
            win.on_pill_media_art_toggled(move |v| cb(v));
        }
        {
            let cb = cbs.on_charging_animation.clone();
            win.on_charging_animation_toggled(move |v| cb(v));
        }
        {
            let cb = cbs.on_reset_pill_position.clone();
            win.on_reset_pill_position(move || cb());
        }
        {
            let cfg_rc = self.config_state.clone();
            let cb = cbs.on_taskbar_changed.clone();
            let win_weak = win.as_weak();
            win.on_taskbar_style_changed(move |style_id| {
                let slug = config::taskbar_id_to_style(style_id);
                {
                    let mut cfg = cfg_rc.borrow_mut();
                    cfg.taskbar_style = slug.to_string();
                    config::save_config(&cfg);
                }
                cb();
                if let Some(w) = win_weak.upgrade() {
                    w.set_taskbar_status_msg(SharedString::from(taskbar::last_status_note()));
                }
                let win_weak_delayed = win_weak.clone();
                Timer::single_shot(std::time::Duration::from_millis(350), move || {
                    if let Some(w) = win_weak_delayed.upgrade() {
                        w.set_taskbar_status_msg(SharedString::from(taskbar::last_status_note()));
                    }
                });
            });
        }
        {
            let cfg_rc = self.config_state.clone();
            let cb = cbs.on_taskbar_changed.clone();
            win.on_taskbar_opacity_changed(move |val| {
                let clamped = val.clamp(0.0, 100.0);
                {
                    let mut cfg = cfg_rc.borrow_mut();
                    cfg.taskbar_opacity = clamped;
                    config::save_config(&cfg);
                }
                cb();
            });
        }
        {
            let cfg_rc = self.config_state.clone();
            let cb = cbs.on_taskbar_changed.clone();
            win.on_taskbar_dynamic_maximized_toggled(move |v| {
                {
                    let mut cfg = cfg_rc.borrow_mut();
                    cfg.taskbar_dynamic_maximized = v;
                    config::save_config(&cfg);
                }
                cb();
            });
        }
        {
            let cfg_rc = self.config_state.clone();
            let cb = cbs.on_taskbar_changed.clone();
            win.on_taskbar_autohide_max_toggled(move |v| {
                {
                    let mut cfg = cfg_rc.borrow_mut();
                    cfg.taskbar_autohide_max = v;
                    config::save_config(&cfg);
                }
                cb();
            });
        }
        {
            let win_weak = win.as_weak();
            win.on_classic_menu_toggled(move |v| {
                let _ = taskbar::set_classic_context_menu_enabled(v);
                if let Some(w) = win_weak.upgrade() {
                    w.set_classic_context_menu(taskbar::is_classic_context_menu_enabled());
                }
            });
        }
        win.on_restart_explorer(|| {
            taskbar::restart_explorer();
        });
        {
            let cb = cbs.on_start_with_windows.clone();
            let win_weak = win.as_weak();
            win.on_start_with_windows_toggled(move |v| {
                cb(v);
                if let Some(w) = win_weak.upgrade() {
                    w.set_start_with_windows(win32::is_autostart_enabled());
                }
            });
        }
        {
            let cb = cbs.on_weather_set_city.clone();
            let win_weak = win.as_weak();
            win.on_weather_set_city(move |city| {
                let trimmed = city.trim().to_string();
                if let Some(w) = win_weak.upgrade() {
                    if trimmed.is_empty() {
                        w.set_weather_status_msg(SharedString::from("Enter a city name first"));
                    } else {
                        w.set_weather_status_msg(SharedString::from("Searching..."));
                    }
                }
                if !trimmed.is_empty() {
                    cb(trimmed);
                }
            });
        }
        {
            let cb = cbs.on_weather_auto_detect.clone();
            let win_weak = win.as_weak();
            win.on_weather_auto_detect(move || {
                if let Some(w) = win_weak.upgrade() {
                    w.set_weather_status_msg(SharedString::from("Auto-detecting location..."));
                    w.set_weather_city_input(SharedString::from(""));
                }
                cb();
            });
        }
        {
            let cb = cbs.on_weather_unit_changed.clone();
            win.on_weather_unit_changed(move |f| cb(f));
        }
        {
            let cb = cbs.on_show_notifications.clone();
            win.on_show_notifications_toggled(move |v| cb(v));
        }
        win.on_open_github(|| {
            win32::open_url("https://github.com/Gilpendrago/Notchrs");
        });
        {
            let cb = cbs.on_request_quit.clone();
            win.on_request_quit(move || cb());
        }

        // Destroy window handle cleanly on close without quitting main app
        {
            let ctrl_weak = Rc::downgrade(self);
            win.window().on_close_requested(move || {
                let ctrl_weak = ctrl_weak.clone();
                Timer::single_shot(std::time::Duration::from_millis(0), move || {
                    if let Some(ctrl) = ctrl_weak.upgrade() {
                        ctrl.close_and_drop();
                    }
                });
                CloseRequestResponse::HideWindow
            });
        }

        let _ = win.show();
        win32::set_window_dark_titlebar(win.window());
        win32::bring_window_to_foreground(win.window());

        // Refresh RAM readout every 1.5s strictly while Settings is open
        {
            let ctrl_weak = Rc::downgrade(self);
            self.ram_timer
                .start(TimerMode::Repeated, std::time::Duration::from_millis(1500), move || {
                    if let Some(ctrl) = ctrl_weak.upgrade() {
                        if let Some(w) = ctrl.handle.borrow().as_ref() {
                            w.set_notch_ram_text(format_ram_readout());
                            w.set_taskbar_status_msg(SharedString::from(
                                taskbar::last_status_note(),
                            ));
                        }
                    }
                });
        }

        *self.handle.borrow_mut() = Some(win);
    }

    pub fn close_and_drop(&self) {
        self.ram_timer.stop();
        let taken = self.handle.borrow_mut().take();
        drop(taken);
        win32::trim_working_set();
    }

    pub fn sync_theme_if_open(&self, theme_id: i32) {
        if let Some(w) = self.handle.borrow().as_ref() {
            w.set_theme_id(theme_id);
        }
    }

    pub fn sync_fullscreen_auto_hide_if_open(&self, enabled: bool) {
        if let Some(w) = self.handle.borrow().as_ref() {
            w.set_fullscreen_auto_hide(enabled);
        }
    }

    pub fn sync_start_with_windows_if_open(&self, enabled: bool) {
        if let Some(w) = self.handle.borrow().as_ref() {
            w.set_start_with_windows(enabled);
        }
    }

    pub fn sync_weather_if_open(&self, city: &str, status_msg: Option<&str>) {
        if let Some(w) = self.handle.borrow().as_ref() {
            w.set_weather_current_city(SharedString::from(city));
            if let Some(msg) = status_msg {
                w.set_weather_status_msg(SharedString::from(msg));
            }
        }
    }

    fn sync_from_state(&self, win: &SettingsWindow) {
        let cfg = self.config_state.borrow();
        win.set_theme_id(cfg.theme_id());
        win.set_corner_roundness(cfg.corner_roundness);
        win.set_glass_tint_opacity(cfg.glass_tint_opacity);
        win.set_fullscreen_auto_hide(cfg.fullscreen_auto_hide);
        win.set_pill_scroll_mode(config::pill_scroll_mode_to_id(&cfg.pill_scroll_mode));
        win.set_pill_media_art(cfg.pill_media_art);
        win.set_charging_animation(cfg.charging_animation);
        win.set_taskbar_style(config::taskbar_style_to_id(&cfg.taskbar_style));
        win.set_taskbar_opacity(cfg.taskbar_opacity);
        win.set_taskbar_dynamic_maximized(cfg.taskbar_dynamic_maximized);
        win.set_taskbar_status_msg(SharedString::from(taskbar::last_status_note()));
        win.set_taskbar_autohide_max(cfg.taskbar_autohide_max);
        win.set_classic_context_menu(taskbar::is_classic_context_menu_enabled());
        win.set_start_with_windows(win32::is_autostart_enabled());
        let city = self
            .app_weak
            .upgrade()
            .map(|a| a.get_weather_city().to_string())
            .filter(|s| !s.is_empty())
            .or_else(|| cfg.weather_custom_city.clone())
            .or_else(|| cfg.weather_city.clone())
            .unwrap_or_default();
        win.set_weather_current_city(SharedString::from(city));
        win.set_weather_is_fahrenheit(cfg.is_fahrenheit());
        win.set_show_notifications(cfg.show_notifications);
        win.set_notch_ram_text(format_ram_readout());
    }
}

fn format_ram_readout() -> SharedString {
    match stats::read_process_private_mb() {
        Some(mb) => SharedString::from(format!("{mb} MB")),
        None => SharedString::from("-- MB"),
    }
}
