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
    BluetoothGetDeviceInfo, BluetoothRemoveDevice,
};
use windows::Win32::Devices::DeviceAndDriverInstallation::{
    DIGCF_ALLCLASSES, DIGCF_PRESENT, SP_DEVINFO_DATA, SetupDiDestroyDeviceInfoList,
    SetupDiEnumDeviceInfo, SetupDiGetClassDevsW, SetupDiGetDeviceInstanceIdW,
    SetupDiGetDevicePropertyW,
};
use windows::Win32::Devices::Properties::{
    DEVPROP_TYPE_BOOLEAN, DEVPROP_TYPE_BYTE, DEVPROP_TYPE_GUID, DEVPROPTYPE,
};
use windows::Win32::Foundation::{DEVPROPKEY, PROPERTYKEY};
use windows::Win32::Media::Audio::{
    DEVICE_STATE, DEVICE_STATE_ACTIVE, DEVICE_STATE_UNPLUGGED, IConnector, IDeviceTopology,
    IMMDeviceEnumerator, IPart, MMDeviceEnumerator, eAll,
};
use windows::Win32::Media::KernelStreaming::{
    IKsControl, KSIDENTIFIER, KSIDENTIFIER_0, KSIDENTIFIER_0_0,
};
use windows::Win32::System::Com::StructuredStorage::PropVariantClear;
use windows::Win32::System::Com::{
    CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree,
    CoUninitialize, STGM_READ,
};
use windows::Win32::System::Variant::VT_CLSID;
use windows_core::{GUID, Interface};

// {104EA319-6EE2-4701-BD47-8DDBF425BBE5}, pid 2
const DEVPKEY_BLUETOOTH_BATTERY: DEVPROPKEY = DEVPROPKEY {
    fmtid: GUID::from_u128(0x104EA319_6EE2_4701_BD47_8DDBF425BBE5),
    pid: 2,
};

// {7FA06C40-B8F6-4C7E-8556-E8C33A12E54D}
// DEVPKEY_Device_IsConnected {83DA6326-97A6-4088-9453-A1923F573B29}, pid 15
const DEVPKEY_DEVICE_IS_CONNECTED: DEVPROPKEY = DEVPROPKEY {
    fmtid: GUID::from_u128(0x83DA6326_97A6_4088_9453_A1923F573B29),
    pid: 15,
};

// DEVPKEY_Device_ContainerId {8C7ED206-3F8A-4827-B3AB-AE9E1FAEFC6C}, pid 2
const DEVPKEY_DEVICE_CONTAINER_ID: DEVPROPKEY = DEVPROPKEY {
    fmtid: GUID::from_u128(0x8C7ED206_3F8A_4827_B3AB_AE9E1FAEFC6C),
    pid: 2,
};

// PKEY_Device_ContainerId {8C7ED206-3F8A-4827-B3AB-AE9E1FAEFC6C}, pid 2
const PKEY_DEVICE_CONTAINER_ID: PROPERTYKEY = PROPERTYKEY {
    fmtid: GUID::from_u128(0x8C7ED206_3F8A_4827_B3AB_AE9E1FAEFC6C),
    pid: 2,
};

// PKEY_Device_InstanceId {78C34FC8-104A-4ACA-9EA4-524D52996E57}, pid 256
const PKEY_DEVICE_INSTANCE_ID: PROPERTYKEY = PROPERTYKEY {
    fmtid: GUID::from_u128(0x78C34FC8_104A_4ACA_9EA4_524D52996E57),
    pid: 256,
};

// Per ksmedia.h KSPROPERTY_BTAUDIO:
//   KSPROPERTY_ONESHOT_RECONNECT  = 0
//   KSPROPERTY_ONESHOT_DISCONNECT = 1
const KSPROPSETID_BT_AUDIO: GUID = GUID::from_u128(0x7FA06C40_B8F6_4C7E_8556_E8C33A12E54D);
const KSPROPERTY_ONESHOT_RECONNECT: u32 = 0;
const KSPROPERTY_ONESHOT_DISCONNECT: u32 = 1;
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
    pub busy_action: String,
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

