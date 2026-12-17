#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod clipboard;
mod media;
mod share;
mod shelf;
mod stats;
mod tray;
mod win32;

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::{Duration, Instant};

use clipboard::ClipboardController;
use media::{MediaCommand, MediaUpdate};
use share::ShareController;
use shelf::ShelfController;
use slint::{
    Model, ModelRc, Rgba8Pixel, SharedPixelBuffer, SharedString, Timer, TimerMode, VecModel,
};
use stats::{StatsCollector, StatsSnapshot};
use slint::winit_030::winit::platform::windows::WindowAttributesExtWindows;
use slint::winit_030::winit::window::WindowLevel;
use tray_icon::menu::MenuEvent;

slint::include_modules!();

const TICKS_PER_SEC: i64 = 10_000_000;

#[derive(Clone, Copy)]
struct TimelineAnchor {
    has_session: bool,
    is_playing: bool,
    start_100ns: i64,
    end_100ns: i64,
    pos_100ns: i64,
    updated_at: Instant,
}

impl Default for TimelineAnchor {
    fn default() -> Self {
        Self {
            has_session: false,
            is_playing: false,
            start_100ns: 0,
            end_100ns: 0,
            pos_100ns: 0,
            updated_at: Instant::now(),
        }
    }
}

struct MediaUiContext {
    weak: slint::Weak<AppWindow>,
    wave_timer: Rc<Timer>,
    wave_phase: Rc<Cell<f32>>,
    timeline_timer: Rc<Timer>,
    timeline_anchor: Rc<RefCell<TimelineAnchor>>,
}

thread_local! {
    static MEDIA_UI_CTX: RefCell<Option<MediaUiContext>> = const { RefCell::new(None) };
}

fn format_mm_ss(secs: u32) -> SharedString {
    if secs >= 3600 {
        let h = secs / 3600;
        let m = (secs % 3600) / 60;
        let s = secs % 60;
        SharedString::from(format!("{h}:{m:02}:{s:02}"))
    } else {
        let m = secs / 60;
        let s = secs % 60;
        SharedString::from(format!("{m}:{s:02}"))
    }
}

fn apply_timeline_to_app(app: &AppWindow, anchor: &TimelineAnchor) {
    if !anchor.has_session {
        app.set_track_total_secs(0);
        app.set_progress_pct(0.0);
        app.set_elapsed_time(SharedString::from("0:00"));
        app.set_total_time(SharedString::from("0:00"));
        return;
    }

    let cur_pos = if anchor.is_playing {
        let dt_ticks = (Instant::now() - anchor.updated_at).as_nanos() as i64 / 100;
        anchor.pos_100ns.saturating_add(dt_ticks)
    } else {
        anchor.pos_100ns
    };

    let duration_100ns = (anchor.end_100ns - anchor.start_100ns).max(0);
    let rel_100ns = if duration_100ns > 0 {
        (cur_pos - anchor.start_100ns).clamp(0, duration_100ns)
    } else {
        (cur_pos - anchor.start_100ns).max(0)
    };

    let elapsed_secs = (rel_100ns / TICKS_PER_SEC) as u32;
    let total_secs = (duration_100ns / TICKS_PER_SEC) as u32;
    let pct = if duration_100ns > 0 {
        (rel_100ns as f32 / duration_100ns as f32).clamp(0.0, 1.0)
    } else {
        0.0
    };

    app.set_track_total_secs(total_secs as i32);
    app.set_progress_pct(pct);
    app.set_elapsed_time(format_mm_ss(elapsed_secs));
    app.set_total_time(format_mm_ss(total_secs));
}

fn sync_timeline_timer(
    app: &AppWindow,
    timeline_timer: &Timer,
    timeline_anchor: &Rc<RefCell<TimelineAnchor>>,
    restart_phase: bool,
) {
    let anchor = *timeline_anchor.borrow();
    let should_tick = anchor.has_session && anchor.is_playing && anchor.end_100ns > anchor.start_100ns;
    if should_tick {
        if restart_phase || !timeline_timer.running() {
            let weak = app.as_weak();
            let anchor_rc = timeline_anchor.clone();
            timeline_timer.start(TimerMode::Repeated, Duration::from_secs(1), move || {
                let Some(app) = weak.upgrade() else {
                    return;
                };
                let anchor = *anchor_rc.borrow();
                if !anchor.has_session || !anchor.is_playing {
                    return;
                }
                apply_timeline_to_app(&app, &anchor);
            });
        }
    } else if timeline_timer.running() {
        timeline_timer.stop();
    }
}

