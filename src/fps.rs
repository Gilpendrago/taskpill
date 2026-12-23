use core::mem::size_of;
use core::sync::atomic::{AtomicBool, AtomicI32, AtomicU32, AtomicU64, Ordering};
use std::collections::VecDeque;
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{HMODULE, RECT};
use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_UNKNOWN;
use windows::Win32::Graphics::Direct3D11::{
    D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_SDK_VERSION, D3D11CreateDevice, ID3D11Device,
};
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory1, DXGI_ERROR_ACCESS_LOST, DXGI_ERROR_WAIT_TIMEOUT,
    DXGI_OUTDUPL_FRAME_INFO, IDXGIFactory1, IDXGIOutput1, IDXGIOutputDuplication, IDXGIResource,
};
use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx, CoUninitialize};
use windows_core::Interface;

const ACQUIRE_TIMEOUT_MS: u32 = 150;
const REACQUIRE_DELAY: Duration = Duration::from_millis(300);
const EXCLUSIVE_FS_BACKOFF_DELAY: Duration = Duration::from_millis(2000);
const E_ACCESSDENIED_HR: i32 = 0x8007_0005u32 as i32;
const IDLE_RESET_AFTER: Duration = Duration::from_millis(1500);
const SMOOTH_WINDOW: Duration = Duration::from_millis(500);
const MAX_PLAUSIBLE_FPS: u32 = 500;
const SELF_RECT_MARGIN_PX: i32 = 8;

#[inline]
fn is_access_or_exclusive_fs_hr(hr: i32) -> bool {
    hr == DXGI_ERROR_ACCESS_LOST.0 || hr == E_ACCESSDENIED_HR
}

static GLOBAL_STOP: AtomicBool = AtomicBool::new(false);

// Lightweight atomic screen rects of Taskpill's own visible surfaces so desktop
// duplication ignores Taskpill's own repaints and never shows a fake "1 FPS".
static NOTCH_RECT_ACTIVE: AtomicBool = AtomicBool::new(false);
static NOTCH_RECT_L: AtomicI32 = AtomicI32::new(0);
static NOTCH_RECT_T: AtomicI32 = AtomicI32::new(0);
static NOTCH_RECT_R: AtomicI32 = AtomicI32::new(0);
static NOTCH_RECT_B: AtomicI32 = AtomicI32::new(0);

static HUD_RECT_ACTIVE: AtomicBool = AtomicBool::new(false);
static HUD_RECT_L: AtomicI32 = AtomicI32::new(0);
static HUD_RECT_T: AtomicI32 = AtomicI32::new(0);
static HUD_RECT_R: AtomicI32 = AtomicI32::new(0);
static HUD_RECT_B: AtomicI32 = AtomicI32::new(0);

pub fn set_notch_rect(left: i32, top: i32, right: i32, bottom: i32, active: bool) {
    if active && right > left && bottom > top {
        NOTCH_RECT_L.store(left, Ordering::Relaxed);
        NOTCH_RECT_T.store(top, Ordering::Relaxed);
        NOTCH_RECT_R.store(right, Ordering::Relaxed);
        NOTCH_RECT_B.store(bottom, Ordering::Relaxed);
        NOTCH_RECT_ACTIVE.store(true, Ordering::Release);
    } else {
        NOTCH_RECT_ACTIVE.store(false, Ordering::Release);
    }
}

pub fn set_hud_rect(left: i32, top: i32, right: i32, bottom: i32, active: bool) {
    if active && right > left && bottom > top {
        HUD_RECT_L.store(left, Ordering::Relaxed);
        HUD_RECT_T.store(top, Ordering::Relaxed);
        HUD_RECT_R.store(right, Ordering::Relaxed);
        HUD_RECT_B.store(bottom, Ordering::Relaxed);
        HUD_RECT_ACTIVE.store(true, Ordering::Release);
    } else {
        HUD_RECT_ACTIVE.store(false, Ordering::Release);
    }
}

