use core::mem::size_of;
use core::ptr::{null, null_mut};
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread;

use windows_sys::Win32::Foundation::ERROR_SUCCESS;
use windows_sys::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, KEY_READ, KEY_SET_VALUE, REG_BINARY, REG_VALUE_TYPE, RegCloseKey,
    RegOpenKeyExW, RegQueryValueExW, RegSetValueExW,
};

const NIGHT_LIGHT_SUBKEY: &str = concat!(
    "Software\\Microsoft\\Windows\\CurrentVersion\\CloudStore\\Store\\",
    "DefaultAccount\\Current\\",
    "default$windows.data.bluelightreduction.bluelightreductionstate\\",
    "windows.data.bluelightreduction.bluelightreductionstate"
);
const VALUE_NAME: &str = "Data";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NightLightState {
    pub is_on: bool,
    pub available: bool,
}

enum Cmd {
    Refresh,
    Toggle,
    Shutdown,
}

pub struct NightLightHandle {
    tx: Sender<Cmd>,
}

impl NightLightHandle {
    pub fn refresh(&self) {
        let _ = self.tx.send(Cmd::Refresh);
    }

    pub fn toggle(&self) {
        let _ = self.tx.send(Cmd::Toggle);
    }
}

impl Drop for NightLightHandle {
    fn drop(&mut self) {
        let _ = self.tx.send(Cmd::Shutdown);
    }
}

fn to_wide_null(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(core::iter::once(0)).collect()
}

fn read_raw_data() -> Option<Vec<u8>> {
    let subkey = to_wide_null(NIGHT_LIGHT_SUBKEY);
    let val_name = to_wide_null(VALUE_NAME);
    unsafe {
        let mut hkey: HKEY = null_mut();
        if RegOpenKeyExW(HKEY_CURRENT_USER, subkey.as_ptr(), 0, KEY_READ, &mut hkey) != ERROR_SUCCESS
        {
            return None;
        }
        let mut val_type: REG_VALUE_TYPE = 0;
        let mut cb_data: u32 = 0;
        let err = RegQueryValueExW(
            hkey,
            val_name.as_ptr(),
            null(),
            &mut val_type,
            null_mut(),
            &mut cb_data,
        );
        let out = if err == ERROR_SUCCESS && val_type == REG_BINARY && cb_data >= 25 {
            let mut buf = vec![0u8; cb_data as usize];
            let err2 = RegQueryValueExW(
                hkey,
                val_name.as_ptr(),
                null(),
                &mut val_type,
                buf.as_mut_ptr(),
                &mut cb_data,
            );
            if err2 == ERROR_SUCCESS {
                buf.truncate(cb_data as usize);
                Some(buf)
            } else {
                None
            }
        } else {
            None
        };
        RegCloseKey(hkey);
        out
    }
}

fn write_raw_data(data: &[u8]) -> bool {
    let subkey = to_wide_null(NIGHT_LIGHT_SUBKEY);
    let val_name = to_wide_null(VALUE_NAME);
    unsafe {
        let mut hkey: HKEY = null_mut();
        if RegOpenKeyExW(
            HKEY_CURRENT_USER,
            subkey.as_ptr(),
            0,
            KEY_SET_VALUE,
            &mut hkey,
        ) != ERROR_SUCCESS
        {
            return false;
        }
        let err = RegSetValueExW(
            hkey,
            val_name.as_ptr(),
            0,
            REG_BINARY,
            data.as_ptr(),
            (data.len() * size_of::<u8>()) as u32,
        );
        RegCloseKey(hkey);
        err == ERROR_SUCCESS
    }
}

/// Parses the Windows 11 CloudStore Night Light binary marker.
/// ON state has `data[18] == 0x15` and `[0x10, 0x00]` at `data[23..25]`.
fn parse_is_on(data: &[u8]) -> Option<bool> {
    if data.len() < 25 {
        return None;
    }
    let has_active_marker = data[23] == 0x10 && data[24] == 0x00;
    Some(has_active_marker && data[18] == 0x15)
}

/// Increments the 7-bit CloudStore timestamp varint bytes at `data[10..15]` while preserving
/// continuation bits (`0x80`) so Windows 11 immediately applies the updated Night Light state.
fn bump_timestamp(data: &mut [u8]) {
    if data.len() < 15 {
        return;
    }
    for byte in &mut data[10..15] {
        if (*byte & 0x7F) < 0x7F {
            *byte = byte.wrapping_add(1);
            return;
        } else {
            // Reset low 7 bits to 0 and carry into next byte while keeping continuation bit.
            *byte &= 0x80;
        }
    }
}