fn apply_media_update(update: MediaUpdate) {
    MEDIA_UI_CTX.with(|cell| {
        let borrow = cell.borrow();
        let Some(ctx) = borrow.as_ref() else {
            return;
        };
        let Some(app) = ctx.weak.upgrade() else {
            return;
        };

        app.set_has_media_session(update.has_session);
        app.set_is_playing(update.is_playing);
        app.set_track_title(SharedString::from(update.title));
        app.set_track_artist(SharedString::from(update.artist));
        app.set_media_source(SharedString::from(update.source_label));
        app.set_media_session_index(update.session_index as i32);
        app.set_media_session_count(update.session_count as i32);

        if update.artwork_changed {
            if let Some(art) = update.artwork {
                let buf = SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(
                    &art.rgba,
                    art.width,
                    art.height,
                );
                app.set_track_artwork(slint::Image::from_rgba8(buf));
                app.set_has_artwork(true);
            } else {
                app.set_track_artwork(slint::Image::default());
                app.set_has_artwork(false);
            }
            win32::trim_working_set();
        }

        let anchor = TimelineAnchor {
            has_session: update.has_session,
            is_playing: update.is_playing,
            start_100ns: update.start_100ns,
            end_100ns: update.end_100ns,
            pos_100ns: update.position_100ns,
            updated_at: Instant::now(),
        };
        *ctx.timeline_anchor.borrow_mut() = anchor;
        apply_timeline_to_app(&app, &anchor);
        sync_timeline_timer(&app, &ctx.timeline_timer, &ctx.timeline_anchor, true);
        sync_wave_timer(&app, &ctx.wave_timer, &ctx.wave_phase);
    });
}

fn sync_wave_timer(app: &AppWindow, wave_timer: &Timer, wave_phase: &Rc<Cell<f32>>) {
    let should_animate =
        app.get_is_playing() && !app.get_is_expanded() && app.get_is_notch_visible();
    if should_animate {
        if !wave_timer.running() {
            let weak = app.as_weak();
            let phase = wave_phase.clone();
            wave_timer.start(TimerMode::Repeated, Duration::from_millis(80), move || {
                let Some(app) = weak.upgrade() else {
                    return;
                };
                if !app.get_is_playing() || app.get_is_expanded() || !app.get_is_notch_visible() {
                    return;
                }
                let t = phase.get() + 0.24;
                phase.set(t);

                let bar = |min_h: f32, max_h: f32, speed: f32, offset: f32| -> f32 {
                    let s = ((t * speed + offset).sin() + 1.0) * 0.5;
                    min_h + (max_h - min_h) * s
                };

                app.set_wave_h0(bar(3.5, 7.5, 1.0, 0.0));
                app.set_wave_h1(bar(5.0, 14.0, 1.2, 1.1));
                app.set_wave_h2(bar(4.0, 10.5, 0.9, 2.3));
                app.set_wave_h3(bar(5.5, 14.5, 1.1, 0.7));
                app.set_wave_h4(bar(3.5, 8.5, 1.05, 1.8));
            });
        }
    } else if wave_timer.running() {
        wave_timer.stop();
    }
}

fn update_bar_model(model: &Rc<VecModel<f32>>, values: &[f32; stats::HISTORY_BARS]) {
    for (i, &val) in values.iter().enumerate() {
        if model.row_data(i) != Some(val) {
            model.set_row_data(i, val);
        }
    }
}

fn apply_stats_snapshot(
    app: &AppWindow,
    snap: StatsSnapshot,
    cpu_bars_model: &Rc<VecModel<f32>>,
    mem_bars_model: &Rc<VecModel<f32>>,
) {
    if let Some(cpu_percent) = snap.cpu_percent {
        app.set_cpu_percent(SharedString::from(cpu_percent));
    }
    if let Some(cpu_freq) = snap.cpu_freq {
        app.set_cpu_freq(SharedString::from(cpu_freq));
    }
    app.set_mem_percent(SharedString::from(snap.mem_percent));
    app.set_mem_ratio(snap.mem_ratio);
    app.set_mem_detail(SharedString::from(snap.mem_detail));
    app.set_notch_ram(SharedString::from(snap.notch_ram));
    if let Some(cpu_bars) = snap.cpu_bars {
        update_bar_model(cpu_bars_model, &cpu_bars);
    }
    update_bar_model(mem_bars_model, &snap.mem_bars);
}

fn schedule_collapse_trim(collapse_trim_timer: &Timer) {
    collapse_trim_timer.start(TimerMode::SingleShot, Duration::from_millis(500), || {
        win32::trim_working_set();
    });
}

struct StatsController {
    active: Cell<bool>,
    collector: RefCell<StatsCollector>,
    cpu_bars_model: Rc<VecModel<f32>>,
    mem_bars_model: Rc<VecModel<f32>>,
    baseline_timer: Timer,
    refresh_timer: Timer,
}

impl StatsController {
    fn new(cpu_bars_model: Rc<VecModel<f32>>, mem_bars_model: Rc<VecModel<f32>>) -> Rc<Self> {
        Rc::new(Self {
            active: Cell::new(false),
            collector: RefCell::new(StatsCollector::new()),
            cpu_bars_model,
            mem_bars_model,
            baseline_timer: Timer::default(),
            refresh_timer: Timer::default(),
        })
    }

