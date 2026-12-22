use core::ffi::c_void;
use core::ptr::{null, null_mut};
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::thread;
use std::time::Duration;

use windows_sys::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};

const REFRESH_INTERVAL: Duration = Duration::from_secs(15 * 60);
const MAX_RESPONSE_BYTES: usize = 64 * 1024;

const WINHTTP_ACCESS_TYPE_DEFAULT_PROXY: u32 = 0;
const WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY: u32 = 4;
const WINHTTP_FLAG_SECURE: u32 = 0x0080_0000;
const INTERNET_DEFAULT_HTTPS_PORT: u16 = 443;

type HInternet = *mut c_void;

type FnWinHttpOpen = unsafe extern "system" fn(
    pwsz_user_agent: *const u16,
    dw_access_type: u32,
    pwsz_proxy_name: *const u16,
    pwsz_proxy_bypass: *const u16,
    dw_flags: u32,
) -> HInternet;

type FnWinHttpSetTimeouts = unsafe extern "system" fn(
    h_internet: HInternet,
    n_resolve_timeout: i32,
    n_connect_timeout: i32,
    n_send_timeout: i32,
    n_receive_timeout: i32,
) -> i32;

type FnWinHttpConnect = unsafe extern "system" fn(
    h_session: HInternet,
    pswz_server_name: *const u16,
    n_server_port: u16,
    dw_reserved: u32,
) -> HInternet;

type FnWinHttpOpenRequest = unsafe extern "system" fn(
    h_connect: HInternet,
    pwsz_verb: *const u16,
    pwsz_object_name: *const u16,
    pwsz_version: *const u16,
    pwsz_referrer: *const u16,
    ppwsz_accept_types: *const *const u16,
    dw_flags: u32,
) -> HInternet;

type FnWinHttpSendRequest = unsafe extern "system" fn(
    h_request: HInternet,
    lpsz_headers: *const u16,
    dw_headers_length: u32,
    lp_optional: *const c_void,
    dw_optional_length: u32,
    dw_total_length: u32,
    dw_context: usize,
) -> i32;

type FnWinHttpReceiveResponse =
    unsafe extern "system" fn(h_request: HInternet, lp_reserved: *mut c_void) -> i32;

type FnWinHttpQueryDataAvailable =
    unsafe extern "system" fn(h_request: HInternet, lpdw_number_of_bytes_available: *mut u32) -> i32;

type FnWinHttpReadData = unsafe extern "system" fn(
    h_request: HInternet,
    lp_buffer: *mut c_void,
    dw_number_of_bytes_to_read: u32,
    lpdw_number_of_bytes_read: *mut u32,
) -> i32;

type FnWinHttpCloseHandle = unsafe extern "system" fn(h_internet: HInternet) -> i32;

struct WinHttpApi {
    open: FnWinHttpOpen,
    set_timeouts: FnWinHttpSetTimeouts,
    connect: FnWinHttpConnect,
    open_request: FnWinHttpOpenRequest,
    send_request: FnWinHttpSendRequest,
    receive_response: FnWinHttpReceiveResponse,
    query_data_available: FnWinHttpQueryDataAvailable,
    read_data: FnWinHttpReadData,
    close_handle: FnWinHttpCloseHandle,
}

fn to_wide_z(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(core::iter::once(0)).collect()
}

impl WinHttpApi {
    fn load() -> Option<Self> {
        let dll = to_wide_z("winhttp.dll");
        let hmod = unsafe { LoadLibraryW(dll.as_ptr()) };
        if hmod.is_null() {
            return None;
        }
        unsafe {
            macro_rules! load_fn {
                ($name:literal, $ty:ty) => {{
                    let p = GetProcAddress(hmod, concat!($name, "\0").as_ptr());
                    let p = p?;
                    core::mem::transmute::<_, $ty>(p)
                }};
            }
            Some(Self {
                open: load_fn!("WinHttpOpen", FnWinHttpOpen),
                set_timeouts: load_fn!("WinHttpSetTimeouts", FnWinHttpSetTimeouts),
                connect: load_fn!("WinHttpConnect", FnWinHttpConnect),
                open_request: load_fn!("WinHttpOpenRequest", FnWinHttpOpenRequest),
                send_request: load_fn!("WinHttpSendRequest", FnWinHttpSendRequest),
                receive_response: load_fn!("WinHttpReceiveResponse", FnWinHttpReceiveResponse),
                query_data_available: load_fn!(
                    "WinHttpQueryDataAvailable",
                    FnWinHttpQueryDataAvailable
                ),
                read_data: load_fn!("WinHttpReadData", FnWinHttpReadData),
                close_handle: load_fn!("WinHttpCloseHandle", FnWinHttpCloseHandle),
            })
        }
    }

