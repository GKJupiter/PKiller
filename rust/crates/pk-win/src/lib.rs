//! pk-win — Windows native process enumeration, ported from
//! PKiller.Core\Native\NativeProcessSnapshotSource.cs + NativeInterop.cs.
//!
//! Semantics preserved:
//! - Processes that vanish mid-enumeration are simply absent (or marked inaccessible).
//! - `display_only` mode pre-filters core/system and other-session processes BEFORE the
//!   expensive per-process metric calls — the C# "metrics only for eligible processes" trick.
//! - IsAccessible = working-set && times && io all available; CanTerminate = times && terminate access.
//!
//! Deviation (documented): parent PID comes from the Toolhelp snapshot
//! (`th32ParentProcessID`) instead of re-querying via NtQueryInformationProcess. Same value for
//! normal processes, and it stays correct even when OpenProcess fails — C# reported 0 there,
//! which made inaccessible orphans standalone roots; with real parents they group properly and
//! the stop flow still revalidates identity before acting.

use std::collections::HashSet;
use std::mem::size_of;

use pk_core::classifier::ProcessClassifier;
use pk_core::model::ProcessInfo;
use windows::core::{BOOL, PWSTR};
use windows::Win32::Foundation::{CloseHandle, FILETIME, HWND, LPARAM};
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS,
};
use windows::Win32::System::ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS_EX};
use windows::Win32::System::RemoteDesktop::ProcessIdToSessionId;
use windows::Win32::System::SystemInformation::{GetSystemInfo, SYSTEM_INFO};
use windows::Win32::System::Threading::{
    GetCurrentProcessId, GetProcessIoCounters, GetProcessTimes, IO_COUNTERS, OpenProcess,
    PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_TERMINATE,
    QueryFullProcessImageNameW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetWindow, GetWindowThreadProcessId, IsWindowVisible, GW_OWNER,
};

pub mod icon;
pub mod perf;
pub mod prefs;
pub mod preview;
pub mod services;
pub mod sessions;
pub mod startup;
pub mod stop;

/// Max path length QueryFullProcessImageNameW can report (extended-path limit).
const MAX_IMAGE_PATH_U16: usize = 32_768;

pub struct SnapshotSource {
    current_session_id: i32,
    logical_processor_count: usize,
    /// Reused across calls so the 1 Hz tick does not allocate a 64 KB path buffer every time.
    path_scratch: Vec<u16>,
}

impl SnapshotSource {
    pub fn new() -> Self {
        let current_session_id = unsafe {
            let mut sid = 0u32;
            match ProcessIdToSessionId(GetCurrentProcessId(), &mut sid) {
                Ok(()) if sid != 0 => sid as i32,
                _ => -1, // unknown session (C# fell back the same way for unreadable processes)
            }
        };

        let logical_processor_count = unsafe {
            let mut info = SYSTEM_INFO::default();
            let _ = GetSystemInfo(&mut info);
            (info.dwNumberOfProcessors as usize).max(1)
        };

        SnapshotSource {
            current_session_id,
            logical_processor_count,
            path_scratch: vec![0u16; MAX_IMAGE_PATH_U16],
        }
    }

    pub fn current_session_id(&self) -> i32 {
        self.current_session_id
    }

    pub fn logical_processor_count(&self) -> usize {
        self.logical_processor_count
    }

    /// Full snapshot — every process, metrics attempted for all (C# `Read()`).
    pub fn read(&mut self) -> Vec<ProcessInfo> {
        let mut out = Vec::new();
        self.read_core(&mut out, false);
        out
    }

    /// Display snapshot — core/system and other-session processes are skipped before any
    /// per-process metric call (C# `ReadForDisplay()`). This is what the 1 Hz UI tick uses.
    pub fn read_for_display(&mut self) -> Vec<ProcessInfo> {
        let mut out = Vec::new();
        self.read_core(&mut out, true);
        out
    }

    /// Zero-allocation variant: fills a caller-owned buffer (the tickbench/app hot path).
    pub fn read_for_display_into(&mut self, out: &mut Vec<ProcessInfo>) {
        out.clear();
        self.read_core(out, true);
    }