#[derive(Default)]
struct PnpBtInfo {
    /// Uppercase 12-hex MAC -> battery % (0..=100)
    batteries: HashMap<String, i32>,
    /// Uppercase 12-hex MAC -> DEVPKEY_Device_IsConnected from primary BTHENUM/BTHLE DEV_ node
    connected: HashMap<String, bool>,
    /// Uppercase 12-hex MAC -> DEVPKEY_Device_ContainerId
    container_ids: HashMap<String, GUID>,
}

struct CoTaskPwstrGuard(windows_core::PWSTR);

impl Drop for CoTaskPwstrGuard {
    fn drop(&mut self) {
        if !self.0.0.is_null() {
            unsafe { CoTaskMemFree(Some(self.0.0.cast())) };
        }
    }
}

fn read_prop_string(
    store: &windows::Win32::UI::Shell::PropertiesSystem::IPropertyStore,
    key: &PROPERTYKEY,
) -> String {
    let mut pv = match unsafe { store.GetValue(key) } {
        Ok(v) => v,
        Err(_) => return String::new(),
    };
    let s = pv.to_string();
    unsafe {
        let _ = PropVariantClear(&mut pv);
    }
    s
}

fn parse_guid_str(raw: &str) -> Option<GUID> {
    let s = raw.trim().trim_start_matches('{').trim_end_matches('}');
    let mut parts = s.split('-');
    let d1 = u32::from_str_radix(parts.next()?, 16).ok()?;
    let d2 = u16::from_str_radix(parts.next()?, 16).ok()?;
    let d3 = u16::from_str_radix(parts.next()?, 16).ok()?;
    let p4 = parts.next()?;
    let p5 = parts.next()?;
    if parts.next().is_some() || p4.len() != 4 || p5.len() != 12 {
        return None;
    }
    let mut d4 = [0u8; 8];
    d4[0] = u8::from_str_radix(&p4[0..2], 16).ok()?;
    d4[1] = u8::from_str_radix(&p4[2..4], 16).ok()?;
    for i in 0..6 {
        d4[2 + i] = u8::from_str_radix(&p5[i * 2..i * 2 + 2], 16).ok()?;
    }
    let g = GUID::from_values(d1, d2, d3, d4);
    if g == GUID::zeroed() { None } else { Some(g) }
}

fn read_prop_guid(
    store: &windows::Win32::UI::Shell::PropertiesSystem::IPropertyStore,
    key: &PROPERTYKEY,
) -> Option<GUID> {
    let mut pv = unsafe { store.GetValue(key) }.ok()?;
    let out = unsafe {
        let vt = pv.Anonymous.Anonymous.vt;
        if vt == VT_CLSID {
            let p = pv.Anonymous.Anonymous.Anonymous.puuid;
            if !p.is_null() {
                let g = *p;
                if g == GUID::zeroed() { None } else { Some(g) }
            } else {
                None
            }
        } else {
            parse_guid_str(&pv.to_string())
        }
    };
    unsafe {
        let _ = PropVariantClear(&mut pv);
    }
    out
}

