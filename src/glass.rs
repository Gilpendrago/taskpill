use core::ffi::c_void;
use core::mem::size_of;
use core::ptr::null_mut;
use core::sync::atomic::{AtomicBool, Ordering};
use std::path::PathBuf;
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, SystemTime};

use windows_sys::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, CreateCompatibleDC, CreateDIBSection, DIB_RGB_COLORS,
    DeleteDC, DeleteObject, GetDC, HALFTONE, HDC, HGDIOBJ, ReleaseDC, SRCCOPY, SelectObject,
    SetBrushOrgEx, SetStretchBltMode, StretchBlt,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GlassFrameTarget {
    pub active: bool,
    /// When `true`, refracts from the cached desktop wallpaper so `WDA_NONE` stays active
    /// and the Liquid Glass notch is 100% visible in screenshots & screen recordings.
    /// When `false`, uses live behind-window GDI capture with `WDA_EXCLUDEFROMCAPTURE`.
    pub wallpaper_mode: bool,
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
            wallpaper_mode: true,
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

struct WallpaperCache {
    path: PathBuf,
    mtime: Option<SystemTime>,
    mon_w: i32,
    mon_h: i32,
    cache_w: usize,
    cache_h: usize,
    rgba: Vec<u8>,
    generation: u64,
}

fn resolve_wallpaper_path() -> Option<PathBuf> {
    if let Some(p) = crate::win32::get_wallpaper_path() {
        let pb = PathBuf::from(p);
        if pb.is_file() {
            return Some(pb);
        }
    }
    if let Some(appdata) = std::env::var_os("APPDATA") {
        let transcoded = PathBuf::from(appdata)
            .join("Microsoft")
            .join("Windows")
            .join("Themes")
            .join("TranscodedWallpaper");
        if transcoded.is_file() {
            return Some(transcoded);
        }
    }
    None
}

fn build_fallback_wallpaper(cache_w: usize, cache_h: usize) -> Vec<u8> {
    let mut out = vec![0u8; cache_w * cache_h * 4];
    for y in 0..cache_h {
        let ty = (y as f32) / (cache_h.max(1) as f32);
        for x in 0..cache_w {
            let tx = (x as f32) / (cache_w.max(1) as f32);
            let r = (22.0 + 34.0 * tx + 14.0 * (1.0 - ty)).clamp(0.0, 255.0) as u8;
            let g = (38.0 + 28.0 * (1.0 - tx) + 22.0 * ty).clamp(0.0, 255.0) as u8;
            let b = (68.0 + 48.0 * (1.0 - ty) + 24.0 * tx).clamp(0.0, 255.0) as u8;
            let idx = (y * cache_w + x) * 4;
            out[idx] = r;
            out[idx + 1] = g;
            out[idx + 2] = b;
            out[idx + 3] = 255;
        }
    }
    out
}

fn load_cover_scaled_wallpaper(path: &PathBuf, cache_w: usize, cache_h: usize) -> Vec<u8> {
    let Ok(bytes) = std::fs::read(path) else {
        return build_fallback_wallpaper(cache_w, cache_h);
    };
    let Ok(img) = image::load_from_memory(&bytes) else {
        return build_fallback_wallpaper(cache_w, cache_h);
    };
    let rgb = img.to_rgba8();
    let (iw, ih) = (rgb.width() as usize, rgb.height() as usize);
    if iw == 0 || ih == 0 {
        return build_fallback_wallpaper(cache_w, cache_h);
    }

    // Aspect-fill (cover) crop centered to match primary monitor aspect ratio cleanly
    let dst_aspect = (cache_w as f64) / (cache_h as f64);
    let src_aspect = (iw as f64) / (ih as f64);
    let (crop_x, crop_y, crop_w, crop_h) = if src_aspect > dst_aspect {
        let cw = ((ih as f64) * dst_aspect).round() as usize;
        let cx = (iw.saturating_sub(cw)) / 2;
        (cx, 0usize, cw.max(1), ih)
    } else {
        let ch = ((iw as f64) / dst_aspect).round() as usize;
        let cy = (ih.saturating_sub(ch)) / 2;
        (0usize, cy, iw, ch.max(1))
    };

    let cropped = image::imageops::crop_imm(
        &rgb,
        crop_x as u32,
        crop_y as u32,
        crop_w as u32,
        crop_h as u32,
    )
    .to_image();
    let resized = image::imageops::resize(
        &cropped,
        cache_w as u32,
        cache_h as u32,
        image::imageops::FilterType::Triangle,
    );
    resized.into_raw()
}

fn ensure_wallpaper_cache(
    cache: &mut Option<WallpaperCache>,
    next_gen: &mut u64,
    mon_w: i32,
    mon_h: i32,
) -> bool {
    let mw = mon_w.max(640);
    let mh = mon_h.max(360);
    let path = resolve_wallpaper_path().unwrap_or_default();
    let mtime = if !path.as_os_str().is_empty() {
        std::fs::metadata(&path).and_then(|m| m.modified()).ok()
    } else {
        None
    };

    if let Some(c) = cache.as_ref() {
        if c.path == path && c.mtime == mtime && c.mon_w == mw && c.mon_h == mh {
            return false;
        }
    }

    let cache_w = ((mw / 4) as usize).clamp(160, 960);
    let cache_h = ((mh / 4) as usize).clamp(90, 540);
    let rgba = if !path.as_os_str().is_empty() {
        load_cover_scaled_wallpaper(&path, cache_w, cache_h)
    } else {
        build_fallback_wallpaper(cache_w, cache_h)
    };
    *next_gen = next_gen.wrapping_add(1);
    *cache = Some(WallpaperCache {
        path,
        mtime,
        mon_w: mw,
        mon_h: mh,
        cache_w,
        cache_h,
        rgba,
        generation: *next_gen,
    });
    true
}

fn sample_wallpaper_rect_into(
    wp: &WallpaperCache,
    src_x: i32,
    src_y: i32,
    src_w: i32,
    src_h: i32,
    out_w: usize,
    out_h: usize,
    out: &mut Vec<u8>,
) {
    let needed = out_w * out_h * 4;
    if out.len() != needed {
        out.resize(needed, 255);
    }
    let mw = wp.mon_w.max(1) as f32;
    let mh = wp.mon_h.max(1) as f32;
    let cw_max = (wp.cache_w.saturating_sub(1)) as f32;
    let ch_max = (wp.cache_h.saturating_sub(1)) as f32;
    let stride = wp.cache_w * 4;

    // Wrap coordinates cleanly onto [0, mon_w) x [0, mon_h) so secondary monitors also refract smoothly
    let sx0 = src_x.rem_euclid(wp.mon_w.max(1)) as f32;
    let sy0 = src_y.rem_euclid(wp.mon_h.max(1)) as f32;
    let sw = src_w.max(1) as f32;
    let sh = src_h.max(1) as f32;

    for dy in 0..out_h {
        let v = ((sy0 + ((dy as f32 + 0.5) / out_h as f32) * sh) / mh).clamp(0.0, 1.0);
        let fy = (v * ch_max).clamp(0.0, ch_max);
        let y0 = fy.floor() as usize;
        let y1 = (y0 + 1).min(wp.cache_h.saturating_sub(1));
        let wy = fy - (y0 as f32);

        for dx in 0..out_w {
            let u = ((sx0 + ((dx as f32 + 0.5) / out_w as f32) * sw) / mw).clamp(0.0, 1.0);
            let fx = (u * cw_max).clamp(0.0, cw_max);
            let x0 = fx.floor() as usize;
            let x1 = (x0 + 1).min(wp.cache_w.saturating_sub(1));
            let wx = fx - (x0 as f32);

            let i00 = y0 * stride + x0 * 4;
            let i10 = y0 * stride + x1 * 4;
            let i01 = y1 * stride + x0 * 4;
            let i11 = y1 * stride + x1 * 4;

            let out_idx = (dy * out_w + dx) * 4;
            for c in 0..3 {
                let top = wp.rgba[i00 + c] as f32 * (1.0 - wx) + wp.rgba[i10 + c] as f32 * wx;
                let bot = wp.rgba[i01 + c] as f32 * (1.0 - wx) + wp.rgba[i11 + c] as f32 * wx;
                let val = top * (1.0 - wy) + bot * wy;
                out[out_idx + c] = val.round().clamp(0.0, 255.0) as u8;
            }
            out[out_idx + 3] = 255;
        }
    }
}

fn worker_loop<F>(shared: &Shared, on_frame: F)
where
    F: Fn(GlassFrame) + Send + Sync + 'static,
{
    let mut dib: Option<DibSurface> = None;
    let mut wp_cache: Option<WallpaperCache> = None;
    let mut wp_gen: u64 = 0;
    let mut buf_a: Vec<u8> = Vec::new();
    let mut buf_b: Vec<u8> = Vec::new();
    let mut last_rect: Option<(i32, i32, i32, i32)> = None;
    let mut last_hash: Option<u64> = None;
    let mut last_mode: Option<bool> = None;
    let mut last_wp_upload_key: Option<((i32, i32, i32, i32), usize, u64)> = None;

    loop {
        let (target, force_refresh) = {
            let mut guard = match shared.state.lock() {
                Ok(g) => g,
                Err(poisoned) => poisoned.into_inner(),
            };
            while !guard.shutdown && (!guard.target.active || shared.paused.load(Ordering::Acquire)) {
                if !guard.target.active {
                    // Free cached GDI surface, wallpaper cache, and scratch buffers while theme != glass / hidden
                    dib = None;
                    wp_cache = None;
                    last_rect = None;
                    last_hash = None;
                    last_mode = None;
                    last_wp_upload_key = None;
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

        let mode_changed = last_mode != Some(target.wallpaper_mode);
        if mode_changed {
            last_mode = Some(target.wallpaper_mode);
            last_rect = None;
            last_hash = None;
            last_wp_upload_key = None;
            if target.wallpaper_mode {
                dib = None;
            } else {
                wp_cache = None;
            }
        }
        let eff_force = force_refresh || mode_changed;

        let interval = if target.wallpaper_mode {
            // Wallpaper mode only checks for external wallpaper file changes (~1.5s, 0% CPU when unchanged)
            Duration::from_millis(1500)
        } else if target.fast_fps {
            Duration::from_millis(66) // ~15 FPS while expanded idle watching video behind glass
        } else {
            Duration::from_millis(250) // ~4 FPS while collapsed idle
        };

        if !shared.paused.load(Ordering::Acquire) && target.src_w >= 8 && target.src_h >= 8 {
            // Downsample 4x for tiny memory & sub-ms blur
            let ds_w = (target.src_w / 4).clamp(16, 320) as usize;
            let ds_h = (target.src_h / 4).clamp(8, 180) as usize;
            let rect_key = (target.src_x, target.src_y, target.src_w, target.src_h);
            let rect_changed = last_rect != Some(rect_key);

            if target.wallpaper_mode {
                let (_, _, mon_w, mon_h) = crate::win32::primary_monitor_rect();
                let wp_updated = ensure_wallpaper_cache(&mut wp_cache, &mut wp_gen, mon_w, mon_h);
                if let Some(ref wp) = wp_cache {
                    let r = target.blur_radius.clamp(1, 5);
                    let upload_key = (rect_key, r, wp.generation);
                    if eff_force || wp_updated || last_wp_upload_key != Some(upload_key) {
                        sample_wallpaper_rect_into(
                            wp,
                            target.src_x,
                            target.src_y,
                            target.src_w,
                            target.src_h,
                            ds_w,
                            ds_h,
                            &mut buf_a,
                        );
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

                        last_rect = Some(rect_key);
                        last_wp_upload_key = Some(upload_key);
                        shared.frame_pending.store(true, Ordering::Release);
                        on_frame(GlassFrame {
                            width: ds_w as u32,
                            height: ds_h as u32,
                            rgba: out_rgba,
                        });
                    }
                }
            } else if eff_force || rect_changed || !shared.frame_pending.load(Ordering::Acquire) {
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
                            if eff_force || rect_changed || last_hash != Some(h) {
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
    drop(wp_cache);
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
