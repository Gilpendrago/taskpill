use core::ffi::c_void;
use core::mem::size_of;
use core::ptr::null_mut;
use core::sync::atomic::{AtomicBool, Ordering};
use std::collections::{HashMap, HashSet};
use std::os::windows::process::CommandExt;
use std::process::Command;
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::{Duration, Instant};

use windows::Devices::Radios::{Radio, RadioAccessStatus, RadioKind, RadioState};
use windows::Win32::Foundation::{ERROR_ACCESS_DENIED, ERROR_SUCCESS, HANDLE};
use windows::Win32::NetworkManagement::IpHelper::{
    GAA_FLAG_SKIP_ANYCAST, GAA_FLAG_SKIP_DNS_SERVER, GAA_FLAG_SKIP_MULTICAST, GetAdaptersAddresses,
    IP_ADAPTER_ADDRESSES_LH,
};
use windows::Win32::NetworkManagement::Ndis::IfOperStatusUp;
use windows::Win32::NetworkManagement::WiFi::{
    DOT11_AUTH_ALGO_80211_OPEN, DOT11_AUTH_ALGO_80211_SHARED_KEY, DOT11_AUTH_ALGO_RSNA,
    DOT11_AUTH_ALGO_RSNA_PSK, DOT11_AUTH_ALGO_WPA, DOT11_AUTH_ALGO_WPA_PSK,
    DOT11_AUTH_ALGO_WPA3, DOT11_AUTH_ALGO_WPA3_ENT_192, DOT11_AUTH_ALGO_WPA3_SAE,
    DOT11_BSS_TYPE, DOT11_SSID, L2_NOTIFICATION_DATA, WLAN_AVAILABLE_NETWORK_LIST,
    WLAN_BSS_LIST, WLAN_CONNECTION_ATTRIBUTES, WLAN_CONNECTION_PARAMETERS,
    WLAN_INTERFACE_INFO_LIST, WLAN_NOTIFICATION_SOURCE_ACM, WLAN_NOTIFICATION_SOURCE_NONE,
    WLAN_PROFILE_INFO_LIST, WlanCloseHandle, WlanConnect, WlanDeleteProfile, WlanDisconnect,
    WlanEnumInterfaces, WlanFreeMemory, WlanGetAvailableNetworkList, WlanGetNetworkBssList,
    WlanGetProfileList, WlanOpenHandle, WlanQueryInterface, WlanRegisterNotification, WlanScan,
    WlanSetProfile, dot11_BSS_type_any, dot11_BSS_type_infrastructure,
    wlan_connection_mode_profile, wlan_connection_mode_temporary_profile,
    wlan_interface_state_connected, wlan_intf_opcode_current_connection,
    wlan_notification_acm_connection_attempt_fail, wlan_notification_acm_connection_complete,
    wlan_notification_acm_disconnected, wlan_notification_acm_interface_arrival,
    wlan_notification_acm_interface_removal, wlan_notification_acm_profile_change,
    wlan_notification_acm_scan_complete, wlan_notification_acm_scan_fail,
};
use windows::Win32::Networking::WinSock::{AF_INET, SOCKADDR_IN};
use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx, CoUninitialize};
use windows_core::{GUID, PCWSTR};
use windows_sys::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_READ, REG_SZ, REG_VALUE_TYPE, RegCloseKey,
    RegOpenKeyExW, RegQueryValueExW,
};

const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const IF_TYPE_IEEE80211: u32 = 71;

static WLAN_EVENT_DIRTY: AtomicBool = AtomicBool::new(false);
static WLAN_SCAN_DONE: AtomicBool = AtomicBool::new(false);
static WIFI_TOGGLE_IN_FLIGHT: AtomicBool = AtomicBool::new(false);

pub fn is_toggle_in_flight() -> bool {
    WIFI_TOGGLE_IN_FLIGHT.load(Ordering::Acquire)
}

