//! Shared fixture helpers — mirror C# TestFixtures.Fixture.Process defaults.

#![allow(dead_code)]

use pk_core::model::{AppGroup, ProcessInfo};

/// Arbitrary fixed epoch for tests (C# fixtures used 2026-01-01T00:00:00Z + pid seconds).
const BASE_TICKS: i64 = 17_407_948_800_000_000;

/// C# Fixture.Process with all defaults; override fields on the returned struct.
pub fn process(pid: i32, parent_pid: i32, name: &str) -> ProcessInfo {
    ProcessInfo {
        pid,
        parent_pid,
        name: name.to_string(),
        image_path: None,
        session_id: 1,
        start_time_ticks: BASE_TICKS + i64::from(pid) * 10_000_000,
        working_set_bytes: 0,
            private_bytes: 0,
        kernel_time_ticks: 0,
        user_time_ticks: 0,
        cpu_percent: 0.0,
        read_bytes: 0,
        write_bytes: 0,
        read_operation_count: 0,
        write_operation_count: 0,
        has_main_window: false,
        is_accessible: true,
        can_terminate: true, // C# fixture: CanTerminate mirrors IsAccessible
    }
}

/// C# StopPlannerTests.Group helper: single-process app group.
pub fn app_group(key: &str, display_name: &str, has_closeable_window: bool) -> AppGroup {
    let mut p = process(1, 0, display_name);
    p.image_path = Some(format!(r"C:\Apps\{}.exe", display_name));
    p.has_main_window = has_closeable_window;
    AppGroup {
        key: key.to_string(),
        display_name: display_name.to_string(),
        roots: vec![p.clone()],
        processes: vec![p],
        cpu_percent: 0.0,
        working_set_bytes: 0,
            private_bytes: 0,
        read_bytes: 0,
        write_bytes: 0,
        has_closeable_window,
        is_accessible: true,
        can_terminate: true,
    }
}