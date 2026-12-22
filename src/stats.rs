use core::ffi::c_void;
use core::mem::size_of;
use core::ptr::{null, null_mut};
use std::collections::VecDeque;
use std::time::Instant;

use windows::Win32::NetworkManagement::IpHelper::{FreeMibTable, GetIfTable2, MIB_IF_TABLE2};
use windows::Win32::NetworkManagement::Ndis::IfOperStatusUp;
use windows_sys::Win32::Foundation::{ERROR_SUCCESS, FILETIME, STATUS_SUCCESS};
use windows_sys::Win32::System::Performance::{
    PDH_CSTATUS_NEW_DATA, PDH_CSTATUS_VALID_DATA, PDH_FMT_COUNTERVALUE,
    PDH_FMT_COUNTERVALUE_ITEM_W, PDH_FMT_DOUBLE, PDH_HCOUNTER, PDH_HQUERY, PDH_MORE_DATA,
    PdhAddEnglishCounterW, PdhCloseQuery, PdhCollectQueryData, PdhGetFormattedCounterArrayW,
    PdhGetFormattedCounterValue, PdhOpenQueryW,
};
use windows_sys::Win32::System::Power::{
    CallNtPowerInformation, PROCESSOR_POWER_INFORMATION, ProcessorInformation,
};
use windows_sys::Win32::System::ProcessStatus::{
    GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS, PROCESS_MEMORY_COUNTERS_EX2,
};
use windows_sys::Win32::System::Registry::{HKEY_LOCAL_MACHINE, RRF_RT_REG_DWORD, RegGetValueW};
use windows_sys::Win32::System::SystemInformation::{
    GetSystemInfo, GlobalMemoryStatusEx, MEMORYSTATUSEX, SYSTEM_INFO,
};
use windows_sys::Win32::System::Threading::{GetCurrentProcess, GetSystemTimes};

const GIB_BYTES: f64 = (1024u64 * 1024 * 1024) as f64;
const MIB_BYTES: f64 = (1024u64 * 1024) as f64;
pub const HISTORY_BARS: usize = 16;

fn to_wide_z(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(core::iter::once(0)).collect()
}

fn filetime_to_u64(ft: FILETIME) -> u64 {
    ((ft.dwHighDateTime as u64) << 32) | (ft.dwLowDateTime as u64)
}

fn read_system_times() -> Option<(u64, u64, u64)> {
    let mut idle = FILETIME::default();
    let mut kernel = FILETIME::default();
    let mut user = FILETIME::default();
    let ok = unsafe { GetSystemTimes(&mut idle, &mut kernel, &mut user) };
    if ok != 0 {
        Some((
            filetime_to_u64(idle),
            filetime_to_u64(kernel),
            filetime_to_u64(user),
        ))
    } else {
        None
    }
}

fn logical_processor_count() -> usize {
    let mut info = SYSTEM_INFO::default();
    unsafe { GetSystemInfo(&mut info) };
    info.dwNumberOfProcessors.max(1) as usize
}

fn read_power_info(cpu_count: usize) -> Option<Vec<PROCESSOR_POWER_INFORMATION>> {
    let mut buf = vec![PROCESSOR_POWER_INFORMATION::default(); cpu_count.max(1)];
    let status = unsafe {
        CallNtPowerInformation(
            ProcessorInformation,
            null(),
            0,
            buf.as_mut_ptr().cast::<c_void>(),
            (buf.len() * size_of::<PROCESSOR_POWER_INFORMATION>()) as u32,
        )
    };
    if status == STATUS_SUCCESS {
        Some(buf)
    } else {
        None
    }
}

fn read_registry_base_mhz() -> Option<u32> {
    let subkey = to_wide_z(r"HARDWARE\DESCRIPTION\System\CentralProcessor\0");
    let value = to_wide_z("~MHz");
    let mut mhz: u32 = 0;
    let mut size: u32 = size_of::<u32>() as u32;
    let err = unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            subkey.as_ptr(),
            value.as_ptr(),
            RRF_RT_REG_DWORD,
            null_mut(),
            (&raw mut mhz).cast::<c_void>(),
            &raw mut size,
        )
    };
    if err == ERROR_SUCCESS && mhz > 0 {
        Some(mhz)
    } else {
        None
    }
}

