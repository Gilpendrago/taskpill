use std::path::{Path, PathBuf};

#[derive(Clone, Debug, PartialEq)]
pub struct AppConfig {
    pub x: Option<i32>,
    pub y: Option<i32>,
    pub theme: String,
    pub fullscreen_auto_hide: bool,
    pub weather_city: Option<String>,
    pub weather_lat: Option<f64>,
    pub weather_lon: Option<f64>,
    // Step 3 settings (backwards-compatible defaults)
    pub corner_roundness: f32,
    pub glass_tint_opacity: f32,
    pub glass_capture_visible: bool,
    pub pill_scroll_mode: String,
    pub pill_media_art: bool,
    pub charging_animation: bool,
    pub taskbar_autohide_max: bool,
    pub taskbar_style: String,
    pub taskbar_opacity: f32,
    pub weather_unit: String,
    pub weather_custom_city: Option<String>,
    pub show_notifications: bool,
    // Step 4 gaming & global hotkey settings (backwards-compatible defaults)
    pub hotkey_overlay: String,
    pub hotkey_hud: String,
    pub hud_enabled: bool,
    pub hud_auto_show_fullscreen: bool,
    pub hud_layout: String,
    pub hud_corner: String,
    pub hud_opacity: f32,
    pub hud_theme: String,
    pub hud_text_color: String,
    pub hud_show_cpu: bool,
    pub hud_show_gpu: bool,
    pub hud_show_temp: bool,
    pub hud_show_ram: bool,
    pub hud_show_fps: bool,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            x: None,
            y: None,
            theme: "obsidian".to_string(),
            fullscreen_auto_hide: true,
            weather_city: None,
            weather_lat: None,
            weather_lon: None,
            corner_roundness: 100.0,
            glass_tint_opacity: 32.0,
            glass_capture_visible: true,
            pill_scroll_mode: "volume".to_string(),
            pill_media_art: true,
            charging_animation: true,
            taskbar_autohide_max: false,
            taskbar_style: "default".to_string(),
            taskbar_opacity: 55.0,
            weather_unit: "c".to_string(),
            weather_custom_city: None,
            show_notifications: true,
            hotkey_overlay: "Alt+N".to_string(),
            hotkey_hud: "Alt+O".to_string(),
            hud_enabled: false,
            hud_auto_show_fullscreen: false,
            hud_layout: "compact".to_string(),
            hud_corner: "top-left".to_string(),
            hud_opacity: 90.0,
            hud_theme: "obsidian".to_string(),
            hud_text_color: "auto".to_string(),
            hud_show_cpu: true,
            hud_show_gpu: true,
            hud_show_temp: true,
            hud_show_ram: true,
            hud_show_fps: false,
        }
    }
}

pub fn normalize_theme(theme: &str) -> &'static str {
    if theme.eq_ignore_ascii_case("pure_black") {
        "pure_black"
    } else if theme.eq_ignore_ascii_case("glass") {
        "glass"
    } else if theme.eq_ignore_ascii_case("frost") {
        "frost"
    } else if theme.eq_ignore_ascii_case("midnight") {
        "midnight"
    } else if theme.eq_ignore_ascii_case("emerald") {
        "emerald"
    } else if theme.eq_ignore_ascii_case("titanium") {
        "titanium"
    } else {
        "obsidian"
    }
}

pub fn theme_name_to_id(theme: &str) -> i32 {
    match normalize_theme(theme) {
        "obsidian" => 0,
        "pure_black" => 1,
        "glass" => 2,
        "frost" => 3,
        "midnight" => 4,
        "emerald" => 5,
        "titanium" => 6,
        _ => 0,
    }
}

pub fn theme_id_to_name(id: i32) -> &'static str {
    match id {
        1 => "pure_black",
        2 => "glass",
        3 => "frost",
        4 => "midnight",
        5 => "emerald",
        6 => "titanium",
        _ => "obsidian",
    }
}

pub fn normalize_pill_scroll_mode(mode: &str) -> &'static str {
    if mode.eq_ignore_ascii_case("off") {
        "off"
    } else if mode.eq_ignore_ascii_case("brightness") {
        "brightness"
    } else {
        "volume"
    }
}

pub fn pill_scroll_mode_to_id(mode: &str) -> i32 {
    match normalize_pill_scroll_mode(mode) {
        "off" => 0,
        "brightness" => 2,
        _ => 1,
    }
}

pub fn pill_scroll_id_to_mode(id: i32) -> &'static str {
    match id {
        0 => "off",
        2 => "brightness",
        _ => "volume",
    }
}

pub fn normalize_taskbar_style(style: &str) -> &'static str {
    if style.eq_ignore_ascii_case("clear") {
        "clear"
    } else if style.eq_ignore_ascii_case("blur") {
        "blur"
    } else if style.eq_ignore_ascii_case("acrylic") {
        "acrylic"
    } else {
        "default"
    }
}

