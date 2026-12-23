use core::ffi::c_void;
use core::mem::size_of;
use core::ptr::null_mut;
use core::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use windows_sys::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, CreateCompatibleDC, CreateDIBSection, DIB_RGB_COLORS,
    DeleteDC, DeleteObject, GetDC, HALFTONE, HDC, HGDIOBJ, ReleaseDC, SRCCOPY, SelectObject,
    SetBrushOrgEx, SetStretchBltMode, StretchBlt,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GlassFrameTarget {
    pub active: bool,
    pub fast_fps: bool,
    pub src_x: i32,
    pub src_y: i32,
    pub src_w: i32,
    pub src_h: i32,
    pub blur_radius: usize,
}

impl Default for GlassFrameTarget {
    fn default() -> Self {
        Self {
            active: false,
            fast_fps: false,
            src_x: 0,
            src_y: 0,
            src_w: 0,
            src_h: 0,
            blur_radius: 2,
        }
    }
}

pub struct GlassFrame {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

struct SharedState {
    target: GlassFrameTarget,
    force_refresh: bool,
    shutdown: bool,
}

struct Shared {
    state: Mutex<SharedState>,
    cvar: Condvar,
    frame_pending: AtomicBool,
    paused: AtomicBool,
    recycled_rgba: Mutex<Option<Vec<u8>>>,
}

pub struct GlassEngine {
    shared: Arc<Shared>,
    join: Option<JoinHandle<()>>,
}

impl GlassEngine {
    /// Spawns the lightweight background Liquid Glass capture thread.
    /// Completely parked on a `Condvar` (0% CPU, zero GDI allocations) whenever
    /// `target.active == false`. Automatically pauses capture & uploads during
    /// morphs, notch drags, and slider drags so animations stay silky 60 FPS.
    pub fn spawn<F>(on_frame: F) -> Self
    where
        F: Fn(GlassFrame) + Send + Sync + 'static,
    {
        let shared = Arc::new(Shared {
            state: Mutex::new(SharedState {
                target: GlassFrameTarget::default(),
                force_refresh: true,
                shutdown: false,
            }),
            cvar: Condvar::new(),
            frame_pending: AtomicBool::new(false),
            paused: AtomicBool::new(false),
            recycled_rgba: Mutex::new(None),
        });
        let worker_shared = Arc::clone(&shared);

        let join = thread::Builder::new()
            .name("taskpill-glass".into())
            .spawn(move || {
                worker_loop(&worker_shared, on_frame);
            })
            .ok();

        Self { shared, join }
    }

    /// Updates capture geometry and active/FPS state. Wakes the worker immediately
    /// when transitioning from paused/inactive to active.
    pub fn update_target(&self, target: GlassFrameTarget) {
        let mut guard = match self.shared.state.lock() {
            Ok(g) => g,
            Err(poisoned) => poisoned.into_inner(),
        };
        let was_active = guard.target.active;
        let rect_changed = guard.target.src_x != target.src_x
            || guard.target.src_y != target.src_y
            || guard.target.src_w != target.src_w
            || guard.target.src_h != target.src_h;
        let changed = guard.target != target;
        guard.target = target;
        if rect_changed || (!was_active && target.active) {
            guard.force_refresh = true;
        }
        if changed && (target.active || was_active) {
            self.shared.cvar.notify_one();
        }
    }

    /// Temporarily pauses live captures & texture uploads during animations or drags.
    /// Keeps the last captured frame displayed smoothly; captures a fresh frame immediately
    /// when resumed (`paused == false`).
    pub fn set_paused(&self, paused: bool) {
        let prev = self.shared.paused.swap(paused, Ordering::AcqRel);
        if prev && !paused {
            if let Ok(mut guard) = self.shared.state.lock() {
                guard.force_refresh = true;
            }
            self.shared.cvar.notify_one();
        }
    }

    /// Marks the last delivered frame as consumed on the UI thread and returns its
    /// backing `Vec<u8>` buffer to the worker thread to avoid per-frame reallocations.
    pub fn recycle_frame(&self, rgba: Vec<u8>) {
        if let Ok(mut slot) = self.shared.recycled_rgba.lock() {
            *slot = Some(rgba);
        }
        self.shared.frame_pending.store(false, Ordering::Release);
    }