/// Reads the CPU's nominal/base clock in MHz once at startup via
/// `CallNtPowerInformation(ProcessorInformation, ...)` with registry fallback.
fn detect_base_mhz(cpu_count: usize) -> u32 {
    if let Some(info) = read_power_info(cpu_count) {
        if let Some(max_mhz) = info.iter().map(|p| p.MaxMhz).find(|&m| m > 0) {
            return max_mhz;
        }
    }
    read_registry_base_mhz().unwrap_or(1000)
}

fn read_power_info_avg_ghz(cpu_count: usize, base_mhz: u32) -> f64 {
    if let Some(info) = read_power_info(cpu_count) {
        let mut sum: u64 = 0;
        let mut count: u64 = 0;
        for entry in &info {
            if entry.CurrentMhz > 0 {
                sum += entry.CurrentMhz as u64;
                count += 1;
            }
        }
        if count > 0 {
            return ((sum as f64) / (count as f64)) / 1000.0;
        }
    }
    (base_mhz as f64) / 1000.0
}

struct PdhCpuPerf {
    query: PDH_HQUERY,
    counter: PDH_HCOUNTER,
}

impl PdhCpuPerf {
    fn open() -> Option<Self> {
        let mut query: PDH_HQUERY = null_mut();
        let status = unsafe { PdhOpenQueryW(null(), 0, &mut query) };
        if status != ERROR_SUCCESS || query.is_null() {
            return None;
        }

        let path = to_wide_z(r"\Processor Information(_Total)\% Processor Performance");
        let mut counter: PDH_HCOUNTER = null_mut();
        let add_status = unsafe { PdhAddEnglishCounterW(query, path.as_ptr(), 0, &mut counter) };
        if add_status != ERROR_SUCCESS || counter.is_null() {
            unsafe { PdhCloseQuery(query) };
            return None;
        }

        Some(Self { query, counter })
    }

    fn collect_baseline(&self) -> bool {
        unsafe { PdhCollectQueryData(self.query) == ERROR_SUCCESS }
    }

    fn collect_perf_percent(&self) -> Option<f64> {
        if unsafe { PdhCollectQueryData(self.query) } != ERROR_SUCCESS {
            return None;
        }
        let mut value = PDH_FMT_COUNTERVALUE::default();
        let fmt_status = unsafe {
            PdhGetFormattedCounterValue(self.counter, PDH_FMT_DOUBLE, null_mut(), &mut value)
        };
        if fmt_status != ERROR_SUCCESS {
            return None;
        }
        if value.CStatus != PDH_CSTATUS_VALID_DATA && value.CStatus != PDH_CSTATUS_NEW_DATA {
            return None;
        }
        let pct = unsafe { value.Anonymous.doubleValue };
        if pct.is_finite() && pct > 0.0 {
            Some(pct)
        } else {
            None
        }
    }
}

impl Drop for PdhCpuPerf {
    fn drop(&mut self) {
        if !self.query.is_null() {
            unsafe { PdhCloseQuery(self.query) };
            self.query = null_mut();
            self.counter = null_mut();
        }
    }
}

struct PdhGpuUtil {
    query: PDH_HQUERY,
    counter: PDH_HCOUNTER,
    buf: Vec<u8>,
}

impl PdhGpuUtil {
    fn open() -> Option<Self> {
        let mut query: PDH_HQUERY = null_mut();
        let status = unsafe { PdhOpenQueryW(null(), 0, &mut query) };
        if status != ERROR_SUCCESS || query.is_null() {
            return None;
        }
        let path = to_wide_z(r"\GPU Engine(*engtype_3D)\Utilization Percentage");
        let mut counter: PDH_HCOUNTER = null_mut();
        let add_status = unsafe { PdhAddEnglishCounterW(query, path.as_ptr(), 0, &mut counter) };
        if add_status != ERROR_SUCCESS || counter.is_null() {
            unsafe { PdhCloseQuery(query) };
            return None;
        }
        Some(Self {
            query,
            counter,
            buf: Vec::with_capacity(4096),
        })
    }

    fn collect_baseline(&self) -> bool {
        unsafe { PdhCollectQueryData(self.query) == ERROR_SUCCESS }
    }

