use std::cell::{Cell, RefCell};
use std::ptr::copy_nonoverlapping;
use std::rc::{Rc, Weak};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use image::codecs::png::{CompressionType, FilterType, PngEncoder};
use image::{ImageBuffer, ImageEncoder, ImageFormat, Rgba};
use slint::{
    ComponentHandle, Model, ModelRc, Rgba8Pixel, SharedPixelBuffer, SharedString, Timer, TimerMode,
    VecModel,
};
use windows_sys::Win32::Foundation::{GlobalFree, HANDLE, HWND};
use windows_sys::Win32::Graphics::Gdi::BITMAPINFOHEADER;
use windows_sys::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, GetClipboardData, GetClipboardSequenceNumber,
    IsClipboardFormatAvailable, OpenClipboard, RegisterClipboardFormatW, SetClipboardData,
};
use windows_sys::Win32::System::Memory::{
    GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock,
};

use crate::{AppWindow, ClipboardItem, win32};

pub const MAX_HISTORY_ENTRIES: usize = 15;
const MAX_STORED_IMAGES: usize = 3;
const MAX_TEXT_BYTES: usize = 256 * 1024;
const MAX_RAW_DIB_BYTES: usize = 64 * 1024 * 1024;
const MAX_PREVIEW_CHARS: usize = 160;
const THUMB_SIZE: u32 = 52;

const CF_DIB: u32 = 8;
const CF_UNICODETEXT: u32 = 13;
const CF_DIBV5: u32 = 17;

const BI_RGB: u32 = 0;
const BI_BITFIELDS: u32 = 3;
const BI_ALPHABITFIELDS: u32 = 6;

const OPEN_CLIPBOARD_MAX_RETRIES: usize = 3;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum ClipKind {
    Text = 0,
    Link = 1,
    Code = 2,
    Image = 3,
}

enum ClipPayload {
    Text(String),
    ImagePng {
        png_bytes: Vec<u8>,
        width: u32,
        height: u32,
    },
}

struct ClipEntry {
    kind: ClipKind,
    preview: String,
    payload: ClipPayload,
    captured_at: Instant,
}

struct CompressedImage {
    seq: u32,
    generation: u64,
    width: u32,
    height: u32,
    png_bytes: Vec<u8>,
    thumb_buf: SharedPixelBuffer<Rgba8Pixel>,
}

pub(crate) struct ClipboardGuard;

impl Drop for ClipboardGuard {
    fn drop(&mut self) {
        unsafe {
            CloseClipboard();
        }
    }
}

pub(crate) fn open_clipboard_with_retry(hwnd: HWND) -> Option<ClipboardGuard> {
    for attempt in 0..=OPEN_CLIPBOARD_MAX_RETRIES {
        if unsafe { OpenClipboard(hwnd) } != 0 {
            return Some(ClipboardGuard);
        }
        if attempt < OPEN_CLIPBOARD_MAX_RETRIES {
            std::thread::sleep(Duration::from_millis(6));
        }
    }
    None
}

fn register_format_once(cache: &OnceLock<u32>, name: &str) -> u32 {
    *cache.get_or_init(|| {
        let wide: Vec<u16> = name.encode_utf16().chain(core::iter::once(0)).collect();
        unsafe { RegisterClipboardFormatW(wide.as_ptr()) }
    })
}

fn fmt_exclude_monitor() -> u32 {
    static FMT: OnceLock<u32> = OnceLock::new();
    register_format_once(&FMT, "ExcludeClipboardContentFromMonitorProcessing")
}

fn fmt_can_include_history() -> u32 {
    static FMT: OnceLock<u32> = OnceLock::new();
    register_format_once(&FMT, "CanIncludeInClipboardHistory")
}

/// Checks Windows' registered privacy formats so password managers and InPrivate
/// fields are never recorded.
unsafe fn should_ignore_clipboard() -> bool {
    let excl = fmt_exclude_monitor();
    if excl != 0 && unsafe { IsClipboardFormatAvailable(excl) } != 0 {
        return true;
    }

    let can_hist = fmt_can_include_history();
    if can_hist != 0 && unsafe { IsClipboardFormatAvailable(can_hist) } != 0 {
        let handle = unsafe { GetClipboardData(can_hist) };
        if handle.is_null() {
            return true;
        }
        let size = unsafe { GlobalSize(handle) };
        if size < 4 {
            return true;
        }
        let ptr = unsafe { GlobalLock(handle) } as *const u8;
        if ptr.is_null() {
            return true;
        }
        let mut raw = [0u8; 4];
        unsafe {
            copy_nonoverlapping(ptr, raw.as_mut_ptr(), 4);
            GlobalUnlock(handle);
        }
        // Only allow if explicitly set to 1; 0 (password managers) skips capture.
        if u32::from_le_bytes(raw) == 0 {
            return true;
        }
    }

    false
}