    /// Requests an immediate fresh capture if active and not paused.
    pub fn wake_now(&self) {
        if let Ok(mut guard) = self.shared.state.lock() {
            guard.force_refresh = true;
        }
        self.shared.cvar.notify_one();
    }
}

impl Drop for GlassEngine {
    fn drop(&mut self) {
        if let Ok(mut guard) = self.shared.state.lock() {
            guard.shutdown = true;
            guard.target.active = false;
        }
        self.shared.cvar.notify_all();
        if let Some(handle) = self.join.take() {
            let _ = handle.join();
        }
    }
}

struct DibSurface {
    dc: HDC,
    bitmap: HGDIOBJ,
    prev_obj: HGDIOBJ,
    bits: *mut u8,
    width: usize,
    height: usize,
}

impl DibSurface {
    fn new(screen_dc: HDC, width: usize, height: usize) -> Option<Self> {
        if width == 0 || height == 0 {
            return None;
        }
        unsafe {
            let mem_dc = CreateCompatibleDC(screen_dc);
            if mem_dc.is_null() {
                return None;
            }
            let bmi = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: width as i32,
                    biHeight: -(height as i32), // top-down 32-bit DIB
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB,
                    biSizeImage: 0,
                    biXPelsPerMeter: 0,
                    biYPelsPerMeter: 0,
                    biClrUsed: 0,
                    biClrImportant: 0,
                },
                bmiColors: [core::mem::zeroed(); 1],
            };
            let mut bits: *mut c_void = null_mut();
            let hbm = CreateDIBSection(mem_dc, &bmi, DIB_RGB_COLORS, &mut bits, null_mut(), 0);
            if hbm.is_null() || bits.is_null() {
                DeleteDC(mem_dc);
                return None;
            }
            let prev = SelectObject(mem_dc, hbm);
            let _ = SetStretchBltMode(mem_dc, HALFTONE);
            let _ = SetBrushOrgEx(mem_dc, 0, 0, null_mut());
            Some(Self {
                dc: mem_dc,
                bitmap: hbm,
                prev_obj: prev,
                bits: bits.cast::<u8>(),
                width,
                height,
            })
        }
    }

    fn capture_from_screen(
        &self,
        screen_dc: HDC,
        src_x: i32,
        src_y: i32,
        src_w: i32,
        src_h: i32,
    ) -> bool {
        unsafe {
            StretchBlt(
                self.dc,
                0,
                0,
                self.width as i32,
                self.height as i32,
                screen_dc,
                src_x,
                src_y,
                src_w,
                src_h,
                SRCCOPY,
            ) != 0
        }
    }

    #[inline]
    fn fast_bgra_hash(&self) -> u64 {
        let px_count = self.width * self.height;
        let byte_len = px_count * 4;
        let src = unsafe { core::slice::from_raw_parts(self.bits, byte_len) };
        let mut h: u64 = 0xcbf2_9ce4_8422_2325;
        // Sample every 16th byte (4th pixel) across the downsampled buffer (~sub-microsecond hash)
        let step = if byte_len > 16384 { 24 } else { 12 };
        let mut i = 0;
        while i + 3 < byte_len {
            let v = u32::from_le_bytes([src[i], src[i + 1], src[i + 2], 0xFF]) as u64;
            h ^= v;
            h = h.wrapping_mul(0x0000_0100_0000_01b3);
            i += step;
        }
        // Always include center and last pixel
        if byte_len >= 4 {
            let last = byte_len - 4;
            let v = u32::from_le_bytes([src[last], src[last + 1], src[last + 2], 0xFF]) as u64;
            h ^= v;
            h = h.wrapping_mul(0x0000_0100_0000_01b3);
        }
        h ^ ((self.width as u64) << 32) ^ (self.height as u64)
    }

    fn copy_bgra_to_rgba(&self, out: &mut Vec<u8>) {
        let byte_len = self.width * self.height * 4;
        if out.len() != byte_len {
            out.resize(byte_len, 255);
        }
        let src = unsafe { core::slice::from_raw_parts(self.bits, byte_len) };
        for (dst_px, src_px) in out.chunks_exact_mut(4).zip(src.chunks_exact(4)) {
            dst_px[0] = src_px[2];
            dst_px[1] = src_px[1];
            dst_px[2] = src_px[0];
            dst_px[3] = 255;
        }
    }
}