    fn sync(self: &Rc<Self>, app: &AppWindow) {
        let should_poll =
            app.get_is_notch_visible() && app.get_is_expanded() && app.get_active_tab() == 3;
        if should_poll == self.active.get() {
            return;
        }

        if should_poll {
            self.active.set(true);
            let baseline = self.collector.borrow_mut().sample_baseline();
            apply_stats_snapshot(
                app,
                baseline,
                &self.cpu_bars_model,
                &self.mem_bars_model,
            );

            let weak = app.as_weak();
            let ctrl = Rc::clone(self);
            self.baseline_timer
                .start(TimerMode::SingleShot, Duration::from_millis(250), move || {
                    let Some(app) = weak.upgrade() else {
                        return;
                    };
                    if !ctrl.active.get()
                        || !app.get_is_notch_visible()
                        || !app.get_is_expanded()
                        || app.get_active_tab() != 3
                    {
                        ctrl.active.set(false);
                        ctrl.refresh_timer.stop();
                        return;
                    }

                    let snap = ctrl.collector.borrow_mut().sample_live();
                    apply_stats_snapshot(
                        &app,
                        snap,
                        &ctrl.cpu_bars_model,
                        &ctrl.mem_bars_model,
                    );

                    let weak_rep = app.as_weak();
                    let ctrl_rep = Rc::clone(&ctrl);
                    ctrl.refresh_timer.start(
                        TimerMode::Repeated,
                        Duration::from_millis(1000),
                        move || {
                            let Some(app) = weak_rep.upgrade() else {
                                return;
                            };
                            if !ctrl_rep.active.get()
                                || !app.get_is_notch_visible()
                                || !app.get_is_expanded()
                                || app.get_active_tab() != 3
                            {
                                ctrl_rep.active.set(false);
                                ctrl_rep.refresh_timer.stop();
                                return;
                            }
                            let snap = ctrl_rep.collector.borrow_mut().sample_live();
                            apply_stats_snapshot(
                                &app,
                                snap,
                                &ctrl_rep.cpu_bars_model,
                                &ctrl_rep.mem_bars_model,
                            );
                        },
                    );
                });
        } else {
            self.active.set(false);
            self.baseline_timer.stop();
            self.refresh_timer.stop();
        }
    }
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let Some(_instance_guard) = win32::acquire_single_instance_guard() else {
        return Ok(());
    };

    slint::BackendSelector::new()
        .backend_name("winit".into())
        .with_winit_window_attributes_hook(|attrs| {
            attrs
                .with_transparent(true)
                .with_decorations(false)
                .with_window_level(WindowLevel::AlwaysOnTop)
                .with_skip_taskbar(true)
                .with_drag_and_drop(false)
        })
        .select()?;

    let app = AppWindow::new()?;

    // Live Drag-and-Drop Shelf File Tray controller (zero file-content reads, persisted in shelf.txt)
    let shelf_ctrl = ShelfController::new(&app);

    // On-demand Local Wi-Fi QR Phone Share controller (runs TcpListener ONLY while active)
    let share_ctrl = ShareController::new(&app);
    {
        let share_ctrl = share_ctrl.clone();
        shelf_ctrl.set_on_change(Rc::new(move |files| {
            share_ctrl.sync_files(files);
        }));
    }

    // Live Windows Clipboard History controller (event-driven via WM_CLIPBOARDUPDATE)
    let clipboard_ctrl = ClipboardController::new(&app);

    // Show constant-size 580x330 window; winit creates the HWND once the event
    // loop starts, so we lazily configure WS_EX_TOOLWINDOW + top-center placement.
    app.show()?;

    let configured = Rc::new(Cell::new(false));
    let anchor = Rc::new(Cell::new((960i32, 4i32)));
    let is_dragging = Rc::new(Cell::new(false));
    let drag_offset = Rc::new(Cell::new((0i32, 0i32)));
    let region_is_collapsed = Rc::new(Cell::new(true));
    let leave_deadline: Rc<Cell<Option<Instant>>> = Rc::new(Cell::new(None));
    let region_shrink_deadline: Rc<Cell<Option<Instant>>> = Rc::new(Cell::new(None));

    // Gated collapsed-pill waveform timer (paused whenever paused, expanded, or hidden)
    let wave_timer = Rc::new(Timer::default());
    let wave_phase = Rc::new(Cell::new(0.0_f32));
    sync_wave_timer(&app, &wave_timer, &wave_phase);

    // Live GSMTC media backend + 1-second timeline progression timer
    let timeline_timer = Rc::new(Timer::default());
    let timeline_anchor = Rc::new(RefCell::new(TimelineAnchor::default()));
    MEDIA_UI_CTX.with(|cell| {
        *cell.borrow_mut() = Some(MediaUiContext {
            weak: app.as_weak(),
            wave_timer: wave_timer.clone(),
            wave_phase: wave_phase.clone(),
            timeline_timer: timeline_timer.clone(),
            timeline_anchor: timeline_anchor.clone(),
        });
    });

