use std::cell::{Cell, RefCell};
use std::fs::{File, OpenOptions};
use std::io::{BufWriter, Read, Seek, SeekFrom, Write};
use std::net::{IpAddr, Ipv4Addr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::rc::{Rc, Weak};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

use qrcode::{Color, QrCode};
use slint::{ComponentHandle, Rgba8Pixel, SharedPixelBuffer, SharedString, Timer, TimerMode};

use crate::clipboard::ClipboardController;
use crate::shelf::ShelfController;
use crate::{AppWindow, win32};

const CHUNK_SIZE: usize = 256 * 1024; // 256 KB streaming buffer for uploads & downloads
const MAX_HEADER_BYTES: usize = 16 * 1024;
const MAX_UPLOAD_BYTES: u64 = 10u64 * 1024 * 1024 * 1024; // 10 GB hard cap
const SOCKET_IO_TIMEOUT: Duration = Duration::from_secs(15); // per-chunk idle timeout
const QR_TARGET_PX: usize = 160;
const QR_QUIET_MODULES: usize = 4;

#[derive(Clone, Debug)]
pub struct ShareFileMeta {
    pub path: PathBuf,
    pub name: String,
    pub size_label: String,
    pub is_dir: bool,
}

thread_local! {
    static SHARE_UI: RefCell<Option<(Weak<ShareController>, slint::Weak<AppWindow>)>> = const { RefCell::new(None) };
}

pub struct ShareController {
    active: Cell<bool>,
    stop_flag: RefCell<Option<Arc<AtomicBool>>>,
    listener_thread: RefCell<Option<JoinHandle<()>>>,
    shared_files: Arc<Mutex<Vec<ShareFileMeta>>>,
    session_url: RefCell<String>,
    status_timer: Timer,
}

impl ShareController {
    pub fn new(app: &AppWindow) -> Rc<Self> {
        let ctrl = Rc::new(Self {
            active: Cell::new(false),
            stop_flag: RefCell::new(None),
            listener_thread: RefCell::new(None),
            shared_files: Arc::new(Mutex::new(Vec::new())),
            session_url: RefCell::new(String::new()),
            status_timer: Timer::default(),
        });
        SHARE_UI.with(|cell| {
            *cell.borrow_mut() = Some((Rc::downgrade(&ctrl), app.as_weak()));
        });
        ctrl
    }

    pub fn is_active(&self) -> bool {
        self.active.get()
    }

    pub fn sync_files(&self, files: Vec<ShareFileMeta>) {
        if let Ok(mut guard) = self.shared_files.lock() {
            *guard = files;
        }
    }

    pub fn toggle_session(&self, app: &AppWindow, files: Vec<ShareFileMeta>) {
        if self.active.get() {
            self.stop_session(Some(app));
        } else {
            self.start_session(app, files);
        }
    }

    pub fn start_session(&self, app: &AppWindow, files: Vec<ShareFileMeta>) {
        self.stop_session(None);
        self.sync_files(files);

        let Ok(listener) = TcpListener::bind("0.0.0.0:0") else {
            app.set_share_status(SharedString::from("Failed to bind local port"));
            return;
        };
        let Ok(local_addr) = listener.local_addr() else {
            app.set_share_status(SharedString::from("Failed to read bound port"));
            return;
        };
        if listener.set_nonblocking(true).is_err() {
            app.set_share_status(SharedString::from("Failed to configure listener"));
            return;
        }

        let (lan_ip, is_loopback) = detect_lan_ipv4();
        let token = generate_session_token();
        let url = format!("http://{}:{}/{}", lan_ip, local_addr.port(), token);

        let qr_image = match render_qr_image(&url) {
            Some(buf) => slint::Image::from_rgba8(buf),
            None => {
                app.set_share_status(SharedString::from("Failed to encode QR code"));
                return;
            }
        };

        let stop_flag = Arc::new(AtomicBool::new(false));
        let stop_clone = stop_flag.clone();
        let files_arc = self.shared_files.clone();
        let token_clone = token.clone();

        let handle = std::thread::spawn(move || {
            run_accept_loop(listener, stop_clone, token_clone, files_arc);
        });

        *self.stop_flag.borrow_mut() = Some(stop_flag);
        *self.listener_thread.borrow_mut() = Some(handle);
        *self.session_url.borrow_mut() = url.clone();
        self.active.set(true);
        self.status_timer.stop();

        app.set_share_qr_image(qr_image);
        app.set_share_url(SharedString::from(url));
        app.set_share_status(SharedString::from(if is_loopback {
            "No LAN Wi-Fi found · Localhost only"
        } else {
            "Ready on same Wi-Fi · Scan to send/receive"
        }));
        app.set_share_active(true);
    }

    pub fn stop_session(&self, app: Option<&AppWindow>) {
        self.status_timer.stop();
        if let Some(flag) = self.stop_flag.borrow_mut().take() {
            flag.store(true, Ordering::Release);
        }
        if let Some(handle) = self.listener_thread.borrow_mut().take() {
            let _ = handle.join();
        }
        self.active.set(false);
        self.session_url.borrow_mut().clear();

        if let Some(app) = app {
            app.set_share_active(false);
            app.set_share_url(SharedString::default());
            app.set_share_status(SharedString::default());
            app.set_share_qr_image(slint::Image::default());
            win32::trim_working_set();
        }
    }

    pub fn copy_share_url(&self, app: &AppWindow, clipboard_ctrl: &ClipboardController) {
        let url = self.session_url.borrow().clone();
        if url.is_empty() {
            return;
        }
        if clipboard_ctrl.write_text_suppressed(&url) {
            app.set_share_status(SharedString::from("Copied URL to clipboard"));
            let weak = app.as_weak();
            self.status_timer
                .start(TimerMode::SingleShot, Duration::from_millis(1600), move || {
                    if let Some(app) = weak.upgrade() {
                        if app.get_share_active() {
                            app.set_share_status(SharedString::from(
                                "Ready on same Wi-Fi · Scan to send/receive",
                            ));
                        }
                    }
                });
        }
    }
}

fn generate_session_token() -> String {
    use core::ffi::c_void;
    use windows_sys::Win32::Foundation::FreeLibrary;
    use windows_sys::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};

    const BCRYPT_USE_SYSTEM_PREFERRED_RNG: u32 = 0x0000_0002;
    type FnBCryptGenRandom =
        unsafe extern "system" fn(*mut c_void, *mut u8, u32, u32) -> i32;

    let mut bytes = [0u8; 8];
    let mut filled = false;
    unsafe {
        let dll: Vec<u16> = "bcrypt.dll\0".encode_utf16().collect();
        let hmod = LoadLibraryW(dll.as_ptr());
        if !hmod.is_null() {
            if let Some(proc_ptr) = GetProcAddress(hmod, b"BCryptGenRandom\0".as_ptr()) {
                let gen_random: FnBCryptGenRandom = core::mem::transmute(proc_ptr);
                let status = gen_random(
                    core::ptr::null_mut(),
                    bytes.as_mut_ptr(),
                    bytes.len() as u32,
                    BCRYPT_USE_SYSTEM_PREFERRED_RNG,
                );
                if status == 0 {
                    filled = true;
                }
            }
            FreeLibrary(hmod);
        }
    }
    if !filled {
        use std::hash::{BuildHasher, Hasher, RandomState};
        let mut h = RandomState::new().build_hasher();
        h.write_u32(std::process::id());
        if let Ok(d) = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH) {
            h.write_u128(d.as_nanos());
        }
        bytes = h.finish().to_le_bytes();
    }
    let mut out = String::with_capacity(16);
    for b in bytes {
        out.push_str(&format!("{b:02x}"));
    }
    out
}

