use core::ffi::c_void;
use core::mem::size_of;
use core::ptr::null_mut;
use core::sync::atomic::{AtomicBool, Ordering};
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::{Duration, Instant};

use windows::Devices::Bluetooth::{
    BluetoothConnectionStatus, BluetoothDevice, BluetoothLEDevice,
};
use windows::Devices::Enumeration::{DeviceInformation, DevicePairingResultStatus};
use windows::Devices::Radios::{Radio, RadioAccessStatus, RadioKind, RadioState};
use windows::Win32::Devices::Bluetooth::{
    BLUETOOTH_ADDRESS, BLUETOOTH_DEVICE_INFO, BLUETOOTH_DEVICE_SEARCH_PARAMS,
    BluetoothFindDeviceClose, BluetoothFindFirstDevice, BluetoothFindNextDevice,
    BluetoothRemoveDevice,
};
use windows::Win32::Devices::DeviceAndDriverInstallation::{
    DIGCF_ALLCLASSES, DIGCF_PRESENT, SP_DEVINFO_DATA, SetupDiDestroyDeviceInfoList,
    SetupDiEnumDeviceInfo, SetupDiGetClassDevsW, SetupDiGetDeviceInstanceIdW,
    SetupDiGetDevicePropertyW,
};
use windows::Win32::Devices::Properties::{DEVPROP_TYPE_BYTE, DEVPROPTYPE};
use windows::Win32::Foundation::{DEVPROPKEY, PROPERTYKEY};
use windows::Win32::Media::Audio::{
    DEVICE_STATE, DEVICE_STATE_ACTIVE, DEVICE_STATE_DISABLED, DEVICE_STATE_NOTPRESENT,
    DEVICE_STATE_UNPLUGGED, IConnector, IDeviceTopology, IMMDeviceEnumerator, IPart,
    MMDeviceEnumerator, eAll,
};
use windows::Win32::Media::KernelStreaming::{
    IKsControl, KSIDENTIFIER, KSIDENTIFIER_0, KSIDENTIFIER_0_0,
};
use windows::Win32::System::Com::{
    CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoUninitialize,
    STGM_READ,
};
use windows_core::{GUID, Interface};

// {104EA319-6EE2-4701-BD47-8DDBF425BBE5}, pid 2
const DEVPKEY_BLUETOOTH_BATTERY: DEVPROPKEY = DEVPROPKEY {
    fmtid: GUID::from_u128(0x104EA319_6EE2_4701_BD47_8DDBF425BBE5),
    pid: 2,
};

// {7FA06C40-B8F6-4C7E-8556-E8C33A12E54D}
const KSPROPSETID_BT_AUDIO: GUID = GUID::from_u128(0x7FA06C40_B8F6_4C7E_8556_E8C33A12E54D);
const KSPROPERTY_ONESHOT_RECONNECT: u32 = 1;
const KSPROPERTY_ONESHOT_DISCONNECT: u32 = 2;
const KSPROPERTY_TYPE_GET: u32 = 0x0000_0001;

// PKEY_Device_FriendlyName {A45C254E-DF1C-4EFD-8020-67D146A850E0}, pid 14
const PKEY_DEVICE_FRIENDLY_NAME: PROPERTYKEY = PROPERTYKEY {
    fmtid: GUID::from_u128(0xA45C254E_DF1C_4EFD_8020_67D146A850E0),
    pid: 14,
};

// PKEY_Device_DeviceDesc {A45C254E-DF1C-4EFD-8020-67D146A850E0}, pid 2
const PKEY_DEVICE_DESC: PROPERTYKEY = PROPERTYKEY {
    fmtid: GUID::from_u128(0xA45C254E_DF1C_4EFD_8020_67D146A850E0),
    pid: 2,
};

static BT_TOGGLE_IN_FLIGHT: AtomicBool = AtomicBool::new(false);

pub fn is_toggle_in_flight() -> bool {
    BT_TOGGLE_IN_FLIGHT.load(Ordering::Acquire)
}

pub fn try_begin_toggle() -> bool {
    BT_TOGGLE_IN_FLIGHT
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .is_ok()
}

struct ComGuard {
    initialized: bool,
}

impl ComGuard {
    fn new_mta() -> Self {
        let hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        Self {
            initialized: hr.is_ok(),
        }
    }
}

impl Drop for ComGuard {
    fn drop(&mut self) {
        if self.initialized {
            unsafe { CoUninitialize() };
        }
    }
}

#[derive(Clone, Debug)]
pub struct BtDevice {
    pub name: String,
    pub address: u64,
    pub address_hex: String,
    pub device_id: String,
    pub is_ble: bool,
    pub connected: bool,
    /// 0 = Headphones/Earbuds, 1 = Speaker, 2 = Controller, 3 = Mouse, 4 = Keyboard, 5 = Phone, 6 = Generic
    pub category: i32,
    /// -1 if unavailable, else 0..=100
    pub battery: i32,
    pub class_of_device: u32,
}

