//! System-wide performance sampler for the Performance tab (v1.2 increment).
//!
//! Never-wait discipline: every call here is cheap and synchronous — GetSystemTimes and
//! GlobalMemoryStatusEx are pure user-mode reads, PDH collects formatted counters from an
//! already-open query, GetIfTable2 walks a freshly allocated table. The 1 Hz tick task owns
//! this sampler off the UI thread; only `PerfSample` crosses to the UI.

use std::time::Instant;
use windows::core::{HSTRING, PCWSTR};
use windows::Win32::Foundation::{ERROR_SUCCESS, FILETIME};
use windows::Win32::System::Registry::{
    HKEY, HKEY_LOCAL_MACHINE, KEY_READ, RegCloseKey, RegOpenKeyExW, RegQueryValueExW,
};
use windows::Win32::NetworkManagement::IpHelper::{FreeMibTable, GetIfTable2, MIB_IF_TABLE2};
use windows::Win32::System::Performance::{
    PdhAddEnglishCounterW, PdhCloseQuery, PdhCollectQueryData, PdhGetFormattedCounterArrayW,
    PdhGetFormattedCounterValue, PdhOpenQueryW, PDH_FMT_COUNTERVALUE, PDH_FMT_COUNTERVALUE_ITEM_W,
    PDH_FMT_DOUBLE, PDH_HCOUNTER, PDH_HQUERY,
};
use windows::Win32::System::SystemInformation::{
    GetSystemInfo, GlobalMemoryStatusEx, MEMORYSTATUSEX, SYSTEM_INFO,
};
use windows::Win32::System::Threading::GetSystemTimes;

/// One snapshot of system-wide usage. Rates are per-second deltas since the previous sample.
#[derive(Clone, Debug, Default)]
pub struct PerfSample {
    /// CPU busy percent of total capacity (0–100).
    pub cpu_pct: f32,
    /// Physical memory in use / installed, MB (decimal 1e6).
    pub mem_used_mb: f64,
    pub mem_total_mb: f64,
    /// Physically available memory, MB.
    pub mem_avail_mb: f64,
    /// Commit charge / commit limit, MB (page-file backed; TM's "Committed" row).
    pub commit_used_mb: f64,
    pub commit_limit_mb: f64,
    /// Disk active time percent (PDH "% Disk Time", 0–100).
    pub disk_pct: f32,
    /// Disk read / write throughput, MB/s.
    pub disk_read_mbs: f64,
    pub disk_write_mbs: f64,
    /// Network receive / transmit, Mb/s (bits — the user-facing "Mb/s" convention).
    pub net_rx_mbps: f64,
    pub net_tx_mbps: f64,
    /// Dedicated GPU memory in use across adapters, MB. None when GPU counters are absent.
    pub gpu_mem_used_mb: Option<f64>,
    /// Per-logical-core CPU busy percent (suggestion 6). Index = core id; empty when the
    /// Processor counters could not be added.
    pub per_core_cpu: Vec<f32>,
}

fn ft_ticks(ft: &FILETIME) -> u64 {
    ((ft.dwHighDateTime as u64) << 32) | ft.dwLowDateTime as u64
}

/// Sum in/out octets across all physical interfaces (loopback excluded; zero-traffic virtual
/// adapters are harmless to the sum).
fn net_octets() -> (u64, u64) {
    // SAFETY: GetIfTable2 allocates the table; we only read rows and free once.
    unsafe {
        let mut table: *mut MIB_IF_TABLE2 = std::ptr::null_mut();
        if GetIfTable2(&mut table).0 != 0 || table.is_null() {
            return (0, 0);
        }
        let t = &*table;
        let rows = std::slice::from_raw_parts(t.Table.as_ptr(), t.NumEntries as usize);
        let mut rx = 0u64;
        let mut tx = 0u64;
        for row in rows {
            if row.Type == 24 {
                continue; // IF_TYPE_SOFTWARE_LOOPBACK
            }
            rx += row.InOctets;
            tx += row.OutOctets;
        }
        FreeMibTable(table as *const std::ffi::c_void);
        (rx, tx)
    }
}

/// Read one PDH counter as a double; None when the call fails or the status is invalid.
/// SAFETY: `counter` must be a live handle from the same query.
unsafe fn pdh_double(counter: PDH_HCOUNTER) -> Option<f64> {
    let mut value = PDH_FMT_COUNTERVALUE::default();
    // SAFETY: counter is a live handle from the same query; value is a local out-param.
    if unsafe { PdhGetFormattedCounterValue(counter, PDH_FMT_DOUBLE, None, &mut value) } != 0 {
        return None;
    }
    if value.CStatus != 0 {
        return None;
    }
    Some(unsafe { value.Anonymous.doubleValue })
}