fn constant_time_eq(a: &str, b: &str) -> bool {
    let ab = a.as_bytes();
    let bb = b.as_bytes();
    if ab.len() != bb.len() {
        return false;
    }
    let mut diff: u8 = 0;
    for (x, y) in ab.iter().zip(bb.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

fn is_rfc1918_private(ip: Ipv4Addr) -> bool {
    let o = ip.octets();
    o[0] == 10 || (o[0] == 172 && (16..=31).contains(&o[1])) || (o[0] == 192 && o[1] == 168)
}

fn is_virtual_adapter_name(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    [
        "vethernet",
        "wsl",
        "hyper-v",
        "vmware",
        "virtualbox",
        "vbox",
        "docker",
        "tailscale",
        "zerotier",
        "loopback",
        "bluetooth",
        "npcap",
    ]
    .iter()
    .any(|kw| lower.contains(kw))
}

fn score_lan_candidate(name: &str, ip: Ipv4Addr, os_default: Option<Ipv4Addr>) -> i32 {
    if ip.is_loopback() || ip.is_link_local() || ip.is_unspecified() {
        return -10_000;
    }
    let mut score = 0;
    if is_rfc1918_private(ip) {
        score += 100;
        let o = ip.octets();
        if o[0] == 192 && o[1] == 168 {
            score += 30;
        } else if o[0] == 10 {
            score += 20;
        } else {
            score += 10;
        }
    }
    if os_default == Some(ip) {
        score += 40;
    }
    let lower = name.to_ascii_lowercase();
    if lower.contains("wi-fi") || lower.contains("wifi") || lower.contains("wlan") {
        score += 35;
    } else if lower.contains("ethernet") || lower.contains("local area") {
        score += 15;
    }
    if is_virtual_adapter_name(name) {
        score -= 200;
    }
    score
}

fn detect_lan_ipv4() -> (Ipv4Addr, bool) {
    let os_default = match local_ip_address::local_ip() {
        Ok(IpAddr::V4(v4)) if !v4.is_loopback() && !v4.is_link_local() => Some(v4),
        _ => None,
    };

    if let Ok(ifaces) = local_ip_address::list_afinet_netifas() {
        let mut best: Option<(i32, Ipv4Addr)> = None;
        for (name, addr) in ifaces {
            if let IpAddr::V4(v4) = addr {
                let s = score_lan_candidate(&name, v4, os_default);
                if s > 0 && best.is_none_or(|(bs, _)| s > bs) {
                    best = Some((s, v4));
                }
            }
        }
        if let Some((_, ip)) = best {
            return (ip, false);
        }
    }

    if let Some(ip) = os_default {
        return (ip, false);
    }

    (Ipv4Addr::LOCALHOST, true)
}

fn render_qr_image(url: &str) -> Option<SharedPixelBuffer<Rgba8Pixel>> {
    let code = QrCode::new(url.as_bytes()).ok()?;
    let modules = code.width();
    let total_modules = modules + QR_QUIET_MODULES * 2;
    let scale = (QR_TARGET_PX / total_modules).max(3);
    let img_size = (total_modules * scale) as u32;

    let colors = code.to_colors();
    let mut buf = SharedPixelBuffer::<Rgba8Pixel>::new(img_size, img_size);
    let pixels = buf.make_mut_bytes();
    pixels.fill(255); // Opaque white background + 4-module quiet zone

    let stride = img_size as usize * 4;
    for my in 0..modules {
        for mx in 0..modules {
            if colors[my * modules + mx] != Color::Dark {
                continue;
            }
            let px_x = (mx + QR_QUIET_MODULES) * scale;
            let px_y = (my + QR_QUIET_MODULES) * scale;
            for dy in 0..scale {
                let row_start = (px_y + dy) * stride + px_x * 4;
                for dx in 0..scale {
                    let off = row_start + dx * 4;
                    pixels[off] = 0;
                    pixels[off + 1] = 0;
                    pixels[off + 2] = 0;
                    pixels[off + 3] = 255;
                }
            }
        }
    }

    Some(buf)
}

fn run_accept_loop(
    listener: TcpListener,
    stop_flag: Arc<AtomicBool>,
    token: String,
    shared_files: Arc<Mutex<Vec<ShareFileMeta>>>,
) {
    while !stop_flag.load(Ordering::Acquire) {
        match listener.accept() {
            Ok((stream, _)) => {
                let _ = stream.set_nonblocking(false);
                let _ = stream.set_nodelay(true);
                let stop = stop_flag.clone();
                let tok = token.clone();
                let files = shared_files.clone();
                std::thread::spawn(move || {
                    handle_connection(stream, stop, &tok, &files);
                });
            }
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                std::thread::sleep(Duration::from_millis(50));
            }
            Err(_) => break,
        }
    }
}

struct ParsedRequest {
    method: String,
    path: String,
    query: String,
    content_length: Option<u64>,
    range_header: Option<String>,
    expect_continue: bool,
    body_prefix: Vec<u8>,
}

fn find_header_end(buf: &[u8]) -> Option<usize> {
    buf.windows(4).position(|w| w == b"\r\n\r\n")
}

fn read_http_request(stream: &mut TcpStream) -> Option<ParsedRequest> {
    let mut buf = Vec::with_capacity(2048);
    let mut tmp = [0u8; 2048];
    let hdr_end = loop {
        if let Some(pos) = find_header_end(&buf) {
            break pos;
        }
        if buf.len() >= MAX_HEADER_BYTES {
            return None;
        }
        let n = stream.read(&mut tmp).ok()?;
        if n == 0 {
            return None;
        }
        let take = n.min(MAX_HEADER_BYTES - buf.len());
        buf.extend_from_slice(&tmp[..take]);
    };

    let header_str = std::str::from_utf8(&buf[..hdr_end]).ok()?;
    let mut lines = header_str.split("\r\n");
    let req_line = lines.next()?;
    let mut parts = req_line.split_whitespace();
    let method = parts.next()?.to_ascii_uppercase();
    let raw_target = parts.next()?;
    let (path, query) = match raw_target.split_once('?') {
        Some((p, q)) => (p.to_string(), q.to_string()),
        None => (raw_target.to_string(), String::new()),
    };

    let mut content_length = None;
    let mut range_header = None;
    let mut expect_continue = false;

    for line in lines {
        if let Some((k, v)) = line.split_once(':') {
            let key = k.trim();
            let val = v.trim();
            if key.eq_ignore_ascii_case("content-length") {
                content_length = val.parse::<u64>().ok();
            } else if key.eq_ignore_ascii_case("range") {
                range_header = Some(val.to_string());
            } else if key.eq_ignore_ascii_case("expect")
                && val.eq_ignore_ascii_case("100-continue")
            {
                expect_continue = true;
            }
        }
    }

    let body_prefix = buf[hdr_end + 4..].to_vec();
    Some(ParsedRequest {
        method,
        path,
        query,
        content_length,
        range_header,
        expect_continue,
        body_prefix,
    })
}

fn send_simple_response(stream: &mut TcpStream, status: &str, content_type: &str, body: &[u8]) {
    let hdr = format!(
        "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n",
        body.len()
    );
    let _ = stream.write_all(hdr.as_bytes());
    let _ = stream.write_all(body);
    let _ = stream.flush();
}

fn handle_connection(
    mut stream: TcpStream,
    stop_flag: Arc<AtomicBool>,
    token: &str,
    shared_files: &Arc<Mutex<Vec<ShareFileMeta>>>,
) {
    let _ = stream.set_read_timeout(Some(SOCKET_IO_TIMEOUT));
    let _ = stream.set_write_timeout(Some(SOCKET_IO_TIMEOUT));

    let Some(req) = read_http_request(&mut stream) else {
        return;
    };

    let Some(after_root) = req.path.strip_prefix('/') else {
        send_simple_response(&mut stream, "403 Forbidden", "text/plain; charset=utf-8", b"Forbidden");
        return;
    };
    let (candidate_tok, rest) = match after_root.split_once('/') {
        Some((t, r)) => (t, r),
        None => (after_root, ""),
    };
    if !constant_time_eq(candidate_tok, token) {
        send_simple_response(&mut stream, "403 Forbidden", "text/plain; charset=utf-8", b"Forbidden");
        return;
    }
    let rest_slash = if rest.is_empty() {
        String::new()
    } else {
        format!("/{rest}")
    };
    let rest = rest_slash.as_str();

    if (req.method == "GET" || req.method == "HEAD") && (rest.is_empty() || rest == "/") {
        let files = shared_files
            .lock()
            .map(|g| g.clone())
            .unwrap_or_default();
        let html = render_mobile_html(token, &files);
        if req.method == "HEAD" {
            let hdr = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n",
                html.len()
            );
            let _ = stream.write_all(hdr.as_bytes());
        } else {
            send_simple_response(
                &mut stream,
                "200 OK",
                "text/html; charset=utf-8",
                html.as_bytes(),
            );
        }
        return;
    }

    if (req.method == "GET" || req.method == "HEAD")
        && let Some(idx_str) = rest.strip_prefix("/download/")
    {
        let Ok(idx) = idx_str.parse::<usize>() else {
            send_simple_response(&mut stream, "404 Not Found", "text/plain; charset=utf-8", b"Not Found");
            return;
        };
        let file_meta = shared_files
            .lock()
            .ok()
            .and_then(|g| g.get(idx).cloned());
        let Some(meta) = file_meta else {
            send_simple_response(&mut stream, "404 Not Found", "text/plain; charset=utf-8", b"Not Found");
            return;
        };
        if meta.is_dir {
            send_simple_response(
                &mut stream,
                "400 Bad Request",
                "text/plain; charset=utf-8",
                b"Folders cannot be downloaded directly",
            );
            return;
        }
        serve_file_download(&mut stream, &req, &meta, &stop_flag);
        return;
    }

    if req.method == "POST" && rest == "/upload" {
        handle_file_upload(&mut stream, &req, &stop_flag);
        return;
    }

    send_simple_response(&mut stream, "404 Not Found", "text/plain; charset=utf-8", b"Not Found");
}