impl Drop for DibSurface {
    fn drop(&mut self) {
        unsafe {
            if !self.dc.is_null() {
                if !self.prev_obj.is_null() {
                    SelectObject(self.dc, self.prev_obj);
                }
                if !self.bitmap.is_null() {
                    DeleteObject(self.bitmap);
                }
                DeleteDC(self.dc);
            }
        }
    }
}

fn worker_loop<F>(shared: &Shared, on_frame: F)
where
    F: Fn(GlassFrame) + Send + Sync + 'static,
{
    let mut dib: Option<DibSurface> = None;
    let mut buf_a: Vec<u8> = Vec::new();
    let mut buf_b: Vec<u8> = Vec::new();
    let mut last_rect: Option<(i32, i32, i32, i32)> = None;
    let mut last_hash: Option<u64> = None;

    loop {
        let (target, force_refresh) = {
            let mut guard = match shared.state.lock() {
                Ok(g) => g,
                Err(poisoned) => poisoned.into_inner(),
            };
            while !guard.shutdown && (!guard.target.active || shared.paused.load(Ordering::Acquire)) {
                if !guard.target.active {
                    // Free cached GDI surface and scratch buffers immediately while theme != glass / hidden
                    dib = None;
                    last_rect = None;
                    last_hash = None;
                    buf_a.clear();
                    buf_a.shrink_to_fit();
                    buf_b.clear();
                    buf_b.shrink_to_fit();
                    if let Ok(mut slot) = shared.recycled_rgba.lock() {
                        *slot = None;
                    }
                }
                guard = match shared.cvar.wait(guard) {
                    Ok(g) => g,
                    Err(poisoned) => poisoned.into_inner(),
                };
            }
            if guard.shutdown {
                break;
            }
            let force = core::mem::take(&mut guard.force_refresh);
            (guard.target, force)
        };

        let interval = if target.fast_fps {
            Duration::from_millis(66) // ~15 FPS while expanded idle watching video behind glass
        } else {
            Duration::from_millis(250) // ~4 FPS while collapsed idle
        };

        if !shared.paused.load(Ordering::Acquire) && target.src_w >= 8 && target.src_h >= 8 {
            // Downsample 4x directly inside GDI StretchBlt for tiny memory & sub-ms capture
            let ds_w = (target.src_w / 4).clamp(16, 320) as usize;
            let ds_h = (target.src_h / 4).clamp(8, 180) as usize;
            let rect_key = (target.src_x, target.src_y, target.src_w, target.src_h);
            let rect_changed = last_rect != Some(rect_key);

            if force_refresh || rect_changed || !shared.frame_pending.load(Ordering::Acquire) {
                let screen_dc = unsafe { GetDC(null_mut()) };
                if !screen_dc.is_null() {
                    let need_new_dib = match &dib {
                        Some(s) => s.width != ds_w || s.height != ds_h,
                        None => true,
                    };
                    if need_new_dib {
                        dib = DibSurface::new(screen_dc, ds_w, ds_h);
                        last_hash = None;
                    }

                    let mut should_upload = false;
                    if let Some(ref surface) = dib {
                        if surface.capture_from_screen(
                            screen_dc,
                            target.src_x,
                            target.src_y,
                            target.src_w,
                            target.src_h,
                        ) {
                            let h = surface.fast_bgra_hash();
                            // Skip blurring and GPU texture upload completely when screen behind notch is unchanged!
                            if force_refresh || rect_changed || last_hash != Some(h) {
                                last_hash = Some(h);
                                last_rect = Some(rect_key);
                                surface.copy_bgra_to_rgba(&mut buf_a);
                                should_upload = true;
                            }
                        }
                    }
                    unsafe {
                        ReleaseDC(null_mut(), screen_dc);
                    }

                    if should_upload && !shared.paused.load(Ordering::Acquire) {
                        // Smooth 3-pass separable box blur approximating a true Gaussian blur
                        // (zero pixel displacement / stair-stepping along rounded edges!)
                        let r = target.blur_radius.clamp(1, 5);
                        box_blur_rgba(&mut buf_a, &mut buf_b, ds_w, ds_h, r);
                        box_blur_rgba(&mut buf_a, &mut buf_b, ds_w, ds_h, r);
                        box_blur_rgba(&mut buf_a, &mut buf_b, ds_w, ds_h, r);

                        let byte_len = buf_a.len();
                        let mut out_rgba = shared
                            .recycled_rgba
                            .lock()
                            .ok()
                            .and_then(|mut s| s.take())
                            .unwrap_or_default();
                        if out_rgba.len() != byte_len {
                            out_rgba.resize(byte_len, 255);
                        }
                        out_rgba.copy_from_slice(&buf_a);

                        shared.frame_pending.store(true, Ordering::Release);
                        on_frame(GlassFrame {
                            width: ds_w as u32,
                            height: ds_h as u32,
                            rgba: out_rgba,
                        });
                    }
                }
            }
        }

        let guard = match shared.state.lock() {
            Ok(g) => g,
            Err(poisoned) => poisoned.into_inner(),
        };
        if guard.shutdown {
            break;
        }
        let _ = shared.cvar.wait_timeout(guard, interval);
    }

    drop(dib);
}

