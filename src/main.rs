#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod awake;
mod bluetooth;
mod brightness;
mod clipboard;
mod config;
mod fps;
mod game_hud;
mod glass;
mod hotkeys;
mod media;
mod nightlight;
mod notifications;
mod power;
mod settings_window;
mod share;
mod shelf;
mod stats;
mod status;
mod taskbar;
mod tray;
mod update;
mod volume;
mod weather;
mod wifi;
mod win32;

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::mpsc::Sender;
use std::time::{Duration, Instant};

use bluetooth::BtCommand;
use clipboard::ClipboardController;
use media::{MediaCommand, MediaUpdate};
use notifications::{NotificationsCommand, NotificationsSnapshot};
use share::ShareController;
use shelf::ShelfController;
use slint::{
    Model, ModelRc, Rgba8Pixel, SharedPixelBuffer, SharedString, Timer, TimerMode, VecModel,
};
use stats::{StatsCollector, StatsSnapshot};
use weather::{CachedGeo, WeatherCommand, WeatherSnapshot};
use wifi::WifiCommand;
use slint::winit_030::winit::platform::windows::WindowAttributesExtWindows;
use slint::winit_030::winit::window::WindowLevel;
use tray_icon::menu::MenuEvent;
use tray_icon::TrayIconEvent;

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

struct VolumeUiContext {
    weak: slint::Weak<AppWindow>,
    hide_timer: Timer,
    bri_hide_timer: Timer,
    bounce_timer: Timer,
    wide_shrink_deadline: Rc<Cell<Option<Instant>>>,
    is_dragging: Rc<Cell<bool>>,
    region_is_collapsed: Rc<Cell<bool>>,
    region_mode: Rc<Cell<win32::HitRegionMode>>,
}

struct ConnectUiContext {
    wifi_tx: Sender<WifiCommand>,
    bt_tx: Sender<BtCommand>,
    tab_open: Cell<bool>,
}

struct OutsideClickState {
    armed: Cell<bool>,
    prev_l: Cell<bool>,
    prev_r: Cell<bool>,
    context_menu_open: Cell<bool>,
    timer: Timer,
}

struct GlassUiContext {
    weak: slint::Weak<AppWindow>,
    engine: glass::GlassEngine,
    is_dragging: Rc<Cell<bool>>,
    region_is_collapsed: Rc<Cell<bool>>,
    region_mode: Rc<Cell<win32::HitRegionMode>>,
    settle_timer: Timer,
}

struct HardwareUiContext {
    brightness: brightness::BrightnessHandle,
    volume: Rc<volume::VolumeMonitorHandle>,
    night_light: nightlight::NightLightHandle,
}

struct NotificationsUiContext {
    tx: Sender<NotificationsCommand>,
    tab_open: Cell<bool>,
    model: Rc<VecModel<NotificationRowItem>>,
}

thread_local! {
    static MEDIA_UI_CTX: RefCell<Option<MediaUiContext>> = const { RefCell::new(None) };
    static VOLUME_UI_CTX: RefCell<Option<VolumeUiContext>> = const { RefCell::new(None) };
    static SETTINGS_UI_CTX: RefCell<Option<Rc<settings_window::SettingsWindowController>>> = const { RefCell::new(None) };
    static CONNECT_UI_CTX: RefCell<Option<ConnectUiContext>> = const { RefCell::new(None) };
    static NOTIF_UI_CTX: RefCell<Option<NotificationsUiContext>> = const { RefCell::new(None) };
    static OUTSIDE_CLICK_CTX: RefCell<Option<Rc<OutsideClickState>>> = const { RefCell::new(None) };
    static GLASS_UI_CTX: RefCell<Option<GlassUiContext>> = const { RefCell::new(None) };
    static HARDWARE_UI_CTX: RefCell<Option<HardwareUiContext>> = const { RefCell::new(None) };
    static CONFIG_UI_CTX: RefCell<Option<Rc<RefCell<config::AppConfig>>>> = const { RefCell::new(None) };
    static KEEP_AWAKE_CTX: RefCell<Option<Rc<awake::KeepAwakeController>>> = const { RefCell::new(None) };
    static GAMING_OVERLAY_OVERRIDE: Cell<bool> = const { Cell::new(false) };
    static PREV_FOREGROUND_BEFORE_EXPAND: Cell<Option<isize>> = const { Cell::new(None) };
    static RESUME_FS_HOOK: RefCell<Option<Rc<dyn Fn(&AppWindow)>>> = const { RefCell::new(None) };
    static RESTORE_PILL_HOOK: RefCell<Option<Rc<dyn Fn(&AppWindow)>>> = const { RefCell::new(None) };
}

fn clear_gaming_overlay_and_maybe_resume_fs(app: &AppWindow) {
    if GAMING_OVERLAY_OVERRIDE.replace(false) {
        if win32::is_foreground_fullscreen_cached() {
            set_glass_paused(true);
        }
        RESUME_FS_HOOK.with(|cell| {
            if let Some(hook) = cell.borrow().as_ref() {
                hook(app);
            }
        });
    }
}

fn release_keep_awake() {
    KEEP_AWAKE_CTX.with(|cell| {
        if let Some(ctrl) = cell.borrow().as_ref() {
            ctrl.release();
        }
    });
}

fn sync_notifications_tab(app: &AppWindow) {
    let open = app.get_is_notch_visible()
        && !app.get_fullscreen_hidden()
        && app.get_is_expanded()
        && app.get_active_tab() == 0;
    NOTIF_UI_CTX.with(|cell| {
        if let Some(ctx) = cell.borrow().as_ref() {
            if ctx.tab_open.replace(open) != open {
                let _ = ctx.tx.send(NotificationsCommand::SetActive(open));
            }
        }
    });
}

fn apply_notifications_snapshot(app: &AppWindow, snap: NotificationsSnapshot) {
    app.set_notif_unread_count(snap.unread_count);
    let rows: Vec<NotificationRowItem> = snap
        .items
        .into_iter()
        .map(|item| NotificationRowItem {
            id: item.id as i32,
            app_name: SharedString::from(item.app_name),
            app_initial: SharedString::from(item.app_initial),
            badge_color: slint::Color::from_rgb_u8(
                item.badge_rgb.0,
                item.badge_rgb.1,
                item.badge_rgb.2,
            ),
            title: SharedString::from(item.title),
            preview: SharedString::from(item.preview),
            time_label: SharedString::from(item.time_label),
        })
        .collect();
    NOTIF_UI_CTX.with(|cell| {
        if let Some(ctx) = cell.borrow().as_ref() {
            if ctx.model.row_count() == rows.len() {
                for (i, row) in rows.into_iter().enumerate() {
                    ctx.model.set_row_data(i, row);
                }
            } else {
                ctx.model.set_vec(rows);
            }
        }
    });
}

fn config_glass_capture_visible() -> bool {
    CONFIG_UI_CTX.with(|cell| {
        cell.borrow()
            .as_ref()
            .map(|c| c.borrow().glass_capture_visible)
            .unwrap_or(true)
    })
}

fn should_exclude_from_capture(app: &AppWindow) -> bool {
    app.get_is_glass_theme() && !config_glass_capture_visible()
}

fn compute_glass_target(app: &AppWindow, is_dragging: bool) -> glass::GlassFrameTarget {
    let is_glass = app.get_is_glass_theme();
    let wallpaper_mode = config_glass_capture_visible();
    let fs_paused = win32::is_foreground_fullscreen_cached() && !GAMING_OVERLAY_OVERRIDE.get();
    let active = is_glass && app.get_is_notch_visible() && !app.get_fullscreen_hidden() && !fs_paused;
    if !active {
        return glass::GlassFrameTarget::default();
    }
    let (logical_w, logical_h, blur_radius, fast_fps) = if app.get_is_expanded() {
        (win32::EXPANDED_CARD_W, win32::EXPANDED_CARD_H, 3usize, true)
    } else if app.get_pill_live_wide() {
        (win32::WIDE_PILL_W, win32::WIDE_PILL_H, 2usize, is_dragging)
    } else {
        (win32::COLLAPSED_PILL_W, win32::COLLAPSED_PILL_H, 1usize, is_dragging)
    };
    let Some((src_x, src_y, src_w, src_h)) =
        win32::card_screen_rect_for_logical_size(app.window(), logical_w, logical_h)
    else {
        return glass::GlassFrameTarget::default();
    };
    glass::GlassFrameTarget {
        active: true,
        wallpaper_mode,
        fast_fps,
        src_x,
        src_y,
        src_w,
        src_h,
        blur_radius,
    }
}

fn apply_glass_frame(frame: glass::GlassFrame) {
    let glass::GlassFrame {
        width,
        height,
        rgba,
    } = frame;
    GLASS_UI_CTX.with(|cell| {
        let borrow = cell.borrow();
        let Some(ctx) = borrow.as_ref() else {
            return;
        };
        let Some(app) = ctx.weak.upgrade() else {
            ctx.engine.recycle_frame(rgba);
            return;
        };
        if !app.get_is_glass_theme() || !app.get_is_notch_visible() || app.get_fullscreen_hidden() {
            ctx.engine.recycle_frame(rgba);
            return;
        }
        let expected_len = (width as usize) * (height as usize) * 4;
        if rgba.len() == expected_len {
            let mut buf = SharedPixelBuffer::<Rgba8Pixel>::new(width, height);
            buf.make_mut_bytes().copy_from_slice(&rgba);
            app.set_glass_backdrop(slint::Image::from_rgba8(buf));
            if !app.get_has_glass_backdrop() {
                app.set_has_glass_backdrop(true);
            }
        }
        ctx.engine.recycle_frame(rgba);
    });
}

fn set_glass_paused(paused: bool) {
    GLASS_UI_CTX.with(|cell| {
        if let Some(ctx) = cell.borrow().as_ref() {
            ctx.engine.set_paused(paused);
        }
    });
}

fn sync_glass_engine(app: &AppWindow, is_dragging: bool, wake_immediately: bool) {
    let is_glass = app.get_is_glass_theme();
    let exclude = should_exclude_from_capture(app);
    win32::set_exclude_from_capture(app.window(), exclude);
    if !is_glass && app.get_has_glass_backdrop() {
        app.set_has_glass_backdrop(false);
        app.set_glass_backdrop(slint::Image::default());
    }
    let target = compute_glass_target(app, is_dragging);
    let fs_paused = win32::is_foreground_fullscreen_cached() && !GAMING_OVERLAY_OVERRIDE.get();
    GLASS_UI_CTX.with(|cell| {
        if let Some(ctx) = cell.borrow().as_ref() {
            ctx.engine.set_paused(is_dragging || fs_paused);
            ctx.engine.update_target(target);
            if wake_immediately && !is_dragging && !fs_paused && target.active {
                ctx.engine.wake_now();
            }
        }
    });
}

fn stop_glass_settle_timer() {
    GLASS_UI_CTX.with(|cell| {
        if let Some(ctx) = cell.borrow().as_ref() {
            ctx.settle_timer.stop();
        }
    });
}

fn disable_glass_for_morph(app: &AppWindow) {
    stop_glass_settle_timer();
    if app.get_is_glass_theme() {
        set_glass_paused(true);
    }
}

fn sync_glass_after_theme_change(
    app: &AppWindow,
    is_dragging: &Cell<bool>,
    region_mode: &Cell<win32::HitRegionMode>,
    region_is_collapsed: &Cell<bool>,
    morph_active_until: &Cell<Option<Instant>>,
) {
    let is_glass = app.get_is_glass_theme();
    win32::force_exclude_from_capture(app.window(), should_exclude_from_capture(app));
    if !is_glass {
        stop_glass_settle_timer();
        sync_glass_engine(app, false, false);
        return;
    }
    if app.get_fullscreen_hidden() || is_dragging.get() || is_morph_active(morph_active_until) {
        sync_glass_engine(app, is_dragging.get(), false);
        return;
    }
    let target = if app.get_is_expanded() {
        region_is_collapsed.set(false);
        win32::HitRegionMode::Expanded
    } else if app.get_pill_live_wide() {
        region_is_collapsed.set(true);
        win32::HitRegionMode::WidePill
    } else {
        region_is_collapsed.set(true);
        win32::HitRegionMode::CompactPill
    };
    win32::set_hit_region_mode(app.window(), target);
    region_mode.set(target);
    sync_glass_engine(app, false, true);
}

fn schedule_glass_open_settle(app: &AppWindow) {
    let weak = app.as_weak();
    GLASS_UI_CTX.with(|cell| {
        if let Some(ctx) = cell.borrow().as_ref() {
            let is_dragging = ctx.is_dragging.clone();
            let region_is_collapsed = ctx.region_is_collapsed.clone();
            let region_mode = ctx.region_mode.clone();
            ctx.settle_timer.start(
                TimerMode::SingleShot,
                Duration::from_millis(260),
                move || {
                    let Some(app) = weak.upgrade() else {
                        return;
                    };
                    if app.get_is_expanded()
                        && !app.get_fullscreen_hidden()
                        && !is_dragging.get()
                    {
                        win32::set_hit_region_mode(app.window(), win32::HitRegionMode::Expanded);
                        region_mode.set(win32::HitRegionMode::Expanded);
                        region_is_collapsed.set(false);
                        sync_glass_engine(&app, false, true);
                    }
                },
            );
        }
    });
}

fn schedule_glass_wide_settle(app: &AppWindow) {
    let weak = app.as_weak();
    GLASS_UI_CTX.with(|cell| {
        if let Some(ctx) = cell.borrow().as_ref() {
            let is_dragging = ctx.is_dragging.clone();
            let region_is_collapsed = ctx.region_is_collapsed.clone();
            let region_mode = ctx.region_mode.clone();
            ctx.settle_timer.start(
                TimerMode::SingleShot,
                Duration::from_millis(260),
                move || {
                    let Some(app) = weak.upgrade() else {
                        return;
                    };
                    if !app.get_is_expanded()
                        && !app.get_fullscreen_hidden()
                        && !is_dragging.get()
                        && app.get_pill_live_wide()
                    {
                        win32::set_hit_region_mode(app.window(), win32::HitRegionMode::WidePill);
                        region_mode.set(win32::HitRegionMode::WidePill);
                        region_is_collapsed.set(true);
                        sync_glass_engine(&app, false, true);
                    }
                },
            );
        }
    });
}

fn stop_outside_click_watcher() {
    OUTSIDE_CLICK_CTX.with(|cell| {
        if let Some(st) = cell.borrow().as_ref() {
            st.timer.stop();
            st.armed.set(false);
            st.prev_l.set(false);
            st.prev_r.set(false);
        }
    });
}

fn set_context_menu_open(open: bool) {
    OUTSIDE_CLICK_CTX.with(|cell| {
        if let Some(st) = cell.borrow().as_ref() {
            st.context_menu_open.set(open);
            if !open {
                st.armed.set(false);
                st.prev_l.set(win32::is_left_mouse_down());
                st.prev_r.set(win32::is_right_mouse_down());
            }
        }
    });
}

fn clear_wifi_password_focus(app: &AppWindow) {
    if !app.get_wifi_password_text().is_empty() {
        app.set_wifi_password_text(SharedString::from(""));
    }
    app.set_wifi_password_visible(false);
    if app.get_wifi_password_focused() {
        app.set_wifi_password_focused(false);
    }
    win32::set_focus_handoff(app.window(), false);
}

fn sync_connect_tab(app: &AppWindow) {
    let want_open = app.get_is_notch_visible()
        && !app.get_fullscreen_hidden()
        && app.get_is_expanded()
        && app.get_active_tab() == 1;
    if !want_open {
        clear_wifi_password_focus(app);
    }
    CONNECT_UI_CTX.with(|cell| {
        if let Some(ctx) = cell.borrow().as_ref() {
            let prev = ctx.tab_open.replace(want_open);
            if prev != want_open {
                let _ = ctx.wifi_tx.send(WifiCommand::SetTabOpen(want_open));
                let _ = ctx.bt_tx.send(BtCommand::SetTabOpen(want_open));
                if want_open {
                    HARDWARE_UI_CTX.with(|hw| {
                        if let Some(hw) = hw.borrow().as_ref() {
                            hw.brightness.refresh();
                            hw.volume.refresh_mic_mute();
                            hw.volume.refresh_output_name();
                            hw.night_light.refresh();
                        }
                    });
                }
            }
        }
    });
}

fn apply_wifi_snapshot(app: &AppWindow, snap: wifi::WifiSnapshot) {
    let prev_on = app.get_wifi_radio_on();
    let prev_busy = app.get_wifi_radio_busy();

    app.set_wifi_available(snap.available);
    if !wifi::is_toggle_in_flight() {
        app.set_wifi_radio_on(snap.radio_on);
        app.set_wifi_radio_busy(snap.radio_busy);
    }
    app.set_wifi_location_allowed(snap.location_allowed);
    app.set_wifi_location_denied(snap.location_denied);
    app.set_wifi_nearby_scan_active(snap.nearby_scan_active);
    app.set_wifi_scanning(snap.scanning);
    app.set_wifi_connected(snap.connected);
    app.set_wifi_connected_ssid(SharedString::from(snap.connected_ssid));
    app.set_wifi_connected_band(SharedString::from(snap.connected_band));
    app.set_wifi_connected_security(SharedString::from(snap.connected_security));
    app.set_wifi_connected_signal(snap.connected_signal);
    app.set_wifi_connected_bars(snap.connected_bars);
    app.set_wifi_rx_mbps(snap.rx_mbps);
    app.set_wifi_tx_mbps(snap.tx_mbps);
    app.set_wifi_ipv4(SharedString::from(snap.ipv4));
    app.set_wifi_busy_ssid(SharedString::from(snap.busy_ssid));
    app.set_wifi_status_text(SharedString::from(snap.status_text));
    let effective_on = app.get_wifi_radio_on();
    app.set_wifi_disconnected_dot(snap.available && (!effective_on || !snap.connected));

    let items: Vec<WifiNetworkItem> = snap
        .networks
        .into_iter()
        .map(|n| WifiNetworkItem {
            ssid: SharedString::from(n.ssid),
            signal: n.signal_quality as i32,
            bars: n.bars,
            secured: n.secured,
            security_label: SharedString::from(n.security_label),
            security_kind: n.security_kind,
            auth_algo: n.auth_algo,
            band: SharedString::from(n.band),
            saved: n.saved,
            connected: n.connected,
            profile_name: SharedString::from(n.profile_name),
        })
        .collect();
    app.set_wifi_networks(ModelRc::new(VecModel::from(items)));

    if prev_on != app.get_wifi_radio_on() || prev_busy != app.get_wifi_radio_busy() {
        app.window().request_redraw();
    }
}

fn apply_bt_snapshot(app: &AppWindow, snap: bluetooth::BtSnapshot) {
    let prev_on = app.get_bt_radio_on();
    let prev_busy = app.get_bt_radio_busy();
    let prev_loading = app.get_bt_loading_devices();

    app.set_bt_available(snap.available);
    if !bluetooth::is_toggle_in_flight() {
        app.set_bt_radio_on(snap.radio_on);
        app.set_bt_radio_busy(snap.radio_busy);
        app.set_bt_loading_devices(snap.loading_devices);
    }
    app.set_bt_scanning(snap.scanning);
    app.set_bt_busy_addr(SharedString::from(snap.busy_addr));
    app.set_bt_busy_action(SharedString::from(snap.busy_action));
    app.set_bt_status_text(SharedString::from(snap.status_text));
    app.set_bt_connected_count(snap.connected_count);
    app.set_bt_audio_connected(snap.audio_connected);

    if !bluetooth::is_toggle_in_flight() {
        let paired_items: Vec<BtDeviceItem> = snap
            .paired
            .into_iter()
            .map(|d| BtDeviceItem {
                name: SharedString::from(d.name),
                address_hex: SharedString::from(d.address_hex),
                device_id: SharedString::from(d.device_id),
                is_ble: d.is_ble,
                connected: d.connected,
                category: d.category,
                battery: d.battery,
            })
            .collect();
        app.set_bt_paired(ModelRc::new(VecModel::from(paired_items)));
    }

    let disc_items: Vec<BtDeviceItem> = snap
        .discovered
        .into_iter()
        .map(|d| BtDeviceItem {
            name: SharedString::from(d.name),
            address_hex: SharedString::from(d.address_hex),
            device_id: SharedString::from(d.device_id),
            is_ble: d.is_ble,
            connected: d.connected,
            category: d.category,
            battery: d.battery,
        })
        .collect();
    app.set_bt_discovered(ModelRc::new(VecModel::from(disc_items)));

    if prev_on != app.get_bt_radio_on()
        || prev_busy != app.get_bt_radio_busy()
        || prev_loading != app.get_bt_loading_devices()
    {
        app.window().request_redraw();
    }
}

fn parse_mac_hex(s: &str) -> u64 {
    u64::from_str_radix(s.trim(), 16).unwrap_or(0)
}

fn expand_region_for_live_activity(
    app: &AppWindow,
    is_dragging: &Cell<bool>,
    region_is_collapsed: &Cell<bool>,
    region_mode: &Cell<win32::HitRegionMode>,
    wide_shrink_deadline: &Cell<Option<Instant>>,
) {
    wide_shrink_deadline.set(None);
    if app.get_fullscreen_hidden() {
        return;
    }
    if !app.get_is_expanded() && !is_dragging.get() && region_is_collapsed.get() {
        if region_mode.get() != win32::HitRegionMode::WidePill {
            disable_glass_for_morph(app);
            win32::set_hit_region_mode(app.window(), win32::HitRegionMode::WidePill);
            region_mode.set(win32::HitRegionMode::WidePill);
            schedule_glass_wide_settle(app);
        }
    }
}

fn apply_volume_update(state: volume::VolumeState) {
    VOLUME_UI_CTX.with(|cell| {
        let borrow = cell.borrow();
        let Some(ctx) = borrow.as_ref() else {
            return;
        };
        let Some(app) = ctx.weak.upgrade() else {
            return;
        };

        app.set_volume_percent(state.percent as i32);
        app.set_volume_muted(state.muted);
        if !state.show_hud {
            return;
        }
        app.set_brightness_hud_active(false);
        app.set_volume_hud_active(true);
        app.set_volume_bounce(true);

        // Immediately switch hit region to WidePill so the expanding morph is never clipped
        expand_region_for_live_activity(
            &app,
            &ctx.is_dragging,
            &ctx.region_is_collapsed,
            &ctx.region_mode,
            &ctx.wide_shrink_deadline,
        );

        let weak_bounce = app.as_weak();
        ctx.bounce_timer
            .start(TimerMode::SingleShot, Duration::from_millis(130), move || {
                if let Some(app) = weak_bounce.upgrade() {
                    app.set_volume_bounce(false);
                }
            });

        let weak = app.as_weak();
        ctx.hide_timer
            .start(TimerMode::SingleShot, Duration::from_millis(1800), move || {
                if let Some(app) = weak.upgrade() {
                    app.set_volume_hud_active(false);
                }
            });
    });
}