fn truncate_utf8_bytes(mut s: String, max_bytes: usize) -> String {
    if s.len() > max_bytes {
        let mut end = max_bytes;
        while !s.is_char_boundary(end) {
            end -= 1;
        }
        s.truncate(end);
    }
    s
}

unsafe fn read_unicode_text_capped() -> Option<String> {
    if unsafe { IsClipboardFormatAvailable(CF_UNICODETEXT) } == 0 {
        return None;
    }
    let handle = unsafe { GetClipboardData(CF_UNICODETEXT) };
    if handle.is_null() {
        return None;
    }
    let byte_len = unsafe { GlobalSize(handle) };
    if byte_len < 2 {
        return None;
    }
    let ptr = unsafe { GlobalLock(handle) } as *const u16;
    if ptr.is_null() {
        return None;
    }

    // Cap reading at 256K UTF-16 units (~512 KB) so massive copies never spike RAM.
    let max_units = (byte_len / 2).min(MAX_TEXT_BYTES);
    let slice = unsafe { core::slice::from_raw_parts(ptr, max_units) };
    let nul_pos = slice.iter().position(|&c| c == 0).unwrap_or(slice.len());
    let text = String::from_utf16_lossy(&slice[..nul_pos]);
    unsafe {
        GlobalUnlock(handle);
    }

    if text.trim().is_empty() {
        return None;
    }
    Some(truncate_utf8_bytes(text, MAX_TEXT_BYTES))
}

unsafe fn read_raw_dib_bytes() -> Option<Vec<u8>> {
    let fmt = if unsafe { IsClipboardFormatAvailable(CF_DIB) } != 0 {
        CF_DIB
    } else if unsafe { IsClipboardFormatAvailable(CF_DIBV5) } != 0 {
        CF_DIBV5
    } else {
        return None;
    };

    let handle = unsafe { GetClipboardData(fmt) };
    if handle.is_null() {
        return None;
    }
    let byte_len = unsafe { GlobalSize(handle) };
    if byte_len < size_of::<BITMAPINFOHEADER>() || byte_len > MAX_RAW_DIB_BYTES {
        return None;
    }
    let ptr = unsafe { GlobalLock(handle) } as *const u8;
    if ptr.is_null() {
        return None;
    }

    let mut bytes = vec![0u8; byte_len];
    unsafe {
        copy_nonoverlapping(ptr, bytes.as_mut_ptr(), byte_len);
        GlobalUnlock(handle);
    }
    Some(bytes)
}

fn read_u16_le(buf: &[u8], off: usize) -> Option<u16> {
    buf.get(off..off + 2)
        .map(|b| u16::from_le_bytes([b[0], b[1]]))
}

fn read_u32_le(buf: &[u8], off: usize) -> Option<u32> {
    buf.get(off..off + 4)
        .map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
}

fn read_i32_le(buf: &[u8], off: usize) -> Option<i32> {
    buf.get(off..off + 4)
        .map(|b| i32::from_le_bytes([b[0], b[1], b[2], b[3]]))
}

fn extract_masked_channel(val: u32, mask: u32) -> u8 {
    if mask == 0 {
        return 0;
    }
    let shift = mask.trailing_zeros();
    let bits = (mask >> shift).count_ones();
    if bits == 0 {
        return 0;
    }
    let raw = (val & mask) >> shift;
    if bits >= 8 {
        (raw >> (bits - 8)) as u8
    } else {
        let max_val = (1u32 << bits) - 1;
        ((raw * 255 + max_val / 2) / max_val) as u8
    }
}