/// Sum a wildcard counter's per-instance values (bytes). Two-pass buffer sizing, standard PDH.
/// SAFETY: `counter` must be a live handle from the same query.
unsafe fn pdh_array_sum_bytes(counter: PDH_HCOUNTER) -> Option<u64> {
    let mut buf_len = 0u32;
    let mut count = 0u32;
    // First pass with no buffer: asks for the required size (ERROR_MORE_DATA = 234).
    // SAFETY: counter is live; buf_len/count are local out-params; None buffer is the sizing pass.
    let status = unsafe { PdhGetFormattedCounterArrayW(counter, PDH_FMT_DOUBLE, &mut buf_len, &mut count, None) };
    if status != 234 || buf_len == 0 || count == 0 {
        return None;
    }
    let mut items = vec![PDH_FMT_COUNTERVALUE_ITEM_W::default(); count as usize];
    // SAFETY: counter is live; items buffer matches the size PDH just reported.
    let status2 = unsafe {
        PdhGetFormattedCounterArrayW(
            counter,
            PDH_FMT_DOUBLE,
            &mut buf_len,
            &mut count,
            Some(items.as_mut_ptr()),
        )
    };
    if status2 != 0 {
        return None;
    }
    let mut sum = 0u64;
    for item in items.iter().take(count as usize) {
        if item.FmtValue.CStatus == 0 {
            // SAFETY: union read is valid — CStatus == 0 means the double variant holds the value.
            sum += unsafe { item.FmtValue.Anonymous.doubleValue } as u64;
        }
    }
    Some(sum)
}

pub struct PerfSampler {
    query: PDH_HQUERY,
    /// One "\Processor(i)\% Processor Time" counter per logical core (suggestion 6).
    per_core: Vec<PDH_HCOUNTER>,
    c_disk_pct: PDH_HCOUNTER,
    c_disk_read: PDH_HCOUNTER,
    c_disk_write: PDH_HCOUNTER,
    c_gpu_mem: PDH_HCOUNTER,
    gpu_ok: bool,
    last_idle: u64,
    last_total: u64,
    last_rx: u64,
    last_tx: u64,
    last_net: Instant,
}

impl PerfSampler {
    /// Open the PDH query and prime every delta baseline. None when PDH itself is unavailable
    /// (CPU/RAM/net would still work, but the disk panels need it — keep it simple: no sampler).
    pub fn new() -> Option<Self> {
        // SAFETY: all handles are owned by this struct and closed in Drop; buffers are local.
        unsafe {
            let mut query = PDH_HQUERY::default();
            if PdhOpenQueryW(PCWSTR::default(), 0, &mut query) != 0 {
                return None;
            }
            let add = |path: &str| -> Option<PDH_HCOUNTER> {
                let mut counter = PDH_HCOUNTER::default();
                let h = HSTRING::from(path);
                if PdhAddEnglishCounterW(query, &h, 0, &mut counter) != 0 {
                    return None;
                }
                Some(counter)
            };
            let c_disk_pct = add("\\PhysicalDisk(_Total)\\% Disk Time")?;
            let c_disk_read = add("\\PhysicalDisk(_Total)\\Disk Read Bytes/sec")?;
            let c_disk_write = add("\\PhysicalDisk(_Total)\\Disk Write Bytes/sec")?;
            // GPU: wildcard over per-adapter "Local Usage"; absence is non-fatal.
            let mut gpu_mem = PDH_HCOUNTER::default();
            let gh = HSTRING::from("\\GPU Local Adapter Memory(*)\\Local Usage");
            let gpu_ok = PdhAddEnglishCounterW(query, &gh, 0, &mut gpu_mem) == 0;

            // Per-core CPU (suggestion 6): one counter per logical processor, capped at 64.
            let mut si = std::mem::zeroed::<SYSTEM_INFO>();
            GetSystemInfo(&mut si);
            let ncores = (si.dwNumberOfProcessors as usize).clamp(1, 64);
            let mut per_core = Vec::with_capacity(ncores);
            for i in 0..ncores {
                if let Some(c) = add(&format!("\\Processor({})\\% Processor Time", i)) {
                    per_core.push(c);
                }
            }

            // Prime CPU + network baselines so the first sample() has a delta.
            let mut idle = std::mem::zeroed::<FILETIME>();
            let mut kernel = std::mem::zeroed::<FILETIME>();
            let mut user = std::mem::zeroed::<FILETIME>();
            let _ = GetSystemTimes(Some(&mut idle), Some(&mut kernel), Some(&mut user));
            let (last_rx, last_tx) = net_octets();

            Some(Self {
                query,
                per_core,
                c_disk_pct,
                c_disk_read,
                c_disk_write,
                c_gpu_mem: gpu_mem,
                gpu_ok,
                last_idle: ft_ticks(&idle),
                last_total: ft_ticks(&kernel) + ft_ticks(&user),
                last_rx,
                last_tx,
                last_net: Instant::now(),
            })
        }
    }