/// Queries live Bluetooth battery, `DEVPKEY_Device_IsConnected`, and `DEVPKEY_Device_ContainerId`
/// in a single SetupDi pass across present Bluetooth PnP nodes.
fn query_pnp_bt_info() -> PnpBtInfo {
    let mut info = PnpBtInfo::default();
    let hdev = match unsafe {
        SetupDiGetClassDevsW(None, None, None, DIGCF_ALLCLASSES | DIGCF_PRESENT)
    } {
        Ok(h) => h,
        Err(_) => return info,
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
        let Some(mac) = extract_mac_from_instance_id(&inst) else {
            continue;
        };
        let is_primary_node =
            inst.starts_with("BTHENUM\\DEV_") || inst.starts_with("BTHLE\\DEV_");

        // Battery % (often lives on HFP AG child service node {0000111E-...})
        let mut prop_type = DEVPROPTYPE::default();
        let mut bat_buf = [0u8; 4];
        let mut req_size: u32 = 0;
        let bat_ok = unsafe {
            SetupDiGetDevicePropertyW(
                hdev,
                &dev_data,
                &DEVPKEY_BLUETOOTH_BATTERY,
                &mut prop_type,
                Some(&mut bat_buf),
                Some(&mut req_size),
                0,
            )
        };
        if bat_ok.is_ok() && prop_type == DEVPROP_TYPE_BYTE && req_size > 0 {
            let pct = bat_buf[0] as i32;
            if (0..=100).contains(&pct) {
                info.batteries.insert(mac.clone(), pct);
            }
        }

        // DEVPKEY_Device_IsConnected from primary device node
        if is_primary_node {
            let mut conn_type = DEVPROPTYPE::default();
            let mut conn_buf = [0u8; 4];
            let mut conn_size: u32 = 0;
            let conn_ok = unsafe {
                SetupDiGetDevicePropertyW(
                    hdev,
                    &dev_data,
                    &DEVPKEY_DEVICE_IS_CONNECTED,
                    &mut conn_type,
                    Some(&mut conn_buf),
                    Some(&mut conn_size),
                    0,
                )
            };
            if conn_ok.is_ok() && conn_type == DEVPROP_TYPE_BOOLEAN && conn_size > 0 {
                let entry = info.connected.entry(mac.clone()).or_insert(false);
                *entry |= conn_buf[0] != 0;
            }
        }

        // DEVPKEY_Device_ContainerId (prefer primary node, fall back to service node)
        if is_primary_node || !info.container_ids.contains_key(&mac) {
            let mut cid_type = DEVPROPTYPE::default();
            let mut cid_buf = [0u8; size_of::<GUID>()];
            let mut cid_size: u32 = 0;
            let cid_ok = unsafe {
                SetupDiGetDevicePropertyW(
                    hdev,
                    &dev_data,
                    &DEVPKEY_DEVICE_CONTAINER_ID,
                    &mut cid_type,
                    Some(&mut cid_buf),
                    Some(&mut cid_size),
                    0,
                )
            };
            if cid_ok.is_ok()
                && cid_type == DEVPROP_TYPE_GUID
                && cid_size as usize >= size_of::<GUID>()
            {
                let g = unsafe { core::ptr::read_unaligned(cid_buf.as_ptr().cast::<GUID>()) };
                if g != GUID::zeroed() {
                    info.container_ids.insert(mac, g);
                }
            }
        }
    }

    unsafe {
        let _ = SetupDiDestroyDeviceInfoList(hdev);
    }
    info
}

/// Returns active Bluetooth audio endpoint container IDs and instance IDs
/// via `EnumAudioEndpoints(eAll, DEVICE_STATE_ACTIVE | DEVICE_STATE_UNPLUGGED)`.
fn query_active_bt_audio_endpoints() -> (Vec<GUID>, Vec<String>) {
    let mut active_containers = Vec::new();
    let mut active_instances = Vec::new();

    let Ok(enumerator): Result<IMMDeviceEnumerator, _> =
        (unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL) })
    else {
        return (active_containers, active_instances);
    };

    let state_mask = DEVICE_STATE(DEVICE_STATE_ACTIVE.0 | DEVICE_STATE_UNPLUGGED.0);
    let Ok(collection) = (unsafe { enumerator.EnumAudioEndpoints(eAll, state_mask) }) else {
        return (active_containers, active_instances);
    };

    let count = unsafe { collection.GetCount() }.unwrap_or(0);
    for i in 0..count {
        let Ok(dev) = (unsafe { collection.Item(i) }) else {
            continue;
        };
        let Ok(state) = (unsafe { dev.GetState() }) else {
            continue;
        };
        if state != DEVICE_STATE_ACTIVE {
            continue;
        }
        let Ok(store) = (unsafe { dev.OpenPropertyStore(STGM_READ) }) else {
            continue;
        };
        if let Some(cid) = read_prop_guid(&store, &PKEY_DEVICE_CONTAINER_ID) {
            if !active_containers.contains(&cid) {
                active_containers.push(cid);
            }
        }
        let inst = read_prop_string(&store, &PKEY_DEVICE_INSTANCE_ID).to_ascii_uppercase();
        if !inst.is_empty() {
            active_instances.push(inst);
        }
    }

    (active_containers, active_instances)
}