fn decode_dib_to_rgba(dib: &[u8]) -> Option<(u32, u32, Vec<u8>)> {
    let bi_size = read_u32_le(dib, 0)? as usize;
    if bi_size < 40 || bi_size > dib.len() {
        return None;
    }

    let raw_w = read_i32_le(dib, 4)?;
    let raw_h = read_i32_le(dib, 8)?;
    if raw_w <= 0 || raw_h == 0 {
        return None;
    }
    let width = raw_w as u32;
    let height = raw_h.unsigned_abs();
    if width > 16_384 || height > 16_384 {
        return None;
    }
    let pixel_count = (width as usize).checked_mul(height as usize)?;
    if pixel_count > 64_000_000 {
        return None;
    }

    let top_down = raw_h < 0;
    let bit_count = read_u16_le(dib, 14)?;
    let compression = read_u32_le(dib, 16)?;
    let clr_used = read_u32_le(dib, 32)?;

    if !matches!(bit_count, 8 | 16 | 24 | 32) {
        return None;
    }
    if !matches!(compression, BI_RGB | BI_BITFIELDS | BI_ALPHABITFIELDS) {
        return None;
    }

    let mut pixel_offset = bi_size;
    let (r_mask, g_mask, b_mask, a_mask) = if compression == BI_BITFIELDS || compression == BI_ALPHABITFIELDS {
        if bi_size == 40 {
            let r = read_u32_le(dib, 40)?;
            let g = read_u32_le(dib, 44)?;
            let b = read_u32_le(dib, 48)?;
            let a = if compression == BI_ALPHABITFIELDS {
                pixel_offset += 16;
                read_u32_le(dib, 52)?
            } else {
                pixel_offset += 12;
                0
            };
            (r, g, b, a)
        } else if bi_size >= 52 {
            let r = read_u32_le(dib, 40)?;
            let g = read_u32_le(dib, 44)?;
            let b = read_u32_le(dib, 48)?;
            let a = if bi_size >= 56 {
                read_u32_le(dib, 52).unwrap_or(0)
            } else {
                0
            };
            (r, g, b, a)
        } else {
            return None;
        }
    } else if bit_count == 16 {
        (0x7C00, 0x03E0, 0x001F, 0)
    } else {
        (0x00FF_0000, 0x0000_FF00, 0x0000_00FF, 0xFF00_0000)
    };

    let palette_offset = pixel_offset;
    let palette_entries = if clr_used > 0 {
        clr_used as usize
    } else if bit_count <= 8 {
        1usize << bit_count
    } else {
        0
    };
    pixel_offset = pixel_offset.checked_add(palette_entries.checked_mul(4)?)?;

    let row_stride = ((width as usize * bit_count as usize + 31) / 32) * 4;
    let needed = pixel_offset.checked_add(row_stride.checked_mul(height as usize)?)?;
    if dib.len() < needed {
        return None;
    }

    let mut rgba = vec![0u8; pixel_count * 4];
    let mut any_nonzero_alpha = false;
    let has_alpha_channel = (bit_count == 32 && compression == BI_RGB) || a_mask != 0;

    for src_y in 0..height as usize {
        let dst_y = if top_down {
            src_y
        } else {
            height as usize - 1 - src_y
        };
        let src_row = &dib[pixel_offset + src_y * row_stride..pixel_offset + (src_y + 1) * row_stride];
        let dst_row = &mut rgba[dst_y * width as usize * 4..(dst_y + 1) * width as usize * 4];

        match bit_count {
            32 => {
                for x in 0..width as usize {
                    let s = &src_row[x * 4..x * 4 + 4];
                    let d = &mut dst_row[x * 4..x * 4 + 4];
                    if compression == BI_RGB {
                        d[0] = s[2];
                        d[1] = s[1];
                        d[2] = s[0];
                        d[3] = s[3];
                    } else {
                        let px = u32::from_le_bytes([s[0], s[1], s[2], s[3]]);
                        d[0] = extract_masked_channel(px, r_mask);
                        d[1] = extract_masked_channel(px, g_mask);
                        d[2] = extract_masked_channel(px, b_mask);
                        d[3] = if a_mask != 0 {
                            extract_masked_channel(px, a_mask)
                        } else {
                            255
                        };
                    }
                    if d[3] != 0 {
                        any_nonzero_alpha = true;
                    }
                }
            }
            24 => {
                for x in 0..width as usize {
                    let s = &src_row[x * 3..x * 3 + 3];
                    let d = &mut dst_row[x * 4..x * 4 + 4];
                    d[0] = s[2];
                    d[1] = s[1];
                    d[2] = s[0];
                    d[3] = 255;
                }
            }
            16 => {
                for x in 0..width as usize {
                    let px = u16::from_le_bytes([src_row[x * 2], src_row[x * 2 + 1]]) as u32;
                    let d = &mut dst_row[x * 4..x * 4 + 4];
                    d[0] = extract_masked_channel(px, r_mask);
                    d[1] = extract_masked_channel(px, g_mask);
                    d[2] = extract_masked_channel(px, b_mask);
                    d[3] = if a_mask != 0 {
                        let a = extract_masked_channel(px, a_mask);
                        if a != 0 {
                            any_nonzero_alpha = true;
                        }
                        a
                    } else {
                        255
                    };
                }
            }
            8 => {
                let palette = &dib[palette_offset..palette_offset + palette_entries * 4];
                for x in 0..width as usize {
                    let idx = src_row[x] as usize;
                    let d = &mut dst_row[x * 4..x * 4 + 4];
                    if idx < palette_entries {
                        let p = &palette[idx * 4..idx * 4 + 4];
                        d[0] = p[2];
                        d[1] = p[1];
                        d[2] = p[0];
                        d[3] = 255;
                    } else {
                        d[3] = 255;
                    }
                }
            }
            _ => return None,
        }
    }

    // Many Windows GDI sources leave alpha bytes as 0 in 32bpp BI_RGB DIBs.
    if has_alpha_channel && !any_nonzero_alpha {
        for px in rgba.chunks_exact_mut(4) {
            px[3] = 255;
        }
    }

    Some((width, height, rgba))
}