#[derive(Clone, Debug, Default)]
pub struct BtSnapshot {
    pub available: bool,
    pub radio_on: bool,
    pub radio_busy: bool,
    pub loading_devices: bool,
    pub scanning: bool,
    pub busy_addr: String,
    pub status_text: String,
    pub connected_count: i32,
    pub audio_connected: bool,
    pub paired: Vec<BtDevice>,
    pub discovered: Vec<BtDevice>,
}

#[derive(Debug)]
pub enum BtCommand {
    SetTabOpen(bool),
    RefreshNow,
    ToggleRadio(bool),
    StartScan,
    StopScan,
    Connect {
        address: u64,
        name: String,
        is_ble: bool,
    },
    Disconnect {
        address: u64,
        name: String,
        is_ble: bool,
    },
    Unpair {
        address: u64,
        device_id: String,
        is_ble: bool,
    },
    Pair {
        address: u64,
        device_id: String,
        is_ble: bool,
    },
}

fn format_mac_compact(addr: u64) -> String {
    format!("{addr:012X}")
}

fn infer_category(cod: u32, name: &str) -> i32 {
    let lower = name.to_ascii_lowercase();
    if lower.contains("airpod")
        || lower.contains("bud")
        || lower.contains("headphone")
        || lower.contains("headset")
        || lower.contains("wh-1000")
        || lower.contains("wf-1000")
        || lower.contains("qc")
        || lower.contains("beats")
        || lower.contains("pods")
        || lower.contains("ear")
        || lower.contains("sony xm")
        || lower.contains("bose")
    {
        return 0;
    }
    if lower.contains("speaker")
        || lower.contains("jbl")
        || lower.contains("marshall")
        || lower.contains("soundbar")
        || lower.contains("boom")
    {
        return 1;
    }
    if lower.contains("controller")
        || lower.contains("xbox")
        || lower.contains("dualsense")
        || lower.contains("dualshock")
        || lower.contains("gamepad")
        || lower.contains("pro con")
    {
        return 2;
    }
    if lower.contains("mouse") || lower.contains("mx master") || lower.contains("mx anywhere") {
        return 3;
    }
    if lower.contains("keyboard") || lower.contains("keychron") || lower.contains("mx keys") {
        return 4;
    }
    if lower.contains("iphone")
        || lower.contains("pixel")
        || lower.contains("galaxy")
        || lower.contains("phone")
        || lower.contains("oneplus")
        || lower.contains("xiaomi")
    {
        return 5;
    }

    // Class of Device fallback: Major (bits 8..12), Minor (bits 2..7)
    let major = (cod >> 8) & 0x1F;
    let minor = (cod >> 2) & 0x3F;
    match major {
        4 => {
            // Audio/Video
            match minor {
                1 | 2 | 6 => 0,      // Wearable headset / hands-free / headphones
                4 | 5 | 8 => 1,      // Microphone / loudspeaker / portable audio
                _ => 0,
            }
        }
        5 => {
            // Peripheral
            let hi = (minor >> 4) & 0x03;
            let lo = minor & 0x0F;
            if hi == 1 {
                4 // Keyboard
            } else if hi == 2 {
                3 // Pointing device / Mouse
            } else if lo == 1 || lo == 2 {
                2 // Joystick / Gamepad
            } else {
                6
            }
        }
        2 => 5, // Phone
        _ => 6, // Generic
    }
}

fn find_bt_radio() -> Option<Radio> {
    let _ = Radio::RequestAccessAsync().and_then(|op| op.join());
    let radios = Radio::GetRadiosAsync().ok()?.join().ok()?;
    let count = radios.Size().ok()?;
    for i in 0..count {
        if let Ok(radio) = radios.GetAt(i) {
            if let Ok(kind) = radio.Kind() {
                if kind == RadioKind::Bluetooth {
                    return Some(radio);
                }
            }
        }
    }
    None
}

fn query_bt_radio_on() -> Option<bool> {
    let radio = find_bt_radio()?;
    let state = radio.State().ok()?;
    Some(state == RadioState::On)
}

fn set_bt_radio_state(turn_on: bool) -> Result<(), String> {
    let radio = find_bt_radio().ok_or_else(|| "Bluetooth radio unavailable".to_string())?;
    let target = if turn_on {
        RadioState::On
    } else {
        RadioState::Off
    };
    let status = radio
        .SetStateAsync(target)
        .and_then(|op| op.join())
        .map_err(|_| "Windows denied radio toggle".to_string())?;
    if status != RadioAccessStatus::Allowed {
        return Err("Radio permission denied".to_string());
    }
    // Lightly poll radio state every ~120ms up to ~1.5s until it matches target
    let deadline = Instant::now() + Duration::from_millis(1500);
    while Instant::now() < deadline {
        if let Ok(st) = radio.State() {
            if (st == RadioState::On) == turn_on {
                return Ok(());
            }
        }
        std::thread::sleep(Duration::from_millis(120));
    }
    Err("Radio did not change state".to_string())
}

