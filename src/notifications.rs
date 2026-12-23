use core::ffi::{c_char, c_int, c_void};
use core::ptr::{null, null_mut};
use std::collections::HashSet;
use std::ffi::CString;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use windows_sys::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};

const SQLITE_OK: c_int = 0;
const SQLITE_ROW: c_int = 100;
const SQLITE_OPEN_READONLY: c_int = 0x0000_0001;
const POLL_INTERVAL: Duration = Duration::from_secs(4);
const MAX_VISIBLE: usize = 6;
const FILETIME_UNIX_EPOCH_DIFF_100NS: i64 = 116_444_736_000_000_000;
const TICKS_PER_SEC: i64 = 10_000_000;

type Sqlite3 = c_void;
type Sqlite3Stmt = c_void;

type FnOpenV2 = unsafe extern "C" fn(
    filename: *const c_char,
    pp_db: *mut *mut Sqlite3,
    flags: c_int,
    z_vfs: *const c_char,
) -> c_int;
type FnBusyTimeout = unsafe extern "C" fn(db: *mut Sqlite3, ms: c_int) -> c_int;
type FnPrepareV2 = unsafe extern "C" fn(
    db: *mut Sqlite3,
    z_sql: *const c_char,
    n_byte: c_int,
    pp_stmt: *mut *mut Sqlite3Stmt,
    pz_tail: *mut *const c_char,
) -> c_int;
type FnBindInt64 =
    unsafe extern "C" fn(stmt: *mut Sqlite3Stmt, idx: c_int, value: i64) -> c_int;
type FnStep = unsafe extern "C" fn(stmt: *mut Sqlite3Stmt) -> c_int;
type FnColumnText = unsafe extern "C" fn(stmt: *mut Sqlite3Stmt, i_col: c_int) -> *const u8;
type FnColumnBytes = unsafe extern "C" fn(stmt: *mut Sqlite3Stmt, i_col: c_int) -> c_int;
type FnColumnInt64 = unsafe extern "C" fn(stmt: *mut Sqlite3Stmt, i_col: c_int) -> i64;
type FnFinalize = unsafe extern "C" fn(stmt: *mut Sqlite3Stmt) -> c_int;
type FnClose = unsafe extern "C" fn(db: *mut Sqlite3) -> c_int;

struct WinSqliteApi {
    open_v2: FnOpenV2,
    busy_timeout: FnBusyTimeout,
    prepare_v2: FnPrepareV2,
    bind_int64: FnBindInt64,
    step: FnStep,
    column_text: FnColumnText,
    column_bytes: FnColumnBytes,
    column_int64: FnColumnInt64,
    finalize: FnFinalize,
    close: FnClose,
}

fn to_wide_z(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(core::iter::once(0)).collect()
}

impl WinSqliteApi {
    fn load() -> Option<Self> {
        let dll_path = to_wide_z(r"C:\Windows\System32\winsqlite3.dll");
        let mut hmod = unsafe { LoadLibraryW(dll_path.as_ptr()) };
        if hmod.is_null() {
            let fallback = to_wide_z("winsqlite3.dll");
            hmod = unsafe { LoadLibraryW(fallback.as_ptr()) };
        }
        if hmod.is_null() {
            return None;
        }
        unsafe {
            macro_rules! load_fn {
                ($name:literal, $ty:ty) => {{
                    let p = GetProcAddress(hmod, concat!($name, "\0").as_ptr())?;
                    core::mem::transmute::<_, $ty>(p)
                }};
            }
            Some(Self {
                open_v2: load_fn!("sqlite3_open_v2", FnOpenV2),
                busy_timeout: load_fn!("sqlite3_busy_timeout", FnBusyTimeout),
                prepare_v2: load_fn!("sqlite3_prepare_v2", FnPrepareV2),
                bind_int64: load_fn!("sqlite3_bind_int64", FnBindInt64),
                step: load_fn!("sqlite3_step", FnStep),
                column_text: load_fn!("sqlite3_column_text", FnColumnText),
                column_bytes: load_fn!("sqlite3_column_bytes", FnColumnBytes),
                column_int64: load_fn!("sqlite3_column_int64", FnColumnInt64),
                finalize: load_fn!("sqlite3_finalize", FnFinalize),
                close: load_fn!("sqlite3_close", FnClose),
            })
        }
    }