pub fn try_begin_toggle() -> bool {
    WIFI_TOGGLE_IN_FLIGHT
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
pub struct WifiNetwork {
    pub ssid: String,
    pub signal_quality: u32,
    pub bars: i32,
    pub secured: bool,
    pub security_label: String,
    /// 0 = Open, 1 = Personal (WPA2/WPA3/WPA), 2 = Enterprise (802.1X)
    pub security_kind: i32,
    pub auth_algo: i32,
    pub band: String,
    pub saved: bool,
    pub connected: bool,
    pub profile_name: String,
}

#[derive(Clone, Debug, Default)]
pub struct WifiSnapshot {
    pub available: bool,
    pub radio_on: bool,
    pub radio_busy: bool,
    pub location_allowed: bool,
    pub location_denied: bool,
    pub nearby_scan_active: bool,
    pub scanning: bool,
    pub connected: bool,
    pub connected_ssid: String,
    pub connected_band: String,
    pub connected_security: String,
    pub connected_signal: i32,
    pub connected_bars: i32,
    pub rx_mbps: i32,
    pub tx_mbps: i32,
    pub ipv4: String,
    pub busy_ssid: String,
    pub status_text: String,
    pub networks: Vec<WifiNetwork>,
}

#[derive(Debug)]
pub enum WifiCommand {
    SetTabOpen(bool),
    RefreshNow,
    ScanNearbyOptIn,
    ToggleRadio(bool),
    Disconnect,
    Connect {
        ssid: String,
        password: Option<String>,
        profile_name: String,
        auth_algo: i32,
        security_kind: i32,
    },
    Forget {
        profile_name: String,
    },
}

unsafe extern "system" fn wlan_notification_cb(
    data: *mut L2_NOTIFICATION_DATA,
    _context: *mut c_void,
) {
    if data.is_null() {
        return;
    }
    let d = unsafe { &*data };
    if d.NotificationSource != WLAN_NOTIFICATION_SOURCE_ACM {
        return;
    }
    let code = d.NotificationCode as i32;
    if code == wlan_notification_acm_scan_complete.0 || code == wlan_notification_acm_scan_fail.0 {
        WLAN_SCAN_DONE.store(true, Ordering::Release);
        WLAN_EVENT_DIRTY.store(true, Ordering::Release);
    } else if code == wlan_notification_acm_connection_complete.0
        || code == wlan_notification_acm_connection_attempt_fail.0
        || code == wlan_notification_acm_disconnected.0
        || code == wlan_notification_acm_profile_change.0
        || code == wlan_notification_acm_interface_arrival.0
        || code == wlan_notification_acm_interface_removal.0
    {
        WLAN_EVENT_DIRTY.store(true, Ordering::Release);
    }
}

fn to_wide_null(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(core::iter::once(0)).collect()
}

fn read_reg_string(root: HKEY, subkey: &str, value_name: &str) -> Option<String> {
    let subkey_w = to_wide_null(subkey);
    let val_w = to_wide_null(value_name);
    unsafe {
        let mut hkey: HKEY = core::ptr::null_mut();
        if RegOpenKeyExW(root, subkey_w.as_ptr(), 0, KEY_READ, &mut hkey) != 0 {
            return None;
        }
        let mut val_type: REG_VALUE_TYPE = 0;
        let mut cb: u32 = 0;
        let mut out = None;
        if RegQueryValueExW(
            hkey,
            val_w.as_ptr(),
            core::ptr::null(),
            &mut val_type,
            core::ptr::null_mut(),
            &mut cb,
        ) == 0
            && val_type == REG_SZ
            && cb >= 2
        {
            let mut buf = vec![0u16; (cb as usize).div_ceil(2)];
            if RegQueryValueExW(
                hkey,
                val_w.as_ptr(),
                core::ptr::null(),
                &mut val_type,
                buf.as_mut_ptr().cast::<u8>(),
                &mut cb,
            ) == 0
            {
                let nul = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
                out = Some(String::from_utf16_lossy(&buf[..nul]));
            }
        }
        RegCloseKey(hkey);
        out
    }
}

/// Passive, zero-prompt check of Windows desktop Location consent settings.
fn is_desktop_location_allowed() -> bool {
    const BASE: &str =
        "Software\\Microsoft\\Windows\\CurrentVersion\\CapabilityAccessManager\\ConsentStore\\location";
    const NON_PACKAGED: &str =
        "Software\\Microsoft\\Windows\\CurrentVersion\\CapabilityAccessManager\\ConsentStore\\location\\NonPackaged";

    if let Some(v) = read_reg_string(HKEY_LOCAL_MACHINE, BASE, "Value") {
        if v.eq_ignore_ascii_case("Deny") {
            return false;
        }
    }
    if let Some(v) = read_reg_string(HKEY_CURRENT_USER, BASE, "Value") {
        if !v.eq_ignore_ascii_case("Allow") {
            return false;
        }
    } else {
        return false;
    }
    if let Some(v) = read_reg_string(HKEY_CURRENT_USER, NON_PACKAGED, "Value") {
        if v.eq_ignore_ascii_case("Deny") {
            return false;
        }
    }
    true
}

fn ssid_to_string(ssid: &DOT11_SSID) -> String {
    let len = (ssid.uSSIDLength as usize).min(ssid.ucSSID.len());
    String::from_utf8_lossy(&ssid.ucSSID[..len]).into_owned()
}

fn signal_to_bars(q: u32) -> i32 {
    if q >= 75 {
        4
    } else if q >= 50 {
        3
    } else if q >= 25 {
        2
    } else if q > 0 {
        1
    } else {
        0
    }
}

fn freq_khz_to_band(khz: u32) -> &'static str {
    if (2_400_000..=2_499_999).contains(&khz) {
        "2.4 GHz"
    } else if (4_900_000..=5_924_999).contains(&khz) {
        "5 GHz"
    } else if (5_925_000..=7_125_000).contains(&khz) {
        "6 GHz"
    } else {
        ""
    }
}

fn auth_info(auth: i32) -> (&'static str, i32, bool) {
    if auth == DOT11_AUTH_ALGO_80211_OPEN.0 {
        ("Open", 0, false)
    } else if auth == DOT11_AUTH_ALGO_WPA3_SAE.0 {
        ("WPA3", 1, true)
    } else if auth == DOT11_AUTH_ALGO_WPA3.0 || auth == DOT11_AUTH_ALGO_WPA3_ENT_192.0 {
        ("WPA3-Ent", 2, true)
    } else if auth == DOT11_AUTH_ALGO_RSNA_PSK.0 {
        ("WPA2", 1, true)
    } else if auth == DOT11_AUTH_ALGO_RSNA.0 {
        ("Enterprise", 2, true)
    } else if auth == DOT11_AUTH_ALGO_WPA_PSK.0 {
        ("WPA", 1, true)
    } else if auth == DOT11_AUTH_ALGO_WPA.0 {
        ("WPA-Ent", 2, true)
    } else if auth == DOT11_AUTH_ALGO_80211_SHARED_KEY.0 {
        ("WEP", 2, true)
    } else {
        ("Secured", 1, true)
    }
}