/// Queries `DEVPKEY_Bluetooth_Battery` via PnP SetupDi and returns a map of
/// lowercase 12-hex-char MAC address substrings to battery percentages (0..=100).
fn query_bt_battery_map() -> HashMap<String, i32> {
    let mut map: HashMap<String, i32> = HashMap::new();
    let hdev = match unsafe {
        SetupDiGetClassDevsW(None, None, None, DIGCF_ALLCLASSES | DIGCF_PRESENT)
    } {
        Ok(h) => h,
        Err(_) => return map,
    };

    let mut idx: u32 = 0;
    let mut id_buf = [0u16; 512];
    loop {
        let mut dev_data = SP_DEVINFO_DATA {
            cbSize: size_of::<SP_DEVINFO_DATA>() as u32,
            ..Default::default()
        };
        if unsafe { SetupDiEnumDeviceInfo(hdev, idx, &mut dev_data) }.is_err() {
            break;
        }
        idx += 1;

        let mut prop_type = DEVPROPTYPE::default();
        let mut val_buf = [0u8; 4];
        let mut req_size: u32 = 0;
        let ok = unsafe {
            SetupDiGetDevicePropertyW(
                hdev,
                &dev_data,
                &DEVPKEY_BLUETOOTH_BATTERY,
                &mut prop_type,
                Some(&mut val_buf),
                Some(&mut req_size),
                0,
            )
        };
        if ok.is_err() || prop_type != DEVPROP_TYPE_BYTE || req_size == 0 {
            continue;
        }
        let pct = val_buf[0] as i32;
        if !(0..=100).contains(&pct) {
            continue;
        }

        let mut id_len: u32 = 0;
        if unsafe {
            SetupDiGetDeviceInstanceIdW(hdev, &dev_data, Some(&mut id_buf), Some(&mut id_len))
        }
        .is_err()
        {
            continue;
        }
        let nul = id_buf
            .iter()
            .position(|&c| c == 0)
            .unwrap_or((id_len as usize).min(id_buf.len()));
        let inst = String::from_utf16_lossy(&id_buf[..nul]).to_ascii_uppercase();
        if !inst.contains("BTHENUM") && !inst.contains("BTHLE") {
            continue;
        }

        // Extract 12-hex MAC token (e.g. DEV_AABBCCDDEEFF or &AABBCCDDEEFF_)
        if let Some(mac) = extract_mac_from_instance_id(&inst) {
            map.insert(mac, pct);
        }
    }

    unsafe {
        let _ = SetupDiDestroyDeviceInfoList(hdev);
    }
    map
}

fn extract_mac_from_instance_id(inst_upper: &str) -> Option<String> {
    if let Some(pos) = inst_upper.find("DEV_") {
        let rest = &inst_upper[pos + 4..];
        if rest.len() >= 12 && rest[..12].bytes().all(|b| b.is_ascii_hexdigit()) {
            return Some(rest[..12].to_string());
        }
    }
    let bytes = inst_upper.as_bytes();
    let mut i = 0;
    while i + 12 <= bytes.len() {
        let slice = &bytes[i..i + 12];
        if slice.iter().all(|b| b.is_ascii_hexdigit()) {
            let prev_ok = i == 0 || !bytes[i - 1].is_ascii_hexdigit();
            let next_ok = i + 12 == bytes.len() || !bytes[i + 12].is_ascii_hexdigit();
            if prev_ok && next_ok {
                return Some(inst_upper[i..i + 12].to_string());
            }
            i += 12;
        } else {
            i += 1;
        }
    }
    None
}

fn enumerate_classic_paired() -> Vec<BtDevice> {
    let mut out = Vec::new();
    let params = BLUETOOTH_DEVICE_SEARCH_PARAMS {
        dwSize: size_of::<BLUETOOTH_DEVICE_SEARCH_PARAMS>() as u32,
        fReturnAuthenticated: true.into(),
        fReturnRemembered: true.into(),
        fReturnUnknown: false.into(),
        fReturnConnected: true.into(),
        fIssueInquiry: false.into(),
        cTimeoutMultiplier: 0,
        hRadio: windows::Win32::Foundation::HANDLE::default(),
    };
    let mut info = BLUETOOTH_DEVICE_INFO {
        dwSize: size_of::<BLUETOOTH_DEVICE_INFO>() as u32,
        ..Default::default()
    };

    let Ok(hfind) = (unsafe { BluetoothFindFirstDevice(&params, &mut info) }) else {
        return out;
    };

    loop {
        let addr = unsafe { info.Address.Anonymous.ullLong };
        if addr != 0 {
            let nul = info
                .szName
                .iter()
                .position(|&c| c == 0)
                .unwrap_or(info.szName.len());
            let raw_name = String::from_utf16_lossy(&info.szName[..nul])
                .trim()
                .to_string();
            let name = if raw_name.is_empty() {
                format!("Bluetooth {:04X}", addr & 0xFFFF)
            } else {
                raw_name
            };
            let connected = info.fConnected.as_bool();
            let category = infer_category(info.ulClassofDevice, &name);
            out.push(BtDevice {
                name,
                address: addr,
                address_hex: format_mac_compact(addr),
                device_id: String::new(),
                is_ble: false,
                connected,
                category,
                battery: -1,
                class_of_device: info.ulClassofDevice,
            });
        }
        info = BLUETOOTH_DEVICE_INFO {
            dwSize: size_of::<BLUETOOTH_DEVICE_INFO>() as u32,
            ..Default::default()
        };
        if unsafe { BluetoothFindNextDevice(hfind, &mut info) }.is_err() {
            break;
        }
    }

    unsafe {
        let _ = BluetoothFindDeviceClose(hfind);
    }
    out
}