fn encode_png_and_thumb(
    dib: &[u8],
    seq: u32,
    generation: u64,
) -> Option<CompressedImage> {
    let (width, height, rgba) = decode_dib_to_rgba(dib)?;

    let mut png_bytes = Vec::new();
    let encoder = PngEncoder::new_with_quality(
        &mut png_bytes,
        CompressionType::Fast,
        FilterType::Sub,
    );
    encoder
        .write_image(&rgba, width, height, image::ExtendedColorType::Rgba8)
        .ok()?;

    let img = ImageBuffer::<Rgba<u8>, Vec<u8>>::from_raw(width, height, rgba)?;
    let (tw, th) = if width >= height {
        let h = ((height as f64 / width as f64) * THUMB_SIZE as f64)
            .round()
            .clamp(1.0, THUMB_SIZE as f64) as u32;
        (THUMB_SIZE, h)
    } else {
        let w = ((width as f64 / height as f64) * THUMB_SIZE as f64)
            .round()
            .clamp(1.0, THUMB_SIZE as f64) as u32;
        (w, THUMB_SIZE)
    };
    let thumb = image::imageops::resize(&img, tw, th, image::imageops::FilterType::Triangle);
    let thumb_buf = SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(thumb.as_raw(), tw, th);

    Some(CompressedImage {
        seq,
        generation,
        width,
        height,
        png_bytes,
        thumb_buf,
    })
}

fn classify_text(text: &str) -> ClipKind {
    let trimmed = text.trim();
    let is_http = trimmed
        .get(..7)
        .is_some_and(|p| p.eq_ignore_ascii_case("http://"))
        || trimmed
            .get(..8)
            .is_some_and(|p| p.eq_ignore_ascii_case("https://"));
    if is_http && !trimmed.contains(char::is_whitespace) {
        return ClipKind::Link;
    }

    let cli_prefixes = [
        "cargo ", "git ", "npm ", "pnpm ", "yarn ", "bun ", "pip ", "python ", "rustc ",
        "rustup ", "docker ", "kubectl ", "curl ", "wget ", "pwsh ", "powershell ", "winget ",
        "ssh ", "scp ", "cd ", "ls ", "mkdir ", "./", ".\\",
    ];
    if cli_prefixes
        .iter()
        .any(|prefix| trimmed.starts_with(prefix))
    {
        return ClipKind::Code;
    }

    let code_markers = [
        "=>", "::", "->", "&&", "||", "!=", "==", ";\n", ";\r\n", "\n    ", "\n\t", "fn ",
        "pub fn ", "impl ", "struct ", "enum ", "const ", "let ", "import ", "export ",
        "function ", "def ", "class ", "SELECT ", "FROM ", "WHERE ",
    ];
    if code_markers.iter().any(|m| trimmed.contains(m))
        || (trimmed.starts_with('{') && trimmed.ends_with('}'))
        || (trimmed.starts_with('[') && trimmed.ends_with(']') && trimmed.contains('{'))
    {
        return ClipKind::Code;
    }

    ClipKind::Text
}

fn make_single_line_preview(text: &str) -> String {
    let mut out = String::with_capacity(text.len().min(MAX_PREVIEW_CHARS + 4));
    let mut chars = 0usize;
    let mut prev_ws = true;
    let mut truncated = false;

    for ch in text.chars() {
        if ch.is_whitespace() {
            if !prev_ws {
                if chars >= MAX_PREVIEW_CHARS {
                    truncated = true;
                    break;
                }
                out.push(' ');
                chars += 1;
                prev_ws = true;
            }
        } else {
            if chars >= MAX_PREVIEW_CHARS {
                truncated = true;
                break;
            }
            out.push(ch);
            chars += 1;
            prev_ws = false;
        }
    }

    while out.ends_with(' ') {
        out.pop();
    }
    if truncated {
        out.push_str("...");
    }
    out
}