    let media_cmd_tx = media::spawn_media_backend(|update| {
        let _ = slint::invoke_from_event_loop(move || {
            apply_media_update(update);
        });
    });

    // Fixed-size pre-allocated bar models for Stats tab (updated in-place without reallocations)
    let cpu_bars_model = Rc::new(VecModel::from(vec![0.0_f32; stats::HISTORY_BARS]));
    let mem_bars_model = Rc::new(VecModel::from(vec![0.0_f32; stats::HISTORY_BARS]));
    app.set_cpu_bars(ModelRc::from(cpu_bars_model.clone()));
    app.set_mem_bars(ModelRc::from(mem_bars_model.clone()));

    // Live Windows system stats controller (zero-idle: polls ONLY when visible + expanded + Stats tab)
    let stats_ctrl = StatsController::new(cpu_bars_model, mem_bars_model);

    // Release unused startup / WinRT DLL pages once ~3s after startup, and ~500ms after collapsing back to idle
    let startup_trim_timer = Timer::default();
    startup_trim_timer.start(TimerMode::SingleShot, Duration::from_secs(3), || {
        win32::trim_working_set();
    });
    let collapse_trim_timer = Rc::new(Timer::default());

fn should_end_active_drag() -> bool {
    if win32::take_drag_released_signal() {
        return true;
    }
    if !win32::is_foreground_window_elevated() && !win32::is_left_mouse_down() {
        return true;
    }
    false
}

fn end_active_drag(
    app: &AppWindow,
    is_dragging: &Cell<bool>,
    drag_timer: &Timer,
    leave_deadline: &Cell<Option<Instant>>,
    region_is_collapsed: &Cell<bool>,
) {
    is_dragging.set(false);
    win32::set_drag_active(false);
    drag_timer.stop();
    app.set_is_dragging(false);
    leave_deadline.set(None);
    if !app.get_is_expanded() && !region_is_collapsed.get() {
        win32::set_collapsed_hit_region(app.window(), true);
        region_is_collapsed.set(true);
    }
}

    // Fast global drag timer (~10ms) driven by Win32 GetCursorPos;
    // when an elevated window holds focus (UIPI blocks GetAsyncKeyState), release is
    // detected via Slint TouchArea release/cancel or custom_wndproc WM_LBUTTONUP / WM_MOUSEMOVE.
    let drag_timer = Rc::new(Timer::default());
    {
        let weak = app.as_weak();
        let anchor = anchor.clone();
        let is_dragging = is_dragging.clone();
        let drag_offset = drag_offset.clone();
        let region_is_collapsed = region_is_collapsed.clone();
        let leave_deadline = leave_deadline.clone();
        let region_shrink_deadline = region_shrink_deadline.clone();
        let collapse_trim_timer = collapse_trim_timer.clone();
        let drag_timer = drag_timer.clone();

        app.on_start_drag(move || {
            let Some(app) = weak.upgrade() else {
                return;
            };
            if let Some((cx, cy)) = win32::cursor_pos() {
                let (ax, ay) = anchor.get();
                drag_offset.set((cx - ax, cy - ay));
                is_dragging.set(true);
                win32::set_drag_active(true);
                leave_deadline.set(None);
                region_shrink_deadline.set(None);
                collapse_trim_timer.stop();
                if region_is_collapsed.get() {
                    win32::clear_hit_region(app.window());
                    region_is_collapsed.set(false);
                }
                app.set_is_dragging(true);

                let weak_drag = app.as_weak();
                let anchor_drag = anchor.clone();
                let is_dragging_drag = is_dragging.clone();
                let drag_offset_drag = drag_offset.clone();
                let region_is_collapsed_drag = region_is_collapsed.clone();
                let leave_deadline_drag = leave_deadline.clone();
                let drag_timer_inner = drag_timer.clone();

                drag_timer.start(TimerMode::Repeated, Duration::from_millis(10), move || {
                    let Some(app) = weak_drag.upgrade() else {
                        win32::set_drag_active(false);
                        drag_timer_inner.stop();
                        return;
                    };
                    if !is_dragging_drag.get() || !app.get_is_notch_visible() {
                        win32::set_drag_active(false);
                        drag_timer_inner.stop();
                        return;
                    }
                    if should_end_active_drag() {
                        end_active_drag(
                            &app,
                            &is_dragging_drag,
                            &drag_timer_inner,
                            &leave_deadline_drag,
                            &region_is_collapsed_drag,
                        );
                        return;
                    }
                    if let Some((cx, cy)) = win32::cursor_pos() {
                        let (ox, oy) = drag_offset_drag.get();
                        let next_anchor =
                            win32::clamp_and_snap_anchor(app.window(), cx - ox, cy - oy);
                        if next_anchor != anchor_drag.get() {
                            anchor_drag.set(next_anchor);
                            win32::position_window(app.window(), next_anchor.0, next_anchor.1);
                        }
                    }
                });
            }
        });
    }
    {
        let weak = app.as_weak();
        let is_dragging = is_dragging.clone();
        let drag_timer = drag_timer.clone();
        let leave_deadline = leave_deadline.clone();
        let region_is_collapsed = region_is_collapsed.clone();

        app.on_end_drag(move || {
            let Some(app) = weak.upgrade() else {
                win32::set_drag_active(false);
                drag_timer.stop();
                return;
            };
            if is_dragging.get() {
                end_active_drag(
                    &app,
                    &is_dragging,
                    &drag_timer,
                    &leave_deadline,
                    &region_is_collapsed,
                );
            }
        });
    }