    /// Collect one sample. Call at ~1 Hz from the tick task; never blocks meaningfully.
    pub fn sample(&mut self) -> PerfSample {
        let mut s = PerfSample::default();
        // SAFETY: PDH handles owned by this struct; buffers local; union reads guarded by CStatus.
        unsafe {
            // CPU: busy = total - idle, normalized to capacity.
            let mut idle = std::mem::zeroed::<FILETIME>();
            let mut kernel = std::mem::zeroed::<FILETIME>();
            let mut user = std::mem::zeroed::<FILETIME>();
            if GetSystemTimes(Some(&mut idle), Some(&mut kernel), Some(&mut user)).is_ok() {
                let idle_t = ft_ticks(&idle);
                let total_t = ft_ticks(&kernel) + ft_ticks(&user);
                let d_idle = idle_t.saturating_sub(self.last_idle);
                let d_total = total_t.saturating_sub(self.last_total);
                if d_total > 0 {
                    s.cpu_pct = ((1.0 - d_idle as f64 / d_total as f64).clamp(0.0, 1.0) * 100.0) as f32;
                }
                self.last_idle = idle_t;
                self.last_total = total_t;
            }

            // RAM: installed minus available.
            let mut mem = MEMORYSTATUSEX::default();
            mem.dwLength = std::mem::size_of::<MEMORYSTATUSEX>() as u32;
            if GlobalMemoryStatusEx(&mut mem).is_ok() {
                s.mem_total_mb = mem.ullTotalPhys as f64 / 1e6;
                s.mem_used_mb = (mem.ullTotalPhys - mem.ullAvailPhys) as f64 / 1e6;
                s.mem_avail_mb = mem.ullAvailPhys as f64 / 1e6;
                // Commit charge ≈ total page file − available page file; limit = total page file.
                s.commit_used_mb = (mem.ullTotalPageFile - mem.ullAvailPageFile) as f64 / 1e6;
                s.commit_limit_mb = mem.ullTotalPageFile as f64 / 1e6;
            }

            // PDH: collect once, then read formatted doubles.
            let _ = PdhCollectQueryData(self.query);
            s.per_core_cpu = self.per_core.iter()
                .map(|c| pdh_double(*c).unwrap_or(0.0).clamp(0.0, 100.0) as f32)
                .collect();
            s.disk_pct = pdh_double(self.c_disk_pct).unwrap_or(0.0) as f32;
            s.disk_read_mbs = pdh_double(self.c_disk_read).unwrap_or(0.0) / 1e6;
            s.disk_write_mbs = pdh_double(self.c_disk_write).unwrap_or(0.0) / 1e6;

            // GPU memory: wildcard array, summed across adapters.
            if self.gpu_ok {
                if let Some(bytes) = pdh_array_sum_bytes(self.c_gpu_mem) {
                    s.gpu_mem_used_mb = Some(bytes as f64 / 1e6);
                }
            }
        }

        // Network: octet deltas over elapsed time.
        let (rx, tx) = net_octets();
        let now = Instant::now();
        let secs = now.duration_since(self.last_net).as_secs_f64();
        if secs > 0.0 {
            s.net_rx_mbps = rx.saturating_sub(self.last_rx) as f64 * 8.0 / secs / 1e6;
            s.net_tx_mbps = tx.saturating_sub(self.last_tx) as f64 * 8.0 / secs / 1e6;
        }
        self.last_rx = rx;
        self.last_tx = tx;
        self.last_net = now;
        s
    }
}

impl Drop for PerfSampler {
    fn drop(&mut self) {
        // SAFETY: closing the query releases all its counters.
        unsafe {
            let _ = PdhCloseQuery(self.query);
        }
    }
}

/// Static-ish system identity for the Performance tab info panels — read once at startup,
/// never per tick. Everything here is a cheap user-mode read (registry / MIB table).
#[derive(Clone, Debug, Default)]
pub struct SysInfo {
    pub cpu_name: String,
    pub cpu_mhz: u32,
    pub logical_procs: usize,
    /// Display names of installed graphics adapters (registry DriverDesc), best effort.
    pub gpu_names: Vec<String>,
    /// Descriptions of non-loopback network interfaces, best effort.
    pub net_adapters: Vec<String>,
}

