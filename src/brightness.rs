use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::S_FALSE;
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoUninitialize,
};
use windows::Win32::System::Variant::{VARIANT, VT_I4, VT_UI1, VT_UI4, VariantClear};
use windows::Win32::System::Wmi::{
    IWbemClassObject, IWbemLocator, IWbemServices, WBEM_FLAG_FORWARD_ONLY,
    WBEM_FLAG_RETURN_IMMEDIATELY, WBEM_INFINITE, WbemLocator,
};
use windows_core::{BSTR, PCWSTR, w};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BrightnessState {
    pub percent: u8,
    pub available: bool,
}

struct SharedState {
    pending_set: Option<u8>,
    refresh_requested: bool,
    shutdown: bool,
}

struct Shared {
    state: Mutex<SharedState>,
    cvar: Condvar,
}

pub struct BrightnessHandle {
    shared: Arc<Shared>,
    join: Option<JoinHandle<()>>,
}

impl BrightnessHandle {
    /// Queues a brightness change (`0..=100`). Rapid calls coalesce (~25ms) on the
    /// dedicated COM worker thread so slider dragging stays silky smooth.
    pub fn set_brightness(&self, percent: u8) {
        let clamped = percent.min(100);
        let mut guard = match self.shared.state.lock() {
            Ok(g) => g,
            Err(poisoned) => poisoned.into_inner(),
        };
        guard.pending_set = Some(clamped);
        self.shared.cvar.notify_one();
    }

    /// Requests a live hardware brightness read (e.g. when opening Control Center).
    pub fn refresh(&self) {
        let mut guard = match self.shared.state.lock() {
            Ok(g) => g,
            Err(poisoned) => poisoned.into_inner(),
        };
        guard.refresh_requested = true;
        self.shared.cvar.notify_one();
    }
}

impl Drop for BrightnessHandle {
    fn drop(&mut self) {
        if let Ok(mut guard) = self.shared.state.lock() {
            guard.shutdown = true;
            guard.pending_set = None;
        }
        self.shared.cvar.notify_all();
        if let Some(h) = self.join.take() {
            let _ = h.join();
        }
    }
}

pub fn spawn_brightness_backend<F>(on_state: F) -> BrightnessHandle
where
    F: Fn(BrightnessState) + Send + Sync + 'static,
{
    let shared = Arc::new(Shared {
        state: Mutex::new(SharedState {
            pending_set: None,
            refresh_requested: true,
            shutdown: false,
        }),
        cvar: Condvar::new(),
    });
    let worker_shared = Arc::clone(&shared);

    let join = thread::Builder::new()
        .name("taskpill-brightness".into())
        .spawn(move || {
            worker_loop(&worker_shared, on_state);
        })
        .ok();

    BrightnessHandle { shared, join }
}

fn connect_wmi() -> windows_core::Result<IWbemServices> {
    unsafe {
        let locator: IWbemLocator = CoCreateInstance(&WbemLocator, None, CLSCTX_INPROC_SERVER)?;
        let ns = BSTR::from("ROOT\\WMI");
        let services = locator.ConnectServer(
            &ns,
            &BSTR::new(),
            &BSTR::new(),
            &BSTR::new(),
            0,
            &BSTR::new(),
            None,
        )?;
        Ok(services)
    }
}

fn variant_to_u8(val: &VARIANT) -> Option<u8> {
    unsafe {
        let inner = &*val.Anonymous.Anonymous;
        if inner.vt == VT_UI1 {
            Some(inner.Anonymous.bVal.min(100))
        } else if inner.vt == VT_I4 {
            Some(inner.Anonymous.lVal.clamp(0, 100) as u8)
        } else if inner.vt == VT_UI4 {
            Some(inner.Anonymous.ulVal.clamp(0, 100) as u8)
        } else {
            None
        }
    }
}

