use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::Duration;

use slint::{ComponentHandle, SharedString, Timer, TimerMode};

use crate::{GameHudWindow, config, fps, stats, win32};

const BAR_HEIGHT: f64 = 38.0;
const BAR_RADIUS: f64 = 19.0;
const STACK_WIDTH: f64 = 180.0;
const STACK_RADIUS: f64 = 14.0;
const STACK_FPS_ROW_H: f64 = 26.0;
const STACK_BAR_ROW_H: f64 = 32.0;

/// On-demand, 100% click-through In-Game Performance HUD controller.
/// `handle` is strictly `None` when hidden so idle RAM overhead stays unchanged.
pub struct GameHudController {
    handle: RefCell<Option<GameHudWindow>>,
    configured: Cell<bool>,
    topmost_timer: Timer,
    config_state: Rc<RefCell<config::AppConfig>>,
    last_dims: Cell<(f64, f64, f64)>,
    last_show_fps: Cell<bool>,
    last_has_temp: Cell<bool>,
    in_fullscreen: Cell<bool>,
}

impl GameHudController {
    pub fn new(config_state: Rc<RefCell<config::AppConfig>>) -> Rc<Self> {
        Rc::new(Self {
            handle: RefCell::new(None),
            configured: Cell::new(false),
            topmost_timer: Timer::default(),
            config_state,
            last_dims: Cell::new((0.0, 0.0, 0.0)),
            last_show_fps: Cell::new(false),
            last_has_temp: Cell::new(false),
            in_fullscreen: Cell::new(false),
        })
    }

    pub fn is_visible(&self) -> bool {
        self.handle.borrow().is_some()
    }

    pub fn set_in_fullscreen(&self, in_fs: bool) {
        let prev = self.in_fullscreen.replace(in_fs);
        if prev != in_fs {
            self.reposition_if_open();
        }
    }

    pub fn show(self: &Rc<Self>, in_fs: bool, initial_fps: fps::FpsReading) {
        self.in_fullscreen.set(in_fs);
        if self.handle.borrow().is_some() {
            self.sync_appearance_and_layout();
            self.apply_fps(initial_fps);
            self.assert_topmost();
            return;
        }

        let Ok(win) = GameHudWindow::new() else {
            return;
        };

        self.configured.set(false);
        self.last_dims.set((0.0, 0.0, 0.0));
        self.last_show_fps.set(self.config_state.borrow().hud_show_fps);

        let (w, h, r) = self.compute_dimensions(self.last_has_temp.get());
        self.apply_props_to_window(&win, w, h, r, initial_fps);

        let hud_opacity_01 = (self.config_state.borrow().hud_opacity.clamp(50.0, 100.0)) / 100.0;
        let _ = win.show();
        let configured = win32::configure_clickthrough_hud_window(win.window(), hud_opacity_01);
        self.configured.set(configured);
        self.position_and_region(&win, w, h, r);
        win32::sync_hud_layered_style(win.window(), hud_opacity_01);
        self.last_dims.set((w, h, r));
        Self::sync_fps_self_rect(&win);

        *self.handle.borrow_mut() = Some(win);

        // Silent periodic Show-Desktop + WS_EX_LAYERED|TRANSPARENT guard (~450ms); never pokes fullscreen games
        let ctrl_weak = Rc::downgrade(self);
        self.topmost_timer
            .start(TimerMode::Repeated, Duration::from_millis(450), move || {
                let Some(ctrl) = ctrl_weak.upgrade() else {
                    return;
                };
                if win32::is_foreground_fullscreen_cached() {
                    return;
                }
                let borrow = ctrl.handle.borrow();
                let Some(w) = borrow.as_ref() else {
                    ctrl.topmost_timer.stop();
                    return;
                };
                let op = (ctrl.config_state.borrow().hud_opacity.clamp(50.0, 100.0)) / 100.0;
                if !ctrl.configured.get() {
                    if win32::configure_clickthrough_hud_window(w.window(), op) {
                        ctrl.configured.set(true);
                        let (lw, lh, lr) = ctrl.last_dims.get();
                        ctrl.position_and_region(w, lw, lh, lr);
                    }
                } else {
                    win32::ensure_hud_visible_topmost(w.window(), op);
                }
                Self::sync_fps_self_rect(w);
            });
    }

