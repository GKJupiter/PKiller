//! Startup program enumeration + toggling (Phase 3): Run keys (HKLM / HKLM-Wow6432Node / HKCU)
//! plus the two Startup folders. Enabled state comes from the per-user StartupApproved key —
//! the same 12-byte REG_BINARY Task Manager writes (byte0: 0x02 = disabled, 0x03 = enabled +
//! FILETIME tail; verified against live registry data on this machine). Toggling is reversible
//! and instant (prototype behavior: toast-style feedback, no dialog); HKLM entries are approved
//! per-user through the HKCU StartupApproved key, exactly like Task Manager's override.

use std::path::PathBuf;

use pk_core::model::StartupEntry;
use windows::core::{HSTRING, PCWSTR, PWSTR};
use windows::Win32::Foundation::ERROR_SUCCESS;
use windows::Win32::System::Registry::{
    RegCloseKey, RegCreateKeyExW, RegEnumValueW, RegOpenKeyExW, RegQueryValueExW, RegSetValueExW,
    HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_READ, KEY_WRITE, REG_BINARY,
};

const RUN_KEY: &str = "Software\\Microsoft\\Windows\\CurrentVersion\\Run";
const RUN_KEY_WOW: &str = "Software\\Wow6432Node\\Microsoft\\Windows\\CurrentVersion\\Run";
/// Per-user startup approvals (Task Manager's disable/enable switch lives here).
const STARTUP_APPROVED_RUN: &str =
    "Software\\Microsoft\\Windows\\CurrentVersion\\Explorer\\StartupApproved\\Run";

/// Registry value types surfaced as commands (REG_SZ / REG_EXPAND_SZ).
const REG_SZ: u32 = 1;
const REG_EXPAND_SZ: u32 = 2;

fn enum_run_values(root: HKEY, sub_key: &str, location: &str, out: &mut Vec<StartupEntry>) {
    let mut key = HKEY::default();
    // SAFETY: `h` outlives the call; `key` is an owned out-param buffer.
    let opened = unsafe {
        let h = HSTRING::from(sub_key);
        RegOpenKeyExW(root, &h, None, KEY_READ, &mut key)
    };
    if opened != ERROR_SUCCESS {
        return; // key absent (common on HKLM-Wow / fresh profiles) — not an error worth surfacing
    }

    let mut index = 0u32;
    loop {
        let mut name_buf = vec![0u16; 512];
        let mut name_len = 512u32;
        let mut data_buf = vec![0u8; 8192];
        let mut data_len = 8192u32;
        let mut vtype = 0u32;
        // SAFETY: buffers outlive the call; lengths are in/out per the API contract.
        let res = unsafe {
            RegEnumValueW(
                key,
                index,
                Some(PWSTR(name_buf.as_mut_ptr())),
                &mut name_len,
                None,
                Some(&mut vtype),
                Some(data_buf.as_mut_ptr()),
                Some(&mut data_len),
            )
        };
        if res != ERROR_SUCCESS {
            break; // ERROR_NO_MORE_ITEMS (259) or anything else — stop enumerating
        }
        if vtype == REG_SZ || vtype == REG_EXPAND_SZ {
            let name = String::from_utf16_lossy(&name_buf[..(name_len.min(512)) as usize])
                .trim_end_matches('\0')
                .to_string();
            // Both SZ types are UTF-16; data_len counts bytes.
            let command: Vec<u16> = data_buf[..(data_len.min(8192)) as usize]
                .chunks_exact(2)
                .map(|c| u16::from_le_bytes([c[0], c[1]]))
                .collect();
            let command = String::from_utf16_lossy(&command).trim_end_matches('\0').to_string();
            if !name.is_empty() {
                out.push(StartupEntry { name, command, location: location.to_string(), enabled: true });
            }
        }
        index += 1;
    }
    // SAFETY: key was opened above and is not used afterwards.
    let _ = unsafe { RegCloseKey(key) };
}

fn startup_folder_entries(out: &mut Vec<StartupEntry>) {
    let mut dirs = Vec::new();
    if let Ok(appdata) = std::env::var("APPDATA") {
        dirs.push(
            PathBuf::from(appdata)
                .join("Microsoft").join("Windows").join("Start Menu").join("Programs").join("Startup"),
        );
    }
    if let Ok(programdata) = std::env::var("PROGRAMDATA") {
        dirs.push(
            PathBuf::from(programdata)
                .join("Microsoft").join("Windows").join("Start Menu").join("Programs").join("Startup"),
        );
    }
    for dir in dirs {
        let Ok(entries) = std::fs::read_dir(&dir) else { continue };
        for entry in entries.flatten() {
            let path = entry.path();
            let Some(stem) = path.file_stem().and_then(|s| s.to_str()).map(str::to_string) else { continue };
            out.push(StartupEntry {
                name: stem,
                command: path.to_string_lossy().into_owned(),
                location: "Startup folder".to_string(),
                enabled: true, // folder approvals are unreliable — UI hides their toggle
            });
        }
    }
}