    fn https_get(&self, host: &str, path: &str) -> Option<String> {
        struct HandleGuard {
            handle: HInternet,
            close: FnWinHttpCloseHandle,
        }
        impl Drop for HandleGuard {
            fn drop(&mut self) {
                if !self.handle.is_null() {
                    unsafe {
                        (self.close)(self.handle);
                    }
                }
            }
        }

        let ua = to_wide_z("notchrs/1.0");
        let mut h_session = unsafe {
            (self.open)(
                ua.as_ptr(),
                WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
                null(),
                null(),
                0,
            )
        };
        if h_session.is_null() {
            h_session = unsafe {
                (self.open)(
                    ua.as_ptr(),
                    WINHTTP_ACCESS_TYPE_DEFAULT_PROXY,
                    null(),
                    null(),
                    0,
                )
            };
        }
        if h_session.is_null() {
            return None;
        }
        let session = HandleGuard {
            handle: h_session,
            close: self.close_handle,
        };
        unsafe {
            (self.set_timeouts)(session.handle, 6000, 6000, 6000, 8000);
        }

        let host_w = to_wide_z(host);
        let h_connect =
            unsafe { (self.connect)(session.handle, host_w.as_ptr(), INTERNET_DEFAULT_HTTPS_PORT, 0) };
        if h_connect.is_null() {
            return None;
        }
        let connect = HandleGuard {
            handle: h_connect,
            close: self.close_handle,
        };

        let verb_w = to_wide_z("GET");
        let path_w = to_wide_z(path);
        let h_request = unsafe {
            (self.open_request)(
                connect.handle,
                verb_w.as_ptr(),
                path_w.as_ptr(),
                null(),
                null(),
                null(),
                WINHTTP_FLAG_SECURE,
            )
        };
        if h_request.is_null() {
            return None;
        }
        let request = HandleGuard {
            handle: h_request,
            close: self.close_handle,
        };

        if unsafe { (self.send_request)(request.handle, null(), 0, null(), 0, 0, 0) } == 0 {
            return None;
        }
        if unsafe { (self.receive_response)(request.handle, null_mut()) } == 0 {
            return None;
        }

        let mut body = Vec::with_capacity(2048);
        loop {
            let mut avail: u32 = 0;
            if unsafe { (self.query_data_available)(request.handle, &mut avail) } == 0 {
                return None;
            }
            if avail == 0 {
                break;
            }
            let remaining = MAX_RESPONSE_BYTES.saturating_sub(body.len());
            if remaining == 0 {
                break;
            }
            let to_read = (avail as usize).min(remaining).min(8192);
            let start = body.len();
            body.resize(start + to_read, 0u8);
            let mut read: u32 = 0;
            if unsafe {
                (self.read_data)(
                    request.handle,
                    body[start..].as_mut_ptr().cast::<c_void>(),
                    to_read as u32,
                    &mut read,
                )
            } == 0
            {
                return None;
            }
            body.truncate(start + read as usize);
            if read == 0 {
                break;
            }
        }

        String::from_utf8(body).ok()
    }
}

#[derive(Clone, Debug)]
pub struct CachedGeo {
    pub city: String,
    pub lat: f64,
    pub lon: f64,
}

#[derive(Clone, Debug)]
pub struct WeatherSnapshot {
    pub temp_text: String,
    pub condition: String,
    pub high_low: String,
    pub city: String,
    pub icon_kind: i32, // 0=Clear, 1=Partly cloudy, 2=Overcast, 3=Fog, 4=Rain, 5=Snow, 6=Showers, 7=Thunderstorm
    pub is_day: bool,
    pub has_data: bool,
    pub loading: bool,
    pub resolved_geo: Option<CachedGeo>,
}

impl WeatherSnapshot {
    fn offline(city: &str, loading: bool) -> Self {
        Self {
            temp_text: "--°".to_string(),
            condition: if loading {
                "Updating...".to_string()
            } else {
                "Tap to retry".to_string()
            },
            high_low: String::new(),
            city: city.to_string(),
            icon_kind: 1,
            is_day: true,
            has_data: false,
            loading,
            resolved_geo: None,
        }
    }
}

pub enum WeatherCommand {
    Refresh,
}