fn enumerate_ble_paired() -> Vec<BtDevice> {
    let mut out = Vec::new();
    let Ok(selector) = BluetoothLEDevice::GetDeviceSelectorFromPairingState(true) else {
        return out;
    };
    let Ok(collection) = DeviceInformation::FindAllAsyncAqsFilter(&selector).and_then(|op| op.join())
    else {
        return out;
    };
    let count = collection.Size().unwrap_or(0);
    for i in 0..count {
        let Ok(di) = collection.GetAt(i) else {
            continue;
        };
        let Ok(id_h) = di.Id() else {
            continue;
        };
        let id = id_h.to_string();
        let name = di
            .Name()
            .map(|s| s.to_string().trim().to_string())
            .unwrap_or_default();
        let mut addr: u64 = 0;
        let mut connected = false;
        if let Ok(ble_op) = BluetoothLEDevice::FromIdAsync(&id_h) {
            if let Ok(ble) = ble_op.join() {
                addr = ble.BluetoothAddress().unwrap_or(0);
                connected = ble
                    .ConnectionStatus()
                    .map(|s| s == BluetoothConnectionStatus::Connected)
                    .unwrap_or(false);
                let _ = ble.Close();
            }
        }
        if addr == 0 {
            continue;
        }
        let display = if name.is_empty() {
            format!("BLE {:04X}", addr & 0xFFFF)
        } else {
            name
        };
        let category = infer_category(0, &display);
        out.push(BtDevice {
            name: display,
            address: addr,
            address_hex: format_mac_compact(addr),
            device_id: id,
            is_ble: true,
            connected,
            category,
            battery: -1,
            class_of_device: 0,
        });
    }
    out
}

fn snapshot_paired(include_battery: bool) -> (Vec<BtDevice>, i32, bool) {
    let mut by_addr: HashMap<u64, BtDevice> = HashMap::new();
    for dev in enumerate_classic_paired() {
        by_addr.insert(dev.address, dev);
    }
    for dev in enumerate_ble_paired() {
        match by_addr.get_mut(&dev.address) {
            Some(existing) => {
                existing.connected |= dev.connected;
                if existing.device_id.is_empty() && !dev.device_id.is_empty() {
                    existing.device_id = dev.device_id;
                }
                if existing.name.starts_with("Bluetooth ") && !dev.name.starts_with("BLE ") {
                    existing.name = dev.name;
                    existing.category = infer_category(existing.class_of_device, &existing.name);
                }
            }
            None => {
                by_addr.insert(dev.address, dev);
            }
        }
    }

    if include_battery && !by_addr.is_empty() {
        let bat_map = query_bt_battery_map();
        for dev in by_addr.values_mut() {
            if let Some(&pct) = bat_map.get(&dev.address_hex) {
                dev.battery = pct;
            }
        }
    }

    let mut list: Vec<BtDevice> = by_addr.into_values().collect();
    list.sort_by(|a, b| {
        b.connected
            .cmp(&a.connected)
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
    });

    let connected_count = list.iter().filter(|d| d.connected).count() as i32;
    let audio_connected = list
        .iter()
        .any(|d| d.connected && (d.category == 0 || d.category == 1));
    (list, connected_count, audio_connected)
}