fn show_brightness_hud(percent: u8) {
    VOLUME_UI_CTX.with(|cell| {
        let borrow = cell.borrow();
        let Some(ctx) = borrow.as_ref() else {
            return;
        };
        let Some(app) = ctx.weak.upgrade() else {
            return;
        };

        app.set_brightness_percent(percent.min(100) as i32);
        app.set_volume_hud_active(false);
        app.set_brightness_hud_active(true);

        expand_region_for_live_activity(
            &app,
            &ctx.is_dragging,
            &ctx.region_is_collapsed,
            &ctx.region_mode,
            &ctx.wide_shrink_deadline,
        );

        let weak = app.as_weak();
        ctx.bri_hide_timer
            .start(TimerMode::SingleShot, Duration::from_millis(1800), move || {
                if let Some(app) = weak.upgrade() {
                    app.set_brightness_hud_active(false);
                }
            });
    });
}

fn apply_mic_mute_update(state: volume::MicMuteState) {
    VOLUME_UI_CTX.with(|cell| {
        let borrow = cell.borrow();
        let Some(ctx) = borrow.as_ref() else {
            return;
        };
        let Some(app) = ctx.weak.upgrade() else {
            return;
        };
        app.set_mic_muted(state.muted);
        app.set_mic_control_available(state.available);
    });
}

fn apply_brightness_update(state: brightness::BrightnessState) {
    VOLUME_UI_CTX.with(|cell| {
        let borrow = cell.borrow();
        let Some(ctx) = borrow.as_ref() else {
            return;
        };
        let Some(app) = ctx.weak.upgrade() else {
            return;
        };
        if state.available {
            app.set_brightness_percent(state.percent as i32);
        }
        app.set_brightness_available(state.available);
    });
}

fn apply_night_light_update(state: nightlight::NightLightState) {
    VOLUME_UI_CTX.with(|cell| {
        let borrow = cell.borrow();
        let Some(ctx) = borrow.as_ref() else {
            return;
        };
        let Some(app) = ctx.weak.upgrade() else {
            return;
        };
        app.set_night_light_on(state.is_on);
    });
}

fn apply_output_device_update(state: volume::OutputDeviceState) {
    VOLUME_UI_CTX.with(|cell| {
        let borrow = cell.borrow();
        let Some(ctx) = borrow.as_ref() else {
            return;
        };
        let Some(app) = ctx.weak.upgrade() else {
            return;
        };
        app.set_audio_output_name(SharedString::from(state.short_name));
    });
}

struct PowerPopoverController {
    armed_action: Cell<i32>,
    disarm_timer: Timer,
    pulse_timer: Timer,
}

impl PowerPopoverController {
    fn new() -> Rc<Self> {
        Rc::new(Self {
            armed_action: Cell::new(0),
            disarm_timer: Timer::default(),
            pulse_timer: Timer::default(),
        })
    }

    fn disarm(&self, app: &AppWindow) {
        self.disarm_timer.stop();
        self.pulse_timer.stop();
        self.armed_action.set(0);
        app.set_power_armed_action(0);
        app.set_power_armed_pulse(false);
    }

    fn on_battery_opened(&self, app: &AppWindow) {
        self.disarm(app);
        if let Some(ps) = power::read_battery_saver_status() {
            app.set_has_battery(ps.has_battery);
            app.set_battery_charging(ps.ac_online);
            if !power::is_toggle_in_flight() {
                app.set_battery_saver_on(ps.is_on);
                app.set_battery_saver_note(SharedString::from(if ps.is_on {
                    "Active"
                } else {
                    "Off"
                }));
            }
            if ps.has_battery {
                app.set_battery_percent(ps.battery_percent as i32);
                app.set_battery_low(!ps.ac_online && ps.battery_percent <= 20);
            } else {
                app.set_battery_low(false);
            }
        }
    }

    fn on_closed(&self, app: &AppWindow) {
        self.disarm(app);
        app.set_battery_saver_note(SharedString::from(""));
    }

    fn toggle_battery_saver(&self, app: &AppWindow) {
        self.disarm(app);
        if power::is_toggle_in_flight() {
            return;
        }
        let target_on = !app.get_battery_saver_on();
        // Optimistic update so the switch glides immediately without lag
        app.set_battery_saver_on(target_on);
        app.set_battery_saver_note(SharedString::from(if target_on {
            "Active"
        } else {
            "Off"
        }));
        let weak = app.as_weak();
        power::set_battery_saver_async(target_on, move |res| {
            let _ = slint::invoke_from_event_loop(move || {
                let Some(app) = weak.upgrade() else {
                    return;
                };
                match res {
                    Ok(state) => {
                        app.set_battery_saver_on(state.is_on);
                        app.set_has_battery(state.has_battery);
                        app.set_battery_charging(state.ac_online);
                        if state.has_battery {
                            app.set_battery_percent(state.battery_percent as i32);
                            app.set_battery_low(!state.ac_online && state.battery_percent <= 20);
                        } else {
                            app.set_battery_low(false);
                        }
                        app.set_battery_saver_note(SharedString::from(state.status_note));
                    }
                    Err(msg) => {
                        let real_on = power::is_battery_saver_active();
                        app.set_battery_saver_on(real_on);
                        app.set_battery_saver_note(SharedString::from(msg));
                    }
                }
            });
        });
    }

    fn arm(self: &Rc<Self>, app: &AppWindow, action: i32) {
        self.disarm_timer.stop();
        self.pulse_timer.stop();
        self.armed_action.set(action);
        app.set_power_armed_action(action);
        app.set_power_armed_pulse(true);

        let weak_pulse = app.as_weak();
        let ctrl_pulse = Rc::clone(self);
        self.pulse_timer
            .start(TimerMode::Repeated, Duration::from_millis(380), move || {
                let Some(app) = weak_pulse.upgrade() else {
                    ctrl_pulse.pulse_timer.stop();
                    return;
                };
                if ctrl_pulse.armed_action.get() == 0 || !app.get_power_popover_open() {
                    ctrl_pulse.disarm(&app);
                    return;
                }
                app.set_power_armed_pulse(!app.get_power_armed_pulse());
            });

        let weak_disarm = app.as_weak();
        let ctrl_disarm = Rc::clone(self);
        self.disarm_timer
            .start(TimerMode::SingleShot, Duration::from_secs(3), move || {
                if let Some(app) = weak_disarm.upgrade() {
                    ctrl_disarm.disarm(&app);
                }
            });
    }
}

fn format_focus_mm_ss(secs: u32) -> SharedString {
    let m = secs / 60;
    let s = secs % 60;
    SharedString::from(format!("{m:02}:{s:02}"))
}

struct FocusTimerController {
    preset_secs: Cell<u32>,
    remaining_secs: Cell<u32>,
    running: Cell<bool>,
    pulse_steps_left: Cell<u8>,
    tick_timer: Timer,
    pulse_timer: Timer,
    on_live_state_changed: RefCell<Option<Rc<dyn Fn(&AppWindow)>>>,
}

impl FocusTimerController {
    fn new() -> Rc<Self> {
        Rc::new(Self {
            preset_secs: Cell::new(25 * 60),
            remaining_secs: Cell::new(25 * 60),
            running: Cell::new(false),
            pulse_steps_left: Cell::new(0),
            tick_timer: Timer::default(),
            pulse_timer: Timer::default(),
            on_live_state_changed: RefCell::new(None),
        })
    }

    fn set_on_live_state_changed(&self, cb: Rc<dyn Fn(&AppWindow)>) {
        *self.on_live_state_changed.borrow_mut() = Some(cb);
    }

    fn notify_live_changed(&self, app: &AppWindow) {
        if let Some(cb) = self.on_live_state_changed.borrow().as_ref() {
            cb(app);
        }
    }

    fn sync_ui(&self, app: &AppWindow) {
        let preset = self.preset_secs.get();
        let rem = self.remaining_secs.get();
        let running = self.running.get();
        let progress = if preset > 0 {
            (rem as f32 / preset as f32).clamp(0.0, 1.0)
        } else {
            0.0
        };
        app.set_timer_preset_mins((preset / 60) as i32);
        app.set_timer_text(format_focus_mm_ss(rem));
        app.set_timer_progress(progress);
        app.set_timer_running(running);
        let badge_visible = running || (rem > 0 && rem < preset);
        app.set_timer_badge_visible(badge_visible);
        if badge_visible {
            self.notify_live_changed(app);
        }
    }

    fn clear_pulse(&self, app: &AppWindow) {
        self.pulse_timer.stop();
        self.pulse_steps_left.set(0);
        app.set_timer_done_pulse(false);
    }

    fn start_done_pulse(self: &Rc<Self>, app: &AppWindow) {
        self.pulse_steps_left.set(6); // 6 * 500ms = 3s subtle pulse
        app.set_timer_done_pulse(true);
        let weak = app.as_weak();
        let ctrl = Rc::clone(self);
        self.pulse_timer
            .start(TimerMode::Repeated, Duration::from_millis(500), move || {
                let Some(app) = weak.upgrade() else {
                    ctrl.pulse_timer.stop();
                    return;
                };
                let left = ctrl.pulse_steps_left.get().saturating_sub(1);
                ctrl.pulse_steps_left.set(left);
                if left == 0 {
                    ctrl.pulse_timer.stop();
                    app.set_timer_done_pulse(false);
                } else {
                    app.set_timer_done_pulse(left % 2 == 0);
                }
            });
    }

    fn set_duration_minutes(&self, app: &AppWindow, mins: i32) {
        let clamped = mins.clamp(1, 120) as u32;
        let secs = clamped * 60;
        self.tick_timer.stop();
        self.running.set(false);
        self.preset_secs.set(secs);
        self.remaining_secs.set(secs);
        self.clear_pulse(app);
        self.sync_ui(app);
    }

    fn select_preset(&self, app: &AppWindow, mins: i32) {
        match mins {
            5 | 15 | 25 | 45 => self.set_duration_minutes(app, mins),
            _ => {}
        }
    }

    fn adjust_minutes(&self, app: &AppWindow, delta: i32) {
        let cur_mins = self.remaining_secs.get().div_ceil(60).max(1) as i32;
        self.set_duration_minutes(app, cur_mins + delta);
    }

    fn toggle_run(self: &Rc<Self>, app: &AppWindow) {
        if self.running.get() {
            self.running.set(false);
            self.tick_timer.stop();
            self.sync_ui(app);
            return;
        }

        if self.remaining_secs.get() == 0 {
            self.remaining_secs.set(self.preset_secs.get());
        }
        self.clear_pulse(app);
        self.running.set(true);
        self.sync_ui(app);

        let weak = app.as_weak();
        let ctrl = Rc::clone(self);
        self.tick_timer
            .start(TimerMode::Repeated, Duration::from_secs(1), move || {
                let Some(app) = weak.upgrade() else {
                    ctrl.tick_timer.stop();
                    return;
                };
                if !ctrl.running.get() {
                    ctrl.tick_timer.stop();
                    return;
                }
                let next = ctrl.remaining_secs.get().saturating_sub(1);
                ctrl.remaining_secs.set(next);
                let preset = ctrl.preset_secs.get();
                if next == 0 {
                    ctrl.running.set(false);
                    ctrl.tick_timer.stop();
                    ctrl.sync_ui(&app);
                    unsafe {
                        windows_sys::Win32::System::Diagnostics::Debug::MessageBeep(
                            windows_sys::Win32::UI::WindowsAndMessaging::MB_OK,
                        );
                    }
                    ctrl.start_done_pulse(&app);
                } else {
                    app.set_timer_text(format_focus_mm_ss(next));
                    let progress = if preset > 0 {
                        (next as f32 / preset as f32).clamp(0.0, 1.0)
                    } else {
                        0.0
                    };
                    app.set_timer_progress(progress);
                }
            });
    }

    fn reset(&self, app: &AppWindow) {
        self.tick_timer.stop();
        self.running.set(false);
        self.remaining_secs.set(self.preset_secs.get());
        self.clear_pulse(app);
        self.sync_ui(app);
    }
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
        app.set_remaining_time(SharedString::from("-0:00"));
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
    let rem_secs = total_secs.saturating_sub(elapsed_secs);
    let pct = if duration_100ns > 0 {
        (rel_100ns as f32 / duration_100ns as f32).clamp(0.0, 1.0)
    } else {
        0.0
    };

