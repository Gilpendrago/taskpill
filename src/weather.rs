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
const WINHTTP_QUERY_STATUS_CODE: u32 = 19;
const WINHTTP_QUERY_FLAG_NUMBER: u32 = 0x2000_0000;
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

type FnWinHttpQueryHeaders = unsafe extern "system" fn(
    h_request: HInternet,
    dw_info_level: u32,
    pwsz_name: *const u16,
    lp_buffer: *mut c_void,
    lpdw_buffer_length: *mut u32,
    lpdw_index: *mut u32,
) -> i32;

type FnWinHttpQueryDataAvailable =
    unsafe extern "system" fn(h_request: HInternet, lpdw_number_of_bytes_available: *mut u32) -> i32;

type FnWinHttpReadData = unsafe extern "system" fn(
    h_request: HInternet,
    lp_buffer: *mut c_void,
    dw_number_of_bytes_to_read: u32,
    lpdw_number_of_bytes_read: *mut u32,
) -> i32;

type FnWinHttpCloseHandle = unsafe extern "system" fn(h_internet: HInternet) -> i32;

pub(crate) struct WinHttpApi {
    open: FnWinHttpOpen,
    set_timeouts: FnWinHttpSetTimeouts,
    connect: FnWinHttpConnect,
    open_request: FnWinHttpOpenRequest,
    send_request: FnWinHttpSendRequest,
    receive_response: FnWinHttpReceiveResponse,
    query_headers: FnWinHttpQueryHeaders,
    query_data_available: FnWinHttpQueryDataAvailable,
    read_data: FnWinHttpReadData,
    close_handle: FnWinHttpCloseHandle,
}

fn to_wide_z(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(core::iter::once(0)).collect()
}

fn url_encode_query(s: &str) -> String {
    let mut out = String::with_capacity(s.len() * 2);
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char);
            }
            b' ' => out.push_str("%20"),
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

impl WinHttpApi {
    pub(crate) fn load() -> Option<Self> {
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
                query_headers: load_fn!("WinHttpQueryHeaders", FnWinHttpQueryHeaders),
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
        let (_, body) = self.https_get_raw(host, path, "Taskpill/1.0", None, MAX_RESPONSE_BYTES)?;
        Some(body)
    }

    pub(crate) fn https_get_raw(
        &self,
        host: &str,
        path: &str,
        user_agent: &str,
        extra_headers: Option<&str>,
        max_bytes: usize,
    ) -> Option<(u32, String)> {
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

        let ua = to_wide_z(user_agent);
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

        let headers_w = extra_headers.map(to_wide_z);
        let (headers_ptr, headers_len) = match headers_w.as_ref() {
            Some(w) if w.len() > 1 => (w.as_ptr(), (w.len() - 1) as u32),
            _ => (null(), 0),
        };

        if unsafe { (self.send_request)(request.handle, headers_ptr, headers_len, null(), 0, 0, 0) }
            == 0
        {
            return None;
        }
        if unsafe { (self.receive_response)(request.handle, null_mut()) } == 0 {
            return None;
        }

        let mut status_code: u32 = 0;
        let mut status_size: u32 = core::mem::size_of::<u32>() as u32;
        unsafe {
            let _ = (self.query_headers)(
                request.handle,
                WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
                null(),
                (&raw mut status_code).cast::<c_void>(),
                &mut status_size,
                null_mut(),
            );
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
            let remaining = max_bytes.saturating_sub(body.len());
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

        let text = String::from_utf8(body).ok()?;
        Some((status_code, text))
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
    pub icon_kind: i32,
    pub is_day: bool,
    pub has_data: bool,
    pub loading: bool,
    pub resolved_geo: Option<CachedGeo>,
    pub is_custom_geo: bool,
    pub status_message: Option<String>,
    pub temp_c: f64,
    pub hi_c: Option<f64>,
    pub lo_c: Option<f64>,
}

fn format_temp(temp_c: f64, fahrenheit: bool) -> i32 {
    if fahrenheit {
        (temp_c * 9.0 / 5.0 + 32.0).round() as i32
    } else {
        temp_c.round() as i32
    }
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
            is_custom_geo: false,
            status_message: None,
            temp_c: 0.0,
            hi_c: None,
            lo_c: None,
        }
    }

    fn apply_unit(&mut self, fahrenheit: bool) {
        if !self.has_data {
            return;
        }
        self.temp_text = format!("{}°", format_temp(self.temp_c, fahrenheit));
        self.high_low = match (self.hi_c, self.lo_c) {
            (Some(hi), Some(lo)) => format!(
                "H {}°  L {}°",
                format_temp(hi, fahrenheit),
                format_temp(lo, fahrenheit)
            ),
            _ => String::new(),
        };
    }
}