fn format_relative_time(captured_at: Instant, now: Instant) -> SharedString {
    let secs = now.saturating_duration_since(captured_at).as_secs();
    if secs < 60 {
        SharedString::from("Just now")
    } else if secs < 3600 {
        SharedString::from(format!("{}m ago", secs / 60))
    } else if secs < 86_400 {
        SharedString::from(format!("{}h ago", secs / 3600))
    } else {
        SharedString::from(format!("{}d ago", secs / 86_400))
    }
}

pub(crate) unsafe fn set_global_clipboard_data(format: u32, bytes: &[u8]) -> bool {
    let hmem: HANDLE = unsafe { GlobalAlloc(GMEM_MOVEABLE, bytes.len()) };
    if hmem.is_null() {
        return false;
    }
    let ptr = unsafe { GlobalLock(hmem) } as *mut u8;
    if ptr.is_null() {
        unsafe { GlobalFree(hmem) };
        return false;
    }
    unsafe {
        copy_nonoverlapping(bytes.as_ptr(), ptr, bytes.len());
        GlobalUnlock(hmem);
        if SetClipboardData(format, hmem).is_null() {
            GlobalFree(hmem);
            return false;
        }
    }
    true
}

fn write_text_to_clipboard(hwnd: HWND, text: &str) -> bool {
    let utf16: Vec<u16> = text.encode_utf16().chain(core::iter::once(0)).collect();
    let byte_slice = unsafe {
        core::slice::from_raw_parts(utf16.as_ptr().cast::<u8>(), utf16.len() * size_of::<u16>())
    };

    let Some(_guard) = open_clipboard_with_retry(hwnd) else {
        return false;
    };
    unsafe {
        if EmptyClipboard() == 0 {
            return false;
        }
        set_global_clipboard_data(CF_UNICODETEXT, byte_slice)
    }
}

fn write_png_as_dib_to_clipboard(hwnd: HWND, png_bytes: &[u8]) -> bool {
    let Ok(img) = image::load_from_memory_with_format(png_bytes, ImageFormat::Png) else {
        return false;
    };
    let rgba = img.into_rgba8();
    let width = rgba.width();
    let height = rgba.height();
    let pixel_bytes = (width as usize) * (height as usize) * 4;
    let header_size = size_of::<BITMAPINFOHEADER>();
    let mut dib = vec![0u8; header_size + pixel_bytes];

    let header = BITMAPINFOHEADER {
        biSize: header_size as u32,
        biWidth: width as i32,
        biHeight: height as i32, // Positive height = bottom-up DIB (broadest Win32 compatibility)
        biPlanes: 1,
        biBitCount: 32,
        biCompression: BI_RGB,
        biSizeImage: pixel_bytes as u32,
        biXPelsPerMeter: 0,
        biYPelsPerMeter: 0,
        biClrUsed: 0,
        biClrImportant: 0,
    };
    unsafe {
        copy_nonoverlapping(
            (&raw const header).cast::<u8>(),
            dib.as_mut_ptr(),
            header_size,
        );
    }

    let raw = rgba.as_raw();
    let row_bytes = width as usize * 4;
    for dst_y in 0..height as usize {
        let src_y = height as usize - 1 - dst_y;
        let src_row = &raw[src_y * row_bytes..(src_y + 1) * row_bytes];
        let dst_row = &mut dib[header_size + dst_y * row_bytes..header_size + (dst_y + 1) * row_bytes];
        for (s, d) in src_row.chunks_exact(4).zip(dst_row.chunks_exact_mut(4)) {
            d[0] = s[2];
            d[1] = s[1];
            d[2] = s[0];
            d[3] = s[3];
        }
    }

    let Some(_guard) = open_clipboard_with_retry(hwnd) else {
        return false;
    };
    unsafe {
        if EmptyClipboard() == 0 {
            return false;
        }
        set_global_clipboard_data(CF_DIB, &dib)
    }
}

thread_local! {
    static CLIPBOARD_UI: RefCell<Option<Weak<ClipboardController>>> = const { RefCell::new(None) };
}

pub struct ClipboardController {
    model: Rc<VecModel<ClipboardItem>>,
    entries: RefCell<Vec<ClipEntry>>,
    ignore_next_update: Cell<bool>,
    last_written_seq: Cell<Option<u32>>,
    last_processed_seq: Cell<Option<u32>>,
    clear_generation: Cell<u64>,
    refresh_timer_active: Cell<bool>,
    refresh_timer: Timer,
}

impl ClipboardController {
    pub fn new(app: &AppWindow) -> Rc<Self> {
        let model = Rc::new(VecModel::default());
        app.set_clipboard_items(ModelRc::from(model.clone()));
        let ctrl = Rc::new(Self {
            model,
            entries: RefCell::new(Vec::new()),
            ignore_next_update: Cell::new(false),
            last_written_seq: Cell::new(None),
            last_processed_seq: Cell::new(None),
            clear_generation: Cell::new(0),
            refresh_timer_active: Cell::new(false),
            refresh_timer: Timer::default(),
        });
        CLIPBOARD_UI.with(|cell| {
            *cell.borrow_mut() = Some(Rc::downgrade(&ctrl));
        });
        ctrl
    }