    fn read_core(&mut self, out: &mut Vec<ProcessInfo>, display_only: bool) {
        let classifier = ProcessClassifier::default();

        // One EnumWindows pass per tick: pids owning a visible, unowned top-level window.
        // Mirrors .NET MainWindowHandle semantics used by the C# version.
        let mut finder = MainWindowFinder { pids: HashSet::new() };
        unsafe {
            let _ = EnumWindows(
                Some(enum_window_proc),
                LPARAM(std::ptr::addr_of_mut!(finder) as isize),
            );
        }

        // Toolhelp snapshot: pid, parent pid, exe name for every process.
        let mut entries: Vec<(u32, u32, String)> = Vec::new();
        unsafe {
            if let Ok(snapshot) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) {
                let mut entry = PROCESSENTRY32W {
                    dwSize: size_of::<PROCESSENTRY32W>() as u32,
                    ..Default::default()
                };
                if Process32FirstW(snapshot, &mut entry).is_ok() {
                    loop {
                        let pid = entry.th32ProcessID;
                        let parent = entry.th32ParentProcessID;
                        let name = wide_array_to_string(&entry.szExeFile);
                        // C# ProcessName: file name without extension.
                        let name = strip_exe_extension(name);
                        let name = if name.is_empty() { format!("PID {pid}") } else { name };
                        entries.push((pid, parent, name));
                        if Process32NextW(snapshot, &mut entry).is_err() {
                            break;
                        }
                    }
                }
                let _ = CloseHandle(snapshot);
            }
        }