pub enum WeatherCommand {
    Refresh,
    SetCity(String),
    AutoDetect,
    SetUnit(bool), // true = Fahrenheit, false = Celsius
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

fn extract_json_first_array_object<'a>(json: &'a str, key: &str) -> Option<&'a str> {
    let start = find_json_value_start(json, key)?;
    let bytes = json.as_bytes();
    if bytes.get(start) != Some(&b'[') {
        return None;
    }
    let mut i = start + 1;
    while i < bytes.len() && matches!(bytes[i], b' ' | b'\t' | b'\r' | b'\n') {
        i += 1;
    }
    if bytes.get(i) != Some(&b'{') {
        return None;
    }
    let obj_start = i;
    let mut depth = 0usize;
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
        } else {
            match b {
                b'"' => in_str = true,
                b'{' => depth += 1,
                b'}' => {
                    depth -= 1;
                    if depth == 0 {
                        return Some(&json[obj_start..=i]);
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

pub fn parse_open_meteo_geocoding_json(json: &str) -> Option<CachedGeo> {
    let first = extract_json_first_array_object(json, "results")?;
    let name = extract_json_string(first, "name")?.trim().to_string();
    if name.is_empty() {
        return None;
    }
    let lat = extract_json_number_or_str(first, "latitude")?;
    let lon = extract_json_number_or_str(first, "longitude")?;
    if !(-90.0..=90.0).contains(&lat) || !(-180.0..=180.0).contains(&lon) {
        return None;
    }
    Some(CachedGeo {
        city: name,
        lat,
        lon,
    })
}

pub fn parse_open_meteo_json(json: &str, city: &str, fahrenheit: bool) -> Option<WeatherSnapshot> {
    let current = extract_json_object_slice(json, "current")?;
    let temp_c = extract_json_number_or_str(current, "temperature_2m")?;
    let code = extract_json_number_or_str(current, "weather_code")
        .map(|v| v.round() as i32)
        .unwrap_or(1);
    let is_day = extract_json_number_or_str(current, "is_day")
        .map(|v| v.round() as i32 != 0)
        .unwrap_or(true);

    let (hi_c, lo_c) = extract_json_object_slice(json, "daily")
        .and_then(|daily| {
            let hi = extract_json_first_array_number(daily, "temperature_2m_max")?;
            let lo = extract_json_first_array_number(daily, "temperature_2m_min")?;
            Some((Some(hi), Some(lo)))
        })
        .unwrap_or((None, None));

    let (condition, icon_kind) = map_wmo_code(code);
    let mut snap = WeatherSnapshot {
        temp_text: String::new(),
        condition: condition.to_string(),
        high_low: String::new(),
        city: city.to_string(),
        icon_kind,
        is_day,
        has_data: true,
        loading: false,
        resolved_geo: None,
        is_custom_geo: false,
        status_message: None,
        temp_c,
        hi_c,
        lo_c,
    };
    snap.apply_unit(fahrenheit);
    Some(snap)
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

fn geocode_city(api: &WinHttpApi, query: &str) -> Option<CachedGeo> {
    let trimmed = query.trim();
    if trimmed.is_empty() {
        return None;
    }
    let path = format!(
        "/v1/search?name={}&count=1",
        url_encode_query(trimmed)
    );
    let body = api.https_get("geocoding-api.open-meteo.com", &path)?;
    parse_open_meteo_geocoding_json(&body)
}

fn fetch_weather(api: &WinHttpApi, geo: &CachedGeo, fahrenheit: bool) -> Option<WeatherSnapshot> {
    let path = format!(
        "/v1/forecast?latitude={:.4}&longitude={:.4}&current=temperature_2m,weather_code,is_day&daily=temperature_2m_max,temperature_2m_min&timezone=auto&forecast_days=1",
        geo.lat, geo.lon
    );
    let body = api.https_get("api.open-meteo.com", &path)?;
    parse_open_meteo_json(&body, &geo.city, fahrenheit)
}

pub fn spawn_weather_backend<F>(
    initial_geo: Option<CachedGeo>,
    initial_fahrenheit: bool,
    on_update: F,
) -> Sender<WeatherCommand>
where
    F: Fn(WeatherSnapshot) + Send + 'static,
{
    let (tx, rx) = mpsc::channel::<WeatherCommand>();

    thread::spawn(move || {
        let mut cached_geo = initial_geo;
        let mut last_good: Option<WeatherSnapshot> = None;
        let mut api: Option<WinHttpApi> = None;
        let mut fahrenheit = initial_fahrenheit;
        let mut pending_cmd: Option<WeatherCommand> = None;

        // Small startup delay so initial window paint & morph stay completely unobstructed
        match rx.recv_timeout(Duration::from_millis(1200)) {
            Ok(cmd) => pending_cmd = Some(cmd),
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => return,
        }

        loop {
            if api.is_none() {
                api = WinHttpApi::load();
            }

            let mut is_custom_geo = false;
            let mut status_message: Option<String> = None;
            let mut skip_fetch = false;

            if let Some(cmd) = pending_cmd.take() {
                match cmd {
                    WeatherCommand::SetUnit(f) => {
                        fahrenheit = f;
                        if let Some(ref mut prev) = last_good {
                            prev.apply_unit(fahrenheit);
                            let mut emit = prev.clone();
                            emit.loading = false;
                            emit.resolved_geo = None;
                            emit.status_message = None;
                            on_update(emit);
                            skip_fetch = true;
                        }
                    }
                    WeatherCommand::SetCity(query) => {
                        let q = query.trim().to_string();
                        if q.is_empty() {
                            skip_fetch = true;
                        } else if let Some(http) = api.as_ref() {
                            if let Some(geo) = geocode_city(http, &q) {
                                status_message = Some(format!("Set to {}", geo.city));
                                cached_geo = Some(geo);
                                is_custom_geo = true;
                            } else {
                                if let Some(ref prev) = last_good {
                                    let mut emit = prev.clone();
                                    emit.loading = false;
                                    emit.resolved_geo = None;
                                    emit.status_message = Some(format!("City \"{q}\" not found"));
                                    on_update(emit);
                                } else {
                                    let mut off = WeatherSnapshot::offline(
                                        cached_geo.as_ref().map(|g| g.city.as_str()).unwrap_or(""),
                                        false,
                                    );
                                    off.status_message = Some(format!("City \"{q}\" not found"));
                                    on_update(off);
                                }
                                skip_fetch = true;
                            }
                        } else {
                            skip_fetch = true;
                        }
                    }
                    WeatherCommand::AutoDetect => {
                        cached_geo = None;
                        if let Some(http) = api.as_ref() {
                            if let Some(geo) = fetch_geo(http) {
                                status_message = Some(format!("Auto-detected: {}", geo.city));
                                cached_geo = Some(geo);
                            } else {
                                status_message = Some("Auto-detect failed".to_string());
                            }
                        }
                    }
                    WeatherCommand::Refresh => {}
                }
            }

            if !skip_fetch {
                let city_hint = cached_geo
                    .as_ref()
                    .map(|g| g.city.as_str())
                    .unwrap_or("");
                if last_good.is_none() {
                    on_update(WeatherSnapshot::offline(city_hint, true));
                }

                let mut newly_resolved: Option<CachedGeo> = if is_custom_geo {
                    cached_geo.clone()
                } else {
                    None
                };

                let result = if let Some(http) = api.as_ref() {
                    if cached_geo.is_none() {
                        if let Some(geo) = fetch_geo(http) {
                            newly_resolved = Some(geo.clone());
                            cached_geo = Some(geo);
                        }
                    }
                    if let Some(geo) = cached_geo.as_ref() {
                        if newly_resolved.is_none() && status_message.is_some() {
                            newly_resolved = Some(geo.clone());
                        }
                        fetch_weather(http, geo, fahrenheit)
                    } else {
                        None
                    }
                } else {
                    None
                };

                if let Some(mut snap) = result {
                    snap.resolved_geo = newly_resolved;
                    snap.is_custom_geo = is_custom_geo;
                    snap.status_message = status_message;
                    last_good = Some(snap.clone());
                    on_update(snap);
                } else if let Some(mut prev) = last_good.clone() {
                    prev.loading = false;
                    prev.resolved_geo = newly_resolved;
                    prev.is_custom_geo = is_custom_geo;
                    prev.status_message = status_message;
                    on_update(prev);
                } else {
                    let mut off = WeatherSnapshot::offline(
                        cached_geo.as_ref().map(|g| g.city.as_str()).unwrap_or(""),
                        false,
                    );
                    off.resolved_geo = newly_resolved;
                    off.is_custom_geo = is_custom_geo;
                    off.status_message = status_message;
                    on_update(off);
                }
            }

            match rx.recv_timeout(REFRESH_INTERVAL) {
                Ok(cmd) => pending_cmd = Some(cmd),
                Err(RecvTimeoutError::Timeout) => pending_cmd = None,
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
    fn parses_open_meteo_geocoding_payload() {
        let raw = r#"{"results":[{"id":2643743,"name":"London","latitude":51.50853,"longitude":-0.12574,"country":"United Kingdom"}]}"#;
        let geo = parse_open_meteo_geocoding_json(raw).expect("geocoding");
        assert_eq!(geo.city, "London");
        assert!((geo.lat - 51.50853).abs() < 0.0001);
        assert!((geo.lon + 0.12574).abs() < 0.0001);
    }

    #[test]
    fn parses_open_meteo_payload_c_and_f() {
        let raw = r#"{
            "current":{"time":"2026-12-22T09:30","temperature_2m":27.6,"weather_code":2,"is_day":1},
            "daily":{"temperature_2m_max":[31.2],"temperature_2m_min":[23.8]}
        }"#;
        let snap_c = parse_open_meteo_json(raw, "Bengaluru", false).expect("weather c");
        assert_eq!(snap_c.temp_text, "28°");
        assert_eq!(snap_c.high_low, "H 31°  L 24°");
        let snap_f = parse_open_meteo_json(raw, "Bengaluru", true).expect("weather f");
        assert_eq!(snap_f.temp_text, "82°");
        assert_eq!(snap_f.high_low, "H 88°  L 75°");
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
