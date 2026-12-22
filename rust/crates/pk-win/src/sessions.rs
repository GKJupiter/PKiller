//! Logon session enumeration (Phase 3): WTSEnumerateSessionsW for the session list +
//! WTSQuerySessionInformationW(WTSUserName) per session. Per-session CPU/memory totals are
//! aggregated UI-side from the existing process snapshot (grouped by session_id).

use pk_core::model::UserSession;
use windows::core::PWSTR;
use windows::Win32::System::RemoteDesktop::{
    WTSFreeMemory, WTSQuerySessionInformationW, WTSEnumerateSessionsW, WTS_SESSION_INFOW,
    WTSUserName,
};

/// WTS_CONNECTSTATE_CLASS values: Active=0, Connected=1, Disconnected=4, Idle=5.
fn state_label(state: i32) -> &'static str {
    match state {
        0 | 1 => "Active",
        4 | 5 => "Disconnected",
        _ => "Other",
    }
}

pub fn enumerate_sessions() -> Vec<UserSession> {
    // SAFETY: pointers below are owned out-params / SCM-allocated buffers confined to this call.
    unsafe {
        let mut info_ptr: *mut WTS_SESSION_INFOW = std::ptr::null_mut();
        let mut count = 0u32;
        // Version must be 1 — v0 returns E_INVALIDARG (diagnosed on-machine).
        if WTSEnumerateSessionsW(None, 0, 1, &mut info_ptr, &mut count).is_err() {
            return Vec::new();
        }

        let mut out = Vec::with_capacity(count as usize);
        for i in 0..count as usize {
            // SAFETY: info_ptr holds `count` contiguous WTS_SESSION_INFOW entries.
            let s = &*info_ptr.add(i);
            let session_id = s.SessionId;

            // User name is best-effort: sessions without a logon yet return nothing.
            let mut user_ptr: PWSTR = std::mem::zeroed();
            let mut bytes = 0u32;
            let user_name = if WTSQuerySessionInformationW(
                None,
                session_id,
                WTSUserName,
                &mut user_ptr,
                &mut bytes,
            )
            .is_ok()
                && bytes > 0
            {
                let name = user_ptr.to_string().unwrap_or_default();
                // SAFETY: buffer was allocated by the WTS API for this query.
                WTSFreeMemory(user_ptr.as_ptr() as *mut std::ffi::c_void);
                name
            } else {
                String::new()
            };

            out.push(UserSession {
                session_id,
                user_name,
                state: state_label(s.State.0).to_string(),
            });
        }
        // SAFETY: array was allocated by WTSEnumerateSessionsW and is not used afterwards.
        WTSFreeMemory(info_ptr as *mut std::ffi::c_void);
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn smoke_enumerate_sessions() {
        let sessions = enumerate_sessions();
        println!("sessions: {:?}", sessions);
        assert!(!sessions.is_empty(), "at least the current session must exist");
        assert!(sessions.iter().any(|s| s.state == "Active"), "current session should be Active");
    }
}