fn wmi_read_brightness(services: &IWbemServices) -> Option<u8> {
    unsafe {
        let query_lang = BSTR::from("WQL");
        let query = BSTR::from("SELECT CurrentBrightness FROM WmiMonitorBrightness");
        let enumerator = services
            .ExecQuery(
                &query_lang,
                &query,
                WBEM_FLAG_FORWARD_ONLY | WBEM_FLAG_RETURN_IMMEDIATELY,
                None,
            )
            .ok()?;

        let mut objs: [Option<IWbemClassObject>; 1] = [None];
        let mut returned: u32 = 0;
        let hr = enumerator.Next(WBEM_INFINITE, &mut objs, &mut returned);
        if hr.is_err() || returned == 0 {
            return None;
        }
        let obj = objs[0].as_ref()?;
        let mut var = VARIANT::default();
        let res = obj.Get(w!("CurrentBrightness"), 0, &mut var, None, None);
        let out = if res.is_ok() {
            variant_to_u8(&var)
        } else {
            None
        };
        let _ = VariantClear(&mut var);
        out
    }
}

fn wmi_set_brightness(services: &IWbemServices, percent: u8) -> bool {
    unsafe {
        let class_name = BSTR::from("WmiMonitorBrightnessMethods");
        let mut class_obj: Option<IWbemClassObject> = None;
        if services
            .GetObject(&class_name, Default::default(), None, Some(&mut class_obj), None)
            .is_err()
        {
            return false;
        }
        let Some(class_obj) = class_obj else {
            return false;
        };

        let mut in_params_sig: Option<IWbemClassObject> = None;
        if class_obj
            .GetMethod(w!("WmiSetBrightness"), 0, &mut in_params_sig, core::ptr::null_mut())
            .is_err()
        {
            return false;
        }
        let Some(in_params_sig) = in_params_sig else {
            return false;
        };

        let query_lang = BSTR::from("WQL");
        let query = BSTR::from("SELECT * FROM WmiMonitorBrightnessMethods");
        let Ok(enumerator) = services.ExecQuery(
            &query_lang,
            &query,
            WBEM_FLAG_FORWARD_ONLY | WBEM_FLAG_RETURN_IMMEDIATELY,
            None,
        ) else {
            return false;
        };

        let mut any_ok = false;
        loop {
            let mut objs: [Option<IWbemClassObject>; 1] = [None];
            let mut returned: u32 = 0;
            let hr = enumerator.Next(WBEM_INFINITE, &mut objs, &mut returned);
            if hr.is_err() || returned == 0 {
                break;
            }
            let Some(inst) = objs[0].as_ref() else {
                break;
            };

            let mut path_var = VARIANT::default();
            if inst.Get(w!("__PATH"), 0, &mut path_var, None, None).is_err() {
                let _ = VariantClear(&mut path_var);
                continue;
            }
            let inst_path = BSTR::try_from(&path_var).ok();
            let _ = VariantClear(&mut path_var);
            let Some(inst_path) = inst_path else {
                continue;
            };

            let Ok(in_inst) = in_params_sig.SpawnInstance(0) else {
                continue;
            };

            let mut v_timeout = VARIANT::from(1u32);
            let mut v_brightness = VARIANT::from(percent);
            let _ = in_inst.Put(w!("Timeout"), 0, &v_timeout, 0);
            let _ = in_inst.Put(w!("Brightness"), 0, &v_brightness, 0);
            let _ = VariantClear(&mut v_timeout);
            let _ = VariantClear(&mut v_brightness);

            let method = BSTR::from("WmiSetBrightness");
            let mut out_params: Option<IWbemClassObject> = None;
            if services
                .ExecMethod(
                    &inst_path,
                    &method,
                    Default::default(),
                    None,
                    &in_inst,
                    Some(&mut out_params),
                    None,
                )
                .is_ok()
            {
                any_ok = true;
            }
        }
        any_ok
    }
}

// --- Lightweight DDC/CI fallback via dxva2.dll for external desktop monitors ---
mod ddc {
    use core::ffi::c_void;
    use core::mem::transmute;
    use std::sync::OnceLock;
    use windows_sys::Win32::Foundation::{HANDLE, POINT};
    use windows_sys::Win32::Graphics::Gdi::{MONITOR_DEFAULTTOPRIMARY, MonitorFromPoint};
    use windows_sys::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct PhysicalMonitor {
        h_physical_monitor: HANDLE,
        sz_physical_monitor_description: [u16; 128],
    }