    let cursor_poll_timer = Timer::default();
    let prev_lbutton_down = Rc::new(Cell::new(false));
    let external_drag = Rc::new(Cell::new(false));
    {
        let weak = app.as_weak();
        let configured = configured.clone();
        let anchor = anchor.clone();
        let is_dragging = is_dragging.clone();
        let drag_offset = drag_offset.clone();
        let region_is_collapsed = region_is_collapsed.clone();
        let leave_deadline = leave_deadline.clone();
        let region_shrink_deadline = region_shrink_deadline.clone();
        let wave_timer = wave_timer.clone();
        let wave_phase = wave_phase.clone();
        let stats_ctrl = stats_ctrl.clone();
        let shelf_ctrl = shelf_ctrl.clone();
        let clipboard_ctrl = clipboard_ctrl.clone();
        let collapse_trim_timer = collapse_trim_timer.clone();
        let drag_timer = drag_timer.clone();
        let prev_lbutton_down = prev_lbutton_down.clone();
        let external_drag = external_drag.clone();

        cursor_poll_timer.start(TimerMode::Repeated, Duration::from_millis(24), move || {
            let Some(app) = weak.upgrade() else {
                return;
            };
            if !configured.get() {
                if let Some(init_anchor) = win32::try_configure_floating_window(app.window()) {
                    anchor.set(init_anchor);
                    configured.set(true);
                    region_is_collapsed.set(true);
                } else {
                    return;
                }
            }
            clipboard_ctrl.poll_dirty_update();
            shelf_ctrl.poll_dirty_update(&app);
            if !app.get_is_notch_visible() {
                is_dragging.set(false);
                win32::set_drag_active(false);
                drag_timer.stop();
                app.set_is_dragging(false);
                external_drag.set(false);
                prev_lbutton_down.set(false);
                app.set_is_shelf_drop_hover(false);
                leave_deadline.set(None);
                region_shrink_deadline.set(None);
                sync_wave_timer(&app, &wave_timer, &wave_phase);
                stats_ctrl.sync(&app);
                clipboard_ctrl.sync_timer(&app);
                return;
            }

            // Pause hover-collapse while native OLE drag-out (DoDragDrop) is active
            if shelf_ctrl.is_drag_out_active() {
                leave_deadline.set(None);
                region_shrink_deadline.set(None);
                collapse_trim_timer.stop();
                external_drag.set(false);
                app.set_is_shelf_drop_hover(false);
                return;
            }

            let Some((cx, cy)) = win32::cursor_pos() else {
                return;
            };

            // Pause auto-hide and hover-collapse completely while global drag is active
            if is_dragging.get() {
                leave_deadline.set(None);
                region_shrink_deadline.set(None);
                collapse_trim_timer.stop();
                external_drag.set(false);
                app.set_is_shelf_drop_hover(false);

                if should_end_active_drag() {
                    end_active_drag(
                        &app,
                        &is_dragging,
                        &drag_timer,
                        &leave_deadline,
                        &region_is_collapsed,
                    );
                } else {
                    let (ox, oy) = drag_offset.get();
                    let next_anchor =
                        win32::clamp_and_snap_anchor(app.window(), cx - ox, cy - oy);
                    if next_anchor != anchor.get() {
                        anchor.set(next_anchor);
                        win32::position_window(app.window(), next_anchor.0, next_anchor.1);
                    }
                    return;
                }
            }

            let lbutton_down = win32::is_left_mouse_down();
            let was_lbutton_down = prev_lbutton_down.replace(lbutton_down);

            let (ax, ay) = anchor.get();
            let Some((collapsed_rect, expanded_rect)) =
                win32::notch_hitboxes(app.window(), ax, ay)
            else {
                return;
            };

            if !lbutton_down || is_dragging.get() {
                external_drag.set(false);
            } else if !was_lbutton_down {
                let active_rect = if app.get_is_expanded() {
                    expanded_rect
                } else {
                    collapsed_rect
                };
                if !active_rect.contains(cx, cy) {
                    external_drag.set(true);
                }
            }

            let now = Instant::now();

            if app.get_is_expanded() {
                region_shrink_deadline.set(None);
                collapse_trim_timer.stop();
                if region_is_collapsed.get() {
                    win32::clear_hit_region(app.window());
                    region_is_collapsed.set(false);
                }

                if external_drag.get() && expanded_rect.contains(cx, cy) {
                    if app.get_active_tab() != 1 {
                        app.set_active_tab(1);
                        stats_ctrl.sync(&app);
                        clipboard_ctrl.sync_timer(&app);
                    }
                    app.set_is_shelf_drop_hover(true);
                } else {
                    app.set_is_shelf_drop_hover(false);
                }

                if expanded_rect.contains(cx, cy) || lbutton_down || !app.get_auto_hide() {
                    leave_deadline.set(None);
                } else {
                    match leave_deadline.get() {
                        None => {
                            leave_deadline.set(Some(now + Duration::from_millis(250)));
                        }
                        Some(deadline) if now >= deadline => {
                            leave_deadline.set(None);
                            app.set_is_shelf_drop_hover(false);
                            app.set_shelf_copied_index(-1);
                            app.set_is_expanded(false);
                            sync_wave_timer(&app, &wave_timer, &wave_phase);
                            stats_ctrl.sync(&app);
                            clipboard_ctrl.sync_timer(&app);
                            region_shrink_deadline
                                .set(Some(now + Duration::from_millis(480)));
                            schedule_collapse_trim(&collapse_trim_timer);
                        }
                        Some(_) => {}
                    }
                }
            } else {
                leave_deadline.set(None);

                if collapsed_rect.contains(cx, cy) {
                    region_shrink_deadline.set(None);
                    collapse_trim_timer.stop();
                    if region_is_collapsed.get() {
                        win32::set_collapsed_hit_region(app.window(), false);
                        region_is_collapsed.set(false);
                    }
                    if external_drag.get() {
                        app.set_active_tab(1);
                        app.set_is_shelf_drop_hover(true);
                    } else {
                        app.set_is_shelf_drop_hover(false);
                    }
                    app.set_is_expanded(true);
                    sync_wave_timer(&app, &wave_timer, &wave_phase);
                    stats_ctrl.sync(&app);
                    clipboard_ctrl.sync_timer(&app);
                } else {
                    app.set_is_shelf_drop_hover(false);
                    if !region_is_collapsed.get() {
                        if let Some(deadline) = region_shrink_deadline.get() {
                            if now >= deadline {
                                region_shrink_deadline.set(None);
                                win32::set_collapsed_hit_region(app.window(), true);
                                region_is_collapsed.set(true);
                            }
                        }
                    }
                }
            }
        });
    }