pub fn taskbar_style_to_id(style: &str) -> i32 {
    match normalize_taskbar_style(style) {
        "clear" => 1,
        "blur" => 2,
        "acrylic" => 3,
        _ => 0,
    }
}

pub fn taskbar_id_to_style(id: i32) -> &'static str {
    match id {
        1 => "clear",
        2 => "blur",
        3 => "acrylic",
        _ => "default",
    }
}

pub fn normalize_weather_unit(unit: &str) -> &'static str {
    if unit.eq_ignore_ascii_case("f") || unit.eq_ignore_ascii_case("fahrenheit") {
        "f"
    } else {
        "c"
    }
}

pub fn normalize_hud_layout(layout: &str) -> &'static str {
    if layout.eq_ignore_ascii_case("bar") || layout.eq_ignore_ascii_case("horizontal") {
        "bar"
    } else {
        "compact"
    }
}

pub fn hud_layout_to_id(layout: &str) -> i32 {
    if normalize_hud_layout(layout) == "bar" {
        0
    } else {
        1
    }
}

pub fn hud_id_to_layout(id: i32) -> &'static str {
    if id == 0 { "bar" } else { "compact" }
}

pub fn normalize_hud_corner(corner: &str) -> &'static str {
    if corner.eq_ignore_ascii_case("top-right") {
        "top-right"
    } else if corner.eq_ignore_ascii_case("bottom-left") {
        "bottom-left"
    } else if corner.eq_ignore_ascii_case("bottom-right") {
        "bottom-right"
    } else {
        "top-left"
    }
}

pub fn hud_corner_to_id(corner: &str) -> i32 {
    match normalize_hud_corner(corner) {
        "top-right" => 1,
        "bottom-left" => 2,
        "bottom-right" => 3,
        _ => 0,
    }
}

pub fn hud_id_to_corner(id: i32) -> &'static str {
    match id {
        1 => "top-right",
        2 => "bottom-left",
        3 => "bottom-right",
        _ => "top-left",
    }
}

pub fn normalize_hud_theme(theme: &str) -> &'static str {
    if theme.eq_ignore_ascii_case("match") {
        "match"
    } else if theme.eq_ignore_ascii_case("pure_black") {
        "pure_black"
    } else if theme.eq_ignore_ascii_case("midnight") {
        "midnight"
    } else if theme.eq_ignore_ascii_case("emerald") {
        "emerald"
    } else if theme.eq_ignore_ascii_case("amber") {
        "amber"
    } else if theme.eq_ignore_ascii_case("slate") {
        "slate"
    } else if theme.eq_ignore_ascii_case("light") {
        "light"
    } else {
        "obsidian"
    }
}

pub fn hud_theme_to_id(theme: &str) -> i32 {
    match normalize_hud_theme(theme) {
        "match" => 0,
        "pure_black" => 2,
        "midnight" => 3,
        "emerald" => 4,
        "amber" => 5,
        "slate" => 6,
        "light" => 7,
        _ => 1, // obsidian
    }
}

pub fn hud_id_to_theme(id: i32) -> &'static str {
    match id {
        0 => "match",
        2 => "pure_black",
        3 => "midnight",
        4 => "emerald",
        5 => "amber",
        6 => "slate",
        7 => "light",
        _ => "obsidian",
    }
}

pub fn normalize_hud_text_color(color: &str) -> &'static str {
    if color.eq_ignore_ascii_case("white") {
        "white"
    } else if color.eq_ignore_ascii_case("green") {
        "green"
    } else if color.eq_ignore_ascii_case("cyan") {
        "cyan"
    } else if color.eq_ignore_ascii_case("amber") {
        "amber"
    } else if color.eq_ignore_ascii_case("rose") {
        "rose"
    } else if color.eq_ignore_ascii_case("violet") {
        "violet"
    } else {
        "auto"
    }
}

pub fn hud_text_color_to_id(color: &str) -> i32 {
    match normalize_hud_text_color(color) {
        "white" => 1,
        "green" => 2,
        "cyan" => 3,
        "amber" => 4,
        "rose" => 5,
        "violet" => 6,
        _ => 0,
    }
}

pub fn hud_id_to_text_color(id: i32) -> &'static str {
    match id {
        1 => "white",
        2 => "green",
        3 => "cyan",
        4 => "amber",
        5 => "rose",
        6 => "violet",
        _ => "auto",
    }
}

pub fn normalize_hotkey_value(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("off") {
        "Off".to_string()
    } else {
        trimmed.to_string()
    }
}

pub fn expanded_corner_radius_from_pct(pct: f32) -> f64 {
    let clamped = if pct.is_finite() {
        pct.clamp(50.0, 100.0)
    } else {
        100.0
    };
    28.0 * (clamped as f64 / 100.0)
}

pub const THEME_COUNT: i32 = 7;
pub const THEME_ID_GLASS: i32 = 2;

impl AppConfig {
    pub fn theme_id(&self) -> i32 {
        theme_name_to_id(&self.theme)
    }

