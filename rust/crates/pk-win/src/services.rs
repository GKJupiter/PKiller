//! Windows service enumeration + control (Phase 3): EnumServicesStatusExW at SC_ENUM_PROCESS_INFO
//! — the only level that carries the host PID — plus per-service QueryServiceConfigW for the start
//! type, and OpenService/ControlService/StartService for the Stop/Start actions. Stop is a
//! confirmation-gated destructive path in the UI; Start is instant (additive). Unelevated by
//! design: access-denied results surface as honest status messages, never auto-elevation.

use pk_core::model::ServiceInfo;
use windows::Win32::System::Services::{
    CloseServiceHandle, ControlService, EnumServicesStatusExW, OpenSCManagerW, OpenServiceW,
    QueryServiceConfigW, SC_ENUM_PROCESS_INFO, SC_MANAGER_CONNECT, SC_MANAGER_ENUMERATE_SERVICE,
    SERVICE_CONTROL_STOP, SERVICE_QUERY_CONFIG, SERVICE_RUNNING, SERVICE_START, SERVICE_STATUS,
    SERVICE_STOP, StartServiceW,
};

/// dwServiceType filter: SERVICE_WIN32_OWN_PROCESS (16) | SERVICE_WIN32_SHARE_PROCESS (32).
const WIN32_TYPES: u32 = 48;
/// dwServiceState filter: SERVICE_STATE_ALL — the API's active/inactive class mask (1|2 per
/// winsvc.h), NOT a bitmask of individual states; anything else is E_INVALIDARG
/// (diagnosed on-machine: u32::MAX and 0 both rejected, 3 works).
const WIN32_STATE_ALL: u32 = 3;

pub fn enumerate_services() -> Vec<ServiceInfo> {
    // SAFETY: buffer ownership and pointer casts are confined to this call.
    unsafe {
        let Ok(scm) = OpenSCManagerW(None, None, SC_MANAGER_ENUMERATE_SERVICE) else {
            return Vec::new(); // no SCM access (rare) — empty tab, not a crash
        };

        let mut needed = 0u32;
        let mut count = 0u32;
        // Pass 1: ask the SCM how large the buffer must be. The Err here is expected
        // (ERROR_MORE_DATA); `needed` is still filled in.
        let _ = EnumServicesStatusExW(
            scm,
            SC_ENUM_PROCESS_INFO,
            windows::Win32::System::Services::ENUM_SERVICE_TYPE(WIN32_TYPES),
            windows::Win32::System::Services::ENUM_SERVICE_STATE(WIN32_STATE_ALL),
            None,
            &mut needed,
            &mut count,
            None,
            windows::core::PCWSTR::default(), // pszGroupname = NULL → no group filter
        );
        if needed == 0 {
            let _ = CloseServiceHandle(scm);
            return Vec::new();
        }

        let mut buf = vec![0u8; needed as usize];
        let res = EnumServicesStatusExW(
            scm,
            SC_ENUM_PROCESS_INFO,
            windows::Win32::System::Services::ENUM_SERVICE_TYPE(WIN32_TYPES),
            windows::Win32::System::Services::ENUM_SERVICE_STATE(WIN32_STATE_ALL),
            Some(&mut buf),
            &mut needed,
            &mut count,
            None,
            windows::core::PCWSTR::default(),
        );
        if res.is_err() {
            let _ = CloseServiceHandle(scm);
            return Vec::new();
        }

        let mut out = Vec::with_capacity(count as usize);
        for i in 0..count as usize {
            // SAFETY: buf holds `count` contiguous entries of this exact layout.
            let e = &*(buf.as_ptr() as *const windows::Win32::System::Services::ENUM_SERVICE_STATUS_PROCESSW)
                .add(i);
            let name = e.lpServiceName.to_string().unwrap_or_default();
            let display_name = e.lpDisplayName.to_string().unwrap_or_default();
            let stype = e.ServiceStatusProcess.dwServiceType.0;
            out.push(ServiceInfo {
                name: name.clone(),
                display_name,
                running: e.ServiceStatusProcess.dwCurrentState == SERVICE_RUNNING,
                pid: e.ServiceStatusProcess.dwProcessId,
                service_type: if stype & 32 != 0 {
                    "Shared".to_string()
                } else if stype & 16 != 0 {
                    "Own process".to_string()
                } else {
                    "Other".to_string()
                },
                start_type: query_start_type(scm, &name),
            });
        }
        // SAFETY: scm opened above; closed only after every per-service config query.
        let _ = CloseServiceHandle(scm);
        out
    }
}