        out.reserve(entries.len());
        for (pid, parent_pid, name) in entries {
            // Early skips BEFORE expensive calls (display mode only), same order as C#.
            if display_only && classifier.is_core_system_process(&name) {
                continue;
            }

            let mut session_raw = 0u32;
            let session_id = unsafe {
                match ProcessIdToSessionId(pid, &mut session_raw) {
                    Ok(()) => session_raw as i32,
                    Err(_) => -1,
                }
            };
            if display_only && classifier.is_service(session_id, self.current_session_id) {
                continue;
            }

            let mut info = self.read_process(pid, parent_pid, &name, session_id);
            info.has_main_window = finder.pids.contains(&pid);
            out.push(info);
        }
    }

    /// Per-process detail collection — port of C# `ReadProcess`. Never fails: processes we
    /// cannot query come back marked inaccessible so the UI can show the limitation.
    fn read_process(
        &mut self,
        pid: u32,
        parent_pid: u32,
        name: &str,
        session_id: i32,
    ) -> ProcessInfo {
        // Terminate-access probe first (C# canTerminate semantics), then query-only fallback.
        let mut can_terminate = false;
        let handle = unsafe {
            match OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_TERMINATE, false, pid) {
                Ok(h) => {
                    can_terminate = true;
                    Some(h)
                }
                Err(_) => match OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) {
                    Ok(h) => Some(h),
                    Err(_) => None,
                },
            }
        };

        let mut working_set_bytes = 0i64;
        let mut private_bytes = 0i64;
        let mut working_set_available = false;
        let mut start_time_ticks = i64::MIN; // unknown-start sentinel (C# DateTimeOffset.MinValue)
        let mut kernel_ticks = 0i64;
        let mut user_ticks = 0i64;
        let mut times_available = false;
        let mut read_bytes = 0i64;
        let mut write_bytes = 0i64;
        let mut read_ops = 0i64;
        let mut write_ops = 0i64;
        let mut io_available = false;
        let mut image_path: Option<String> = None;

        if let Some(h) = handle {
            unsafe {
                // CPU times + creation time in one call (100 ns FILETIME units).
                let mut creation = FILETIME::default();
                let mut exit = FILETIME::default();
                let mut kernel = FILETIME::default();
                let mut user = FILETIME::default();
                if GetProcessTimes(h, &mut creation, &mut exit, &mut kernel, &mut user).is_ok() {
                    let created = filetime_to_ticks(creation);
                    if created != 0 {
                        start_time_ticks = created;
                        times_available = true;
                    }
                    kernel_ticks = filetime_to_ticks(kernel);
                    user_ticks = filetime_to_ticks(user);
                }

                // Cumulative I/O accounting (process-level, not disk-only — same as C#).
                let mut io = IO_COUNTERS::default();
                if GetProcessIoCounters(h, &mut io).is_ok() {
                    read_bytes = io.ReadTransferCount as i64;
                    write_bytes = io.WriteTransferCount as i64;
                    read_ops = io.ReadOperationCount as i64;
                    write_ops = io.WriteOperationCount as i64;
                    io_available = true;
                }

                // Working set (PSAPI) — same source as .NET's Process.WorkingSet64.
                // The API takes the base struct pointer; EX is a strict superset and `cb` says so.
                let mut pmc = PROCESS_MEMORY_COUNTERS_EX {
                    cb: size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32,
                    ..Default::default()
                };
                if GetProcessMemoryInfo(
                    h,
                    std::ptr::addr_of_mut!(pmc).cast(),
                    size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32,
                )
                .is_ok()
                {
                    working_set_bytes = pmc.WorkingSetSize as i64;
                    private_bytes = pmc.PagefileUsage as i64;
                    working_set_available = true;
                }

                // Image path (native equivalent of MainModule.FileName); null across access boundaries.
                image_path = self.query_image_name(h);
            }
            unsafe {
                let _ = CloseHandle(h);
            }
        }

        ProcessInfo {
            pid: pid as i32,
            parent_pid: parent_pid as i32,
            name: name.to_string(),
            image_path,
            session_id,
            start_time_ticks,
            working_set_bytes,
            private_bytes,
            kernel_time_ticks: kernel_ticks,
            user_time_ticks: user_ticks,
            cpu_percent: 0.0, // filled by CpuSampler on the next tick
            read_bytes,
            write_bytes,
            read_operation_count: read_ops,
            write_operation_count: write_ops,
            has_main_window: false, // patched by read_core from the EnumWindows pass
            is_accessible: working_set_available && times_available && io_available,
            can_terminate: times_available && can_terminate,
        }
    }

    fn query_image_name(&mut self, handle: windows::Win32::Foundation::HANDLE) -> Option<String> {
        unsafe {
            let mut len = MAX_IMAGE_PATH_U16 as u32;
            match QueryFullProcessImageNameW(
                handle,
                PROCESS_NAME_WIN32,
                PWSTR(self.path_scratch.as_mut_ptr()),
                &mut len,
            ) {
                Ok(()) => Some(String::from_utf16_lossy(&self.path_scratch[..len as usize])),
                Err(_) => None,
            }
        }
    }
}

impl Default for SnapshotSource {
    fn default() -> Self {
        Self::new()
    }
}

/// Pids owning a visible top-level window with no owner — .NET MainWindowHandle semantics.
struct MainWindowFinder {
    pids: HashSet<u32>,
}

unsafe extern "system" fn enum_window_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
    // Edition 2024: unsafe-op-in-unsafe-fn is denied; the body needs an explicit block.
    unsafe {
        let finder = &mut *(lparam.0 as *mut MainWindowFinder);

        if IsWindowVisible(hwnd).as_bool() {
            // windows-rs maps GetWindow's NULL result to Err; GW_OWNER absent == unowned window.
            let unowned = GetWindow(hwnd, GW_OWNER).is_err();
            if unowned {
                let mut pid = 0u32;
                GetWindowThreadProcessId(hwnd, Some(&mut pid));
                if pid != 0 {
                    finder.pids.insert(pid);
                }
            }
        }

        BOOL(1) // keep enumerating
    }
}

fn filetime_to_ticks(ft: FILETIME) -> i64 {
    ((ft.dwHighDateTime as i64) << 32) | ft.dwLowDateTime as i64
}

fn strip_exe_extension(name: String) -> String {
    if name.len() >= 4 && name[name.len() - 4..].eq_ignore_ascii_case(".exe") {
        name[..name.len() - 4].to_string()
    } else {
        name
    }
}

fn wide_array_to_string(buf: &[u16]) -> String {
    let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..end])
}