/// Read one REG_SZ from the registry; None when absent or empty.
fn reg_string(root: HKEY, sub: &str, value: &str) -> Option<String> {
    // SAFETY: `key` is an owned out-param closed below; buffer is local and sized by us.
    unsafe {
        let mut key = HKEY::default();
        let sub_h = HSTRING::from(sub);
        if RegOpenKeyExW(root, &sub_h, None, KEY_READ, &mut key) != ERROR_SUCCESS {
            return None;
        }
        let mut buf = [0u16; 512];
        let mut len = (buf.len() * 2) as u32;
        let vh = HSTRING::from(value);
        let res = RegQueryValueExW(
            key, &vh, None, None,
            Some(buf.as_mut_ptr() as *mut u8), Some(&mut len),
        );
        let _ = RegCloseKey(key);
        if res != ERROR_SUCCESS {
            return None;
        }
        let n = (len as usize / 2).min(buf.len());
        let s = String::from_utf16_lossy(&buf[..n]).trim_matches('\0').trim().to_string();
        if s.is_empty() { None } else { Some(s) }
    }
}

/// One-shot identity probe: CPU name/speed, logical processor count, GPU + NIC names.
pub fn system_info() -> SysInfo {
    let mut info = SysInfo::default();
    info.cpu_name = reg_string(
        HKEY_LOCAL_MACHINE,
        r"HARDWARE\DESCRIPTION\System\CentralProcessor\0",
        "ProcessorNameString",
    ).unwrap_or_default();
    info.cpu_mhz = reg_string(
        HKEY_LOCAL_MACHINE,
        r"HARDWARE\DESCRIPTION\System\CentralProcessor\0",
        "~MHz",
    ).and_then(|s| s.trim().parse().ok()).unwrap_or(0);
    info.logical_procs = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(1);

    // GPU display names: display-class subkeys 0000..0005, DriverDesc when present.
    for i in 0..6 {
        let sub = format!(
            "SYSTEM\\CurrentControlSet\\Control\\Class\\{{4d36e968-e325-11ce-bfc1-08002be10318}}\\{:04}",
            i
        );
        if let Some(name) = reg_string(HKEY_LOCAL_MACHINE, &sub, "DriverDesc") {
            if !info.gpu_names.contains(&name) {
                info.gpu_names.push(name);
            }
        }
    }

    // NIC descriptions: non-loopback rows of a fresh MIB table (v2 has no FriendlyName;
    // Description is the device name, which is more informative anyway).
    // SAFETY: GetIfTable2 allocates; we only read rows and free once.
    unsafe {
        let mut table: *mut MIB_IF_TABLE2 = std::ptr::null_mut();
        if GetIfTable2(&mut table).0 == 0 && !table.is_null() {
            let t = &*table;
            let rows = std::slice::from_raw_parts(t.Table.as_ptr(), t.NumEntries as usize);
            for row in rows {
                if row.Type == 24 { continue; } // software loopback
                let name = String::from_utf16_lossy(&row.Description)
                    .trim_matches('\0').trim().to_string();
                if !name.is_empty() && !info.net_adapters.contains(&name) {
                    info.net_adapters.push(name);
                }
            }
            FreeMibTable(table as *const std::ffi::c_void);
        }
    }
    info
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Smoke: sampler opens, samples twice ~1.2 s apart, values stay in sane ranges.
    #[test]
    fn perf_smoke() {
        let mut sampler = match PerfSampler::new() {
            Some(s) => s,
            None => {
                println!("PDH unavailable on this host — skipping");
                return;
            }
        };
        let _ = sampler.sample(); // prime rate counters
        std::thread::sleep(std::time::Duration::from_millis(1200));
        let s = sampler.sample();
        println!(
            "cpu={:.1}% mem={:.0}/{:.0}MB disk={:.1}% r/w={:.2}/{:.2}MB/s net={:.2}/{:.2}Mb/s gpu_mem={:?}",
            s.cpu_pct, s.mem_used_mb, s.mem_total_mb, s.disk_pct,
            s.disk_read_mbs, s.disk_write_mbs, s.net_rx_mbps, s.net_tx_mbps, s.gpu_mem_used_mb
        );
        assert!(s.mem_total_mb > 0.0, "total RAM must be positive");
        assert!(s.mem_used_mb <= s.mem_total_mb + 1.0);
        assert!(s.cpu_pct >= 0.0 && s.cpu_pct <= 100.0);
        assert!(s.disk_pct >= 0.0 && s.disk_pct <= 100.0);
        assert!(s.net_rx_mbps >= 0.0 && s.net_tx_mbps >= 0.0);
    }
}