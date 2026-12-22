//! Preview-card data: per-process command line + owning account, queried on demand
//! (Space-preview card), never on the 1 Hz hot path.

use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::Security::{
    GetTokenInformation, LookupAccountSidW, TOKEN_QUERY, TOKEN_USER,
};
use windows::Win32::System::Threading::{
    OpenProcess, OpenProcessToken, PROCESS_QUERY_INFORMATION, PROCESS_VM_READ,
};
use windows::core::PWSTR;

// NtQueryInformationProcess — ProcessCommandLineInformation (class 60) hands back a pointer to
// an allocated UNICODE_STRING holding the command line. Linked straight from ntdll; status is an
// NTSTATUS where 0 = success.
#[link(name = "ntdll")]
unsafe extern "system" {
    fn NtQueryInformationProcess(
        process_handle: HANDLE,
        process_information_class: u32,
        process_information: *mut core::ffi::c_void,
        process_information_length: u32,
        return_length: *mut u32,
    ) -> i32;
}

/// A WIN32-level UNICODE_STRING (usLength in bytes, usBuffer wide chars).
#[repr(C)]
struct WinUnicodeString {
    length: u16,
    maximum_length: u16,
    buffer: *mut u16,
}

/// Command line of a process, or None when not readable (other user / elevated / exited).
pub fn command_line(pid: i32) -> Option<String> {
    // SAFETY: handle used for a single query and closed on every path below.
    unsafe {
        let h = OpenProcess(PROCESS_QUERY_INFORMATION | PROCESS_VM_READ, false, pid as u32).ok()?;
        let result = query_command_line(h);
        let _ = CloseHandle(h);
        result
    }
}

unsafe fn query_command_line(h: HANDLE) -> Option<String> {
    // Stage 1: required size (null buffer → STATUS_INFO_LENGTH_MISMATCH + needed length).
    let mut need = 0u32;
    let _ = NtQueryInformationProcess(h, 60, core::ptr::null_mut(), 0, &mut need);
    if need == 0 || need > 1_048_576 {
        return None;
    }
    // Stage 2: the response is a UNICODE_STRING header (16 bytes) followed by the inline
    // string data — empirically confirmed: needed size == 16 + MaximumLength, and the
    // header's Buffer pointer addresses the inline copy inside the same block.
    let mut buf = vec![0u8; need as usize];
    let st = NtQueryInformationProcess(
        h,
        60,
        buf.as_mut_ptr() as *mut core::ffi::c_void,
        need,
        &mut need,
    );
    if st != 0 || buf.len() < 16 {
        return None;
    }
    let us = &*(buf.as_ptr() as *const WinUnicodeString);
    // Prefer the header's Buffer pointer when it addresses inside our block; else offset 16.
    let base = buf.as_ptr() as usize;
    let baddr = us.buffer as usize;
    let off = if baddr >= base && baddr + us.length as usize <= base + buf.len() {
        baddr - base
    } else {
        16
    };
    let data_len = (us.length as usize).min(buf.len() - off) & !1; // clamp, keep even
    if data_len == 0 || us.buffer.is_null() && off != 16 {
        return None;
    }
    let bytes = &buf[off..off + data_len];
    let chars: Vec<u16> = bytes
        .chunks_exact(2)
        .map(|c| u16::from_le_bytes([c[0], c[1]]))
        .collect();
    let s = String::from_utf16_lossy(&chars);
    if s.trim().is_empty() {
        None
    } else {
        Some(s)
    }
}