    pub fn set_theme_id(&mut self, id: i32) {
        self.theme = theme_id_to_name(id).to_string();
    }

    pub fn is_glass(&self) -> bool {
        self.theme.eq_ignore_ascii_case("glass")
    }

    pub fn is_fahrenheit(&self) -> bool {
        normalize_weather_unit(&self.weather_unit) == "f"
    }

    pub fn normalize(&mut self) {
        self.theme = normalize_theme(&self.theme).to_string();
        self.corner_roundness = if self.corner_roundness.is_finite() {
            self.corner_roundness.clamp(50.0, 100.0)
        } else {
            100.0
        };
        self.glass_tint_opacity = if self.glass_tint_opacity.is_finite() {
            self.glass_tint_opacity.clamp(15.0, 65.0)
        } else {
            32.0
        };
        self.pill_scroll_mode = normalize_pill_scroll_mode(&self.pill_scroll_mode).to_string();
        self.taskbar_style = normalize_taskbar_style(&self.taskbar_style).to_string();
        self.taskbar_opacity = if self.taskbar_opacity.is_finite() {
            self.taskbar_opacity.clamp(0.0, 100.0)
        } else {
            55.0
        };
        self.weather_unit = normalize_weather_unit(&self.weather_unit).to_string();
        if let Some(ref c) = self.weather_custom_city {
            let trimmed = c.trim();
            if trimmed.is_empty() {
                self.weather_custom_city = None;
            } else if trimmed.len() != c.len() {
                self.weather_custom_city = Some(trimmed.to_string());
            }
        }
        self.hotkey_overlay = normalize_hotkey_value(&self.hotkey_overlay);
        self.hotkey_hud = normalize_hotkey_value(&self.hotkey_hud);
        self.hud_layout = normalize_hud_layout(&self.hud_layout).to_string();
        self.hud_corner = normalize_hud_corner(&self.hud_corner).to_string();
        self.hud_opacity = if self.hud_opacity.is_finite() {
            self.hud_opacity.clamp(50.0, 100.0)
        } else {
            90.0
        };
        self.hud_theme = normalize_hud_theme(&self.hud_theme).to_string();
        self.hud_text_color = normalize_hud_text_color(&self.hud_text_color).to_string();
    }
}

pub fn config_path() -> Option<PathBuf> {
    let local_app_data = std::env::var_os("LOCALAPPDATA")?;
    Some(PathBuf::from(local_app_data).join("Taskpill").join("config.json"))
}

fn legacy_config_path() -> Option<PathBuf> {
    let local_app_data = std::env::var_os("LOCALAPPDATA")?;
    Some(PathBuf::from(local_app_data).join("notchrs").join("config.json"))
}

pub fn load_config() -> AppConfig {
    let Some(path) = config_path() else {
        return AppConfig::default();
    };
    if !path.exists()
        && let Some(legacy) = legacy_config_path()
        && legacy.is_file()
    {
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let _ = std::fs::copy(&legacy, &path);
        return load_config_from_path(&path);
    }
    load_config_from_path(&path)
}

pub fn save_config(cfg: &AppConfig) {
    let Some(path) = config_path() else {
        return;
    };
    save_config_to_path(&path, cfg);
}

fn load_config_from_path(path: &Path) -> AppConfig {
    let Ok(contents) = std::fs::read_to_string(path) else {
        return AppConfig::default();
    };
    parse_config_json(&contents).unwrap_or_default()
}

fn save_config_to_path(path: &Path, cfg: &AppConfig) {
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let json = serialize_config_json(cfg);
    let tmp_path = path.with_extension("json.tmp");
    if std::fs::write(&tmp_path, &json).is_ok() {
        if std::fs::rename(&tmp_path, path).is_err() {
            let _ = std::fs::remove_file(path);
            if std::fs::rename(&tmp_path, path).is_err() {
                let _ = std::fs::remove_file(&tmp_path);
                let _ = std::fs::write(path, json);
            }
        }
    } else {
        let _ = std::fs::write(path, json);
    }
}