/// Attempts native Windows Bluetooth audio connect/disconnect via `IDeviceTopology`
/// + `IKsControl::KsProperty` (`KSPROPSETID_BtAudio`).
fn bt_audio_ks_command(target_name: &str, connect: bool) -> Result<(), String> {
    let target_lower = target_name.trim().to_ascii_lowercase();
    if target_lower.is_empty() {
        return Err("Invalid device name".to_string());
    }

    let enumerator: IMMDeviceEnumerator =
        unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL) }
            .map_err(|_| "Audio enumerator unavailable".to_string())?;

    let state_mask = DEVICE_STATE(
        DEVICE_STATE_ACTIVE.0
            | DEVICE_STATE_DISABLED.0
            | DEVICE_STATE_NOTPRESENT.0
            | DEVICE_STATE_UNPLUGGED.0,
    );
    let collection = unsafe { enumerator.EnumAudioEndpoints(eAll, state_mask) }
        .map_err(|_| "No audio endpoints".to_string())?;
    let count = unsafe { collection.GetCount() }.unwrap_or(0);
    let mut matched_any = false;
    let mut succeeded_any = false;

    for i in 0..count {
        let Ok(dev) = (unsafe { collection.Item(i) }) else {
            continue;
        };
        let Ok(store) = (unsafe { dev.OpenPropertyStore(STGM_READ) }) else {
            continue;
        };

        let friendly = unsafe { store.GetValue(&PKEY_DEVICE_FRIENDLY_NAME) }
            .ok()
            .map(|v| v.to_string().to_ascii_lowercase())
            .unwrap_or_default();
        let desc = unsafe { store.GetValue(&PKEY_DEVICE_DESC) }
            .ok()
            .map(|v| v.to_string().to_ascii_lowercase())
            .unwrap_or_default();

        if !friendly.contains(&target_lower) && !desc.contains(&target_lower) {
            continue;
        }
        matched_any = true;

        let Ok(topo) = (unsafe { dev.Activate::<IDeviceTopology>(CLSCTX_ALL, None) }) else {
            continue;
        };
        let conn_count = unsafe { topo.GetConnectorCount() }.unwrap_or(0);
        for ci in 0..conn_count {
            let Ok(conn) = (unsafe { topo.GetConnector(ci) }) else {
                continue;
            };
            let Ok(other_conn): Result<IConnector, _> = (unsafe { conn.GetConnectedTo() }) else {
                continue;
            };
            let Ok(part) = other_conn.cast::<IPart>() else {
                continue;
            };
            let Ok(other_topo) = (unsafe { part.GetTopologyObject() }) else {
                continue;
            };
            let Ok(dev_id_pwstr) = (unsafe { other_topo.GetDeviceId() }) else {
                continue;
            };
            let Ok(target_mm) = (unsafe { enumerator.GetDevice(dev_id_pwstr) }) else {
                unsafe { windows::Win32::System::Com::CoTaskMemFree(Some(dev_id_pwstr.0.cast())) };
                continue;
            };
            unsafe { windows::Win32::System::Com::CoTaskMemFree(Some(dev_id_pwstr.0.cast())) };

            let Ok(ks) = (unsafe { target_mm.Activate::<IKsControl>(CLSCTX_ALL, None) }) else {
                continue;
            };

            let prop = KSIDENTIFIER {
                Anonymous: KSIDENTIFIER_0 {
                    Anonymous: KSIDENTIFIER_0_0 {
                        Set: KSPROPSETID_BT_AUDIO,
                        Id: if connect {
                            KSPROPERTY_ONESHOT_RECONNECT
                        } else {
                            KSPROPERTY_ONESHOT_DISCONNECT
                        },
                        Flags: KSPROPERTY_TYPE_GET,
                    },
                },
            };
            let mut returned: u32 = 0;
            let res = unsafe {
                ks.KsProperty(
                    &prop,
                    size_of::<KSIDENTIFIER>() as u32,
                    null_mut::<c_void>(),
                    0,
                    &mut returned,
                )
            };
            if res.is_ok() {
                succeeded_any = true;
            }
        }
    }

    if succeeded_any {
        Ok(())
    } else if matched_any {
        Err("Use Settings to toggle this device".to_string())
    } else {
        Err("Not a Classic audio device — open Settings".to_string())
    }
}