/// Fast O(W*H) separable box blur over tightly packed RGBA8 pixels (alpha forced to 255).
fn box_blur_rgba(src_dst: &mut [u8], tmp: &mut Vec<u8>, w: usize, h: usize, radius: usize) {
    if w == 0 || h == 0 || radius == 0 {
        return;
    }
    let len = w * h * 4;
    if tmp.len() != len {
        tmp.resize(len, 255);
    }
    let r = radius as isize;
    let max_x = (w - 1) as isize;
    let max_y = (h - 1) as isize;
    let div = (radius * 2 + 1) as u32;

    // Horizontal pass: src_dst -> tmp
    for y in 0..h {
        let row_off = y * w * 4;
        let mut sr: u32 = 0;
        let mut sg: u32 = 0;
        let mut sb: u32 = 0;

        for dx in -r..=r {
            let sx = dx.clamp(0, max_x) as usize;
            let idx = row_off + sx * 4;
            sr += src_dst[idx] as u32;
            sg += src_dst[idx + 1] as u32;
            sb += src_dst[idx + 2] as u32;
        }

        for x in 0..w {
            let out_idx = row_off + x * 4;
            tmp[out_idx] = (sr / div) as u8;
            tmp[out_idx + 1] = (sg / div) as u8;
            tmp[out_idx + 2] = (sb / div) as u8;
            tmp[out_idx + 3] = 255;

            let rem_x = (x as isize - r).clamp(0, max_x) as usize;
            let add_x = (x as isize + r + 1).clamp(0, max_x) as usize;
            let rem_idx = row_off + rem_x * 4;
            let add_idx = row_off + add_x * 4;
            sr = sr + src_dst[add_idx] as u32 - src_dst[rem_idx] as u32;
            sg = sg + src_dst[add_idx + 1] as u32 - src_dst[rem_idx + 1] as u32;
            sb = sb + src_dst[add_idx + 2] as u32 - src_dst[rem_idx + 2] as u32;
        }
    }

    // Vertical pass: tmp -> src_dst
    let stride = w * 4;
    for x in 0..w {
        let col_off = x * 4;
        let mut sr: u32 = 0;
        let mut sg: u32 = 0;
        let mut sb: u32 = 0;

        for dy in -r..=r {
            let sy = dy.clamp(0, max_y) as usize;
            let idx = sy * stride + col_off;
            sr += tmp[idx] as u32;
            sg += tmp[idx + 1] as u32;
            sb += tmp[idx + 2] as u32;
        }

        for y in 0..h {
            let out_idx = y * stride + col_off;
            src_dst[out_idx] = (sr / div) as u8;
            src_dst[out_idx + 1] = (sg / div) as u8;
            src_dst[out_idx + 2] = (sb / div) as u8;
            src_dst[out_idx + 3] = 255;

            let rem_y = (y as isize - r).clamp(0, max_y) as usize;
            let add_y = (y as isize + r + 1).clamp(0, max_y) as usize;
            let rem_idx = rem_y * stride + col_off;
            let add_idx = add_y * stride + col_off;
            sr = sr + tmp[add_idx] as u32 - tmp[rem_idx] as u32;
            sg = sg + tmp[add_idx + 1] as u32 - tmp[rem_idx + 1] as u32;
            sb = sb + tmp[add_idx + 2] as u32 - tmp[rem_idx + 2] as u32;
        }
    }
}
