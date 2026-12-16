use std::sync::mpsc::{self, Receiver, Sender};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use image::imageops::FilterType;
use windows::Media::Control::{
    GlobalSystemMediaTransportControlsSession, GlobalSystemMediaTransportControlsSessionManager,
    GlobalSystemMediaTransportControlsSessionPlaybackStatus,
};
use windows::Storage::Streams::{DataReader, IRandomAccessStreamReference};
use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx, CoUninitialize};

/// Difference between Windows FILETIME epoch (1601-01-01) and Unix epoch (1970-01-01) in 100ns ticks.
const FILETIME_UNIX_DIFF_100NS: i64 = 116_444_736_000_000_000;
const TICKS_PER_SEC: i64 = 10_000_000;
const POLL_INTERVAL: Duration = Duration::from_millis(450);
const MAX_ARTWORK_DIM: u32 = 256;
const MAX_THUMBNAIL_BYTES: usize = 16 * 1024 * 1024;

#[derive(Debug, Clone, Copy)]
pub enum MediaCommand {
    TogglePlayPause,
    Previous,
    Next,
    Seek(i64),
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
    pub start_100ns: i64,
    pub end_100ns: i64,
    pub position_100ns: i64,
    pub artwork_changed: bool,
    pub artwork: Option<DecodedArtwork>,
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

fn read_thumbnail_bytes(thumb_ref: &IRandomAccessStreamReference) -> Option<Vec<u8>> {
    let stream = thumb_ref.OpenReadAsync().ok()?.join().ok()?;
    let size = stream.Size().ok()? as usize;
    if size == 0 || size > MAX_THUMBNAIL_BYTES {
        return None;
    }

    let input = stream.GetInputStreamAt(0).ok()?;
    let reader = DataReader::CreateDataReader(&input).ok()?;
    let loaded = reader.LoadAsync(size as u32).ok()?.join().ok()? as usize;
    if loaded == 0 {
        return None;
    }

    let mut bytes = vec![0u8; loaded];
    reader.ReadBytes(&mut bytes).ok()?;
    let _ = reader.Close();
    let _ = stream.Close();
    Some(bytes)
}

fn decode_and_fit_artwork(bytes: &[u8]) -> Option<DecodedArtwork> {
    let img = image::load_from_memory(bytes).ok()?;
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

    // Downscale oversized covers to keep memory footprint minimal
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

fn pick_active_session(
    manager: &GlobalSystemMediaTransportControlsSessionManager,
) -> Option<GlobalSystemMediaTransportControlsSession> {
    if let Ok(session) = manager.GetCurrentSession() {
        return Some(session);
    }
    let sessions = manager.GetSessions().ok()?;
    let count = sessions.Size().ok()?;
    for i in 0..count {
        if let Ok(s) = sessions.GetAt(i) {
            if let Ok(info) = s.GetPlaybackInfo() {
                if let Ok(status) = info.PlaybackStatus() {
                    if status == GlobalSystemMediaTransportControlsSessionPlaybackStatus::Playing
                        || status
                            == GlobalSystemMediaTransportControlsSessionPlaybackStatus::Paused
                    {
                        return Some(s);
                    }
                }
            }
        }
    }
    None
}

struct BackendState {
    cached_track_key: Option<(String, String)>,
    artwork_done: bool,
    artwork_attempts: u8,
    last_sent_has_session: Option<bool>,
    last_sent_playing: bool,
    last_sent_title: String,
    last_sent_artist: String,
    last_sent_start: i64,
    last_sent_end: i64,
    last_sent_pos: i64,
    last_sent_pos_at: Instant,
    // Fallback local timeline anchor for players that omit LastUpdatedTime
    fallback_anchor_key: Option<(String, String, i64, bool)>,
    fallback_anchor_time: Instant,
    // Suppresses pre-seek GSMTC snapshots briefly right after user scrubbing
    recent_seek: Option<(Instant, i64)>,
}

impl BackendState {
    fn new() -> Self {
        let now = Instant::now();
        Self {
            cached_track_key: None,
            artwork_done: false,
            artwork_attempts: 0,
            last_sent_has_session: None,
            last_sent_playing: false,
            last_sent_title: String::new(),
            last_sent_artist: String::new(),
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

fn execute_command(
    manager: &GlobalSystemMediaTransportControlsSessionManager,
    cmd: MediaCommand,
    state: &mut BackendState,
) {
    let Some(session) = pick_active_session(manager) else {
        return;
    };
    match cmd {
        MediaCommand::TogglePlayPause => {
            if let Ok(op) = session.TryTogglePlayPauseAsync() {
                let _ = op.join();
            }
        }
        MediaCommand::Previous => {
            if let Ok(op) = session.TrySkipPreviousAsync() {
                let _ = op.join();
            }
        }
        MediaCommand::Next => {
            if let Ok(op) = session.TrySkipNextAsync() {
                let _ = op.join();
            }
        }
        MediaCommand::Seek(pos_100ns) => {
            state.recent_seek = Some((Instant::now(), pos_100ns));
            if let Ok(op) = session.TryChangePlaybackPositionAsync(pos_100ns) {
                let _ = op.join();
            }
        }
    }
}

fn poll_and_build_update(
    manager: &GlobalSystemMediaTransportControlsSessionManager,
    state: &mut BackendState,
) -> Option<MediaUpdate> {
    let session = pick_active_session(manager);
    let now_inst = Instant::now();

    let Some(session) = session else {
        let changed = state.last_sent_has_session != Some(false);
        if !changed {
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
        state.last_sent_start = 0;
        state.last_sent_end = 0;
        state.last_sent_pos = 0;
        state.last_sent_pos_at = now_inst;

        return Some(MediaUpdate {
            has_session: false,
            is_playing: false,
            title: state.last_sent_title.clone(),
            artist: state.last_sent_artist.clone(),
            start_100ns: 0,
            end_100ns: 0,
            position_100ns: 0,
            artwork_changed: had_artwork,
            artwork: None,
        });
    };

    let status = session
        .GetPlaybackInfo()
        .and_then(|info| info.PlaybackStatus())
        .unwrap_or(GlobalSystemMediaTransportControlsSessionPlaybackStatus::Closed);
    let is_playing = status == GlobalSystemMediaTransportControlsSessionPlaybackStatus::Playing;

    let media_props = session
        .TryGetMediaPropertiesAsync()
        .ok()
        .and_then(|op| op.join().ok());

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

    // Treat an empty non-playing session (e.g. closing tab/player) as idle
    if trimmed_title.is_empty() && trimmed_artist.is_empty() && !is_playing {
        let changed = state.last_sent_has_session != Some(false);
        if !changed {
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
        state.last_sent_start = 0;
        state.last_sent_end = 0;
        state.last_sent_pos = 0;
        state.last_sent_pos_at = now_inst;

        return Some(MediaUpdate {
            has_session: false,
            is_playing: false,
            title: state.last_sent_title.clone(),
            artist: state.last_sent_artist.clone(),
            start_100ns: 0,
            end_100ns: 0,
            position_100ns: 0,
            artwork_changed: had_artwork,
            artwork: None,
        });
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

    let track_key = (title.clone(), artist.clone());
    let fallback_key = (title.clone(), artist.clone(), raw_pos_100ns, is_playing);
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

    // Artwork caching: only read & decode when track title/artist changes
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
                    if let Some(decoded) = decode_and_fit_artwork(&bytes) {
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
        || state.last_sent_start != start_100ns
        || state.last_sent_end != end_100ns;

    if !metadata_changed && !artwork_changed && !timeline_jumped {
        return None;
    }

    state.last_sent_has_session = Some(true);
    state.last_sent_playing = is_playing;
    state.last_sent_title = title.clone();
    state.last_sent_artist = artist.clone();
    state.last_sent_start = start_100ns;
    state.last_sent_end = end_100ns;
    state.last_sent_pos = pos_100ns;
    state.last_sent_pos_at = now_inst;

    Some(MediaUpdate {
        has_session: true,
        is_playing,
        title,
        artist,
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
        let decoded = decode_and_fit_artwork(&png).expect("should decode");
        assert_eq!(decoded.width, MAX_ARTWORK_DIM);
        assert_eq!(decoded.height, MAX_ARTWORK_DIM);
        assert_eq!(decoded.rgba.len(), (MAX_ARTWORK_DIM * MAX_ARTWORK_DIM * 4) as usize);
    }

    #[test]
    fn artwork_preserves_small_square_image() {
        let png = encode_png(96, 96);
        let decoded = decode_and_fit_artwork(&png).expect("should decode");
        assert_eq!(decoded.width, 96);
        assert_eq!(decoded.height, 96);
        assert_eq!(decoded.rgba.len(), 96 * 96 * 4);
    }

    #[test]
    fn artwork_rejects_empty_or_invalid_bytes() {
        assert!(decode_and_fit_artwork(&[]).is_none());
        assert!(decode_and_fit_artwork(b"not an image").is_none());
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