pub fn map_wmo_code(code: i32) -> (&'static str, i32) {
    match code {
        0 => ("Clear", 0),
        1 | 2 => ("Partly cloudy", 1),
        3 => ("Overcast", 2),
        45 | 48 => ("Fog", 3),
        51..=67 => ("Rain", 4),
        71..=77 | 85..=86 => ("Snow", 5),
        80..=82 => ("Showers", 6),
        95..=99 => ("Thunderstorm", 7),
        _ => ("Partly cloudy", 1),
    }
}

fn find_json_value_start(json: &str, key: &str) -> Option<usize> {
    let bytes = json.as_bytes();
    let needle = format!("\"{key}\"");
    let nbytes = needle.as_bytes();
    let mut i = 0;
    let mut in_str = false;
    while i < bytes.len() {
        let b = bytes[i];
        if in_str {
            if b == b'\\' {
                i += 2;
                continue;
            }
            if b == b'"' {
                in_str = false;
            }
            i += 1;
            continue;
        }
        if b == b'"' {
            if bytes[i..].starts_with(nbytes) {
                let mut j = i + nbytes.len();
                while j < bytes.len() && matches!(bytes[j], b' ' | b'\t' | b'\r' | b'\n') {
                    j += 1;
                }
                if j < bytes.len() && bytes[j] == b':' {
                    j += 1;
                    while j < bytes.len() && matches!(bytes[j], b' ' | b'\t' | b'\r' | b'\n') {
                        j += 1;
                    }
                    return Some(j);
                }
            }
            in_str = true;
        }
        i += 1;
    }
    None
}

fn extract_json_object_slice<'a>(json: &'a str, key: &str) -> Option<&'a str> {
    let start = find_json_value_start(json, key)?;
    let bytes = json.as_bytes();
    if bytes.get(start) != Some(&b'{') {
        return None;
    }
    let mut depth = 0usize;
    let mut in_str = false;
    let mut i = start;
    while i < bytes.len() {
        let b = bytes[i];
        if in_str {
            if b == b'\\' {
                i += 2;
                continue;
            }
            if b == b'"' {
                in_str = false;
            }
        } else {
            match b {
                b'"' => in_str = true,
                b'{' => depth += 1,
                b'}' => {
                    depth -= 1;
                    if depth == 0 {
                        return Some(&json[start..=i]);
                    }
                }
                _ => {}
            }
        }
        i += 1;
    }
    None
}

fn parse_json_string_at(json: &str, start: usize) -> Option<String> {
    let bytes = json.as_bytes();
    if bytes.get(start) != Some(&b'"') {
        return None;
    }
    let mut out = String::new();
    let mut i = start + 1;
    while i < bytes.len() {
        let b = bytes[i];
        i += 1;
        match b {
            b'"' => return Some(out),
            b'\\' => {
                let esc = *bytes.get(i)?;
                i += 1;
                match esc {
                    b'"' => out.push('"'),
                    b'\\' => out.push('\\'),
                    b'/' => out.push('/'),
                    b'n' => out.push('\n'),
                    b'r' => out.push('\r'),
                    b't' => out.push('\t'),
                    b'u' => {
                        if i + 4 > bytes.len() {
                            return None;
                        }
                        let hex = std::str::from_utf8(&bytes[i..i + 4]).ok()?;
                        let code = u16::from_str_radix(hex, 16).ok()?;
                        i += 4;
                        if let Some(ch) = char::from_u32(code as u32) {
                            out.push(ch);
                        }
                    }
                    _ => return None,
                }
            }
            0x00..=0x1F => return None,
            _ if b < 0x80 => out.push(b as char),
            _ => {
                let ch_start = i - 1;
                let rest = std::str::from_utf8(&bytes[ch_start..]).ok()?;
                let ch = rest.chars().next()?;
                out.push(ch);
                i = ch_start + ch.len_utf8();
            }
        }
    }
    None
}

fn extract_json_string(json: &str, key: &str) -> Option<String> {
    let start = find_json_value_start(json, key)?;
    parse_json_string_at(json, start)
}

fn extract_json_bool(json: &str, key: &str) -> Option<bool> {
    let start = find_json_value_start(json, key)?;
    let rest = &json[start..];
    if rest.starts_with("true") {
        Some(true)
    } else if rest.starts_with("false") {
        Some(false)
    } else {
        None
    }
}

