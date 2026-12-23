use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU16, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use windows::Win32::Foundation::{PROPERTYKEY, S_FALSE};
use windows::Win32::Media::Audio::Endpoints::{
    IAudioEndpointVolume, IAudioEndpointVolumeCallback, IAudioEndpointVolumeCallback_Impl,
};
use windows::Win32::Media::Audio::{
    AUDIO_VOLUME_NOTIFICATION_DATA, DEVICE_STATE, EDataFlow, ERole, IMMDeviceEnumerator,
    IMMNotificationClient, IMMNotificationClient_Impl, MMDeviceEnumerator, eCapture, eConsole,
    eRender,
};
use windows::Win32::System::Com::StructuredStorage::PropVariantClear;
use windows::Win32::System::Com::{
    CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree,
    CoUninitialize, STGM_READ,
};
use windows_core::{PCWSTR, implement};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VolumeState {
    pub percent: u8,
    pub muted: bool,
    pub show_hud: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MicMuteState {
    pub muted: bool,
    pub available: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OutputDeviceState {
    pub short_name: String,
}

enum VolThreadEvent {
    DefaultRenderChanged,
    DefaultCaptureChanged,
    SetVolume(u8),
    SetMute(bool),
    ToggleMute,
    ToggleMicMute,
    RefreshMicMute,
    RefreshOutputName,
    Shutdown,
}

pub struct VolumeMonitorHandle {
    tx: Sender<VolThreadEvent>,
    hud_suppressed: Arc<AtomicBool>,
    suppress_until_ms: Arc<AtomicU64>,
}

fn now_epoch_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

impl VolumeMonitorHandle {
    pub fn set_hud_suppressed(&self, suppressed: bool) {
        self.hud_suppressed.store(suppressed, Ordering::Release);
        if !suppressed {
            self.suppress_until_ms
                .store(now_epoch_ms().saturating_add(350), Ordering::Release);
        }
    }

    pub fn set_master_volume(&self, pct: u8) {
        self.suppress_until_ms
            .store(now_epoch_ms().saturating_add(350), Ordering::Release);
        let _ = self.tx.send(VolThreadEvent::SetVolume(pct.min(100)));
    }

    #[allow(dead_code)]
    pub fn set_master_mute(&self, muted: bool) {
        self.suppress_until_ms
            .store(now_epoch_ms().saturating_add(350), Ordering::Release);
        let _ = self.tx.send(VolThreadEvent::SetMute(muted));
    }

    pub fn toggle_master_mute(&self) {
        self.suppress_until_ms
            .store(now_epoch_ms().saturating_add(350), Ordering::Release);
        let _ = self.tx.send(VolThreadEvent::ToggleMute);
    }

    pub fn toggle_mic_mute(&self) {
        let _ = self.tx.send(VolThreadEvent::ToggleMicMute);
    }

    pub fn refresh_mic_mute(&self) {
        let _ = self.tx.send(VolThreadEvent::RefreshMicMute);
    }

    pub fn refresh_output_name(&self) {
        let _ = self.tx.send(VolThreadEvent::RefreshOutputName);
    }
}

impl Drop for VolumeMonitorHandle {
    fn drop(&mut self) {
        let _ = self.tx.send(VolThreadEvent::Shutdown);
    }
}

const UNSET_STATE: u16 = u16::MAX;

#[inline]
fn pack_state(percent: u8, muted: bool) -> u16 {
    ((muted as u16) << 8) | (percent as u16)
}

#[implement(IAudioEndpointVolumeCallback)]
struct RenderVolumeCallback {
    last_packed: Arc<AtomicU16>,
    hud_suppressed: Arc<AtomicBool>,
    suppress_until_ms: Arc<AtomicU64>,
    on_change: Arc<dyn Fn(VolumeState) + Send + Sync>,
}

impl IAudioEndpointVolumeCallback_Impl for RenderVolumeCallback_Impl {
    fn OnNotify(&self, pnotify: *mut AUDIO_VOLUME_NOTIFICATION_DATA) -> windows_core::Result<()> {
        if pnotify.is_null() {
            return Ok(());
        }
        let data = unsafe { &*pnotify };
        let percent = (data.fMasterVolume * 100.0).round().clamp(0.0, 100.0) as u8;
        let muted = data.bMuted.as_bool();
        let packed = pack_state(percent, muted);

        let prev = self.last_packed.swap(packed, Ordering::AcqRel);
        if prev != UNSET_STATE && prev != packed {
            let suppressed = self.hud_suppressed.load(Ordering::Acquire)
                || now_epoch_ms() < self.suppress_until_ms.load(Ordering::Acquire);
            (self.on_change)(VolumeState {
                percent,
                muted,
                show_hud: !suppressed,
            });
        }
        Ok(())
    }
}

#[implement(IAudioEndpointVolumeCallback)]
struct CaptureMuteCallback {
    last_muted: Arc<AtomicU16>,
    on_mic_change: Arc<dyn Fn(MicMuteState) + Send + Sync>,
}

impl IAudioEndpointVolumeCallback_Impl for CaptureMuteCallback_Impl {
    fn OnNotify(&self, pnotify: *mut AUDIO_VOLUME_NOTIFICATION_DATA) -> windows_core::Result<()> {
        if pnotify.is_null() {
            return Ok(());
        }
        let data = unsafe { &*pnotify };
        let muted = data.bMuted.as_bool();
        let packed = muted as u16;
        let prev = self.last_muted.swap(packed, Ordering::AcqRel);
        if prev != packed {
            (self.on_mic_change)(MicMuteState {
                muted,
                available: true,
            });
        }
        Ok(())
    }
}

#[implement(IMMNotificationClient)]
struct DeviceNotificationClient {
    tx: Sender<VolThreadEvent>,
}

impl IMMNotificationClient_Impl for DeviceNotificationClient_Impl {
    fn OnDeviceStateChanged(
        &self,
        _pwstrdeviceid: &PCWSTR,
        _dwnewstate: DEVICE_STATE,
    ) -> windows_core::Result<()> {
        Ok(())
    }

    fn OnDeviceAdded(&self, _pwstrdeviceid: &PCWSTR) -> windows_core::Result<()> {
        Ok(())
    }

    fn OnDeviceRemoved(&self, _pwstrdeviceid: &PCWSTR) -> windows_core::Result<()> {
        Ok(())
    }

    fn OnDefaultDeviceChanged(
        &self,
        flow: EDataFlow,
        role: ERole,
        _pwstrdefaultdeviceid: &PCWSTR,
    ) -> windows_core::Result<()> {
        if role == eConsole {
            if flow == eRender {
                let _ = self.tx.send(VolThreadEvent::DefaultRenderChanged);
            } else if flow == eCapture {
                let _ = self.tx.send(VolThreadEvent::DefaultCaptureChanged);
            }
        }
        Ok(())
    }

    fn OnPropertyValueChanged(
        &self,
        _pwstrdeviceid: &PCWSTR,
        _key: &PROPERTYKEY,
    ) -> windows_core::Result<()> {
        Ok(())
    }
}

fn acquire_default_endpoint(
    enumerator: &IMMDeviceEnumerator,
    flow: EDataFlow,
) -> windows::core::Result<(String, IAudioEndpointVolume)> {
    unsafe {
        let device = enumerator.GetDefaultAudioEndpoint(flow, eConsole)?;
        let id_pwstr = device.GetId()?;
        let id = id_pwstr.to_string().unwrap_or_default();
        CoTaskMemFree(Some(id_pwstr.as_ptr().cast()));
        let endpoint = device.Activate::<IAudioEndpointVolume>(CLSCTX_ALL, None)?;
        Ok((id, endpoint))
    }
}

fn read_render_volume(endpoint: &IAudioEndpointVolume) -> windows::core::Result<(u8, bool)> {
    unsafe {
        let scalar = endpoint.GetMasterVolumeLevelScalar()?;
        let muted = endpoint.GetMute()?.as_bool();
        let percent = (scalar * 100.0).round().clamp(0.0, 100.0) as u8;
        Ok((percent, muted))
    }
}

struct BoundEndpoint {
    id: String,
    endpoint: IAudioEndpointVolume,
    callback: IAudioEndpointVolumeCallback,
}

impl BoundEndpoint {
    fn unbind(self) {
        let _ = unsafe { self.endpoint.UnregisterControlChangeNotify(&self.callback) };
    }
}

fn shorten_output_name(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return "Output".to_string();
    }
    let before_paren = trimmed.split('(').next().unwrap_or(trimmed).trim();
    let candidate = if before_paren.is_empty() {
        trimmed
    } else {
        before_paren
    };
    if candidate.chars().count() > 14 {
        let mut s: String = candidate.chars().take(13).collect();
        s.push('…');
        s
    } else {
        candidate.to_string()
    }
}

const PKEY_DEVICE_FRIENDLY_NAME: PROPERTYKEY = PROPERTYKEY {
    fmtid: windows_core::GUID::from_u128(0xa45c254e_df1c_4efd_8020_67d146a850e0),
    pid: 14,
};

fn read_device_friendly_short_name(
    enumerator: &IMMDeviceEnumerator,
) -> Option<String> {
    unsafe {
        let device = enumerator.GetDefaultAudioEndpoint(eRender, eConsole).ok()?;
        let store = device.OpenPropertyStore(STGM_READ).ok()?;
        let mut pv = store.GetValue(&PKEY_DEVICE_FRIENDLY_NAME).ok()?;
        let name = pv.to_string();
        let _ = PropVariantClear(&mut pv);
        Some(shorten_output_name(&name))
    }
}

fn bind_render_endpoint(
    enumerator: &IMMDeviceEnumerator,
    last_packed: &Arc<AtomicU16>,
    hud_suppressed: &Arc<AtomicBool>,
    suppress_until_ms: &Arc<AtomicU64>,
    on_change: &Arc<dyn Fn(VolumeState) + Send + Sync>,
    on_output_change: &Arc<dyn Fn(OutputDeviceState) + Send + Sync>,
    is_initial_startup: bool,
) -> Option<BoundEndpoint> {
    let (id, endpoint) = acquire_default_endpoint(enumerator, eRender).ok()?;
    let short_name = read_device_friendly_short_name(enumerator).unwrap_or_else(|| "Output".into());
    on_output_change(OutputDeviceState { short_name });

    if let Ok((percent, muted)) = read_render_volume(&endpoint) {
        let packed = pack_state(percent, muted);
        let prev = last_packed.swap(packed, Ordering::AcqRel);
        if is_initial_startup {
            // Sync initial slider % silently without flashing the HUD banner
            on_change(VolumeState {
                percent,
                muted,
                show_hud: false,
            });
        } else if prev != UNSET_STATE && prev != packed {
            let suppressed = hud_suppressed.load(Ordering::Acquire)
                || now_epoch_ms() < suppress_until_ms.load(Ordering::Acquire);
            on_change(VolumeState {
                percent,
                muted,
                show_hud: !suppressed,
            });
        }
    }

    let callback: IAudioEndpointVolumeCallback = RenderVolumeCallback {
        last_packed: Arc::clone(last_packed),
        hud_suppressed: Arc::clone(hud_suppressed),
        suppress_until_ms: Arc::clone(suppress_until_ms),
        on_change: Arc::clone(on_change),
    }
    .into();

    if unsafe { endpoint.RegisterControlChangeNotify(&callback) }.is_err() {
        return None;
    }

    Some(BoundEndpoint {
        id,
        endpoint,
        callback,
    })
}

fn bind_capture_endpoint(
    enumerator: &IMMDeviceEnumerator,
    last_muted: &Arc<AtomicU16>,
    on_mic_change: &Arc<dyn Fn(MicMuteState) + Send + Sync>,
) -> Option<BoundEndpoint> {
    let (id, endpoint) = acquire_default_endpoint(enumerator, eCapture).ok()?;

    if let Ok(muted) = unsafe { endpoint.GetMute() } {
        let m = muted.as_bool();
        last_muted.store(m as u16, Ordering::Release);
        on_mic_change(MicMuteState {
            muted: m,
            available: true,
        });
    } else {
        on_mic_change(MicMuteState {
            muted: false,
            available: false,
        });
    }

    let callback: IAudioEndpointVolumeCallback = CaptureMuteCallback {
        last_muted: Arc::clone(last_muted),
        on_mic_change: Arc::clone(on_mic_change),
    }
    .into();

    if unsafe { endpoint.RegisterControlChangeNotify(&callback) }.is_err() {
        return None;
    }

    Some(BoundEndpoint {
        id,
        endpoint,
        callback,
    })
}

fn wait_for_event(rx: &Receiver<VolThreadEvent>, has_active_callbacks: bool) -> VolThreadEvent {
    if has_active_callbacks {
        rx.recv().unwrap_or(VolThreadEvent::Shutdown)
    } else {
        match rx.recv_timeout(Duration::from_secs(2)) {
            Ok(ev) => ev,
            Err(RecvTimeoutError::Timeout) => VolThreadEvent::DefaultRenderChanged,
            Err(RecvTimeoutError::Disconnected) => VolThreadEvent::Shutdown,
        }
    }
}

/// Spawns a 100% event-driven background COM thread that monitors & controls:
/// - Default render endpoint master volume and mute (`eRender`)
/// - Default capture endpoint mic mute (`eCapture`)
///
/// Suppresses HUD flash when changes originate from Taskpill Control Center slider/tiles.
pub fn spawn_volume_monitor<F, G, H>(
    on_change: F,
    on_mic_change: G,
    on_output_change: H,
) -> VolumeMonitorHandle
where
    F: Fn(VolumeState) + Send + Sync + 'static,
    G: Fn(MicMuteState) + Send + Sync + 'static,
    H: Fn(OutputDeviceState) + Send + Sync + 'static,
{
    let (tx, rx) = mpsc::channel::<VolThreadEvent>();
    let notif_tx = tx.clone();
    let callback_fn: Arc<dyn Fn(VolumeState) + Send + Sync> = Arc::new(on_change);
    let mic_callback_fn: Arc<dyn Fn(MicMuteState) + Send + Sync> = Arc::new(on_mic_change);
    let output_callback_fn: Arc<dyn Fn(OutputDeviceState) + Send + Sync> = Arc::new(on_output_change);
    let hud_suppressed = Arc::new(AtomicBool::new(false));
    let suppress_until_ms = Arc::new(AtomicU64::new(0));
    let hud_sup_worker = Arc::clone(&hud_suppressed);
    let sup_until_worker = Arc::clone(&suppress_until_ms);

    let _ = thread::Builder::new()
        .name("taskpill-vol".into())
        .spawn(move || {
            let hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
            let should_uninit = hr.is_ok() || hr == S_FALSE;

            let last_packed = Arc::new(AtomicU16::new(UNSET_STATE));
            let last_mic_muted = Arc::new(AtomicU16::new(UNSET_STATE));
            let mut enumerator: Option<IMMDeviceEnumerator> = None;
            let mut notif_cb: Option<IMMNotificationClient> = None;
            let mut bound_render: Option<BoundEndpoint> = None;
            let mut bound_capture: Option<BoundEndpoint> = None;
            let mut initial_render = true;

            loop {
                if enumerator.is_none() {
                    if let Ok(en) = unsafe {
                        CoCreateInstance::<_, IMMDeviceEnumerator>(&MMDeviceEnumerator, None, CLSCTX_ALL)
                    } {
                        let cb: IMMNotificationClient = DeviceNotificationClient {
                            tx: notif_tx.clone(),
                        }
                        .into();
                        if unsafe { en.RegisterEndpointNotificationCallback(&cb) }.is_ok() {
                            notif_cb = Some(cb);
                        }
                        enumerator = Some(en);
                    }
                }

                if bound_render.is_none() {
                    if let Some(ref en) = enumerator {
                        bound_render = bind_render_endpoint(
                            en,
                            &last_packed,
                            &hud_sup_worker,
                            &sup_until_worker,
                            &callback_fn,
                            &output_callback_fn,
                            initial_render,
                        );
                        if bound_render.is_some() {
                            initial_render = false;
                        }
                    }
                }

                if bound_capture.is_none() {
                    if let Some(ref en) = enumerator {
                        bound_capture = bind_capture_endpoint(en, &last_mic_muted, &mic_callback_fn);
                    }
                }

                let fully_event_driven =
                    enumerator.is_some() && notif_cb.is_some() && bound_render.is_some();
                match wait_for_event(&rx, fully_event_driven) {
                    VolThreadEvent::Shutdown => break,
                    VolThreadEvent::SetVolume(pct) => {
                        let scalar = (pct.min(100) as f32) / 100.0;
                        if let Some(ref b) = bound_render {
                            let _ = unsafe { b.endpoint.SetMasterVolumeLevelScalar(scalar, core::ptr::null()) };
                            if let Ok((p, m)) = read_render_volume(&b.endpoint) {
                                last_packed.store(pack_state(p, m), Ordering::Release);
                                callback_fn(VolumeState {
                                    percent: p,
                                    muted: m,
                                    show_hud: false,
                                });
                            }
                        }
                    }
                    VolThreadEvent::SetMute(muted) => {
                        if let Some(ref b) = bound_render {
                            let _ = unsafe { b.endpoint.SetMute(muted, core::ptr::null()) };
                            if let Ok((p, m)) = read_render_volume(&b.endpoint) {
                                last_packed.store(pack_state(p, m), Ordering::Release);
                                callback_fn(VolumeState {
                                    percent: p,
                                    muted: m,
                                    show_hud: false,
                                });
                            }
                        }
                    }
                    VolThreadEvent::ToggleMute => {
                        if let Some(ref b) = bound_render {
                            let cur = unsafe { b.endpoint.GetMute() }
                                .map(|v| v.as_bool())
                                .unwrap_or(false);
                            let next = !cur;
                            let _ = unsafe { b.endpoint.SetMute(next, core::ptr::null()) };
                            if let Ok((p, m)) = read_render_volume(&b.endpoint) {
                                last_packed.store(pack_state(p, m), Ordering::Release);
                                callback_fn(VolumeState {
                                    percent: p,
                                    muted: m,
                                    show_hud: false,
                                });
                            }
                        }
                    }
                    VolThreadEvent::ToggleMicMute => {
                        if let Some(ref b) = bound_capture {
                            let cur = unsafe { b.endpoint.GetMute() }
                                .map(|v| v.as_bool())
                                .unwrap_or(false);
                            let next = !cur;
                            let ok = unsafe { b.endpoint.SetMute(next, core::ptr::null()) }.is_ok();
                            if ok {
                                last_mic_muted.store(next as u16, Ordering::Release);
                                mic_callback_fn(MicMuteState {
                                    muted: next,
                                    available: true,
                                });
                            }
                        } else if let Some(ref en) = enumerator {
                            bound_capture =
                                bind_capture_endpoint(en, &last_mic_muted, &mic_callback_fn);
                        }
                    }
                    VolThreadEvent::RefreshMicMute => {
                        if let Some(ref b) = bound_capture {
                            if let Ok(muted) = unsafe { b.endpoint.GetMute() } {
                                let m = muted.as_bool();
                                last_mic_muted.store(m as u16, Ordering::Release);
                                mic_callback_fn(MicMuteState {
                                    muted: m,
                                    available: true,
                                });
                            }
                        } else if let Some(ref en) = enumerator {
                            bound_capture =
                                bind_capture_endpoint(en, &last_mic_muted, &mic_callback_fn);
                            if bound_capture.is_none() {
                                mic_callback_fn(MicMuteState {
                                    muted: false,
                                    available: false,
                                });
                            }
                        }
                    }
                    VolThreadEvent::RefreshOutputName => {
                        if let Some(ref en) = enumerator {
                            let short_name = read_device_friendly_short_name(en)
                                .unwrap_or_else(|| "Output".into());
                            output_callback_fn(OutputDeviceState { short_name });
                        }
                    }
                    VolThreadEvent::DefaultRenderChanged => {
                        if let Some(ref en) = enumerator {
                            if notif_cb.is_none() {
                                let cb: IMMNotificationClient = DeviceNotificationClient {
                                    tx: notif_tx.clone(),
                                }
                                .into();
                                if unsafe { en.RegisterEndpointNotificationCallback(&cb) }.is_ok() {
                                    notif_cb = Some(cb);
                                }
                            }

                            let prev_id = bound_render.as_ref().map(|b| b.id.as_str());
                            let new_id = unsafe {
                                en.GetDefaultAudioEndpoint(eRender, eConsole)
                                    .ok()
                                    .and_then(|dev| {
                                        let id_pwstr = dev.GetId().ok()?;
                                        let id = id_pwstr.to_string().unwrap_or_default();
                                        CoTaskMemFree(Some(id_pwstr.as_ptr().cast()));
                                        Some(id)
                                    })
                            };

                            if new_id.as_deref() != prev_id {
                                if let Some(old) = bound_render.take() {
                                    old.unbind();
                                }
                                if new_id.is_some() {
                                    bound_render = bind_render_endpoint(
                                        en,
                                        &last_packed,
                                        &hud_sup_worker,
                                        &sup_until_worker,
                                        &callback_fn,
                                        &output_callback_fn,
                                        false,
                                    );
                                }
                            }
                        }
                    }
                    VolThreadEvent::DefaultCaptureChanged => {
                        if let Some(ref en) = enumerator {
                            let prev_id = bound_capture.as_ref().map(|b| b.id.as_str());
                            let new_id = unsafe {
                                en.GetDefaultAudioEndpoint(eCapture, eConsole)
                                    .ok()
                                    .and_then(|dev| {
                                        let id_pwstr = dev.GetId().ok()?;
                                        let id = id_pwstr.to_string().unwrap_or_default();
                                        CoTaskMemFree(Some(id_pwstr.as_ptr().cast()));
                                        Some(id)
                                    })
                            };

                            if new_id.as_deref() != prev_id {
                                if let Some(old) = bound_capture.take() {
                                    old.unbind();
                                }
                                if new_id.is_some() {
                                    bound_capture = bind_capture_endpoint(
                                        en,
                                        &last_mic_muted,
                                        &mic_callback_fn,
                                    );
                                } else {
                                    mic_callback_fn(MicMuteState {
                                        muted: false,
                                        available: false,
                                    });
                                }
                            }
                        }
                    }
                }
            }

            if let Some(old) = bound_capture.take() {
                old.unbind();
            }
            if let Some(old) = bound_render.take() {
                old.unbind();
            }
            if let (Some(en), Some(cb)) = (enumerator.take(), notif_cb.take()) {
                let _ = unsafe { en.UnregisterEndpointNotificationCallback(&cb) };
            }
            drop(enumerator);
            if should_uninit {
                unsafe {
                    CoUninitialize();
                }
            }
        });

    VolumeMonitorHandle {
        tx,
        hud_suppressed,
        suppress_until_ms,
    }
}