#[allow(clippy::too_many_arguments)]
fn endpoint_matches_bt_device(
    ep_container: Option<GUID>,
    ep_instance_upper: &str,
    ep_friendly_lower: &str,
    ep_desc_lower: &str,
    topo_target_upper: &str,
    target_container: Option<GUID>,
    target_mac_upper: &str,
    target_name_lower: &str,
) -> bool {
    if let (Some(ec), Some(tc)) = (ep_container, target_container) {
        if ec != GUID::zeroed() && tc != GUID::zeroed() && ec == tc {
            return true;
        }
    }
    if !target_mac_upper.is_empty() {
        if ep_instance_upper.contains(target_mac_upper)
            && (ep_instance_upper.contains("BTH") || topo_target_upper.contains("BTH"))
        {
            return true;
        }
        if topo_target_upper.contains(target_mac_upper) && topo_target_upper.contains("BTH") {
            return true;
        }
    }
    if target_container.is_none()
        && topo_target_upper.contains("BTH")
        && !target_name_lower.is_empty()
        && (ep_friendly_lower.contains(target_name_lower)
            || ep_desc_lower.contains(target_name_lower))
    {
        return true;
    }
    false
}

fn find_12hex_token(s: &str) -> Option<String> {
    let bytes = s.as_bytes();
    let mut i = 0;
    while i + 12 <= bytes.len() {
        let slice = &bytes[i..i + 12];
        if slice.iter().all(|b| b.is_ascii_hexdigit()) {
            let prev_ok = i == 0 || !bytes[i - 1].is_ascii_hexdigit();
            let next_ok = i + 12 == bytes.len() || !bytes[i + 12].is_ascii_hexdigit();
            if prev_ok && next_ok {
                let tok = &s[i..i + 12];
                // Never treat the Bluetooth Base UUID suffix as a device MAC address
                if tok != "00805F9B34FB" {
                    return Some(tok.to_string());
                }
            }
            i += 12;
        } else {
            i += 1;
        }
    }
    None
}

