use tray_icon::{
    Icon, TrayIcon, TrayIconBuilder,
    menu::{CheckMenuItem, Menu, MenuId, MenuItem, PredefinedMenuItem},
};

use crate::win32;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TrayVisibilityAction {
    ShowPill,
    HidePill,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TrayVisibilityState {
    pill_hidden: bool,
}

impl TrayVisibilityState {
    pub const fn new() -> Self {
        Self { pill_hidden: false }
    }

    #[cfg(test)]
    pub const fn is_hidden(self) -> bool {
        self.pill_hidden
    }

    pub const fn menu_label(self) -> &'static str {
        if self.pill_hidden {
            "Show Pill"
        } else {
            "Hide Pill"
        }
    }

    pub fn set_hidden(&mut self, hidden: bool) {
        self.pill_hidden = hidden;
    }

    /// Transitions on a click of the single stable `toggle_visibility_id` menu item.
    pub fn on_toggle_clicked(&mut self) -> (TrayVisibilityAction, &'static str) {
        if self.pill_hidden {
            self.pill_hidden = false;
            (TrayVisibilityAction::ShowPill, self.menu_label())
        } else {
            self.pill_hidden = true;
            (TrayVisibilityAction::HidePill, self.menu_label())
        }
    }
}

pub struct TrayState {
    pub _tray_icon: TrayIcon,
    pub toggle_visibility: MenuItem,
    pub toggle_visibility_id: MenuId,
    pub switch_theme_id: MenuId,
    pub screen_record_id: MenuId,
    pub fullscreen_auto_hide: CheckMenuItem,
    pub fullscreen_auto_hide_id: MenuId,
    pub reset_position_id: MenuId,
    pub start_with_windows: CheckMenuItem,
    pub start_with_windows_id: MenuId,
    pub settings_id: MenuId,
    pub quit_id: MenuId,
}

pub fn create_tray(fullscreen_auto_hide_init: bool) -> Result<TrayState, Box<dyn std::error::Error>> {
    let menu = Menu::new();
    let toggle_visibility = MenuItem::new("Hide Pill", true, None);
    let switch_theme = MenuItem::new("Switch Theme (Obsidian / Glass)", true, None);
    let screen_record = MenuItem::new("Screen Record", true, None);
    let fullscreen_auto_hide = CheckMenuItem::new(
        "Auto-Hide in Fullscreen",
        true,
        fullscreen_auto_hide_init,
        None,
    );
    let reset_position = MenuItem::new("Reset Position", true, None);
    let start_with_windows = CheckMenuItem::new(
        "Start with Windows",
        true,
        win32::is_autostart_enabled(),
        None,
    );
    let sep1 = PredefinedMenuItem::separator();
    let settings = MenuItem::new("Settings...", true, None);
    let sep2 = PredefinedMenuItem::separator();
    let quit = MenuItem::new("Quit Taskpill", true, None);

    let toggle_visibility_id = toggle_visibility.id().clone();
    let switch_theme_id = switch_theme.id().clone();
    let screen_record_id = screen_record.id().clone();
    let fullscreen_auto_hide_id = fullscreen_auto_hide.id().clone();
    let reset_position_id = reset_position.id().clone();
    let start_with_windows_id = start_with_windows.id().clone();
    let settings_id = settings.id().clone();
    let quit_id = quit.id().clone();

    menu.append(&toggle_visibility)?;
    menu.append(&switch_theme)?;
    menu.append(&screen_record)?;
    menu.append(&fullscreen_auto_hide)?;
    menu.append(&reset_position)?;
    menu.append(&start_with_windows)?;
    menu.append(&sep1)?;
    menu.append(&settings)?;
    menu.append(&sep2)?;
    menu.append(&quit)?;

    let icon = Icon::from_resource(1, Some((32, 32)))
        .or_else(|_| Icon::from_resource(1, None))
        .map_err(|e| -> Box<dyn std::error::Error> { Box::new(e) })
        .or_else(|_| generate_notch_icon(32, 32))?;
    let tray_icon = TrayIconBuilder::new()
        .with_menu(Box::new(menu))
        .with_menu_on_left_click(true)
        .with_tooltip("Taskpill")
        .with_icon(icon)
        .build()?;

    Ok(TrayState {
        _tray_icon: tray_icon,
        toggle_visibility,
        toggle_visibility_id,
        switch_theme_id,
        screen_record_id,
        fullscreen_auto_hide,
        fullscreen_auto_hide_id,
        reset_position_id,
        start_with_windows,
        start_with_windows_id,
        settings_id,
        quit_id,
    })
}