    // Media tab live GSMTC callbacks
    {
        let tx = media_cmd_tx.clone();
        app.on_toggle_play(move || {
            let _ = tx.send(MediaCommand::TogglePlayPause);
        });
    }
    {
        let tx = media_cmd_tx.clone();
        app.on_prev_track(move || {
            let _ = tx.send(MediaCommand::Previous);
        });
    }
    {
        let tx = media_cmd_tx.clone();
        app.on_next_track(move || {
            let _ = tx.send(MediaCommand::Next);
        });
    }
    {
        let weak = app.as_weak();
        let tx = media_cmd_tx.clone();
        let timeline_anchor = timeline_anchor.clone();
        app.on_seek_progress(move |pct| {
            let Some(app) = weak.upgrade() else {
                return;
            };
            let mut anchor = *timeline_anchor.borrow();
            if !anchor.has_session || anchor.end_100ns <= anchor.start_100ns {
                return;
            }
            let duration = anchor.end_100ns - anchor.start_100ns;
            let clamped = pct.clamp(0.0, 0.995);
            let target_100ns =
                anchor.start_100ns + ((duration as f64) * (clamped as f64)).round() as i64;

            anchor.pos_100ns = target_100ns;
            anchor.updated_at = Instant::now();
            *timeline_anchor.borrow_mut() = anchor;
            apply_timeline_to_app(&app, &anchor);
            let _ = tx.send(MediaCommand::Seek(target_100ns));
        });
    }
    {
        let tx = media_cmd_tx.clone();
        app.on_cycle_media_session(move || {
            let _ = tx.send(MediaCommand::CycleSession);
        });
    }