    pub fn hide(&self) {
        self.topmost_timer.stop();
        self.configured.set(false);
        self.last_dims.set((0.0, 0.0, 0.0));
        self.last_show_fps.set(false);
        fps::set_hud_rect(0, 0, 0, 0, false);
        let taken = self.handle.borrow_mut().take();
        if let Some(win) = taken {
            win32::uninstall_hud_wndproc(win.window());
            let _ = win.hide();
            drop(win);
        }
        win32::trim_working_set();
    }

    pub fn assert_topmost(&self) {
        if let Some(w) = self.handle.borrow().as_ref() {
            let op = (self.config_state.borrow().hud_opacity.clamp(50.0, 100.0)) / 100.0;
            win32::ensure_hud_visible_topmost(w.window(), op);
        }
    }

    pub fn recover_after_wake(&self) {
        if win32::is_foreground_fullscreen_cached() {
            return;
        }
        if let Some(w) = self.handle.borrow().as_ref() {
            let op = (self.config_state.borrow().hud_opacity.clamp(50.0, 100.0)) / 100.0;
            let (lw, lh, lr) = self.last_dims.get();
            self.position_and_region(w, lw, lh, lr);
            win32::ensure_hud_visible_topmost(w.window(), op);
            Self::sync_fps_self_rect(w);
            w.window().request_redraw();
        }
    }

    pub fn reposition_if_open(&self) {
        if let Some(w) = self.handle.borrow().as_ref() {
            let (lw, lh, lr) = self.last_dims.get();
            if lw > 0.0 && lh > 0.0 {
                self.position_and_region(w, lw, lh, lr);
                Self::sync_fps_self_rect(w);
            }
        }
    }

    pub fn sync_appearance_and_layout(&self) {
        let borrow = self.handle.borrow();
        let Some(win) = borrow.as_ref() else {
            return;
        };
        let cfg = self.config_state.borrow();
        let layout_mode = config::hud_layout_to_id(&cfg.hud_layout);
        let hud_opacity_01 = (cfg.hud_opacity.clamp(50.0, 100.0)) / 100.0;
        let show_fps_setting = cfg.hud_show_fps;
        let has_temp = self.last_has_temp.get();
        win.set_layout_mode(layout_mode);
        win.set_hud_opacity(hud_opacity_01);
        win.set_is_glass_theme(cfg.is_glass());
        win.set_hud_theme_id(config::hud_theme_to_id(&cfg.hud_theme));
        win.set_notch_theme_id(cfg.theme_id());
        win.set_hud_text_color_id(config::hud_text_color_to_id(&cfg.hud_text_color));
        win.set_hud_show_fps(show_fps_setting);
        win.set_show_cpu(cfg.hud_show_cpu);
        win.set_show_gpu(cfg.hud_show_gpu);
        win.set_show_temp(cfg.hud_show_temp);
        win.set_show_ram(cfg.hud_show_ram);
        drop(cfg);

        self.last_show_fps.set(show_fps_setting);
        let (w, h, r) = self.compute_dimensions(has_temp);
        win.set_hud_w(w as f32);
        win.set_hud_h(h as f32);
        win.set_hud_radius(r as f32);
        self.position_and_region(win, w, h, r);
        win32::sync_hud_layered_style(win.window(), hud_opacity_01);
        self.last_dims.set((w, h, r));
        Self::sync_fps_self_rect(win);
    }