fn xml_escape(input: &str) -> String {
    let mut out = String::with_capacity(input.len() + 8);
    for ch in input.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            _ => out.push(ch),
        }
    }
    out
}

fn hex_encode_utf8(input: &str) -> String {
    let mut out = String::with_capacity(input.len() * 2);
    for b in input.as_bytes() {
        out.push_str(&format!("{b:02X}"));
    }
    out
}

fn build_wlan_profile_xml(ssid: &str, password: Option<&str>, auth_algo: i32) -> String {
    let ssid_esc = xml_escape(ssid);
    let ssid_hex = hex_encode_utf8(ssid);

    let (auth_str, enc_str, key_block) = match password {
        None => ("open", "none", String::new()),
        Some(pw) => {
            let pw_esc = xml_escape(pw);
            let auth = if auth_algo == DOT11_AUTH_ALGO_WPA3_SAE.0 {
                "WPA3SAE"
            } else if auth_algo == DOT11_AUTH_ALGO_WPA_PSK.0 {
                "WPAPSK"
            } else {
                "WPA2PSK"
            };
            (
                auth,
                "AES",
                format!(
                    "\n      <sharedKey>\n        <keyType>passPhrase</keyType>\n        <protected>false</protected>\n        <keyMaterial>{pw_esc}</keyMaterial>\n      </sharedKey>"
                ),
            )
        }
    };

    let mode = if auth_str == "WPA3SAE" {
        "\n        <transitionMode xmlns=\"http://www.microsoft.com/networking/WLAN/profile/v4\">true</transitionMode>"
    } else {
        ""
    };

    format!(
        "<?xml version=\"1.0\"?>\n\
<WLANProfile xmlns=\"http://www.microsoft.com/networking/WLAN/profile/v1\">\n\
  <name>{ssid_esc}</name>\n\
  <SSIDConfig>\n\
    <SSID>\n\
      <hex>{ssid_hex}</hex>\n\
      <name>{ssid_esc}</name>\n\
    </SSID>\n\
  </SSIDConfig>\n\
  <connectionType>ESS</connectionType>\n\
  <connectionMode>auto</connectionMode>\n\
  <MSM>\n\
    <security>\n\
      <authEncryption>\n\
        <authentication>{auth_str}</authentication>\n\
        <encryption>{enc_str}</encryption>\n\
        <useOneX>false</useOneX>{mode}\n\
      </authEncryption>{key_block}\n\
    </security>\n\
  </MSM>\n\
</WLANProfile>"
    )
}

fn format_guid_braced(g: &GUID) -> String {
    format!(
        "{{{:08X}-{:04X}-{:04X}-{:02X}{:02X}-{:02X}{:02X}{:02X}{:02X}{:02X}{:02X}}}",
        g.data1,
        g.data2,
        g.data3,
        g.data4[0],
        g.data4[1],
        g.data4[2],
        g.data4[3],
        g.data4[4],
        g.data4[5],
        g.data4[6],
        g.data4[7]
    )
}

/// Pure location-free query of Wi-Fi link status (connected/disconnected) and IPv4 address.
fn query_wifi_link_status(iface_guid: Option<&GUID>) -> (bool, String) {
    let target = iface_guid.map(format_guid_braced);
    let flags = GAA_FLAG_SKIP_ANYCAST | GAA_FLAG_SKIP_MULTICAST | GAA_FLAG_SKIP_DNS_SERVER;
    let mut buf_len: u32 = 16 * 1024;
    let mut buf = vec![0u8; buf_len as usize];

    unsafe {
        let mut ret = GetAdaptersAddresses(
            AF_INET.0 as u32,
            flags,
            None,
            Some(buf.as_mut_ptr().cast::<IP_ADAPTER_ADDRESSES_LH>()),
            &mut buf_len,
        );
        if ret == 111 {
            buf.resize(buf_len as usize, 0);
            ret = GetAdaptersAddresses(
                AF_INET.0 as u32,
                flags,
                None,
                Some(buf.as_mut_ptr().cast::<IP_ADAPTER_ADDRESSES_LH>()),
                &mut buf_len,
            );
        }
        if ret != ERROR_SUCCESS.0 {
            return (false, String::new());
        }
        let mut cur = buf.as_ptr().cast::<IP_ADAPTER_ADDRESSES_LH>();
        while !cur.is_null() {
            let adapter = &*cur;
            let matched = if let Some(ref t) = target {
                !adapter.AdapterName.0.is_null()
                    && adapter
                        .AdapterName
                        .to_string()
                        .map(|n| n.eq_ignore_ascii_case(t))
                        .unwrap_or(false)
            } else {
                adapter.IfType == IF_TYPE_IEEE80211
            };

            if matched {
                let is_up = adapter.OperStatus == IfOperStatusUp;
                let mut ipv4 = String::new();
                if is_up {
                    let mut uaddr = adapter.FirstUnicastAddress;
                    while !uaddr.is_null() {
                        let ua = &*uaddr;
                        let sa = ua.Address.lpSockaddr;
                        if !sa.is_null() && (*sa).sa_family == AF_INET {
                            let sin = &*sa.cast::<SOCKADDR_IN>();
                            let bytes = sin.sin_addr.S_un.S_addr.to_ne_bytes();
                            ipv4 = format!("{}.{}.{}.{}", bytes[0], bytes[1], bytes[2], bytes[3]);
                            break;
                        }
                        uaddr = ua.Next;
                    }
                }
                return (is_up, ipv4);
            }
            cur = adapter.Next;
        }
    }
    (false, String::new())
}