    fn query_raw_toasts(&self, db_path: &Path, now_ft: i64) -> Option<Vec<RawNotification>> {
        let path_str = db_path.to_string_lossy();
        let c_path = CString::new(path_str.as_bytes()).ok()?;

        let mut db: *mut Sqlite3 = null_mut();
        let rc = unsafe { (self.open_v2)(c_path.as_ptr(), &mut db, SQLITE_OPEN_READONLY, null()) };
        if rc != SQLITE_OK || db.is_null() {
            if !db.is_null() {
                unsafe {
                    (self.close)(db);
                }
            }
            return None;
        }
        struct DbGuard<'a> {
            db: *mut Sqlite3,
            api: &'a WinSqliteApi,
        }
        impl Drop for DbGuard<'_> {
            fn drop(&mut self) {
                if !self.db.is_null() {
                    unsafe {
                        (self.api.close)(self.db);
                    }
                }
            }
        }
        let db_guard = DbGuard { db, api: self };
        unsafe {
            (self.busy_timeout)(db_guard.db, 150);
        }

        const STATIC_SQL: &[u8] = b"SELECT n.Id, COALESCE(h.PrimaryId, ''), CAST(n.Payload AS TEXT), n.ArrivalTime \
             FROM Notification n \
             LEFT JOIN NotificationHandler h ON n.HandlerId = h.RecordId \
             WHERE n.Type = 'toast' \
               AND (n.ExpiryTime IS NULL OR n.ExpiryTime = 0 OR n.ExpiryTime > ?1) \
             ORDER BY n.ArrivalTime DESC \
             LIMIT 24\0";
        let mut stmt: *mut Sqlite3Stmt = null_mut();
        let prep_rc = unsafe {
            (self.prepare_v2)(
                db_guard.db,
                STATIC_SQL.as_ptr().cast::<c_char>(),
                -1,
                &mut stmt,
                null_mut(),
            )
        };
        if prep_rc != SQLITE_OK || stmt.is_null() {
            return None;
        }
        struct StmtGuard<'a> {
            stmt: *mut Sqlite3Stmt,
            api: &'a WinSqliteApi,
        }
        impl Drop for StmtGuard<'_> {
            fn drop(&mut self) {
                if !self.stmt.is_null() {
                    unsafe {
                        (self.api.finalize)(self.stmt);
                    }
                }
            }
        }
        let stmt_guard = StmtGuard { stmt, api: self };
        if unsafe { (self.bind_int64)(stmt_guard.stmt, 1, now_ft) } != SQLITE_OK {
            return None;
        }

        let mut rows = Vec::new();
        loop {
            let step_rc = unsafe { (self.step)(stmt_guard.stmt) };
            if step_rc != SQLITE_ROW {
                break;
            }
            let id = unsafe { (self.column_int64)(stmt_guard.stmt, 0) };
            let primary_id = unsafe { read_col_utf8(self, stmt_guard.stmt, 1) };
            let payload = unsafe { read_col_utf8(self, stmt_guard.stmt, 2) };
            let arrival_ft = unsafe { (self.column_int64)(stmt_guard.stmt, 3) };
            rows.push(RawNotification {
                id,
                primary_id,
                payload,
                arrival_ft,
            });
        }
        Some(rows)
    }
}

unsafe fn read_col_utf8(api: &WinSqliteApi, stmt: *mut Sqlite3Stmt, col: c_int) -> String {
    let ptr = unsafe { (api.column_text)(stmt, col) };
    if ptr.is_null() {
        return String::new();
    }
    let len = unsafe { (api.column_bytes)(stmt, col) };
    if len <= 0 {
        return String::new();
    }
    let slice = unsafe { core::slice::from_raw_parts(ptr, len as usize) };
    let trimmed = slice.strip_suffix(&[0]).unwrap_or(slice);
    String::from_utf8_lossy(trimmed).into_owned()
}