    // Shelf tab live callbacks (file picker, drag-out, CF_HDROP copy, open, reveal, remove, clear)
    {
        let shelf_ctrl = shelf_ctrl.clone();
        app.on_add_shelf_files(move || {
            shelf_ctrl.open_file_picker();
        });
    }
    {
        let weak = app.as_weak();
        let shelf_ctrl = shelf_ctrl.clone();
        app.on_clear_shelf(move || {
            if let Some(app) = weak.upgrade() {
                shelf_ctrl.clear(&app);
            }
        });
    }
    {
        let weak = app.as_weak();
        let shelf_ctrl = shelf_ctrl.clone();
        app.on_remove_shelf_file(move |idx| {
            let Ok(idx_usize) = usize::try_from(idx) else {
                return;
            };
            if let Some(app) = weak.upgrade() {
                shelf_ctrl.remove_item(&app, idx_usize);
            }
        });
    }
    {
        let weak = app.as_weak();
        let shelf_ctrl = shelf_ctrl.clone();
        let clipboard_ctrl = clipboard_ctrl.clone();
        app.on_copy_shelf_file(move |idx| {
            let Ok(idx_usize) = usize::try_from(idx) else {
                return;
            };
            if let Some(app) = weak.upgrade() {
                shelf_ctrl.copy_item_to_clipboard(&app, &clipboard_ctrl, idx_usize);
            }
        });
    }
    {
        let shelf_ctrl = shelf_ctrl.clone();
        app.on_open_shelf_file(move |idx| {
            let Ok(idx_usize) = usize::try_from(idx) else {
                return;
            };
            shelf_ctrl.open_item(idx_usize);
        });
    }
    {
        let shelf_ctrl = shelf_ctrl.clone();
        app.on_reveal_shelf_file(move |idx| {
            let Ok(idx_usize) = usize::try_from(idx) else {
                return;
            };
            shelf_ctrl.reveal_item(idx_usize);
        });
    }
    {
        let leave_deadline = leave_deadline.clone();
        app.on_drag_shelf_file(move |idx| {
            let Ok(idx_usize) = usize::try_from(idx) else {
                return;
            };
            leave_deadline.set(None);
            ShelfController::schedule_drag_out(idx_usize);
        });
    }
    {
        let weak = app.as_weak();
        let share_ctrl = share_ctrl.clone();
        let shelf_ctrl = shelf_ctrl.clone();
        app.on_toggle_share(move || {
            if let Some(app) = weak.upgrade() {
                share_ctrl.toggle_session(&app, shelf_ctrl.snapshot_for_share());
            }
        });
    }
    {
        let weak = app.as_weak();
        let share_ctrl = share_ctrl.clone();
        let clipboard_ctrl = clipboard_ctrl.clone();
        app.on_copy_share_url(move || {
            if let Some(app) = weak.upgrade() {
                share_ctrl.copy_share_url(&app, &clipboard_ctrl);
            }
        });
    }

    // Clipboard tab live callbacks (one-click paste, delete, clear)
    {
        let weak = app.as_weak();
        let clipboard_ctrl = clipboard_ctrl.clone();
        let leave_deadline = leave_deadline.clone();
        let region_shrink_deadline = region_shrink_deadline.clone();
        let wave_timer = wave_timer.clone();
        let wave_phase = wave_phase.clone();
        let stats_ctrl = stats_ctrl.clone();
        let collapse_trim_timer = collapse_trim_timer.clone();

        app.on_copy_clip_item(move |idx| {
            let Ok(idx_usize) = usize::try_from(idx) else {
                return;
            };
            if !clipboard_ctrl.write_entry_to_clipboard(idx_usize) {
                return;
            }
            if let Some(app) = weak.upgrade() {
                leave_deadline.set(None);
                app.set_copied_row_index(-1);
                app.set_is_expanded(false);
                sync_wave_timer(&app, &wave_timer, &wave_phase);
                stats_ctrl.sync(&app);
                clipboard_ctrl.sync_timer(&app);
                region_shrink_deadline.set(Some(Instant::now() + Duration::from_millis(480)));
                schedule_collapse_trim(&collapse_trim_timer);
            }
            win32::trigger_ctrl_v_paste();
        });
    }
    {
        let clipboard_ctrl = clipboard_ctrl.clone();
        let weak = app.as_weak();
        app.on_delete_clip_item(move |idx| {
            let Ok(idx_usize) = usize::try_from(idx) else {
                return;
            };
            clipboard_ctrl.delete_entry(idx_usize);
            if let Some(app) = weak.upgrade() {
                app.set_copied_row_index(-1);
            }
        });
    }
    {
        let clipboard_ctrl = clipboard_ctrl.clone();
        let weak = app.as_weak();
        app.on_clear_clipboard(move || {
            clipboard_ctrl.clear();
            if let Some(app) = weak.upgrade() {
                app.set_copied_row_index(-1);
            }
        });
    }

    // Theme & Auto-hide toggles + Tab change (for zero-idle Stats & Clipboard timers)
    {
        let weak = app.as_weak();
        let stats_ctrl = stats_ctrl.clone();
        let clipboard_ctrl = clipboard_ctrl.clone();
        app.on_tab_changed(move |_tab| {
            if let Some(app) = weak.upgrade() {
                stats_ctrl.sync(&app);
                clipboard_ctrl.sync_timer(&app);
            }
        });
    }
    {
        let weak = app.as_weak();
        app.on_toggle_theme(move || {
            if let Some(app) = weak.upgrade() {
                app.set_is_glass_theme(!app.get_is_glass_theme());
            }
        });
    }
    {
        let weak = app.as_weak();
        app.on_toggle_auto_hide(move || {
            if let Some(app) = weak.upgrade() {
                app.set_auto_hide(!app.get_auto_hide());
            }
        });
    }