    /// Processes a pending `WM_CLIPBOARDUPDATE` signaled by `notch_wndproc`.
    pub fn poll_dirty_update(self: &Rc<Self>) {
        if !win32::take_clipboard_dirty() {
            return;
        }

        let seq = unsafe { GetClipboardSequenceNumber() };
        if self.ignore_next_update.replace(false)
            && (self.last_written_seq.get().is_none() || self.last_written_seq.get() == Some(seq))
        {
            self.last_processed_seq.set(Some(seq));
            return;
        }
        if self.last_processed_seq.get() == Some(seq) && seq != 0 {
            return;
        }

        let hwnd = win32::registered_clipboard_hwnd();
        enum ReadResult {
            Skip,
            Text(String),
            RawDib(Vec<u8>),
        }

        let result = {
            let Some(_guard) = open_clipboard_with_retry(hwnd) else {
                return;
            };
            unsafe {
                if should_ignore_clipboard() {
                    ReadResult::Skip
                } else if let Some(text) = read_unicode_text_capped() {
                    ReadResult::Text(text)
                } else if let Some(dib) = read_raw_dib_bytes() {
                    ReadResult::RawDib(dib)
                } else {
                    ReadResult::Skip
                }
            }
        };

        self.last_processed_seq.set(Some(seq));

        match result {
            ReadResult::Skip => {}
            ReadResult::Text(text) => self.push_text_entry(text),
            ReadResult::RawDib(dib) => {
                let generation = self.clear_generation.get();
                std::thread::spawn(move || {
                    let Some(encoded) = encode_png_and_thumb(&dib, seq, generation) else {
                        return;
                    };
                    drop(dib);
                    let _ = slint::invoke_from_event_loop(move || {
                        CLIPBOARD_UI.with(|cell| {
                            if let Some(ctrl) = cell.borrow().as_ref().and_then(|w| w.upgrade()) {
                                ctrl.push_image_entry(encoded);
                            }
                        });
                    });
                });
            }
        }
    }

    fn push_text_entry(&self, text: String) {
        let now = Instant::now();
        let mut entries = self.entries.borrow_mut();

        if let Some(existing_idx) = entries.iter().position(|e| match &e.payload {
            ClipPayload::Text(existing) => existing == &text,
            ClipPayload::ImagePng { .. } => false,
        }) {
            let mut entry = entries.remove(existing_idx);
            entry.captured_at = now;
            let row = ClipboardItem {
                text: SharedString::from(entry.preview.as_str()),
                time: SharedString::from("Just now"),
                kind: entry.kind as i32,
                is_code: entry.kind == ClipKind::Code,
                has_thumb: false,
                thumb: slint::Image::default(),
            };
            entries.insert(0, entry);
            self.model.remove(existing_idx);
            self.model.insert(0, row);
            return;
        }

        let kind = classify_text(&text);
        let preview = make_single_line_preview(&text);
        let row = ClipboardItem {
            text: SharedString::from(preview.as_str()),
            time: SharedString::from("Just now"),
            kind: kind as i32,
            is_code: kind == ClipKind::Code,
            has_thumb: false,
            thumb: slint::Image::default(),
        };
        entries.insert(
            0,
            ClipEntry {
                kind,
                preview,
                payload: ClipPayload::Text(text),
                captured_at: now,
            },
        );
        self.model.insert(0, row);

        while entries.len() > MAX_HISTORY_ENTRIES {
            entries.pop();
            let last = self.model.row_count().saturating_sub(1);
            self.model.remove(last);
        }
    }