    fn collect_percent(&mut self) -> Option<f32> {
        if unsafe { PdhCollectQueryData(self.query) } != ERROR_SUCCESS {
            return None;
        }
        let mut buf_size: u32 = 0;
        let mut item_count: u32 = 0;
        let first = unsafe {
            PdhGetFormattedCounterArrayW(
                self.counter,
                PDH_FMT_DOUBLE,
                &mut buf_size,
                &mut item_count,
                null_mut(),
            )
        };
        if first != PDH_MORE_DATA && first != ERROR_SUCCESS {
            return None;
        }
        if buf_size == 0 || item_count == 0 {
            return Some(0.0);
        }
        // Cap allocation defensively in case of pathological engine instance counts
        let needed = (buf_size as usize).min(256 * 1024);
        if self.buf.len() < needed {
            self.buf.resize(needed, 0u8);
        }
        let mut actual_size = self.buf.len() as u32;
        let status = unsafe {
            PdhGetFormattedCounterArrayW(
                self.counter,
                PDH_FMT_DOUBLE,
                &mut actual_size,
                &mut item_count,
                self.buf.as_mut_ptr().cast::<PDH_FMT_COUNTERVALUE_ITEM_W>(),
            )
        };
        if status != ERROR_SUCCESS {
            return None;
        }
        let items = unsafe {
            core::slice::from_raw_parts(
                self.buf.as_ptr().cast::<PDH_FMT_COUNTERVALUE_ITEM_W>(),
                item_count as usize,
            )
        };
        let mut sum = 0.0_f64;
        let mut any_valid = false;
        for item in items {
            let cs = item.FmtValue.CStatus;
            if cs == PDH_CSTATUS_VALID_DATA || cs == PDH_CSTATUS_NEW_DATA {
                let v = unsafe { item.FmtValue.Anonymous.doubleValue };
                if v.is_finite() && v >= 0.0 {
                    sum += v;
                    any_valid = true;
                }
            }
        }
        if any_valid {
            Some(sum.clamp(0.0, 100.0) as f32)
        } else {
            None
        }
    }
}

impl Drop for PdhGpuUtil {
    fn drop(&mut self) {
        if !self.query.is_null() {
            unsafe { PdhCloseQuery(self.query) };
            self.query = null_mut();
            self.counter = null_mut();
        }
    }
}

const IF_TYPE_SOFTWARE_LOOPBACK: u32 = 24;
const IF_TYPE_TUNNEL: u32 = 131;
const MIB_IF_FLAG_HARDWARE: u8 = 0x01;
const MIB_IF_FLAG_FILTER: u8 = 0x02;

/// Sums `(in_octets, out_octets)` across active non-loopback, non-tunnel, non-filter
/// hardware network adapters using Win32 `GetIfTable2`.
fn read_net_octets() -> Option<(u64, u64)> {
    let mut table_ptr: *mut MIB_IF_TABLE2 = null_mut();
    let err = unsafe { GetIfTable2(&mut table_ptr) };
    if err.0 != 0 || table_ptr.is_null() {
        return None;
    }

    let (mut total_in, mut total_out) = (0u64, 0u64);
    unsafe {
        let count = (*table_ptr).NumEntries as usize;
        let rows = core::slice::from_raw_parts((*table_ptr).Table.as_ptr(), count);
        for row in rows {
            if row.Type == IF_TYPE_SOFTWARE_LOOPBACK || row.Type == IF_TYPE_TUNNEL {
                continue;
            }
            if row.OperStatus != IfOperStatusUp {
                continue;
            }
            let flags = row.InterfaceAndOperStatusFlags._bitfield;
            if (flags & MIB_IF_FLAG_FILTER) != 0 {
                continue;
            }
            // Prefer real hardware NICs to avoid double-counting virtual miniport wrappers
            if (flags & MIB_IF_FLAG_HARDWARE) == 0 {
                continue;
            }
            total_in = total_in.saturating_add(row.InOctets);
            total_out = total_out.saturating_add(row.OutOctets);
        }
        FreeMibTable(table_ptr.cast::<c_void>());
    }
    Some((total_in, total_out))
}

fn format_net_speed(bytes_per_sec: f64) -> String {
    if !bytes_per_sec.is_finite() || bytes_per_sec < 1.0 {
        return "0 B/s".to_string();
    }
    if bytes_per_sec < 1024.0 {
        format!("{:.0} B/s", bytes_per_sec)
    } else if bytes_per_sec < 1024.0 * 1024.0 {
        let kb = bytes_per_sec / 1024.0;
        if kb < 100.0 {
            format!("{kb:.1} KB/s")
        } else {
            format!("{kb:.0} KB/s")
        }
    } else {
        let mb = bytes_per_sec / (1024.0 * 1024.0);
        format!("{mb:.1} MB/s")
    }
}

struct MemorySample {
    percent: u32,
    ratio: f32,
    detail: String,
}