    app.set_track_total_secs(total_secs as i32);
    app.set_progress_pct(pct);
    app.set_elapsed_time(format_mm_ss(elapsed_secs));
    app.set_total_time(format_mm_ss(total_secs));
    app.set_remaining_time(SharedString::from(format!("-{}", format_mm_ss(rem_secs))));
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
                let [pr, pg, pb] = update.accent_primary.unwrap_or(art.accent_primary);
                let [sr, sg, sb] = update.accent_secondary.unwrap_or(art.accent_secondary);
                app.set_media_accent_primary(slint::Color::from_rgb_u8(pr, pg, pb));
                app.set_media_accent_secondary(slint::Color::from_rgb_u8(sr, sg, sb));
            } else {
                app.set_track_artwork(slint::Image::default());
                app.set_has_artwork(false);
                app.set_media_accent_primary(slint::Color::from_rgb_u8(56, 189, 248));
                app.set_media_accent_secondary(slint::Color::from_rgb_u8(44, 82, 138));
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
    let should_animate = app.get_is_playing()
        && !app.get_is_expanded()
        && app.get_is_notch_visible()
        && !app.get_fullscreen_hidden();
    if should_animate {
        if !wave_timer.running() {
            let weak = app.as_weak();
            let phase = wave_phase.clone();
            wave_timer.start(TimerMode::Repeated, Duration::from_millis(80), move || {
                let Some(app) = weak.upgrade() else {
                    return;
                };
                if !app.get_is_playing()
                    || app.get_is_expanded()
                    || !app.get_is_notch_visible()
                    || app.get_fullscreen_hidden()
                {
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

fn update_bar_model<const N: usize>(model: &Rc<VecModel<f32>>, values: &[f32; N]) {
    for (i, &val) in values.iter().enumerate() {
        if model.row_data(i) != Some(val) {
            model.set_row_data(i, val);
        }
    }
}

fn apply_weather_snapshot(app: &AppWindow, snap: WeatherSnapshot) {
    if let Some(geo) = snap.resolved_geo {
        CONFIG_UI_CTX.with(|cell| {
            if let Some(config_state) = cell.borrow().as_ref() {
                let mut cfg = config_state.borrow_mut();
                cfg.weather_city = Some(geo.city.clone());
                cfg.weather_lat = Some(geo.lat);
                cfg.weather_lon = Some(geo.lon);
                if snap.is_custom_geo {
                    cfg.weather_custom_city = Some(geo.city);
                }
                config::save_config(&cfg);
            }
        });
    }
    SETTINGS_UI_CTX.with(|cell| {
        if let Some(ctrl) = cell.borrow().as_ref() {
            ctrl.sync_weather_if_open(&snap.city, snap.status_message.as_deref());
        }
    });
    app.set_weather_temp(SharedString::from(snap.temp_text));
    app.set_weather_condition(SharedString::from(snap.condition));
    app.set_weather_high_low(SharedString::from(snap.high_low));
    app.set_weather_city(SharedString::from(snap.city));
    app.set_weather_icon_kind(snap.icon_kind);
    app.set_weather_is_day(snap.is_day);
    app.set_weather_has_data(snap.has_data);
    app.set_weather_loading(snap.loading);
}

fn apply_stats_snapshot(
    app: &AppWindow,
    snap: StatsSnapshot,
    cpu_bars_model: &Rc<VecModel<f32>>,
    mem_bars_model: &Rc<VecModel<f32>>,
    gpu_bars_model: &Rc<VecModel<f32>>,
) {
    if let Some(cpu_percent) = snap.cpu_percent {
        app.set_cpu_percent(SharedString::from(cpu_percent));
    }
    if let Some(cpu_ratio) = snap.cpu_ratio {
        app.set_cpu_ratio(cpu_ratio);
    }
    if let Some(cpu_freq) = snap.cpu_freq {
        app.set_cpu_freq(SharedString::from(cpu_freq));
    }
    app.set_gpu_label(SharedString::from(snap.gpu_label));
    app.set_gpu_value(SharedString::from(snap.gpu_value));
    app.set_gpu_ratio(snap.gpu_ratio);
    app.set_gpu_temp(SharedString::from(snap.gpu_temp));
    app.set_gpu_vram(SharedString::from(snap.gpu_vram));
    app.set_mem_percent(SharedString::from(snap.mem_percent));
    app.set_mem_ratio(snap.mem_ratio);
    app.set_mem_detail(SharedString::from(snap.mem_detail));
    app.set_notch_ram(SharedString::from(snap.notch_ram));
    app.set_net_down_str(SharedString::from(snap.net_down_str));
    app.set_net_up_str(SharedString::from(snap.net_up_str));
    app.set_net_down_ratio(snap.net_down_ratio);
    app.set_net_up_ratio(snap.net_up_ratio);
    app.set_disk_read_str(SharedString::from(snap.disk_read_str));
    app.set_disk_write_str(SharedString::from(snap.disk_write_str));
    app.set_disk_used_ratio(snap.disk_used_ratio);
    app.set_disk_label(SharedString::from(snap.disk_label));
    if let Some(cpu_bars) = snap.cpu_bars {
        update_bar_model(cpu_bars_model, &cpu_bars);
    }
    update_bar_model(mem_bars_model, &snap.mem_bars);
    update_bar_model(gpu_bars_model, &snap.gpu_bars);
}

fn schedule_collapse_trim(collapse_trim_timer: &Timer) {
    collapse_trim_timer.start(TimerMode::SingleShot, Duration::from_millis(520), || {
        win32::trim_working_set();
    });
}

fn is_morph_active(morph_active_until: &Cell<Option<Instant>>) -> bool {
    match morph_active_until.get() {
        Some(until) => Instant::now() < until,
        None => false,
    }
}

struct StatsController {
    active: Cell<bool>,
    hud_active: Cell<bool>,
    last_heavy: Cell<bool>,
    current_interval_ms: Cell<u64>,
    collector: RefCell<StatsCollector>,
    hud_ctrl: Rc<game_hud::GameHudController>,
    cpu_bars_model: Rc<VecModel<f32>>,
    mem_bars_model: Rc<VecModel<f32>>,
    gpu_bars_model: Rc<VecModel<f32>>,
    baseline_timer: Timer,
    refresh_timer: Timer,
    morph_active_until: Rc<Cell<Option<Instant>>>,
}

impl StatsController {
    fn new(
        hud_ctrl: Rc<game_hud::GameHudController>,
        cpu_bars_model: Rc<VecModel<f32>>,
        mem_bars_model: Rc<VecModel<f32>>,
        gpu_bars_model: Rc<VecModel<f32>>,
        morph_active_until: Rc<Cell<Option<Instant>>>,
    ) -> Rc<Self> {
        Rc::new(Self {
            active: Cell::new(false),
            hud_active: Cell::new(false),
            last_heavy: Cell::new(false),
            current_interval_ms: Cell::new(1000),
            collector: RefCell::new(StatsCollector::new()),
            hud_ctrl,
            cpu_bars_model,
            mem_bars_model,
            gpu_bars_model,
            baseline_timer: Timer::default(),
            refresh_timer: Timer::default(),
            morph_active_until,
        })
    }

    fn set_hud_active(self: &Rc<Self>, app: &AppWindow, active: bool) {
        self.hud_active.set(active);
        self.sync(app);
    }

    fn apply_snap(self: &Rc<Self>, app: &AppWindow, snap: StatsSnapshot, notch_visible: bool) {
        if self.hud_active.get() {
            self.hud_ctrl.apply_stats(&snap);
        }
        if notch_visible {
            apply_stats_snapshot(
                app,
                snap,
                &self.cpu_bars_model,
                &self.mem_bars_model,
                &self.gpu_bars_model,
            );
        }
    }

    fn start_refresh_loop(self: &Rc<Self>, app: &AppWindow, interval_ms: u64) {
        self.current_interval_ms.set(interval_ms);
        let weak_rep = app.as_weak();
        let ctrl_rep = Rc::clone(self);
        self.refresh_timer.start(
            TimerMode::Repeated,
            Duration::from_millis(interval_ms),
            move || {
                let Some(app) = weak_rep.upgrade() else {
                    return;
                };
                let tab = app.get_active_tab();
                let notch_poll =
                    app.get_is_notch_visible() && app.get_is_expanded() && matches!(tab, 0 | 3);
                let hud_poll = ctrl_rep.hud_active.get();
                if !ctrl_rep.active.get() || (!notch_poll && !hud_poll) {
                    ctrl_rep.active.set(false);
                    ctrl_rep.last_heavy.set(false);
                    ctrl_rep.refresh_timer.stop();
                    return;
                }
                if !hud_poll && is_morph_active(&ctrl_rep.morph_active_until) {
                    return;
                }
                let heavy_rep = notch_poll && tab == 3;
                ctrl_rep.last_heavy.set(heavy_rep);
                let snap = ctrl_rep.collector.borrow_mut().sample_live(heavy_rep);
                ctrl_rep.apply_snap(&app, snap, notch_poll);
            },
        );
    }

    fn sync(self: &Rc<Self>, app: &AppWindow) {
        sync_notifications_tab(app);
        let tab = app.get_active_tab();
        let notch_poll =
            app.get_is_notch_visible() && app.get_is_expanded() && matches!(tab, 0 | 3);
        let hud_poll = self.hud_active.get();
        let should_poll = notch_poll || hud_poll;
        let is_heavy = notch_poll && tab == 3;
        let desired_interval = if hud_poll { 750 } else { 1000 };

        if should_poll == self.active.get() {
            if should_poll
                && is_heavy
                && !self.last_heavy.replace(true)
                && !is_morph_active(&self.morph_active_until)
            {
                let snap = self.collector.borrow_mut().sample_live(true);
                self.apply_snap(app, snap, notch_poll);
            } else if !is_heavy {
                self.last_heavy.set(false);
            }
            if should_poll
                && self.refresh_timer.running()
                && self.current_interval_ms.get() != desired_interval
            {
                self.start_refresh_loop(app, desired_interval);
            }
            return;
        }
        self.last_heavy.set(is_heavy);

        if should_poll {
            self.active.set(true);
            // If only the notch (not the HUD) opened with a morph animation, defer PDH briefly.
            let delay_ms = if !hud_poll && is_morph_active(&self.morph_active_until) {
                320
            } else {
                0
            };
            if delay_ms == 0 {
                let baseline = self.collector.borrow_mut().sample_baseline(is_heavy);
                self.apply_snap(app, baseline, notch_poll);
            }

            let weak = app.as_weak();
            let ctrl = Rc::clone(self);
            let first_delay = if delay_ms == 0 { 250 } else { delay_ms };
            let needs_baseline = delay_ms > 0;
            self.baseline_timer
                .start(TimerMode::SingleShot, Duration::from_millis(first_delay), move || {
                    let Some(app) = weak.upgrade() else {
                        return;
                    };
                    let tab_now = app.get_active_tab();
                    let notch_now =
                        app.get_is_notch_visible() && app.get_is_expanded() && matches!(tab_now, 0 | 3);
                    let hud_now = ctrl.hud_active.get();
                    if !ctrl.active.get() || (!notch_now && !hud_now) {
                        ctrl.active.set(false);
                        ctrl.last_heavy.set(false);
                        ctrl.refresh_timer.stop();
                        return;
                    }

                    let heavy_now = notch_now && tab_now == 3;
                    ctrl.last_heavy.set(heavy_now);
                    if needs_baseline {
                        let baseline = ctrl.collector.borrow_mut().sample_baseline(heavy_now);
                        ctrl.apply_snap(&app, baseline, notch_now);
                    } else {
                        let snap = ctrl.collector.borrow_mut().sample_live(heavy_now);
                        ctrl.apply_snap(&app, snap, notch_now);
                    }

                    let interval = if hud_now { 750 } else { 1000 };
                    ctrl.start_refresh_loop(&app, interval);
                });
        } else {
            self.active.set(false);
            self.last_heavy.set(false);
            self.baseline_timer.stop();
            self.refresh_timer.stop();
        }
    }
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let Some(_instance_guard) = win32::acquire_single_instance_guard() else {
        return Ok(());
    };

    // Panic-safe taskbar & ETW restore hook so a crash never leaves stuck state
    taskbar::install_panic_restore_hook();
    {
        let prev = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            fps::emergency_stop();
            prev(info);
        }));
    }

    // Load config and kick off Transparent Taskbar bootstrap immediately on a background thread
    // BEFORE initializing Slint, Liquid Glass, Weather, Bluetooth, Media, or Hotkeys.
    let initial_config = config::load_config();
    taskbar::spawn_startup_bootstrap(taskbar::TaskbarSettings {
        autohide_maximized: initial_config.taskbar_autohide_max,
        style: taskbar::TaskbarStyle::from_slug(&initial_config.taskbar_style),
        opacity_pct: initial_config.taskbar_opacity,
    });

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

    // Apply saved theme and preferences before first paint
    let config_state = Rc::new(RefCell::new(initial_config));
    CONFIG_UI_CTX.with(|cell| {
        *cell.borrow_mut() = Some(config_state.clone());
    });
    {
        let cfg = config_state.borrow();
        app.set_theme_id(cfg.theme_id());
        app.set_is_glass_theme(cfg.is_glass());
        app.set_corner_roundness(cfg.corner_roundness);
        app.set_glass_tint_opacity(cfg.glass_tint_opacity);
        app.set_pill_scroll_mode(SharedString::from(cfg.pill_scroll_mode.as_str()));
        app.set_pill_media_art(cfg.pill_media_art);
        app.set_charging_animation_enabled(cfg.charging_animation);
        app.set_show_notifications(cfg.show_notifications);
        app.set_auto_hide(cfg.fullscreen_auto_hide);
        win32::set_expanded_corner_radius(
            app.window(),
            config::expanded_corner_radius_from_pct(cfg.corner_roundness),
        );
    }
    let fullscreen_auto_hide = Rc::new(Cell::new(config_state.borrow().fullscreen_auto_hide));

    // Windows Taskbar controller: XAML Diagnostics TAP + auto-hide-when-maximized (0% CPU when Default & OFF)
    let taskbar_ctrl = Rc::new(RefCell::new(taskbar::TaskbarController::new()));
    let taskbar_timer = Rc::new(Timer::default());
    let read_taskbar_settings = {
        let config_state = config_state.clone();
        Rc::new(move || {
            let cfg = config_state.borrow();
            taskbar::TaskbarSettings {
                autohide_maximized: cfg.taskbar_autohide_max,
                style: taskbar::TaskbarStyle::from_slug(&cfg.taskbar_style),
                opacity_pct: cfg.taskbar_opacity,
            }
        })
    };
    let sync_taskbar_state = {
        let taskbar_ctrl = taskbar_ctrl.clone();
        let taskbar_timer = taskbar_timer.clone();
        let read_tb = read_taskbar_settings.clone();
        Rc::new(move |force_reapply: bool| {
            let s = read_tb();
            taskbar_ctrl.borrow_mut().tick(&s, force_reapply);
            if taskbar::TaskbarController::is_active(&s) {
                let tb_ctrl = taskbar_ctrl.clone();
                let read_tb = read_tb.clone();
                taskbar_timer.start(
                    TimerMode::Repeated,
                    Duration::from_millis(250),
                    move || {
                        let s = read_tb();
                        if taskbar::TaskbarController::is_active(&s) {
                            tb_ctrl.borrow_mut().tick(&s, false);
                        }
                    },
                );
            } else {
                taskbar_timer.stop();
            }
        })
    };

    // On-demand external Settings Window controller (0 MB idle RAM when closed)
    let app_version = format!("v{}", env!("CARGO_PKG_VERSION"));
    let settings_ctrl = settings_window::SettingsWindowController::new(
        app.as_weak(),
        config_state.clone(),
        app_version,
    );
    let update_tx = {
        update::spawn_update_checker(move |state| {
            let _ = slint::invoke_from_event_loop(move || {
                SETTINGS_UI_CTX.with(|cell| {
                    if let Some(ctrl) = cell.borrow().as_ref() {
                        ctrl.apply_update_state(state);
                    }
                });
            });
        })
    };
    let settings_cbs_slot: Rc<RefCell<Option<Rc<settings_window::SettingsCallbacks>>>> =
        Rc::new(RefCell::new(None));
    SETTINGS_UI_CTX.with(|cell| {
        *cell.borrow_mut() = Some(settings_ctrl.clone());
    });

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

    // Show constant-size 840x460 window; winit creates the HWND once the event
    // loop starts, so we lazily configure WS_EX_TOOLWINDOW + top-center placement.
    app.show()?;

    let configured = Rc::new(Cell::new(false));
    let anchor = Rc::new(Cell::new((960i32, 4i32)));
    let is_dragging = Rc::new(Cell::new(false));
    let drag_offset = Rc::new(Cell::new((0i32, 0i32)));
    let drag_start_cursor = Rc::new(Cell::new((0i32, 0i32)));
    let drag_moved = Rc::new(Cell::new(false));
    let drag_started_collapsed = Rc::new(Cell::new(false));
    let morph_active_until: Rc<Cell<Option<Instant>>> = Rc::new(Cell::new(None));
    let pill_user_hidden = Rc::new(Cell::new(false));
    let tray_toggle_item: Rc<RefCell<Option<tray_icon::menu::MenuItem>>> =
        Rc::new(RefCell::new(None));
    let region_is_collapsed = Rc::new(Cell::new(true));
    let region_mode = Rc::new(Cell::new(win32::HitRegionMode::CompactPill));
    let leave_deadline: Rc<Cell<Option<Instant>>> = Rc::new(Cell::new(None));
    let region_shrink_deadline: Rc<Cell<Option<Instant>>> = Rc::new(Cell::new(None));
    let allow_mid_collapse_reenter: Rc<Cell<bool>> = Rc::new(Cell::new(false));
    let wide_shrink_deadline: Rc<Cell<Option<Instant>>> = Rc::new(Cell::new(None));

    let glass_engine = glass::GlassEngine::spawn(|frame| {
        let _ = slint::invoke_from_event_loop(move || {
            apply_glass_frame(frame);
        });
    });
    GLASS_UI_CTX.with(|cell| {
        *cell.borrow_mut() = Some(GlassUiContext {
            weak: app.as_weak(),
            engine: glass_engine,
            is_dragging: is_dragging.clone(),
            region_is_collapsed: region_is_collapsed.clone(),
            region_mode: region_mode.clone(),
            settle_timer: Timer::default(),
        });
    });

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
    let gpu_bars_model = Rc::new(VecModel::from(vec![0.0_f32; stats::GPU_HISTORY_BARS]));
    app.set_cpu_bars(ModelRc::from(cpu_bars_model.clone()));
    app.set_mem_bars(ModelRc::from(mem_bars_model.clone()));
    app.set_gpu_bars(ModelRc::from(gpu_bars_model.clone()));

    // On-demand, click-through In-Game Performance HUD controller (0 idle RAM when hidden)
    let game_hud_ctrl = game_hud::GameHudController::new(config_state.clone());
    let fps_ctrl = Rc::new(RefCell::new(fps::FpsController::new()));
    let hotkey_mgr = Rc::new(RefCell::new(hotkeys::HotkeyManager::new()));
    let hud_auto_shown_for_fs = Rc::new(Cell::new(false));
    let hud_dismissed_fullscreen_pid: Rc<Cell<Option<u32>>> = Rc::new(Cell::new(None));
    let last_active_fullscreen_pid: Rc<Cell<Option<u32>>> = Rc::new(Cell::new(None));
    let last_dismissed_pid_check: Rc<Cell<Option<Instant>>> = Rc::new(Cell::new(None));
    let fps_poll_timer = Rc::new(Timer::default());
    app.set_hud_enabled(config_state.borrow().hud_enabled);

    // Live Windows system stats controller (zero-idle: polls ONLY when HUD visible OR notch expanded on Home/Stats)
    let stats_ctrl = StatsController::new(
        game_hud_ctrl.clone(),
        cpu_bars_model,
        mem_bars_model,
        gpu_bars_model,
        morph_active_until.clone(),
    );

    let sync_fps_engine = {
        let config_state = config_state.clone();
        let game_hud_ctrl = game_hud_ctrl.clone();
        let fps_ctrl = fps_ctrl.clone();
        let fps_poll_timer = fps_poll_timer.clone();
        let settings_ctrl = settings_ctrl.clone();
        Rc::new(move || {
            // Pure standard-user DXGI Desktop Duplication runs strictly while hud_show_fps && (hud_enabled || hud_visible)
            let (cfg_fps, cfg_hud) = {
                let c = config_state.borrow();
                (c.hud_show_fps, c.hud_enabled)
            };
            let want_fps = cfg_fps && (cfg_hud || game_hud_ctrl.is_visible());
            if want_fps {
                fps_ctrl.borrow_mut().start();
                let st = fps_ctrl.borrow().status();
                settings_ctrl.sync_fps_status_if_open(cfg_fps, st);

                let fps_ctrl_t = fps_ctrl.clone();
                let hud_t = game_hud_ctrl.clone();
                fps_poll_timer.start(TimerMode::Repeated, Duration::from_millis(200), move || {
                    let (reading, _) = fps_ctrl_t.borrow().poll();
                    hud_t.apply_fps(reading);
                });
            } else {
                fps_poll_timer.stop();
                fps_ctrl.borrow_mut().stop();
                game_hud_ctrl.apply_fps(fps::FpsReading::default());
                settings_ctrl.sync_fps_status_if_open(cfg_fps, fps::FpsEngineStatus::Off);
            }
        })
    };

    let set_hud_visible_state = {
        let game_hud_ctrl = game_hud_ctrl.clone();
        let fps_ctrl = fps_ctrl.clone();
        let stats_ctrl = stats_ctrl.clone();
        let sync_fps_engine = sync_fps_engine.clone();
        Rc::new(move |app: &AppWindow, visible: bool, in_fs: bool| {
            app.set_hud_enabled(visible);
            if visible {
                let (reading, _) = fps_ctrl.borrow().poll();
                game_hud_ctrl.show(in_fs, reading);
                stats_ctrl.set_hud_active(app, true);
                sync_fps_engine();
            } else {
                game_hud_ctrl.hide();
                stats_ctrl.set_hud_active(app, false);
                sync_fps_engine();
            }
        })
    };

    // Register initial passive Win32 global hotkeys (zero hooks, MOD_NOREPEAT)
    {
        let cfg = config_state.borrow();
        hotkey_mgr
            .borrow_mut()
            .apply(&cfg.hotkey_overlay, &cfg.hotkey_hud);
    }
    if config_state.borrow().hud_enabled {
        set_hud_visible_state(&app, true, false);
    }

    // Native Win32 Keep Awake (Caffeine utility in Tools Tab 2)
    let keep_awake_ctrl = awake::KeepAwakeController::new();
    KEEP_AWAKE_CTX.with(|cell| {
        *cell.borrow_mut() = Some(keep_awake_ctrl.clone());
    });
    keep_awake_ctrl.sync_ui(&app);

    // Live Mic privacy dot, live 12-hour clock, & instant iPhone-style Charging/Low-Battery Dynamic Banners
    let status_ctrl = status::StatusController::start(&app);
    status_ctrl.set_morph_guard(morph_active_until.clone());
    {
        let is_dragging = is_dragging.clone();
        let region_is_collapsed = region_is_collapsed.clone();
        let region_mode = region_mode.clone();
        let wide_shrink_deadline = wide_shrink_deadline.clone();
        status_ctrl.set_on_live_state_changed(Rc::new(move |app| {
            if app.get_pill_live_wide() {
                expand_region_for_live_activity(
                    app,
                    &is_dragging,
                    &region_is_collapsed,
                    &region_mode,
                    &wide_shrink_deadline,
                );
            }
        }));
    }

    // Passive instant Volume HUD (COM IAudioEndpointVolumeCallback + 35ms fallback, no keyboard hooks)
    VOLUME_UI_CTX.with(|cell| {
        *cell.borrow_mut() = Some(VolumeUiContext {
            weak: app.as_weak(),
            hide_timer: Timer::default(),
            bri_hide_timer: Timer::default(),
            bounce_timer: Timer::default(),
            wide_shrink_deadline: wide_shrink_deadline.clone(),
            is_dragging: is_dragging.clone(),
            region_is_collapsed: region_is_collapsed.clone(),
            region_mode: region_mode.clone(),
        });
    });
    let volume_handle = Rc::new(volume::spawn_volume_monitor(
        |state| {
            let _ = slint::invoke_from_event_loop(move || {
                apply_volume_update(state);
            });
        },
        |mic_state| {
            let _ = slint::invoke_from_event_loop(move || {
                apply_mic_mute_update(mic_state);
            });
        },
        |output_state| {
            let _ = slint::invoke_from_event_loop(move || {
                apply_output_device_update(output_state);
            });
        },
    ));
    let brightness_handle = brightness::spawn_brightness_backend(|b_state| {
        let _ = slint::invoke_from_event_loop(move || {
            apply_brightness_update(b_state);
        });
    });
    let night_light_handle = nightlight::spawn_night_light_backend(|nl_state| {
        let _ = slint::invoke_from_event_loop(move || {
            apply_night_light_update(nl_state);
        });
    });
    HARDWARE_UI_CTX.with(|cell| {
        *cell.borrow_mut() = Some(HardwareUiContext {
            brightness: brightness_handle,
            volume: volume_handle.clone(),
            night_light: night_light_handle,
        });
    });

    // Collapsed pill Focus Timer (0% CPU when idle; ticks 1s only while actively running)
    let focus_timer_ctrl = FocusTimerController::new();
    {
        let is_dragging = is_dragging.clone();
        let region_is_collapsed = region_is_collapsed.clone();
        let region_mode = region_mode.clone();
        let wide_shrink_deadline = wide_shrink_deadline.clone();
        focus_timer_ctrl.set_on_live_state_changed(Rc::new(move |app| {
            expand_region_for_live_activity(
                app,
                &is_dragging,
                &region_is_collapsed,
                &region_mode,
                &wide_shrink_deadline,
            );
        }));
    }
    focus_timer_ctrl.sync_ui(&app);

    // Power Options popover controller (zero background polling; 2-click safety confirm)
    let power_ctrl = PowerPopoverController::new();

    // Native Wi-Fi & Bluetooth Control Center backends (zero-idle when Connect tab is closed)
    let wifi_tx = {
        let weak = app.as_weak();
        wifi::spawn_wifi_backend(move |snap| {
            let weak = weak.clone();
            let _ = slint::invoke_from_event_loop(move || {
                if let Some(app) = weak.upgrade() {
                    apply_wifi_snapshot(&app, snap);
                }
            });
        })
    };
    let bt_tx = {
        let weak = app.as_weak();
        bluetooth::spawn_bt_backend(move |snap| {
            let weak = weak.clone();
            let _ = slint::invoke_from_event_loop(move || {
                if let Some(app) = weak.upgrade() {
                    apply_bt_snapshot(&app, snap);
                }
            });
        })
    };
    CONNECT_UI_CTX.with(|cell| {
        *cell.borrow_mut() = Some(ConnectUiContext {
            wifi_tx: wifi_tx.clone(),
            bt_tx: bt_tx.clone(),
            tab_open: Cell::new(false),
        });
    });

    // Location-free WinHTTP Weather worker for Widgets Bento tab (Tab 6)
    let initial_weather_geo = {
        let cfg = config_state.borrow();
        match (cfg.weather_city.as_ref(), cfg.weather_lat, cfg.weather_lon) {
            (Some(city), Some(lat), Some(lon)) if !city.trim().is_empty() && lat.is_finite() && lon.is_finite() => {
                app.set_weather_city(SharedString::from(city.as_str()));
                Some(CachedGeo {
                    city: city.clone(),
                    lat,
                    lon,
                })
            }
            _ => None,
        }
    };
    let weather_tx = {
        let weak = app.as_weak();
        let init_fahrenheit = config_state.borrow().is_fahrenheit();
        weather::spawn_weather_backend(initial_weather_geo, init_fahrenheit, move |snap| {
            let weak = weak.clone();
            let _ = slint::invoke_from_event_loop(move || {
                if let Some(app) = weak.upgrade() {
                    apply_weather_snapshot(&app, snap);
                }
            });
        })
    };

    // Real Live Windows 11 Notification reader for Home Bento (Tab 0, strictly read-only winsqlite3.dll)
    let notif_model: Rc<VecModel<NotificationRowItem>> = Rc::new(VecModel::default());
    app.set_notif_items(ModelRc::from(notif_model.clone()));
    let notif_tx = {
        let weak = app.as_weak();
        notifications::spawn_notifications_backend(move |snap| {
            let weak = weak.clone();
            let _ = slint::invoke_from_event_loop(move || {
                if let Some(app) = weak.upgrade() {
                    apply_notifications_snapshot(&app, snap);
                }
            });
        })
    };
    NOTIF_UI_CTX.with(|cell| {
        *cell.borrow_mut() = Some(NotificationsUiContext {
            tx: notif_tx.clone(),
            tab_open: Cell::new(false),
            model: notif_model,
        });
    });

    // Release unused startup / WinRT DLL pages once ~3s after startup, and ~500ms after collapsing back to idle
    let startup_trim_timer = Timer::default();
    startup_trim_timer.start(TimerMode::SingleShot, Duration::from_secs(3), || {
        win32::trim_working_set();
    });
    let collapse_trim_timer = Rc::new(Timer::default());

    GLASS_UI_CTX.with(|cell| {
        *cell.borrow_mut() = None;
    });
    OUTSIDE_CLICK_CTX.with(|cell| {
        *cell.borrow_mut() = Some(Rc::new(OutsideClickState {
            armed: Cell::new(false),
            prev_l: Cell::new(false),
            prev_r: Cell::new(false),
            context_menu_open: Cell::new(false),
            timer: Timer::default(),
        }));
    });

const DRAG_CLICK_THRESHOLD_PX: i32 = 5;

fn should_end_active_drag() -> bool {
    if win32::take_drag_released_signal() {
        return true;
    }
    if !win32::is_foreground_window_elevated() && !win32::is_left_mouse_down() {
        return true;
    }
    false
}

fn drag_exceeded_threshold(start: (i32, i32), cur: (i32, i32)) -> bool {
    let dx = cur.0 - start.0;
    let dy = cur.1 - start.1;
    dx.abs() >= DRAG_CLICK_THRESHOLD_PX || dy.abs() >= DRAG_CLICK_THRESHOLD_PX
}

fn collapse_notch_now(
    app: &AppWindow,
    allow_reenter: bool,
    leave_deadline: &Cell<Option<Instant>>,
    region_shrink_deadline: &Cell<Option<Instant>>,
    allow_mid_collapse_reenter: &Cell<bool>,
    morph_active_until: &Cell<Option<Instant>>,
    wave_timer: &Timer,
    wave_phase: &Rc<Cell<f32>>,
    stats_ctrl: &Rc<StatsController>,
    clipboard_ctrl: &Rc<ClipboardController>,
    collapse_trim_timer: &Timer,
) {
    let now = Instant::now();
    leave_deadline.set(None);
    allow_mid_collapse_reenter.set(allow_reenter);
    morph_active_until.set(Some(now + Duration::from_millis(350)));
    disable_glass_for_morph(app);
    app.set_is_shelf_drop_hover(false);
    app.set_shelf_copied_index(-1);
    app.set_copied_row_index(-1);
    app.set_is_expanded(false);
    stop_outside_click_watcher();
    clear_wifi_password_focus(app);
    let prev_fg = PREV_FOREGROUND_BEFORE_EXPAND.take();
    win32::deactivate_notch_on_collapse(app.window(), prev_fg);
    sync_wave_timer(app, wave_timer, wave_phase);
    stats_ctrl.sync(app);
    clipboard_ctrl.sync_timer(app);
    sync_connect_tab(app);
    region_shrink_deadline.set(Some(now + Duration::from_millis(350)));
    schedule_collapse_trim(collapse_trim_timer);
    clear_gaming_overlay_and_maybe_resume_fs(app);
}

#[allow(clippy::too_many_arguments)]
fn start_outside_click_watcher(
    app: &AppWindow,
    is_dragging: &Rc<Cell<bool>>,
    shelf_ctrl: &Rc<ShelfController>,
    leave_deadline: &Rc<Cell<Option<Instant>>>,
    region_shrink_deadline: &Rc<Cell<Option<Instant>>>,
    allow_mid_collapse_reenter: &Rc<Cell<bool>>,
    morph_active_until: &Rc<Cell<Option<Instant>>>,
    wave_timer: &Rc<Timer>,
    wave_phase: &Rc<Cell<f32>>,
    stats_ctrl: &Rc<StatsController>,
    clipboard_ctrl: &Rc<ClipboardController>,
    collapse_trim_timer: &Rc<Timer>,
) {
    GLASS_UI_CTX.with(|cell| {
        *cell.borrow_mut() = None;
    });
    OUTSIDE_CLICK_CTX.with(|cell| {
        let Some(st) = cell.borrow().clone() else {
            return;
        };
        let l_now = win32::is_left_mouse_down();
        let r_now = win32::is_right_mouse_down();
        st.armed.set(!l_now && !r_now);
        st.prev_l.set(l_now);
        st.prev_r.set(r_now);

        let weak = app.as_weak();
        let st_tick = Rc::clone(&st);
        let is_dragging = is_dragging.clone();
        let shelf_ctrl = shelf_ctrl.clone();
        let leave_deadline = leave_deadline.clone();
        let region_shrink_deadline = region_shrink_deadline.clone();
        let allow_mid_collapse_reenter = allow_mid_collapse_reenter.clone();
        let morph_active_until = morph_active_until.clone();
        let wave_timer = wave_timer.clone();
        let wave_phase = wave_phase.clone();
        let stats_ctrl = stats_ctrl.clone();
        let clipboard_ctrl = clipboard_ctrl.clone();
        let collapse_trim_timer = collapse_trim_timer.clone();

        st.timer
            .start(TimerMode::Repeated, Duration::from_millis(25), move || {
                let Some(app) = weak.upgrade() else {
                    st_tick.timer.stop();
                    return;
                };
                if !app.get_is_expanded()
                    || !app.get_is_notch_visible()
                    || app.get_fullscreen_hidden()
                {
                    st_tick.timer.stop();
                    st_tick.armed.set(false);
                    return;
                }

                let l_down = win32::is_left_mouse_down();
                let r_down = win32::is_right_mouse_down();
                let was_l = st_tick.prev_l.replace(l_down);
                let was_r = st_tick.prev_r.replace(r_down);
                let fresh_l = l_down && !was_l;
                let fresh_r = r_down && !was_r;

                if is_dragging.get()
                    || shelf_ctrl.is_drag_out_active()
                    || st_tick.context_menu_open.get()
                {
                    return;
                }

                if !st_tick.armed.get() {
                    if !l_down && !r_down {
                        st_tick.armed.set(true);
                    }
                    return;
                }

                if fresh_l || fresh_r {
                    let Some((cx, cy)) = win32::cursor_pos() else {
                        return;
                    };
                    let Some(card_rect) = win32::expanded_card_screen_rect(app.window()) else {
                        return;
                    };
                    if !card_rect.contains(cx, cy) {
                        collapse_notch_now(
                            &app,
                            false,
                            &leave_deadline,
                            &region_shrink_deadline,
                            &allow_mid_collapse_reenter,
                            &morph_active_until,
                            &wave_timer,
                            &wave_phase,
                            &stats_ctrl,
                            &clipboard_ctrl,
                            &collapse_trim_timer,
                        );
                    }
                }
            });
    });
}

fn open_notch_now(
    app: &AppWindow,
    region_is_collapsed: &Cell<bool>,
    region_mode: &Cell<win32::HitRegionMode>,
    leave_deadline: &Cell<Option<Instant>>,
    region_shrink_deadline: &Cell<Option<Instant>>,
    allow_mid_collapse_reenter: &Cell<bool>,
    wide_shrink_deadline: &Cell<Option<Instant>>,
    morph_active_until: &Cell<Option<Instant>>,
    collapse_trim_timer: &Timer,
    wave_timer: &Timer,
    wave_phase: &Rc<Cell<f32>>,
    stats_ctrl: &Rc<StatsController>,
    clipboard_ctrl: &Rc<ClipboardController>,
) {
    let was_expanded = app.get_is_expanded();
    allow_mid_collapse_reenter.set(false);
    leave_deadline.set(None);
    region_shrink_deadline.set(None);
    wide_shrink_deadline.set(None);
    collapse_trim_timer.stop();
    if !was_expanded {
        let prev_fg = win32::capture_external_foreground_hwnd();
        PREV_FOREGROUND_BEFORE_EXPAND.set(prev_fg);
        disable_glass_for_morph(app);
        if region_is_collapsed.get() || region_mode.get() != win32::HitRegionMode::Full {
            win32::clear_hit_region(app.window());
            region_mode.set(win32::HitRegionMode::Full);
            region_is_collapsed.set(false);
        }
        win32::activate_notch_on_expand(app.window());
        morph_active_until.set(Some(Instant::now() + Duration::from_millis(260)));
        schedule_glass_open_settle(app);
    }
    app.set_is_expanded(true);
    sync_wave_timer(app, wave_timer, wave_phase);
    stats_ctrl.sync(app);
    clipboard_ctrl.sync_timer(app);
    sync_connect_tab(app);
}

#[allow(clippy::too_many_arguments)]
fn end_active_drag(
    app: &AppWindow,
    anchor: &Cell<(i32, i32)>,
    config_state: &RefCell<config::AppConfig>,
    is_dragging: &Cell<bool>,
    drag_moved: &Cell<bool>,
    drag_started_collapsed: &Cell<bool>,
    drag_timer: &Timer,
    leave_deadline: &Cell<Option<Instant>>,
    region_shrink_deadline: &Cell<Option<Instant>>,
    allow_mid_collapse_reenter: &Cell<bool>,
    region_is_collapsed: &Cell<bool>,
    region_mode: &Cell<win32::HitRegionMode>,
    wide_shrink_deadline: &Cell<Option<Instant>>,
    morph_active_until: &Cell<Option<Instant>>,
    wave_timer: &Timer,
    wave_phase: &Rc<Cell<f32>>,
    stats_ctrl: &Rc<StatsController>,
    clipboard_ctrl: &Rc<ClipboardController>,
    collapse_trim_timer: &Timer,
) {
    let did_move = drag_moved.replace(false);
    let started_collapsed = drag_started_collapsed.replace(false);

    is_dragging.set(false);
    win32::set_drag_active(false);
    drag_timer.stop();
    app.set_is_dragging(false);
    leave_deadline.set(None);
    wide_shrink_deadline.set(None);

    if did_move {
        // Real drag finished: save position, never toggle open/closed on release.
        if !app.get_fullscreen_hidden() {
            let mode = if app.get_is_expanded() {
                region_is_collapsed.set(false);
                win32::HitRegionMode::Expanded
            } else if app.get_pill_live_wide() {
                region_is_collapsed.set(true);
                win32::HitRegionMode::WidePill
            } else {
                region_is_collapsed.set(true);
                win32::HitRegionMode::CompactPill
            };
            win32::set_hit_region_mode(app.window(), mode);
            region_mode.set(mode);
            sync_glass_engine(app, false, true);
        }
        let (ax, ay) = anchor.get();
        let (tx, ty) = win32::anchor_to_window_top_left(app.window(), ax, ay);
        let mut cfg = config_state.borrow_mut();
        cfg.x = Some(tx);
        cfg.y = Some(ty);
        config::save_config(&cfg);
    } else if started_collapsed {
        // Clean click (< 5px movement) on collapsed pill: open the expanded card!
        open_notch_now(
            app,
            region_is_collapsed,
            region_mode,
            leave_deadline,
            region_shrink_deadline,
            allow_mid_collapse_reenter,
            wide_shrink_deadline,
            morph_active_until,
            collapse_trim_timer,
            wave_timer,
            wave_phase,
            stats_ctrl,
            clipboard_ctrl,
        );
    } else if app.get_is_expanded() && !app.get_fullscreen_hidden() {
        // Expanded drag handle is strictly drag-only: restore rounded region & Liquid Glass after plain click.
        win32::set_hit_region_mode(app.window(), win32::HitRegionMode::Expanded);
        region_mode.set(win32::HitRegionMode::Expanded);
        region_is_collapsed.set(false);
        sync_glass_engine(app, false, true);
    }
    // Expanded drag handle is strictly drag-only: plain click (< 5px) never collapses.
}

    // Fast global drag timer (~10ms) driven by Win32 GetCursorPos;
    // discriminates clean click (< 5px) from drag (>= 5px).
    // When an elevated window holds focus (UIPI blocks GetAsyncKeyState), release is
    // detected via Slint TouchArea release/cancel or custom_wndproc WM_LBUTTONUP / WM_MOUSEMOVE.
    let drag_timer = Rc::new(Timer::default());
    {
        let weak = app.as_weak();
        let anchor = anchor.clone();
        let is_dragging = is_dragging.clone();
        let drag_offset = drag_offset.clone();
        let drag_start_cursor = drag_start_cursor.clone();
        let drag_moved = drag_moved.clone();
        let drag_started_collapsed = drag_started_collapsed.clone();
        let region_is_collapsed = region_is_collapsed.clone();
        let region_mode = region_mode.clone();
        let leave_deadline = leave_deadline.clone();
        let region_shrink_deadline = region_shrink_deadline.clone();
        let allow_mid_collapse_reenter = allow_mid_collapse_reenter.clone();
        let wide_shrink_deadline = wide_shrink_deadline.clone();
        let morph_active_until = morph_active_until.clone();
        let wave_timer = wave_timer.clone();
        let wave_phase = wave_phase.clone();
        let stats_ctrl = stats_ctrl.clone();
        let clipboard_ctrl = clipboard_ctrl.clone();
        let collapse_trim_timer = collapse_trim_timer.clone();
        let drag_timer = drag_timer.clone();
        let config_state = config_state.clone();

        app.on_start_drag(move || {
            let Some(app) = weak.upgrade() else {
                return;
            };
            if app.get_fullscreen_hidden() {
                return;
            }
            if let Some((cx, cy)) = win32::cursor_pos() {
                let (ax, ay) = anchor.get();
                drag_offset.set((cx - ax, cy - ay));
                drag_start_cursor.set((cx, cy));
                drag_moved.set(false);
                drag_started_collapsed.set(!app.get_is_expanded());
                is_dragging.set(true);
                win32::set_drag_active(true);
                leave_deadline.set(None);
                region_shrink_deadline.set(None);
                wide_shrink_deadline.set(None);
                collapse_trim_timer.stop();
                disable_glass_for_morph(&app);
                if region_is_collapsed.get() || region_mode.get() != win32::HitRegionMode::Full {
                    win32::clear_hit_region(app.window());
                    region_mode.set(win32::HitRegionMode::Full);
                    region_is_collapsed.set(false);
                }

                let weak_drag = app.as_weak();
                let anchor_drag = anchor.clone();
                let config_state_drag = config_state.clone();
                let is_dragging_drag = is_dragging.clone();
                let drag_offset_drag = drag_offset.clone();
                let drag_start_drag = drag_start_cursor.clone();
                let drag_moved_drag = drag_moved.clone();
                let drag_started_collapsed_drag = drag_started_collapsed.clone();
                let region_is_collapsed_drag = region_is_collapsed.clone();
                let region_mode_drag = region_mode.clone();
                let leave_deadline_drag = leave_deadline.clone();
                let region_shrink_drag = region_shrink_deadline.clone();
                let allow_reenter_drag = allow_mid_collapse_reenter.clone();
                let wide_shrink_deadline_drag = wide_shrink_deadline.clone();
                let morph_drag = morph_active_until.clone();
                let wave_timer_drag = wave_timer.clone();
                let wave_phase_drag = wave_phase.clone();
                let stats_drag = stats_ctrl.clone();
                let clip_drag = clipboard_ctrl.clone();
                let trim_drag = collapse_trim_timer.clone();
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
                            &anchor_drag,
                            &config_state_drag,
                            &is_dragging_drag,
                            &drag_moved_drag,
                            &drag_started_collapsed_drag,
                            &drag_timer_inner,
                            &leave_deadline_drag,
                            &region_shrink_drag,
                            &allow_reenter_drag,
                            &region_is_collapsed_drag,
                            &region_mode_drag,
                            &wide_shrink_deadline_drag,
                            &morph_drag,
                            &wave_timer_drag,
                            &wave_phase_drag,
                            &stats_drag,
                            &clip_drag,
                            &trim_drag,
                        );
                        return;
                    }
                    if let Some((cx, cy)) = win32::cursor_pos() {
                        if !drag_moved_drag.get() {
                            if drag_exceeded_threshold(drag_start_drag.get(), (cx, cy)) {
                                drag_moved_drag.set(true);
                                app.set_is_dragging(true);
                            } else {
                                return;
                            }
                        }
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
        let anchor = anchor.clone();
        let config_state = config_state.clone();
        let is_dragging = is_dragging.clone();
        let drag_moved = drag_moved.clone();
        let drag_started_collapsed = drag_started_collapsed.clone();
        let drag_timer = drag_timer.clone();
        let leave_deadline = leave_deadline.clone();
        let region_shrink_deadline = region_shrink_deadline.clone();
        let allow_mid_collapse_reenter = allow_mid_collapse_reenter.clone();
        let region_is_collapsed = region_is_collapsed.clone();
        let region_mode = region_mode.clone();
        let wide_shrink_deadline = wide_shrink_deadline.clone();
        let morph_active_until = morph_active_until.clone();
        let wave_timer = wave_timer.clone();
        let wave_phase = wave_phase.clone();
        let stats_ctrl = stats_ctrl.clone();
        let clipboard_ctrl = clipboard_ctrl.clone();
        let collapse_trim_timer = collapse_trim_timer.clone();

        app.on_end_drag(move || {
            let Some(app) = weak.upgrade() else {
                win32::set_drag_active(false);
                drag_timer.stop();
                return;
            };
            if is_dragging.get() {
                end_active_drag(
                    &app,
                    &anchor,
                    &config_state,
                    &is_dragging,
                    &drag_moved,
                    &drag_started_collapsed,
                    &drag_timer,
                    &leave_deadline,
                    &region_shrink_deadline,
                    &allow_mid_collapse_reenter,
                    &region_is_collapsed,
                    &region_mode,
                    &wide_shrink_deadline,
                    &morph_active_until,
                    &wave_timer,
                    &wave_phase,
                    &stats_ctrl,
                    &clipboard_ctrl,
                    &collapse_trim_timer,
                );
            }
        });
    }

    // Zero-flicker Fullscreen & Atomic Wake Recovery timers (declared early so cursor_poll_timer shares them)
    let fullscreen_hide_rgn_timer = Rc::new(Timer::default());
    let wake_followup_timer = Rc::new(Timer::default());

    let cursor_poll_timer = Timer::default();
    let prev_lbutton_down = Rc::new(Cell::new(false));
    let external_drag = Rc::new(Cell::new(false));

    let settle_before_lock_or_sleep = {
        let pill_user_hidden = pill_user_hidden.clone();
        let fullscreen_hide_rgn_timer = fullscreen_hide_rgn_timer.clone();
        let is_dragging = is_dragging.clone();
        let drag_moved = drag_moved.clone();
        let drag_started_collapsed = drag_started_collapsed.clone();
        let drag_timer = drag_timer.clone();
        let external_drag = external_drag.clone();
        let prev_lbutton_down = prev_lbutton_down.clone();
        let leave_deadline = leave_deadline.clone();
        let region_shrink_deadline = region_shrink_deadline.clone();
        let allow_mid_collapse_reenter = allow_mid_collapse_reenter.clone();
        let wide_shrink_deadline = wide_shrink_deadline.clone();
        let collapse_trim_timer = collapse_trim_timer.clone();
        let region_is_collapsed = region_is_collapsed.clone();
        let region_mode = region_mode.clone();
        let wave_timer = wave_timer.clone();
        let wave_phase = wave_phase.clone();
        let stats_ctrl = stats_ctrl.clone();
        let clipboard_ctrl = clipboard_ctrl.clone();
        let power_ctrl = power_ctrl.clone();

        Rc::new(move |app: &AppWindow| {
            if pill_user_hidden.get() {
                set_glass_paused(true);
                return;
            }
            fullscreen_hide_rgn_timer.stop();
            collapse_trim_timer.stop();
            stop_glass_settle_timer();
            sync_glass_engine(app, false, false);
            is_dragging.set(false);
            drag_moved.set(false);
            drag_started_collapsed.set(false);
            win32::set_drag_active(false);
            drag_timer.stop();
            external_drag.set(false);
            prev_lbutton_down.set(false);
            leave_deadline.set(None);
            region_shrink_deadline.set(None);
            allow_mid_collapse_reenter.set(false);
            wide_shrink_deadline.set(None);

            app.set_is_dragging(false);
            app.set_is_shelf_drop_hover(false);
            app.set_fullscreen_hidden(false);
            app.set_is_expanded(false);
            app.set_battery_popover_open(false);
            app.set_power_popover_open(false);
            power_ctrl.on_closed(app);
            stop_outside_click_watcher();
            clear_wifi_password_focus(app);
            PREV_FOREGROUND_BEFORE_EXPAND.set(None);
            win32::deactivate_notch_on_collapse(app.window(), None);

            win32::apply_hit_region_force(app.window(), win32::HitRegionMode::CompactPill, false);
            region_is_collapsed.set(true);
            region_mode.set(win32::HitRegionMode::CompactPill);

            app.set_redraw_nonce(app.get_redraw_nonce().wrapping_add(1));
            win32::force_redraw_now(app.window());

            sync_wave_timer(app, &wave_timer, &wave_phase);
            stats_ctrl.sync(app);
            clipboard_ctrl.sync_timer(app);
            sync_connect_tab(app);
        })
    };

    let run_wake_recovery = {
        let pill_user_hidden = pill_user_hidden.clone();
        let fullscreen_hide_rgn_timer = fullscreen_hide_rgn_timer.clone();
        let collapse_trim_timer = collapse_trim_timer.clone();
        let is_dragging = is_dragging.clone();
        let drag_moved = drag_moved.clone();
        let drag_started_collapsed = drag_started_collapsed.clone();
        let drag_timer = drag_timer.clone();
        let external_drag = external_drag.clone();
        let prev_lbutton_down = prev_lbutton_down.clone();
        let leave_deadline = leave_deadline.clone();
        let region_shrink_deadline = region_shrink_deadline.clone();
        let allow_mid_collapse_reenter = allow_mid_collapse_reenter.clone();
        let wide_shrink_deadline = wide_shrink_deadline.clone();
        let region_is_collapsed = region_is_collapsed.clone();
        let region_mode = region_mode.clone();
        let wave_timer = wave_timer.clone();
        let wave_phase = wave_phase.clone();
        let stats_ctrl = stats_ctrl.clone();
        let status_ctrl = status_ctrl.clone();
        let clipboard_ctrl = clipboard_ctrl.clone();
        let power_ctrl = power_ctrl.clone();
        let sync_taskbar_state = sync_taskbar_state.clone();
        let game_hud_ctrl = game_hud_ctrl.clone();

        Rc::new(move |app: &AppWindow| {
            if pill_user_hidden.get() {
                set_glass_paused(true);
                game_hud_ctrl.recover_after_wake();
                return;
            }
            fullscreen_hide_rgn_timer.stop();
            collapse_trim_timer.stop();
            stop_glass_settle_timer();
            sync_glass_engine(app, false, false);
            is_dragging.set(false);
            drag_moved.set(false);
            drag_started_collapsed.set(false);
            win32::set_drag_active(false);
            drag_timer.stop();
            external_drag.set(false);
            prev_lbutton_down.set(false);
            leave_deadline.set(None);
            region_shrink_deadline.set(None);
            allow_mid_collapse_reenter.set(false);
            wide_shrink_deadline.set(None);

            app.set_is_dragging(false);
            app.set_is_shelf_drop_hover(false);
            app.set_fullscreen_hidden(false);
            app.set_is_expanded(false);
            app.set_battery_popover_open(false);
            app.set_power_popover_open(false);
            power_ctrl.on_closed(app);
            stop_outside_click_watcher();
            clear_wifi_password_focus(app);
            PREV_FOREGROUND_BEFORE_EXPAND.set(None);
            win32::deactivate_notch_on_collapse(app.window(), None);

            let target_mode = if app.get_pill_live_wide() {
                win32::HitRegionMode::WidePill
            } else {
                win32::HitRegionMode::CompactPill
            };
            win32::recover_window_after_wake(
                app.window(),
                target_mode,
                should_exclude_from_capture(app),
            );
            region_is_collapsed.set(true);
            region_mode.set(target_mode);
            sync_glass_engine(app, false, true);

            app.set_redraw_nonce(app.get_redraw_nonce().wrapping_add(1));
            app.window().request_redraw();

            status_ctrl.refresh_battery_now(app);
            sync_wave_timer(app, &wave_timer, &wave_phase);
            stats_ctrl.sync(app);
            clipboard_ctrl.sync_timer(app);
            sync_connect_tab(app);
            sync_taskbar_state(true);
            game_hud_ctrl.recover_after_wake();
        })
    };

    {
        let weak = app.as_weak();
        let configured = configured.clone();
        let anchor = anchor.clone();
        let config_state = config_state.clone();
        let is_dragging = is_dragging.clone();
        let drag_offset = drag_offset.clone();
        let drag_start_cursor = drag_start_cursor.clone();
        let drag_moved = drag_moved.clone();
        let drag_started_collapsed = drag_started_collapsed.clone();
        let region_is_collapsed = region_is_collapsed.clone();
        let region_mode = region_mode.clone();
        let leave_deadline = leave_deadline.clone();
        let region_shrink_deadline = region_shrink_deadline.clone();
        let allow_mid_collapse_reenter = allow_mid_collapse_reenter.clone();
        let wide_shrink_deadline = wide_shrink_deadline.clone();
        let morph_active_until = morph_active_until.clone();
        let wave_timer = wave_timer.clone();
        let wave_phase = wave_phase.clone();
        let stats_ctrl = stats_ctrl.clone();
        let status_ctrl = status_ctrl.clone();
        let shelf_ctrl = shelf_ctrl.clone();
        let clipboard_ctrl = clipboard_ctrl.clone();
        let collapse_trim_timer = collapse_trim_timer.clone();
        let drag_timer = drag_timer.clone();
        let prev_lbutton_down = prev_lbutton_down.clone();
        let external_drag = external_drag.clone();
        let wake_followup_timer = wake_followup_timer.clone();
        let settle_before_lock = settle_before_lock_or_sleep.clone();
        let pill_user_hidden = pill_user_hidden.clone();
        let run_wake_recovery = run_wake_recovery.clone();
        let settings_ctrl = settings_ctrl.clone();
        let settings_cbs_slot = settings_cbs_slot.clone();
        let sync_taskbar_state = sync_taskbar_state.clone();
        let fps_ctrl = fps_ctrl.clone();
        let hotkey_mgr = hotkey_mgr.clone();
        let game_hud_ctrl = game_hud_ctrl.clone();
        let hud_auto_shown_for_fs = hud_auto_shown_for_fs.clone();
        let hud_dismissed_fullscreen_pid = hud_dismissed_fullscreen_pid.clone();
        let last_active_fullscreen_pid = last_active_fullscreen_pid.clone();
        let last_dismissed_pid_check = last_dismissed_pid_check.clone();
        let set_hud_visible_state = set_hud_visible_state.clone();
        let fullscreen_hide_rgn_timer = fullscreen_hide_rgn_timer.clone();
        let fullscreen_auto_hide = fullscreen_auto_hide.clone();

        cursor_poll_timer.start(TimerMode::Repeated, Duration::from_millis(24), move || {
            let Some(app) = weak.upgrade() else {
                return;
            };
            if !configured.get() {
                let saved_top_left = {
                    let cfg = config_state.borrow();
                    match (cfg.x, cfg.y) {
                        (Some(sx), Some(sy)) => Some((sx, sy)),
                        _ => None,
                    }
                };
                if let Some(init_anchor) =
                    win32::try_configure_floating_window(app.window(), saved_top_left)
                {
                    if let Some(hwnd_raw) = win32::get_window_hwnd_raw(app.window()) {
                        taskbar::set_notch_hwnd(hwnd_raw);
                    }
                    anchor.set(init_anchor);
                    configured.set(true);
                    region_is_collapsed.set(true);
                    region_mode.set(win32::HitRegionMode::CompactPill);
                    win32::force_exclude_from_capture(
                        app.window(),
                        should_exclude_from_capture(&app),
                    );
                    sync_glass_engine(&app, false, true);
                    sync_taskbar_state(false);
                } else {
                    return;
                }
            }
            if let Some((mx, my)) = win32::take_context_menu_request() {
                leave_deadline.set(None);
                set_context_menu_open(true);
                let action = win32::show_notch_context_menu(mx, my);
                set_context_menu_open(false);
                leave_deadline.set(None);
                match action {
                    win32::ContextMenuAction::Quit => {
                        config::save_config(&config_state.borrow());
                        fps_ctrl.borrow_mut().stop();
                        hotkey_mgr.borrow_mut().unregister_all();
                        game_hud_ctrl.hide();
                        taskbar::emergency_restore();
                        release_keep_awake();
                        let _ = slint::quit_event_loop();
                        return;
                    }
                    win32::ContextMenuAction::Settings => {
                        if let Some(cbs) = settings_cbs_slot.borrow().as_ref() {
                            let hk = hotkey_mgr.borrow();
                            settings_ctrl.open_or_focus(
                                cbs,
                                fps_ctrl.borrow().status(),
                                hk.overlay_error.as_deref().unwrap_or(""),
                                hk.hud_error.as_deref().unwrap_or(""),
                            );
                        }
                    }
                    win32::ContextMenuAction::None => {}
                }
            }
            // Passive Win32 global hotkeys (ID 101: In-Game Notch Overlay, ID 102: Performance HUD Toggle)
            if win32::take_hotkey_overlay_dirty() {
                let in_fs = win32::is_fullscreen_app_active(app.window());
                if pill_user_hidden.get() || !app.get_is_notch_visible() {
                    RESTORE_PILL_HOOK.with(|cell| {
                        if let Some(restore_fn) = cell.borrow().as_ref() {
                            restore_fn(&app);
                        }
                    });
                }
                if app.get_is_expanded() {
                    collapse_notch_now(
                        &app,
                        false,
                        &leave_deadline,
                        &region_shrink_deadline,
                        &allow_mid_collapse_reenter,
                        &morph_active_until,
                        &wave_timer,
                        &wave_phase,
                        &stats_ctrl,
                        &clipboard_ctrl,
                        &collapse_trim_timer,
                    );
                } else {
                    if app.get_fullscreen_hidden() || (fullscreen_auto_hide.get() && in_fs) {
                        GAMING_OVERLAY_OVERRIDE.set(true);
                        fullscreen_hide_rgn_timer.stop();
                        let restore_mode = if app.get_pill_live_wide() {
                            win32::HitRegionMode::WidePill
                        } else {
                            win32::HitRegionMode::CompactPill
                        };
                        win32::set_hit_region_mode(app.window(), restore_mode);
                        region_mode.set(restore_mode);
                        win32::set_window_visible(app.window(), true);
                        app.set_fullscreen_hidden(false);
                    } else if in_fs {
                        GAMING_OVERLAY_OVERRIDE.set(true);
                    }
                    open_notch_now(
                        &app,
                        &region_is_collapsed,
                        &region_mode,
                        &leave_deadline,
                        &region_shrink_deadline,
                        &allow_mid_collapse_reenter,
                        &wide_shrink_deadline,
                        &morph_active_until,
                        &collapse_trim_timer,
                        &wave_timer,
                        &wave_phase,
                        &stats_ctrl,
                        &clipboard_ctrl,
                    );
                    win32::assert_window_topmost(app.window());
                }
            }
            if win32::take_hotkey_hud_dirty() {
                let fs_pid = win32::foreground_fullscreen_pid(app.window());
                let in_fs = fs_pid.is_some();
                let next = !game_hud_ctrl.is_visible();
                hud_auto_shown_for_fs.set(false);
                if next {
                    hud_dismissed_fullscreen_pid.set(None);
                } else if let Some(pid) = fs_pid.or_else(|| last_active_fullscreen_pid.get()) {
                    if win32::is_process_alive(pid) {
                        hud_dismissed_fullscreen_pid.set(Some(pid));
                        last_dismissed_pid_check.set(Some(Instant::now()));
                    } else if last_active_fullscreen_pid.get() == Some(pid) {
                        last_active_fullscreen_pid.set(None);
                    }
                }
                {
                    let mut cfg = config_state.borrow_mut();
                    cfg.hud_enabled = next;
                    config::save_config(&cfg);
                }
                set_hud_visible_state(&app, next, in_fs);
                settings_ctrl.sync_hud_enabled_if_open(next);
            }
            // Publish exact visible pill/card rect to DXGI FPS worker so notch repaints never count as game FPS
            if app.get_is_notch_visible() && !app.get_fullscreen_hidden() {
                let (lw, lh) = if app.get_is_expanded() {
                    (win32::EXPANDED_CARD_W, win32::EXPANDED_CARD_H)
                } else if app.get_pill_live_wide() {
                    (win32::WIDE_PILL_W, win32::WIDE_PILL_H)
                } else {
                    (win32::COLLAPSED_PILL_W, win32::COLLAPSED_PILL_H)
                };
                if let Some((nx, ny, nw, nh)) =
                    win32::card_screen_rect_for_logical_size(app.window(), lw, lh)
                {
                    fps::set_notch_rect(nx, ny, nx + nw, ny + nh, true);
                }
            } else {
                fps::set_notch_rect(0, 0, 0, 0, false);
            }
            // Safe Windhawk-style scroll on collapsed pill (passes straight through when expanded)
            {
                let scroll_mode_str = config_state.borrow().pill_scroll_mode.clone();
                let intercept = app.get_is_notch_visible()
                    && !app.get_fullscreen_hidden()
                    && !app.get_is_expanded()
                    && !is_dragging.get()
                    && scroll_mode_str != "off";
                let pill_rect = if intercept {
                    let (ax, ay) = anchor.get();
                    win32::notch_hitboxes(app.window(), ax, ay, app.get_pill_live_wide())
                        .map(|(cr, _)| cr)
                } else {
                    None
                };
                win32::set_pill_scroll_state(intercept, pill_rect);
                if intercept {
                    let notches = win32::take_pill_wheel_notches();
                    if notches != 0 {
                        if scroll_mode_str == "volume" {
                            let next =
                                (app.get_volume_percent() + notches * 4).clamp(0, 100) as u8;
                            HARDWARE_UI_CTX.with(|cell| {
                                if let Some(hw) = cell.borrow().as_ref() {
                                    hw.volume.set_master_volume(next);
                                }
                            });
                            apply_volume_update(volume::VolumeState {
                                percent: next,
                                muted: app.get_volume_muted(),
                                show_hud: true,
                            });
                            app.window().request_redraw();
                        } else if scroll_mode_str == "brightness" {
                            let next =
                                (app.get_brightness_percent() + notches * 5).clamp(0, 100) as u8;
                            HARDWARE_UI_CTX.with(|cell| {
                                if let Some(hw) = cell.borrow().as_ref() {
                                    hw.brightness.set_brightness(next);
                                }
                            });
                            show_brightness_hud(next);
                            app.window().request_redraw();
                        }
                    }
                }
            }
            if win32::take_session_locked_dirty() {
                settle_before_lock(&app);
            }
            if win32::take_display_change_dirty() {
                let in_fs = win32::is_fullscreen_app_active(app.window());
                win32::set_foreground_fullscreen_cached(in_fs);
                if in_fs {
                    // Do NOT poke HWND_TOPMOST, SetWindowRgn, glass capture, or taskbar chrome
                    // when a DX11 Exclusive Fullscreen game switches resolution/display mode!
                    set_glass_paused(true);
                } else {
                    run_wake_recovery(&app);
                }
            }
            if win32::take_wake_recovery_dirty() {
                let in_fs = win32::is_fullscreen_app_active(app.window());
                win32::set_foreground_fullscreen_cached(in_fs);
                if !in_fs {
                    // Atomic recovery once immediately on unlock/resume, plus one soft pass at +350ms
                    run_wake_recovery(&app);
                    let weak_pass = app.as_weak();
                    let recover_pass = run_wake_recovery.clone();
                    wake_followup_timer.start(
                        TimerMode::SingleShot,
                        Duration::from_millis(350),
                        move || {
                            if let Some(app) = weak_pass.upgrade()
                                && !win32::is_foreground_fullscreen_cached()
                            {
                                recover_pass(&app);
                            }
                        },
                    );
                }
            }
            clipboard_ctrl.poll_dirty_update();
            shelf_ctrl.poll_dirty_update(&app);
            status_ctrl.poll_power_dirty(&app);
            if !app.get_is_notch_visible() {
                is_dragging.set(false);
                drag_moved.set(false);
                drag_started_collapsed.set(false);
                win32::set_drag_active(false);
                drag_timer.stop();
                app.set_is_dragging(false);
                external_drag.set(false);
                prev_lbutton_down.set(false);
                app.set_is_shelf_drop_hover(false);
                leave_deadline.set(None);
                region_shrink_deadline.set(None);
                wide_shrink_deadline.set(None);
                sync_wave_timer(&app, &wave_timer, &wave_phase);
                stats_ctrl.sync(&app);
                clipboard_ctrl.sync_timer(&app);
                return;
            }

            // Pause auto-expand and drag-over auto-expand completely while fullscreen-hidden
            if app.get_fullscreen_hidden() {
                external_drag.set(false);
                prev_lbutton_down.set(false);
                app.set_is_shelf_drop_hover(false);
                leave_deadline.set(None);
                region_shrink_deadline.set(None);
                wide_shrink_deadline.set(None);
                return;
            }

            // Pause auto-collapse while native OLE drag-out (DoDragDrop) is active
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

            // Pause auto-hide and auto-collapse completely while press/drag is active
            if is_dragging.get() {
                leave_deadline.set(None);
                region_shrink_deadline.set(None);
                wide_shrink_deadline.set(None);
                collapse_trim_timer.stop();
                external_drag.set(false);
                app.set_is_shelf_drop_hover(false);

                if should_end_active_drag() {
                    end_active_drag(
                        &app,
                        &anchor,
                        &config_state,
                        &is_dragging,
                        &drag_moved,
                        &drag_started_collapsed,
                        &drag_timer,
                        &leave_deadline,
                        &region_shrink_deadline,
                        &allow_mid_collapse_reenter,
                        &region_is_collapsed,
                        &region_mode,
                        &wide_shrink_deadline,
                        &morph_active_until,
                        &wave_timer,
                        &wave_phase,
                        &stats_ctrl,
                        &clipboard_ctrl,
                        &collapse_trim_timer,
                    );
                    return;
                } else {
                    if !drag_moved.get() {
                        if drag_exceeded_threshold(drag_start_cursor.get(), (cx, cy)) {
                            drag_moved.set(true);
                            app.set_is_dragging(true);
                        } else {
                            return;
                        }
                    }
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
            let want_wide = app.get_pill_live_wide();
            let Some((collapsed_rect, expanded_rect)) =
                win32::notch_hitboxes(app.window(), ax, ay, want_wide)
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
                wide_shrink_deadline.set(None);
                collapse_trim_timer.stop();
                if region_is_collapsed.get() {
                    disable_glass_for_morph(&app);
                    win32::clear_hit_region(app.window());
                    region_mode.set(win32::HitRegionMode::Full);
                    region_is_collapsed.set(false);
                    schedule_glass_open_settle(&app);
                }

                if external_drag.get() && expanded_rect.contains(cx, cy) {
                    if app.get_active_tab() != 4 {
                        app.set_active_tab(4);
                        stats_ctrl.sync(&app);
                        clipboard_ctrl.sync_timer(&app);
                        sync_connect_tab(&app);
                    }
                    app.set_is_shelf_drop_hover(true);
                } else {
                    app.set_is_shelf_drop_hover(false);
                }

                // Hover-leave auto-collapse is disabled: keep expanded open until explicit Collapse
                // button click, click outside the 820x440 card, or an explicit system/action collapse.
                leave_deadline.set(None);
                if !OUTSIDE_CLICK_CTX.with(|c| {
                    c.borrow()
                        .as_ref()
                        .map(|s| s.timer.running())
                        .unwrap_or(false)
                }) {
                    start_outside_click_watcher(
                        &app,
                        &is_dragging,
                        &shelf_ctrl,
                        &leave_deadline,
                        &region_shrink_deadline,
                        &allow_mid_collapse_reenter,
                        &morph_active_until,
                        &wave_timer,
                        &wave_phase,
                        &stats_ctrl,
                        &clipboard_ctrl,
                        &collapse_trim_timer,
                    );
                }
            } else {
                leave_deadline.set(None);

                // Hover-to-open is DISABLED. Only auto-expand on:
                // 1) External file drag from Explorer over the collapsed pill (opens Shelf tab)
                // 2) Cursor re-entering during the 420ms collapse glide-back
                let external_drag_over = external_drag.get() && collapsed_rect.contains(cx, cy);
                let mid_collapse_reenter = allow_mid_collapse_reenter.get()
                    && region_shrink_deadline.get().is_some()
                    && expanded_rect.contains(cx, cy);

                let fs_idle = win32::is_foreground_fullscreen_cached()
                    && !GAMING_OVERLAY_OVERRIDE.get();
                if external_drag_over || mid_collapse_reenter {
                    if external_drag_over {
                        app.set_active_tab(4);
                        app.set_is_shelf_drop_hover(true);
                    } else {
                        app.set_is_shelf_drop_hover(false);
                    }
                    open_notch_now(
                        &app,
                        &region_is_collapsed,
                        &region_mode,
                        &leave_deadline,
                        &region_shrink_deadline,
                        &allow_mid_collapse_reenter,
                        &wide_shrink_deadline,
                        &morph_active_until,
                        &collapse_trim_timer,
                        &wave_timer,
                        &wave_phase,
                        &stats_ctrl,
                        &clipboard_ctrl,
                    );
                } else if !fs_idle {
                    app.set_is_shelf_drop_hover(false);
                    if !region_is_collapsed.get() {
                        if let Some(deadline) = region_shrink_deadline.get() {
                            if now >= deadline {
                                allow_mid_collapse_reenter.set(false);
                                region_shrink_deadline.set(None);
                                wide_shrink_deadline.set(None);
                                let mode = if want_wide {
                                    win32::HitRegionMode::WidePill
                                } else {
                                    win32::HitRegionMode::CompactPill
                                };
                                win32::set_hit_region_mode(app.window(), mode);
                                region_mode.set(mode);
                                region_is_collapsed.set(true);
                                sync_glass_engine(&app, false, true);
                            }
                        }
                    } else if want_wide {
                        // Live activity active while collapsed -> disable glass during 260ms widen morph
                        wide_shrink_deadline.set(None);
                        if region_mode.get() != win32::HitRegionMode::WidePill {
                            disable_glass_for_morph(&app);
                            win32::set_hit_region_mode(app.window(), win32::HitRegionMode::WidePill);
                            region_mode.set(win32::HitRegionMode::WidePill);
                            schedule_glass_wide_settle(&app);
                        }
                    } else if region_mode.get() == win32::HitRegionMode::WidePill {
                        // All live activities ended -> pause glass & wait ~275ms (after 240ms shrink morph) before shrinking region
                        match wide_shrink_deadline.get() {
                            None => {
                                disable_glass_for_morph(&app);
                                wide_shrink_deadline.set(Some(now + Duration::from_millis(275)));
                            }
                            Some(deadline) if now >= deadline => {
                                wide_shrink_deadline.set(None);
                                win32::set_hit_region_mode(
                                    app.window(),
                                    win32::HitRegionMode::CompactPill,
                                );
                                region_mode.set(win32::HitRegionMode::CompactPill);
                                sync_glass_engine(&app, false, true);
                            }
                            Some(_) => {}
                        }
                    }
                }
            }
        });
    }

    // Fullscreen & Game Auto-Hide helpers: hide ONCE with SW_HIDE and skip all further z-order/region calls
    let enter_fullscreen_hide = {
        let fullscreen_hide_rgn_timer = fullscreen_hide_rgn_timer.clone();
        let region_is_collapsed = region_is_collapsed.clone();
        let region_mode = region_mode.clone();
        let leave_deadline = leave_deadline.clone();
        let region_shrink_deadline = region_shrink_deadline.clone();
        let allow_mid_collapse_reenter = allow_mid_collapse_reenter.clone();
        let wide_shrink_deadline = wide_shrink_deadline.clone();
        let external_drag = external_drag.clone();
        let wave_timer = wave_timer.clone();
        let wave_phase = wave_phase.clone();
        let stats_ctrl = stats_ctrl.clone();
        let clipboard_ctrl = clipboard_ctrl.clone();
        let collapse_trim_timer = collapse_trim_timer.clone();
        let morph_active_until = morph_active_until.clone();

        Rc::new(move |app: &AppWindow| {
            if app.get_fullscreen_hidden() {
                return;
            }
            fullscreen_hide_rgn_timer.stop();
            let was_expanded = app.get_is_expanded();
            leave_deadline.set(None);
            region_shrink_deadline.set(None);
            allow_mid_collapse_reenter.set(false);
            wide_shrink_deadline.set(None);
            morph_active_until.set(None);
            disable_glass_for_morph(app);
            external_drag.set(false);
            app.set_is_shelf_drop_hover(false);
            app.set_is_expanded(false);
            app.set_fullscreen_hidden(true);
            stop_outside_click_watcher();
            clear_wifi_password_focus(app);
            let prev_fg = PREV_FOREGROUND_BEFORE_EXPAND.take();
            win32::deactivate_notch_on_collapse(app.window(), prev_fg);
            win32::set_window_visible(app.window(), false);
            region_mode.set(win32::HitRegionMode::Hidden);
            region_is_collapsed.set(true);
            sync_wave_timer(app, &wave_timer, &wave_phase);
            stats_ctrl.sync(app);
            clipboard_ctrl.sync_timer(app);
            sync_connect_tab(app);
            if was_expanded {
                schedule_collapse_trim(&collapse_trim_timer);
            }
        })
    };

    let exit_fullscreen_hide = {
        let pill_user_hidden = pill_user_hidden.clone();
        let fullscreen_hide_rgn_timer = fullscreen_hide_rgn_timer.clone();
        let region_is_collapsed = region_is_collapsed.clone();
        let region_mode = region_mode.clone();
        let leave_deadline = leave_deadline.clone();
        let region_shrink_deadline = region_shrink_deadline.clone();
        let allow_mid_collapse_reenter = allow_mid_collapse_reenter.clone();
        let wide_shrink_deadline = wide_shrink_deadline.clone();
        let wave_timer = wave_timer.clone();
        let wave_phase = wave_phase.clone();
        let stats_ctrl = stats_ctrl.clone();
        let clipboard_ctrl = clipboard_ctrl.clone();

        Rc::new(move |app: &AppWindow| {
            fullscreen_hide_rgn_timer.stop();
            // Never self-heal or pop the pill back up while the user hid it to the system tray.
            if pill_user_hidden.get() || !app.get_is_notch_visible() {
                return;
            }
            if !app.get_fullscreen_hidden()
                && region_mode.get() != win32::HitRegionMode::Hidden
            {
                return;
            }
            let mode = if app.get_pill_live_wide() {
                win32::HitRegionMode::WidePill
            } else {
                win32::HitRegionMode::CompactPill
            };
            win32::set_hit_region_mode(app.window(), mode);
            region_mode.set(mode);
            region_is_collapsed.set(true);
            leave_deadline.set(None);
            region_shrink_deadline.set(None);
            allow_mid_collapse_reenter.set(false);
            wide_shrink_deadline.set(None);
            app.set_fullscreen_hidden(false);
            win32::set_window_visible(app.window(), true);
            sync_glass_engine(app, false, true);
            sync_wave_timer(app, &wave_timer, &wave_phase);
            stats_ctrl.sync(app);
            clipboard_ctrl.sync_timer(app);
            sync_connect_tab(app);
        })
    };

    // Register hook so collapsing an Alt+N In-Game Overlay immediately resumes Fullscreen Auto-Hide
    {
        let fullscreen_auto_hide_h = fullscreen_auto_hide.clone();
        let pill_user_hidden_h = pill_user_hidden.clone();
        let enter_fs_h = enter_fullscreen_hide.clone();
        RESUME_FS_HOOK.with(|cell| {
            *cell.borrow_mut() = Some(Rc::new(move |app: &AppWindow| {
                if !pill_user_hidden_h.get()
                    && fullscreen_auto_hide_h.get()
                    && app.get_is_notch_visible()
                    && win32::is_fullscreen_app_active(app.window())
                {
                    enter_fs_h(app);
                }
            }));
        });
    }

    // Lightweight 500ms Fullscreen Detector (zero CPU impact, paused while actively dragging or morphing)
    let fullscreen_poll_timer = Timer::default();
    {
        let weak = app.as_weak();
        let configured = configured.clone();
        let is_dragging = is_dragging.clone();
        let morph_active_until = morph_active_until.clone();
        let fullscreen_auto_hide = fullscreen_auto_hide.clone();
        let shelf_ctrl = shelf_ctrl.clone();
        let pill_user_hidden = pill_user_hidden.clone();
        let enter_fs = enter_fullscreen_hide.clone();
        let exit_fs = exit_fullscreen_hide.clone();
        let config_state = config_state.clone();
        let game_hud_ctrl = game_hud_ctrl.clone();
        let hud_auto_shown_for_fs = hud_auto_shown_for_fs.clone();
        let hud_dismissed_fullscreen_pid = hud_dismissed_fullscreen_pid.clone();
        let last_active_fullscreen_pid = last_active_fullscreen_pid.clone();
        let last_dismissed_pid_check = last_dismissed_pid_check.clone();
        let set_hud_visible_state = set_hud_visible_state.clone();

        fullscreen_poll_timer.start(TimerMode::Repeated, Duration::from_millis(500), move || {
            let Some(app) = weak.upgrade() else {
                return;
            };
            if !configured.get() {
                return;
            }
            let in_fs = win32::is_fullscreen_app_active(app.window());
            let prev_fs = win32::is_foreground_fullscreen_cached();
            win32::set_foreground_fullscreen_cached(in_fs);
            let fs_pid = if in_fs {
                win32::foreground_fullscreen_pid(app.window())
            } else {
                None
            };
            if let Some(pid) = fs_pid {
                last_active_fullscreen_pid.set(Some(pid));
            }
            game_hud_ctrl.set_in_fullscreen(in_fs);

            // Pause Liquid Glass live/wallpaper engine during fullscreen games EVEN when
            // Fullscreen Auto-Hide is OFF (resumes automatically on exit or Alt+N summon).
            if in_fs != prev_fs {
                if in_fs && !GAMING_OVERLAY_OVERRIDE.get() {
                    set_glass_paused(true);
                } else if !in_fs && !pill_user_hidden.get() && app.get_is_notch_visible() {
                    sync_glass_engine(&app, is_dragging.get(), true);
                }
            }

            // Auto-show / auto-hide Performance HUD for fullscreen apps with per-game PID dismissal memory
            if in_fs {
                let dismissed = hud_dismissed_fullscreen_pid.get();
                if let (Some(dpid), Some(cur_pid)) = (dismissed, fs_pid)
                    && dpid != cur_pid
                {
                    // Different fullscreen game/app focused: clear stale dismissal
                    hud_dismissed_fullscreen_pid.set(None);
                }
                let is_dismissed_for_current = matches!(
                    (hud_dismissed_fullscreen_pid.get(), fs_pid),
                    (Some(dpid), Some(cur_pid)) if dpid == cur_pid
                );
                let want_auto = config_state.borrow().hud_auto_show_fullscreen;
                if want_auto && !game_hud_ctrl.is_visible() && !is_dismissed_for_current {
                    hud_auto_shown_for_fs.set(true);
                    set_hud_visible_state(&app, true, true);
                }
            } else {
                // Only clear dismissed PID once the dismissed game process actually exits (~2s poll)
                if let Some(dpid) = hud_dismissed_fullscreen_pid.get() {
                    let should_check = last_dismissed_pid_check
                        .get()
                        .is_none_or(|t| t.elapsed() >= Duration::from_secs(2));
                    if should_check {
                        last_dismissed_pid_check.set(Some(Instant::now()));
                        if !win32::is_process_alive(dpid) {
                            hud_dismissed_fullscreen_pid.set(None);
                            if last_active_fullscreen_pid.get() == Some(dpid) {
                                last_active_fullscreen_pid.set(None);
                            }
                        }
                    }
                }
                if hud_auto_shown_for_fs.replace(false) && !config_state.borrow().hud_enabled {
                    set_hud_visible_state(&app, false, false);
                }
            }

            if is_dragging.get()
                || is_morph_active(&morph_active_until)
                || shelf_ctrl.is_drag_out_active()
                || pill_user_hidden.get()
                || !app.get_is_notch_visible()
            {
                return;
            }
            if !fullscreen_auto_hide.get() {
                GAMING_OVERLAY_OVERRIDE.set(false);
                exit_fs(&app);
                return;
            }
            if in_fs {
                if !GAMING_OVERLAY_OVERRIDE.get() {
                    enter_fs(&app);
                }
            } else {
                GAMING_OVERLAY_OVERRIDE.set(false);
                exit_fs(&app);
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
        let allow_mid_collapse_reenter = allow_mid_collapse_reenter.clone();
        let morph_active_until = morph_active_until.clone();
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
                collapse_notch_now(
                    &app,
                    false,
                    &leave_deadline,
                    &region_shrink_deadline,
                    &allow_mid_collapse_reenter,
                    &morph_active_until,
                    &wave_timer,
                    &wave_phase,
                    &stats_ctrl,
                    &clipboard_ctrl,
                    &collapse_trim_timer,
                );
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
        let power_ctrl = power_ctrl.clone();
        app.on_tab_changed(move |_tab| {
            if let Some(app) = weak.upgrade() {
                power_ctrl.on_closed(&app);
                stats_ctrl.sync(&app);
                clipboard_ctrl.sync_timer(&app);
                sync_connect_tab(&app);
            }
        });
    }

    // Connect tab callbacks (native Wi-Fi & Bluetooth Control Center)
    {
        let tx = wifi_tx.clone();
        let weak = app.as_weak();
        app.on_wifi_toggle_radio(move || {
            let Some(app) = weak.upgrade() else {
                return;
            };
            if !wifi::try_begin_toggle() {
                return;
            }
            let target = !app.get_wifi_radio_on();
            app.set_wifi_radio_busy(true);
            app.set_wifi_radio_on(target);
            app.set_wifi_status_text(SharedString::from(if target {
                "Turning Wi-Fi on..."
            } else {
                "Turning Wi-Fi off..."
            }));
            app.window().request_redraw();
            let _ = tx.send(WifiCommand::ToggleRadio(target));
        });
    }
    {
        let weak = app.as_weak();
        let leave_deadline = leave_deadline.clone();
        let region_shrink_deadline = region_shrink_deadline.clone();
        let allow_mid_collapse_reenter = allow_mid_collapse_reenter.clone();
        let morph_active_until = morph_active_until.clone();
        let wave_timer = wave_timer.clone();
        let wave_phase = wave_phase.clone();
        let stats_ctrl = stats_ctrl.clone();
        let clipboard_ctrl = clipboard_ctrl.clone();
        let collapse_trim_timer = collapse_trim_timer.clone();
        app.on_wifi_open_flyout(move || {
            if let Some(app) = weak.upgrade() {
                collapse_notch_now(
                    &app,
                    false,
                    &leave_deadline,
                    &region_shrink_deadline,
                    &allow_mid_collapse_reenter,
                    &morph_active_until,
                    &wave_timer,
                    &wave_phase,
                    &stats_ctrl,
                    &clipboard_ctrl,
                    &collapse_trim_timer,
                );
            }
            std::thread::spawn(|| {
                std::thread::sleep(Duration::from_millis(120));
                win32::open_ms_settings("ms-availablenetworks:");
            });
        });
    }
    {
        let tx = wifi_tx.clone();
        app.on_wifi_scan_nearby_optin(move || {
            let _ = tx.send(WifiCommand::ScanNearbyOptIn);
        });
    }
    {
        let tx = wifi_tx.clone();
        app.on_wifi_rescan(move || {
            let _ = tx.send(WifiCommand::ScanNearbyOptIn);
        });
    }
    {
        let tx = wifi_tx.clone();
        app.on_wifi_disconnect(move || {
            let _ = tx.send(WifiCommand::Disconnect);
        });
    }
    {
        let tx = wifi_tx.clone();
        app.on_wifi_connect_saved(move |ssid, profile_name| {
            let _ = tx.send(WifiCommand::Connect {
                ssid: ssid.to_string(),
                password: None,
                profile_name: profile_name.to_string(),
                auth_algo: 0,
                security_kind: 1,
            });
        });
    }
    {
        let tx = wifi_tx.clone();
        app.on_wifi_connect_open(move |ssid| {
            let _ = tx.send(WifiCommand::Connect {
                ssid: ssid.to_string(),
                password: None,
                profile_name: String::new(),
                auth_algo: 1,
                security_kind: 0,
            });
        });
    }
    {
        let tx = wifi_tx.clone();
        let weak = app.as_weak();
        app.on_wifi_connect_password(move |ssid, password, auth_algo| {
            let pw = password.to_string();
            if let Some(app) = weak.upgrade() {
                clear_wifi_password_focus(&app);
            }
            if !pw.is_empty() {
                let _ = tx.send(WifiCommand::Connect {
                    ssid: ssid.to_string(),
                    password: Some(pw),
                    profile_name: String::new(),
                    auth_algo,
                    security_kind: 1,
                });
            }
        });
    }
    {
        let tx = wifi_tx.clone();
        app.on_wifi_forget(move |profile_name| {
            let _ = tx.send(WifiCommand::Forget {
                profile_name: profile_name.to_string(),
            });
        });
    }
    {
        let weak = app.as_weak();
        let leave_deadline = leave_deadline.clone();
        app.on_wifi_password_focus_changed(move |focused| {
            if let Some(app) = weak.upgrade() {
                if focused {
                    leave_deadline.set(None);
                }
                win32::set_focus_handoff(app.window(), focused);
            }
        });
    }
    {
        let tx = bt_tx.clone();
        let weak = app.as_weak();
        app.on_bt_toggle_radio(move || {
            let Some(app) = weak.upgrade() else {
                return;
            };
            if !bluetooth::try_begin_toggle() {
                return;
            }
            let target = !app.get_bt_radio_on();
            // Set loading BEFORE flipping radio_on so "No paired Bluetooth devices" never flashes
            if target {
                app.set_bt_loading_devices(true);
            } else {
                app.set_bt_loading_devices(false);
                app.set_bt_busy_addr(SharedString::from(""));
                app.set_bt_busy_action(SharedString::from(""));
            }
            app.set_bt_radio_busy(true);
            app.set_bt_radio_on(target);
            app.set_bt_status_text(SharedString::from(if target {
                "Turning Bluetooth on..."
            } else {
                "Turning Bluetooth off..."
            }));
            app.window().request_redraw();
            let _ = tx.send(BtCommand::ToggleRadio(target));
        });
    }
    {
        let tx = bt_tx.clone();
        let weak = app.as_weak();
        app.on_bt_toggle_scan(move || {
            if let Some(app) = weak.upgrade() {
                if app.get_bt_scanning() {
                    let _ = tx.send(BtCommand::StopScan);
                } else {
                    let _ = tx.send(BtCommand::StartScan);
                }
            }
        });
    }
    {
        let tx = bt_tx.clone();
        let weak = app.as_weak();
        app.on_bt_connect_device(move |addr_hex, name, is_ble| {
            if let Some(app) = weak.upgrade() {
                app.set_bt_busy_addr(addr_hex.clone());
                app.set_bt_busy_action(SharedString::from("connect"));
                app.set_bt_status_text(SharedString::from("Connecting..."));
                app.window().request_redraw();
            }
            let _ = tx.send(BtCommand::Connect {
                address: parse_mac_hex(&addr_hex),
                name: name.to_string(),
                is_ble,
            });
        });
    }
    {
        let tx = bt_tx.clone();
        let weak = app.as_weak();
        app.on_bt_disconnect_device(move |addr_hex, name, is_ble| {
            if let Some(app) = weak.upgrade() {
                app.set_bt_busy_addr(addr_hex.clone());
                app.set_bt_busy_action(SharedString::from("disconnect"));
                app.set_bt_status_text(SharedString::from("Disconnecting..."));
                app.window().request_redraw();
            }
            let _ = tx.send(BtCommand::Disconnect {
                address: parse_mac_hex(&addr_hex),
                name: name.to_string(),
                is_ble,
            });
        });
    }
    {
        let tx = bt_tx.clone();
        app.on_bt_unpair_device(move |addr_hex, device_id, is_ble| {
            let _ = tx.send(BtCommand::Unpair {
                address: parse_mac_hex(&addr_hex),
                device_id: device_id.to_string(),
                is_ble,
            });
        });
    }
    {
        let tx = bt_tx.clone();
        app.on_bt_pair_device(move |addr_hex, device_id, _name, is_ble| {
            let _ = tx.send(BtCommand::Pair {
                address: parse_mac_hex(&addr_hex),
                device_id: device_id.to_string(),
                is_ble,
            });
        });
    }
    app.on_open_settings_uri(|uri| {
        win32::open_ms_settings(&uri);
    });
    app.on_set_brightness(move |val| {
        let clamped = val.clamp(0, 100) as u8;
        HARDWARE_UI_CTX.with(|cell| {
            if let Some(hw) = cell.borrow().as_ref() {
                hw.brightness.set_brightness(clamped);
            }
        });
    });
    app.on_brightness_drag_active(move |dragging| {
        set_glass_paused(dragging);
    });
    app.on_set_volume(move |val| {
        let clamped = val.clamp(0, 100) as u8;
        HARDWARE_UI_CTX.with(|cell| {
            if let Some(hw) = cell.borrow().as_ref() {
                hw.volume.set_master_volume(clamped);
            }
        });
    });
    app.on_volume_drag_active(move |dragging| {
        set_glass_paused(dragging);
        HARDWARE_UI_CTX.with(|cell| {
            if let Some(hw) = cell.borrow().as_ref() {
                hw.volume.set_hud_suppressed(dragging);
            }
        });
    });
    app.on_media_scrub_drag_active(move |dragging| {
        set_glass_paused(dragging);
    });
    app.on_toggle_volume_mute(move || {
        HARDWARE_UI_CTX.with(|cell| {
            if let Some(hw) = cell.borrow().as_ref() {
                hw.volume.toggle_master_mute();
            }
        });
    });
    app.on_toggle_mic_mute(move || {
        HARDWARE_UI_CTX.with(|cell| {
            if let Some(hw) = cell.borrow().as_ref() {
                hw.volume.toggle_mic_mute();
            }
        });
    });
    app.on_toggle_night_light(move || {
        HARDWARE_UI_CTX.with(|cell| {
            if let Some(hw) = cell.borrow().as_ref() {
                hw.night_light.toggle();
            }
        });
    });
    {
        let weak = app.as_weak();
        app.on_open_connect_drawer(move |subview| {
            let Some(app) = weak.upgrade() else {
                return;
            };
            app.set_control_center_subtab(subview);
            CONNECT_UI_CTX.with(|cell| {
                if let Some(ctx) = cell.borrow().as_ref() {
                    if subview == 1 {
                        let _ = ctx.wifi_tx.send(WifiCommand::RefreshNow);
                    } else if subview == 2 {
                        let _ = ctx.bt_tx.send(BtCommand::RefreshNow);
                    }
                }
            });
            app.window().request_redraw();
        });
    }
    {
        let weak = app.as_weak();
        let leave_deadline = leave_deadline.clone();
        let region_shrink_deadline = region_shrink_deadline.clone();
        let allow_mid_collapse_reenter = allow_mid_collapse_reenter.clone();
        let morph_active_until = morph_active_until.clone();
        let wave_timer = wave_timer.clone();
        let wave_phase = wave_phase.clone();
        let stats_ctrl = stats_ctrl.clone();
        let clipboard_ctrl = clipboard_ctrl.clone();
        let collapse_trim_timer = collapse_trim_timer.clone();
        app.on_open_task_manager(move || {
            if let Some(app) = weak.upgrade() {
                collapse_notch_now(
                    &app,
                    false,
                    &leave_deadline,
                    &region_shrink_deadline,
                    &allow_mid_collapse_reenter,
                    &morph_active_until,
                    &wave_timer,
                    &wave_phase,
                    &stats_ctrl,
                    &clipboard_ctrl,
                    &collapse_trim_timer,
                );
            }
            win32::open_task_manager();
        });
    }
    app.on_open_audio_output(move || {
        win32::trigger_sound_output_flyout();
    });

    {
        let weak = app.as_weak();
        let config_state = config_state.clone();
        let is_dragging = is_dragging.clone();
        let region_mode = region_mode.clone();
        let region_is_collapsed = region_is_collapsed.clone();
        let morph_active_until = morph_active_until.clone();
        let settings_ctrl = settings_ctrl.clone();
        let game_hud_ctrl_t = game_hud_ctrl.clone();
        app.on_toggle_theme(move || {
            if let Some(app) = weak.upgrade() {
                let next_id = (app.get_theme_id() + 1) % config::THEME_COUNT;
                app.set_theme_id(next_id);
                app.set_is_glass_theme(next_id == config::THEME_ID_GLASS);
                let mut cfg = config_state.borrow_mut();
                cfg.set_theme_id(next_id);
                config::save_config(&cfg);
                drop(cfg);
                settings_ctrl.sync_theme_if_open(next_id);
                game_hud_ctrl_t.sync_appearance_and_layout();
                sync_glass_after_theme_change(
                    &app,
                    &is_dragging,
                    &region_mode,
                    &region_is_collapsed,
                    &morph_active_until,
                );
            }
        });
    }
    {
        let weak = app.as_weak();
        let config_state = config_state.clone();
        let is_dragging = is_dragging.clone();
        let region_mode = region_mode.clone();
        let region_is_collapsed = region_is_collapsed.clone();
        let morph_active_until = morph_active_until.clone();
        let settings_ctrl = settings_ctrl.clone();
        let game_hud_ctrl_t = game_hud_ctrl.clone();
        app.on_select_theme(move |theme_id| {
            let clamped = theme_id.clamp(0, config::THEME_COUNT - 1);
            if let Some(app) = weak.upgrade() {
                app.set_theme_id(clamped);
                app.set_is_glass_theme(clamped == config::THEME_ID_GLASS);
                let mut cfg = config_state.borrow_mut();
                cfg.set_theme_id(clamped);
                config::save_config(&cfg);
                drop(cfg);
                settings_ctrl.sync_theme_if_open(clamped);
                game_hud_ctrl_t.sync_appearance_and_layout();
                sync_glass_after_theme_change(
                    &app,
                    &is_dragging,
                    &region_mode,
                    &region_is_collapsed,
                    &morph_active_until,
                );
            }
        });
    }
    {
        let settings_ctrl = settings_ctrl.clone();
        let settings_cbs_slot = settings_cbs_slot.clone();
        let fps_ctrl = fps_ctrl.clone();
        let hotkey_mgr = hotkey_mgr.clone();
        app.on_open_settings(move || {
            if let Some(cbs) = settings_cbs_slot.borrow().as_ref() {
                let hk = hotkey_mgr.borrow();
                settings_ctrl.open_or_focus(
                    cbs,
                    fps_ctrl.borrow().status(),
                    hk.overlay_error.as_deref().unwrap_or(""),
                    hk.hud_error.as_deref().unwrap_or(""),
                );
            }
        });
    }
    // 2-way synced Game HUD quick toggle chip in Tools (Tab 2)
    {
        let weak = app.as_weak();
        let config_state = config_state.clone();
        let game_hud_ctrl = game_hud_ctrl.clone();
        let hud_auto_shown_for_fs = hud_auto_shown_for_fs.clone();
        let hud_dismissed_fullscreen_pid = hud_dismissed_fullscreen_pid.clone();
        let last_active_fullscreen_pid = last_active_fullscreen_pid.clone();
        let last_dismissed_pid_check = last_dismissed_pid_check.clone();
        let set_hud_visible_state = set_hud_visible_state.clone();
        let settings_ctrl = settings_ctrl.clone();
        app.on_toggle_game_hud(move || {
            let Some(app) = weak.upgrade() else {
                return;
            };
            let fs_pid = win32::foreground_fullscreen_pid(app.window());
            let in_fs = fs_pid.is_some();
            let next = !game_hud_ctrl.is_visible();
            hud_auto_shown_for_fs.set(false);
            if next {
                hud_dismissed_fullscreen_pid.set(None);
            } else if let Some(pid) = fs_pid.or_else(|| last_active_fullscreen_pid.get()) {
                if win32::is_process_alive(pid) {
                    hud_dismissed_fullscreen_pid.set(Some(pid));
                    last_dismissed_pid_check.set(Some(Instant::now()));
                } else if last_active_fullscreen_pid.get() == Some(pid) {
                    last_active_fullscreen_pid.set(None);
                }
            }
            {
                let mut cfg = config_state.borrow_mut();
                cfg.hud_enabled = next;
                config::save_config(&cfg);
            }
            set_hud_visible_state(&app, next, in_fs);
            settings_ctrl.sync_hud_enabled_if_open(next);
        });
    }
    {
        let weak = app.as_weak();
        let config_state = config_state.clone();
        let is_dragging = is_dragging.clone();
        app.on_pill_scrolled(move |dir| {
            let Some(app) = weak.upgrade() else {
                return;
            };
            if app.get_is_expanded() || app.get_fullscreen_hidden() || is_dragging.get() {
                return;
            }
            if !win32::allow_slint_pill_scroll() {
                return;
            }
            let mode = config_state.borrow().pill_scroll_mode.clone();
            if mode == "volume" {
                let next = (app.get_volume_percent() + dir.signum() * 4).clamp(0, 100) as u8;
                HARDWARE_UI_CTX.with(|cell| {
                    if let Some(hw) = cell.borrow().as_ref() {
                        hw.volume.set_master_volume(next);
                    }
                });
                apply_volume_update(volume::VolumeState {
                    percent: next,
                    muted: app.get_volume_muted(),
                    show_hud: true,
                });
                app.window().request_redraw();
            } else if mode == "brightness" {
                let next = (app.get_brightness_percent() + dir.signum() * 5).clamp(0, 100) as u8;
                HARDWARE_UI_CTX.with(|cell| {
                    if let Some(hw) = cell.borrow().as_ref() {
                        hw.brightness.set_brightness(next);
                    }
                });
                show_brightness_hud(next);
                app.window().request_redraw();
            }
        });
    }

    // Focus Timer callbacks (click/drag only — zero keyboard focus stealing)
    {
        let weak = app.as_weak();
        let focus = focus_timer_ctrl.clone();
        app.on_timer_select_preset(move |mins| {
            if let Some(app) = weak.upgrade() {
                focus.select_preset(&app, mins);
            }
        });
    }
    {
        let weak = app.as_weak();
        let focus = focus_timer_ctrl.clone();
        app.on_timer_adjust_mins(move |delta| {
            if let Some(app) = weak.upgrade() {
                focus.adjust_minutes(&app, delta);
            }
        });
    }
    {
        let weak = app.as_weak();
        let focus = focus_timer_ctrl.clone();
        app.on_timer_set_mins(move |mins| {
            if let Some(app) = weak.upgrade() {
                focus.set_duration_minutes(&app, mins);
            }
        });
    }
    {
        let weak = app.as_weak();
        let focus = focus_timer_ctrl.clone();
        app.on_timer_toggle_run(move || {
            if let Some(app) = weak.upgrade() {
                focus.toggle_run(&app);
            }
        });
    }
    {
        let weak = app.as_weak();
        let focus = focus_timer_ctrl.clone();
        app.on_timer_reset(move || {
            if let Some(app) = weak.upgrade() {
                focus.reset(&app);
            }
        });
    }

    // Home Bento manual weather refresh callback
    {
        let weak = app.as_weak();
        let tx = weather_tx.clone();
        app.on_weather_refresh(move || {
            if let Some(app) = weak.upgrade() {
                app.set_weather_loading(true);
                if !app.get_weather_has_data() {
                    app.set_weather_condition(SharedString::from("Updating..."));
                }
            }
            let _ = tx.send(WeatherCommand::Refresh);
        });
    }

    // Home Bento Live Notifications callbacks (in-memory clear/dismiss + collapse & Win+N)
    {
        let tx = notif_tx.clone();
        app.on_notif_clear_all(move || {
            let _ = tx.send(NotificationsCommand::ClearAll);
        });
    }
    {
        let tx = notif_tx.clone();
        app.on_notif_dismiss(move |id| {
            let _ = tx.send(NotificationsCommand::Dismiss(id as i64));
        });
    }
    {
        let weak = app.as_weak();
        let leave_deadline = leave_deadline.clone();
        let region_shrink_deadline = region_shrink_deadline.clone();
        let allow_mid_collapse_reenter = allow_mid_collapse_reenter.clone();
        let morph_active_until = morph_active_until.clone();
        let wave_timer = wave_timer.clone();
        let wave_phase = wave_phase.clone();
        let stats_ctrl = stats_ctrl.clone();
        let clipboard_ctrl = clipboard_ctrl.clone();
        let collapse_trim_timer = collapse_trim_timer.clone();
        app.on_notif_open_center(move || {
            if let Some(app) = weak.upgrade() {
                collapse_notch_now(
                    &app,
                    false,
                    &leave_deadline,
                    &region_shrink_deadline,
                    &allow_mid_collapse_reenter,
                    &morph_active_until,
                    &wave_timer,
                    &wave_phase,
                    &stats_ctrl,
                    &clipboard_ctrl,
                    &collapse_trim_timer,
                );
            }
            win32::open_windows_notifications();
        });
    }

    // Battery Saver & Power Options Popover callbacks (zero background polling; 2-click safety confirm)
    {
        let weak = app.as_weak();
        let power_ctrl = power_ctrl.clone();
        app.on_battery_popover_opened(move || {
            if let Some(app) = weak.upgrade() {
                power_ctrl.on_battery_opened(&app);
            }
        });
    }
    {
        let weak = app.as_weak();
        let power_ctrl = power_ctrl.clone();
        app.on_power_popover_closed(move || {
            if let Some(app) = weak.upgrade() {
                power_ctrl.on_closed(&app);
            }
        });
    }
    {
        let weak = app.as_weak();
        let power_ctrl = power_ctrl.clone();
        app.on_power_disarm(move || {
            if let Some(app) = weak.upgrade() {
                power_ctrl.disarm(&app);
            }
        });
    }
    {
        let weak = app.as_weak();
        let power_ctrl = power_ctrl.clone();
        app.on_toggle_battery_saver(move || {
            if let Some(app) = weak.upgrade() {
                power_ctrl.toggle_battery_saver(&app);
            }
        });
    }
    {
        let weak = app.as_weak();
        let power_ctrl = power_ctrl.clone();
        let settle_before_lock_or_sleep = settle_before_lock_or_sleep.clone();
        let leave_deadline = leave_deadline.clone();
        let region_shrink_deadline = region_shrink_deadline.clone();
        let allow_mid_collapse_reenter = allow_mid_collapse_reenter.clone();
        let morph_active_until = morph_active_until.clone();
        let wave_timer = wave_timer.clone();
        let wave_phase = wave_phase.clone();
        let stats_ctrl = stats_ctrl.clone();
        let clipboard_ctrl = clipboard_ctrl.clone();
        let collapse_trim_timer = collapse_trim_timer.clone();

        app.on_power_action_clicked(move |action| {
            let Some(app) = weak.upgrade() else {
                return;
            };
            match action {
                // Lock: instant 1-click — settle UI & compact region, redraw, wait ~220ms on bg thread, then lock
                0 => {
                    settle_before_lock_or_sleep(&app);
                    std::thread::spawn(|| {
                        std::thread::sleep(Duration::from_millis(220));
                        power::lock_workstation();
                    });
                }
                // Sleep (1), Restart (2), Shutdown (3): 2-click safety confirmation
                1 | 2 | 3 => {
                    if power_ctrl.armed_action.get() != action {
                        power_ctrl.arm(&app, action);
                        return;
                    }
                    match action {
                        1 => {
                            settle_before_lock_or_sleep(&app);
                            std::thread::spawn(|| {
                                std::thread::sleep(Duration::from_millis(220));
                                power::sleep();
                            });
                        }
                        2 => {
                            power_ctrl.on_closed(&app);
                            app.set_power_popover_open(false);
                            collapse_notch_now(
                                &app,
                                false,
                                &leave_deadline,
                                &region_shrink_deadline,
                                &allow_mid_collapse_reenter,
                                &morph_active_until,
                                &wave_timer,
                                &wave_phase,
                                &stats_ctrl,
                                &clipboard_ctrl,
                                &collapse_trim_timer,
                            );
                            power::restart();
                        }
                        3 => {
                            power_ctrl.on_closed(&app);
                            app.set_power_popover_open(false);
                            collapse_notch_now(
                                &app,
                                false,
                                &leave_deadline,
                                &region_shrink_deadline,
                                &allow_mid_collapse_reenter,
                                &morph_active_until,
                                &wave_timer,
                                &wave_phase,
                                &stats_ctrl,
                                &clipboard_ctrl,
                                &collapse_trim_timer,
                            );
                            power::shutdown();
                        }
                        _ => {}
                    }
                }
                _ => {}
            }
        });
    }

    // Screen Record trigger (collapses normally without SW_HIDE, waits 200ms, triggers capture)
    let record_timer = Rc::new(Timer::default());
    let trigger_screen_record = {
        let weak = app.as_weak();
        let leave_deadline = leave_deadline.clone();
        let region_shrink_deadline = region_shrink_deadline.clone();
        let allow_mid_collapse_reenter = allow_mid_collapse_reenter.clone();
        let morph_active_until = morph_active_until.clone();
        let wave_timer = wave_timer.clone();
        let wave_phase = wave_phase.clone();
        let stats_ctrl = stats_ctrl.clone();
        let clipboard_ctrl_rec = clipboard_ctrl.clone();
        let collapse_trim_timer = collapse_trim_timer.clone();
        let record_timer = record_timer.clone();

        move || {
            if let Some(app) = weak.upgrade() {
                collapse_notch_now(
                    &app,
                    false,
                    &leave_deadline,
                    &region_shrink_deadline,
                    &allow_mid_collapse_reenter,
                    &morph_active_until,
                    &wave_timer,
                    &wave_phase,
                    &stats_ctrl,
                    &clipboard_ctrl_rec,
                    &collapse_trim_timer,
                );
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

    // Explicit header collapse button (glides shut immediately without 1500ms wait)
    // Keep Awake (Caffeine) callbacks in Tools Tab 2
    {
        let weak = app.as_weak();
        let ctrl = keep_awake_ctrl.clone();
        app.on_keep_awake_toggle(move || {
            if let Some(app) = weak.upgrade() {
                ctrl.toggle(&app);
            }
        });
    }
    {
        let weak = app.as_weak();
        let ctrl = keep_awake_ctrl.clone();
        app.on_keep_awake_select_mode(move |mode| {
            if let Some(app) = weak.upgrade() {
                ctrl.select_mode(&app, mode);
            }
        });
    }

    // Shared Hide-to-Tray & Restore-from-Tray helpers (Close × button, Tray "Show Pill", Reset Position, Alt+N)
    let tray_vis_state = Rc::new(Cell::new(tray::TrayVisibilityState::new()));

    let hide_pill_to_tray = {
        let pill_user_hidden = pill_user_hidden.clone();
        let tray_vis_state = tray_vis_state.clone();
        let tray_toggle_item = tray_toggle_item.clone();
        let is_dragging = is_dragging.clone();
        let drag_timer = drag_timer.clone();
        let fullscreen_hide_rgn_timer = fullscreen_hide_rgn_timer.clone();
        let leave_deadline = leave_deadline.clone();
        let region_shrink_deadline = region_shrink_deadline.clone();
        let allow_mid_collapse_reenter = allow_mid_collapse_reenter.clone();
        let wide_shrink_deadline = wide_shrink_deadline.clone();
        let morph_active_until = morph_active_until.clone();
        let region_is_collapsed = region_is_collapsed.clone();
        let region_mode = region_mode.clone();
        let wave_timer = wave_timer.clone();
        let wave_phase = wave_phase.clone();
        let stats_ctrl = stats_ctrl.clone();
        let clipboard_ctrl = clipboard_ctrl.clone();
        let collapse_trim_timer = collapse_trim_timer.clone();

        Rc::new(move |app: &AppWindow| {
            let was_expanded = app.get_is_expanded();
            pill_user_hidden.set(true);
            let mut tv = tray_vis_state.get();
            tv.set_hidden(true);
            tray_vis_state.set(tv);
            GAMING_OVERLAY_OVERRIDE.set(false);
            is_dragging.set(false);
            win32::set_drag_active(false);
            drag_timer.stop();
            fullscreen_hide_rgn_timer.stop();
            stop_glass_settle_timer();
            morph_active_until.set(None);
            leave_deadline.set(None);
            region_shrink_deadline.set(None);
            allow_mid_collapse_reenter.set(false);
            wide_shrink_deadline.set(None);

            // Collapse cleanly to the collapsed pill state FIRST without touching saved (x, y) anchor
            app.set_is_dragging(false);
            app.set_is_shelf_drop_hover(false);
            app.set_is_expanded(false);
            app.set_fullscreen_hidden(false);
            app.set_battery_popover_open(false);
            app.set_power_popover_open(false);
            stop_outside_click_watcher();
            clear_wifi_password_focus(app);
            let prev_fg = PREV_FOREGROUND_BEFORE_EXPAND.take();
            win32::deactivate_notch_on_collapse(app.window(), prev_fg);

            set_glass_paused(true);
            app.set_is_notch_visible(false);
            sync_glass_engine(app, false, false);
            win32::set_window_visible(app.window(), false);

            region_is_collapsed.set(true);
            region_mode.set(win32::HitRegionMode::CompactPill);
            if let Some(item) = tray_toggle_item.borrow().as_ref() {
                item.set_text(tray_vis_state.get().menu_label());
            }
            if was_expanded {
                schedule_collapse_trim(&collapse_trim_timer);
            }
            sync_wave_timer(app, &wave_timer, &wave_phase);
            stats_ctrl.sync(app);
            clipboard_ctrl.sync_timer(app);
            sync_connect_tab(app);
        })
    };

    let restore_pill_visible_at = {
        let pill_user_hidden = pill_user_hidden.clone();
        let tray_vis_state = tray_vis_state.clone();
        let tray_toggle_item = tray_toggle_item.clone();
        let anchor = anchor.clone();
        let fullscreen_hide_rgn_timer = fullscreen_hide_rgn_timer.clone();
        let leave_deadline = leave_deadline.clone();
        let region_shrink_deadline = region_shrink_deadline.clone();
        let allow_mid_collapse_reenter = allow_mid_collapse_reenter.clone();
        let wide_shrink_deadline = wide_shrink_deadline.clone();
        let morph_active_until = morph_active_until.clone();
        let region_is_collapsed = region_is_collapsed.clone();
        let region_mode = region_mode.clone();
        let wave_timer = wave_timer.clone();
        let wave_phase = wave_phase.clone();
        let stats_ctrl = stats_ctrl.clone();
        let clipboard_ctrl = clipboard_ctrl.clone();

        Rc::new(move |app: &AppWindow, target_ax: i32, target_ay: i32| {
            pill_user_hidden.set(false);
            let mut tv = tray_vis_state.get();
            tv.set_hidden(false);
            tray_vis_state.set(tv);
            fullscreen_hide_rgn_timer.stop();
            leave_deadline.set(None);
            region_shrink_deadline.set(None);
            allow_mid_collapse_reenter.set(false);
            wide_shrink_deadline.set(None);
            morph_active_until.set(None);

            // 1. Ensure collapsed target Slint state BEFORE showing OS window
            app.set_is_dragging(false);
            app.set_is_shelf_drop_hover(false);
            app.set_is_expanded(false);
            app.set_fullscreen_hidden(false);
            app.set_is_notch_visible(true);

            // 2. Full Reset-Position-equivalent Win32 show/topmost/region/WS_EX_NOACTIVATE pipeline
            //    preserving target_ax/target_ay (clamping to work area only if off-screen)
            let mode = if app.get_pill_live_wide() {
                win32::HitRegionMode::WidePill
            } else {
                win32::HitRegionMode::CompactPill
            };
            let (valid_ax, valid_ay) = win32::restore_pill_window(
                app.window(),
                target_ax,
                target_ay,
                mode,
                should_exclude_from_capture(app),
            );
            anchor.set((valid_ax, valid_ay));
            region_mode.set(mode);
            region_is_collapsed.set(true);

            // 3. Re-enable Liquid Glass, force immediate Slint repaint, refresh tray label in-place
            app.set_redraw_nonce(app.get_redraw_nonce().wrapping_add(1));
            win32::force_redraw_now(app.window());
            if let Some(item) = tray_toggle_item.borrow().as_ref() {
                item.set_text(tray_vis_state.get().menu_label());
            }
            sync_glass_engine(app, false, true);
            sync_wave_timer(app, &wave_timer, &wave_phase);
            stats_ctrl.sync(app);
            clipboard_ctrl.sync_timer(app);
            sync_connect_tab(app);
        })
    };

    let restore_pill_visible = {
        let anchor = anchor.clone();
        let restore_at = restore_pill_visible_at.clone();
        Rc::new(move |app: &AppWindow| {
            let (cur_ax, cur_ay) = anchor.get();
            restore_at(app, cur_ax, cur_ay);
        })
    };
    RESTORE_PILL_HOOK.with(|cell| {
        *cell.borrow_mut() = Some(restore_pill_visible.clone());
    });

    {
        let weak = app.as_weak();
        let hide_fn = hide_pill_to_tray.clone();
        app.on_hide_to_tray(move || {
            if let Some(app) = weak.upgrade() {
                hide_fn(&app);
            }
        });
    }

    // In-notch Quit button (uses the exact same clean shutdown path as Tray -> Quit Taskpill)
    {
        let config_state = config_state.clone();
        let fps_ctrl = fps_ctrl.clone();
        let hotkey_mgr = hotkey_mgr.clone();
        let game_hud_ctrl = game_hud_ctrl.clone();
        app.on_request_quit(move || {
            config::save_config(&config_state.borrow());
            fps_ctrl.borrow_mut().stop();
            hotkey_mgr.borrow_mut().unregister_all();
            game_hud_ctrl.hide();
            taskbar::emergency_restore();
            release_keep_awake();
            let _ = slint::quit_event_loop();
        });
    }

    // System tray setup & MenuEvent / TrayIconEvent polling timer
    let tray_state = tray::create_tray(fullscreen_auto_hide.get())?;
    *tray_toggle_item.borrow_mut() = Some(tray_state.toggle_visibility.clone());

    // Sync Stats footer Auto-hide toggle with fullscreen_auto_hide, tray, and Settings
    {
        let weak = app.as_weak();
        let config_state = config_state.clone();
        let fullscreen_auto_hide = fullscreen_auto_hide.clone();
        let tray_fs_item = tray_state.fullscreen_auto_hide.clone();
        let settings_ctrl = settings_ctrl.clone();
        let is_dragging = is_dragging.clone();
        let enter_fs = enter_fullscreen_hide.clone();
        let exit_fs = exit_fullscreen_hide.clone();
        app.on_toggle_auto_hide(move || {
            let next = !fullscreen_auto_hide.get();
            fullscreen_auto_hide.set(next);
            tray_fs_item.set_checked(next);
            settings_ctrl.sync_fullscreen_auto_hide_if_open(next);
            {
                let mut cfg = config_state.borrow_mut();
                cfg.fullscreen_auto_hide = next;
                config::save_config(&cfg);
            }
            if let Some(app) = weak.upgrade() {
                app.set_auto_hide(next);
                if !next {
                    exit_fs(&app);
                } else if app.get_is_notch_visible()
                    && !is_dragging.get()
                    && win32::is_fullscreen_app_active(app.window())
                {
                    enter_fs(&app);
                }
            }
        });
    }

    // Build shared callbacks for the lazy on-demand SettingsWindow
    {
        let cbs = Rc::new(settings_window::SettingsCallbacks {
            on_select_theme: {
                let weak = app.as_weak();
                let config_state = config_state.clone();
                let is_dragging = is_dragging.clone();
                let region_mode = region_mode.clone();
                let region_is_collapsed = region_is_collapsed.clone();
                let morph_active_until = morph_active_until.clone();
                let game_hud_ctrl_t = game_hud_ctrl.clone();
                Rc::new(move |theme_id| {
                    let clamped = theme_id.clamp(0, config::THEME_COUNT - 1);
                    if let Some(app) = weak.upgrade() {
                        app.set_theme_id(clamped);
                        app.set_is_glass_theme(clamped == config::THEME_ID_GLASS);
                        let mut cfg = config_state.borrow_mut();
                        cfg.set_theme_id(clamped);
                        config::save_config(&cfg);
                        drop(cfg);
                        game_hud_ctrl_t.sync_appearance_and_layout();
                        sync_glass_after_theme_change(
                            &app,
                            &is_dragging,
                            &region_mode,
                            &region_is_collapsed,
                            &morph_active_until,
                        );
                    }
                })
            },
            on_corner_roundness: {
                let weak = app.as_weak();
                let config_state = config_state.clone();
                Rc::new(move |pct| {
                    let clamped = pct.clamp(50.0, 100.0);
                    {
                        let mut cfg = config_state.borrow_mut();
                        cfg.corner_roundness = clamped;
                        config::save_config(&cfg);
                    }
                    if let Some(app) = weak.upgrade() {
                        app.set_corner_roundness(clamped);
                        win32::set_expanded_corner_radius(
                            app.window(),
                            config::expanded_corner_radius_from_pct(clamped),
                        );
                    }
                })
            },
            on_glass_tint: {
                let weak = app.as_weak();
                let config_state = config_state.clone();
                Rc::new(move |pct| {
                    let clamped = pct.clamp(15.0, 65.0);
                    {
                        let mut cfg = config_state.borrow_mut();
                        cfg.glass_tint_opacity = clamped;
                        config::save_config(&cfg);
                    }
                    if let Some(app) = weak.upgrade() {
                        app.set_glass_tint_opacity(clamped);
                    }
                })
            },
            on_glass_capture_visible: {
                let weak = app.as_weak();
                let config_state = config_state.clone();
                let is_dragging = is_dragging.clone();
                Rc::new(move |visible| {
                    {
                        let mut cfg = config_state.borrow_mut();
                        cfg.glass_capture_visible = visible;
                        config::save_config(&cfg);
                    }
                    if let Some(app) = weak.upgrade() {
                        win32::force_exclude_from_capture(
                            app.window(),
                            should_exclude_from_capture(&app),
                        );
                        sync_glass_engine(&app, is_dragging.get(), true);
                    }
                })
            },
            on_fullscreen_auto_hide: {
                let weak = app.as_weak();
                let config_state = config_state.clone();
                let fullscreen_auto_hide = fullscreen_auto_hide.clone();
                let pill_user_hidden = pill_user_hidden.clone();
                let tray_fs_item = tray_state.fullscreen_auto_hide.clone();
                let is_dragging = is_dragging.clone();
                let enter_fs = enter_fullscreen_hide.clone();
                let exit_fs = exit_fullscreen_hide.clone();
                Rc::new(move |next| {
                    fullscreen_auto_hide.set(next);
                    tray_fs_item.set_checked(next);
                    {
                        let mut cfg = config_state.borrow_mut();
                        cfg.fullscreen_auto_hide = next;
                        config::save_config(&cfg);
                    }
                    if let Some(app) = weak.upgrade() {
                        app.set_auto_hide(next);
                        if !pill_user_hidden.get() {
                            if !next {
                                exit_fs(&app);
                            } else if app.get_is_notch_visible()
                                && !is_dragging.get()
                                && win32::is_fullscreen_app_active(app.window())
                            {
                                enter_fs(&app);
                            }
                        }
                    }
                })
            },
            on_pill_scroll_mode: {
                let weak = app.as_weak();
                let config_state = config_state.clone();
                Rc::new(move |mode_id| {
                    let mode = config::pill_scroll_id_to_mode(mode_id);
                    {
                        let mut cfg = config_state.borrow_mut();
                        cfg.pill_scroll_mode = mode.to_string();
                        config::save_config(&cfg);
                    }
                    if let Some(app) = weak.upgrade() {
                        app.set_pill_scroll_mode(SharedString::from(mode));
                    }
                    if mode == "off" {
                        win32::set_pill_scroll_intercept(false);
                    }
                })
            },
            on_pill_media_art: {
                let weak = app.as_weak();
                let config_state = config_state.clone();
                Rc::new(move |show| {
                    {
                        let mut cfg = config_state.borrow_mut();
                        cfg.pill_media_art = show;
                        config::save_config(&cfg);
                    }
                    if let Some(app) = weak.upgrade() {
                        app.set_pill_media_art(show);
                    }
                })
            },
            on_charging_animation: {
                let weak = app.as_weak();
                let config_state = config_state.clone();
                Rc::new(move |enabled| {
                    {
                        let mut cfg = config_state.borrow_mut();
                        cfg.charging_animation = enabled;
                        config::save_config(&cfg);
                    }
                    if let Some(app) = weak.upgrade() {
                        app.set_charging_animation_enabled(enabled);
                    }
                })
            },
            on_reset_pill_position: {
                let weak = app.as_weak();
                let anchor = anchor.clone();
                let config_state = config_state.clone();
                let is_dragging = is_dragging.clone();
                let drag_timer = drag_timer.clone();
                Rc::new(move || {
                    if let Some(app) = weak.upgrade() {
                        let def = win32::default_anchor(app.window());
                        anchor.set(def);
                        is_dragging.set(false);
                        win32::set_drag_active(false);
                        drag_timer.stop();
                        app.set_is_dragging(false);
                        win32::position_window(app.window(), def.0, def.1);
                        sync_glass_engine(&app, false, true);
                        let (tx, ty) =
                            win32::anchor_to_window_top_left(app.window(), def.0, def.1);
                        let mut cfg = config_state.borrow_mut();
                        cfg.x = Some(tx);
                        cfg.y = Some(ty);
                        config::save_config(&cfg);
                    }
                })
            },
            on_taskbar_changed: {
                let sync_tb = sync_taskbar_state.clone();
                Rc::new(move || {
                    sync_tb(true);
                })
            },
            on_start_with_windows: {
                let tray_sw = tray_state.start_with_windows.clone();
                Rc::new(move |enable| {
                    let _ = win32::set_autostart_enabled(enable);
                    tray_sw.set_checked(win32::is_autostart_enabled());
                })
            },
            on_weather_set_city: {
                let tx = weather_tx.clone();
                Rc::new(move |city| {
                    let _ = tx.send(WeatherCommand::SetCity(city));
                })
            },
            on_weather_auto_detect: {
                let config_state = config_state.clone();
                let tx = weather_tx.clone();
                Rc::new(move || {
                    {
                        let mut cfg = config_state.borrow_mut();
                        cfg.weather_custom_city = None;
                        config::save_config(&cfg);
                    }
                    let _ = tx.send(WeatherCommand::AutoDetect);
                })
            },
            on_weather_unit_changed: {
                let config_state = config_state.clone();
                let tx = weather_tx.clone();
                Rc::new(move |fahrenheit| {
                    {
                        let mut cfg = config_state.borrow_mut();
                        cfg.weather_unit = if fahrenheit { "f" } else { "c" }.to_string();
                        config::save_config(&cfg);
                    }
                    let _ = tx.send(WeatherCommand::SetUnit(fahrenheit));
                })
            },
            on_show_notifications: {
                let weak = app.as_weak();
                let config_state = config_state.clone();
                Rc::new(move |show| {
                    {
                        let mut cfg = config_state.borrow_mut();
                        cfg.show_notifications = show;
                        config::save_config(&cfg);
                    }
                    if let Some(app) = weak.upgrade() {
                        app.set_show_notifications(show);
                    }
                })
            },
            on_hud_enabled_toggled: {
                let weak = app.as_weak();
                let config_state = config_state.clone();
                let hud_auto_shown_for_fs = hud_auto_shown_for_fs.clone();
                let hud_dismissed_fullscreen_pid = hud_dismissed_fullscreen_pid.clone();
                let last_active_fullscreen_pid = last_active_fullscreen_pid.clone();
                let last_dismissed_pid_check = last_dismissed_pid_check.clone();
                let set_hud_visible_state = set_hud_visible_state.clone();
                Rc::new(move |enabled| {
                    let Some(app) = weak.upgrade() else {
                        return;
                    };
                    let fs_pid = win32::foreground_fullscreen_pid(app.window());
                    let in_fs = fs_pid.is_some();
                    hud_auto_shown_for_fs.set(false);
                    if enabled {
                        hud_dismissed_fullscreen_pid.set(None);
                    } else if let Some(pid) = fs_pid.or_else(|| last_active_fullscreen_pid.get()) {
                        if win32::is_process_alive(pid) {
                            hud_dismissed_fullscreen_pid.set(Some(pid));
                            last_dismissed_pid_check.set(Some(Instant::now()));
                        } else if last_active_fullscreen_pid.get() == Some(pid) {
                            last_active_fullscreen_pid.set(None);
                        }
                    }
                    {
                        let mut cfg = config_state.borrow_mut();
                        cfg.hud_enabled = enabled;
                        config::save_config(&cfg);
                    }
                    set_hud_visible_state(&app, enabled, in_fs);
                })
            },
            on_hud_auto_show_fs_toggled: {
                let config_state = config_state.clone();
                let weak = app.as_weak();
                let hud_auto_shown_for_fs = hud_auto_shown_for_fs.clone();
                let hud_dismissed_fullscreen_pid = hud_dismissed_fullscreen_pid.clone();
                let game_hud_ctrl = game_hud_ctrl.clone();
                let set_hud_visible_state = set_hud_visible_state.clone();
                Rc::new(move |enabled| {
                    {
                        let mut cfg = config_state.borrow_mut();
                        cfg.hud_auto_show_fullscreen = enabled;
                        config::save_config(&cfg);
                    }
                    if let Some(app) = weak.upgrade() {
                        let fs_pid = win32::foreground_fullscreen_pid(app.window());
                        let in_fs = fs_pid.is_some();
                        let is_dismissed_for_current = matches!(
                            (hud_dismissed_fullscreen_pid.get(), fs_pid),
                            (Some(dpid), Some(cur_pid)) if dpid == cur_pid
                        );
                        if enabled
                            && in_fs
                            && !game_hud_ctrl.is_visible()
                            && !is_dismissed_for_current
                        {
                            hud_auto_shown_for_fs.set(true);
                            set_hud_visible_state(&app, true, true);
                        } else if !enabled
                            && hud_auto_shown_for_fs.replace(false)
                            && !config_state.borrow().hud_enabled
                        {
                            set_hud_visible_state(&app, false, in_fs);
                        }
                    }
                })
            },
            on_hud_layout_changed: {
                let config_state = config_state.clone();
                let game_hud_ctrl = game_hud_ctrl.clone();
                Rc::new(move |layout_id| {
                    {
                        let mut cfg = config_state.borrow_mut();
                        cfg.hud_layout = config::hud_id_to_layout(layout_id).to_string();
                        config::save_config(&cfg);
                    }
                    game_hud_ctrl.sync_appearance_and_layout();
                })
            },
            on_hud_corner_changed: {
                let config_state = config_state.clone();
                let game_hud_ctrl = game_hud_ctrl.clone();
                Rc::new(move |corner_id| {
                    {
                        let mut cfg = config_state.borrow_mut();
                        cfg.hud_corner = config::hud_id_to_corner(corner_id).to_string();
                        config::save_config(&cfg);
                    }
                    game_hud_ctrl.sync_appearance_and_layout();
                })
            },
            on_hud_opacity_changed: {
                let config_state = config_state.clone();
                let game_hud_ctrl = game_hud_ctrl.clone();
                Rc::new(move |pct| {
                    {
                        let mut cfg = config_state.borrow_mut();
                        cfg.hud_opacity = pct.clamp(50.0, 100.0);
                        config::save_config(&cfg);
                    }
                    game_hud_ctrl.sync_appearance_and_layout();
                })
            },
            on_hud_theme_changed: {
                let config_state = config_state.clone();
                let game_hud_ctrl = game_hud_ctrl.clone();
                Rc::new(move |theme_id| {
                    {
                        let mut cfg = config_state.borrow_mut();
                        cfg.hud_theme = config::hud_id_to_theme(theme_id).to_string();
                        config::save_config(&cfg);
                    }
                    game_hud_ctrl.sync_appearance_and_layout();
                })
            },
            on_hud_text_color_changed: {
                let config_state = config_state.clone();
                let game_hud_ctrl = game_hud_ctrl.clone();
                Rc::new(move |color_id| {
                    {
                        let mut cfg = config_state.borrow_mut();
                        cfg.hud_text_color = config::hud_id_to_text_color(color_id).to_string();
                        config::save_config(&cfg);
                    }
                    game_hud_ctrl.sync_appearance_and_layout();
                })
            },
            on_hud_metric_toggled: {
                let config_state = config_state.clone();
                let game_hud_ctrl = game_hud_ctrl.clone();
                Rc::new(move |idx, val| {
                    {
                        let mut cfg = config_state.borrow_mut();
                        match idx {
                            0 => cfg.hud_show_cpu = val,
                            1 => cfg.hud_show_gpu = val,
                            2 => cfg.hud_show_temp = val,
                            3 => cfg.hud_show_ram = val,
                            _ => {}
                        }
                        config::save_config(&cfg);
                    }
                    game_hud_ctrl.sync_appearance_and_layout();
                })
            },
            on_hud_fps_toggled: {
                let config_state = config_state.clone();
                let sync_fps_engine = sync_fps_engine.clone();
                Rc::new(move |enabled| {
                    {
                        let mut cfg = config_state.borrow_mut();
                        cfg.hud_show_fps = enabled;
                        config::save_config(&cfg);
                    }
                    sync_fps_engine();
                })
            },
            on_hotkey_recording_changed: {
                let hotkey_mgr = hotkey_mgr.clone();
                let config_state = config_state.clone();
                let settings_ctrl = settings_ctrl.clone();
                Rc::new(move |recording| {
                    if recording {
                        hotkey_mgr.borrow_mut().suspend();
                    } else {
                        let (ov, hud) = {
                            let cfg = config_state.borrow();
                            (cfg.hotkey_overlay.clone(), cfg.hotkey_hud.clone())
                        };
                        let mut hk = hotkey_mgr.borrow_mut();
                        hk.resume(&ov, &hud);
                        settings_ctrl.sync_hotkeys_if_open(
                            &ov,
                            hk.overlay_error.as_deref().unwrap_or(""),
                            &hud,
                            hk.hud_error.as_deref().unwrap_or(""),
                            false,
                        );
                    }
                })
            },
            on_hotkey_key_pressed: {
                let config_state = config_state.clone();
                let hotkey_mgr = hotkey_mgr.clone();
                let settings_ctrl = settings_ctrl.clone();
                Rc::new(move |target, ctrl, alt, shift, text| {
                    let (cur_ov, cur_hud) = {
                        let cfg = config_state.borrow();
                        (cfg.hotkey_overlay.clone(), cfg.hotkey_hud.clone())
                    };
                    let other_raw = if target == 1 {
                        cur_hud.as_str()
                    } else {
                        cur_ov.as_str()
                    };
                    match hotkeys::evaluate_captured_key(ctrl, alt, shift, &text, other_raw) {
                        hotkeys::CaptureResult::IgnoreModifier => {}
                        hotkeys::CaptureResult::Cancel => {
                            let mut hk = hotkey_mgr.borrow_mut();
                            hk.resume(&cur_ov, &cur_hud);
                            settings_ctrl.sync_hotkeys_if_open(
                                &cur_ov,
                                hk.overlay_error.as_deref().unwrap_or(""),
                                &cur_hud,
                                hk.hud_error.as_deref().unwrap_or(""),
                                true,
                            );
                        }
                        hotkeys::CaptureResult::Rejected(msg) => {
                            settings_ctrl.set_hotkey_inline_error_if_open(target, msg);
                        }
                        hotkeys::CaptureResult::Accepted(spec) => {
                            let canon = spec.canonical();
                            let (next_ov, next_hud) = {
                                let mut cfg = config_state.borrow_mut();
                                if target == 1 {
                                    cfg.hotkey_overlay = canon;
                                } else {
                                    cfg.hotkey_hud = canon;
                                }
                                config::save_config(&cfg);
                                (cfg.hotkey_overlay.clone(), cfg.hotkey_hud.clone())
                            };
                            let mut hk = hotkey_mgr.borrow_mut();
                            hk.resume(&next_ov, &next_hud);
                            settings_ctrl.sync_hotkeys_if_open(
                                &next_ov,
                                hk.overlay_error.as_deref().unwrap_or(""),
                                &next_hud,
                                hk.hud_error.as_deref().unwrap_or(""),
                                true,
                            );
                        }
                    }
                })
            },
            on_hotkey_clear: {
                let config_state = config_state.clone();
                let hotkey_mgr = hotkey_mgr.clone();
                let settings_ctrl = settings_ctrl.clone();
                Rc::new(move |target| {
                    let (next_ov, next_hud) = {
                        let mut cfg = config_state.borrow_mut();
                        if target == 1 {
                            cfg.hotkey_overlay = "Off".to_string();
                        } else if target == 2 {
                            cfg.hotkey_hud = "Off".to_string();
                        }
                        config::save_config(&cfg);
                        (cfg.hotkey_overlay.clone(), cfg.hotkey_hud.clone())
                    };
                    let mut hk = hotkey_mgr.borrow_mut();
                    hk.resume(&next_ov, &next_hud);
                    settings_ctrl.sync_hotkeys_if_open(
                        &next_ov,
                        hk.overlay_error.as_deref().unwrap_or(""),
                        &next_hud,
                        hk.hud_error.as_deref().unwrap_or(""),
                        true,
                    );
                })
            },
            on_hotkey_reset: {
                let config_state = config_state.clone();
                let hotkey_mgr = hotkey_mgr.clone();
                let settings_ctrl = settings_ctrl.clone();
                Rc::new(move |target| {
                    let (next_ov, next_hud) = {
                        let mut cfg = config_state.borrow_mut();
                        if target == 1 {
                            cfg.hotkey_overlay = hotkeys::DEFAULT_OVERLAY_HOTKEY.to_string();
                        } else if target == 2 {
                            cfg.hotkey_hud = hotkeys::DEFAULT_HUD_HOTKEY.to_string();
                        }
                        config::save_config(&cfg);
                        (cfg.hotkey_overlay.clone(), cfg.hotkey_hud.clone())
                    };
                    let mut hk = hotkey_mgr.borrow_mut();
                    hk.resume(&next_ov, &next_hud);
                    settings_ctrl.sync_hotkeys_if_open(
                        &next_ov,
                        hk.overlay_error.as_deref().unwrap_or(""),
                        &next_hud,
                        hk.hud_error.as_deref().unwrap_or(""),
                        true,
                    );
                })
            },
            on_check_updates: {
                let tx = update_tx.clone();
                Rc::new(move || {
                    let _ = tx.send(update::UpdateCommand::CheckNow);
                })
            },
            on_request_quit: {
                let config_state = config_state.clone();
                let fps_ctrl = fps_ctrl.clone();
                let hotkey_mgr = hotkey_mgr.clone();
                let game_hud_ctrl = game_hud_ctrl.clone();
                Rc::new(move || {
                    config::save_config(&config_state.borrow());
                    fps_ctrl.borrow_mut().stop();
                    hotkey_mgr.borrow_mut().unregister_all();
                    game_hud_ctrl.hide();
                    taskbar::emergency_restore();
                    release_keep_awake();
                    let _ = slint::quit_event_loop();
                })
            },
        });
        *settings_cbs_slot.borrow_mut() = Some(cbs);
    }

    let tray_timer = Timer::default();
    {
        let weak = app.as_weak();
        let toggle_vis_id = tray_state.toggle_visibility_id.clone();
        let switch_theme_id = tray_state.switch_theme_id.clone();
        let screen_record_id = tray_state.screen_record_id.clone();
        let fullscreen_auto_hide_item = tray_state.fullscreen_auto_hide.clone();
        let fullscreen_auto_hide_id = tray_state.fullscreen_auto_hide_id.clone();
        let reset_pos_id = tray_state.reset_position_id.clone();
        let start_with_windows = tray_state.start_with_windows.clone();
        let start_with_windows_id = tray_state.start_with_windows_id.clone();
        let settings_id = tray_state.settings_id.clone();
        let quit_id = tray_state.quit_id.clone();
        let settings_ctrl = settings_ctrl.clone();
        let settings_cbs_slot = settings_cbs_slot.clone();
        let config_state = config_state.clone();
        let fullscreen_auto_hide = fullscreen_auto_hide.clone();
        let enter_fs = enter_fullscreen_hide.clone();
        let exit_fs = exit_fullscreen_hide.clone();
        let pill_user_hidden = pill_user_hidden.clone();
        let tray_vis_state = tray_vis_state.clone();
        let hide_pill_to_tray = hide_pill_to_tray.clone();
        let restore_pill_visible = restore_pill_visible.clone();
        let restore_pill_visible_at = restore_pill_visible_at.clone();
        let is_dragging = is_dragging.clone();
        let region_is_collapsed = region_is_collapsed.clone();
        let region_mode = region_mode.clone();
        let drag_timer = drag_timer.clone();
        let trigger_screen_record = trigger_screen_record.clone();
        let morph_active_until = morph_active_until.clone();
        let fps_ctrl = fps_ctrl.clone();
        let hotkey_mgr = hotkey_mgr.clone();
        let game_hud_ctrl = game_hud_ctrl.clone();

        tray_timer.start(TimerMode::Repeated, Duration::from_millis(80), move || {
            // Drain tray icon click/hover events without auto-restoring the pill;
            // left/right click strictly opens the tray context menu only.
            while TrayIconEvent::receiver().try_recv().is_ok() {}

            while let Ok(event) = MenuEvent::receiver().try_recv() {
                if event.id == quit_id {
                    config::save_config(&config_state.borrow());
                    fps_ctrl.borrow_mut().stop();
                    hotkey_mgr.borrow_mut().unregister_all();
                    game_hud_ctrl.hide();
                    taskbar::emergency_restore();
                    release_keep_awake();
                    let _ = slint::quit_event_loop();
                    return;
                } else if event.id == settings_id {
                    if let Some(cbs) = settings_cbs_slot.borrow().as_ref() {
                        let hk = hotkey_mgr.borrow();
                        settings_ctrl.open_or_focus(
                            cbs,
                            fps_ctrl.borrow().status(),
                            hk.overlay_error.as_deref().unwrap_or(""),
                            hk.hud_error.as_deref().unwrap_or(""),
                        );
                    }
                } else if event.id == switch_theme_id {
                    if let Some(app) = weak.upgrade() {
                        let next_id = (app.get_theme_id() + 1) % config::THEME_COUNT;
                        app.set_theme_id(next_id);
                        app.set_is_glass_theme(next_id == config::THEME_ID_GLASS);
                        let mut cfg = config_state.borrow_mut();
                        cfg.set_theme_id(next_id);
                        config::save_config(&cfg);
                        drop(cfg);
                        settings_ctrl.sync_theme_if_open(next_id);
                        game_hud_ctrl.sync_appearance_and_layout();
                        sync_glass_after_theme_change(
                            &app,
                            &is_dragging,
                            &region_mode,
                            &region_is_collapsed,
                            &morph_active_until,
                        );
                    }
                } else if event.id == screen_record_id {
                    trigger_screen_record();
                } else if event.id == fullscreen_auto_hide_id {
                    let next = !fullscreen_auto_hide.get();
                    fullscreen_auto_hide.set(next);
                    fullscreen_auto_hide_item.set_checked(next);
                    settings_ctrl.sync_fullscreen_auto_hide_if_open(next);
                    {
                        let mut cfg = config_state.borrow_mut();
                        cfg.fullscreen_auto_hide = next;
                        config::save_config(&cfg);
                    }
                    if let Some(app) = weak.upgrade() {
                        app.set_auto_hide(next);
                        if !pill_user_hidden.get() {
                            if !next {
                                exit_fs(&app);
                            } else if app.get_is_notch_visible()
                                && !is_dragging.get()
                                && win32::is_fullscreen_app_active(app.window())
                            {
                                enter_fs(&app);
                            }
                        }
                    }
                } else if event.id == start_with_windows_id {
                    let next = !win32::is_autostart_enabled();
                    let _ = win32::set_autostart_enabled(next);
                    let actual = win32::is_autostart_enabled();
                    start_with_windows.set_checked(actual);
                    settings_ctrl.sync_start_with_windows_if_open(actual);
                } else if event.id == reset_pos_id {
                    if let Some(app) = weak.upgrade() {
                        let def = win32::default_anchor(app.window());
                        is_dragging.set(false);
                        win32::set_drag_active(false);
                        drag_timer.stop();
                        app.set_is_dragging(false);
                        restore_pill_visible_at(&app, def.0, def.1);
                        let (tx, ty) =
                            win32::anchor_to_window_top_left(app.window(), def.0, def.1);
                        let mut cfg = config_state.borrow_mut();
                        cfg.x = Some(tx);
                        cfg.y = Some(ty);
                        config::save_config(&cfg);
                    }
                } else if event.id == toggle_vis_id {
                    if let Some(app) = weak.upgrade() {
                        let mut tv = tray_vis_state.get();
                        let (action, _label) = tv.on_toggle_clicked();
                        tray_vis_state.set(tv);
                        match action {
                            tray::TrayVisibilityAction::ShowPill => restore_pill_visible(&app),
                            tray::TrayVisibilityAction::HidePill => hide_pill_to_tray(&app),
                        }
                    }
                }
            }
        });
    }

    app.run()?;
    fps_poll_timer.stop();
    fps_ctrl.borrow_mut().stop();
    fps::emergency_stop();
    hotkey_mgr.borrow_mut().unregister_all();
    game_hud_ctrl.hide();
    taskbar_ctrl.borrow_mut().restore_all();
    share_ctrl.stop_session(None);
    RESUME_FS_HOOK.with(|cell| {
        *cell.borrow_mut() = None;
    });
    RESTORE_PILL_HOOK.with(|cell| {
        *cell.borrow_mut() = None;
    });
    win32::unregister_power_setting_notification();
    win32::unregister_session_notification();
    win32::unregister_clipboard_listener();
    win32::destroy_menu_helper();
    SETTINGS_UI_CTX.with(|cell| {
        *cell.borrow_mut() = None;
    });
    HARDWARE_UI_CTX.with(|cell| {
        *cell.borrow_mut() = None;
    });
    GLASS_UI_CTX.with(|cell| {
        *cell.borrow_mut() = None;
    });
    OUTSIDE_CLICK_CTX.with(|cell| {
        *cell.borrow_mut() = None;
    });
    CONNECT_UI_CTX.with(|cell| {
        *cell.borrow_mut() = None;
    });
    VOLUME_UI_CTX.with(|cell| {
        *cell.borrow_mut() = None;
    });
    MEDIA_UI_CTX.with(|cell| {
        *cell.borrow_mut() = None;
    });
    drop(bt_tx);
    drop(wifi_tx);
    drop(volume_handle);
    drop(media_cmd_tx);
    Ok(())
}
