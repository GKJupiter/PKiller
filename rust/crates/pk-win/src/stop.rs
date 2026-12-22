//! Stop execution — the action side of the ported PKiller.Core semantics.
//!
//! - `GracefulClose`: post WM_CLOSE to each target's main window (the app saves and exits itself).
//! - `ForceStop`: TerminateProcess after revalidating identity (pid + start time + image name)
//!   against PID reuse — the same guard the C# version used before any destructive call.
//!
//! Both are cold paths (user-confirmed actions): correctness over speed, and they never run on
//! the UI thread's tick budget.

use pk_core::model::{AppStopTarget, ProcessIdentity, StopAction};
use windows::core::{BOOL, PWSTR};
use windows::Win32::Foundation::{CloseHandle, FILETIME, HANDLE, HWND, LPARAM, WPARAM};
use windows::Win32::System::Threading::{
    GetProcessTimes, OpenProcess, QueryFullProcessImageNameW, TerminateProcess,
    PROCESS_ACCESS_RIGHTS, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
    PROCESS_TERMINATE,
};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetWindow, GetWindowThreadProcessId, IsWindowVisible, PostMessageW, GW_OWNER,
    WM_CLOSE,
};

/// Max path length QueryFullProcessImageNameW can report (extended-path limit), same as lib.rs.
const MAX_IMAGE_PATH_U16: usize = 32_768;

#[derive(Clone, Copy, Debug, Default)]
pub struct StopOutcome {
    /// Processes acted on (terminated, or asked to close via WM_CLOSE).
    pub acted: usize,
    /// Skipped: identity mismatch (PID reuse), no access, or no main window found.
    pub skipped: usize,
}

/// Dispatch on the planner's decision — keeps callers from hand-rolling the match.
pub fn execute(target: &AppStopTarget, action: StopAction) -> StopOutcome {
    match action {
        StopAction::GracefulClose => graceful_close(target),
        StopAction::ForceStop => force_stop(target),
    }
}

fn filetime_to_ticks(ft: FILETIME) -> i64 {
    ((ft.dwHighDateTime as i64) << 32) | ft.dwLowDateTime as i64
}

/// Open with the requested access and revalidate pid + start time + image name.
/// Returns None on PID reuse, access denial — never act on a guess. Mirrors C# `SameInstance`.
unsafe fn open_revalidated(id: &ProcessIdentity, access: PROCESS_ACCESS_RIGHTS) -> Option<HANDLE> {
    let handle = unsafe { OpenProcess(access, false, id.pid as u32) }.ok()?;

    // Start-time check — the strongest PID-reuse guard.
    let mut creation = FILETIME::default();
    let mut exit = FILETIME::default();
    let mut kernel = FILETIME::default();
    let mut user = FILETIME::default();
    if unsafe { GetProcessTimes(handle, &mut creation, &mut exit, &mut kernel, &mut user) }.is_ok()
    {
        let ticks = filetime_to_ticks(creation);
        if id.start_time_ticks != i64::MIN && ticks != id.start_time_ticks {
            unsafe {
                let _ = CloseHandle(handle);
            }
            return None;
        }
    }

    // Name check: image base name, case-insensitive (SameInstance's second condition).
    let mut scratch = vec![0u16; MAX_IMAGE_PATH_U16];
    let mut len = scratch.len() as u32;
    match unsafe {
        QueryFullProcessImageNameW(
            handle,
            PROCESS_NAME_WIN32,
            PWSTR(scratch.as_mut_ptr()),
            &mut len,
        )
    } {
        Ok(()) => {
            let path = String::from_utf16_lossy(&scratch[..len as usize]);
            let base = path.rsplit(['\\', '/']).next().unwrap_or("");
            if !base.eq_ignore_ascii_case(&id.name) {
                unsafe {
                    let _ = CloseHandle(handle);
                }
                return None;
            }
        }
        Err(_) => {
            // Name unreadable across an access boundary but start time matched: the C# version
            // treated pid+time as sufficient for stop purposes, so we do the same.
        }
    }

    Some(handle)
}

/// ForceStop: terminate every revalidated process in the target tree.
pub fn force_stop(target: &AppStopTarget) -> StopOutcome {
    let mut out = StopOutcome::default();
    for id in &target.processes {
        let opened =
            unsafe { open_revalidated(id, PROCESS_TERMINATE | PROCESS_QUERY_LIMITED_INFORMATION) };
        match opened {
            Some(handle) => {
                let ok = unsafe { TerminateProcess(handle, 1).is_ok() };
                unsafe {
                    let _ = CloseHandle(handle);
                }
                if ok {
                    out.acted += 1;
                } else {
                    out.skipped += 1;
                }
            }
            None => out.skipped += 1,
        }
    }
    out
}

/// First visible, unowned top-level window of a pid — .NET MainWindowHandle semantics.
struct MainFinder {
    pid: u32,
    hwnd: Option<HWND>,
}

unsafe extern "system" fn main_window_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
    // Edition 2024: unsafe-op-in-unsafe-fn is denied; the body needs an explicit block.
    unsafe {
        let finder = &mut *(lparam.0 as *mut MainFinder);
        if IsWindowVisible(hwnd).as_bool() && GetWindow(hwnd, GW_OWNER).is_err() {
            let mut pid = 0u32;
            GetWindowThreadProcessId(hwnd, Some(&mut pid));
            if pid != 0 && pid == finder.pid {
                finder.hwnd = Some(hwnd);
                return BOOL(0); // stop enumerating — main window found
            }
        }
        BOOL(1) // keep enumerating
    }
}

/// GracefulClose: ask each target's main window to close normally (WM_CLOSE).
/// Identity is revalidated first — a recycled pid must never receive another app's WM_CLOSE.
pub fn graceful_close(target: &AppStopTarget) -> StopOutcome {
    let mut out = StopOutcome::default();
    for id in &target.processes {
        // Identity gate (query access only — no terminate rights needed to ask politely).
        let opened = unsafe { open_revalidated(id, PROCESS_QUERY_LIMITED_INFORMATION) };
        match opened {
            None => {
                out.skipped += 1;
                continue;
            }
            Some(handle) => unsafe {
                let _ = CloseHandle(handle);
            },
        }

        let mut finder = MainFinder {
            pid: id.pid as u32,
            hwnd: None,
        };
        unsafe {
            let _ = EnumWindows(
                Some(main_window_proc),
                LPARAM(std::ptr::addr_of_mut!(finder) as isize),
            );
        }

        match finder.hwnd {
            Some(hwnd) => {
                let ok = unsafe { PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0)).is_ok() };
                if ok {
                    out.acted += 1;
                } else {
                    out.skipped += 1;
                }
            }
            None => out.skipped += 1, // flagged windowed but no main window found — report honestly
        }
    }
    out
}