fn read_memory_status() -> Option<MemorySample> {
    let mut mem = MEMORYSTATUSEX {
        dwLength: size_of::<MEMORYSTATUSEX>() as u32,
        ..Default::default()
    };
    let ok = unsafe { GlobalMemoryStatusEx(&mut mem) };
    if ok == 0 {
        return None;
    }

    let percent = mem.dwMemoryLoad.min(100);
    let total_bytes = mem.ullTotalPhys;
    let used_bytes = total_bytes.saturating_sub(mem.ullAvailPhys);
    let used_gb = (used_bytes as f64) / GIB_BYTES;
    let total_gb = (total_bytes as f64) / GIB_BYTES;
    let ratio = (percent as f32) / 100.0;

    Some(MemorySample {
        percent,
        ratio,
        detail: format!("{used_gb:.1} / {total_gb:.1} GB"),
    })
}

/// Reads the notch process's Active Private Working Set (`PrivateWorkingSetSize`)
/// via `GetProcessMemoryInfo` (`PROCESS_MEMORY_COUNTERS_EX2`) so "Notch RAM" matches
/// Windows Task Manager's Memory column (falling back to `WorkingSetSize` if needed).
fn read_process_private_mb() -> Option<u64> {
    let mut pmc2 = PROCESS_MEMORY_COUNTERS_EX2 {
        cb: size_of::<PROCESS_MEMORY_COUNTERS_EX2>() as u32,
        ..Default::default()
    };
    let ok = unsafe {
        GetProcessMemoryInfo(
            GetCurrentProcess(),
            (&raw mut pmc2).cast::<PROCESS_MEMORY_COUNTERS>(),
            size_of::<PROCESS_MEMORY_COUNTERS_EX2>() as u32,
        )
    };
    if ok != 0 {
        let bytes = if pmc2.PrivateWorkingSetSize > 0 {
            pmc2.PrivateWorkingSetSize
        } else {
            pmc2.WorkingSetSize
        };
        return Some(((bytes as f64) / MIB_BYTES).round() as u64);
    }

    let mut pmc = PROCESS_MEMORY_COUNTERS {
        cb: size_of::<PROCESS_MEMORY_COUNTERS>() as u32,
        ..Default::default()
    };
    let fallback_ok = unsafe {
        GetProcessMemoryInfo(
            GetCurrentProcess(),
            &raw mut pmc,
            size_of::<PROCESS_MEMORY_COUNTERS>() as u32,
        )
    };
    if fallback_ok != 0 {
        Some(((pmc.WorkingSetSize as f64) / MIB_BYTES).round() as u64)
    } else {
        None
    }
}

fn push_sample(history: &mut VecDeque<f32>, ratio: f32) {
    let clamped = ratio.clamp(0.0, 1.0);
    if history.is_empty() {
        for _ in 0..HISTORY_BARS {
            history.push_back(clamped);
        }
    } else {
        if history.len() >= HISTORY_BARS {
            history.pop_front();
        }
        history.push_back(clamped);
    }
}

fn history_to_array(history: &VecDeque<f32>) -> [f32; HISTORY_BARS] {
    let mut out = [0.0_f32; HISTORY_BARS];
    let offset = HISTORY_BARS.saturating_sub(history.len());
    for (i, &val) in history.iter().take(HISTORY_BARS).enumerate() {
        out[offset + i] = val;
    }
    out
}

pub struct StatsSnapshot {
    pub cpu_percent: Option<String>,
    pub cpu_ratio: Option<f32>,
    pub cpu_freq: Option<String>,
    pub gpu_label: String,
    pub gpu_value: String,
    pub gpu_ratio: f32,
    pub mem_percent: String,
    pub mem_ratio: f32,
    pub mem_detail: String,
    pub notch_ram: String,
    pub net_down_str: String,
    pub net_up_str: String,
    pub cpu_bars: Option<[f32; HISTORY_BARS]>,
    pub mem_bars: [f32; HISTORY_BARS],
}

pub struct StatsCollector {
    cpu_count: usize,
    base_mhz: u32,
    pdh: Option<PdhCpuPerf>,
    gpu_pdh: Option<PdhGpuUtil>,
    pdh_init_attempted: bool,
    prev_times: Option<(u64, u64, u64)>,
    prev_net: Option<(Instant, u64, u64)>,
    has_live_freq: bool,
    cpu_history: VecDeque<f32>,
    mem_history: VecDeque<f32>,
}