fn run_discovery_scan(
    cancel: &Arc<AtomicBool>,
    paired_addrs: &HashMap<u64, ()>,
) -> Vec<BtDevice> {
    let mut found: HashMap<u64, BtDevice> = HashMap::new();

    // Classic inquiry (~5.12s when cTimeoutMultiplier = 4)
    let params = BLUETOOTH_DEVICE_SEARCH_PARAMS {
        dwSize: size_of::<BLUETOOTH_DEVICE_SEARCH_PARAMS>() as u32,
        fReturnAuthenticated: false.into(),
        fReturnRemembered: false.into(),
        fReturnUnknown: true.into(),
        fReturnConnected: false.into(),
        fIssueInquiry: true.into(),
        cTimeoutMultiplier: 4,
        hRadio: windows::Win32::Foundation::HANDLE::default(),
    };
    let mut info = BLUETOOTH_DEVICE_INFO {
        dwSize: size_of::<BLUETOOTH_DEVICE_INFO>() as u32,
        ..Default::default()
    };

    if let Ok(hfind) = unsafe { BluetoothFindFirstDevice(&params, &mut info) } {
        loop {
            if cancel.load(Ordering::Acquire) {
                break;
            }
            let addr = unsafe { info.Address.Anonymous.ullLong };
            if addr != 0 && !paired_addrs.contains_key(&addr) {
                let nul = info
                    .szName
                    .iter()
                    .position(|&c| c == 0)
                    .unwrap_or(info.szName.len());
                let raw_name = String::from_utf16_lossy(&info.szName[..nul])
                    .trim()
                    .to_string();
                let name = if raw_name.is_empty() {
                    format!("Device {:04X}", addr & 0xFFFF)
                } else {
                    raw_name
                };
                let category = infer_category(info.ulClassofDevice, &name);
                found.insert(
                    addr,
                    BtDevice {
                        name,
                        address: addr,
                        address_hex: format_mac_compact(addr),
                        device_id: String::new(),
                        is_ble: false,
                        connected: false,
                        category,
                        battery: -1,
                        class_of_device: info.ulClassofDevice,
                    },
                );
            }
            info = BLUETOOTH_DEVICE_INFO {
                dwSize: size_of::<BLUETOOTH_DEVICE_INFO>() as u32,
                ..Default::default()
            };
            if unsafe { BluetoothFindNextDevice(hfind, &mut info) }.is_err() {
                break;
            }
        }
        unsafe {
            let _ = BluetoothFindDeviceClose(hfind);
        }
    }

    if !cancel.load(Ordering::Acquire) {
        if let Ok(selector) = BluetoothLEDevice::GetDeviceSelectorFromPairingState(false) {
            if let Ok(watcher) = DeviceInformation::CreateWatcherAqsFilter(&selector) {
                let _ = watcher.Start();
                let start = Instant::now();
                while start.elapsed() < Duration::from_secs(3) && !cancel.load(Ordering::Acquire) {
                    std::thread::sleep(Duration::from_millis(200));
                }
                let _ = watcher.Stop();
            }
            if !cancel.load(Ordering::Acquire) {
                if let Ok(col) =
                    DeviceInformation::FindAllAsyncAqsFilter(&selector).and_then(|op| op.join())
                {
                    let count = col.Size().unwrap_or(0).min(20);
                    for i in 0..count {
                        if cancel.load(Ordering::Acquire) {
                            break;
                        }
                        let Ok(di) = col.GetAt(i) else {
                            continue;
                        };
                        let name = di
                            .Name()
                            .map(|s| s.to_string().trim().to_string())
                            .unwrap_or_default();
                        if name.is_empty() {
                            continue;
                        }
                        let Ok(id_h) = di.Id() else {
                            continue;
                        };
                        let mut addr = 0u64;
                        if let Ok(ble_op) = BluetoothLEDevice::FromIdAsync(&id_h) {
                            if let Ok(ble) = ble_op.join() {
                                addr = ble.BluetoothAddress().unwrap_or(0);
                                let _ = ble.Close();
                            }
                        }
                        if addr != 0
                            && !paired_addrs.contains_key(&addr)
                            && !found.contains_key(&addr)
                        {
                            found.insert(
                                addr,
                                BtDevice {
                                    category: infer_category(0, &name),
                                    name,
                                    address: addr,
                                    address_hex: format_mac_compact(addr),
                                    device_id: id_h.to_string(),
                                    is_ble: true,
                                    connected: false,
                                    battery: -1,
                                    class_of_device: 0,
                                },
                            );
                        }
                    }
                }
            }
        }
    }

    let mut list: Vec<BtDevice> = found.into_values().collect();
    list.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
    list
}

fn pair_device(address: u64, device_id: &str, is_ble: bool) -> Result<(), String> {
    let di = if is_ble && !device_id.is_empty() {
        DeviceInformation::CreateFromIdAsync(&windows_core::HSTRING::from(device_id))
            .and_then(|op| op.join())
            .map_err(|_| "Device unreachable — open Settings".to_string())?
    } else if let Ok(btd) = BluetoothDevice::FromBluetoothAddressAsync(address).and_then(|op| op.join())
    {
        let info = btd
            .DeviceInformation()
            .map_err(|_| "Device info unavailable".to_string())?;
        let _ = btd.Close();
        info
    } else if !device_id.is_empty() {
        DeviceInformation::CreateFromIdAsync(&windows_core::HSTRING::from(device_id))
            .and_then(|op| op.join())
            .map_err(|_| "Device unreachable — open Settings".to_string())?
    } else {
        return Err("Open Settings to finish pairing".to_string());
    };

    let pairing = di
        .Pairing()
        .map_err(|_| "Pairing unavailable — open Settings".to_string())?;
    let res = pairing
        .PairAsync()
        .and_then(|op| op.join())
        .map_err(|_| "PIN required — open Settings".to_string())?;
    match res.Status().unwrap_or(DevicePairingResultStatus::Failed) {
        DevicePairingResultStatus::Paired | DevicePairingResultStatus::AlreadyPaired => Ok(()),
        _ => Err("Open Settings to finish pairing".to_string()),
    }
}

fn unpair_device(address: u64, device_id: &str, is_ble: bool) -> Result<(), String> {
    if !is_ble && address != 0 {
        let bt_addr = BLUETOOTH_ADDRESS {
            Anonymous: windows::Win32::Devices::Bluetooth::BLUETOOTH_ADDRESS_0 { ullLong: address },
        };
        let err = unsafe { BluetoothRemoveDevice(&bt_addr) };
        if err == 0 {
            return Ok(());
        }
    }
    if !device_id.is_empty() {
        if let Ok(di) =
            DeviceInformation::CreateFromIdAsync(&windows_core::HSTRING::from(device_id))
                .and_then(|op| op.join())
        {
            if let Ok(pairing) = di.Pairing() {
                if let Ok(res) = pairing.UnpairAsync().and_then(|op| op.join()) {
                    if let Ok(st) = res.Status() {
                        if st == windows::Devices::Enumeration::DeviceUnpairingResultStatus::Unpaired
                            || st
                                == windows::Devices::Enumeration::DeviceUnpairingResultStatus::AlreadyUnpaired
                        {
                            return Ok(());
                        }
                    }
                }
            }
        }
    }
    Err("Could not remove device".to_string())
}