    pub fn apply_stats(&self, snap: &stats::StatsSnapshot) {
        let borrow = self.handle.borrow();
        let Some(win) = borrow.as_ref() else {
            return;
        };

        if let Some(cpu_v) = snap.cpu_val {
            let v = cpu_v as i32;
            if win.get_cpu_val() != v {
                win.set_cpu_val(v);
                win.set_cpu_text(SharedString::from(format!("{cpu_v}%")));
            }
        }
        if let Some(cpu_r) = snap.cpu_ratio {
            if (win.get_cpu_ratio() - cpu_r).abs() > 0.002 {
                win.set_cpu_ratio(cpu_r);
            }
        }

        match snap.gpu_val {
            Some(gpu_v) => {
                let v = gpu_v as i32;
                if !win.get_has_gpu() {
                    win.set_has_gpu(true);
                }
                if win.get_gpu_val() != v {
                    win.set_gpu_val(v);
                    win.set_gpu_text(SharedString::from(format!("{gpu_v}%")));
                }
                if (win.get_gpu_ratio() - snap.gpu_ratio).abs() > 0.002 {
                    win.set_gpu_ratio(snap.gpu_ratio);
                }
            }
            None => {
                if win.get_has_gpu() {
                    win.set_has_gpu(false);
                    win.set_gpu_val(0);
                    win.set_gpu_ratio(snap.gpu_ratio);
                    win.set_gpu_text(SharedString::from("--%"));
                }
            }
        }

        let has_temp = snap.gpu_temp_c.is_some();
        match snap.gpu_temp_c {
            Some(tc) => {
                let v = tc as i32;
                if !win.get_has_temp() {
                    win.set_has_temp(true);
                }
                if win.get_temp_c() != v {
                    win.set_temp_c(v);
                    win.set_temp_text(SharedString::from(format!("{tc}°C")));
                }
            }
            None => {
                if win.get_has_temp() {
                    win.set_has_temp(false);
                    win.set_temp_c(0);
                    win.set_temp_text(SharedString::from(""));
                }
            }
        }

        if (win.get_ram_ratio() - snap.mem_ratio).abs() > 0.002 {
            win.set_ram_ratio(snap.mem_ratio);
        }
        let ram_str = format!("{:.1}G", snap.ram_used_gb);
        if win.get_ram_text().as_str() != ram_str.as_str() {
            win.set_ram_text(SharedString::from(ram_str));
        }

        if self.last_has_temp.replace(has_temp) != has_temp {
            let (w, h, r) = self.compute_dimensions(has_temp);
            if (w, h, r) != self.last_dims.get() {
                win.set_hud_w(w as f32);
                win.set_hud_h(h as f32);
                win.set_hud_radius(r as f32);
                self.position_and_region(win, w, h, r);
                self.last_dims.set((w, h, r));
                Self::sync_fps_self_rect(win);
            }
        }
    }

    pub fn apply_fps(&self, reading: fps::FpsReading) {
        let borrow = self.handle.borrow();
        let Some(win) = borrow.as_ref() else {
            return;
        };
        let show_setting = self.config_state.borrow().hud_show_fps;
        if reading.active && reading.fps > 0 {
            let fv = reading.fps as i32;
            let ft_str = format!("{:.1}ms", reading.frametime_ms);
            if win.get_fps_val() != fv {
                win.set_fps_val(fv);
                win.set_fps_text(SharedString::from(reading.fps.to_string()));
            }
            if win.get_frametime_text().as_str() != ft_str.as_str() {
                win.set_frametime_text(SharedString::from(ft_str));
            }
        } else if win.get_fps_val() != 0 {
            win.set_fps_val(0);
            win.set_fps_text(SharedString::from("--"));
            win.set_frametime_text(SharedString::from(""));
        }
        if win.get_hud_show_fps() != show_setting {
            win.set_hud_show_fps(show_setting);
        }

        if self.last_show_fps.replace(show_setting) != show_setting {
            let (w, h, r) = self.compute_dimensions(self.last_has_temp.get());
            win.set_hud_w(w as f32);
            win.set_hud_h(h as f32);
            win.set_hud_radius(r as f32);
            self.position_and_region(win, w, h, r);
            self.last_dims.set((w, h, r));
            Self::sync_fps_self_rect(win);
        }
    }

    fn sync_fps_self_rect(win: &GameHudWindow) {
        if let Some((l, t, r, b)) = win32::window_screen_rect(win.window()) {
            fps::set_hud_rect(l, t, r, b, true);
        }
    }