/// Owning account as "DOMAIN\name" (or bare name), or None when the token is not readable.
pub fn owner_name(pid: i32) -> Option<String> {
    // SAFETY: handles used read-only and closed on every path below.
    unsafe {
        let h = OpenProcess(PROCESS_QUERY_INFORMATION, false, pid as u32).ok()?;
        let mut token = HANDLE::default();
        if OpenProcessToken(h, TOKEN_QUERY, &mut token).is_err() {
            let _ = CloseHandle(h);
            return None;
        }
        let result = (|| {
            // First call: size the buffer. It is EXPECTED to fail with ERROR_INSUFFICIENT_BUFFER —
            // only the returned length matters here.
            let mut len = 0u32;
            let _ = GetTokenInformation(
                token,
                windows::Win32::Security::TOKEN_INFORMATION_CLASS(1), // TokenUser
                None,
                0,
                &mut len,
            );
            if len == 0 {
                return None;
            }
            let mut buf = vec![0u8; len as usize];
            let info = buf.as_mut_ptr() as *mut TOKEN_USER;
            GetTokenInformation(
                token,
                windows::Win32::Security::TOKEN_INFORMATION_CLASS(1), // TokenUser
                Some(info.cast()),
                len,
                &mut len,
            )
            .ok()?;
            let sid = (*info).User.Sid; // PSID by value — LookupAccountSidW wants the pointer itself
            // LookupAccountSidW: first call sizes the name buffers.
            let mut name_len = 0u32;
            let mut domain_len = 0u32;
            let mut use_name = windows::Win32::Security::SID_NAME_USE(0);
            LookupAccountSidW(None, sid, None, &mut name_len, None, &mut domain_len, &mut use_name);
            if name_len == 0 {
                return None;
            }
            let mut name_buf = vec![0u16; name_len as usize];
            let mut domain_buf = vec![0u16; domain_len.max(1) as usize];
            let ok = LookupAccountSidW(
                None,
                sid,
                Some(PWSTR(name_buf.as_mut_ptr())),
                &mut name_len,
                Some(PWSTR(domain_buf.as_mut_ptr())),
                &mut domain_len,
                &mut use_name,
            );
            if ok.is_err() {
                return None;
            }
            let name = String::from_utf16_lossy(&name_buf[..name_len as usize]);
            // Trim the NUL windows-rs leaves at the end.
            let name = name.trim_end_matches('\0').to_string();
            if domain_len > 1 {
                let domain = String::from_utf16_lossy(&domain_buf[..(domain_len - 1) as usize]);
                let domain = domain.trim_end_matches('\0').to_string();
                Some(format!("{domain}\\{name}"))
            } else {
                Some(name)
            }
        })();
        let _ = CloseHandle(token);
        let _ = CloseHandle(h);
        result
    }
}

/// FILETIME (100 ns ticks since 1601-01-01 UTC) → local "YYYY-MM-DD HH:MM:SS".
pub fn filetime_to_local_string(ticks: i64) -> String {
    if ticks <= 0 {
        return "—".to_string();
    }
    let ft = windows::Win32::Foundation::FILETIME {
        dwLowDateTime: ticks as u32,
        dwHighDateTime: (ticks >> 32) as u32,
    };
    // SAFETY: FileTimeToSystemTime fills the owned struct.
    let st = unsafe {
        let mut st = std::mem::zeroed::<windows::Win32::Foundation::SYSTEMTIME>();
        if windows::Win32::System::Time::FileTimeToSystemTime(&ft, &mut st).is_err() {
            return "—".to_string();
        }
        st
    };
    format!(
        "{:04}-{:02}-{:02} {:02}:{:02}:{:02}",
        st.wYear, st.wMonth, st.wDay, st.wHour, st.wMinute, st.wSecond
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn filetime_zero_is_dash() {
        assert_eq!(filetime_to_local_string(0), "—");
        assert_eq!(filetime_to_local_string(-5), "—");
    }

    #[test]
    fn filetime_formats_known_value() {
        // 133000000000000000 = 2022-04-12T09:46:40Z-ish; just assert shape + year sanity in LOCAL time.
        let s = filetime_to_local_string(133_000_000_000_000_000);
        assert_eq!(s.len(), 19, "got {s}");
        assert!(s.starts_with("2022"), "got {s}");
    }

    #[test]
    fn command_line_of_current_process_is_readable() {
        let pid = std::process::id() as i32;
        // Our own process must always yield a command line.
        let cl = command_line(pid);
        assert!(cl.is_some(), "own command line unreadable");
    }

    #[test]
    fn owner_of_current_process_is_readable() {
        let pid = std::process::id() as i32;
        let o = owner_name(pid);
        assert!(o.is_some(), "own owner unreadable");
    }

    #[test]
    fn bogus_pid_returns_none() {
        assert!(command_line(0x7FFFFFFF).is_none());
        assert!(owner_name(0x7FFFFFFF).is_none());
    }
}