pub fn spawn_bt_backend<F>(on_update: F) -> Sender<BtCommand>
where
    F: Fn(BtSnapshot) + Send + 'static,
{
    let (tx, rx): (Sender<BtCommand>, Receiver<BtCommand>) = mpsc::channel();

    std::thread::Builder::new()
        .name("taskpill-bluetooth".into())
        .spawn(move || {
            let _com = ComGuard::new_mta();

            let mut tab_open = false;
            let mut busy_addr = String::new();
            let mut status_text = String::new();
            let mut status_clear_at: Option<Instant> = None;
            let mut last_poll = Instant::now();
            let mut discovered: Vec<BtDevice> = Vec::new();
            let scan_cancel = Arc::new(AtomicBool::new(false));
            let scanning_flag = Arc::new(AtomicBool::new(false));

            let (scan_tx, scan_rx) = mpsc::channel::<Vec<BtDevice>>();

            let emit = |tab_open: bool,
                        busy_addr: &str,
                        status_text: &str,
                        scanning: bool,
                        loading_devices: bool,
                        radio_busy: bool,
                        radio_override: Option<bool>,
                        discovered: &[BtDevice]| {
                let radio_opt = radio_override.or_else(query_bt_radio_on);
                let available = radio_opt.is_some();
                let radio_on = radio_opt.unwrap_or(false);
                if !available || !radio_on {
                    on_update(BtSnapshot {
                        available,
                        radio_on: false,
                        radio_busy,
                        loading_devices: false,
                        scanning: false,
                        busy_addr: busy_addr.to_string(),
                        status_text: status_text.to_string(),
                        connected_count: 0,
                        audio_connected: false,
                        paired: Vec::new(),
                        discovered: Vec::new(),
                    });
                    return;
                }
                let (paired, connected_count, audio_connected) = snapshot_paired(tab_open);
                on_update(BtSnapshot {
                    available: true,
                    radio_on: true,
                    radio_busy,
                    loading_devices,
                    scanning,
                    busy_addr: busy_addr.to_string(),
                    status_text: status_text.to_string(),
                    connected_count,
                    audio_connected,
                    paired,
                    discovered: if tab_open {
                        discovered.to_vec()
                    } else {
                        Vec::new()
                    },
                });
            };

            // Initial lightweight check for collapsed-pill blue audio dot
            emit(false, "", "", false, false, false, None, &[]);

            loop {
                let wait = if tab_open {
                    Duration::from_millis(350)
                } else {
                    Duration::from_millis(3000)
                };
                let mut should_emit = false;

                match rx.recv_timeout(wait) {
                    Ok(cmd) => match cmd {
                        BtCommand::SetTabOpen(open) => {
                            let became_open = open && !tab_open;
                            tab_open = open;
                            if became_open {
                                should_emit = true;
                                last_poll = Instant::now();
                            } else if !open {
                                scan_cancel.store(true, Ordering::Release);
                                discovered.clear();
                                busy_addr.clear();
                                status_text.clear();
                                status_clear_at = None;
                            }
                        }
                        BtCommand::RefreshNow => {
                            should_emit = true;
                            last_poll = Instant::now();
                        }
                        BtCommand::ToggleRadio(turn_on) => {
                            if !turn_on {
                                scan_cancel.store(true, Ordering::Release);
                                discovered.clear();
                            }
                            let res = set_bt_radio_state(turn_on);
                            let (final_on, next_status) = match res {
                                Ok(()) => (turn_on, String::new()),
                                Err(msg) => {
                                    let actual = query_bt_radio_on().unwrap_or(!turn_on);
                                    (actual, msg)
                                }
                            };
                            status_text = next_status;
                            status_clear_at = if status_text.is_empty() {
                                None
                            } else {
                                Some(Instant::now() + Duration::from_secs(4))
                            };
                            BT_TOGGLE_IN_FLIGHT.store(false, Ordering::Release);
                            last_poll = Instant::now();
                            emit(
                                tab_open,
                                &busy_addr,
                                &status_text,
                                false,
                                false,
                                false,
                                Some(final_on),
                                &discovered,
                            );
                        }
                        BtCommand::StartScan => {
                            if !scanning_flag.load(Ordering::Acquire) {
                                scan_cancel.store(false, Ordering::Release);
                                scanning_flag.store(true, Ordering::Release);
                                discovered.clear();
                                let cancel_clone = Arc::clone(&scan_cancel);
                                let flag_clone = Arc::clone(&scanning_flag);
                                let scan_tx_clone = scan_tx.clone();
                                let paired_map: HashMap<u64, ()> = snapshot_paired(false)
                                    .0
                                    .into_iter()
                                    .map(|d| (d.address, ()))
                                    .collect();
                                std::thread::Builder::new()
                                    .name("taskpill-bt-scan".into())
                                    .spawn(move || {
                                        let _com = ComGuard::new_mta();
                                        let list = run_discovery_scan(&cancel_clone, &paired_map);
                                        flag_clone.store(false, Ordering::Release);
                                        let _ = scan_tx_clone.send(list);
                                    })
                                    .ok();
                                should_emit = true;
                            }
                        }
                        BtCommand::StopScan => {
                            scan_cancel.store(true, Ordering::Release);
                            should_emit = true;
                        }
                        BtCommand::Connect {
                            address,
                            name,
                            is_ble,
                        } => {
                            busy_addr = format_mac_compact(address);
                            status_text = "Connecting...".to_string();
                            emit(
                                tab_open,
                                &busy_addr,
                                &status_text,
                                scanning_flag.load(Ordering::Acquire),
                                false,
                                is_toggle_in_flight(),
                                None,
                                &discovered,
                            );
                            let res = if is_ble {
                                Err("BLE device — open Settings".to_string())
                            } else {
                                bt_audio_ks_command(&name, true)
                            };
                            busy_addr.clear();
                            match res {
                                Ok(()) => {
                                    status_text = "Connected".to_string();
                                    status_clear_at = Some(Instant::now() + Duration::from_secs(2));
                                    std::thread::sleep(Duration::from_millis(300));
                                }
                                Err(msg) => {
                                    status_text = msg;
                                    status_clear_at = Some(Instant::now() + Duration::from_secs(4));
                                }
                            }
                            should_emit = true;
                        }
                        BtCommand::Disconnect {
                            address,
                            name,
                            is_ble,
                        } => {
                            busy_addr = format_mac_compact(address);
                            status_text = "Disconnecting...".to_string();
                            emit(
                                tab_open,
                                &busy_addr,
                                &status_text,
                                scanning_flag.load(Ordering::Acquire),
                                false,
                                is_toggle_in_flight(),
                                None,
                                &discovered,
                            );
                            let res = if is_ble {
                                Err("BLE device — open Settings".to_string())
                            } else {
                                bt_audio_ks_command(&name, false)
                            };
                            busy_addr.clear();
                            match res {
                                Ok(()) => {
                                    status_text = "Disconnected".to_string();
                                    status_clear_at = Some(Instant::now() + Duration::from_secs(2));
                                    std::thread::sleep(Duration::from_millis(300));
                                }
                                Err(msg) => {
                                    status_text = msg;
                                    status_clear_at = Some(Instant::now() + Duration::from_secs(4));
                                }
                            }
                            should_emit = true;
                        }
                        BtCommand::Unpair {
                            address,
                            device_id,
                            is_ble,
                        } => {
                            busy_addr = format_mac_compact(address);
                            let res = unpair_device(address, &device_id, is_ble);
                            busy_addr.clear();
                            status_text = match res {
                                Ok(()) => "Device removed".to_string(),
                                Err(msg) => msg,
                            };
                            status_clear_at = Some(Instant::now() + Duration::from_secs(3));
                            should_emit = true;
                        }
                        BtCommand::Pair {
                            address,
                            device_id,
                            is_ble,
                        } => {
                            busy_addr = format_mac_compact(address);
                            status_text = "Pairing...".to_string();
                            emit(
                                tab_open,
                                &busy_addr,
                                &status_text,
                                scanning_flag.load(Ordering::Acquire),
                                false,
                                is_toggle_in_flight(),
                                None,
                                &discovered,
                            );
                            let res = pair_device(address, &device_id, is_ble);
                            busy_addr.clear();
                            match res {
                                Ok(()) => {
                                    discovered.retain(|d| d.address != address);
                                    status_text = "Paired".to_string();
                                    status_clear_at = Some(Instant::now() + Duration::from_secs(3));
                                }
                                Err(msg) => {
                                    status_text = msg;
                                    status_clear_at = Some(Instant::now() + Duration::from_secs(4));
                                }
                            }
                            should_emit = true;
                        }
                    },
                    Err(mpsc::RecvTimeoutError::Timeout) => {}
                    Err(mpsc::RecvTimeoutError::Disconnected) => break,
                }

                if let Ok(list) = scan_rx.try_recv() {
                    if tab_open {
                        discovered = list;
                    }
                    should_emit = true;
                }

                if let Some(clear_at) = status_clear_at {
                    if Instant::now() >= clear_at {
                        status_clear_at = None;
                        if !status_text.is_empty() {
                            status_text.clear();
                            should_emit = true;
                        }
                    }
                }

                // Gentle periodic refresh: every 2.5s while Connect tab is open, every 6s in background for the audio dot
                let poll_interval = if tab_open {
                    Duration::from_millis(2500)
                } else {
                    Duration::from_secs(6)
                };
                if last_poll.elapsed() >= poll_interval {
                    should_emit = true;
                    last_poll = Instant::now();
                }

                // Never let background polling overwrite toggle state while a toggle is in flight
                if is_toggle_in_flight() {
                    continue;
                }

                if should_emit {
                    emit(
                        tab_open,
                        &busy_addr,
                        &status_text,
                        scanning_flag.load(Ordering::Acquire),
                        false,
                        false,
                        None,
                        &discovered,
                    );
                }
            }

            scan_cancel.store(true, Ordering::Release);
        })
        .expect("spawn taskpill-bluetooth thread");
    tx
}