    type GetNumFn = unsafe extern "system" fn(*mut c_void, *mut u32) -> i32;
    type GetPhysFn = unsafe extern "system" fn(*mut c_void, u32, *mut PhysicalMonitor) -> i32;
    type DestroyPhysFn = unsafe extern "system" fn(u32, *mut PhysicalMonitor) -> i32;
    type GetBrightFn = unsafe extern "system" fn(HANDLE, *mut u32, *mut u32, *mut u32) -> i32;
    type SetBrightFn = unsafe extern "system" fn(HANDLE, u32) -> i32;

    struct Dxva2Fns {
        get_num: GetNumFn,
        get_phys: GetPhysFn,
        destroy_phys: DestroyPhysFn,
        get_bright: GetBrightFn,
        set_bright: SetBrightFn,
    }

    fn load_dxva2() -> Option<&'static Dxva2Fns> {
        static FNS: OnceLock<Option<Dxva2Fns>> = OnceLock::new();
        FNS.get_or_init(|| unsafe {
            let name: [u16; 10] = [
                b'd' as u16, b'x' as u16, b'v' as u16, b'a' as u16, b'2' as u16, b'.' as u16,
                b'd' as u16, b'l' as u16, b'l' as u16, 0,
            ];
            let m = LoadLibraryW(name.as_ptr());
            if m.is_null() {
                return None;
            }
            Some(Dxva2Fns {
                get_num: transmute(GetProcAddress(
                    m,
                    c"GetNumberOfPhysicalMonitorsFromHMONITOR".as_ptr().cast(),
                )?),
                get_phys: transmute(GetProcAddress(
                    m,
                    c"GetPhysicalMonitorsFromHMONITOR".as_ptr().cast(),
                )?),
                destroy_phys: transmute(GetProcAddress(
                    m,
                    c"DestroyPhysicalMonitors".as_ptr().cast(),
                )?),
                get_bright: transmute(GetProcAddress(m, c"GetMonitorBrightness".as_ptr().cast())?),
                set_bright: transmute(GetProcAddress(m, c"SetMonitorBrightness".as_ptr().cast())?),
            })
        })
        .as_ref()
    }

    fn with_primary_monitor<T>(f: impl FnOnce(&Dxva2Fns, HANDLE) -> Option<T>) -> Option<T> {
        let fns = load_dxva2()?;
        unsafe {
            let hmon = MonitorFromPoint(POINT { x: 0, y: 0 }, MONITOR_DEFAULTTOPRIMARY);
            if hmon.is_null() {
                return None;
            }
            let mut count: u32 = 0;
            if (fns.get_num)(hmon, &mut count) == 0 || count == 0 {
                return None;
            }
            let mut list = vec![
                PhysicalMonitor {
                    h_physical_monitor: core::ptr::null_mut(),
                    sz_physical_monitor_description: [0u16; 128],
                };
                count as usize
            ];
            if (fns.get_phys)(hmon, count, list.as_mut_ptr()) == 0 {
                return None;
            }
            let out = f(fns, list[0].h_physical_monitor);
            let _ = (fns.destroy_phys)(count, list.as_mut_ptr());
            out
        }
    }

    pub fn read_brightness() -> Option<u8> {
        with_primary_monitor(|fns, h| unsafe {
            let (mut min_b, mut cur_b, mut max_b) = (0u32, 0u32, 0u32);
            if (fns.get_bright)(h, &mut min_b, &mut cur_b, &mut max_b) == 0 || max_b <= min_b {
                return None;
            }
            let pct = ((cur_b.saturating_sub(min_b)) as f32 / (max_b - min_b) as f32 * 100.0)
                .round()
                .clamp(0.0, 100.0) as u8;
            Some(pct)
        })
    }

    pub fn set_brightness(percent: u8) -> bool {
        with_primary_monitor(|fns, h| unsafe {
            let (mut min_b, mut _cur_b, mut max_b) = (0u32, 0u32, 0u32);
            if (fns.get_bright)(h, &mut min_b, &mut _cur_b, &mut max_b) == 0 || max_b <= min_b {
                return None;
            }
            let target = min_b + ((max_b - min_b) as f32 * (percent.min(100) as f32 / 100.0)).round() as u32;
            ((fns.set_bright)(h, target) != 0).then_some(())
        })
        .is_some()
    }
}