#[derive(Debug, PartialEq, Eq)]
enum ByteRangeResult {
    None,
    Valid(u64, u64),
    Unsatisfiable,
}

fn parse_byte_range(header: Option<&str>, file_len: u64) -> ByteRangeResult {
    let Some(raw) = header else {
        return ByteRangeResult::None;
    };
    let Some(spec) = raw.trim().strip_prefix("bytes=") else {
        return ByteRangeResult::None;
    };
    // Single range only; multi-range falls back to full or first
    if spec.contains(',') {
        return ByteRangeResult::None;
    }
    let Some((start_s, end_s)) = spec.split_once('-') else {
        return ByteRangeResult::Unsatisfiable;
    };
    if file_len == 0 {
        return ByteRangeResult::Unsatisfiable;
    }

    let start_s = start_s.trim();
    let end_s = end_s.trim();

    if start_s.is_empty() {
        let Ok(suffix) = end_s.parse::<u64>() else {
            return ByteRangeResult::Unsatisfiable;
        };
        if suffix == 0 {
            return ByteRangeResult::Unsatisfiable;
        }
        let start = file_len.saturating_sub(suffix);
        return ByteRangeResult::Valid(start, file_len - 1);
    }

    let Ok(start) = start_s.parse::<u64>() else {
        return ByteRangeResult::Unsatisfiable;
    };
    if start >= file_len {
        return ByteRangeResult::Unsatisfiable;
    }

    let end = if end_s.is_empty() {
        file_len - 1
    } else {
        let Ok(e) = end_s.parse::<u64>() else {
            return ByteRangeResult::Unsatisfiable;
        };
        if e < start {
            return ByteRangeResult::Unsatisfiable;
        }
        e.min(file_len - 1)
    };

    ByteRangeResult::Valid(start, end)
}

