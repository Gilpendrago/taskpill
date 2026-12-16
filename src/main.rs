#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod media;
mod tray;
mod win32;

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::{Duration, Instant};

use media::{MediaCommand, MediaUpdate};
use slint::{
    Model, ModelRc, Rgba8Pixel, SharedPixelBuffer, SharedString, Timer, TimerMode, VecModel,
};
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

fn main() -> Result<(), Box<dyn std::error::Error>> {
    slint::BackendSelector::new()
        .backend_name("winit".into())
        .with_winit_window_attributes_hook(|attrs| {
            attrs
                .with_transparent(true)
                .with_decorations(false)
                .with_window_level(WindowLevel::AlwaysOnTop)
                .with_skip_taskbar(true)
        })
        .select()?;

    let app = AppWindow::new()?;

    // Initialize mock models for Shelf and Clipboard
    let shelf_model = Rc::new(VecModel::from(vec![
        ShelfFileItem {
            name: "notes.pdf".into(),
            size: "1.2 MB".into(),
            kind: 0,
        },
        ShelfFileItem {
            name: "screenshot.png".into(),
            size: "840 KB".into(),
            kind: 1,
        },
        ShelfFileItem {
            name: "budget.xlsx".into(),
            size: "412 KB".into(),
            kind: 2,
        },
    ]));
    app.set_shelf_files(ModelRc::from(shelf_model.clone()));

    let clipboard_model = Rc::new(VecModel::from(vec![
        ClipboardItem {
            text: "cargo build --release --locked".into(),
            time: "Just now".into(),
            is_code: true,
            has_thumb: false,
        },
        ClipboardItem {
            text: "Screenshot_2026.png (1920x1080)".into(),
            time: "4m ago".into(),
            is_code: false,
            has_thumb: true,
        },
        ClipboardItem {
            text: "https://github.com/slint-ui/slint".into(),
            time: "12m ago".into(),
            is_code: false,
            has_thumb: false,
        },
        ClipboardItem {
            text: "Meet at 6:30 PM near the main gate".into(),
            time: "28m ago".into(),
            is_code: false,
            has_thumb: false,
        },
    ]));
    app.set_clipboard_items(ModelRc::from(clipboard_model.clone()));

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

    // Release unused startup / WinRT DLL pages once ~3s after startup
    let startup_trim_timer = Timer::default();
    startup_trim_timer.start(TimerMode::SingleShot, Duration::from_secs(3), || {
        win32::trim_working_set();
    });

    {
        let weak = app.as_weak();
        let anchor = anchor.clone();
        let is_dragging = is_dragging.clone();
        let drag_offset = drag_offset.clone();
        let region_is_collapsed = region_is_collapsed.clone();
        let leave_deadline = leave_deadline.clone();
        let region_shrink_deadline = region_shrink_deadline.clone();

        app.on_start_drag(move || {
            let Some(app) = weak.upgrade() else {
                return;
            };
            if let Some((cx, cy)) = win32::cursor_pos() {
                let (ax, ay) = anchor.get();
                drag_offset.set((cx - ax, cy - ay));
                is_dragging.set(true);
                leave_deadline.set(None);
                region_shrink_deadline.set(None);
                if region_is_collapsed.get() {
                    win32::clear_hit_region(app.window());
                    region_is_collapsed.set(false);
                }
                app.set_is_dragging(true);
            }
        });
    }

    let cursor_poll_timer = Timer::default();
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
            if !app.get_is_notch_visible() {
                is_dragging.set(false);
                app.set_is_dragging(false);
                leave_deadline.set(None);
                region_shrink_deadline.set(None);
                sync_wave_timer(&app, &wave_timer, &wave_phase);
                return;
            }

            let Some((cx, cy)) = win32::cursor_pos() else {
                return;
            };
            let lbutton_down = win32::is_left_mouse_down();

            // Handle active desktop drag-and-drop
            if is_dragging.get() {
                leave_deadline.set(None);
                region_shrink_deadline.set(None);

                if !lbutton_down {
                    is_dragging.set(false);
                    app.set_is_dragging(false);
                    if !app.get_is_expanded() && !region_is_collapsed.get() {
                        win32::set_collapsed_hit_region(app.window(), true);
                        region_is_collapsed.set(true);
                    }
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

            let (ax, ay) = anchor.get();
            let Some((collapsed_rect, expanded_rect)) =
                win32::notch_hitboxes(app.window(), ax, ay)
            else {
                return;
            };
            let now = Instant::now();

            if app.get_is_expanded() {
                region_shrink_deadline.set(None);
                if region_is_collapsed.get() {
                    win32::clear_hit_region(app.window());
                    region_is_collapsed.set(false);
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
                            app.set_is_expanded(false);
                            sync_wave_timer(&app, &wave_timer, &wave_phase);
                            region_shrink_deadline
                                .set(Some(now + Duration::from_millis(480)));
                        }
                        Some(_) => {}
                    }
                }
            } else {
                leave_deadline.set(None);

                if collapsed_rect.contains(cx, cy) {
                    region_shrink_deadline.set(None);
                    if region_is_collapsed.get() {
                        win32::set_collapsed_hit_region(app.window(), false);
                        region_is_collapsed.set(false);
                    }
                    app.set_is_expanded(true);
                    sync_wave_timer(&app, &wave_timer, &wave_phase);
                } else if !region_is_collapsed.get() {
                    if let Some(deadline) = region_shrink_deadline.get() {
                        if now >= deadline {
                            region_shrink_deadline.set(None);
                            win32::set_collapsed_hit_region(app.window(), true);
                            region_is_collapsed.set(true);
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

    // Shelf tab mock callbacks
    {
        let shelf_model = shelf_model.clone();
        app.on_remove_shelf_file(move |idx| {
            let idx = idx as usize;
            if idx < shelf_model.row_count() {
                shelf_model.remove(idx);
            }
        });
    }
    {
        let shelf_model = shelf_model.clone();
        let next_pin_idx = Cell::new(0usize);
        app.on_pin_mock_file(move || {
            if shelf_model.row_count() >= 3 {
                return;
            }
            let candidates = [
                ("design_tokens.json", "48 KB", 0),
                ("wallpaper_dark.png", "3.4 MB", 1),
                ("metrics_q4.csv", "210 KB", 2),
            ];
            let pick = &candidates[next_pin_idx.get() % candidates.len()];
            next_pin_idx.set(next_pin_idx.get() + 1);
            shelf_model.push(ShelfFileItem {
                name: pick.0.into(),
                size: pick.1.into(),
                kind: pick.2,
            });
        });
    }
    {
        let weak = app.as_weak();
        app.on_toggle_sharing(move || {
            if let Some(app) = weak.upgrade() {
                app.set_is_sharing(!app.get_is_sharing());
            }
        });
    }

    // Clipboard tab mock callbacks
    let copied_reset_timer = Rc::new(Timer::default());
    {
        let weak = app.as_weak();
        let copied_reset_timer = copied_reset_timer.clone();
        app.on_copy_clip_item(move |idx| {
            let Some(app) = weak.upgrade() else {
                return;
            };
            app.set_copied_row_index(idx);
            let weak_inner = app.as_weak();
            copied_reset_timer.start(TimerMode::SingleShot, Duration::from_millis(1200), move || {
                if let Some(app) = weak_inner.upgrade() {
                    app.set_copied_row_index(-1);
                }
            });
        });
    }
    {
        let clipboard_model = clipboard_model.clone();
        let weak = app.as_weak();
        app.on_clear_clipboard(move || {
            clipboard_model.set_vec(Vec::new());
            if let Some(app) = weak.upgrade() {
                app.set_copied_row_index(-1);
            }
        });
    }

    // Theme & Auto-hide toggles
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

    // Screen Record trigger (collapses normally without SW_HIDE, waits 180ms, sends Win+Shift+R)
    let record_timer = Rc::new(Timer::default());
    let trigger_screen_record = {
        let weak = app.as_weak();
        let leave_deadline = leave_deadline.clone();
        let region_shrink_deadline = region_shrink_deadline.clone();
        let wave_timer = wave_timer.clone();
        let wave_phase = wave_phase.clone();
        let record_timer = record_timer.clone();

        move || {
            if let Some(app) = weak.upgrade() {
                leave_deadline.set(None);
                app.set_is_expanded(false);
                sync_wave_timer(&app, &wave_timer, &wave_phase);
                region_shrink_deadline.set(Some(Instant::now() + Duration::from_millis(480)));
            }
            record_timer.start(TimerMode::SingleShot, Duration::from_millis(180), move || {
                win32::send_win_shift_r();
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
        let quit_id = tray_state.quit_id.clone();
        let anchor = anchor.clone();
        let is_dragging = is_dragging.clone();
        let region_is_collapsed = region_is_collapsed.clone();
        let leave_deadline = leave_deadline.clone();
        let region_shrink_deadline = region_shrink_deadline.clone();
        let wave_timer = wave_timer.clone();
        let wave_phase = wave_phase.clone();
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
                } else if event.id == reset_pos_id {
                    if let Some(app) = weak.upgrade() {
                        let def = win32::default_anchor(app.window());
                        anchor.set(def);
                        is_dragging.set(false);
                        app.set_is_dragging(false);
                        win32::position_window(app.window(), def.0, def.1);
                    }
                } else if event.id == toggle_vis_id {
                    if let Some(app) = weak.upgrade() {
                        let next_vis = !app.get_is_notch_visible();
                        is_dragging.set(false);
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
                        sync_wave_timer(&app, &wave_timer, &wave_phase);
                    }
                }
            }
        });
    }

    app.run()?;
    MEDIA_UI_CTX.with(|cell| {
        *cell.borrow_mut() = None;
    });
    drop(media_cmd_tx);
    Ok(())
}
