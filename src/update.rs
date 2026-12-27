use std::cmp::Ordering;
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::thread;
use std::time::Duration;

use crate::weather::WinHttpApi;

const GITHUB_API_HOST: &str = "api.github.com";
const GITHUB_RELEASES_PATH: &str = "/repos/Gilpendrago/taskpill/releases/latest";
const DEFAULT_RELEASES_URL: &str = "https://github.com/Gilpendrago/taskpill/releases/latest";
const MAX_RELEASE_RESPONSE_BYTES: usize = 256 * 1024;
const STARTUP_CHECK_DELAY: Duration = Duration::from_secs(10);

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum UpdateState {
    Idle,
    Checking,
    UpToDate,
    Available {
        version: String,
        html_url: String,
    },
    Offline,
}

impl UpdateState {
    pub fn status_text(&self) -> String {
        match self {
            Self::Idle => "Not checked yet".to_string(),
            Self::Checking => "Checking...".to_string(),
            Self::UpToDate => "Up to date".to_string(),
            Self::Available { version, .. } => format!("Update available: {version}"),
            Self::Offline => "Offline / couldn't check".to_string(),
        }
    }

    /// Kind mapping for Slint UI coloring:
    /// `0` = muted/idle/checking, `1` = up to date (green), `2` = update available (accent), `3` = offline (amber/muted).
    pub fn status_kind(&self) -> i32 {
        match self {
            Self::Idle | Self::Checking => 0,
            Self::UpToDate => 1,
            Self::Available { .. } => 2,
            Self::Offline => 3,
        }
    }

    pub fn is_available(&self) -> bool {
        matches!(self, Self::Available { .. })
    }

    pub fn is_checking(&self) -> bool {
        matches!(self, Self::Checking)
    }

    pub fn download_url(&self) -> Option<&str> {
        match self {
            Self::Available { html_url, .. } => Some(html_url.as_str()),
            _ => None,
        }
    }
}