pub fn serialize_config_json(cfg: &AppConfig) -> String {
    let theme = normalize_theme(&cfg.theme);
    let pill_scroll_mode = normalize_pill_scroll_mode(&cfg.pill_scroll_mode);
    let taskbar_style = normalize_taskbar_style(&cfg.taskbar_style);
    let taskbar_opacity = if cfg.taskbar_opacity.is_finite() {
        cfg.taskbar_opacity.clamp(0.0, 100.0)
    } else {
        55.0
    };
    let weather_unit = normalize_weather_unit(&cfg.weather_unit);
    let hotkey_overlay = escape_json_str(&normalize_hotkey_value(&cfg.hotkey_overlay));
    let hotkey_hud = escape_json_str(&normalize_hotkey_value(&cfg.hotkey_hud));
    let hud_layout = normalize_hud_layout(&cfg.hud_layout);
    let hud_corner = normalize_hud_corner(&cfg.hud_corner);
    let hud_theme = normalize_hud_theme(&cfg.hud_theme);
    let hud_text_color = normalize_hud_text_color(&cfg.hud_text_color);
    let hud_opacity = if cfg.hud_opacity.is_finite() {
        cfg.hud_opacity.clamp(50.0, 100.0)
    } else {
        90.0
    };
    let corner_roundness = if cfg.corner_roundness.is_finite() {
        cfg.corner_roundness.clamp(50.0, 100.0)
    } else {
        100.0
    };
    let glass_tint_opacity = if cfg.glass_tint_opacity.is_finite() {
        cfg.glass_tint_opacity.clamp(15.0, 65.0)
    } else {
        32.0
    };
    let x_str = match cfg.x {
        Some(v) => v.to_string(),
        None => "null".to_string(),
    };
    let y_str = match cfg.y {
        Some(v) => v.to_string(),
        None => "null".to_string(),
    };
    let city_str = match &cfg.weather_city {
        Some(s) if !s.trim().is_empty() => format!("\"{}\"", escape_json_str(s.trim())),
        _ => "null".to_string(),
    };
    let custom_city_str = match &cfg.weather_custom_city {
        Some(s) if !s.trim().is_empty() => format!("\"{}\"", escape_json_str(s.trim())),
        _ => "null".to_string(),
    };
    let lat_str = match cfg.weather_lat {
        Some(v) if v.is_finite() => format!("{v:.4}"),
        _ => "null".to_string(),
    };
    let lon_str = match cfg.weather_lon {
        Some(v) if v.is_finite() => format!("{v:.4}"),
        _ => "null".to_string(),
    };
    let b = |v: bool| if v { "true" } else { "false" };
    format!(
        "{{\n\
        \x20\x20\"x\": {x_str},\n\
        \x20\x20\"y\": {y_str},\n\
        \x20\x20\"theme\": \"{theme}\",\n\
        \x20\x20\"fullscreen_auto_hide\": {},\n\
        \x20\x20\"weather_city\": {city_str},\n\
        \x20\x20\"weather_lat\": {lat_str},\n\
        \x20\x20\"weather_lon\": {lon_str},\n\
        \x20\x20\"corner_roundness\": {corner_roundness:.1},\n\
        \x20\x20\"glass_tint_opacity\": {glass_tint_opacity:.1},\n\
        \x20\x20\"glass_capture_visible\": {},\n\
        \x20\x20\"pill_scroll_mode\": \"{pill_scroll_mode}\",\n\
        \x20\x20\"pill_media_art\": {},\n\
        \x20\x20\"charging_animation\": {},\n\
        \x20\x20\"taskbar_autohide_max\": {},\n\
        \x20\x20\"taskbar_style\": \"{taskbar_style}\",\n\
        \x20\x20\"taskbar_opacity\": {taskbar_opacity:.1},\n\
        \x20\x20\"weather_unit\": \"{weather_unit}\",\n\
        \x20\x20\"weather_custom_city\": {custom_city_str},\n\
        \x20\x20\"show_notifications\": {},\n\
        \x20\x20\"hotkey_overlay\": \"{hotkey_overlay}\",\n\
        \x20\x20\"hotkey_hud\": \"{hotkey_hud}\",\n\
        \x20\x20\"hud_enabled\": {},\n\
        \x20\x20\"hud_auto_show_fullscreen\": {},\n\
        \x20\x20\"hud_layout\": \"{hud_layout}\",\n\
        \x20\x20\"hud_corner\": \"{hud_corner}\",\n\
        \x20\x20\"hud_opacity\": {hud_opacity:.1},\n\
        \x20\x20\"hud_theme\": \"{hud_theme}\",\n\
        \x20\x20\"hud_text_color\": \"{hud_text_color}\",\n\
        \x20\x20\"hud_show_cpu\": {},\n\
        \x20\x20\"hud_show_gpu\": {},\n\
        \x20\x20\"hud_show_temp\": {},\n\
        \x20\x20\"hud_show_ram\": {},\n\
        \x20\x20\"hud_show_fps\": {}\n\
        }}\n",
        b(cfg.fullscreen_auto_hide),
        b(cfg.glass_capture_visible),
        b(cfg.pill_media_art),
        b(cfg.charging_animation),
        b(cfg.taskbar_autohide_max),
        b(cfg.show_notifications),
        b(cfg.hud_enabled),
        b(cfg.hud_auto_show_fullscreen),
        b(cfg.hud_show_cpu),
        b(cfg.hud_show_gpu),
        b(cfg.hud_show_temp),
        b(cfg.hud_show_ram),
        b(cfg.hud_show_fps),
    )
}

fn escape_json_str(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {}
            c => out.push(c),
        }
    }
    out
}