#[inline]
fn rect_inside_padded(inner: &RECT, l: i32, t: i32, r: i32, b: i32) -> bool {
    inner.left >= l.saturating_sub(SELF_RECT_MARGIN_PX)
        && inner.top >= t.saturating_sub(SELF_RECT_MARGIN_PX)
        && inner.right <= r.saturating_add(SELF_RECT_MARGIN_PX)
        && inner.bottom <= b.saturating_add(SELF_RECT_MARGIN_PX)
}

fn all_dirty_rects_are_self(rects: &[RECT]) -> bool {
    if rects.is_empty() {
        return false;
    }
    let n_active = NOTCH_RECT_ACTIVE.load(Ordering::Acquire);
    let nl = NOTCH_RECT_L.load(Ordering::Relaxed);
    let nt = NOTCH_RECT_T.load(Ordering::Relaxed);
    let nr = NOTCH_RECT_R.load(Ordering::Relaxed);
    let nb = NOTCH_RECT_B.load(Ordering::Relaxed);

    let h_active = HUD_RECT_ACTIVE.load(Ordering::Acquire);
    let hl = HUD_RECT_L.load(Ordering::Relaxed);
    let ht = HUD_RECT_T.load(Ordering::Relaxed);
    let hr = HUD_RECT_R.load(Ordering::Relaxed);
    let hb = HUD_RECT_B.load(Ordering::Relaxed);

    if !n_active && !h_active {
        return false;
    }

    rects.iter().all(|dr| {
        (n_active && rect_inside_padded(dr, nl, nt, nr, nb))
            || (h_active && rect_inside_padded(dr, hl, ht, hr, hb))
    })
}

struct SharedFpsState {
    stop: AtomicBool,
    fps: AtomicU32,
    frametime_us: AtomicU32,
    last_frame_epoch_ms: AtomicU64,
    active: AtomicBool,
}

impl SharedFpsState {
    fn new() -> Self {
        Self {
            stop: AtomicBool::new(false),
            fps: AtomicU32::new(0),
            frametime_us: AtomicU32::new(0),
            last_frame_epoch_ms: AtomicU64::new(0),
            active: AtomicBool::new(false),
        }
    }

