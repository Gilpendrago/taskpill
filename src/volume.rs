use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU16, Ordering};
use std::thread;
use std::time::Duration;

use windows::Win32::Foundation::S_FALSE;
use windows::Win32::Media::Audio::Endpoints::{
    IAudioEndpointVolume, IAudioEndpointVolumeCallback, IAudioEndpointVolumeCallback_Impl,
};
use windows::Win32::Media::Audio::{
    AUDIO_VOLUME_NOTIFICATION_DATA, IMMDeviceEnumerator, MMDeviceEnumerator, eConsole, eRender,
};
use windows::Win32::System::Com::{
    CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree,
    CoUninitialize,
};
use windows_core::implement;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VolumeState {
    pub percent: u8,
    pub muted: bool,
}

pub struct VolumeMonitorHandle {
    stop_flag: Arc<AtomicBool>,
}

impl Drop for VolumeMonitorHandle {
    fn drop(&mut self) {
        self.stop_flag.store(true, Ordering::Relaxed);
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

/// Spawns a passive background thread that registers a COM `IAudioEndpointVolumeCallback`
/// for instant (0ms) volume notifications, with automatic default-device re-registration
/// on output switches and a clean 35ms polling fallback if callback registration fails.
/// Ignores the initial startup sample so the HUD does not flash on launch.
pub fn spawn_volume_monitor<F>(on_change: F) -> VolumeMonitorHandle
where
    F: Fn(VolumeState) + Send + Sync + 'static,
{
    let stop_flag = Arc::new(AtomicBool::new(false));
    let thread_stop = Arc::clone(&stop_flag);
    let callback_fn: Arc<dyn Fn(VolumeState) + Send + Sync> = Arc::new(on_change);

    let _ = thread::Builder::new()
        .name("notchrs-vol".into())
        .spawn(move || {
            let hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
            let should_uninit = hr.is_ok() || hr == S_FALSE;

            let last_packed = Arc::new(AtomicU16::new(UNSET_STATE));
            let mut enumerator: Option<IMMDeviceEnumerator> = None;
            let mut endpoint: Option<IAudioEndpointVolume> = None;
            let mut registered_cb: Option<IAudioEndpointVolumeCallback> = None;
            let mut current_id = String::new();
            let mut callback_active = false;
            let mut ticks_since_id_check: u32 = 0;

            const FALLBACK_POLL: Duration = Duration::from_millis(35);
            const CALLBACK_SLEEP: Duration = Duration::from_millis(100);
            const DEVICE_CHECK_TICKS_CB: u32 = 20; // 20 * 100ms = 2s
            const DEVICE_CHECK_TICKS_POLL: u32 = 57; // 57 * 35ms ≈ 2s

            while !thread_stop.load(Ordering::Relaxed) {
                if enumerator.is_none() {
                    enumerator = unsafe {
                        CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL).ok()
                    };
                }

                let check_limit = if callback_active {
                    DEVICE_CHECK_TICKS_CB
                } else {
                    DEVICE_CHECK_TICKS_POLL
                };

                let mut need_rebind = endpoint.is_none();
                if !need_rebind && ticks_since_id_check >= check_limit {
                    ticks_since_id_check = 0;
                    if let Some(ref en) = enumerator {
                        if let Ok(dev) = unsafe { en.GetDefaultAudioEndpoint(eRender, eConsole) } {
                            if let Ok(id_pwstr) = unsafe { dev.GetId() } {
                                let new_id = unsafe { id_pwstr.to_string().unwrap_or_default() };
                                unsafe {
                                    CoTaskMemFree(Some(id_pwstr.as_ptr().cast()));
                                }
                                if new_id != current_id {
                                    need_rebind = true;
                                }
                            }
                        } else {
                            need_rebind = true;
                        }
                    }
                }

                if need_rebind {
                    // Cleanly unregister previous callback before switching devices
                    if let (Some(ep), Some(cb)) = (endpoint.take(), registered_cb.take()) {
                        let _ = unsafe { ep.UnregisterControlChangeNotify(&cb) };
                    }
                    endpoint = None;
                    registered_cb = None;
                    callback_active = false;
                    current_id.clear();
                    ticks_since_id_check = 0;

                    if let Some(ref en) = enumerator {
                        if let Ok((id, ep)) = acquire_default_endpoint(en) {
                            // Seed initial value without flashing HUD on startup
                            if let Ok(initial) = read_volume(&ep) {
                                let packed = pack_state(initial);
                                let prev = last_packed.swap(packed, Ordering::AcqRel);
                                // If switching devices later and volume differs, notify UI
                                if prev != UNSET_STATE && prev != packed {
                                    callback_fn(initial);
                                }
                            }

                            let cb: IAudioEndpointVolumeCallback = EndpointVolumeCallback {
                                last_packed: Arc::clone(&last_packed),
                                on_change: Arc::clone(&callback_fn),
                            }
                            .into();

                            if unsafe { ep.RegisterControlChangeNotify(&cb) }.is_ok() {
                                registered_cb = Some(cb);
                                callback_active = true;
                            }

                            current_id = id;
                            endpoint = Some(ep);
                        }
                    }
                } else if !callback_active {
                    // Clean 35ms polling fallback if COM callback registration failed
                    if let Some(ref ep) = endpoint {
                        match read_volume(ep) {
                            Ok(state) => {
                                let packed = pack_state(state);
                                let prev = last_packed.swap(packed, Ordering::AcqRel);
                                if prev != UNSET_STATE && prev != packed {
                                    callback_fn(state);
                                }
                            }
                            Err(_) => {
                                endpoint = None;
                            }
                        }
                    }
                }

                ticks_since_id_check += 1;
                thread::sleep(if callback_active {
                    CALLBACK_SLEEP
                } else {
                    FALLBACK_POLL
                });
            }

            if let (Some(ep), Some(cb)) = (endpoint.take(), registered_cb.take()) {
                let _ = unsafe { ep.UnregisterControlChangeNotify(&cb) };
            }
            drop(endpoint);
            drop(enumerator);
            if should_uninit {
                unsafe {
                    CoUninitialize();
                }
            }
        });

    VolumeMonitorHandle { stop_flag }
}
