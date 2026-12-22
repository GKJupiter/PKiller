//! Timing + sanity probe for the Phase-3 one-shot data sources (dev tool, not shipped).
use std::time::Instant;

fn main() {
    let t = Instant::now();
    let s = pk_win::startup::enumerate_startup();
    let enabled = s.iter().filter(|e| e.enabled).count();
    println!(
        "startup: {} entries in {:?} (enabled={} disabled={})",
        s.len(),
        t.elapsed(),
        enabled,
        s.len() - enabled
    );

    let t2 = Instant::now();
    let v = pk_win::services::enumerate_services();
    let running = v.iter().filter(|x| x.running).count();
    println!(
        "services: {} in {:?} (running={})",
        v.len(),
        t2.elapsed(),
        running
    );
    let mut types: std::collections::BTreeMap<&str, usize> = Default::default();
    for x in &v {
        *types.entry(x.start_type.as_str()).or_default() += 1;
    }
    println!("start types: {:?}", types);

    // Diagnose the QueryServiceConfig path on one service.
    if let Some(first) = v.first() {
        use windows::Win32::System::Services::*;
        unsafe {
            let scm = OpenSCManagerW(None, None, SC_MANAGER_CONNECT);
            match scm {
                Ok(scm) => {
                    let h = windows::core::HSTRING::from(first.name.as_str());
                    match OpenServiceW(scm, &h, SERVICE_QUERY_CONFIG) {
                        Ok(svc) => {
                            let mut needed = 0u32;
                            let r1 = QueryServiceConfigW(svc, None, 0, &mut needed);
                            println!(
                                "diag '{}': open=ok pass1={:?} needed={}",
                                first.name,
                                r1.as_ref().err().map(|e| e.code()),
                                needed
                            );
                            if needed > 0 {
                                let mut buf = vec![0u8; needed as usize];
                                let r2 = QueryServiceConfigW(
                                    svc,
                                    Some(buf.as_mut_ptr() as *mut QUERY_SERVICE_CONFIGW),
                                    needed,
                                    &mut needed,
                                );
                                println!("diag pass2={:?} needed_after={}", r2.as_ref().err().map(|e| e.code()), needed);
                                if r2.is_ok() {
                                    let cfg = &*(buf.as_ptr() as *const QUERY_SERVICE_CONFIGW);
                                    println!("diag dwStartType={}", cfg.dwStartType.0);
                                }
                            }
                            let _ = CloseServiceHandle(svc);
                        }
                        Err(e) => println!("diag '{}': open FAILED {:?}", first.name, e),
                    }
                    let _ = CloseServiceHandle(scm);
                }
                Err(e) => println!("diag: SCM open FAILED {:?}", e),
            }
        }
    }

    let t3 = Instant::now();
    let u = pk_win::sessions::enumerate_sessions();
    println!("sessions: {} in {:?}", u.len(), t3.elapsed());
}