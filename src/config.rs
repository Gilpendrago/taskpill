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

    pub fn normalize(&mut self) {
        self.theme = normalize_theme(&self.theme).to_string();
    }
}

pub fn config_path() -> Option<PathBuf> {
    let local_app_data = std::env::var_os("LOCALAPPDATA")?;
    Some(PathBuf::from(local_app_data).join("notchrs").join("config.json"))
}

pub fn load_config() -> AppConfig {
    let Some(path) = config_path() else {
        return AppConfig::default();
    };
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
    let lat_str = match cfg.weather_lat {
        Some(v) if v.is_finite() => format!("{v:.4}"),
        _ => "null".to_string(),
    };
    let lon_str = match cfg.weather_lon {
        Some(v) if v.is_finite() => format!("{v:.4}"),
        _ => "null".to_string(),
    };
    format!(
        "{{\n  \"x\": {x_str},\n  \"y\": {y_str},\n  \"theme\": \"{theme}\",\n  \"fullscreen_auto_hide\": {},\n  \"weather_city\": {city_str},\n  \"weather_lat\": {lat_str},\n  \"weather_lon\": {lon_str}\n}}\n",
        if cfg.fullscreen_auto_hide {
            "true"
        } else {
            "false"
        }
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
            "theme" => {
                let s = parser.parse_string()?;
                cfg.theme = s;
            }
            "fullscreen_auto_hide" => cfg.fullscreen_auto_hide = parser.parse_bool()?,
            "weather_city" => cfg.weather_city = parser.parse_opt_string()?,
            "weather_lat" => cfg.weather_lat = parser.parse_opt_f64()?,
            "weather_lon" => cfg.weather_lon = parser.parse_opt_f64()?,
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
                    // Preserve full UTF-8 sequence starting at (self.pos - 1)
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
        let raw = r#"{"theme": "neon"}"#;
        let parsed = parse_config_json(raw).expect("valid json");
        assert_eq!(parsed.theme, "obsidian");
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
