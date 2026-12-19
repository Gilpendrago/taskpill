use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::Arc;
use std::sync::atomic::{AtomicU16, Ordering};
use std::thread;
use std::time::Duration;

use windows::Win32::Foundation::{PROPERTYKEY, S_FALSE};
use windows::Win32::Media::Audio::Endpoints::{
    IAudioEndpointVolume, IAudioEndpointVolumeCallback, IAudioEndpointVolumeCallback_Impl,
};
use windows::Win32::Media::Audio::{
    AUDIO_VOLUME_NOTIFICATION_DATA, DEVICE_STATE, EDataFlow, ERole, IMMDeviceEnumerator,
    IMMNotificationClient, IMMNotificationClient_Impl, MMDeviceEnumerator, eConsole, eRender,
};
use windows::Win32::System::Com::{
    CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree,
    CoUninitialize,
};
use windows_core::{PCWSTR, implement};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VolumeState {
    pub percent: u8,
    pub muted: bool,
}

enum VolThreadEvent {
    DefaultDeviceChanged,
    Shutdown,
}

pub struct VolumeMonitorHandle {
    tx: Sender<VolThreadEvent>,
}

impl Drop for VolumeMonitorHandle {
    fn drop(&mut self) {
        let _ = self.tx.send(VolThreadEvent::Shutdown);
    }
}

const UNSET_STATE: u16 = u16::MAX;

#[inline]
fn pack_state(state: VolumeState) -> u16 {
    ((state.muted as u16) << 8) | (state.percent as u16)
}

#[implement(IAudioEndpointVolumeCallback)]
struct EndpointVolumeCallback {
    last_packed: Arc<AtomicU16>,
    on_change: Arc<dyn Fn(VolumeState) + Send + Sync>,
}