pub fn parse_config_json(input: &str) -> Option<AppConfig> {
    let mut parser = JsonParser::new(input);
    let mut cfg = AppConfig::default();

    parser.skip_ws();
    parser.expect_byte(b'{')?;
    parser.skip_ws();

    if parser.consume_byte(b'}') {
        parser.skip_ws();
        return if parser.is_eof() { Some(cfg) } else { None };
    }

    loop {
        parser.skip_ws();
        let key = parser.parse_string()?;
        parser.skip_ws();
        parser.expect_byte(b':')?;
        parser.skip_ws();

        match key.as_str() {
            "x" => cfg.x = parser.parse_opt_i32()?,
            "y" => cfg.y = parser.parse_opt_i32()?,
            "theme" => cfg.theme = parser.parse_string()?,
            "fullscreen_auto_hide" => cfg.fullscreen_auto_hide = parser.parse_bool()?,
            "weather_city" => cfg.weather_city = parser.parse_opt_string()?,
            "weather_lat" => cfg.weather_lat = parser.parse_opt_f64()?,
            "weather_lon" => cfg.weather_lon = parser.parse_opt_f64()?,
            "corner_roundness" => {
                if let Some(v) = parser.parse_opt_f64()? {
                    cfg.corner_roundness = v as f32;
                }
            }
            "glass_tint_opacity" => {
                if let Some(v) = parser.parse_opt_f64()? {
                    cfg.glass_tint_opacity = v as f32;
                }
            }
            "glass_capture_visible" => cfg.glass_capture_visible = parser.parse_bool()?,
            "pill_scroll_mode" => {
                if let Some(s) = parser.parse_opt_string()? {
                    cfg.pill_scroll_mode = s;
                }
            }
            "pill_media_art" => cfg.pill_media_art = parser.parse_bool()?,
            "charging_animation" => cfg.charging_animation = parser.parse_bool()?,
            "taskbar_autohide_max" => cfg.taskbar_autohide_max = parser.parse_bool()?,
            "taskbar_style" => {
                if let Some(s) = parser.parse_opt_string()? {
                    cfg.taskbar_style = s;
                }
            }
            "taskbar_opacity" => {
                if let Some(v) = parser.parse_opt_f64()? {
                    cfg.taskbar_opacity = v as f32;
                }
            }
            "weather_unit" => {
                if let Some(s) = parser.parse_opt_string()? {
                    cfg.weather_unit = s;
                }
            }
            "weather_custom_city" => cfg.weather_custom_city = parser.parse_opt_string()?,
            "show_notifications" => cfg.show_notifications = parser.parse_bool()?,
            "hotkey_overlay" => {
                cfg.hotkey_overlay = parser.parse_opt_string()?.unwrap_or_else(|| "Off".to_string());
            }
            "hotkey_hud" => {
                cfg.hotkey_hud = parser.parse_opt_string()?.unwrap_or_else(|| "Off".to_string());
            }
            "hud_enabled" => cfg.hud_enabled = parser.parse_bool()?,
            "hud_auto_show_fullscreen" => cfg.hud_auto_show_fullscreen = parser.parse_bool()?,
            "hud_layout" => {
                if let Some(s) = parser.parse_opt_string()? {
                    cfg.hud_layout = s;
                }
            }
            "hud_corner" => {
                if let Some(s) = parser.parse_opt_string()? {
                    cfg.hud_corner = s;
                }
            }
            "hud_opacity" => {
                if let Some(v) = parser.parse_opt_f64()? {
                    cfg.hud_opacity = v as f32;
                }
            }
            "hud_theme" => {
                if let Some(s) = parser.parse_opt_string()? {
                    cfg.hud_theme = s;
                }
            }
            "hud_text_color" => {
                if let Some(s) = parser.parse_opt_string()? {
                    cfg.hud_text_color = s;
                }
            }
            "hud_show_cpu" => cfg.hud_show_cpu = parser.parse_bool()?,
            "hud_show_gpu" => cfg.hud_show_gpu = parser.parse_bool()?,
            "hud_show_temp" => cfg.hud_show_temp = parser.parse_bool()?,
            "hud_show_ram" => cfg.hud_show_ram = parser.parse_bool()?,
            "hud_show_fps" => cfg.hud_show_fps = parser.parse_bool()?,
            _ => parser.skip_value()?,
        }

        parser.skip_ws();
        if parser.consume_byte(b',') {
            continue;
        }
        if parser.consume_byte(b'}') {
            break;
        }
        return None;
    }

    parser.skip_ws();
    if !parser.is_eof() {
        return None;
    }
    cfg.normalize();
    Some(cfg)
}