fn worker_loop<F>(shared: &Shared, on_state: F)
where
    F: Fn(BrightnessState) + Send + Sync + 'static,
{
    let hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
    let should_uninit = hr.is_ok() || hr == S_FALSE;

    let mut wmi_services: Option<IWbemServices> = connect_wmi().ok();
    let mut use_ddc = false;
    let mut last_apply = Instant::now() - Duration::from_secs(1);

    // Silence unused import lint for PCWSTR if not needed directly
    let _ = core::mem::size_of::<PCWSTR>();

    loop {
        let (pending_set, do_refresh) = {
            let mut guard = match shared.state.lock() {
                Ok(g) => g,
                Err(poisoned) => poisoned.into_inner(),
            };
            while !guard.shutdown && guard.pending_set.is_none() && !guard.refresh_requested {
                guard = match shared.cvar.wait(guard) {
                    Ok(g) => g,
                    Err(poisoned) => poisoned.into_inner(),
                };
            }
            if guard.shutdown {
                break;
            }
            (guard.pending_set.take(), core::mem::take(&mut guard.refresh_requested))
        };

        if let Some(target_pct) = pending_set {
            // ~25ms coalescing for silky slider dragging without hammering WMI
            let elapsed = last_apply.elapsed();
            if elapsed < Duration::from_millis(25) {
                thread::sleep(Duration::from_millis(25) - elapsed);
                // Grab any newer coalesced value that arrived during sleep
                let newer = match shared.state.lock() {
                    Ok(mut g) => g.pending_set.take(),
                    Err(poisoned) => poisoned.into_inner().pending_set.take(),
                };
                let pct = newer.unwrap_or(target_pct);
                let ok = if !use_ddc {
                    if wmi_services.is_none() {
                        wmi_services = connect_wmi().ok();
                    }
                    if let Some(ref svc) = wmi_services {
                        if wmi_set_brightness(svc, pct) {
                            true
                        } else if ddc::set_brightness(pct) {
                            use_ddc = true;
                            true
                        } else {
                            false
                        }
                    } else if ddc::set_brightness(pct) {
                        use_ddc = true;
                        true
                    } else {
                        false
                    }
                } else {
                    ddc::set_brightness(pct)
                };
                last_apply = Instant::now();
                if !ok {
                    on_state(BrightnessState {
                        percent: pct,
                        available: false,
                    });
                }
            } else {
                let ok = if !use_ddc {
                    if wmi_services.is_none() {
                        wmi_services = connect_wmi().ok();
                    }
                    if let Some(ref svc) = wmi_services {
                        if wmi_set_brightness(svc, target_pct) {
                            true
                        } else if ddc::set_brightness(target_pct) {
                            use_ddc = true;
                            true
                        } else {
                            false
                        }
                    } else if ddc::set_brightness(target_pct) {
                        use_ddc = true;
                        true
                    } else {
                        false
                    }
                } else {
                    ddc::set_brightness(target_pct)
                };
                last_apply = Instant::now();
                if !ok {
                    on_state(BrightnessState {
                        percent: target_pct,
                        available: false,
                    });
                }
            }
        }

        if do_refresh {
            let mut found = None;
            if !use_ddc {
                if wmi_services.is_none() {
                    wmi_services = connect_wmi().ok();
                }
                if let Some(ref svc) = wmi_services {
                    found = wmi_read_brightness(svc);
                }
            }
            if found.is_none() {
                if let Some(pct) = ddc::read_brightness() {
                    use_ddc = true;
                    found = Some(pct);
                }
            }
            match found {
                Some(pct) => on_state(BrightnessState {
                    percent: pct,
                    available: true,
                }),
                None => on_state(BrightnessState {
                    percent: 70,
                    available: false,
                }),
            }
        }
    }

    drop(wmi_services);
    if should_uninit {
        unsafe {
            CoUninitialize();
        }
    }
}