/// FILETIME (100 ns ticks since 1601) for the enabled-approval tail — seconds precision is
/// all Task Manager's flag byte semantics care about.
fn filetime_now() -> [u8; 8] {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    (secs + 11_644_473_600).saturating_mul(10_000_000).to_le_bytes()
}

/// Read the per-user StartupApproved state for every Run-key entry. A missing value means
/// "never touched" → enabled; only an explicit 0x02-first-byte REG_BINARY disables. Folder
/// entries are skipped (their approval keying is unreliable).
fn annotate_approval(entries: &mut [StartupEntry]) {
    let mut key = HKEY::default();
    let sub = HSTRING::from(STARTUP_APPROVED_RUN);
    // SAFETY: `h`/`sub` outlive the call; `key` is an owned out-param.
    let opened = unsafe { RegOpenKeyExW(HKEY_CURRENT_USER, &sub, None, KEY_READ, &mut key) };
    if opened != ERROR_SUCCESS {
        return; // no approvals key at all → everything enabled by default
    }
    for e in entries.iter_mut() {
        if e.location == "Startup folder" {
            continue;
        }
        let vh = HSTRING::from(e.name.as_str());
        let mut data = [0u8; 16];
        let mut len = 16u32;
        // SAFETY: buffers outlive the call; lptype unused (only byte0 of the payload matters).
        let res = unsafe {
            RegQueryValueExW(key, &vh, None, None, Some(data.as_mut_ptr()), Some(&mut len))
        };
        if res == ERROR_SUCCESS && len >= 1 && data[0] == 0x02 {
            e.enabled = false;
        }
    }
    // SAFETY: key was opened above and is not used afterwards.
    let _ = unsafe { RegCloseKey(key) };
}

/// Enumerate startup programs. Partial results are fine: an inaccessible key/folder is skipped.
pub fn enumerate_startup() -> Vec<StartupEntry> {
    let mut out = Vec::new();
    enum_run_values(HKEY_LOCAL_MACHINE, RUN_KEY, "HKLM", &mut out);
    enum_run_values(HKEY_LOCAL_MACHINE, RUN_KEY_WOW, "HKLM (32-bit)", &mut out);
    enum_run_values(HKEY_CURRENT_USER, RUN_KEY, "HKCU", &mut out);
    startup_folder_entries(&mut out);
    annotate_approval(&mut out);
    out
}

/// Write the StartupApproved flag for a Run-key entry — the exact 12-byte REG_BINARY Task
/// Manager uses (0x03 + FILETIME tail to enable, 0x02 + zeros to disable). Reversible by
/// design; HKLM entries are approved per-user via HKCU, like Task Manager's override.
pub fn set_startup_enabled(name: &str, enabled: bool) -> Result<(), String> {
    let mut key = HKEY::default();
    let sub = HSTRING::from(STARTUP_APPROVED_RUN);
    // SAFETY: `sub` outlives the call; `key` is an owned out-param. Create-or-open so a fresh
    // profile without the approvals key still works.
    let opened = unsafe {
        RegCreateKeyExW(
            HKEY_CURRENT_USER,
            &sub,
            None,
            PCWSTR::default(),
            Default::default(),
            KEY_WRITE,
            None,
            &mut key,
            None,
        )
    };
    if opened != ERROR_SUCCESS {
        return Err(format!("Could not open the StartupApproved key (code {}).", opened.0));
    }

    let mut blob = [0u8; 12];
    blob[0] = if enabled { 0x03 } else { 0x02 };
    if enabled {
        blob[4..].copy_from_slice(&filetime_now());
    }
    let vh = HSTRING::from(name);
    // SAFETY: `vh`/`blob` outlive the call; key is open for write.
    let res = unsafe { RegSetValueExW(key, &vh, None, REG_BINARY, Some(&blob)) };
    let _ = unsafe { RegCloseKey(key) };
    if res != ERROR_SUCCESS {
        return Err(format!("Registry write failed (code {}).", res.0));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn smoke_enumerate_startup() {
        // Environment-dependent by nature: assert it runs without panicking, report counts.
        let entries = enumerate_startup();
        println!(
            "startup entries: {} — {:?}",
            entries.len(),
            entries.iter().take(3).map(|e| (&e.name, &e.location)).collect::<Vec<_>>()
        );
    }
}