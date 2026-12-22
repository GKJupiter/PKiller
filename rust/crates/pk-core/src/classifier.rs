//! Decides which processes belong in the app list. Ported from PKiller.Core\Services\ProcessClassifier.cs.
//! Only processes in the current signed-in session are shown; Windows services and core system
//! processes are excluded.

/// All 20 names are pure ASCII, so `eq_ignore_ascii_case` is exactly C#'s
/// `HashSet<string>(StringComparer.OrdinalIgnoreCase)` for this data set.
const CORE_SYSTEM_NAMES: [&str; 20] = [
    "system",
    "registry",
    "smss",
    "csrss",
    "svchost",
    "services",
    "wininit",
    "winlogon",
    "lsass",
    "logonui",
    "fontdrvhost",
    "memory compression",
    "dwm",
    "taskhostw",
    "runtimebroker",
    "shellexperiencehost",
    "startmenuexperiencehost",
    "searchhost",
    "sihost",
    "ctfmon",
];

#[derive(Clone, Copy, Debug, Default)]
pub struct ProcessClassifier;

impl ProcessClassifier {
    /// Known services are outside the interactive session. Negative (unknown) session IDs remain
    /// visible but unavailable — they are NOT treated as services.
    pub fn is_service(&self, session_id: i32, current_session_id: i32) -> bool {
        session_id >= 0 && session_id != current_session_id
    }

    pub fn is_core_system_process(&self, name: &str) -> bool {
        CORE_SYSTEM_NAMES.iter().any(|core| core.eq_ignore_ascii_case(name))
    }

    pub fn is_included(&self, name: &str, session_id: i32, current_session_id: i32) -> bool {
        !self.is_service(session_id, current_session_id) && !self.is_core_system_process(name)
    }
}