fn encode_rfc5987_filename(name: &str) -> String {
    let mut out = String::with_capacity(name.len());
    for b in name.as_bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(*b as char);
        } else {
            out.push_str(&format!("%{:02X}", b));
        }
    }
    out
}

fn ascii_fallback_filename(name: &str) -> String {
    let cleaned: String = name
        .chars()
        .map(|c| {
            if c.is_ascii() && !matches!(c, '"' | '\\' | '\r' | '\n') {
                c
            } else {
                '_'
            }
        })
        .collect();
    if cleaned.trim().is_empty() {
        String::from("download.bin")
    } else {
        cleaned
    }
}

fn serve_file_download(
    stream: &mut TcpStream,
    req: &ParsedRequest,
    meta: &ShareFileMeta,
    stop_flag: &AtomicBool,
) {
    let Ok(mut file) = File::open(&meta.path) else {
        send_simple_response(stream, "404 Not Found", "text/plain; charset=utf-8", b"File unavailable");
        return;
    };
    let Ok(disk_meta) = file.metadata() else {
        send_simple_response(stream, "404 Not Found", "text/plain; charset=utf-8", b"File unavailable");
        return;
    };
    let file_len = disk_meta.len();
    let ascii_name = ascii_fallback_filename(&meta.name);
    let utf8_name = encode_rfc5987_filename(&meta.name);

    let (status_line, start, length, extra_hdr) =
        match parse_byte_range(req.range_header.as_deref(), file_len) {
            ByteRangeResult::Unsatisfiable => {
                let hdr = format!(
                    "HTTP/1.1 416 Range Not Satisfiable\r\nContent-Range: bytes */{file_len}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                );
                let _ = stream.write_all(hdr.as_bytes());
                return;
            }
            ByteRangeResult::Valid(s, e) => {
                let len = e - s + 1;
                (
                    "206 Partial Content",
                    s,
                    len,
                    format!("Content-Range: bytes {s}-{e}/{file_len}\r\n"),
                )
            }
            ByteRangeResult::None => ("200 OK", 0, file_len, String::new()),
        };

    if start > 0 && file.seek(SeekFrom::Start(start)).is_err() {
        send_simple_response(stream, "500 Internal Server Error", "text/plain", b"Seek failed");
        return;
    }

    let hdr = format!(
        "HTTP/1.1 {status_line}\r\nContent-Type: application/octet-stream\r\nContent-Disposition: attachment; filename=\"{ascii_name}\"; filename*=UTF-8''{utf8_name}\r\nAccept-Ranges: bytes\r\n{extra_hdr}Content-Length: {length}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n"
    );
    if stream.write_all(hdr.as_bytes()).is_err() {
        return;
    }

    if req.method == "HEAD" {
        let _ = stream.flush();
        return;
    }

    let mut buf = vec![0u8; CHUNK_SIZE];
    let mut remaining = length;
    while remaining > 0 && !stop_flag.load(Ordering::Acquire) {
        let to_read = (remaining as usize).min(buf.len());
        match file.read(&mut buf[..to_read]) {
            Ok(0) => break,
            Ok(n) => {
                if stream.write_all(&buf[..n]).is_err() {
                    break;
                }
                remaining -= n as u64;
            }
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => break,
        }
    }
    let _ = stream.flush();
}

pub fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(hi), Some(lo)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2]))
        {
            out.push((hi << 4) | lo);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

pub fn sanitize_filename(raw: &str) -> String {
    let no_nul: String = raw.chars().filter(|&c| c != '\0').collect();
    let tail = no_nul.rsplit(['/', '\\']).next().unwrap_or(&no_nul);
    let base = Path::new(tail)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or(tail);
    let mut cleaned: String = base
        .chars()
        .filter(|&c| {
            c >= ' '
                && !matches!(
                    c,
                    '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*' | '\x7f'
                )
        })
        .collect();

    while cleaned.contains("..") {
        cleaned = cleaned.replace("..", "");
    }
    let trimmed = cleaned.trim().trim_end_matches(['.', ' ']).trim_start_matches('.');
    let mut candidate = if trimmed.is_empty() {
        String::from("upload.bin")
    } else {
        trimmed.to_string()
    };

    let stem = candidate
        .split('.')
        .next()
        .unwrap_or(&candidate)
        .to_ascii_uppercase();
    if matches!(
        stem.as_str(),
        "CON"
            | "PRN"
            | "AUX"
            | "NUL"
            | "COM1"
            | "COM2"
            | "COM3"
            | "COM4"
            | "COM5"
            | "COM6"
            | "COM7"
            | "COM8"
            | "COM9"
            | "LPT1"
            | "LPT2"
            | "LPT3"
            | "LPT4"
            | "LPT5"
            | "LPT6"
            | "LPT7"
            | "LPT8"
            | "LPT9"
    ) {
        candidate.insert(0, '_');
    }

    candidate
}

fn downloads_taskpill_dir() -> Option<PathBuf> {
    let profile = std::env::var_os("USERPROFILE")?;
    Some(PathBuf::from(profile).join("Downloads").join("Taskpill"))
}

pub fn unique_destination_path(dir: &Path, filename: &str) -> PathBuf {
    let first = dir.join(filename);
    if !first.exists() {
        return first;
    }

    let p = Path::new(filename);
    let stem = p
        .file_stem()
        .and_then(|s| s.to_str())
        .filter(|s| !s.is_empty())
        .unwrap_or("upload");
    let ext = p.extension().and_then(|e| e.to_str());

    for n in 1..=10_000 {
        let next_name = match ext {
            Some(ext) if !ext.is_empty() => format!("{stem} ({n}).{ext}"),
            _ => format!("{stem} ({n})"),
        };
        let cand = dir.join(next_name);
        if !cand.exists() {
            return cand;
        }
    }
    dir.join(format!("{stem}_{}", generate_session_token()))
}

fn parse_query_name(query: &str) -> Option<String> {
    for pair in query.split('&') {
        if let Some((k, v)) = pair.split_once('=')
            && k == "name"
        {
            return Some(percent_decode(v));
        }
    }
    None
}

fn handle_file_upload(stream: &mut TcpStream, req: &ParsedRequest, stop_flag: &AtomicBool) {
    let Some(content_length) = req.content_length else {
        send_simple_response(
            stream,
            "411 Length Required",
            "text/plain; charset=utf-8",
            b"Content-Length required",
        );
        return;
    };
    if content_length > MAX_UPLOAD_BYTES {
        send_simple_response(
            stream,
            "413 Payload Too Large",
            "text/plain; charset=utf-8",
            b"File exceeds 10 GB limit",
        );
        return;
    }

    let Some(dest_dir) = downloads_taskpill_dir() else {
        send_simple_response(
            stream,
            "500 Internal Server Error",
            "text/plain; charset=utf-8",
            b"USERPROFILE unavailable",
        );
        return;
    };
    if std::fs::create_dir_all(&dest_dir).is_err() {
        send_simple_response(
            stream,
            "500 Internal Server Error",
            "text/plain; charset=utf-8",
            b"Failed to create destination folder",
        );
        return;
    }
    let Ok(canon_dir) = dest_dir.canonicalize() else {
        send_simple_response(
            stream,
            "500 Internal Server Error",
            "text/plain; charset=utf-8",
            b"Failed to resolve destination folder",
        );
        return;
    };

    let raw_name = parse_query_name(&req.query).unwrap_or_else(|| String::from("upload.bin"));
    let safe_name = sanitize_filename(&raw_name);
    let dest_path = unique_destination_path(&canon_dir, &safe_name);
    if dest_path.parent() != Some(canon_dir.as_path()) || dest_path.file_name().is_none() {
        send_simple_response(
            stream,
            "400 Bad Request",
            "text/plain; charset=utf-8",
            b"Invalid filename",
        );
        return;
    }
    let saved_name = dest_path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or(&safe_name)
        .to_string();

    let Ok(file) = OpenOptions::new().write(true).create_new(true).open(&dest_path) else {
        send_simple_response(
            stream,
            "500 Internal Server Error",
            "text/plain; charset=utf-8",
            b"Failed to create file",
        );
        return;
    };

    if req.expect_continue {
        let _ = stream.write_all(b"HTTP/1.1 100 Continue\r\n\r\n");
        let _ = stream.flush();
    }

    let mut writer = BufWriter::with_capacity(CHUNK_SIZE, file);
    let mut received: u64 = 0;

    let prefix_take = (req.body_prefix.len() as u64).min(content_length) as usize;
    if prefix_take > 0 {
        if writer.write_all(&req.body_prefix[..prefix_take]).is_err() {
            drop(writer);
            let _ = std::fs::remove_file(&dest_path);
            send_simple_response(stream, "500 Internal Server Error", "text/plain", b"Disk write failed");
            return;
        }
        received += prefix_take as u64;
    }

    let mut buf = vec![0u8; CHUNK_SIZE];
    while received < content_length && !stop_flag.load(Ordering::Acquire) {
        let to_read = ((content_length - received) as usize).min(buf.len());
        match stream.read(&mut buf[..to_read]) {
            Ok(0) => break,
            Ok(n) => {
                if writer.write_all(&buf[..n]).is_err() {
                    drop(writer);
                    let _ = std::fs::remove_file(&dest_path);
                    send_simple_response(
                        stream,
                        "500 Internal Server Error",
                        "text/plain",
                        b"Disk write failed",
                    );
                    return;
                }
                received += n as u64;
            }
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => break,
        }
    }

    if received < content_length || writer.flush().is_err() {
        drop(writer);
        let _ = std::fs::remove_file(&dest_path);
        send_simple_response(
            stream,
            "400 Bad Request",
            "text/plain; charset=utf-8",
            b"Incomplete upload",
        );
        return;
    }
    drop(writer);

    let notify_path = dest_dir.join(&saved_name);
    let notify_name = saved_name.clone();
    let _ = slint::invoke_from_event_loop(move || {
        ShelfController::add_uploaded_path(notify_path);
        SHARE_UI.with(|cell| {
            if let Some((ctrl_weak, app_weak)) = cell.borrow().as_ref()
                && let Some(ctrl) = ctrl_weak.upgrade()
                && ctrl.is_active()
                && let Some(app) = app_weak.upgrade()
            {
                app.set_share_status(SharedString::from(format!("Received {notify_name}")));
            }
        });
    });

    let mut json_name = String::with_capacity(saved_name.len());
    for ch in saved_name.chars() {
        match ch {
            '\\' => json_name.push_str("\\\\"),
            '"' => json_name.push_str("\\\""),
            '\n' => json_name.push_str("\\n"),
            '\r' => json_name.push_str("\\r"),
            '\t' => json_name.push_str("\\t"),
            c if (c as u32) < 0x20 => {}
            c => json_name.push(c),
        }
    }
    let body = format!("{{\"ok\":true,\"name\":\"{json_name}\"}}");
    send_simple_response(stream, "200 OK", "application/json; charset=utf-8", body.as_bytes());
}

fn escape_html(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            _ => out.push(c),
        }
    }
    out
}