    // Screen Record trigger (collapses normally without SW_HIDE, waits 200ms, triggers capture)
    let record_timer = Rc::new(Timer::default());
    let trigger_screen_record = {
        let weak = app.as_weak();
        let leave_deadline = leave_deadline.clone();
        let region_shrink_deadline = region_shrink_deadline.clone();
        let wave_timer = wave_timer.clone();
        let wave_phase = wave_phase.clone();
        let stats_ctrl = stats_ctrl.clone();
        let clipboard_ctrl_rec = clipboard_ctrl.clone();
        let collapse_trim_timer = collapse_trim_timer.clone();
        let record_timer = record_timer.clone();

        move || {
            if let Some(app) = weak.upgrade() {
                leave_deadline.set(None);
                app.set_is_expanded(false);
                sync_wave_timer(&app, &wave_timer, &wave_phase);
                stats_ctrl.sync(&app);
                clipboard_ctrl_rec.sync_timer(&app);
                region_shrink_deadline.set(Some(Instant::now() + Duration::from_millis(480)));
                schedule_collapse_trim(&collapse_trim_timer);
            }
            record_timer.start(TimerMode::SingleShot, Duration::from_millis(200), move || {
                win32::trigger_screen_record_capture();
            });
        }
    };

    {
        let trigger_screen_record = trigger_screen_record.clone();
        app.on_trigger_screen_record(move || {
            trigger_screen_record();
        });
    }

    // System tray setup & MenuEvent polling timer
    let tray_state = tray::create_tray()?;
    let tray_timer = Timer::default();
    {
        let weak = app.as_weak();
        let toggle_vis_id = tray_state.toggle_visibility_id.clone();
        let switch_theme_id = tray_state.switch_theme_id.clone();
        let screen_record_id = tray_state.screen_record_id.clone();
        let reset_pos_id = tray_state.reset_position_id.clone();
        let start_with_windows = tray_state.start_with_windows.clone();
        let start_with_windows_id = tray_state.start_with_windows_id.clone();
        let quit_id = tray_state.quit_id.clone();
        let anchor = anchor.clone();
        let is_dragging = is_dragging.clone();
        let region_is_collapsed = region_is_collapsed.clone();
        let leave_deadline = leave_deadline.clone();
        let region_shrink_deadline = region_shrink_deadline.clone();
        let wave_timer = wave_timer.clone();
        let wave_phase = wave_phase.clone();
        let stats_ctrl = stats_ctrl.clone();
        let clipboard_ctrl = clipboard_ctrl.clone();
        let collapse_trim_timer = collapse_trim_timer.clone();
        let drag_timer = drag_timer.clone();
        let trigger_screen_record = trigger_screen_record.clone();

        tray_timer.start(TimerMode::Repeated, Duration::from_millis(80), move || {
            while let Ok(event) = MenuEvent::receiver().try_recv() {
                if event.id == quit_id {
                    let _ = slint::quit_event_loop();
                    return;
                } else if event.id == switch_theme_id {
                    if let Some(app) = weak.upgrade() {
                        app.set_is_glass_theme(!app.get_is_glass_theme());
                    }
                } else if event.id == screen_record_id {
                    trigger_screen_record();
                } else if event.id == start_with_windows_id {
                    let next = !win32::is_autostart_enabled();
                    let _ = win32::set_autostart_enabled(next);
                    start_with_windows.set_checked(win32::is_autostart_enabled());
                } else if event.id == reset_pos_id {
                    if let Some(app) = weak.upgrade() {
                        let def = win32::default_anchor(app.window());
                        anchor.set(def);
                        is_dragging.set(false);
                        win32::set_drag_active(false);
                        drag_timer.stop();
                        app.set_is_dragging(false);
                        win32::position_window(app.window(), def.0, def.1);
                    }
                } else if event.id == toggle_vis_id {
                    if let Some(app) = weak.upgrade() {
                        let next_vis = !app.get_is_notch_visible();
                        let was_expanded = app.get_is_expanded();
                        is_dragging.set(false);
                        win32::set_drag_active(false);
                        drag_timer.stop();
                        app.set_is_dragging(false);
                        leave_deadline.set(None);
                        region_shrink_deadline.set(None);
                        app.set_is_expanded(false);
                        app.set_is_notch_visible(next_vis);

                        win32::set_window_visible(app.window(), next_vis);
                        if !next_vis && !region_is_collapsed.get() {
                            win32::set_collapsed_hit_region(app.window(), true);
                            region_is_collapsed.set(true);
                        }
                        if was_expanded {
                            schedule_collapse_trim(&collapse_trim_timer);
                        }
                        sync_wave_timer(&app, &wave_timer, &wave_phase);
                        stats_ctrl.sync(&app);
                        clipboard_ctrl.sync_timer(&app);
                    }
                }
            }
        });
    }

    app.run()?;
    share_ctrl.stop_session(None);
    win32::unregister_clipboard_listener();
    MEDIA_UI_CTX.with(|cell| {
        *cell.borrow_mut() = None;
    });
    drop(media_cmd_tx);
    Ok(())
}