    fn apply_props_to_window(
        &self,
        win: &GameHudWindow,
        w: f64,
        h: f64,
        r: f64,
        initial_fps: fps::FpsReading,
    ) {
        let cfg = self.config_state.borrow();
        win.set_hud_w(w as f32);
        win.set_hud_h(h as f32);
        win.set_hud_radius(r as f32);
        win.set_layout_mode(config::hud_layout_to_id(&cfg.hud_layout));
        win.set_hud_opacity((cfg.hud_opacity.clamp(50.0, 100.0)) / 100.0);
        win.set_is_glass_theme(cfg.is_glass());
        win.set_hud_theme_id(config::hud_theme_to_id(&cfg.hud_theme));
        win.set_notch_theme_id(cfg.theme_id());
        win.set_hud_text_color_id(config::hud_text_color_to_id(&cfg.hud_text_color));
        win.set_hud_show_fps(cfg.hud_show_fps);
        win.set_show_cpu(cfg.hud_show_cpu);
        win.set_show_gpu(cfg.hud_show_gpu);
        win.set_show_temp(cfg.hud_show_temp);
        win.set_show_ram(cfg.hud_show_ram);
        if initial_fps.active && initial_fps.fps > 0 {
            win.set_fps_val(initial_fps.fps as i32);
            win.set_fps_text(SharedString::from(initial_fps.fps.to_string()));
            win.set_frametime_text(SharedString::from(format!(
                "{:.1}ms",
                initial_fps.frametime_ms
            )));
        } else {
            win.set_fps_val(0);
            win.set_fps_text(SharedString::from("--"));
            win.set_frametime_text(SharedString::from(""));
        }
    }

    fn compute_dimensions(&self, has_temp: bool) -> (f64, f64, f64) {
        let cfg = self.config_state.borrow();
        let layout_id = config::hud_layout_to_id(&cfg.hud_layout);
        let show_fps = cfg.hud_show_fps;
        let show_cpu = cfg.hud_show_cpu;
        let show_gpu = cfg.hud_show_gpu;
        let show_temp = cfg.hud_show_temp && has_temp;
        let show_gpu_slot = show_gpu || show_temp;
        let show_ram = cfg.hud_show_ram;
        drop(cfg);

        if layout_id == 1 {
            // Compact Stack (FPS row = 26px without bar; CPU/GPU/RAM rows = 32px with bar)
            let mut row_count = 0u32;
            let mut rows_h = 0.0;
            if show_fps {
                row_count += 1;
                rows_h += STACK_FPS_ROW_H;
            }
            let bar_rows = (show_cpu as u32) + (show_gpu_slot as u32) + (show_ram as u32);
            row_count += bar_rows;
            rows_h += (bar_rows as f64) * STACK_BAR_ROW_H;
            if row_count == 0 {
                return (STACK_WIDTH, 40.0, STACK_RADIUS);
            }
            let h = 20.0 + rows_h + ((row_count - 1) as f64) * 5.0;
            (STACK_WIDTH, h, STACK_RADIUS)
        } else {
            // Horizontal Bar (bold 12.5px labels + 14.5px/13.5px numeric readouts)
            let mut segs: Vec<f64> = Vec::with_capacity(4);
            if show_fps {
                segs.push(148.0); // dot + "FPS 144 15.6ms"
            }
            if show_cpu {
                segs.push(90.0); // "CPU 100%"
            }
            if show_gpu_slot {
                if show_gpu && show_temp {
                    segs.push(144.0); // "GPU 100% 85°C"
                } else if show_gpu {
                    segs.push(90.0); // "GPU 100%"
                } else {
                    segs.push(58.0); // "85°C"
                }
            }
            if show_ram {
                segs.push(108.0); // "RAM 16.4G"
            }
            if segs.is_empty() {
                return (132.0, BAR_HEIGHT, BAR_RADIUS);
            }
            let content_w: f64 = segs.iter().sum();
            let dividers_w = ((segs.len() - 1) as f64) * 21.0; // 10 + 1 + 10
            let total_w = 28.0 + content_w + dividers_w;
            (total_w, BAR_HEIGHT, BAR_RADIUS)
        }
    }

    fn position_and_region(&self, win: &GameHudWindow, w: f64, h: f64, r: f64) {
        let (corner, op) = {
            let cfg = self.config_state.borrow();
            (
                config::hud_corner_to_id(&cfg.hud_corner),
                (cfg.hud_opacity.clamp(50.0, 100.0)) / 100.0,
            )
        };
        win32::position_hud_window(win.window(), corner, w, h, r, self.in_fullscreen.get());
        win32::sync_hud_layered_style(win.window(), op);
    }
}