    fn push_image_entry(&self, img: CompressedImage) {
        if img.generation != self.clear_generation.get()
            || self.last_written_seq.get() == Some(img.seq)
        {
            return;
        }

        let now = Instant::now();
        let mut entries = self.entries.borrow_mut();

        if let Some(existing_idx) = entries.iter().position(|e| match &e.payload {
            ClipPayload::ImagePng {
                png_bytes,
                width,
                height,
            } => *width == img.width && *height == img.height && png_bytes == &img.png_bytes,
            ClipPayload::Text(_) => false,
        }) {
            let mut entry = entries.remove(existing_idx);
            entry.captured_at = now;
            let mut row = self.model.row_data(existing_idx).unwrap_or_default();
            row.time = SharedString::from("Just now");
            entries.insert(0, entry);
            self.model.remove(existing_idx);
            self.model.insert(0, row);
            win32::trim_working_set();
            return;
        }

        let preview = format!("Screenshot ({}x{})", img.width, img.height);
        let row = ClipboardItem {
            text: SharedString::from(preview.as_str()),
            time: SharedString::from("Just now"),
            kind: ClipKind::Image as i32,
            is_code: false,
            has_thumb: true,
            thumb: slint::Image::from_rgba8(img.thumb_buf),
        };
        entries.insert(
            0,
            ClipEntry {
                kind: ClipKind::Image,
                preview,
                payload: ClipPayload::ImagePng {
                    png_bytes: img.png_bytes,
                    width: img.width,
                    height: img.height,
                },
                captured_at: now,
            },
        );
        self.model.insert(0, row);

        // Enforce max 3 stored images by evicting the oldest image entry.
        loop {
            let image_count = entries
                .iter()
                .filter(|e| e.kind == ClipKind::Image)
                .count();
            if image_count <= MAX_STORED_IMAGES {
                break;
            }
            if let Some(oldest_img_idx) = entries.iter().rposition(|e| e.kind == ClipKind::Image) {
                entries.remove(oldest_img_idx);
                self.model.remove(oldest_img_idx);
            } else {
                break;
            }
        }

        while entries.len() > MAX_HISTORY_ENTRIES {
            entries.pop();
            let last = self.model.row_count().saturating_sub(1);
            self.model.remove(last);
        }

        drop(entries);
        win32::trim_working_set();
    }

    /// Runs an app-initiated clipboard write while suppressing the resulting
    /// `WM_CLIPBOARDUPDATE` so the Clipboard tab does not re-capture our own write.
    pub fn run_suppressed_write<F: FnOnce(HWND) -> bool>(&self, f: F) -> bool {
        let hwnd = win32::registered_clipboard_hwnd();
        self.ignore_next_update.set(true);

        let ok = f(hwnd);
        if ok {
            let seq = unsafe { GetClipboardSequenceNumber() };
            self.last_written_seq.set(Some(seq));
            self.last_processed_seq.set(Some(seq));
        } else {
            self.ignore_next_update.set(false);
        }
        ok
    }

    pub fn write_text_suppressed(&self, text: &str) -> bool {
        self.run_suppressed_write(|hwnd| write_text_to_clipboard(hwnd, text))
    }

    pub fn write_entry_to_clipboard(&self, idx: usize) -> bool {
        let entries = self.entries.borrow();
        let Some(entry) = entries.get(idx) else {
            return false;
        };

        self.run_suppressed_write(|hwnd| match &entry.payload {
            ClipPayload::Text(text) => write_text_to_clipboard(hwnd, text),
            ClipPayload::ImagePng { png_bytes, .. } => {
                write_png_as_dib_to_clipboard(hwnd, png_bytes)
            }
        })
    }

    pub fn delete_entry(&self, idx: usize) {
        let mut entries = self.entries.borrow_mut();
        if idx >= entries.len() {
            return;
        }
        let was_image = entries[idx].kind == ClipKind::Image;
        entries.remove(idx);
        self.model.remove(idx);
        drop(entries);
        if was_image {
            win32::trim_working_set();
        }
    }

    pub fn clear(&self) {
        self.clear_generation
            .set(self.clear_generation.get().wrapping_add(1));
        self.entries.borrow_mut().clear();
        self.model.set_vec(Vec::new());
        win32::trim_working_set();
    }

    pub fn refresh_timestamps(&self) {
        let entries = self.entries.borrow();
        if entries.is_empty() {
            return;
        }
        let now = Instant::now();
        for (idx, entry) in entries.iter().enumerate() {
            let rel = format_relative_time(entry.captured_at, now);
            if let Some(mut row) = self.model.row_data(idx) {
                if row.time != rel {
                    row.time = rel;
                    self.model.set_row_data(idx, row);
                }
            }
        }
    }