fn extract_mac_from_instance_id(inst_upper: &str) -> Option<String> {
    if let Some(pos) = inst_upper.find("DEV_") {
        let rest = &inst_upper[pos + 4..];
        if rest.len() >= 12 && rest[..12].bytes().all(|b| b.is_ascii_hexdigit()) {
            return Some(rest[..12].to_string());
        }
    }
    // Check the final PnP instance segment first (e.g. `7&3337E738&0&90A0BE539FEF_C00000000`)
    // so service UUIDs like `{0000111E-0000-1000-8000-00805F9B34FB}` are never matched.
    if let Some(last_seg) = inst_upper.rsplit('\\').next() {
        if let Some(mac) = find_12hex_token(last_seg) {
            return Some(mac);
        }
    }
    find_12hex_token(inst_upper)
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
            // Query live connection state directly via BluetoothGetDeviceInfo
            let mut fresh = BLUETOOTH_DEVICE_INFO {
                dwSize: size_of::<BLUETOOTH_DEVICE_INFO>() as u32,
                Address: BLUETOOTH_ADDRESS {
                    Anonymous: windows::Win32::Devices::Bluetooth::BLUETOOTH_ADDRESS_0 {
                        ullLong: addr,
                    },
                },
                ..Default::default()
            };
            let connected = if unsafe { BluetoothGetDeviceInfo(None, &mut fresh) } == 0 {
                fresh.fConnected.as_bool()
            } else {
                info.fConnected.as_bool()
            };
            let cod = if fresh.ulClassofDevice != 0 {
                fresh.ulClassofDevice
            } else {
                info.ulClassofDevice
            };
            let category = infer_category(cod, &name);
            out.push(BtDevice {
                name,
                address: addr,
                address_hex: format_mac_compact(addr),
                device_id: String::new(),
                is_ble: false,
                connected,
                category,
                battery: -1,
                class_of_device: cod,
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

    if !by_addr.is_empty() {
        let pnp = query_pnp_bt_info();
        let (active_containers, active_instances) = query_active_bt_audio_endpoints();
        for dev in by_addr.values_mut() {
            if let Some(&pnp_conn) = pnp.connected.get(&dev.address_hex) {
                dev.connected |= pnp_conn;
            }
            let dev_cid = pnp.container_ids.get(&dev.address_hex).copied();
            if let Some(cid) = dev_cid {
                if active_containers.contains(&cid) {
                    dev.connected = true;
                }
            }
            if !dev.connected && !dev.address_hex.is_empty() {
                let mac = dev.address_hex.as_str();
                if active_instances
                    .iter()
                    .any(|inst| inst.contains("BTH") && inst.contains(mac))
                {
                    dev.connected = true;
                }
            }
            if include_battery {
                if let Some(&pct) = pnp.batteries.get(&dev.address_hex) {
                    dev.battery = pct;
                }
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

/// Sends native Windows 11 Bluetooth audio connect/disconnect via `IDeviceTopology`
/// + `IKsControl::KsProperty` (`KSPROPSETID_BtAudio`).
///
/// - Connect:    `KSPROPERTY_ONESHOT_RECONNECT`  (`Id = 0`, `KSPROPERTY_TYPE_GET`)
/// - Disconnect: `KSPROPERTY_ONESHOT_DISCONNECT` (`Id = 1`, `KSPROPERTY_TYPE_GET`)
fn bt_audio_ks_command(target_addr: u64, target_name: &str, connect: bool) -> Result<(), String> {
    let target_mac = if target_addr != 0 {
        format_mac_compact(target_addr)
    } else {
        String::new()
    };
    let target_lower = target_name.trim().to_ascii_lowercase();
    if target_mac.is_empty() && target_lower.is_empty() {
        return Err("Invalid Bluetooth device".to_string());
    }

    let pnp = query_pnp_bt_info();
    let target_container = if !target_mac.is_empty() {
        pnp.container_ids.get(&target_mac).copied()
    } else {
        None
    };

    let enumerator: IMMDeviceEnumerator =
        unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL) }
            .map_err(|_| "Audio enumerator unavailable".to_string())?;

    let state_mask = DEVICE_STATE(DEVICE_STATE_ACTIVE.0 | DEVICE_STATE_UNPLUGGED.0);
    let collection = unsafe { enumerator.EnumAudioEndpoints(eAll, state_mask) }
        .map_err(|_| "No audio endpoints".to_string())?;
    let count = unsafe { collection.GetCount() }.unwrap_or(0);
    let mut matched_any = false;
    let mut succeeded_any = false;
    let mut sent_filters = std::collections::HashSet::<String>::new();

    for i in 0..count {
        let Ok(dev) = (unsafe { collection.Item(i) }) else {
            continue;
        };
        let Ok(store) = (unsafe { dev.OpenPropertyStore(STGM_READ) }) else {
            continue;
        };

        let ep_container = read_prop_guid(&store, &PKEY_DEVICE_CONTAINER_ID);
        let ep_instance_upper =
            read_prop_string(&store, &PKEY_DEVICE_INSTANCE_ID).to_ascii_uppercase();
        let friendly = read_prop_string(&store, &PKEY_DEVICE_FRIENDLY_NAME).to_ascii_lowercase();
        let desc = read_prop_string(&store, &PKEY_DEVICE_DESC).to_ascii_lowercase();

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
            let _pwstr_guard = CoTaskPwstrGuard(dev_id_pwstr);
            let other_dev_id = unsafe { dev_id_pwstr.to_string() }.unwrap_or_default();
            let other_dev_id_upper = other_dev_id.to_ascii_uppercase();

            if !endpoint_matches_bt_device(
                ep_container,
                &ep_instance_upper,
                &friendly,
                &desc,
                &other_dev_id_upper,
                target_container,
                &target_mac,
                &target_lower,
            ) {
                continue;
            }
            matched_any = true;

            if !other_dev_id_upper.is_empty() && !sent_filters.insert(other_dev_id_upper) {
                continue;
            }

            let Ok(target_mm) = (unsafe { enumerator.GetDevice(dev_id_pwstr) }) else {
                continue;
            };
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
        Err("Couldn't toggle audio — open Settings".to_string())
    } else {
        Err("No audio profile — open Settings".to_string())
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
            let mut busy_action = String::new();
            let mut status_text = String::new();
            let mut status_clear_at: Option<Instant> = None;
            let mut pending_conn: Option<(String, bool, Instant)> = None;
            let mut followup_polls: Vec<Instant> = Vec::new();
            let mut radio_loading_until: Option<Instant> = None;
            let mut last_poll = Instant::now();
            let mut discovered: Vec<BtDevice> = Vec::new();
            let scan_cancel = Arc::new(AtomicBool::new(false));
            let scanning_flag = Arc::new(AtomicBool::new(false));

            let (scan_tx, scan_rx) = mpsc::channel::<Vec<BtDevice>>();

            let schedule_followups = |queue: &mut Vec<Instant>, delays_ms: &[u64]| {
                let now = Instant::now();
                for &ms in delays_ms {
                    queue.push(now + Duration::from_millis(ms));
                }
                queue.sort();
            };

            let emit = |tab_open: bool,
                        busy_addr: &mut String,
                        busy_action: &mut String,
                        status_text: &mut String,
                        status_clear_at: &mut Option<Instant>,
                        pending_conn: &mut Option<(String, bool, Instant)>,
                        radio_loading_until: &mut Option<Instant>,
                        scanning: bool,
                        radio_busy: bool,
                        radio_override: Option<bool>,
                        discovered: &[BtDevice]| {
                let radio_opt = radio_override.or_else(query_bt_radio_on);
                let available = radio_opt.is_some();
                let radio_on = radio_opt.unwrap_or(false);
                if !available || !radio_on {
                    *pending_conn = None;
                    *radio_loading_until = None;
                    busy_addr.clear();
                    busy_action.clear();
                    on_update(BtSnapshot {
                        available,
                        radio_on: false,
                        radio_busy,
                        loading_devices: false,
                        scanning: false,
                        busy_addr: String::new(),
                        busy_action: String::new(),
                        status_text: status_text.clone(),
                        connected_count: 0,
                        audio_connected: false,
                        paired: Vec::new(),
                        discovered: Vec::new(),
                    });
                    return;
                }
                let (paired, connected_count, audio_connected) = snapshot_paired(tab_open);
                let now = Instant::now();
                if let Some((ref target_mac, target_conn, deadline)) = *pending_conn {
                    let reached = paired
                        .iter()
                        .find(|d| &d.address_hex == target_mac)
                        .map(|d| d.connected == target_conn)
                        .unwrap_or(false);
                    if reached {
                        *pending_conn = None;
                        busy_addr.clear();
                        busy_action.clear();
                        *status_text = if target_conn {
                            "Connected".to_string()
                        } else {
                            "Disconnected".to_string()
                        };
                        *status_clear_at = Some(now + Duration::from_secs(2));
                    } else if now >= deadline {
                        *pending_conn = None;
                        busy_addr.clear();
                        busy_action.clear();
                        if status_text == "Connecting..." || status_text == "Disconnecting..." {
                            status_text.clear();
                        }
                    }
                }
                let loading_devices = match *radio_loading_until {
                    Some(until) if now < until => paired.is_empty(),
                    _ => {
                        *radio_loading_until = None;
                        false
                    }
                };
                on_update(BtSnapshot {
                    available: true,
                    radio_on: true,
                    radio_busy,
                    loading_devices,
                    scanning,
                    busy_addr: busy_addr.clone(),
                    busy_action: busy_action.clone(),
                    status_text: status_text.clone(),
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
            emit(
                false,
                &mut busy_addr,
                &mut busy_action,
                &mut status_text,
                &mut status_clear_at,
                &mut pending_conn,
                &mut radio_loading_until,
                false,
                false,
                None,
                &[],
            );

            loop {
                let base_wait = if tab_open {
                    Duration::from_millis(350)
                } else {
                    Duration::from_millis(3000)
                };
                let wait = followup_polls
                    .first()
                    .map(|&next_t| {
                        let rem = next_t.saturating_duration_since(Instant::now());
                        rem.min(base_wait)
                    })
                    .unwrap_or(base_wait);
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
                                busy_action.clear();
                                pending_conn = None;
                                followup_polls.clear();
                                status_text.clear();
                                status_clear_at = None;
                            }
                        }
                        BtCommand::RefreshNow => {
                            should_emit = true;
                            last_poll = Instant::now();
                        }
                        BtCommand::ToggleRadio(turn_on) => {
                            followup_polls.clear();
                            pending_conn = None;
                            busy_addr.clear();
                            busy_action.clear();
                            if !turn_on {
                                scan_cancel.store(true, Ordering::Release);
                                discovered.clear();
                                radio_loading_until = None;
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
                            if final_on {
                                radio_loading_until =
                                    Some(Instant::now() + Duration::from_millis(1600));
                                schedule_followups(&mut followup_polls, &[700, 1500]);
                            }
                            BT_TOGGLE_IN_FLIGHT.store(false, Ordering::Release);
                            last_poll = Instant::now();
                            emit(
                                tab_open,
                                &mut busy_addr,
                                &mut busy_action,
                                &mut status_text,
                                &mut status_clear_at,
                                &mut pending_conn,
                                &mut radio_loading_until,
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
                            let mac = format_mac_compact(address);
                            // Guard: never issue Disconnect when Connect is requested on an already-connected device
                            let already_connected = snapshot_paired(false)
                                .0
                                .into_iter()
                                .find(|d| d.address == address)
                                .map(|d| d.connected)
                                .unwrap_or(false);
                            if already_connected {
                                pending_conn = None;
                                busy_addr.clear();
                                busy_action.clear();
                                status_text = "Connected".to_string();
                                status_clear_at = Some(Instant::now() + Duration::from_secs(2));
                                should_emit = true;
                            } else {
                                busy_addr = mac.clone();
                                busy_action = "connect".to_string();
                                status_text = "Connecting...".to_string();
                                status_clear_at = None;
                                emit(
                                    tab_open,
                                    &mut busy_addr,
                                    &mut busy_action,
                                    &mut status_text,
                                    &mut status_clear_at,
                                    &mut pending_conn,
                                    &mut radio_loading_until,
                                    scanning_flag.load(Ordering::Acquire),
                                    is_toggle_in_flight(),
                                    None,
                                    &discovered,
                                );
                                let res = if is_ble {
                                    Err("No audio profile — open Settings".to_string())
                                } else {
                                    bt_audio_ks_command(address, &name, true)
                                };
                                match res {
                                    Ok(()) => {
                                        pending_conn = Some((
                                            mac,
                                            true,
                                            Instant::now() + Duration::from_millis(3500),
                                        ));
                                        schedule_followups(&mut followup_polls, &[500, 1500, 3000]);
                                    }
                                    Err(msg) => {
                                        pending_conn = None;
                                        busy_addr.clear();
                                        busy_action.clear();
                                        status_text = msg;
                                        status_clear_at =
                                            Some(Instant::now() + Duration::from_secs(4));
                                    }
                                }
                                should_emit = true;
                            }
                        }
                        BtCommand::Disconnect {
                            address,
                            name,
                            is_ble,
                        } => {
                            let mac = format_mac_compact(address);
                            busy_addr = mac.clone();
                            busy_action = "disconnect".to_string();
                            status_text = "Disconnecting...".to_string();
                            status_clear_at = None;
                            emit(
                                tab_open,
                                &mut busy_addr,
                                &mut busy_action,
                                &mut status_text,
                                &mut status_clear_at,
                                &mut pending_conn,
                                &mut radio_loading_until,
                                scanning_flag.load(Ordering::Acquire),
                                is_toggle_in_flight(),
                                None,
                                &discovered,
                            );
                            let res = if is_ble {
                                Err("No audio profile — open Settings".to_string())
                            } else {
                                bt_audio_ks_command(address, &name, false)
                            };
                            match res {
                                Ok(()) => {
                                    pending_conn = Some((
                                        mac,
                                        false,
                                        Instant::now() + Duration::from_millis(3500),
                                    ));
                                    schedule_followups(&mut followup_polls, &[500, 1500, 3000]);
                                }
                                Err(msg) => {
                                    pending_conn = None;
                                    busy_addr.clear();
                                    busy_action.clear();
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
                            busy_action = "unpair".to_string();
                            pending_conn = None;
                            let res = unpair_device(address, &device_id, is_ble);
                            busy_addr.clear();
                            busy_action.clear();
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
                            busy_action = "pair".to_string();
                            pending_conn = None;
                            status_text = "Pairing...".to_string();
                            emit(
                                tab_open,
                                &mut busy_addr,
                                &mut busy_action,
                                &mut status_text,
                                &mut status_clear_at,
                                &mut pending_conn,
                                &mut radio_loading_until,
                                scanning_flag.load(Ordering::Acquire),
                                is_toggle_in_flight(),
                                None,
                                &discovered,
                            );
                            let res = pair_device(address, &device_id, is_ble);
                            busy_addr.clear();
                            busy_action.clear();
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

                let now = Instant::now();
                let before_len = followup_polls.len();
                followup_polls.retain(|&t| t > now);
                if followup_polls.len() < before_len {
                    should_emit = true;
                    last_poll = now;
                }

                if let Some(clear_at) = status_clear_at {
                    if now >= clear_at {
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
                    last_poll = now;
                }

                // Never let background polling overwrite toggle state while a toggle is in flight
                if is_toggle_in_flight() {
                    continue;
                }

                if should_emit {
                    emit(
                        tab_open,
                        &mut busy_addr,
                        &mut busy_action,
                        &mut status_text,
                        &mut status_clear_at,
                        &mut pending_conn,
                        &mut radio_loading_until,
                        scanning_flag.load(Ordering::Acquire),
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bt_audio_ks_property_ids_match_ksmedia() {
        // Guard against the off-by-one bug where RECONNECT=1 disconnected devices
        assert_eq!(KSPROPERTY_ONESHOT_RECONNECT, 0);
        assert_eq!(KSPROPERTY_ONESHOT_DISCONNECT, 1);
        assert_eq!(KSPROPERTY_TYPE_GET, 1);
    }

    #[test]
    fn parse_guid_and_endpoint_matching_prefer_container_and_mac() {
        let cid = parse_guid_str("{43048F72-A5AA-5BEF-83F2-CFDB02A51478}").expect("valid guid");
        let other = parse_guid_str("{E684347B-CE2D-5FC1-B58B-6C10D5C64E7C}").expect("valid guid");
        assert_eq!(parse_guid_str("{00000000-0000-0000-0000-000000000000}"), None);

        // Matches HFP endpoint even when MAC is missing from endpoint instance ID
        assert!(endpoint_matches_bt_device(
            Some(cid),
            "SWD\\MMDEVAPI\\{0.0.0.00000000}.{DA38B958}",
            "headset (renamed buds)",
            "hands-free",
            "BTHHFENUM\\BTHHFPAUDIO\\8&5023BCB&0&97",
            Some(cid),
            "90A0BE539FEF",
            "airdopes supreme",
        ));

        // Rejects different container ID even if friendly name happens to overlap
        assert!(!endpoint_matches_bt_device(
            Some(other),
            "SWD\\MMDEVAPI\\{0.0.0.00000000}.{11111111}",
            "headphones (airdopes supreme usb)",
            "usb audio",
            "USB\\VID_1234&PID_5678",
            Some(cid),
            "90A0BE539FEF",
            "airdopes supreme",
        ));

        // Matches by Bluetooth MAC in topology target when container ID is absent
        assert!(endpoint_matches_bt_device(
            None,
            "SWD\\MMDEVAPI\\{0.0.0.00000000}.{087FE4FD}",
            "headphones",
            "stereo",
            "BTHENUM\\{0000110B-0000-1000-8000-00805F9B34FB}\\7&90A0BE539FEF",
            None,
            "90A0BE539FEF",
            "airdopes supreme",
        ));

        // Never matches wired non-Bluetooth speakers with the same name
        assert!(!endpoint_matches_bt_device(
            None,
            "HDAUDIO\\FUNC_01&VEN_10EC",
            "airdopes supreme",
            "speakers",
            "HDAUDIO\\FUNC_01&VEN_10EC",
            None,
            "90A0BE539FEF",
            "airdopes supreme",
        ));
    }

    #[test]
    fn extract_mac_handles_root_and_service_nodes() {
        assert_eq!(
            extract_mac_from_instance_id(
                "BTHENUM\\DEV_90A0BE539FEF\\7&3337E738&0&BLUETOOTHDEVICE_90A0BE539FEF"
            )
            .as_deref(),
            Some("90A0BE539FEF")
        );
        assert_eq!(
            extract_mac_from_instance_id(
                "BTHENUM\\{0000111E-0000-1000-8000-00805F9B34FB}_VID&000102B0_PID&0000\\7&3337E738&0&90A0BE539FEF_C00000000"
            )
            .as_deref(),
            Some("90A0BE539FEF")
        );
    }
}
