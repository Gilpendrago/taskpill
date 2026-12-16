use std::collections::HashMap;
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use image::imageops::FilterType;
use windows::Media::Control::{
    GlobalSystemMediaTransportControlsSession, GlobalSystemMediaTransportControlsSessionManager,
    GlobalSystemMediaTransportControlsSessionMediaProperties,
    GlobalSystemMediaTransportControlsSessionPlaybackStatus,
};
use windows::Storage::Streams::{DataReader, IRandomAccessStreamReference};
use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx, CoUninitialize};

/// Difference between Windows FILETIME epoch (1601-01-01) and Unix epoch (1970-01-01) in 100ns ticks.
const FILETIME_UNIX_DIFF_100NS: i64 = 116_444_736_000_000_000;
const TICKS_PER_SEC: i64 = 10_000_000;
const POLL_INTERVAL: Duration = Duration::from_millis(450);
const MAX_ARTWORK_DIM: u32 = 128;
const MAX_THUMBNAIL_BYTES: usize = 16 * 1024 * 1024;

#[derive(Debug, Clone, Copy)]
pub enum MediaCommand {
    TogglePlayPause,
    Previous,
    Next,
    Seek(i64),
    CycleSession,
}

#[derive(Clone)]
pub struct DecodedArtwork {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

pub struct MediaUpdate {
    pub has_session: bool,
    pub is_playing: bool,
    pub title: String,
    pub artist: String,
    pub source_label: String,
    pub session_index: usize,
    pub session_count: usize,
    pub start_100ns: i64,
    pub end_100ns: i64,
    pub position_100ns: i64,
    pub artwork_changed: bool,
    pub artwork: Option<DecodedArtwork>,
}

#[derive(Clone, PartialEq, Eq)]
struct SessionKey {
    aumid: String,
    occurrence: usize,
}

struct SessionEntry {
    key: SessionKey,
    session: GlobalSystemMediaTransportControlsSession,
    label: String,
    is_playing: bool,
}

struct ComGuard {
    initialized: bool,
}

impl ComGuard {
    fn new_mta() -> Self {
        let hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        Self {
            initialized: hr.is_ok(),
        }
    }
}

impl Drop for ComGuard {
    fn drop(&mut self) {
        if self.initialized {
            unsafe { CoUninitialize() };
        }
    }
}

fn now_filetime_100ns() -> i64 {
    match SystemTime::now().duration_since(UNIX_EPOCH) {
        Ok(d) => (d.as_nanos() / 100) as i64 + FILETIME_UNIX_DIFF_100NS,
        Err(_) => FILETIME_UNIX_DIFF_100NS,
    }
}

pub fn format_source_label(raw_aumid: &str) -> String {
    let trimmed = raw_aumid.trim();
    if trimmed.is_empty() {
        return "Media".to_string();
    }
    let lower = trimmed.to_ascii_lowercase();

    if lower.contains("spotify") {
        return "Spotify".to_string();
    }
    if lower.contains("firefox")
        || lower.contains("308046b0af4a39cb")
        || lower.contains("f0dc299d809b9700")
    {
        return "Firefox".to_string();
    }
    if lower.contains("chrome") {
        return "Chrome".to_string();
    }
    if lower.contains("msedge") || lower.contains("microsoftedge") {
        return "Edge".to_string();
    }
    if lower.contains("vlc") {
        return "VLC".to_string();
    }
    if lower.contains("brave") {
        return "Brave".to_string();
    }
    if lower.contains("opera") {
        return "Opera".to_string();
    }
    if lower.contains("vivaldi") {
        return "Vivaldi".to_string();
    }
    if lower.contains("thebrowsercompany.arc")
        || lower == "arc.exe"
        || lower.ends_with("\\arc.exe")
    {
        return "Arc".to_string();
    }
    if lower.contains("zen-browser") || lower == "zen.exe" || lower.ends_with("\\zen.exe") {
        return "Zen".to_string();
    }
    if lower.contains("applemusic") || lower.contains("itunes") {
        return "Apple Music".to_string();
    }
    if lower.contains("tidal") {
        return "Tidal".to_string();
    }
    if lower.contains("foobar2000") {
        return "foobar2000".to_string();
    }
    if lower.contains("musicbee") {
        return "MusicBee".to_string();
    }
    if lower.contains("zunemusic") || lower.contains("mediaplayer") {
        return "Media Player".to_string();
    }
    if lower.contains("potplayer") {
        return "PotPlayer".to_string();
    }
    if lower == "mpv.exe" || lower.ends_with("\\mpv.exe") || lower == "mpv" {
        return "mpv".to_string();
    }
    if lower.contains("discord") {
        return "Discord".to_string();
    }
    if lower.contains("telegram") {
        return "Telegram".to_string();
    }

    // Clean generic path / UWP AUMID fallback
    let file_part = trimmed.rsplit(['\\', '/']).next().unwrap_or(trimmed);
    let candidate = if let Some((pkg, entry)) = file_part.split_once('!') {
        let entry_lower = entry.to_ascii_lowercase();
        if !entry.is_empty()
            && entry_lower != "app"
            && entry_lower != "application"
            && entry_lower != "desktop"
        {
            entry
        } else {
            let before_hash = pkg.split('_').next().unwrap_or(pkg);
            before_hash.rsplit('.').next().unwrap_or(before_hash)
        }
    } else {
        file_part
    };

    let without_exe = if candidate.len() > 4 && candidate[candidate.len() - 4..].eq_ignore_ascii_case(".exe")
    {
        &candidate[..candidate.len() - 4]
    } else {
        candidate
    };

    let clean = without_exe.trim();
    if clean.is_empty() {
        return "Media".to_string();
    }

    let mut chars = clean.chars();
    match chars.next() {
        Some(first) => {
            let mut out = String::with_capacity(clean.len());
            out.extend(first.to_uppercase());
            out.push_str(chars.as_str());
            out
        }
        None => "Media".to_string(),
    }
}

fn read_thumbnail_bytes(thumb_ref: &IRandomAccessStreamReference) -> Option<Vec<u8>> {
    let stream = thumb_ref.OpenReadAsync().ok()?.join().ok()?;
    let size = stream.Size().ok()? as usize;
    if size == 0 || size > MAX_THUMBNAIL_BYTES {
        let _ = stream.Close();
        return None;
    }

    let input = stream.GetInputStreamAt(0).ok()?;
    let reader = DataReader::CreateDataReader(&input).ok()?;
    let loaded = reader.LoadAsync(size as u32).ok()?.join().ok()? as usize;
    if loaded == 0 {
        let _ = reader.Close();
        let _ = stream.Close();
        return None;
    }

    let mut bytes = vec![0u8; loaded];
    let read_ok = reader.ReadBytes(&mut bytes).is_ok();
    let _ = reader.Close();
    let _ = stream.Close();
    if read_ok { Some(bytes) } else { None }
}

fn decode_and_fit_artwork(bytes: Vec<u8>) -> Option<DecodedArtwork> {
    let img = image::load_from_memory(&bytes).ok();
    // Drop raw compressed thumbnail bytes immediately after decoding
    drop(bytes);
    let img = img?;

    let (w, h) = (img.width(), img.height());
    if w == 0 || h == 0 {
        return None;
    }

    // Center-crop rectangular thumbnails (e.g. 16:9 YouTube) to square
    let side = w.min(h);
    let cropped = if w != h {
        let x = (w - side) / 2;
        let y = (h - side) / 2;
        img.crop_imm(x, y, side, side)
    } else {
        img
    };

    // Downscale oversized covers to 128x128 max to keep RGBA & GPU texture memory minimal
    let fitted = if side > MAX_ARTWORK_DIM {
        cropped.resize_exact(MAX_ARTWORK_DIM, MAX_ARTWORK_DIM, FilterType::Triangle)
    } else {
        cropped
    };

    let rgba = fitted.to_rgba8();
    let (fw, fh) = rgba.dimensions();
    Some(DecodedArtwork {
        width: fw,
        height: fh,
        rgba: rgba.into_raw(),
    })
}

fn enumerate_sessions(
    manager: &GlobalSystemMediaTransportControlsSessionManager,
) -> Vec<SessionEntry> {
    let Ok(sessions) = manager.GetSessions() else {
        return Vec::new();
    };
    let Ok(count) = sessions.Size() else {
        return Vec::new();
    };

    let mut entries = Vec::with_capacity(count as usize);
    let mut seen_counts: HashMap<String, usize> = HashMap::new();

    for i in 0..count {
        let Ok(session) = sessions.GetAt(i) else {
            continue;
        };
        let status = session
            .GetPlaybackInfo()
            .and_then(|info| info.PlaybackStatus())
            .unwrap_or(GlobalSystemMediaTransportControlsSessionPlaybackStatus::Closed);

        if status == GlobalSystemMediaTransportControlsSessionPlaybackStatus::Closed
            || status == GlobalSystemMediaTransportControlsSessionPlaybackStatus::Opened
        {
            continue;
        }

        let is_playing = status == GlobalSystemMediaTransportControlsSessionPlaybackStatus::Playing;
        let aumid = session
            .SourceAppUserModelId()
            .map(|h| h.to_string())
            .unwrap_or_default();

        let occ = seen_counts.entry(aumid.clone()).or_insert(0);
        let key = SessionKey {
            aumid: aumid.clone(),
            occurrence: *occ,
        };
        *occ += 1;

        entries.push(SessionEntry {
            key,
            session,
            label: format_source_label(&aumid),
            is_playing,
        });
    }

    entries
}

fn select_session_index(
    manager: &GlobalSystemMediaTransportControlsSessionManager,
    entries: &[SessionEntry],
    state: &mut BackendState,
) -> Option<usize> {
    if entries.is_empty() {
        state.pinned_session = None;
        return None;
    }

    // 1. Keep user's manually selected session pinned while it still exists
    if let Some(pinned) = &state.pinned_session {
        if let Some(idx) = entries.iter().position(|e| &e.key == pinned) {
            return Some(idx);
        }
        state.pinned_session = None;
    }

    // 2. Prefer an actively playing session first
    if let Some(idx) = entries.iter().position(|e| e.is_playing) {
        return Some(idx);
    }

    // 3. Fall back to GetCurrentSession() if present in entries
    if let Ok(current) = manager.GetCurrentSession() {
        if let Ok(cur_id) = current.SourceAppUserModelId() {
            let cur_aumid = cur_id.to_string();
            if let Some(idx) = entries.iter().position(|e| e.key.aumid == cur_aumid) {
                return Some(idx);
            }
        }
    }

    // 4. First available session
    Some(0)
}

struct BackendState {
    pinned_session: Option<SessionKey>,
    cached_track_key: Option<(String, String, String)>, // (app_id, title, artist)
    artwork_done: bool,
    artwork_attempts: u8,
    last_sent_has_session: Option<bool>,
    last_sent_playing: bool,
    last_sent_title: String,
    last_sent_artist: String,
    last_sent_source: String,
    last_sent_session_index: usize,
    last_sent_session_count: usize,
    last_sent_start: i64,
    last_sent_end: i64,
    last_sent_pos: i64,
    last_sent_pos_at: Instant,
    // Fallback local timeline anchor for players that omit LastUpdatedTime
    fallback_anchor_key: Option<(String, String, String, i64, bool)>,
    fallback_anchor_time: Instant,
    // Suppresses pre-seek GSMTC snapshots briefly right after user scrubbing
    recent_seek: Option<(Instant, i64)>,
}

impl BackendState {
    fn new() -> Self {
        let now = Instant::now();
        Self {
            pinned_session: None,
            cached_track_key: None,
            artwork_done: false,
            artwork_attempts: 0,
            last_sent_has_session: None,
            last_sent_playing: false,
            last_sent_title: String::new(),
            last_sent_artist: String::new(),
            last_sent_source: String::new(),
            last_sent_session_index: 0,
            last_sent_session_count: 0,
            last_sent_start: 0,
            last_sent_end: 0,
            last_sent_pos: 0,
            last_sent_pos_at: now,
            fallback_anchor_key: None,
            fallback_anchor_time: now,
            recent_seek: None,
        }
    }
}

fn build_idle_update(state: &mut BackendState, now_inst: Instant) -> Option<MediaUpdate> {
    if state.last_sent_has_session == Some(false) {
        return None;
    }
    let had_artwork = state.cached_track_key.is_some();
    state.cached_track_key = None;
    state.artwork_done = false;
    state.artwork_attempts = 0;
    state.fallback_anchor_key = None;
    state.recent_seek = None;
    state.last_sent_has_session = Some(false);
    state.last_sent_playing = false;
    state.last_sent_title = "Nothing Playing".to_string();
    state.last_sent_artist = "Start Spotify or YouTube".to_string();
    state.last_sent_source = String::new();
    state.last_sent_session_index = 0;
    state.last_sent_session_count = 0;
    state.last_sent_start = 0;
    state.last_sent_end = 0;
    state.last_sent_pos = 0;
    state.last_sent_pos_at = now_inst;

    Some(MediaUpdate {
        has_session: false,
        is_playing: false,
        title: state.last_sent_title.clone(),
        artist: state.last_sent_artist.clone(),
        source_label: String::new(),
        session_index: 0,
        session_count: 0,
        start_100ns: 0,
        end_100ns: 0,
        position_100ns: 0,
        artwork_changed: had_artwork,
        artwork: None,
    })
}

fn execute_command(
    manager: &GlobalSystemMediaTransportControlsSessionManager,
    cmd: MediaCommand,
    state: &mut BackendState,
) {
    let entries = enumerate_sessions(manager);
    if entries.is_empty() {
        return;
    }

    match cmd {
        MediaCommand::CycleSession => {
            if entries.len() >= 2 {
                let cur_idx = select_session_index(manager, &entries, state).unwrap_or(0);
                let next_idx = (cur_idx + 1) % entries.len();
                state.pinned_session = Some(entries[next_idx].key.clone());
                state.recent_seek = None;
                state.fallback_anchor_key = None;
            }
        }
        MediaCommand::TogglePlayPause => {
            if let Some(idx) = select_session_index(manager, &entries, state) {
                if let Ok(op) = entries[idx].session.TryTogglePlayPauseAsync() {
                    let _ = op.join();
                }
            }
        }
        MediaCommand::Previous => {
            if let Some(idx) = select_session_index(manager, &entries, state) {
                if let Ok(op) = entries[idx].session.TrySkipPreviousAsync() {
                    let _ = op.join();
                }
            }
        }
        MediaCommand::Next => {
            if let Some(idx) = select_session_index(manager, &entries, state) {
                if let Ok(op) = entries[idx].session.TrySkipNextAsync() {
                    let _ = op.join();
                }
            }
        }
        MediaCommand::Seek(pos_100ns) => {
            if let Some(idx) = select_session_index(manager, &entries, state) {
                state.recent_seek = Some((Instant::now(), pos_100ns));
                if let Ok(op) = entries[idx].session.TryChangePlaybackPositionAsync(pos_100ns) {
                    let _ = op.join();
                }
            }
        }
    }
}

fn read_media_props(
    session: &GlobalSystemMediaTransportControlsSession,
) -> Option<GlobalSystemMediaTransportControlsSessionMediaProperties> {
    session
        .TryGetMediaPropertiesAsync()
        .ok()
        .and_then(|op| op.join().ok())
}

fn poll_and_build_update(
    manager: &GlobalSystemMediaTransportControlsSessionManager,
    state: &mut BackendState,
) -> Option<MediaUpdate> {
    let now_inst = Instant::now();
    let entries = enumerate_sessions(manager);
    let Some(selected_idx) = select_session_index(manager, &entries, state) else {
        return build_idle_update(state, now_inst);
    };

    let selected = &entries[selected_idx];
    let session = &selected.session;
    let is_playing = selected.is_playing;
    let app_id = selected.key.aumid.clone();
    let source_label = selected.label.clone();
    let session_count = entries.len();
    let session_index = selected_idx;

    let media_props = read_media_props(session);
    let (raw_title, raw_artist, raw_album_artist) = match &media_props {
        Some(props) => (
            props.Title().map(|s| s.to_string()).unwrap_or_default(),
            props.Artist().map(|s| s.to_string()).unwrap_or_default(),
            props.AlbumArtist().map(|s| s.to_string()).unwrap_or_default(),
        ),
        None => (String::new(), String::new(), String::new()),
    };

    let trimmed_title = raw_title.trim();
    let trimmed_artist = if !raw_artist.trim().is_empty() {
        raw_artist.trim()
    } else {
        raw_album_artist.trim()
    };

    // Treat an empty non-playing single session as idle
    if trimmed_title.is_empty() && trimmed_artist.is_empty() && !is_playing && session_count <= 1 {
        return build_idle_update(state, now_inst);
    }

    let title = if trimmed_title.is_empty() {
        "Unknown Track".to_string()
    } else {
        trimmed_title.to_string()
    };
    let artist = if trimmed_artist.is_empty() {
        "Unknown Artist".to_string()
    } else {
        trimmed_artist.to_string()
    };

    // Timeline computation
    let (start_100ns, end_100ns, raw_pos_100ns, last_updated_100ns) =
        match session.GetTimelineProperties() {
            Ok(tl) => (
                tl.StartTime().map(|t| t.Duration).unwrap_or(0),
                tl.EndTime().map(|t| t.Duration).unwrap_or(0),
                tl.Position().map(|t| t.Duration).unwrap_or(0),
                tl.LastUpdatedTime().map(|d| d.UniversalTime).unwrap_or(0),
            ),
            Err(_) => (0, 0, 0, 0),
        };

    let track_key = (app_id.clone(), title.clone(), artist.clone());
    let fallback_key = (
        app_id.clone(),
        title.clone(),
        artist.clone(),
        raw_pos_100ns,
        is_playing,
    );
    if state.fallback_anchor_key.as_ref() != Some(&fallback_key) {
        state.fallback_anchor_key = Some(fallback_key);
        state.fallback_anchor_time = now_inst;
    }

    let mut pos_100ns = if is_playing {
        if last_updated_100ns > 0 {
            let delta = (now_filetime_100ns() - last_updated_100ns).max(0);
            if delta < 86_400 * TICKS_PER_SEC {
                raw_pos_100ns.saturating_add(delta)
            } else {
                raw_pos_100ns
            }
        } else {
            let elapsed_ticks = (now_inst - state.fallback_anchor_time).as_nanos() as i64 / 100;
            raw_pos_100ns.saturating_add(elapsed_ticks)
        }
    } else {
        raw_pos_100ns
    };

    if end_100ns > start_100ns {
        pos_100ns = pos_100ns.clamp(start_100ns, end_100ns);
    } else if pos_100ns < start_100ns {
        pos_100ns = start_100ns;
    }

    // Hold recent user scrub target briefly until GSMTC reflects the seek
    if let Some((seek_at, seek_target)) = state.recent_seek {
        if now_inst.duration_since(seek_at) < Duration::from_millis(800) {
            if (pos_100ns - seek_target).abs() > 2 * TICKS_PER_SEC {
                let extra = if is_playing {
                    (now_inst - seek_at).as_nanos() as i64 / 100
                } else {
                    0
                };
                pos_100ns = if end_100ns > start_100ns {
                    (seek_target + extra).clamp(start_100ns, end_100ns)
                } else {
                    seek_target + extra
                };
            } else {
                state.recent_seek = None;
            }
        } else {
            state.recent_seek = None;
        }
    }

    // Strict artwork caching: decode ONLY when active (app_id, title, artist) changes
    let mut artwork_changed = false;
    let mut artwork_payload = None;

    if state.cached_track_key.as_ref() != Some(&track_key) {
        state.cached_track_key = Some(track_key);
        state.artwork_done = false;
        state.artwork_attempts = 0;
        artwork_changed = true;
    }

    if !state.artwork_done && state.artwork_attempts < 5 {
        state.artwork_attempts += 1;
        if let Some(props) = &media_props {
            if let Ok(thumb_ref) = props.Thumbnail() {
                if let Some(bytes) = read_thumbnail_bytes(&thumb_ref) {
                    if let Some(decoded) = decode_and_fit_artwork(bytes) {
                        state.artwork_done = true;
                        artwork_changed = true;
                        artwork_payload = Some(decoded);
                    }
                }
            }
        }
    }

    let expected_elapsed = if state.last_sent_playing {
        let dt = (now_inst - state.last_sent_pos_at).as_nanos() as i64 / 100;
        state.last_sent_pos.saturating_add(dt)
    } else {
        state.last_sent_pos
    };

    let timeline_jumped = (pos_100ns - expected_elapsed).abs() >= TICKS_PER_SEC;
    let metadata_changed = state.last_sent_has_session != Some(true)
        || state.last_sent_playing != is_playing
        || state.last_sent_title != title
        || state.last_sent_artist != artist
        || state.last_sent_source != source_label
        || state.last_sent_session_index != session_index
        || state.last_sent_session_count != session_count
        || state.last_sent_start != start_100ns
        || state.last_sent_end != end_100ns;

    if !metadata_changed && !artwork_changed && !timeline_jumped {
        return None;
    }

    state.last_sent_has_session = Some(true);
    state.last_sent_playing = is_playing;
    state.last_sent_title = title.clone();
    state.last_sent_artist = artist.clone();
    state.last_sent_source = source_label.clone();
    state.last_sent_session_index = session_index;
    state.last_sent_session_count = session_count;
    state.last_sent_start = start_100ns;
    state.last_sent_end = end_100ns;
    state.last_sent_pos = pos_100ns;
    state.last_sent_pos_at = now_inst;

    Some(MediaUpdate {
        has_session: true,
        is_playing,
        title,
        artist,
        source_label,
        session_index,
        session_count,
        start_100ns,
        end_100ns,
        position_100ns: pos_100ns,
        artwork_changed,
        artwork: artwork_payload,
    })
}

pub fn spawn_media_backend<F>(on_update: F) -> Sender<MediaCommand>
where
    F: Fn(MediaUpdate) + Send + 'static,
{
    let (cmd_tx, cmd_rx): (Sender<MediaCommand>, Receiver<MediaCommand>) = mpsc::channel();

    std::thread::Builder::new()
        .name("notchrs-gsmtc".to_string())
        .spawn(move || {
            let _com = ComGuard::new_mta();
            let mut state = BackendState::new();

            let manager = loop {
                match GlobalSystemMediaTransportControlsSessionManager::RequestAsync()
                    .and_then(|op| op.join())
                {
                    Ok(mgr) => break mgr,
                    Err(_) => {
                        // Drain/exit cleanly if UI channel closed while waiting for WinRT
                        match cmd_rx.recv_timeout(Duration::from_millis(500)) {
                            Err(mpsc::RecvTimeoutError::Disconnected) => return,
                            _ => continue,
                        }
                    }
                }
            };

            if let Some(update) = poll_and_build_update(&manager, &mut state) {
                on_update(update);
            }

            loop {
                match cmd_rx.recv_timeout(POLL_INTERVAL) {
                    Ok(first_cmd) => {
                        let mut pending_seek = None;
                        let mut handle_cmd = |c: MediaCommand| match c {
                            MediaCommand::Seek(pos) => pending_seek = Some(pos),
                            other => execute_command(&manager, other, &mut state),
                        };
                        handle_cmd(first_cmd);
                        while let Ok(next_cmd) = cmd_rx.try_recv() {
                            handle_cmd(next_cmd);
                        }
                        if let Some(pos) = pending_seek {
                            execute_command(&manager, MediaCommand::Seek(pos), &mut state);
                        }
                        if let Some(update) = poll_and_build_update(&manager, &mut state) {
                            on_update(update);
                        }
                    }
                    Err(mpsc::RecvTimeoutError::Timeout) => {
                        if let Some(update) = poll_and_build_update(&manager, &mut state) {
                            on_update(update);
                        }
                    }
                    Err(mpsc::RecvTimeoutError::Disconnected) => break,
                }
            }
        })
        .expect("failed to spawn GSMTC media thread");

    cmd_tx
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{ImageFormat, RgbaImage};
    use std::io::Cursor;

    fn encode_png(w: u32, h: u32) -> Vec<u8> {
        let img = RgbaImage::from_fn(w, h, |x, y| {
            image::Rgba([(x % 255) as u8, (y % 255) as u8, 180, 255])
        });
        let mut out = Vec::new();
        img.write_to(&mut Cursor::new(&mut out), ImageFormat::Png)
            .expect("encode png");
        out
    }

    #[test]
    fn artwork_crops_and_downscales_oversized_rectangular_image() {
        let png = encode_png(640, 360);
        let decoded = decode_and_fit_artwork(png).expect("should decode");
        assert_eq!(decoded.width, MAX_ARTWORK_DIM);
        assert_eq!(decoded.height, MAX_ARTWORK_DIM);
        assert_eq!(decoded.rgba.len(), (MAX_ARTWORK_DIM * MAX_ARTWORK_DIM * 4) as usize);
    }

    #[test]
    fn artwork_preserves_small_square_image() {
        let png = encode_png(96, 96);
        let decoded = decode_and_fit_artwork(png).expect("should decode");
        assert_eq!(decoded.width, 96);
        assert_eq!(decoded.height, 96);
        assert_eq!(decoded.rgba.len(), 96 * 96 * 4);
    }

    #[test]
    fn artwork_rejects_empty_or_invalid_bytes() {
        assert!(decode_and_fit_artwork(Vec::new()).is_none());
        assert!(decode_and_fit_artwork(b"not an image".to_vec()).is_none());
    }

    #[test]
    fn source_label_maps_common_aumids() {
        assert_eq!(
            format_source_label("SpotifyAB.SpotifyMusic_zpdnekdrzrea0!Spotify"),
            "Spotify"
        );
        assert_eq!(format_source_label("308046B0AF4A39CB"), "Firefox");
        assert_eq!(format_source_label("chrome.exe"), "Chrome");
        assert_eq!(format_source_label("MSEdge"), "Edge");
        assert_eq!(format_source_label("vlc.exe"), "VLC");
    }

    #[test]
    fn gsmtc_manager_connects_and_polls_without_error() {
        let _com = ComGuard::new_mta();
        let manager = GlobalSystemMediaTransportControlsSessionManager::RequestAsync()
            .expect("RequestAsync")
            .join()
            .expect("join manager");
        let mut state = BackendState::new();
        let update = poll_and_build_update(&manager, &mut state);
        assert!(update.is_some());
    }
}