    /// Keeps the relative-timestamp refresh timer active ONLY while the notch
    /// is visible, expanded, and on the Clipboard tab (`active_tab == 5`).
    pub fn sync_timer(self: &Rc<Self>, app: &AppWindow) {
        let should_run =
            app.get_is_notch_visible() && app.get_is_expanded() && app.get_active_tab() == 5;
        if should_run {
            self.refresh_timestamps();
            if !self.refresh_timer_active.get() {
                self.refresh_timer_active.set(true);
                let weak_app = app.as_weak();
                let weak_ctrl = Rc::downgrade(self);
                self.refresh_timer
                    .start(TimerMode::Repeated, Duration::from_secs(15), move || {
                        let Some(app) = weak_app.upgrade() else {
                            return;
                        };
                        let Some(ctrl) = weak_ctrl.upgrade() else {
                            return;
                        };
                        if !app.get_is_notch_visible()
                            || !app.get_is_expanded()
                            || app.get_active_tab() != 5
                        {
                            ctrl.refresh_timer_active.set(false);
                            ctrl.refresh_timer.stop();
                            return;
                        }
                        ctrl.refresh_timestamps();
                    });
            }
        } else if self.refresh_timer_active.get() {
            self.refresh_timer_active.set(false);
            self.refresh_timer.stop();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_links_code_and_plain_text() {
        assert_eq!(
            classify_text("https://github.com/slint-ui/slint") as u8,
            ClipKind::Link as u8
        );
        assert_eq!(
            classify_text("  http://localhost:8080/health  ") as u8,
            ClipKind::Link as u8
        );
        assert_eq!(
            classify_text("cargo run --release") as u8,
            ClipKind::Code as u8
        );
        assert_eq!(
            classify_text("fn main() {\n    println!(\"hi\");\n}") as u8,
            ClipKind::Code as u8
        );
        assert_eq!(
            classify_text("Meet at 6:30 PM near the main gate") as u8,
            ClipKind::Text as u8
        );
    }

    #[test]
    fn truncates_utf8_and_single_line_preview() {
        let multi = "🦀".repeat(70_000); // 280,000 bytes
        let capped = truncate_utf8_bytes(multi, MAX_TEXT_BYTES);
        assert!(capped.len() <= MAX_TEXT_BYTES);
        assert!(capped.is_char_boundary(capped.len()));

        let preview = make_single_line_preview("  hello\r\n\tworld   from   taskpill  ");
        assert_eq!(preview, "hello world from taskpill");

        let long = "a".repeat(200);
        let long_prev = make_single_line_preview(&long);
        assert_eq!(long_prev.len(), MAX_PREVIEW_CHARS + 3);
        assert!(long_prev.ends_with("..."));
    }

    #[test]
    fn decodes_bottom_up_24bpp_and_32bpp_dib_and_encodes_png() {
        // 3x2 24bpp bottom-up DIB (stride = ((3*24+31)/32)*4 = 12 bytes)
        let mut dib = Vec::new();
        let hdr = BITMAPINFOHEADER {
            biSize: 40,
            biWidth: 3,
            biHeight: 2,
            biPlanes: 1,
            biBitCount: 24,
            biCompression: BI_RGB,
            biSizeImage: 24,
            biXPelsPerMeter: 0,
            biYPelsPerMeter: 0,
            biClrUsed: 0,
            biClrImportant: 0,
        };
        unsafe {
            let hdr_bytes =
                core::slice::from_raw_parts((&raw const hdr).cast::<u8>(), size_of::<BITMAPINFOHEADER>());
            dib.extend_from_slice(hdr_bytes);
        }
        // Bottom row (y = 1): BGR pixels + 3 bytes padding
        dib.extend_from_slice(&[10, 20, 30, 40, 50, 60, 70, 80, 90, 0, 0, 0]);
        // Top row (y = 0): BGR pixels + 3 bytes padding
        dib.extend_from_slice(&[1, 2, 3, 4, 5, 6, 7, 8, 9, 0, 0, 0]);

        let (w, h, rgba) = decode_dib_to_rgba(&dib).expect("24bpp DIB should decode");
        assert_eq!((w, h), (3, 2));
        // Top-left pixel (0, 0) was BGR (1,2,3) -> RGBA (3,2,1,255)
        assert_eq!(&rgba[0..4], &[3, 2, 1, 255]);
        // Bottom-left pixel (0, 1) was BGR (10,20,30) -> RGBA (30,20,10,255)
        assert_eq!(&rgba[12..16], &[30, 20, 10, 255]);

        let encoded = encode_png_and_thumb(&dib, 42, 0).expect("PNG encoding should succeed");
        assert_eq!((encoded.width, encoded.height), (3, 2));
        assert!(!encoded.png_bytes.is_empty());
        let decoded = image::load_from_memory_with_format(&encoded.png_bytes, ImageFormat::Png)
            .expect("encoded PNG should decode");
        assert_eq!((decoded.width(), decoded.height()), (3, 2));
    }

    #[test]
    fn formats_relative_times() {
        let now = Instant::now();
        assert_eq!(format_relative_time(now, now), "Just now");
        assert_eq!(
            format_relative_time(now - Duration::from_secs(125), now),
            "2m ago"
        );
        assert_eq!(
            format_relative_time(now - Duration::from_secs(7200), now),
            "2h ago"
        );
    }
}

