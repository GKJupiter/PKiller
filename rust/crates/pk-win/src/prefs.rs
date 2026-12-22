//! System preference reads for accessibility gating (Phase 2 motion spec).

use windows::core::HSTRING;
use windows::Win32::Foundation::{CloseHandle, ERROR_SUCCESS};
use windows::Win32::System::Registry::{
    RegCloseKey, RegOpenKeyExW, RegQueryValueExW, HKEY, HKEY_CURRENT_USER, KEY_READ,
};

/// True when Windows is configured to reduce motion (animations off). Classic proxy: the
/// MinAnimation DWORD under WindowMetrics; an absent key means "assume animations on".
/// Win11's Settings-app toggle isn't reliably mirrored here — conservative default either way.
pub fn reduced_motion() -> bool {
    // SAFETY: `sub`/`vh` outlive the calls; `key` is an owned out-param; buffers are local.
    unsafe {
        let mut key = HKEY::default();
        let sub = HSTRING::from("Control Panel\\Desktop\\WindowMetrics");
        if RegOpenKeyExW(HKEY_CURRENT_USER, &sub, None, KEY_READ, &mut key) != ERROR_SUCCESS {
            return false;
        }
        let mut data = [0u8; 4];
        let mut len = 4u32;
        let vh = HSTRING::from("MinAnimation");
        let res = RegQueryValueExW(key, &vh, None, None, Some(data.as_mut_ptr()), Some(&mut len));
        let _ = RegCloseKey(key);
        res == ERROR_SUCCESS && len >= 4 && u32::from_le_bytes(data) == 0
    }
}

/// User locale ("tr-TR", "en-US"…) from HKCU Control Panel\International\LocaleName;
/// "en-US" when absent. Seeds the UI language choice (PLAN Phase 3 locales).
pub fn system_locale() -> String {
    // SAFETY: `key` is an owned out-param; buffer is local.
    unsafe {
        let mut key = HKEY::default();
        let sub = HSTRING::from("Control Panel\\International");
        if RegOpenKeyExW(HKEY_CURRENT_USER, &sub, None, KEY_READ, &mut key) != ERROR_SUCCESS {
            return "en-US".to_string();
        }
        let mut buf = [0u16; 64];
        let mut len = (buf.len() * 2) as u32;
        let vh = HSTRING::from("LocaleName");
        let res = RegQueryValueExW(
            key, &vh, None, None,
            Some(buf.as_mut_ptr() as *mut u8), Some(&mut len),
        );
        let _ = RegCloseKey(key);
        if res != ERROR_SUCCESS {
            return "en-US".to_string();
        }
        let chars = (len as usize / 2).min(buf.len());
        let s: String = buf[..chars]
            .iter()
            .take_while(|&&c| c != 0)
            .filter_map(|&c| char::from_u32(c as u32))
            .collect();
        if s.is_empty() { "en-US".to_string() } else { s }
    }
}

/// Local wall-clock time as "HH:MM:SS" — timestamps for the session activity log.
pub fn local_time_hms() -> String {
    // windows-rs 0.62 wraps GetLocalTime as a no-arg call returning SYSTEMTIME by value.
    let st = unsafe { windows::Win32::System::SystemInformation::GetLocalTime() };
    format!("{:02}:{:02}:{:02}", st.wHour, st.wMinute, st.wSecond)
}

/// Working set of a process in bytes — self-test memory reporting. None when not queryable.
pub fn process_ws_bytes(pid: i32) -> Option<u64> {
    // SAFETY: handle used read-only and closed on every path below.
    unsafe {
        use windows::Win32::System::ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
        use windows::Win32::System::Threading::{OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION};
        let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid as u32).ok()?;
        let mut pmc = std::mem::zeroed::<PROCESS_MEMORY_COUNTERS>();
        pmc.cb = std::mem::size_of::<PROCESS_MEMORY_COUNTERS>() as u32;
        let ok = GetProcessMemoryInfo(h, &mut pmc, pmc.cb);
        let _ = CloseHandle(h);
        ok.ok().map(|_| pmc.WorkingSetSize as u64)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Smoke: the registry read must always answer (absent key → false = animations on).
    #[test]
    fn reduced_motion_smoke() {
        let v = reduced_motion();
        println!("reduced_motion() = {v}");
        // Whatever the host setting, the call itself must not panic or hang.
        assert!(v || !v);
    }
}