fn extract_json_number_or_str(json: &str, key: &str) -> Option<f64> {
    let start = find_json_value_start(json, key)?;
    let bytes = json.as_bytes();
    if bytes.get(start) == Some(&b'"') {
        let s = parse_json_string_at(json, start)?;
        let v = s.trim().parse::<f64>().ok()?;
        return v.is_finite().then_some(v);
    }
    let mut end = start;
    while end < bytes.len()
        && matches!(
            bytes[end],
            b'-' | b'+' | b'0'..=b'9' | b'.' | b'e' | b'E'
        )
    {
        end += 1;
    }
    if end == start {
        return None;
    }
    let s = std::str::from_utf8(&bytes[start..end]).ok()?;
    let v = s.parse::<f64>().ok()?;
    v.is_finite().then_some(v)
}

fn extract_json_first_array_number(json: &str, key: &str) -> Option<f64> {
    let start = find_json_value_start(json, key)?;
    let bytes = json.as_bytes();
    if bytes.get(start) != Some(&b'[') {
        return None;
    }
    let mut i = start + 1;
    while i < bytes.len() && matches!(bytes[i], b' ' | b'\t' | b'\r' | b'\n') {
        i += 1;
    }
    let num_start = i;
    while i < bytes.len() && matches!(bytes[i], b'-' | b'+' | b'0'..=b'9' | b'.' | b'e' | b'E') {
        i += 1;
    }
    if i == num_start {
        return None;
    }
    let s = std::str::from_utf8(&bytes[num_start..i]).ok()?;
    let v = s.parse::<f64>().ok()?;
    v.is_finite().then_some(v)
}

pub fn parse_geo_json(json: &str) -> Option<CachedGeo> {
    if extract_json_bool(json, "success") == Some(false) {
        return None;
    }
    let lat = extract_json_number_or_str(json, "latitude")?;
    let lon = extract_json_number_or_str(json, "longitude")?;
    if !(-90.0..=90.0).contains(&lat) || !(-180.0..=180.0).contains(&lon) {
        return None;
    }
    let city = extract_json_string(json, "city")
        .filter(|s| !s.trim().is_empty())
        .or_else(|| extract_json_string(json, "region").filter(|s| !s.trim().is_empty()))
        .unwrap_or_else(|| "Local".to_string());
    Some(CachedGeo {
        city: city.trim().to_string(),
        lat,
        lon,
    })
}

pub fn parse_open_meteo_json(json: &str, city: &str) -> Option<WeatherSnapshot> {
    let current = extract_json_object_slice(json, "current")?;
    let temp = extract_json_number_or_str(current, "temperature_2m")?;
    let code = extract_json_number_or_str(current, "weather_code")
        .map(|v| v.round() as i32)
        .unwrap_or(1);
    let is_day = extract_json_number_or_str(current, "is_day")
        .map(|v| v.round() as i32 != 0)
        .unwrap_or(true);

    let high_low = extract_json_object_slice(json, "daily")
        .and_then(|daily| {
            let hi = extract_json_first_array_number(daily, "temperature_2m_max")?;
            let lo = extract_json_first_array_number(daily, "temperature_2m_min")?;
            Some(format!("H {}°  L {}°", hi.round() as i32, lo.round() as i32))
        })
        .unwrap_or_default();

    let (condition, icon_kind) = map_wmo_code(code);
    Some(WeatherSnapshot {
        temp_text: format!("{}°", temp.round() as i32),
        condition: condition.to_string(),
        high_low,
        city: city.to_string(),
        icon_kind,
        is_day,
        has_data: true,
        loading: false,
        resolved_geo: None,
    })
}

fn fetch_geo(api: &WinHttpApi) -> Option<CachedGeo> {
    if let Some(body) = api.https_get("get.geojs.io", "/v1/ip/geo.json") {
        if let Some(geo) = parse_geo_json(&body) {
            return Some(geo);
        }
    }
    if let Some(body) = api.https_get("ipwho.is", "/") {
        if let Some(geo) = parse_geo_json(&body) {
            return Some(geo);
        }
    }
    None
}

fn fetch_weather(api: &WinHttpApi, geo: &CachedGeo) -> Option<WeatherSnapshot> {
    let path = format!(
        "/v1/forecast?latitude={:.4}&longitude={:.4}&current=temperature_2m,weather_code,is_day&daily=temperature_2m_max,temperature_2m_min&timezone=auto&forecast_days=1",
        geo.lat, geo.lon
    );
    let body = api.https_get("api.open-meteo.com", &path)?;
    parse_open_meteo_json(&body, &geo.city)
}