    fn reset_metrics(&self) {
        self.fps.store(0, Ordering::Release);
        self.frametime_us.store(0, Ordering::Release);
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub struct FpsReading {
    pub active: bool,
    pub fps: u32,
    pub frametime_ms: f32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FpsEngineStatus {
    Off,
    Active,
}

impl FpsEngineStatus {
    pub fn label(self) -> &'static str {
        match self {
            FpsEngineStatus::Off => "Off",
            FpsEngineStatus::Active => "Active (zero UAC · zero injection)",
        }
    }
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// Hybrid / Optimus laptop-safe primary desktop duplication setup:
/// enumerates `IDXGIFactory1` -> `EnumAdapters1` -> `EnumOutputs` to find the
/// exact adapter & `IDXGIOutput1` owning the primary desktop containing `(0, 0)`,
/// creates a minimal `ID3D11Device` on that adapter, and calls `DuplicateOutput`.
fn acquire_primary_duplication() -> Result<(ID3D11Device, IDXGIOutputDuplication), i32> {
    unsafe {
        let factory: IDXGIFactory1 = CreateDXGIFactory1().map_err(|e| e.code().0)?;
        let mut fallback: Option<(windows::Win32::Graphics::Dxgi::IDXGIAdapter1, IDXGIOutput1)> =
            None;
        let mut chosen: Option<(windows::Win32::Graphics::Dxgi::IDXGIAdapter1, IDXGIOutput1)> =
            None;

        let mut adapter_idx = 0u32;
        while let Ok(adapter) = factory.EnumAdapters1(adapter_idx) {
            adapter_idx += 1;
            let mut output_idx = 0u32;
            while let Ok(output) = adapter.EnumOutputs(output_idx) {
                output_idx += 1;
                let Ok(desc) = output.GetDesc() else {
                    continue;
                };
                if !desc.AttachedToDesktop.as_bool() {
                    continue;
                }
                let Ok(output1) = output.cast::<IDXGIOutput1>() else {
                    continue;
                };
                let r = desc.DesktopCoordinates;
                if r.left <= 0 && r.right > 0 && r.top <= 0 && r.bottom > 0 {
                    chosen = Some((adapter.clone(), output1));
                    break;
                }
                if fallback.is_none() {
                    fallback = Some((adapter.clone(), output1));
                }
            }
            if chosen.is_some() {
                break;
            }
        }

        let Some((adapter, output1)) = chosen.or(fallback) else {
            return Err(0);
        };
        let adapter_base = adapter
            .cast::<windows::Win32::Graphics::Dxgi::IDXGIAdapter>()
            .map_err(|e| e.code().0)?;

        let mut device: Option<ID3D11Device> = None;
        D3D11CreateDevice(
            Some(&adapter_base),
            D3D_DRIVER_TYPE_UNKNOWN,
            HMODULE::default(),
            D3D11_CREATE_DEVICE_BGRA_SUPPORT,
            None,
            D3D11_SDK_VERSION,
            Some(&mut device),
            None,
            None,
        )
        .map_err(|e| e.code().0)?;
        let Some(device) = device else {
            return Err(0);
        };
        let duplication = output1.DuplicateOutput(&device).map_err(|e| e.code().0)?;
        Ok((device, duplication))
    }
}

fn sleep_interruptible(stop: &AtomicBool, dur: Duration) -> bool {
    let start = Instant::now();
    while start.elapsed() < dur {
        if stop.load(Ordering::Acquire) || GLOBAL_STOP.load(Ordering::Acquire) {
            return true;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    stop.load(Ordering::Acquire) || GLOBAL_STOP.load(Ordering::Acquire)
}

fn push_frames_and_compute(
    ring: &mut VecDeque<Instant>,
    prev_present: Option<Instant>,
    now: Instant,
    accumulated: u32,
) -> Option<(u32, u32)> {
    let count = accumulated.clamp(1, 32) as usize;
    if count == 1 {
        ring.push_back(now);
    } else if let Some(prev) = prev_present {
        let total = now.saturating_duration_since(prev);
        for i in 1..=count {
            let frac = (i as f64) / (count as f64);
            let ts = prev + total.mul_f64(frac);
            ring.push_back(ts);
        }
    } else {
        ring.push_back(now);
    }

    while let Some(&front) = ring.front() {
        if now.saturating_duration_since(front) > SMOOTH_WINDOW {
            ring.pop_front();
        } else {
            break;
        }
    }

    let len = ring.len();
    if len < 2 {
        return None;
    }
    let span = ring
        .back()
        .copied()
        .unwrap_or(now)
        .saturating_duration_since(ring.front().copied().unwrap_or(now));
    let span_s = span.as_secs_f64();
    if span_s < 0.05 {
        return None;
    }
    let raw_fps = (((len - 1) as f64) / span_s).round() as u32;
    if raw_fps == 0 || raw_fps > MAX_PLAUSIBLE_FPS {
        return None;
    }
    let avg_us = (span_s / ((len - 1) as f64)) * 1_000_000.0;
    let ft_us = avg_us.clamp(0.0, 1_000_000.0).round() as u32;
    Some((raw_fps, ft_us))
}

fn run_duplication_worker(shared: Arc<SharedFpsState>) {
    let com_hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
    let should_uninit = com_hr.is_ok();

    let mut dirty_buf: Vec<RECT> = Vec::with_capacity(64);
    let mut ring: VecDeque<Instant> = VecDeque::with_capacity(512);
    let mut last_counted_at: Option<Instant> = None;
    let mut last_valid_at: Option<Instant> = None;
    let mut smoothed_fps: f32 = 0.0;
    let mut smoothed_ft_us: f32 = 0.0;

    let maybe_reset_after_hold = |shared: &SharedFpsState,
                                  last_valid_at: &mut Option<Instant>,
                                  smoothed_fps: &mut f32,
                                  smoothed_ft_us: &mut f32| {
        if last_valid_at.is_none_or(|t| t.elapsed() >= IDLE_RESET_AFTER) {
            *last_valid_at = None;
            *smoothed_fps = 0.0;
            *smoothed_ft_us = 0.0;
            shared.reset_metrics();
        }
    };

    shared.active.store(true, Ordering::Release);

    while !shared.stop.load(Ordering::Acquire) && !GLOBAL_STOP.load(Ordering::Acquire) {
        let (device, duplication) = match acquire_primary_duplication() {
            Ok(pair) => pair,
            Err(hr) => {
                ring.clear();
                last_counted_at = None;
                // Hold last valid FPS up to 1.5s across swapchain handoffs / NVIDIA toast
                maybe_reset_after_hold(&shared, &mut last_valid_at, &mut smoothed_fps, &mut smoothed_ft_us);
                let delay = if is_access_or_exclusive_fs_hr(hr) {
                    EXCLUSIVE_FS_BACKOFF_DELAY
                } else {
                    REACQUIRE_DELAY
                };
                if sleep_interruptible(&shared.stop, delay) {
                    break;
                }
                continue;
            }
        };

        // Keep device alive for the lifetime of duplication
        let _keep_device = device;
        let mut backoff_delay = REACQUIRE_DELAY;

        while !shared.stop.load(Ordering::Acquire) && !GLOBAL_STOP.load(Ordering::Acquire) {
            let mut frame_info = DXGI_OUTDUPL_FRAME_INFO::default();
            let mut resource: Option<IDXGIResource> = None;

            let hr = unsafe {
                duplication.AcquireNextFrame(ACQUIRE_TIMEOUT_MS, &mut frame_info, &mut resource)
            };

            // Zero pixel copy: drop resource immediately — never map or read pixels!
            drop(resource);

            match hr {
                Ok(()) => {
                    let mut is_self_only = false;
                    let presented = frame_info.LastPresentTime != 0;

                    if presented && frame_info.TotalMetadataBufferSize > 0 {
                        let needed_bytes = frame_info.TotalMetadataBufferSize as usize;
                        let rect_sz = size_of::<RECT>();
                        let needed_rects = needed_bytes.div_ceil(rect_sz);
                        if dirty_buf.len() < needed_rects {
                            dirty_buf.resize(needed_rects, RECT::default());
                        }
                        let mut out_bytes = 0u32;
                        let dr_hr = unsafe {
                            duplication.GetFrameDirtyRects(
                                (dirty_buf.len() * rect_sz) as u32,
                                dirty_buf.as_mut_ptr(),
                                &mut out_bytes,
                            )
                        };
                        if dr_hr.is_ok() {
                            let count = (out_bytes as usize) / rect_sz;
                            if count > 0 && all_dirty_rects_are_self(&dirty_buf[..count]) {
                                is_self_only = true;
                            }
                        }
                    }

                    // Release immediately after reading metadata
                    let rel_hr = unsafe { duplication.ReleaseFrame() };

                    if presented && !is_self_only {
                        let now = Instant::now();
                        let sample = push_frames_and_compute(
                            &mut ring,
                            last_counted_at,
                            now,
                            frame_info.AccumulatedFrames,
                        );
                        last_counted_at = Some(now);
                        if let Some((raw_fps, raw_ft_us)) = sample {
                            if smoothed_fps <= 0.0 {
                                smoothed_fps = raw_fps as f32;
                                smoothed_ft_us = raw_ft_us as f32;
                            } else {
                                smoothed_fps = smoothed_fps * 0.65 + (raw_fps as f32) * 0.35;
                                smoothed_ft_us =
                                    smoothed_ft_us * 0.65 + (raw_ft_us as f32) * 0.35;
                            }
                            let pub_fps = smoothed_fps.round().clamp(1.0, MAX_PLAUSIBLE_FPS as f32) as u32;
                            let pub_ft_us = smoothed_ft_us.round().max(0.0) as u32;
                            last_valid_at = Some(now);
                            shared.fps.store(pub_fps, Ordering::Release);
                            shared.frametime_us.store(pub_ft_us, Ordering::Release);
                            shared.last_frame_epoch_ms.store(now_ms(), Ordering::Release);
                        }
                    } else if last_counted_at.is_some_and(|last| last.elapsed() > IDLE_RESET_AFTER) {
                        ring.clear();
                        last_counted_at = None;
                        maybe_reset_after_hold(&shared, &mut last_valid_at, &mut smoothed_fps, &mut smoothed_ft_us);
                    }

                    if let Err(err) = rel_hr {
                        ring.clear();
                        last_counted_at = None;
                        maybe_reset_after_hold(&shared, &mut last_valid_at, &mut smoothed_fps, &mut smoothed_ft_us);
                        if is_access_or_exclusive_fs_hr(err.code().0) {
                            backoff_delay = EXCLUSIVE_FS_BACKOFF_DELAY;
                        }
                        break;
                    }
                }
                Err(err) if err.code() == DXGI_ERROR_WAIT_TIMEOUT => {
                    maybe_reset_after_hold(&shared, &mut last_valid_at, &mut smoothed_fps, &mut smoothed_ft_us);
                }
                Err(err) => {
                    // DXGI_ERROR_ACCESS_LOST / E_ACCESSDENIED during swapchain handoff or NVIDIA toast:
                    // back off 2s and hold last valid FPS up to 1.5s before dropping to 0.
                    if is_access_or_exclusive_fs_hr(err.code().0) {
                        backoff_delay = EXCLUSIVE_FS_BACKOFF_DELAY;
                    }
                    ring.clear();
                    last_counted_at = None;
                    maybe_reset_after_hold(&shared, &mut last_valid_at, &mut smoothed_fps, &mut smoothed_ft_us);
                    break;
                }
            }
        }

        drop(duplication);
        if !shared.stop.load(Ordering::Acquire) && !GLOBAL_STOP.load(Ordering::Acquire) {
            if sleep_interruptible(&shared.stop, backoff_delay) {
                break;
            }
        }
    }

    shared.reset_metrics();
    shared.active.store(false, Ordering::Release);
    if should_uninit {
        unsafe {
            CoUninitialize();
        }
    }
}

/// Panic-safe & exit-safe stop signal for the DXGI Desktop Duplication thread.
pub fn emergency_stop() {
    GLOBAL_STOP.store(true, Ordering::Release);
}

pub struct FpsController {
    shared: Arc<SharedFpsState>,
    worker: Option<JoinHandle<()>>,
    status: FpsEngineStatus,
}

impl FpsController {
    pub fn new() -> Self {
        GLOBAL_STOP.store(false, Ordering::Release);
        Self {
            shared: Arc::new(SharedFpsState::new()),
            worker: None,
            status: FpsEngineStatus::Off,
        }
    }

    pub fn status(&self) -> FpsEngineStatus {
        self.status
    }

    pub fn start(&mut self) {
        if self.worker.is_some() {
            return;
        }
        GLOBAL_STOP.store(false, Ordering::Release);
        let shared = Arc::new(SharedFpsState::new());
        let worker_shared = shared.clone();
        self.shared = shared;
        self.status = FpsEngineStatus::Active;
        self.worker = Some(std::thread::spawn(move || {
            run_duplication_worker(worker_shared);
        }));
    }

    pub fn stop(&mut self) {
        self.shared.stop.store(true, Ordering::Release);
        if let Some(handle) = self.worker.take() {
            let _ = handle.join();
        }
        self.shared.reset_metrics();
        self.shared.active.store(false, Ordering::Release);
        self.status = FpsEngineStatus::Off;
    }

    pub fn poll(&self) -> (FpsReading, bool /* status_changed */) {
        if self.status != FpsEngineStatus::Active {
            return (FpsReading::default(), false);
        }
        let fps = self.shared.fps.load(Ordering::Acquire);
        let ft_us = self.shared.frametime_us.load(Ordering::Acquire);
        let last_ms = self.shared.last_frame_epoch_ms.load(Ordering::Acquire);
        let fresh = fps > 0 && now_ms().saturating_sub(last_ms) <= 1500;
        if fresh {
            (
                FpsReading {
                    active: true,
                    fps,
                    frametime_ms: (ft_us as f32) / 1000.0,
                },
                false,
            )
        } else {
            (
                FpsReading {
                    active: true,
                    fps: 0,
                    frametime_ms: 0.0,
                },
                false,
            )
        }
    }
}

impl Default for FpsController {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for FpsController {
    fn drop(&mut self) {
        self.stop();
    }
}