fn build_toggled_data(orig: &[u8], target_on: bool) -> Option<Vec<u8>> {
    if orig.len() < 25 {
        return None;
    }
    let cur_on = parse_is_on(orig)?;
    if cur_on == target_on {
        return Some(orig.to_vec());
    }
    let mut next = Vec::with_capacity(orig.len() + 2);
    if target_on {
        next.extend_from_slice(&orig[..23]);
        next[18] = 0x15;
        next.push(0x10);
        next.push(0x00);
        next.extend_from_slice(&orig[23..]);
    } else {
        if orig.len() < 27 || orig[23] != 0x10 || orig[24] != 0x00 {
            return None;
        }
        next.extend_from_slice(&orig[..23]);
        next[18] = 0x13;
        next.extend_from_slice(&orig[25..]);
    }
    bump_timestamp(&mut next);
    Some(next)
}

fn read_state() -> NightLightState {
    match read_raw_data().and_then(|d| parse_is_on(&d)) {
        Some(is_on) => NightLightState {
            is_on,
            available: true,
        },
        None => NightLightState {
            is_on: false,
            available: false,
        },
    }
}

fn worker_loop<F>(rx: Receiver<Cmd>, on_state: F)
where
    F: Fn(NightLightState) + Send + Sync + 'static,
{
    on_state(read_state());

    while let Ok(cmd) = rx.recv() {
        match cmd {
            Cmd::Shutdown => break,
            Cmd::Refresh => {
                on_state(read_state());
            }
            Cmd::Toggle => {
                let Some(raw) = read_raw_data() else {
                    on_state(NightLightState {
                        is_on: false,
                        available: false,
                    });
                    crate::win32::open_ms_settings("ms-settings:nightlight");
                    continue;
                };
                let Some(cur_on) = parse_is_on(&raw) else {
                    on_state(NightLightState {
                        is_on: false,
                        available: false,
                    });
                    crate::win32::open_ms_settings("ms-settings:nightlight");
                    continue;
                };
                let target_on = !cur_on;
                if let Some(updated) = build_toggled_data(&raw, target_on) {
                    if write_raw_data(&updated) {
                        on_state(NightLightState {
                            is_on: target_on,
                            available: true,
                        });
                        // Re-read cleanly to stay synced with Windows Quick Settings
                        thread::sleep(std::time::Duration::from_millis(120));
                        on_state(read_state());
                    } else {
                        crate::win32::open_ms_settings("ms-settings:nightlight");
                        on_state(read_state());
                    }
                } else {
                    crate::win32::open_ms_settings("ms-settings:nightlight");
                    on_state(read_state());
                }
            }
        }
    }
}

pub fn spawn_night_light_backend<F>(on_state: F) -> NightLightHandle
where
    F: Fn(NightLightState) + Send + Sync + 'static,
{
    let (tx, rx) = mpsc::channel::<Cmd>();
    let _ = thread::Builder::new()
        .name("taskpill-nightlight".into())
        .spawn(move || {
            worker_loop(rx, on_state);
        });
    NightLightHandle { tx }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE_OFF: [u8; 41] = [
        0x43, 0x42, 0x01, 0x00, 0x0A, 0x02, 0x01, 0x00, 0x2A, 0x06, 0xEE, 0xC2, 0xBA, 0xD5, 0x06,
        0x2A, 0x2B, 0x0E, 0x13, 0x43, 0x42, 0x01, 0x00, 0xD0, 0x0A, 0x02, 0xC6, 0x14, 0xE2, 0xF7,
        0xE2, 0xBE, 0xE5, 0x88, 0xD2, 0xEE, 0x01, 0x00, 0x00, 0x00, 0x00,
    ];

    #[test]
    fn toggle_roundtrip_matches_win11_format() {
        assert_eq!(parse_is_on(&SAMPLE_OFF), Some(false));

        let on_buf = build_toggled_data(&SAMPLE_OFF, true).expect("turn on");
        assert_eq!(on_buf.len(), 43);
        assert_eq!(on_buf[18], 0x15);
        assert_eq!(&on_buf[23..25], &[0x10, 0x00]);
        assert_eq!(&on_buf[25..], &SAMPLE_OFF[23..]);
        assert_eq!(parse_is_on(&on_buf), Some(true));
        assert_ne!(&on_buf[10..15], &SAMPLE_OFF[10..15]);

        let off_buf = build_toggled_data(&on_buf, false).expect("turn off");
        assert_eq!(off_buf.len(), 41);
        assert_eq!(off_buf[18], 0x13);
        assert_eq!(&off_buf[23..], &SAMPLE_OFF[23..]);
        assert_eq!(parse_is_on(&off_buf), Some(false));
    }
}