/// Generates a crisp 32x32 RGBA system tray icon depicting a dark Dynamic Island
/// pill with a luminous cyan-to-violet accent dot and subtle wave bars.
fn generate_notch_icon(width: u32, height: u32) -> Result<Icon, Box<dyn std::error::Error>> {
    let mut rgba = vec![0u8; (width * height * 4) as usize];
    let cx = (width as f32 - 1.0) * 0.5;
    let cy = (height as f32 - 1.0) * 0.5;

    let half_w = 13.5_f32;
    let half_h = 8.5_f32;
    let radius = 8.5_f32;

    for y in 0..height {
        for x in 0..width {
            let px = x as f32 - cx;
            let py = y as f32 - cy;

            let qx = (px.abs() - (half_w - radius)).max(0.0);
            let qy = (py.abs() - (half_h - radius)).max(0.0);
            let dist = (qx * qx + qy * qy).sqrt() - radius;

            let idx = ((y * width + x) * 4) as usize;

            if dist <= 0.8 {
                let coverage = (0.8 - dist).clamp(0.0, 1.0);
                let mut r = 11.0_f32;
                let mut g = 11.0_f32;
                let mut b = 15.0_f32;

                if dist > -1.35 {
                    let rim_mix = ((dist + 1.35) / 1.35).clamp(0.0, 1.0) * 0.38;
                    r += (255.0 - r) * rim_mix;
                    g += (255.0 - g) * rim_mix;
                    b += (255.0 - b) * rim_mix;
                }

                let dot_dx = px + 6.5;
                let dot_dy = py;
                let dot_dist = (dot_dx * dot_dx + dot_dy * dot_dy).sqrt();
                if dot_dist < 3.2 {
                    let dot_alpha = (3.2 - dot_dist).clamp(0.0, 1.0);
                    r = r * (1.0 - dot_alpha) + 56.0 * dot_alpha;
                    g = g * (1.0 - dot_alpha) + 189.0 * dot_alpha;
                    b = b * (1.0 - dot_alpha) + 248.0 * dot_alpha;
                }

                let bars = [(3.0_f32, 2.2_f32), (6.0_f32, 3.6_f32), (9.0_f32, 2.4_f32)];
                for (bx, bh) in bars {
                    if (px - bx).abs() < 0.85 && py.abs() < bh {
                        r = 165.0;
                        g = 180.0;
                        b = 252.0;
                    }
                }

                rgba[idx] = r.round().clamp(0.0, 255.0) as u8;
                rgba[idx + 1] = g.round().clamp(0.0, 255.0) as u8;
                rgba[idx + 2] = b.round().clamp(0.0, 255.0) as u8;
                rgba[idx + 3] = (coverage * 255.0).round() as u8;
            }
        }
    }

    Ok(Icon::from_rgba(rgba, width, height)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn toggle_menu_state_machine_round_trips_cleanly() {
        let mut st = TrayVisibilityState::new();
        assert!(!st.is_hidden());
        assert_eq!(st.menu_label(), "Hide Pill");

        // Visible -> click -> Hide Pill -> Hidden ("Show Pill")
        assert_eq!(
            st.on_toggle_clicked(),
            (TrayVisibilityAction::HidePill, "Show Pill")
        );
        assert!(st.is_hidden());
        assert_eq!(st.menu_label(), "Show Pill");

        // Hidden -> click -> Show Pill -> Visible ("Hide Pill")
        assert_eq!(
            st.on_toggle_clicked(),
            (TrayVisibilityAction::ShowPill, "Hide Pill")
        );
        assert!(!st.is_hidden());
        assert_eq!(st.menu_label(), "Hide Pill");

        // External hide (header × button) keeps label & next toggle in sync
        st.set_hidden(true);
        assert_eq!(st.menu_label(), "Show Pill");
        assert_eq!(
            st.on_toggle_clicked(),
            (TrayVisibilityAction::ShowPill, "Hide Pill")
        );
        assert!(!st.is_hidden());
    }

    #[test]
    fn stable_menu_item_id_survives_label_updates() {
        let item = MenuItem::new("Hide Pill", true, None);
        let original_id = item.id().clone();
        item.set_text("Show Pill");
        assert_eq!(item.id(), &original_id);
        item.set_text("Hide Pill");
        assert_eq!(item.id(), &original_id);
    }
}