pub enum UpdateCommand {
    CheckNow,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReleaseInfo {
    pub tag_name: String,
    pub html_url: String,
    pub is_prerelease: bool,
    pub is_draft: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SemVer {
    pub major: u64,
    pub minor: u64,
    pub patch: u64,
    pub is_prerelease: bool,
}

impl Ord for SemVer {
    fn cmp(&self, other: &Self) -> Ordering {
        (self.major, self.minor, self.patch)
            .cmp(&(other.major, other.minor, other.patch))
            .then_with(|| (!self.is_prerelease).cmp(&(!other.is_prerelease)))
    }
}

impl PartialOrd for SemVer {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

/// Parses a semantic version tag such as `"1.0.3"`, `"v1.0.3"`, `"V1.1.0"`, or `"v1.0.4-beta.1"`.
/// Build metadata (`+...`) is ignored. Rejects malformed tags cleanly by returning `None`.
pub fn parse_semver(raw: &str) -> Option<SemVer> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let without_v = trimmed
        .strip_prefix('v')
        .or_else(|| trimmed.strip_prefix('V'))
        .unwrap_or(trimmed);
    let without_build = without_v.split_once('+').map(|(a, _)| a).unwrap_or(without_v);
    let (core, is_prerelease) = match without_build.split_once('-') {
        Some((c, pre)) => {
            if pre.trim().is_empty() {
                return None;
            }
            (c, true)
        }
        None => (without_build, false),
    };

    let mut parts = core.split('.');
    let major = parse_numeric_part(parts.next()?)?;
    let minor = parse_numeric_part(parts.next()?)?;
    let patch = parse_numeric_part(parts.next()?)?;
    if parts.next().is_some() {
        return None;
    }

    Some(SemVer {
        major,
        minor,
        patch,
        is_prerelease,
    })
}

fn parse_numeric_part(part: &str) -> Option<u64> {
    if part.is_empty() || !part.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    part.parse::<u64>().ok()
}

#[cfg(test)]
pub fn compare_semver(a: &str, b: &str) -> Option<Ordering> {
    let va = parse_semver(a)?;
    let vb = parse_semver(b)?;
    Some(va.cmp(&vb))
}

/// Returns `true` only when `latest_tag` is a valid non-prerelease semver strictly newer than `current`.
pub fn is_newer_release(current: &str, latest_tag: &str) -> bool {
    let Some(cur) = parse_semver(current) else {
        return false;
    };
    let Some(latest) = parse_semver(latest_tag) else {
        return false;
    };
    if latest.is_prerelease {
        return false;
    }
    latest > cur
}

pub fn format_display_version(tag: &str) -> String {
    let t = tag.trim();
    if t.starts_with('v') {
        t.to_string()
    } else if let Some(rest) = t.strip_prefix('V') {
        format!("v{rest}")
    } else {
        format!("v{t}")
    }
}

/// Parses strictly TOP-LEVEL keys from a GitHub Release JSON object so nested fields
/// (such as `author.html_url` or `assets[*].name`) are never mistaken for the release's own fields.
pub fn parse_release_json(json: &str) -> Option<ReleaseInfo> {
    let bytes = json.as_bytes();
    let mut i = skip_ws(bytes, 0);
    if bytes.get(i) != Some(&b'{') {
        return None;
    }
    i += 1;

    let mut tag_name: Option<String> = None;
    let mut html_url: Option<String> = None;
    let mut is_prerelease = false;
    let mut is_draft = false;

    loop {
        i = skip_ws(bytes, i);
        if bytes.get(i) == Some(&b'}') {
            break;
        }
        let (key, next_i) = parse_json_string(bytes, i)?;
        i = skip_ws(bytes, next_i);
        if bytes.get(i) != Some(&b':') {
            return None;
        }
        i = skip_ws(bytes, i + 1);

        match key.as_str() {
            "tag_name" => {
                if bytes[i..].starts_with(b"null") {
                    i += 4;
                } else {
                    let (val, ni) = parse_json_string(bytes, i)?;
                    tag_name = Some(val);
                    i = ni;
                }
            }
            "html_url" => {
                if bytes[i..].starts_with(b"null") {
                    i += 4;
                } else {
                    let (val, ni) = parse_json_string(bytes, i)?;
                    html_url = Some(val);
                    i = ni;
                }
            }
            "prerelease" => {
                let (val, ni) = parse_json_bool(bytes, i)?;
                is_prerelease = val;
                i = ni;
            }
            "draft" => {
                let (val, ni) = parse_json_bool(bytes, i)?;
                is_draft = val;
                i = ni;
            }
            _ => {
                i = skip_json_value(bytes, i)?;
            }
        }

        i = skip_ws(bytes, i);
        match bytes.get(i) {
            Some(b',') => i += 1,
            Some(b'}') => break,
            _ => return None,
        }
    }

    let tag = tag_name?.trim().to_string();
    if tag.is_empty() {
        return None;
    }
    let url = html_url
        .map(|s| s.trim().to_string())
        .filter(|s| s.starts_with("https://github.com/"))
        .unwrap_or_else(|| DEFAULT_RELEASES_URL.to_string());

    Some(ReleaseInfo {
        tag_name: tag,
        html_url: url,
        is_prerelease,
        is_draft,
    })
}

fn evaluate_release(current_version: &str, release: &ReleaseInfo) -> UpdateState {
    if release.is_draft || release.is_prerelease {
        return UpdateState::UpToDate;
    }
    if parse_semver(&release.tag_name).is_none() {
        return UpdateState::Offline;
    }
    if is_newer_release(current_version, &release.tag_name) {
        UpdateState::Available {
            version: format_display_version(&release.tag_name),
            html_url: release.html_url.clone(),
        }
    } else {
        UpdateState::UpToDate
    }
}

fn check_latest_release(current_version: &str) -> UpdateState {
    let Some(api) = WinHttpApi::load() else {
        return UpdateState::Offline;
    };
    let ua = format!("Taskpill/{current_version}");
    let Some((status, body)) = api.https_get_raw(
        GITHUB_API_HOST,
        GITHUB_RELEASES_PATH,
        &ua,
        Some("Accept: application/vnd.github+json\r\n"),
        MAX_RELEASE_RESPONSE_BYTES,
    ) else {
        return UpdateState::Offline;
    };
    if !(200..300).contains(&status) {
        return UpdateState::Offline;
    }
    let Some(info) = parse_release_json(&body) else {
        return UpdateState::Offline;
    };
    evaluate_release(current_version, &info)
}

pub fn spawn_update_checker<F>(on_update: F) -> Sender<UpdateCommand>
where
    F: Fn(UpdateState) + Send + 'static,
{
    let (tx, rx) = mpsc::channel::<UpdateCommand>();
    let current_version = env!("CARGO_PKG_VERSION").to_string();

    thread::spawn(move || {
        // Wait ~10s at startup before the single automatic background check
        match rx.recv_timeout(STARTUP_CHECK_DELAY) {
            Ok(UpdateCommand::CheckNow) | Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => return,
        }

        loop {
            while rx.try_recv().is_ok() {}
            on_update(UpdateState::Checking);
            let result = check_latest_release(&current_version);
            on_update(result);

            match rx.recv() {
                Ok(UpdateCommand::CheckNow) => {}
                Err(_) => break,
            }
        }
    });

    tx
}

// =========================================================================
// Minimal strict top-level JSON helpers (zero extra crate dependencies)
// =========================================================================

fn skip_ws(bytes: &[u8], mut i: usize) -> usize {
    while i < bytes.len() && matches!(bytes[i], b' ' | b'\t' | b'\r' | b'\n') {
        i += 1;
    }
    i
}

fn parse_json_bool(bytes: &[u8], i: usize) -> Option<(bool, usize)> {
    if bytes[i..].starts_with(b"true") {
        Some((true, i + 4))
    } else if bytes[i..].starts_with(b"false") {
        Some((false, i + 5))
    } else {
        None
    }
}

fn parse_json_string(bytes: &[u8], start: usize) -> Option<(String, usize)> {
    if bytes.get(start) != Some(&b'"') {
        return None;
    }
    let mut out = String::new();
    let mut i = start + 1;
    while i < bytes.len() {
        let b = bytes[i];
        i += 1;
        match b {
            b'"' => return Some((out, i)),
            b'\\' => {
                let esc = *bytes.get(i)?;
                i += 1;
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

fn skip_json_value(bytes: &[u8], start: usize) -> Option<usize> {
    let i = skip_ws(bytes, start);
    match *bytes.get(i)? {
        b'"' => {
            let (_, ni) = parse_json_string(bytes, i)?;
            Some(ni)
        }
        b'{' => {
            let mut j = skip_ws(bytes, i + 1);
            if bytes.get(j) == Some(&b'}') {
                return Some(j + 1);
            }
            loop {
                j = skip_ws(bytes, j);
                let (_, ni) = parse_json_string(bytes, j)?;
                j = skip_ws(bytes, ni);
                if bytes.get(j) != Some(&b':') {
                    return None;
                }
                j = skip_json_value(bytes, j + 1)?;
                j = skip_ws(bytes, j);
                match bytes.get(j) {
                    Some(b',') => j += 1,
                    Some(b'}') => return Some(j + 1),
                    _ => return None,
                }
            }
        }
        b'[' => {
            let mut j = skip_ws(bytes, i + 1);
            if bytes.get(j) == Some(&b']') {
                return Some(j + 1);
            }
            loop {
                j = skip_json_value(bytes, j)?;
                j = skip_ws(bytes, j);
                match bytes.get(j) {
                    Some(b',') => j += 1,
                    Some(b']') => return Some(j + 1),
                    _ => return None,
                }
            }
        }
        b't' if bytes[i..].starts_with(b"true") => Some(i + 4),
        b'f' if bytes[i..].starts_with(b"false") => Some(i + 5),
        b'n' if bytes[i..].starts_with(b"null") => Some(i + 4),
        b'-' | b'0'..=b'9' => {
            let mut j = i;
            if bytes[j] == b'-' {
                j += 1;
            }
            let digits_start = j;
            while j < bytes.len() && bytes[j].is_ascii_digit() {
                j += 1;
            }
            if j == digits_start {
                return None;
            }
            if bytes.get(j) == Some(&b'.') {
                j += 1;
                let frac_start = j;
                while j < bytes.len() && bytes[j].is_ascii_digit() {
                    j += 1;
                }
                if j == frac_start {
                    return None;
                }
            }
            if matches!(bytes.get(j), Some(b'e' | b'E')) {
                j += 1;
                if matches!(bytes.get(j), Some(b'+' | b'-')) {
                    j += 1;
                }
                let exp_start = j;
                while j < bytes.len() && bytes[j].is_ascii_digit() {
                    j += 1;
                }
                if j == exp_start {
                    return None;
                }
            }
            Some(j)
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn semver_ordering_basic_and_numeric() {
        assert_eq!(compare_semver("1.0.2", "1.0.3"), Some(Ordering::Less));
        assert_eq!(compare_semver("v1.0.3", "1.0.3"), Some(Ordering::Equal));
        assert_eq!(compare_semver("V1.0.3", "v1.0.3"), Some(Ordering::Equal));
        assert_eq!(compare_semver("v1.1.0", "1.0.3"), Some(Ordering::Greater));
        assert_eq!(compare_semver("v1.10.0", "v1.2.0"), Some(Ordering::Greater));
        assert_eq!(compare_semver("2.0.0", "1.99.99"), Some(Ordering::Greater));
    }

    #[test]
    fn semver_prerelease_and_malformed_safe() {
        // Pre-release compares lower than final release with same core version
        assert_eq!(
            compare_semver("1.0.3-beta.1", "1.0.3"),
            Some(Ordering::Less)
        );
        assert_eq!(
            compare_semver("v1.0.3+build.42", "1.0.3"),
            Some(Ordering::Equal)
        );
        assert!(!is_newer_release("1.0.3", "v1.0.4-beta.1"));
        assert!(is_newer_release("1.0.3", "v1.0.4"));
        assert!(!is_newer_release("1.0.3", "v1.0.3"));
        assert!(!is_newer_release("1.0.3", "1.0.2"));

        // Malformed tags return None and never trigger updates
        for bad in ["", "v", "nightly", "1.0", "1.0.3.4", "1.0.x", "1.0.3-", "v-1.0.0"] {
            assert_eq!(parse_semver(bad), None, "expected None for {bad:?}");
            assert!(!is_newer_release("1.0.3", bad), "should not update on {bad:?}");
        }
    }

    #[test]
    fn parses_top_level_github_release_fields_only() {
        let json = r#"{
            "author": {
                "login": "Gilpendrago",
                "html_url": "https://github.com/Gilpendrago"
            },
            "assets": [{"name": "Taskpill.exe", "html_url": "https://example.com/bad"}],
            "tag_name": "v1.0.4",
            "html_url": "https://github.com/Gilpendrago/taskpill/releases/tag/v1.0.4",
            "prerelease": false,
            "draft": false
        }"#;
        let info = parse_release_json(json).expect("valid release json");
        assert_eq!(info.tag_name, "v1.0.4");
        assert_eq!(
            info.html_url,
            "https://github.com/Gilpendrago/taskpill/releases/tag/v1.0.4"
        );
        assert!(!info.is_prerelease);
        assert!(!info.is_draft);
        assert_eq!(
            evaluate_release("1.0.3", &info),
            UpdateState::Available {
                version: "v1.0.4".to_string(),
                html_url: "https://github.com/Gilpendrago/taskpill/releases/tag/v1.0.4".to_string(),
            }
        );
    }

    #[test]
    fn skips_prerelease_and_draft_and_handles_missing_url() {
        let pre = parse_release_json(
            r#"{"tag_name":"v1.1.0","prerelease":true,"draft":false,"html_url":"https://evil.example/x"}"#,
        )
        .expect("valid json");
        assert_eq!(pre.html_url, DEFAULT_RELEASES_URL);
        assert_eq!(evaluate_release("1.0.3", &pre), UpdateState::UpToDate);

        let draft =
            parse_release_json(r#"{"tag_name":"v1.1.0","prerelease":false,"draft":true}"#)
                .expect("valid json");
        assert_eq!(evaluate_release("1.0.3", &draft), UpdateState::UpToDate);

        let bad_tag = parse_release_json(r#"{"tag_name":"release-latest"}"#).expect("valid json");
        assert_eq!(evaluate_release("1.0.3", &bad_tag), UpdateState::Offline);
    }
}
