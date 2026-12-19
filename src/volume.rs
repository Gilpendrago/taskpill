use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use windows::Win32::Foundation::S_FALSE;
use windows::Win32::Media::Audio::Endpoints::IAudioEndpointVolume;
use windows::Win32::Media::Audio::{
    IMMDeviceEnumerator, MMDeviceEnumerator, eConsole, eRender,
};
use windows::Win32::System::Com::{
    CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoUninitialize,
};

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

fn acquire_endpoint_volume(enumerator: &IMMDeviceEnumerator) -> windows::core::Result<IAudioEndpointVolume> {
    unsafe {
        let device = enumerator.GetDefaultAudioEndpoint(eRender, eConsole)?;
        device.Activate::<IAudioEndpointVolume>(CLSCTX_ALL, None)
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

/// Spawns a passive background thread polling the default Windows render endpoint
/// every ~120ms (no keyboard hooks, 100% anti-cheat safe).
/// Ignores the initial startup sample so the HUD does not flash on launch.
pub fn spawn_volume_monitor<F>(on_change: F) -> VolumeMonitorHandle
where
    F: Fn(VolumeState) + Send + 'static,
{
    let stop_flag = Arc::new(AtomicBool::new(false));
    let thread_stop = Arc::clone(&stop_flag);

    let _ = thread::Builder::new()
        .name("notchrs-vol".into())
        .spawn(move || {
            let hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
            let should_uninit = hr.is_ok() || hr == S_FALSE;

            let mut enumerator: Option<IMMDeviceEnumerator> = None;
            let mut endpoint: Option<IAudioEndpointVolume> = None;
            let mut last_refresh = Instant::now() - Duration::from_secs(10);
            let mut last_state: Option<VolumeState> = None;

            const POLL_INTERVAL: Duration = Duration::from_millis(120);
            const ENDPOINT_REFRESH_INTERVAL: Duration = Duration::from_secs(2);

            while !thread_stop.load(Ordering::Relaxed) {
                let needs_refresh =
                    endpoint.is_none() || last_refresh.elapsed() >= ENDPOINT_REFRESH_INTERVAL;

                if needs_refresh {
                    if enumerator.is_none() {
                        enumerator = unsafe {
                            CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL).ok()
                        };
                    }
                    if let Some(ref en) = enumerator {
                        endpoint = acquire_endpoint_volume(en).ok();
                    } else {
                        endpoint = None;
                    }
                    last_refresh = Instant::now();
                }

                if let Some(ref ep) = endpoint {
                    match read_volume(ep) {
                        Ok(state) => match last_state {
                            None => {
                                // Ignore initial startup sample so HUD does not flash on launch
                                last_state = Some(state);
                            }
                            Some(prev) if prev != state => {
                                last_state = Some(state);
                                on_change(state);
                            }
                            Some(_) => {}
                        },
                        Err(_) => {
                            // Endpoint invalidated (device unplug / Bluetooth switch) -> refresh next cycle
                            endpoint = None;
                            last_refresh = Instant::now() - ENDPOINT_REFRESH_INTERVAL;
                        }
                    }
                }

                thread::sleep(POLL_INTERVAL);
            }

            // Drop COM interfaces before CoUninitialize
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