fn find_wifi_radio() -> Option<Radio> {
    let _ = Radio::RequestAccessAsync().and_then(|op| op.join());
    let radios = Radio::GetRadiosAsync().ok()?.join().ok()?;
    let count = radios.Size().ok()?;
    for i in 0..count {
        if let Ok(radio) = radios.GetAt(i) {
            if let Ok(kind) = radio.Kind() {
                if kind == RadioKind::WiFi {
                    return Some(radio);
                }
            }
        }
    }
    None
}

fn query_wifi_radio_on_winrt() -> Option<bool> {
    let radio = find_wifi_radio()?;
    let state = radio.State().ok()?;
    Some(state == RadioState::On)
}

fn set_wifi_radio_state(turn_on: bool) -> Result<(), String> {
    let radio = find_wifi_radio().ok_or_else(|| "Wi-Fi radio unavailable".to_string())?;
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

fn primary_wlan_interface(handle: HANDLE) -> Option<GUID> {
    let mut list_ptr: *mut WLAN_INTERFACE_INFO_LIST = null_mut();
    let res = unsafe { WlanEnumInterfaces(handle, None, &mut list_ptr) };
    if res != ERROR_SUCCESS.0 || list_ptr.is_null() {
        return None;
    }
    let guid = unsafe {
        let count = (*list_ptr).dwNumberOfItems;
        if count > 0 {
            Some((*list_ptr).InterfaceInfo[0].InterfaceGuid)
        } else {
            None
        }
    };
    unsafe {
        WlanFreeMemory(list_ptr.cast());
    }
    guid
}

/// Silent fallback listing saved profiles without any Location permission or console flash.
fn query_profiles_netsh_fallback() -> Vec<String> {
    let Ok(output) = Command::new("netsh")
        .args(["wlan", "show", "profiles"])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
    else {
        return Vec::new();
    };
    let text = String::from_utf8_lossy(&output.stdout);
    let mut names = Vec::new();
    for line in text.lines() {
        if let Some((_, rest)) = line.split_once(':') {
            let trimmed = rest.trim();
            if line.to_ascii_lowercase().contains("profile") && !trimmed.is_empty() {
                names.push(trimmed.to_string());
            }
        }
    }
    names
}

fn query_saved_profiles(handle: HANDLE, iface: &GUID) -> Vec<String> {
    let mut names = Vec::new();
    let mut seen = HashSet::new();
    let mut list_ptr: *mut WLAN_PROFILE_INFO_LIST = null_mut();
    let res = unsafe { WlanGetProfileList(handle, iface, None, &mut list_ptr) };
    if res == ERROR_SUCCESS.0 && !list_ptr.is_null() {
        unsafe {
            let count = (*list_ptr).dwNumberOfItems as usize;
            let items = core::slice::from_raw_parts((*list_ptr).ProfileInfo.as_ptr(), count);
            for item in items {
                let nul = item
                    .strProfileName
                    .iter()
                    .position(|&c| c == 0)
                    .unwrap_or(item.strProfileName.len());
                if nul > 0 {
                    let s = String::from_utf16_lossy(&item.strProfileName[..nul]);
                    if seen.insert(s.clone()) {
                        names.push(s);
                    }
                }
            }
            WlanFreeMemory(list_ptr.cast());
        }
    }
    if names.is_empty() {
        for s in query_profiles_netsh_fallback() {
            if seen.insert(s.clone()) {
                names.push(s);
            }
        }
    }
    names
}

fn query_bss_bands(
    handle: HANDLE,
    iface: &GUID,
) -> (HashMap<String, String>, HashMap<[u8; 6], String>) {
    let mut by_ssid: HashMap<String, (i32, String)> = HashMap::new();
    let mut by_bssid: HashMap<[u8; 6], String> = HashMap::new();
    let mut bss_ptr: *mut WLAN_BSS_LIST = null_mut();
    let res = unsafe {
        WlanGetNetworkBssList(
            handle,
            iface,
            None,
            dot11_BSS_type_any,
            false,
            None,
            &mut bss_ptr,
        )
    };
    if res != ERROR_SUCCESS.0 || bss_ptr.is_null() {
        return (HashMap::new(), by_bssid);
    }
    unsafe {
        let count = (*bss_ptr).dwNumberOfItems as usize;
        let entries = core::slice::from_raw_parts((*bss_ptr).wlanBssEntries.as_ptr(), count);
        for entry in entries {
            let band = freq_khz_to_band(entry.ulChCenterFrequency);
            if band.is_empty() {
                continue;
            }
            by_bssid.insert(entry.dot11Bssid, band.to_string());
            let ssid = ssid_to_string(&entry.dot11Ssid);
            if !ssid.is_empty() {
                let rssi = entry.lRssi;
                match by_ssid.get(&ssid) {
                    Some((prev_rssi, _)) if *prev_rssi >= rssi => {}
                    _ => {
                        by_ssid.insert(ssid, (rssi, band.to_string()));
                    }
                }
            }
        }
        WlanFreeMemory(bss_ptr.cast());
    }
    let ssid_map = by_ssid.into_iter().map(|(k, (_, v))| (k, v)).collect();
    (ssid_map, by_bssid)
}

/// Strictly location-free snapshot unless `nearby_scan_active` is explicitly enabled by user opt-in!
fn snapshot_wifi(
    handle: Option<HANDLE>,
    full_list: bool,
    nearby_scan_active: bool,
    scanning: bool,
    radio_override: Option<bool>,
    radio_busy: bool,
    busy_ssid: &str,
    status_text: &str,
) -> WifiSnapshot {
    let radio_opt = if let Some(ov) = radio_override {
        Some(ov)
    } else {
        query_wifi_radio_on_winrt()
    };

    let iface = handle.and_then(primary_wlan_interface);
    if iface.is_none() && radio_opt.is_none() {
        return WifiSnapshot {
            available: false,
            radio_on: false,
            radio_busy,
            location_allowed: is_desktop_location_allowed(),
            status_text: "No Wi-Fi adapter found".to_string(),
            ..Default::default()
        };
    }

    let radio_on = radio_opt.unwrap_or(true);
    let location_allowed = is_desktop_location_allowed();
    let (link_up, ipv4) = if radio_on {
        query_wifi_link_status(iface.as_ref())
    } else {
        (false, String::new())
    };

    let mut snap = WifiSnapshot {
        available: true,
        radio_on,
        radio_busy,
        location_allowed,
        location_denied: false,
        nearby_scan_active,
        scanning,
        connected: link_up,
        ipv4,
        busy_ssid: busy_ssid.to_string(),
        status_text: status_text.to_string(),
        ..Default::default()
    };

    if !full_list || !radio_on {
        return snap;
    }

    let Some(h) = handle else {
        return snap;
    };
    let Some(iface_guid) = iface else {
        return snap;
    };

    let saved_names = query_saved_profiles(h, &iface_guid);
    let saved_set: HashSet<String> = saved_names.iter().cloned().collect();

    // ONLY invoke location-gated WLAN APIs if the user explicitly clicked "Scan Nearby (needs Location)"
    if nearby_scan_active {
        let mut conn_size: u32 = 0;
        let mut conn_ptr: *mut c_void = null_mut();
        let conn_res = unsafe {
            WlanQueryInterface(
                h,
                &iface_guid,
                wlan_intf_opcode_current_connection,
                None,
                &mut conn_size,
                &mut conn_ptr,
                None,
            )
        };
        let mut connected_bssid: Option<[u8; 6]> = None;
        if conn_res == ERROR_SUCCESS.0
            && !conn_ptr.is_null()
            && (conn_size as usize) >= size_of::<WLAN_CONNECTION_ATTRIBUTES>()
        {
            unsafe {
                let ca = &*conn_ptr.cast::<WLAN_CONNECTION_ATTRIBUTES>();
                if ca.isState == wlan_interface_state_connected {
                    let assoc = &ca.wlanAssociationAttributes;
                    let sec = &ca.wlanSecurityAttributes;
                    let (sec_label, _, _) = auth_info(sec.dot11AuthAlgorithm.0);
                    let sig = assoc.wlanSignalQuality.min(100);
                    snap.connected = true;
                    snap.connected_ssid = ssid_to_string(&assoc.dot11Ssid);
                    snap.connected_security = sec_label.to_string();
                    snap.connected_signal = sig as i32;
                    snap.connected_bars = signal_to_bars(sig);
                    snap.rx_mbps = (assoc.ulRxRate / 1000) as i32;
                    snap.tx_mbps = (assoc.ulTxRate / 1000) as i32;
                    connected_bssid = Some(assoc.dot11Bssid);
                }
                WlanFreeMemory(conn_ptr);
            }
        } else if !conn_ptr.is_null() {
            unsafe { WlanFreeMemory(conn_ptr) };
        }

        let (bands_by_ssid, bands_by_bssid) = query_bss_bands(h, &iface_guid);
        if snap.connected {
            if let Some(bssid) = connected_bssid {
                if let Some(band) = bands_by_bssid.get(&bssid) {
                    snap.connected_band = band.clone();
                }
            }
            if snap.connected_band.is_empty() {
                if let Some(band) = bands_by_ssid.get(&snap.connected_ssid) {
                    snap.connected_band = band.clone();
                }
            }
        }

        let mut avail_ptr: *mut WLAN_AVAILABLE_NETWORK_LIST = null_mut();
        let avail_res =
            unsafe { WlanGetAvailableNetworkList(h, &iface_guid, 0, None, &mut avail_ptr) };
        if avail_res == ERROR_ACCESS_DENIED.0 {
            snap.location_denied = true;
            snap.nearby_scan_active = false;
            // Fall through to showing saved profiles cleanly!
        } else if avail_res == ERROR_SUCCESS.0 && !avail_ptr.is_null() {
            let mut map: HashMap<String, WifiNetwork> = HashMap::new();
            unsafe {
                let count = (*avail_ptr).dwNumberOfItems as usize;
                let nets = core::slice::from_raw_parts((*avail_ptr).Network.as_ptr(), count);
                for net in nets {
                    let ssid = ssid_to_string(&net.dot11Ssid);
                    if ssid.is_empty() {
                        continue;
                    }
                    let nul = net
                        .strProfileName
                        .iter()
                        .position(|&c| c == 0)
                        .unwrap_or(net.strProfileName.len());
                    let prof_name = if nul > 0 {
                        String::from_utf16_lossy(&net.strProfileName[..nul])
                    } else {
                        String::new()
                    };
                    let is_connected = (net.dwFlags & 1) != 0
                        || (snap.connected
                            && !snap.connected_ssid.is_empty()
                            && ssid == snap.connected_ssid);
                    let is_saved = !prof_name.is_empty() || saved_set.contains(&ssid);
                    let (sec_label, sec_kind, secured) = auth_info(net.dot11DefaultAuthAlgorithm.0);
                    let sig = net.wlanSignalQuality.min(100);
                    let band = if is_connected && !snap.connected_band.is_empty() {
                        snap.connected_band.clone()
                    } else {
                        bands_by_ssid.get(&ssid).cloned().unwrap_or_default()
                    };

                    let candidate = WifiNetwork {
                        ssid: ssid.clone(),
                        signal_quality: sig,
                        bars: signal_to_bars(sig),
                        secured,
                        security_label: sec_label.to_string(),
                        security_kind: sec_kind,
                        auth_algo: net.dot11DefaultAuthAlgorithm.0,
                        band,
                        saved: is_saved,
                        connected: is_connected,
                        profile_name: if !prof_name.is_empty() {
                            prof_name
                        } else if saved_set.contains(&ssid) {
                            ssid.clone()
                        } else {
                            String::new()
                        },
                    };

                    match map.get(&ssid) {
                        Some(existing) => {
                            let replace = (!existing.connected && candidate.connected)
                                || (existing.connected == candidate.connected
                                    && !existing.saved
                                    && candidate.saved)
                                || (existing.connected == candidate.connected
                                    && existing.saved == candidate.saved
                                    && candidate.signal_quality > existing.signal_quality);
                            if replace {
                                map.insert(ssid, candidate);
                            }
                        }
                        None => {
                            map.insert(ssid, candidate);
                        }
                    }
                }
                WlanFreeMemory(avail_ptr.cast());
            }

            let mut list: Vec<WifiNetwork> = map.into_values().collect();
            list.sort_by(|a, b| {
                b.connected
                    .cmp(&a.connected)
                    .then_with(|| b.saved.cmp(&a.saved))
                    .then_with(|| b.signal_quality.cmp(&a.signal_quality))
                    .then_with(|| a.ssid.to_lowercase().cmp(&b.ssid.to_lowercase()))
            });
            snap.networks = list;
            return snap;
        }
    }

    // Location-free saved profiles list (zero location prompt!)
    let mut saved_list: Vec<WifiNetwork> = saved_names
        .into_iter()
        .map(|name| WifiNetwork {
            ssid: name.clone(),
            signal_quality: 0,
            bars: 0,
            secured: true,
            security_label: "Saved".to_string(),
            security_kind: 1,
            auth_algo: DOT11_AUTH_ALGO_RSNA_PSK.0,
            band: String::new(),
            saved: true,
            connected: false,
            profile_name: name,
        })
        .collect();
    saved_list.sort_by(|a, b| a.ssid.to_lowercase().cmp(&b.ssid.to_lowercase()));
    snap.networks = saved_list;
    snap
}

fn connect_with_profile(handle: HANDLE, iface: &GUID, profile_name: &str) -> Result<(), u32> {
    let wide = to_wide_null(profile_name);
    let params = WLAN_CONNECTION_PARAMETERS {
        wlanConnectionMode: wlan_connection_mode_profile,
        strProfile: PCWSTR(wide.as_ptr()),
        pDot11Ssid: null_mut(),
        pDesiredBssidList: null_mut(),
        dot11BssType: dot11_BSS_type_infrastructure as DOT11_BSS_TYPE,
        dwFlags: 0,
    };
    let res = unsafe { WlanConnect(handle, iface, &params, None) };
    if res == ERROR_SUCCESS.0 {
        Ok(())
    } else {
        Err(res)
    }
}

fn connect_open_temp(handle: HANDLE, iface: &GUID, ssid: &str) -> Result<(), u32> {
    let xml = build_wlan_profile_xml(ssid, None, DOT11_AUTH_ALGO_80211_OPEN.0);
    let wide = to_wide_null(&xml);
    let params = WLAN_CONNECTION_PARAMETERS {
        wlanConnectionMode: wlan_connection_mode_temporary_profile,
        strProfile: PCWSTR(wide.as_ptr()),
        pDot11Ssid: null_mut(),
        pDesiredBssidList: null_mut(),
        dot11BssType: dot11_BSS_type_infrastructure as DOT11_BSS_TYPE,
        dwFlags: 0,
    };
    let res = unsafe { WlanConnect(handle, iface, &params, None) };
    if res == ERROR_SUCCESS.0 {
        Ok(())
    } else {
        Err(res)
    }
}

pub fn spawn_wifi_backend<F>(on_update: F) -> Sender<WifiCommand>
where
    F: Fn(WifiSnapshot) + Send + 'static,
{
    let (tx, rx): (Sender<WifiCommand>, Receiver<WifiCommand>) = mpsc::channel();
    std::thread::Builder::new()
        .name("taskpill-wifi".into())
        .spawn(move || {
            let _com = ComGuard::new_mta();

            let mut negotiated: u32 = 0;
            let mut raw_handle = HANDLE::default();
            let open_res = unsafe { WlanOpenHandle(2, None, &mut negotiated, &mut raw_handle) };
            let handle = if open_res == ERROR_SUCCESS.0 {
                let _ = unsafe {
                    WlanRegisterNotification(
                        raw_handle,
                        WLAN_NOTIFICATION_SOURCE_ACM,
                        false,
                        Some(wlan_notification_cb),
                        None,
                        None,
                        None,
                    )
                };
                Some(raw_handle)
            } else {
                None
            };

            let mut tab_open = false;
            let mut nearby_scan_active = false;
            let mut scanning = false;
            let mut scan_deadline: Option<Instant> = None;
            let mut busy_ssid = String::new();
            let mut status_text = String::new();
            let mut status_clear_at: Option<Instant> = None;
            let mut connect_wait_deadline: Option<Instant> = None;
            let mut last_link_poll = Instant::now();

            // Lightweight location-free startup status (for collapsed pill dot)
            on_update(snapshot_wifi(
                handle,
                false,
                false,
                false,
                None,
                false,
                "",
                "",
            ));

            loop {
                let wait = if tab_open {
                    Duration::from_millis(300)
                } else {
                    Duration::from_millis(1800)
                };
                let mut should_emit = false;
                let mut force_full = false;

                match rx.recv_timeout(wait) {
                    Ok(cmd) => match cmd {
                        WifiCommand::SetTabOpen(open) => {
                            let became_open = open && !tab_open;
                            tab_open = open;
                            if became_open {
                                should_emit = true;
                                force_full = true;
                                last_link_poll = Instant::now();
                            } else if !open {
                                // Reset opt-in scan when closing/leaving Connect
                                nearby_scan_active = false;
                                scanning = false;
                                scan_deadline = None;
                                busy_ssid.clear();
                                status_text.clear();
                                status_clear_at = None;
                                connect_wait_deadline = None;
                            }
                        }
                        WifiCommand::RefreshNow => {
                            should_emit = true;
                            force_full = true;
                            last_link_poll = Instant::now();
                        }
                        WifiCommand::ScanNearbyOptIn => {
                            if let Some(h) = handle {
                                if let Some(iface) = primary_wlan_interface(h) {
                                    WLAN_SCAN_DONE.store(false, Ordering::Release);
                                    let res = unsafe { WlanScan(h, &iface, None, None, None) };
                                    if res == ERROR_SUCCESS.0 {
                                        nearby_scan_active = true;
                                        scanning = true;
                                        scan_deadline =
                                            Some(Instant::now() + Duration::from_secs(6));
                                        status_text = "Scanning nearby...".to_string();
                                        status_clear_at =
                                            Some(Instant::now() + Duration::from_secs(6));
                                        should_emit = true;
                                        force_full = true;
                                    } else if res == ERROR_ACCESS_DENIED.0 {
                                        nearby_scan_active = false;
                                        scanning = false;
                                        let mut snap = snapshot_wifi(
                                            handle,
                                            true,
                                            false,
                                            false,
                                            None,
                                            false,
                                            &busy_ssid,
                                            "Location permission off",
                                        );
                                        snap.location_denied = true;
                                        on_update(snap);
                                    }
                                }
                            }
                        }
                        WifiCommand::ToggleRadio(turn_on) => {
                            if !turn_on {
                                nearby_scan_active = false;
                                scanning = false;
                                scan_deadline = None;
                            }
                            let res = set_wifi_radio_state(turn_on);
                            let (final_on, next_status) = match res {
                                Ok(()) => (turn_on, String::new()),
                                Err(msg) => {
                                    let actual = query_wifi_radio_on_winrt().unwrap_or(!turn_on);
                                    (actual, msg)
                                }
                            };
                            status_text = next_status;
                            status_clear_at = if status_text.is_empty() {
                                None
                            } else {
                                Some(Instant::now() + Duration::from_secs(4))
                            };
                            WIFI_TOGGLE_IN_FLIGHT.store(false, Ordering::Release);
                            on_update(snapshot_wifi(
                                handle,
                                tab_open,
                                nearby_scan_active,
                                scanning,
                                Some(final_on),
                                false,
                                &busy_ssid,
                                &status_text,
                            ));
                        }
                        WifiCommand::Disconnect => {
                            if let Some(h) = handle {
                                if let Some(iface) = primary_wlan_interface(h) {
                                    let _ = unsafe { WlanDisconnect(h, &iface, None) };
                                    status_text = "Disconnected".to_string();
                                    status_clear_at =
                                        Some(Instant::now() + Duration::from_secs(2));
                                    should_emit = true;
                                    force_full = tab_open;
                                }
                            }
                        }
                        WifiCommand::Forget { profile_name } => {
                            if let Some(h) = handle {
                                if let Some(iface) = primary_wlan_interface(h) {
                                    let wide = to_wide_null(&profile_name);
                                    let res = unsafe {
                                        WlanDeleteProfile(h, &iface, PCWSTR(wide.as_ptr()), None)
                                    };
                                    status_text = if res == ERROR_SUCCESS.0 {
                                        "Network forgotten".to_string()
                                    } else {
                                        "Could not forget network".to_string()
                                    };
                                    status_clear_at =
                                        Some(Instant::now() + Duration::from_secs(3));
                                    should_emit = true;
                                    force_full = tab_open;
                                }
                            }
                        }
                        WifiCommand::Connect {
                            ssid,
                            password,
                            profile_name,
                            auth_algo,
                            security_kind,
                        } => {
                            if let Some(h) = handle {
                                if let Some(iface) = primary_wlan_interface(h) {
                                    busy_ssid = ssid.clone();
                                    status_text = "Connecting...".to_string();
                                    status_clear_at = None;
                                    on_update(snapshot_wifi(
                                        handle,
                                        tab_open,
                                        nearby_scan_active,
                                        scanning,
                                        None,
                                        is_toggle_in_flight(),
                                        &busy_ssid,
                                        &status_text,
                                    ));

                                    let mut created_new_profile = false;
                                    let conn_result =
                                        if !profile_name.is_empty() && password.is_none() {
                                            connect_with_profile(h, &iface, &profile_name)
                                        } else if security_kind == 0 {
                                            connect_open_temp(h, &iface, &ssid)
                                        } else if let Some(ref pw) = password {
                                            let xml =
                                                build_wlan_profile_xml(&ssid, Some(pw), auth_algo);
                                            let wide_xml = to_wide_null(&xml);
                                            let mut reason: u32 = 0;
                                            let set_res = unsafe {
                                                WlanSetProfile(
                                                    h,
                                                    &iface,
                                                    0,
                                                    PCWSTR(wide_xml.as_ptr()),
                                                    None,
                                                    true,
                                                    None,
                                                    &mut reason,
                                                )
                                            };
                                            if set_res == ERROR_SUCCESS.0 {
                                                created_new_profile = true;
                                                connect_with_profile(h, &iface, &ssid)
                                            } else {
                                                Err(set_res)
                                            }
                                        } else {
                                            Err(1)
                                        };

                                    match conn_result {
                                        Ok(()) => {
                                            connect_wait_deadline =
                                                Some(Instant::now() + Duration::from_secs(12));
                                        }
                                        Err(_) => {
                                            if created_new_profile {
                                                let wide_name = to_wide_null(&ssid);
                                                let _ = unsafe {
                                                    WlanDeleteProfile(
                                                        h,
                                                        &iface,
                                                        PCWSTR(wide_name.as_ptr()),
                                                        None,
                                                    )
                                                };
                                            }
                                            busy_ssid.clear();
                                            status_text = "Check password or signal".to_string();
                                            status_clear_at =
                                                Some(Instant::now() + Duration::from_secs(4));
                                        }
                                    }
                                    should_emit = true;
                                    force_full = tab_open;
                                }
                            }
                        }
                    },
                    Err(mpsc::RecvTimeoutError::Timeout) => {}
                    Err(mpsc::RecvTimeoutError::Disconnected) => break,
                }

                // Never let background polling overwrite toggle state while a toggle is in flight
                if is_toggle_in_flight() {
                    continue;
                }

                if WLAN_SCAN_DONE.swap(false, Ordering::AcqRel) {
                    scanning = false;
                    scan_deadline = None;
                    if status_text == "Scanning nearby..." {
                        status_text.clear();
                    }
                    should_emit = true;
                    force_full = tab_open;
                }
                if let Some(dl) = scan_deadline {
                    if Instant::now() >= dl {
                        scanning = false;
                        scan_deadline = None;
                        should_emit = true;
                        force_full = tab_open;
                    }
                }
                if WLAN_EVENT_DIRTY.swap(false, Ordering::AcqRel) {
                    should_emit = true;
                    force_full = tab_open;
                }
                if let Some(clear_at) = status_clear_at {
                    if Instant::now() >= clear_at {
                        status_clear_at = None;
                        if !status_text.is_empty() {
                            status_text.clear();
                            should_emit = true;
                            force_full = tab_open;
                        }
                    }
                }

                if !busy_ssid.is_empty() {
                    let iface_guid = handle.and_then(primary_wlan_interface);
                    let (link_up, _) = query_wifi_link_status(iface_guid.as_ref());
                    if link_up {
                        busy_ssid.clear();
                        connect_wait_deadline = None;
                        status_text = "Connected".to_string();
                        status_clear_at = Some(Instant::now() + Duration::from_secs(2));
                        should_emit = true;
                        force_full = tab_open;
                    } else if let Some(dl) = connect_wait_deadline {
                        if Instant::now() >= dl {
                            busy_ssid.clear();
                            connect_wait_deadline = None;
                            status_text = "Check password or signal".to_string();
                            status_clear_at = Some(Instant::now() + Duration::from_secs(4));
                            should_emit = true;
                            force_full = tab_open;
                        }
                    }
                }

                // Gentle location-free link poll so IPv4 & Connected dot stay live
                let poll_interval = if tab_open {
                    Duration::from_secs(3)
                } else {
                    Duration::from_secs(6)
                };
                if last_link_poll.elapsed() >= poll_interval {
                    last_link_poll = Instant::now();
                    should_emit = true;
                    force_full = tab_open;
                }

                if should_emit && !is_toggle_in_flight() {
                    on_update(snapshot_wifi(
                        handle,
                        force_full,
                        nearby_scan_active,
                        scanning,
                        None,
                        false,
                        &busy_ssid,
                        &status_text,
                    ));
                }
            }

            if let Some(h) = handle {
                unsafe {
                    let _ = WlanRegisterNotification(
                        h,
                        WLAN_NOTIFICATION_SOURCE_NONE,
                        false,
                        None,
                        None,
                        None,
                        None,
                    );
                    let _ = WlanCloseHandle(h, None);
                }
            }
        })
        .expect("spawn taskpill-wifi thread");
    tx
}