/// Spawns a zero-idle background worker that fetches approximate IP geolocation once
/// (cached in `config.json`, zero Windows Location API popups) and refreshes Open-Meteo
/// weather every 15 minutes or on manual `WeatherCommand::Refresh`.
pub fn spawn_weather_backend<F>(initial_geo: Option<CachedGeo>, on_update: F) -> Sender<WeatherCommand>
where
    F: Fn(WeatherSnapshot) + Send + 'static,
{
    let (tx, rx) = mpsc::channel::<WeatherCommand>();

    thread::spawn(move || {
        let mut cached_geo = initial_geo;
        let mut last_good: Option<WeatherSnapshot> = None;
        let mut api: Option<WinHttpApi> = None;

        // Small startup delay so initial window paint & morph stay completely unobstructed
        match rx.recv_timeout(Duration::from_millis(1200)) {
            Ok(WeatherCommand::Refresh) | Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => return,
        }

        loop {
            if api.is_none() {
                api = WinHttpApi::load();
            }

            let city_hint = cached_geo
                .as_ref()
                .map(|g| g.city.as_str())
                .unwrap_or("");
            if last_good.is_none() {
                on_update(WeatherSnapshot::offline(city_hint, true));
            }

            let mut newly_resolved: Option<CachedGeo> = None;
            let result = if let Some(http) = api.as_ref() {
                if cached_geo.is_none() {
                    if let Some(geo) = fetch_geo(http) {
                        newly_resolved = Some(geo.clone());
                        cached_geo = Some(geo);
                    }
                }
                if let Some(geo) = cached_geo.as_ref() {
                    fetch_weather(http, geo)
                } else {
                    None
                }
            } else {
                None
            };

            if let Some(mut snap) = result {
                snap.resolved_geo = newly_resolved;
                last_good = Some(snap.clone());
                on_update(snap);
            } else if let Some(mut prev) = last_good.clone() {
                prev.loading = false;
                prev.resolved_geo = newly_resolved;
                on_update(prev);
            } else {
                let mut off = WeatherSnapshot::offline(
                    cached_geo.as_ref().map(|g| g.city.as_str()).unwrap_or(""),
                    false,
                );
                off.resolved_geo = newly_resolved;
                on_update(off);
            }

            match rx.recv_timeout(REFRESH_INTERVAL) {
                Ok(WeatherCommand::Refresh) => {
                    // Drain queued duplicate refresh clicks
                    while rx.try_recv().is_ok() {}
                }
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => break,
            }
        }
    });

    tx
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_geojs_and_ipwho_payloads() {
        let geojs = r#"{"latitude":"12.9716","longitude":"77.5946","city":"Bengaluru","country":"India"}"#;
        let g1 = parse_geo_json(geojs).expect("geojs");
        assert_eq!(g1.city, "Bengaluru");
        assert!((g1.lat - 12.9716).abs() < 0.0001);
        assert!((g1.lon - 77.5946).abs() < 0.0001);

        let ipwho = r#"{"success":true,"city":"Tokyo","latitude":35.6762,"longitude":139.6503}"#;
        let g2 = parse_geo_json(ipwho).expect("ipwho");
        assert_eq!(g2.city, "Tokyo");
        assert!((g2.lat - 35.6762).abs() < 0.0001);

        let fail = r#"{"success":false,"message":"reserved range"}"#;
        assert!(parse_geo_json(fail).is_none());
    }

    #[test]
    fn parses_open_meteo_payload() {
        let raw = r#"{
            "current":{"time":"2026-12-22T09:30","temperature_2m":27.6,"weather_code":2,"is_day":1},
            "daily":{"temperature_2m_max":[31.2],"temperature_2m_min":[23.8]}
        }"#;
        let snap = parse_open_meteo_json(raw, "Bengaluru").expect("weather");
        assert_eq!(snap.temp_text, "28°");
        assert_eq!(snap.condition, "Partly cloudy");
        assert_eq!(snap.high_low, "H 31°  L 24°");
        assert_eq!(snap.city, "Bengaluru");
        assert_eq!(snap.icon_kind, 1);
        assert!(snap.is_day);
        assert!(snap.has_data);
    }

    #[test]
    fn maps_all_wmo_categories() {
        assert_eq!(map_wmo_code(0), ("Clear", 0));
        assert_eq!(map_wmo_code(2), ("Partly cloudy", 1));
        assert_eq!(map_wmo_code(3), ("Overcast", 2));
        assert_eq!(map_wmo_code(45), ("Fog", 3));
        assert_eq!(map_wmo_code(61), ("Rain", 4));
        assert_eq!(map_wmo_code(73), ("Snow", 5));
        assert_eq!(map_wmo_code(81), ("Showers", 6));
        assert_eq!(map_wmo_code(95), ("Thunderstorm", 7));
    }
}