impl StatsCollector {
    pub fn new() -> Self {
        let cpu_count = logical_processor_count();
        let base_mhz = detect_base_mhz(cpu_count);
        Self {
            cpu_count,
            base_mhz,
            pdh: None,
            gpu_pdh: None,
            pdh_init_attempted: false,
            prev_times: None,
            prev_net: None,
            has_live_freq: false,
            cpu_history: VecDeque::with_capacity(HISTORY_BARS),
            mem_history: VecDeque::with_capacity(HISTORY_BARS),
        }
    }

    fn ensure_pdh(&mut self) {
        if !self.pdh_init_attempted {
            self.pdh_init_attempted = true;
            self.pdh = PdhCpuPerf::open();
            self.gpu_pdh = PdhGpuUtil::open();
        }
    }

    /// Takes an immediate baseline sample (`GetSystemTimes` + first `PdhCollectQueryData` + `GetIfTable2`)
    /// and reads live RAM + private working set right away so the Memory card updates
    /// instantaneously when opening or switching to the Stats or Widgets tab.
    pub fn sample_baseline(&mut self) -> StatsSnapshot {
        self.ensure_pdh();
        self.prev_times = read_system_times();
        if let Some(pdh) = &self.pdh {
            let _ = pdh.collect_baseline();
        }
        if let Some(gpu) = &self.gpu_pdh {
            let _ = gpu.collect_baseline();
        }
        if let Some((rx, tx)) = read_net_octets() {
            self.prev_net = Some((Instant::now(), rx, tx));
        }

        let mem = read_memory_status().unwrap_or(MemorySample {
            percent: 0,
            ratio: 0.0,
            detail: "0.0 / 0.0 GB".to_string(),
        });
        push_sample(&mut self.mem_history, mem.ratio);

        let notch_ram = match read_process_private_mb() {
            Some(mb) => format!("Notch RAM: {mb} MB"),
            None => "Notch RAM: -- MB".to_string(),
        };

        let fallback_ghz = read_power_info_avg_ghz(self.cpu_count, self.base_mhz);
        let cpu_freq = if !self.has_live_freq {
            Some(format!("{fallback_ghz:.2} GHz"))
        } else {
            None
        };

        let (gpu_label, gpu_value, gpu_ratio) = if self.gpu_pdh.is_some() {
            ("GPU".to_string(), "--%".to_string(), 0.0)
        } else {
            (
                "CLK".to_string(),
                format!("{fallback_ghz:.2} GHz"),
                ((fallback_ghz / 5.0) as f32).clamp(0.0, 1.0),
            )
        };

        StatsSnapshot {
            cpu_percent: None,
            cpu_ratio: None,
            cpu_freq,
            gpu_label,
            gpu_value,
            gpu_ratio,
            mem_percent: format!("{}%", mem.percent),
            mem_ratio: mem.ratio,
            mem_detail: mem.detail,
            notch_ram,
            net_down_str: "0 B/s".to_string(),
            net_up_str: "0 B/s".to_string(),
            cpu_bars: None,
            mem_bars: history_to_array(&self.mem_history),
        }
    }