impl IAudioEndpointVolumeCallback_Impl for EndpointVolumeCallback_Impl {
    fn OnNotify(&self, pnotify: *mut AUDIO_VOLUME_NOTIFICATION_DATA) -> windows_core::Result<()> {
        if pnotify.is_null() {
            return Ok(());
        }
        let data = unsafe { &*pnotify };
        let percent = (data.fMasterVolume * 100.0).round().clamp(0.0, 100.0) as u8;
        let muted = data.bMuted.as_bool();
        let state = VolumeState { percent, muted };
        let packed = pack_state(state);

        // Coalesce duplicate notifications for identical rounded % and mute state
        let prev = self.last_packed.swap(packed, Ordering::AcqRel);
        if prev != UNSET_STATE && prev != packed {
            (self.on_change)(state);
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
        if flow == eRender && role == eConsole {
            let _ = self.tx.send(VolThreadEvent::DefaultDeviceChanged);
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
) -> windows::core::Result<(String, IAudioEndpointVolume)> {
    unsafe {
        let device = enumerator.GetDefaultAudioEndpoint(eRender, eConsole)?;
        let id_pwstr = device.GetId()?;
        let id = id_pwstr.to_string().unwrap_or_default();
        CoTaskMemFree(Some(id_pwstr.as_ptr().cast()));
        let endpoint = device.Activate::<IAudioEndpointVolume>(CLSCTX_ALL, None)?;
        Ok((id, endpoint))
    }
}

fn read_volume(endpoint: &IAudioEndpointVolume) -> windows::core::Result<VolumeState> {
    unsafe {
        let scalar = endpoint.GetMasterVolumeLevelScalar()?;
        let muted = endpoint.GetMute()?.as_bool();
        let percent = (scalar * 100.0).round().clamp(0.0, 100.0) as u8;
        Ok(VolumeState { percent, muted })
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

fn bind_default_endpoint(
    enumerator: &IMMDeviceEnumerator,
    last_packed: &Arc<AtomicU16>,
    on_change: &Arc<dyn Fn(VolumeState) + Send + Sync>,
    current_id: Option<&str>,
) -> Option<BoundEndpoint> {
    let (id, endpoint) = acquire_default_endpoint(enumerator).ok()?;
    if current_id == Some(id.as_str()) {
        return None;
    }

    // Seed initial value without flashing HUD on startup; notify only on real device switch
    if let Ok(initial) = read_volume(&endpoint) {
        let packed = pack_state(initial);
        let prev = last_packed.swap(packed, Ordering::AcqRel);
        if prev != UNSET_STATE && prev != packed {
            on_change(initial);
        }
    }

    let callback: IAudioEndpointVolumeCallback = EndpointVolumeCallback {
        last_packed: Arc::clone(last_packed),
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

fn wait_for_event(rx: &Receiver<VolThreadEvent>, has_active_callbacks: bool) -> VolThreadEvent {
    if has_active_callbacks {
        rx.recv().unwrap_or(VolThreadEvent::Shutdown)
    } else {
        // Rare retry backoff only if the audio service or callback registration failed
        match rx.recv_timeout(Duration::from_secs(2)) {
            Ok(ev) => ev,
            Err(RecvTimeoutError::Timeout) => VolThreadEvent::DefaultDeviceChanged,
            Err(RecvTimeoutError::Disconnected) => VolThreadEvent::Shutdown,
        }
    }
}

/// Spawns a 100% event-driven background COM thread that registers:
/// - `IMMNotificationClient` on a single persistent `IMMDeviceEnumerator` for default output device swaps
/// - `IAudioEndpointVolumeCallback` on the active endpoint for instant volume/mute notifications
///
/// Zero polling loops, zero enumerator recreation, and zero periodic COM traffic to `audiodg.exe`.
/// Ignores the initial startup sample so the HUD does not flash on launch.
pub fn spawn_volume_monitor<F>(on_change: F) -> VolumeMonitorHandle
where
    F: Fn(VolumeState) + Send + Sync + 'static,
{
    let (tx, rx) = mpsc::channel::<VolThreadEvent>();
    let notif_tx = tx.clone();
    let callback_fn: Arc<dyn Fn(VolumeState) + Send + Sync> = Arc::new(on_change);

    let _ = thread::Builder::new()
        .name("notchrs-vol".into())
        .spawn(move || {
            let hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
            let should_uninit = hr.is_ok() || hr == S_FALSE;

            let last_packed = Arc::new(AtomicU16::new(UNSET_STATE));
            let mut enumerator: Option<IMMDeviceEnumerator> = None;
            let mut notif_cb: Option<IMMNotificationClient> = None;
            let mut bound: Option<BoundEndpoint> = None;

            loop {
                // Lazily create a single persistent IMMDeviceEnumerator + register IMMNotificationClient once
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

                // Bind active endpoint if not yet bound
                if bound.is_none() {
                    if let Some(ref en) = enumerator {
                        bound = bind_default_endpoint(en, &last_packed, &callback_fn, None);
                    }
                }

                let fully_event_driven = enumerator.is_some() && notif_cb.is_some() && bound.is_some();
                match wait_for_event(&rx, fully_event_driven) {
                    VolThreadEvent::Shutdown => break,
                    VolThreadEvent::DefaultDeviceChanged => {
                        // Drain any burst of queued device-change events before rebinding once
                        let mut shutdown = false;
                        while let Ok(ev) = rx.try_recv() {
                            if matches!(ev, VolThreadEvent::Shutdown) {
                                shutdown = true;
                                break;
                            }
                        }
                        if shutdown {
                            break;
                        }

                        if let Some(ref en) = enumerator {
                            // Ensure notification client is registered if an earlier transient error prevented it
                            if notif_cb.is_none() {
                                let cb: IMMNotificationClient = DeviceNotificationClient {
                                    tx: notif_tx.clone(),
                                }
                                .into();
                                if unsafe { en.RegisterEndpointNotificationCallback(&cb) }.is_ok() {
                                    notif_cb = Some(cb);
                                }
                            }

                            let prev_id = bound.as_ref().map(|b| b.id.as_str());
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
                                if let Some(old) = bound.take() {
                                    old.unbind();
                                }
                                if new_id.is_some() {
                                    bound = bind_default_endpoint(en, &last_packed, &callback_fn, None);
                                }
                            }
                        }
                    }
                }
            }

            if let Some(old) = bound.take() {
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

    VolumeMonitorHandle { tx }
}