fn render_mobile_html(token: &str, files: &[ShareFileMeta]) -> String {
    let mut rows_html = String::new();
    if files.is_empty() {
        rows_html.push_str(
            r#"<div class="empty">No files on PC Shelf yet.<br>Drop files onto Taskpill on your PC, or send files from your phone below.</div>"#,
        );
    } else {
        for (idx, f) in files.iter().enumerate() {
            let safe_name = escape_html(&f.name);
            let safe_size = escape_html(&f.size_label);
            if f.is_dir {
                rows_html.push_str(&format!(
                    r#"<div class="row muted"><div class="meta"><div class="name">{safe_name}</div><div class="sub">{safe_size} · Skipped on web</div></div><span class="tag">Folder</span></div>"#
                ));
            } else {
                rows_html.push_str(&format!(
                    r#"<div class="row"><div class="meta"><div class="name">{safe_name}</div><div class="sub">{safe_size}</div></div><a class="dl" href="/{token}/download/{idx}">Download</a></div>"#
                ));
            }
        }
    }

    format!(
        r#"<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width,initial-scale=1,maximum-scale=1">
<title>Taskpill · Phone Transfer</title>
<style>
:root{{--bg:#09090d;--card:#12131b;--bd:rgba(255,255,255,.11);--tx:#f8fafc;--mut:#94a3b8;--acc:#38bdf8;--acc2:#7dd3fc}}
*{{box-sizing:border-box}}
body{{margin:0;padding:16px;font-family:-apple-system,BlinkMacSystemFont,"Segoe UI",Roboto,sans-serif;background:var(--bg);color:var(--tx);min-height:100vh}}
.wrap{{max-width:520px;margin:0 auto;display:flex;flex-direction:column;gap:14px}}
.hdr{{display:flex;align-items:center;justify-content:space-between;padding:4px 2px}}
.brand{{display:flex;align-items:center;gap:10px;font-weight:600;font-size:17px}}
.dot{{width:10px;height:10px;border-radius:50%;background:var(--acc);box-shadow:0 0 10px var(--acc)}}
.pill{{font-size:11px;color:var(--acc2);background:rgba(56,189,248,.14);border:1px solid rgba(56,189,248,.3);padding:4px 10px;border-radius:999px}}
.card{{background:var(--card);border:1px solid var(--bd);border-radius:16px;padding:14px;display:flex;flex-direction:column;gap:10px}}
.sec-title{{font-size:12px;font-weight:600;text-transform:uppercase;letter-spacing:.05em;color:var(--mut)}}
.row{{display:flex;align-items:center;justify-content:space-between;gap:10px;padding:10px 12px;border-radius:12px;background:rgba(255,255,255,.04);border:1px solid rgba(255,255,255,.07)}}
.row.muted{{opacity:.6}}
.meta{{min-width:0;flex:1}}
.name{{font-size:14px;font-weight:500;white-space:nowrap;overflow:hidden;text-overflow:ellipsis}}
.sub{{font-size:12px;color:var(--mut);margin-top:2px}}
.dl{{flex-shrink:0;text-decoration:none;font-size:13px;font-weight:600;color:#06121e;background:linear-gradient(135deg,#7dd3fc,#38bdf8);padding:8px 14px;border-radius:10px}}
.tag{{font-size:11px;color:var(--mut);border:1px solid var(--bd);padding:4px 8px;border-radius:8px}}
.empty{{font-size:13px;color:var(--mut);text-align:center;padding:18px 8px;line-height:1.5}}
.up-btn{{display:flex;align-items:center;justify-content:center;gap:8px;width:100%;padding:14px;border-radius:12px;background:rgba(56,189,248,.16);border:1.5px dashed rgba(56,189,248,.55);color:var(--acc2);font-size:14px;font-weight:600;cursor:pointer;text-align:center}}
input[type=file]{{display:none}}
.prog-wrap{{display:none;flex-direction:column;gap:6px}}
.bar-bg{{width:100%;height:8px;border-radius:999px;background:rgba(255,255,255,.1);overflow:hidden}}
.bar-fill{{height:100%;width:0%;background:linear-gradient(90deg,#38bdf8,#818cf8);transition:width .1s linear}}
.st{{font-size:12.5px;color:var(--mut)}}
</style>
</head>
<body>
<div class="wrap">
  <div class="hdr">
    <div class="brand"><span class="dot"></span>Taskpill Shelf</div>
    <span class="pill">Local Wi-Fi</span>
  </div>

  <div class="card">
    <div class="sec-title">Send Files from Phone to PC</div>
    <label class="up-btn" for="picker">Choose Files to Send to PC</label>
    <input id="picker" type="file" multiple>
    <div class="prog-wrap" id="pw">
      <div class="bar-bg"><div class="bar-fill" id="bf"></div></div>
      <div class="st" id="st">Preparing...</div>
    </div>
  </div>

  <div class="card">
    <div class="sec-title">Files on PC Shelf ({count})</div>
    {rows_html}
  </div>
</div>
<script>
const picker=document.getElementById('picker'),pw=document.getElementById('pw'),bf=document.getElementById('bf'),st=document.getElementById('st');
function uploadOne(file,idx,total){{
  return new Promise((resolve,reject)=>{{
    const xhr=new XMLHttpRequest();
    xhr.open('POST','/{token}/upload?name='+encodeURIComponent(file.name),true);
    xhr.upload.onprogress=(e)=>{{
      if(e.lengthComputable){{
        const pct=Math.round((e.loaded/e.total)*100);
        bf.style.width=pct+'%';
        st.textContent='Sending '+file.name+' ('+(idx+1)+'/'+total+') · '+pct+'%';
      }}
    }};
    xhr.onload=()=>{{
      if(xhr.status>=200&&xhr.status<300)resolve();
      else reject(new Error('HTTP '+xhr.status));
    }};
    xhr.onerror=()=>reject(new Error('Network error'));
    xhr.send(file);
  }});
}}
picker.addEventListener('change',async()=>{{
  const files=Array.from(picker.files||[]);
  if(!files.length)return;
  pw.style.display='flex';
  try{{
    for(let i=0;i<files.length;i++){{
      bf.style.width='0%';
      await uploadOne(files[i],i,files.length);
    }}
    bf.style.width='100%';
    st.textContent='Sent '+files.length+(files.length===1?' file':' files')+' to PC Shelf!';
    setTimeout(()=>location.reload(),700);
  }}catch(err){{
    st.textContent='Upload failed: '+err.message;
  }}finally{{
    picker.value='';
  }}
}});
</script>
</body>
</html>"#,
        count = files.len(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitizes_filenames_and_decodes_percent_encoding() {
        assert_eq!(percent_decode("hello%20world%2B1.png"), "hello world+1.png");
        assert_eq!(sanitize_filename("../../evil:name?.txt"), "evilname.txt");
        assert_eq!(sanitize_filename("C:\\fakepath\\CON.txt"), "_CON.txt");
        assert_eq!(sanitize_filename("..."), "upload.bin");
    }

    #[test]
    fn parses_http_byte_ranges() {
        assert_eq!(parse_byte_range(None, 100), ByteRangeResult::None);
        assert_eq!(
            parse_byte_range(Some("bytes=0-49"), 100),
            ByteRangeResult::Valid(0, 49)
        );
        assert_eq!(
            parse_byte_range(Some("bytes=10-"), 100),
            ByteRangeResult::Valid(10, 99)
        );
        assert_eq!(
            parse_byte_range(Some("bytes=-25"), 100),
            ByteRangeResult::Valid(75, 99)
        );
        assert_eq!(
            parse_byte_range(Some("bytes=100-"), 100),
            ByteRangeResult::Unsatisfiable
        );
    }

    #[test]
    fn generates_scannable_qr_buffer_with_quiet_zone() {
        let buf = render_qr_image("http://192.168.1.42:54321/a1b2c3d4e5").expect("qr renders");
        assert!(buf.width() >= 100);
        assert_eq!(buf.width(), buf.height());
        // Top-left corner inside 4-module quiet zone must be pure white
        let bytes = buf.as_bytes();
        assert_eq!(&bytes[0..4], &[255, 255, 255, 255]);
    }

    #[test]
    fn generates_16_char_csprng_token_and_escapes_html() {
        let t1 = generate_session_token();
        let t2 = generate_session_token();
        assert_eq!(t1.len(), 16);
        assert!(t1.bytes().all(|b| b.is_ascii_hexdigit()));
        assert_ne!(t1, t2);
        assert_eq!(
            escape_html("<script>alert('x\"&')</script>"),
            "&lt;script&gt;alert(&#39;x&quot;&amp;&#39;)&lt;/script&gt;"
        );
    }

    #[test]
    fn http_server_enforces_token_and_streams_range_downloads() {
        let dir = std::env::temp_dir().join(format!("taskpill_share_test_{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let sample_path = dir.join("payload.txt");
        std::fs::write(&sample_path, b"0123456789ABCDEF").unwrap();

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        listener.set_nonblocking(true).unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let files = Arc::new(Mutex::new(vec![ShareFileMeta {
            path: sample_path,
            name: "payload.txt".into(),
            size_label: "16 B".into(),
            is_dir: false,
        }]));

        let stop_bg = stop.clone();
        let handle = std::thread::spawn(move || {
            run_accept_loop(listener, stop_bg, String::from("abc123def0123456"), files);
        });

        let send_req = |raw: &str| -> String {
            let mut s = TcpStream::connect(addr).unwrap();
            s.write_all(raw.as_bytes()).unwrap();
            let mut resp = String::new();
            s.read_to_string(&mut resp).unwrap();
            resp
        };

        let forbidden = send_req("GET /wrongtoken HTTP/1.1\r\nHost: localhost\r\n\r\n");
        assert!(forbidden.starts_with("HTTP/1.1 403 Forbidden"));

        let page = send_req("GET /abc123def0123456 HTTP/1.1\r\nHost: localhost\r\n\r\n");
        assert!(page.starts_with("HTTP/1.1 200 OK"));
        assert!(page.contains("payload.txt"));

        let partial = send_req(
            "GET /abc123def0123456/download/0 HTTP/1.1\r\nHost: localhost\r\nRange: bytes=4-9\r\n\r\n",
        );
        assert!(partial.starts_with("HTTP/1.1 206 Partial Content"));
        assert!(partial.contains("Content-Range: bytes 4-9/16"));
        assert!(partial.ends_with("\r\n\r\n456789"));

        let too_big = send_req(
            "POST /abc123def0123456/upload?name=big.bin HTTP/1.1\r\nHost: localhost\r\nContent-Length: 11811160064\r\n\r\n",
        );
        assert!(too_big.starts_with("HTTP/1.1 413 Payload Too Large"));

        stop.store(true, Ordering::Release);
        let _ = handle.join();
        let _ = std::fs::remove_dir_all(&dir);
    }
}