struct RawNotification {
    id: i64,
    primary_id: String,
    payload: String,
    arrival_ft: i64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NotificationEntry {
    pub id: i64,
    pub app_name: String,
    pub app_initial: String,
    pub badge_rgb: (u8, u8, u8),
    pub title: String,
    pub preview: String,
    pub time_label: String,
}

#[derive(Clone, Debug, Default)]
pub struct NotificationsSnapshot {
    pub items: Vec<NotificationEntry>,
    pub unread_count: i32,
}

pub enum NotificationsCommand {
    SetActive(bool),
    ClearAll,
    Dismiss(i64),
}

fn wpn_db_path() -> Option<PathBuf> {
    let local = std::env::var_os("LOCALAPPDATA")?;
    Some(
        PathBuf::from(local)
            .join("Microsoft")
            .join("Windows")
            .join("Notifications")
            .join("wpndatabase.db"),
    )
}

fn copy_wpn_snapshot(src_db: &Path) -> Option<PathBuf> {
    let tmp_dir = std::env::temp_dir().join("taskpill-wpn-snap");
    std::fs::create_dir_all(&tmp_dir).ok()?;
    let dst_db = tmp_dir.join("wpndatabase.db");
    std::fs::copy(src_db, &dst_db).ok()?;

    let src_dir = src_db.parent()?;
    for suffix in ["wpndatabase.db-wal", "wpndatabase.db-shm"] {
        let s = src_dir.join(suffix);
        let d = tmp_dir.join(suffix);
        if s.exists() {
            let _ = std::fs::copy(&s, &d);
        } else {
            let _ = std::fs::remove_file(&d);
        }
    }
    Some(dst_db)
}

fn now_filetime_100ns() -> i64 {
    let dur = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    let unix_100ns = (dur.as_secs() as i64)
        .saturating_mul(TICKS_PER_SEC)
        .saturating_add((dur.subsec_nanos() as i64) / 100);
    unix_100ns.saturating_add(FILETIME_UNIX_EPOCH_DIFF_100NS)
}

pub fn format_relative_filetime(arrival_ft: i64, now_ft: i64) -> String {
    if arrival_ft <= 0 || arrival_ft > now_ft {
        return "now".to_string();
    }
    let delta_secs = (now_ft - arrival_ft) / TICKS_PER_SEC;
    if delta_secs < 60 {
        "now".to_string()
    } else if delta_secs < 3600 {
        format!("{}m", delta_secs / 60)
    } else if delta_secs < 86_400 {
        format!("{}h", delta_secs / 3600)
    } else if delta_secs < 172_800 {
        "Yesterday".to_string()
    } else {
        format!("{}d", delta_secs / 86_400)
    }
}

pub fn friendly_app_name(primary_id: &str) -> String {
    let raw = primary_id.trim();
    if raw.is_empty() {
        return "System".to_string();
    }
    let lower = raw.to_ascii_lowercase();
    for (needle, friendly) in [
        ("whatsapp", "WhatsApp"),
        ("discord", "Discord"),
        ("firefox", "Firefox"),
        ("chrome", "Chrome"),
        ("msedge", "Edge"),
        ("microsoft.edge", "Edge"),
        ("spotify", "Spotify"),
        ("telegram", "Telegram"),
        ("slack", "Slack"),
        ("teams", "Teams"),
        ("outlook", "Mail"),
        ("windowscommunicationsapps", "Mail"),
        ("windowsdefender", "Security"),
        ("sechealthui", "Security"),
        ("yourphone", "Phone Link"),
        ("vscode", "VS Code"),
        ("visualstudiocode", "VS Code"),
        ("windowsterminal", "Terminal"),
        ("powershell", "PowerShell"),
        ("windowssettings", "Settings"),
        ("windowsalarms", "Clock"),
        ("windowsstore", "Store"),
        ("onedrive", "OneDrive"),
        ("steam", "Steam"),
        ("explorer", "Explorer"),
        ("taskpill", "Taskpill"),
    ] {
        if lower.contains(needle) {
            return friendly.to_string();
        }
    }

    // Strip package family hash/AUMID suffix (e.g. "Vendor.AppName_8wekyb3d8bbwe!App")
    let before_bang = raw.split('!').next().unwrap_or(raw);
    let before_hash = before_bang.split('_').next().unwrap_or(before_bang);
    let last_seg = before_hash.rsplit('.').next().unwrap_or(before_hash);
    let cleaned = last_seg.trim_matches(|c: char| !c.is_alphanumeric() && c != ' ' && c != '-');
    if cleaned.is_empty() {
        "System".to_string()
    } else {
        let mut chars = cleaned.chars();
        match chars.next() {
            Some(first) => first.to_uppercase().collect::<String>() + chars.as_str(),
            None => "System".to_string(),
        }
    }
}

fn app_badge_color(app_name: &str) -> (u8, u8, u8) {
    const PALETTE: [(u8, u8, u8); 8] = [
        (56, 189, 248),  // Sky
        (129, 140, 248), // Indigo
        (52, 211, 153),  // Emerald
        (251, 191, 36),  // Amber
        (244, 114, 182), // Pink
        (167, 139, 250), // Violet
        (45, 212, 191),  // Teal
        (251, 146, 60),  // Orange
    ];
    let mut hash: u32 = 2166136261;
    for b in app_name.bytes() {
        hash ^= b.to_ascii_lowercase() as u32;
        hash = hash.wrapping_mul(16777619);
    }
    PALETTE[(hash as usize) % PALETTE.len()]
}

fn unescape_xml(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(amp) = rest.find('&') {
        out.push_str(&rest[..amp]);
        let after = &rest[amp + 1..];
        if let Some(semi) = after.find(';') {
            let entity = &after[..semi];
            match entity {
                "amp" => out.push('&'),
                "lt" => out.push('<'),
                "gt" => out.push('>'),
                "quot" => out.push('"'),
                "apos" => out.push('\''),
                _ if entity.starts_with("#x") || entity.starts_with("#X") => {
                    if let Ok(code) = u32::from_str_radix(&entity[2..], 16) {
                        if let Some(ch) = char::from_u32(code) {
                            out.push(ch);
                        }
                    }
                }
                _ if entity.starts_with('#') => {
                    if let Ok(code) = entity[1..].parse::<u32>() {
                        if let Some(ch) = char::from_u32(code) {
                            out.push(ch);
                        }
                    }
                }
                _ => {
                    out.push('&');
                    out.push_str(entity);
                    out.push(';');
                }
            }
            rest = &after[semi + 1..];
        } else {
            out.push('&');
            rest = after;
        }
    }
    out.push_str(rest);
    out
}

fn collapse_single_line(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut prev_ws = false;
    for ch in s.trim().chars() {
        if ch.is_whitespace() {
            if !prev_ws {
                out.push(' ');
                prev_ws = true;
            }
        } else {
            out.push(ch);
            prev_ws = false;
        }
    }
    out
}

/// Extracts `(title, body_preview)` from Windows Toast XML `<text>` elements.
pub fn parse_toast_xml(xml: &str) -> (String, String) {
    let mut texts: Vec<String> = Vec::with_capacity(3);
    let mut rest = xml;
    while let Some(pos) = rest.find("<text") {
        let after_tag = &rest[pos + 5..];
        // Ensure it's <text> or <text ...>, not <textbox>
        if let Some(next_ch) = after_tag.chars().next() {
            if next_ch != '>' && !next_ch.is_whitespace() && next_ch != '/' {
                rest = after_tag;
                continue;
            }
        }
        let Some(gt) = after_tag.find('>') else {
            break;
        };
        if gt > 0 && after_tag.as_bytes()[gt - 1] == b'/' {
            rest = &after_tag[gt + 1..];
            continue;
        }
        let content_start = &after_tag[gt + 1..];
        let Some(end) = content_start.find("</text>") else {
            break;
        };
        let raw_inner = &content_start[..end];
        let decoded = collapse_single_line(&unescape_xml(raw_inner));
        if !decoded.is_empty() {
            texts.push(decoded);
        }
        rest = &content_start[end + 7..];
    }

    let title = texts.first().cloned().unwrap_or_default();
    let preview = if texts.len() > 1 {
        texts[1..].join(" · ")
    } else {
        String::new()
    };
    (title, preview)
}

fn build_snapshot(
    rows: &[RawNotification],
    dismissed: &HashSet<i64>,
    now_ft: i64,
) -> NotificationsSnapshot {
    let mut items = Vec::with_capacity(MAX_VISIBLE);
    let mut unread_count = 0i32;

    for row in rows {
        if dismissed.contains(&row.id) {
            continue;
        }
        let (title, preview) = parse_toast_xml(&row.payload);
        if title.is_empty() && preview.is_empty() {
            continue;
        }
        unread_count += 1;
        if items.len() < MAX_VISIBLE {
            let app_name = friendly_app_name(&row.primary_id);
            let app_initial = app_name
                .chars()
                .next()
                .map(|c| c.to_uppercase().to_string())
                .unwrap_or_else(|| "?".to_string());
            let badge_rgb = app_badge_color(&app_name);
            items.push(NotificationEntry {
                id: row.id,
                app_name,
                app_initial,
                badge_rgb,
                title: if title.is_empty() {
                    preview.clone()
                } else {
                    title
                },
                preview: if preview.is_empty() {
                    String::new()
                } else {
                    preview
                },
                time_label: format_relative_filetime(row.arrival_ft, now_ft),
            });
        }
    }

    NotificationsSnapshot {
        items,
        unread_count,
    }
}

/// Spawns a zero-idle background worker that reads Windows 11 toast notifications
/// strictly read-only via `winsqlite3.dll` when `Home` (Tab 0) is open & expanded.
pub fn spawn_notifications_backend<F>(on_update: F) -> Sender<NotificationsCommand>
where
    F: Fn(NotificationsSnapshot) + Send + 'static,
{
    let (tx, rx) = mpsc::channel::<NotificationsCommand>();

    thread::spawn(move || {
        let mut active = false;
        let mut api: Option<WinSqliteApi> = None;
        let mut api_attempted = false;
        let mut dismissed: HashSet<i64> = HashSet::new();
        let mut last_rows: Vec<RawNotification> = Vec::new();
        let mut last_emitted: Option<Vec<(i64, String, String, String)>> = None;

        let emit_if_changed = |rows: &[RawNotification],
                               dismissed: &HashSet<i64>,
                               now_ft: i64,
                               last_emitted: &mut Option<Vec<(i64, String, String, String)>>,
                               force: bool| {
            let snap = build_snapshot(rows, dismissed, now_ft);
            let sig: Vec<(i64, String, String, String)> = snap
                .items
                .iter()
                .map(|i| {
                    (
                        i.id,
                        i.title.clone(),
                        i.preview.clone(),
                        i.time_label.clone(),
                    )
                })
                .collect();
            if force || last_emitted.as_ref() != Some(&sig) {
                *last_emitted = Some(sig);
                on_update(snap);
            }
        };

        let do_poll = |api: &mut Option<WinSqliteApi>,
                       api_attempted: &mut bool,
                       last_rows: &mut Vec<RawNotification>|
         -> i64 {
            if !*api_attempted {
                *api_attempted = true;
                *api = WinSqliteApi::load();
            }
            let now_ft = now_filetime_100ns();
            let (Some(sqlite), Some(db_path)) = (api.as_ref(), wpn_db_path()) else {
                return now_ft;
            };
            if !db_path.exists() {
                return now_ft;
            }
            let rows = sqlite
                .query_raw_toasts(&db_path, now_ft)
                .or_else(|| {
                    let snap_path = copy_wpn_snapshot(&db_path)?;
                    sqlite.query_raw_toasts(&snap_path, now_ft)
                });
            if let Some(r) = rows {
                *last_rows = r;
            }
            now_ft
        };

        loop {
            let cmd = if active {
                match rx.recv_timeout(POLL_INTERVAL) {
                    Ok(c) => Some(c),
                    Err(RecvTimeoutError::Timeout) => None,
                    Err(RecvTimeoutError::Disconnected) => break,
                }
            } else {
                match rx.recv() {
                    Ok(c) => Some(c),
                    Err(_) => break,
                }
            };

            let mut force_emit = false;
            match cmd {
                Some(NotificationsCommand::SetActive(next)) => {
                    if next == active {
                        continue;
                    }
                    active = next;
                    if !active {
                        continue;
                    }
                    force_emit = true;
                }
                Some(NotificationsCommand::ClearAll) => {
                    for row in &last_rows {
                        dismissed.insert(row.id);
                    }
                    let now_ft = now_filetime_100ns();
                    emit_if_changed(&last_rows, &dismissed, now_ft, &mut last_emitted, true);
                    continue;
                }
                Some(NotificationsCommand::Dismiss(id)) => {
                    dismissed.insert(id);
                    let now_ft = now_filetime_100ns();
                    emit_if_changed(&last_rows, &dismissed, now_ft, &mut last_emitted, true);
                    continue;
                }
                None => {}
            }

            if active || force_emit {
                let now_ft = do_poll(&mut api, &mut api_attempted, &mut last_rows);
                // Keep dismissed set compact by retaining only IDs still present in DB
                let live_ids: HashSet<i64> = last_rows.iter().map(|r| r.id).collect();
                dismissed.retain(|id| live_ids.contains(id));
                emit_if_changed(&last_rows, &dismissed, now_ft, &mut last_emitted, force_emit);
            }
        }
    });

    tx
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_toast_xml_and_unescapes_entities() {
        let xml = r#"<toast><visual><binding template="ToastGeneric"><text>Alex &amp; Sam</text><text>See you at &quot;5pm&quot; &lt;tomorrow&gt; &#39;sharp&#39;</text></binding></visual></toast>"#;
        let (title, body) = parse_toast_xml(xml);
        assert_eq!(title, "Alex & Sam");
        assert_eq!(body, "See you at \"5pm\" <tomorrow> 'sharp'");

        let empty = r#"<toast><visual><binding><text></text><text>Only body</text></binding></visual></toast>"#;
        let (t2, b2) = parse_toast_xml(empty);
        assert_eq!(t2, "Only body");
        assert_eq!(b2, "");
    }

    #[test]
    fn maps_friendly_app_names() {
        assert_eq!(friendly_app_name("5319275A.WhatsAppDesktop_cv1g1gvanyjgm!App"), "WhatsApp");
        assert_eq!(friendly_app_name("com.squirrel.Discord.Discord"), "Discord");
        assert_eq!(friendly_app_name("Microsoft.Windows.SecHealthUI_cw5n1h2txyewy!SecHealthUI"), "Security");
        assert_eq!(friendly_app_name("SpotifyAB.SpotifyMusic_zpdnekdrzrea0!Spotify"), "Spotify");
        assert_eq!(friendly_app_name("Vendor.MyCoolApp_abc123!App"), "MyCoolApp");
    }

    #[test]
    fn formats_relative_filetimes() {
        let now = 200_000_000_000_000_000_i64;
        assert_eq!(format_relative_filetime(now - 15 * TICKS_PER_SEC, now), "now");
        assert_eq!(format_relative_filetime(now - 5 * 60 * TICKS_PER_SEC, now), "5m");
        assert_eq!(format_relative_filetime(now - 3 * 3600 * TICKS_PER_SEC, now), "3h");
        assert_eq!(format_relative_filetime(now - 30 * 3600 * TICKS_PER_SEC, now), "Yesterday");
        assert_eq!(format_relative_filetime(now - 4 * 86_400 * TICKS_PER_SEC, now), "4d");
    }
}