    /// Collects a live CPU %, boosted GHz, GPU % (or CLK fallback), RAM, Notch RAM, and Network speeds.
    pub fn sample_live(&mut self) -> StatsSnapshot {
        self.ensure_pdh();

        // 1. Live CPU % via GetSystemTimes delta
        let cur_times = read_system_times();
        let cpu_pct = match (self.prev_times, cur_times) {
            (Some((pi, pk, pu)), Some((ci, ck, cu))) => {
                let idle_delta = ci.saturating_sub(pi);
                let kernel_delta = ck.saturating_sub(pk);
                let user_delta = cu.saturating_sub(pu);
                let total = kernel_delta.saturating_add(user_delta);
                if total > 0 {
                    let busy = total.saturating_sub(idle_delta);
                    ((busy as f64 / total as f64) * 100.0).clamp(0.0, 100.0) as f32
                } else {
                    0.0
                }
            }
            _ => 0.0,
        };
        if cur_times.is_some() {
            self.prev_times = cur_times;
        }

        let cpu_ratio = (cpu_pct / 100.0).clamp(0.0, 1.0);
        push_sample(&mut self.cpu_history, cpu_ratio);

        // 2. Live Boosted CPU Frequency (GHz) via PDH % Processor Performance,
        //    falling back gracefully to CallNtPowerInformation CurrentMhz.
        let live_ghz = self
            .pdh
            .as_ref()
            .and_then(|pdh| pdh.collect_perf_percent())
            .map(|perf_pct| ((self.base_mhz as f64) * (perf_pct / 100.0)) / 1000.0)
            .filter(|ghz| ghz.is_finite() && *ghz > 0.05)
            .unwrap_or_else(|| read_power_info_avg_ghz(self.cpu_count, self.base_mhz));
        self.has_live_freq = true;

        // 3. Live GPU 3D engine utilization % via PDH (graceful CLK GHz fallback)
        let (gpu_label, gpu_value, gpu_ratio) = match self.gpu_pdh.as_mut().and_then(|g| g.collect_percent()) {
            Some(pct) => (
                "GPU".to_string(),
                format!("{}%", pct.round() as u32),
                (pct / 100.0).clamp(0.0, 1.0),
            ),
            None => (
                "CLK".to_string(),
                format!("{live_ghz:.2} GHz"),
                ((live_ghz / 5.0) as f32).clamp(0.0, 1.0),
            ),
        };

        // 4. Live Network Download / Upload speed via GetIfTable2 delta
        let now = Instant::now();
        let (net_down_str, net_up_str) = match (self.prev_net, read_net_octets()) {
            (Some((prev_at, prev_in, prev_out)), Some((cur_in, cur_out))) => {
                let dt = now.duration_since(prev_at).as_secs_f64();
                self.prev_net = Some((now, cur_in, cur_out));
                if dt > 0.05 {
                    let down_bps = (cur_in.saturating_sub(prev_in) as f64) / dt;
                    let up_bps = (cur_out.saturating_sub(prev_out) as f64) / dt;
                    (format_net_speed(down_bps), format_net_speed(up_bps))
                } else {
                    ("0 B/s".to_string(), "0 B/s".to_string())
                }
            }
            (_, Some((cur_in, cur_out))) => {
                self.prev_net = Some((now, cur_in, cur_out));
                ("0 B/s".to_string(), "0 B/s".to_string())
            }
            _ => ("-- B/s".to_string(), "-- B/s".to_string()),
        };

        // 5. Live RAM usage
        let mem = read_memory_status().unwrap_or(MemorySample {
            percent: 0,
            ratio: 0.0,
            detail: "0.0 / 0.0 GB".to_string(),
        });
        push_sample(&mut self.mem_history, mem.ratio);

        let notch_ram = match read_process_private_mb() {
            Some(mb) => format!("Notch RAM: {mb} MB"),
            None => "Notch RAM: -- MB".to_string(),
        };

        StatsSnapshot {
            cpu_percent: Some(format!("{}%", cpu_pct.round() as u32)),
            cpu_ratio: Some(cpu_ratio),
            cpu_freq: Some(format!("{live_ghz:.2} GHz")),
            gpu_label,
            gpu_value,
            gpu_ratio,
            mem_percent: format!("{}%", mem.percent),
            mem_ratio: mem.ratio,
            mem_detail: mem.detail,
            notch_ram,
            net_down_str,
            net_up_str,
            cpu_bars: Some(history_to_array(&self.cpu_history)),
            mem_bars: history_to_array(&self.mem_history),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::thread;
    use std::time::Duration;

    #[test]
    fn telemetry_baseline_and_live_delta_succeed() {
        let mut collector = StatsCollector::new();
        assert!(collector.base_mhz > 0);

        let base = collector.sample_baseline();
        assert!(base.cpu_percent.is_none());
        assert!(base.mem_percent.ends_with('%'));
        assert!((0.0..=1.0).contains(&base.mem_ratio));
        assert!(base.mem_detail.ends_with(" GB"));
        assert!(base.notch_ram.starts_with("Notch RAM: "));
        assert!(base.mem_bars.iter().all(|&v| (0.0..=1.0).contains(&v)));

        thread::sleep(Duration::from_millis(260));
        let live = collector.sample_live();
        let cpu_str = live.cpu_percent.expect("live cpu percent");
        let cpu_val: u32 = cpu_str.trim_end_matches('%').parse().expect("numeric cpu %");
        assert!(cpu_val <= 100);

        let freq_str = live.cpu_freq.expect("live cpu freq");
        let ghz_val: f64 = freq_str
            .trim_end_matches(" GHz")
            .parse()
            .expect("numeric GHz");
        assert!(ghz_val > 0.1 && ghz_val < 20.0, "unexpected GHz: {freq_str}");
        let cpu_bars = live.cpu_bars.expect("cpu bars");
        assert!(cpu_bars.iter().all(|&v| (0.0..=1.0).contains(&v)));
    }
}