struct JsonParser<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> JsonParser<'a> {
    fn new(input: &'a str) -> Self {
        let trimmed = input.strip_prefix('\u{feff}').unwrap_or(input);
        Self {
            bytes: trimmed.as_bytes(),
            pos: 0,
        }
    }

    fn is_eof(&self) -> bool {
        self.pos >= self.bytes.len()
    }

    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    fn skip_ws(&mut self) {
        while let Some(b) = self.peek() {
            if matches!(b, b' ' | b'\t' | b'\r' | b'\n') {
                self.pos += 1;
            } else {
                break;
            }
        }
    }

    fn consume_byte(&mut self, expected: u8) -> bool {
        if self.peek() == Some(expected) {
            self.pos += 1;
            true
        } else {
            false
        }
    }

    fn expect_byte(&mut self, expected: u8) -> Option<()> {
        if self.consume_byte(expected) {
            Some(())
        } else {
            None
        }
    }

    fn consume_lit(&mut self, lit: &[u8]) -> bool {
        if self.bytes[self.pos..].starts_with(lit) {
            self.pos += lit.len();
            true
        } else {
            false
        }
    }

    fn parse_bool(&mut self) -> Option<bool> {
        if self.consume_lit(b"true") {
            Some(true)
        } else if self.consume_lit(b"false") {
            Some(false)
        } else {
            None
        }
    }

    fn parse_opt_i32(&mut self) -> Option<Option<i32>> {
        if self.consume_lit(b"null") {
            return Some(None);
        }
        let start = self.pos;
        if self.peek() == Some(b'-') {
            self.pos += 1;
        }
        let digits_start = self.pos;
        while let Some(b) = self.peek() {
            if b.is_ascii_digit() {
                self.pos += 1;
            } else {
                break;
            }
        }
        if self.pos == digits_start {
            return None;
        }
        let num_str = std::str::from_utf8(&self.bytes[start..self.pos]).ok()?;
        let val = num_str.parse::<i32>().ok()?;
        Some(Some(val))
    }

    fn parse_opt_string(&mut self) -> Option<Option<String>> {
        if self.consume_lit(b"null") {
            return Some(None);
        }
        let s = self.parse_string()?;
        Some(Some(s))
    }

    fn parse_opt_f64(&mut self) -> Option<Option<f64>> {
        if self.consume_lit(b"null") {
            return Some(None);
        }
        let start = self.pos;
        if self.peek() == Some(b'-') {
            self.pos += 1;
        }
        let digits_start = self.pos;
        while let Some(b) = self.peek() {
            if b.is_ascii_digit() {
                self.pos += 1;
            } else {
                break;
            }
        }
        if self.pos == digits_start {
            return None;
        }
        if self.consume_byte(b'.') {
            let frac_start = self.pos;
            while let Some(b) = self.peek() {
                if b.is_ascii_digit() {
                    self.pos += 1;
                } else {
                    break;
                }
            }
            if self.pos == frac_start {
                return None;
            }
        }
        if matches!(self.peek(), Some(b'e' | b'E')) {
            self.pos += 1;
            if matches!(self.peek(), Some(b'+' | b'-')) {
                self.pos += 1;
            }
            let exp_start = self.pos;
            while let Some(b) = self.peek() {
                if b.is_ascii_digit() {
                    self.pos += 1;
                } else {
                    break;
                }
            }
            if self.pos == exp_start {
                return None;
            }
        }
        let num_str = std::str::from_utf8(&self.bytes[start..self.pos]).ok()?;
        let val = num_str.parse::<f64>().ok()?;
        if val.is_finite() {
            Some(Some(val))
        } else {
            None
        }
    }

    fn parse_string(&mut self) -> Option<String> {
        self.expect_byte(b'"')?;
        let mut out = String::new();
        while let Some(b) = self.peek() {
            self.pos += 1;
            match b {
                b'"' => return Some(out),
                b'\\' => {
                    let esc = self.peek()?;
                    self.pos += 1;
                    match esc {
                        b'"' => out.push('"'),
                        b'\\' => out.push('\\'),
                        b'/' => out.push('/'),
                        b'b' => out.push('\u{0008}'),
                        b'f' => out.push('\u{000c}'),
                        b'n' => out.push('\n'),
                        b'r' => out.push('\r'),
                        b't' => out.push('\t'),
                        b'u' => {
                            let code = self.parse_hex4()?;
                            if let Some(ch) = char::from_u32(code as u32) {
                                out.push(ch);
                            } else {
                                return None;
                            }
                        }
                        _ => return None,
                    }
                }
                0x00..=0x1F => return None,
                _ => {
                    let ch_start = self.pos - 1;
                    if b < 0x80 {
                        out.push(b as char);
                    } else {
                        let rest = std::str::from_utf8(&self.bytes[ch_start..]).ok()?;
                        let ch = rest.chars().next()?;
                        out.push(ch);
                        self.pos = ch_start + ch.len_utf8();
                    }
                }
            }
        }
        None
    }

    fn parse_hex4(&mut self) -> Option<u16> {
        if self.pos + 4 > self.bytes.len() {
            return None;
        }
        let s = std::str::from_utf8(&self.bytes[self.pos..self.pos + 4]).ok()?;
        let v = u16::from_str_radix(s, 16).ok()?;
        self.pos += 4;
        Some(v)
    }

    fn skip_value(&mut self) -> Option<()> {
        self.skip_ws();
        match self.peek()? {
            b'"' => {
                let _ = self.parse_string()?;
                Some(())
            }
            b'{' => {
                self.pos += 1;
                self.skip_ws();
                if self.consume_byte(b'}') {
                    return Some(());
                }
                loop {
                    self.skip_ws();
                    let _ = self.parse_string()?;
                    self.skip_ws();
                    self.expect_byte(b':')?;
                    self.skip_value()?;
                    self.skip_ws();
                    if self.consume_byte(b',') {
                        continue;
                    }
                    self.expect_byte(b'}')?;
                    return Some(());
                }
            }
            b'[' => {
                self.pos += 1;
                self.skip_ws();
                if self.consume_byte(b']') {
                    return Some(());
                }
                loop {
                    self.skip_value()?;
                    self.skip_ws();
                    if self.consume_byte(b',') {
                        continue;
                    }
                    self.expect_byte(b']')?;
                    return Some(());
                }
            }
            b't' => self.consume_lit(b"true").then_some(()),
            b'f' => self.consume_lit(b"false").then_some(()),
            b'n' => self.consume_lit(b"null").then_some(()),
            b'-' | b'0'..=b'9' => {
                if self.peek() == Some(b'-') {
                    self.pos += 1;
                }
                let start = self.pos;
                while matches!(self.peek(), Some(b'0'..=b'9')) {
                    self.pos += 1;
                }
                if self.pos == start {
                    return None;
                }
                if self.consume_byte(b'.') {
                    let frac_start = self.pos;
                    while matches!(self.peek(), Some(b'0'..=b'9')) {
                        self.pos += 1;
                    }
                    if self.pos == frac_start {
                        return None;
                    }
                }
                if matches!(self.peek(), Some(b'e' | b'E')) {
                    self.pos += 1;
                    if matches!(self.peek(), Some(b'+' | b'-')) {
                        self.pos += 1;
                    }
                    let exp_start = self.pos;
                    while matches!(self.peek(), Some(b'0'..=b'9')) {
                        self.pos += 1;
                    }
                    if self.pos == exp_start {
                        return None;
                    }
                }
                Some(())
            }
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip_with_coords_and_glass() {
        let cfg = AppConfig {
            x: Some(-1200),
            y: Some(42),
            theme: "glass".to_string(),
            fullscreen_auto_hide: false,
            weather_city: Some("Bengaluru".to_string()),
            weather_lat: Some(12.9716),
            weather_lon: Some(77.5946),
            corner_roundness: 75.0,
            glass_tint_opacity: 44.0,
            glass_capture_visible: false,
            pill_scroll_mode: "brightness".to_string(),
            pill_media_art: false,
            charging_animation: false,
            taskbar_autohide_max: true,
            taskbar_style: "clear".to_string(),
            taskbar_opacity: 62.0,
            weather_unit: "f".to_string(),
            weather_custom_city: Some("Tokyo".to_string()),
            show_notifications: false,
            hotkey_overlay: "Ctrl+Shift+N".to_string(),
            hotkey_hud: "F10".to_string(),
            hud_enabled: true,
            hud_auto_show_fullscreen: true,
            hud_layout: "compact".to_string(),
            hud_corner: "top-right".to_string(),
            hud_opacity: 72.0,
            hud_theme: "emerald".to_string(),
            hud_text_color: "amber".to_string(),
            hud_show_cpu: true,
            hud_show_gpu: false,
            hud_show_temp: false,
            hud_show_ram: true,
            hud_show_fps: true,
        };
        let json = serialize_config_json(&cfg);
        let parsed = parse_config_json(&json).expect("valid json");
        assert_eq!(parsed, cfg);
    }

    #[test]
    fn round_trip_defaults_null_coords() {
        let cfg = AppConfig::default();
        let json = serialize_config_json(&cfg);
        let parsed = parse_config_json(&json).expect("valid json");
        assert_eq!(parsed, cfg);
        assert_eq!(parsed.x, None);
        assert_eq!(parsed.y, None);
        assert_eq!(parsed.theme, "obsidian");
        assert!(parsed.fullscreen_auto_hide);
        assert_eq!(parsed.corner_roundness, 100.0);
        assert_eq!(parsed.glass_tint_opacity, 32.0);
        assert!(parsed.glass_capture_visible);
        assert_eq!(parsed.pill_scroll_mode, "volume");
        assert!(parsed.pill_media_art);
        assert!(parsed.charging_animation);
        assert!(!parsed.taskbar_autohide_max);
        assert_eq!(parsed.taskbar_style, "default");
        assert_eq!(parsed.taskbar_opacity, 55.0);
        assert_eq!(parsed.weather_unit, "c");
        assert!(parsed.show_notifications);
        assert_eq!(parsed.hotkey_overlay, "Alt+N");
        assert_eq!(parsed.hotkey_hud, "Alt+O");
        assert!(!parsed.hud_enabled);
        assert!(!parsed.hud_auto_show_fullscreen);
        assert_eq!(parsed.hud_layout, "compact");
        assert_eq!(parsed.hud_corner, "top-left");
        assert_eq!(parsed.hud_opacity, 90.0);
        assert_eq!(parsed.hud_theme, "obsidian");
        assert_eq!(parsed.hud_text_color, "auto");
        assert!(parsed.hud_show_cpu);
        assert!(parsed.hud_show_gpu);
        assert!(parsed.hud_show_temp);
        assert!(parsed.hud_show_ram);
        assert!(!parsed.hud_show_fps);
    }

    #[test]
    fn backwards_compatible_with_legacy_config() {
        let raw = r#"{
            "x": 500,
            "y": 12,
            "theme": "GLASS",
            "taskbar_dynamic_maximized": true
        }"#;
        let parsed = parse_config_json(raw).expect("valid json");
        assert_eq!(parsed.x, Some(500));
        assert_eq!(parsed.y, Some(12));
        assert_eq!(parsed.theme, "glass");
        assert!(parsed.fullscreen_auto_hide);
        assert_eq!(parsed.corner_roundness, 100.0);
        assert_eq!(parsed.glass_tint_opacity, 32.0);
        assert!(parsed.glass_capture_visible);
        assert_eq!(parsed.pill_scroll_mode, "volume");
        assert_eq!(parsed.taskbar_style, "default");
        assert_eq!(parsed.taskbar_opacity, 55.0);
        assert_eq!(parsed.weather_unit, "c");
        assert!(parsed.show_notifications);
        assert_eq!(parsed.hotkey_overlay, "Alt+N");
        assert_eq!(parsed.hotkey_hud, "Alt+O");
        assert!(!parsed.hud_enabled);
        assert!(!parsed.hud_auto_show_fullscreen);
        assert_eq!(parsed.hud_layout, "compact");
        assert_eq!(parsed.hud_corner, "top-left");
        assert_eq!(parsed.hud_opacity, 90.0);
        assert_eq!(parsed.hud_theme, "obsidian");
        assert_eq!(parsed.hud_text_color, "auto");
        assert!(parsed.hud_show_cpu);
        assert!(parsed.hud_show_gpu);
        assert!(parsed.hud_show_temp);
        assert!(parsed.hud_show_ram);
        assert!(!parsed.hud_show_fps);
    }

    #[test]
    fn malformed_json_returns_none() {
        assert!(parse_config_json("{broken").is_none());
        assert!(parse_config_json("{\"x\": \"nope\"}").is_none());
        assert!(parse_config_json("[]").is_none());
        assert!(parse_config_json("").is_none());
    }

    #[test]
    fn ignores_unknown_fields_and_normalizes_theme() {
        let raw = r#"{
            "extra": [1, 2, {"a": true}],
            "x": 500,
            "y": 12,
            "theme": "GLASS",
            "fullscreen_auto_hide": true
        }"#;
        let parsed = parse_config_json(raw).expect("valid json");
        assert_eq!(parsed.x, Some(500));
        assert_eq!(parsed.y, Some(12));
        assert_eq!(parsed.theme, "glass");
        assert!(parsed.fullscreen_auto_hide);
    }

    #[test]
    fn invalid_theme_falls_back_to_obsidian() {
        let raw = r#"{"theme": "neon", "hud_text_color": "black"}"#;
        let parsed = parse_config_json(raw).expect("valid json");
        assert_eq!(parsed.theme, "obsidian");
        assert_eq!(parsed.hud_text_color, "auto");
    }

    #[test]
    fn fullscreen_auto_hide_defaults_true_and_respects_explicit_false() {
        assert!(AppConfig::default().fullscreen_auto_hide);
        let from_empty = parse_config_json("{}").expect("empty json should parse");
        assert!(from_empty.fullscreen_auto_hide);
        let from_missing = parse_config_json(r#"{"theme": "obsidian"}"#).expect("partial json");
        assert!(from_missing.fullscreen_auto_hide);
        let from_false =
            parse_config_json(r#"{"fullscreen_auto_hide": false}"#).expect("explicit false");
        assert!(!from_false.fullscreen_auto_hide);
        let from_true =
            parse_config_json(r#"{"fullscreen_auto_hide": true}"#).expect("explicit true");
        assert!(from_true.fullscreen_auto_hide);
    }

    #[test]
    fn round_trip_all_premium_themes() {
        for (id, slug) in [
            (0, "obsidian"),
            (1, "pure_black"),
            (2, "glass"),
            (3, "frost"),
            (4, "midnight"),
            (5, "emerald"),
            (6, "titanium"),
        ] {
            let mut cfg = AppConfig::default();
            cfg.set_theme_id(id);
            let json = serialize_config_json(&cfg);
            let parsed = parse_config_json(&json).expect("valid json");
            assert_eq!(parsed.theme, slug);
            assert_eq!(parsed.theme_id(), id);
        }
    }
}