/// dwStartType → label. Delayed-auto-start is not distinguished (its flag lives in a separate
/// QueryServiceConfig2 level); Automatic covers both.
fn start_type_label(t: u32) -> String {
    match t {
        0 => "Boot".to_string(),
        1 => "System".to_string(),
        2 => "Automatic".to_string(),
        3 => "Manual".to_string(),
        4 => "Disabled".to_string(),
        _ => "Unknown".to_string(),
    }
}

/// Per-service start type via QueryServiceConfigW (two-call buffer). Failures degrade to
/// "Unknown" — the enumeration must never lose a service over an optional column.
fn query_start_type(scm: windows::Win32::System::Services::SC_HANDLE, name: &str) -> String {
    // SAFETY: SCM handle and HSTRING outlive the calls; buffers are owned here.
    unsafe {
        let h = windows::core::HSTRING::from(name);
        let Ok(svc) = OpenServiceW(scm, &h, SERVICE_QUERY_CONFIG) else {
            return "Unknown".to_string();
        };
        let mut needed = 0u32;
        // Pass 1 with a NULL buffer: Err (ERROR_MORE_DATA) is expected; `needed` is filled in.
        let _ = QueryServiceConfigW(svc, None, 0, &mut needed);
        let mut result = "Unknown".to_string();
        if needed > 0 {
            let mut buf = vec![0u8; needed as usize];
            let ok = QueryServiceConfigW(
                svc,
                Some(buf.as_mut_ptr() as *mut windows::Win32::System::Services::QUERY_SERVICE_CONFIGW),
                needed,
                &mut needed,
            )
            .is_ok();
            if ok {
                // SAFETY: buf is `needed` bytes of QUERY_SERVICE_CONFIGW per the API contract.
                let cfg = &*(buf.as_ptr() as *const windows::Win32::System::Services::QUERY_SERVICE_CONFIGW);
                result = start_type_label(cfg.dwStartType.0);
            }
        }
        let _ = CloseServiceHandle(svc);
        result
    }
}

/// Friendly message for a failed service call: elevation is the overwhelmingly common cause
/// (PRKiller never auto-elevates), so it gets an explicit hint; everything else keeps the
/// system message + code.
fn svc_err(e: windows::core::Error) -> String {
    if e.code().0 == 0x8007_0005u32 as i32 || e.to_string().contains("denied") {
        "Access denied — PRKiller runs unelevated; run it as administrator for this action.".to_string()
    } else {
        format!("{} (code 0x{:X}).", e, e.code().0)
    }
}

/// Stop a service (SERVICE_CONTROL_STOP). Asynchronous by design: the SCM reports acceptance;
/// the list refresh shows the state landing. Confirmation-gated in the UI.
pub fn stop_service(name: &str) -> Result<(), String> {
    // SAFETY: handles and HSTRING outlive the calls within this block.
    unsafe {
        let scm = OpenSCManagerW(None, None, SC_MANAGER_CONNECT).map_err(svc_err)?;
        let h = windows::core::HSTRING::from(name);
        let svc = match OpenServiceW(scm, &h, SERVICE_STOP) {
            Ok(s) => s,
            Err(e) => {
                let _ = CloseServiceHandle(scm);
                return Err(svc_err(e));
            }
        };
        let mut status = SERVICE_STATUS::default();
        let res = ControlService(svc, SERVICE_CONTROL_STOP, &mut status);
        let _ = CloseServiceHandle(svc);
        let _ = CloseServiceHandle(scm);
        res.map_err(svc_err)
    }
}

/// Start a service (StartServiceW with no arguments). Instant/additive in the UI.
pub fn start_service(name: &str) -> Result<(), String> {
    // SAFETY: handles and HSTRING outlive the calls within this block.
    unsafe {
        let scm = OpenSCManagerW(None, None, SC_MANAGER_CONNECT).map_err(svc_err)?;
        let h = windows::core::HSTRING::from(name);
        let svc = match OpenServiceW(scm, &h, SERVICE_START) {
            Ok(s) => s,
            Err(e) => {
                let _ = CloseServiceHandle(scm);
                return Err(svc_err(e));
            }
        };
        let res = StartServiceW(svc, None);
        let _ = CloseServiceHandle(svc);
        let _ = CloseServiceHandle(scm);
        res.map_err(svc_err)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn smoke_enumerate_services() {
        let services = enumerate_services();
        println!("services: {}", services.len());
        assert!(services.len() > 50, "expected a healthy service count, got {}", services.len());
        assert!(services.iter().any(|s| s.running), "expected at least one running service");
    }
}