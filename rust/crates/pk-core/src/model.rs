//! Data model — ported from PKiller.Core\Model (C#).

/// Fingerprint used to prove a PID still refers to the same process instance.
/// Windows reuses PIDs once a process exits, so identity is (pid, start time, name).
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct ProcessIdentity {
    pub pid: i32,
    /// Windows FILETIME in 100 ns ticks since 1601-01-01. `i64::MIN` marks an unknown start time
    /// (the C# version used `DateTimeOffset.MinValue` as its sentinel).
    pub start_time_ticks: i64,
    pub name: String,
}

impl ProcessIdentity {
    /// C# `SameInstance`: pid and start time equal, name compared case-insensitively.
    /// Cold path (stop actions), so the Unicode-correct lowercase comparison is fine here.
    pub fn same_instance(&self, other: &ProcessIdentity) -> bool {
        self.pid == other.pid
            && self.start_time_ticks == other.start_time_ticks
            && self.name.to_lowercase() == other.name.to_lowercase()
    }
}

/// A single sampled process instance.
#[derive(Clone, Debug, PartialEq)]
pub struct ProcessInfo {
    pub pid: i32,
    pub parent_pid: i32,
    pub name: String,
    /// `None` when the image path is not readable (process owned by another user).
    pub image_path: Option<String>,
    pub session_id: i32,
    pub start_time_ticks: i64,
    pub working_set_bytes: i64,
    /// Raw CPU time counters in 100 ns units, used to compute the normalised sample.
    pub kernel_time_ticks: i64,
    pub user_time_ticks: i64,
    /// Normalised to total machine capacity: 100% means the whole machine, not one logical processor.
    pub cpu_percent: f64,
    /// Process-level read/write accounting, not physical-disk-only bytes.
    pub read_bytes: i64,
    pub write_bytes: i64,
    pub read_operation_count: i64,
    pub write_operation_count: i64,
    pub has_main_window: bool,
    /// False when one or more process metrics are unavailable.
    pub is_accessible: bool,
    /// Whether this process can be safely targeted for termination without elevation.
    pub can_terminate: bool,
}

impl ProcessInfo {
    pub fn identity(&self) -> ProcessIdentity {
        ProcessIdentity {
            pid: self.pid,
            start_time_ticks: self.start_time_ticks,
            name: self.name.clone(),
        }
    }

    /// C# `GroupKey`: (image path ?? name), lowercased.
    pub fn group_key(&self) -> String {
        self.image_path.as_deref().unwrap_or(&self.name).to_lowercase()
    }
}

/// An app row: one app and the process tree that belongs to it.
#[derive(Clone, Debug)]
pub struct AppGroup {
    pub key: String,
    pub display_name: String,
    /// Root processes of the app (a group can hold more than one tree, e.g. two launched instances).
    pub roots: Vec<ProcessInfo>,
    /// Roots first, then their descendants.
    pub processes: Vec<ProcessInfo>,
    pub cpu_percent: f64,
    pub working_set_bytes: i64,
    pub read_bytes: i64,
    pub write_bytes: i64,
    pub has_closeable_window: bool,
    pub is_accessible: bool,
    pub can_terminate: bool,
}

impl AppGroup {
    pub fn process_count(&self) -> usize {
        self.processes.len()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SortMetric {
    Name,
    Cpu,
    Memory,
    Read,
    Write,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SortDirection {
    Ascending,
    Descending,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SortOrder {
    pub metric: SortMetric,
    pub direction: SortDirection,
}

impl SortOrder {
    /// Default sort required by the brief: highest memory first.
    pub const DEFAULT: SortOrder = SortOrder {
        metric: SortMetric::Memory,
        direction: SortDirection::Descending,
    };
}

/// A stop target captured at selection time. The identities are fingerprints, so a delayed action
/// can never hit a process that reused a PID after the original app exited.
#[derive(Clone, Debug)]
pub struct AppStopTarget {
    pub key: String,
    pub display_name: String,
    pub processes: Vec<ProcessIdentity>,
}

impl AppStopTarget {
    pub fn from_group(group: &AppGroup) -> Self {
        AppStopTarget {
            key: group.key.clone(),
            display_name: group.display_name.clone(),
            processes: group.processes.iter().map(ProcessInfo::identity).collect(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StopAction {
    /// Ask the app's windows to close politely.
    GracefulClose,
    /// Terminate the process tree without a chance to save.
    ForceStop,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResolutionStatus {
    Running,
    /// The process instance we targeted is gone.
    Exited,
    /// The PID now belongs to a different process instance (PID reuse).
    StalePid,
    /// The instance cannot be verified, so nothing is acted on.
    Unverifiable,
}

#[derive(Clone, Debug)]
pub struct Resolution {
    pub requested: ProcessIdentity,
    pub status: ResolutionStatus,
    pub process: Option<ProcessInfo>,
}

impl Resolution {
    pub fn exited(identity: ProcessIdentity) -> Self {
        Resolution { requested: identity, status: ResolutionStatus::Exited, process: None }
    }
    pub fn stale(identity: ProcessIdentity, current: ProcessInfo) -> Self {
        Resolution { requested: identity, status: ResolutionStatus::StalePid, process: Some(current) }
    }
    pub fn running(identity: ProcessIdentity, current: ProcessInfo) -> Self {
        Resolution { requested: identity, status: ResolutionStatus::Running, process: Some(current) }
    }
    pub fn unverifiable(identity: ProcessIdentity, current: ProcessInfo) -> Self {
        Resolution { requested: identity, status: ResolutionStatus::Unverifiable, process: Some(current) }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OutcomeStatus {
    /// A close request was delivered to a window.
    CloseRequested,
    /// Process exited as a result of the close request.
    Closed,
    Terminated,
    AlreadyExited,
    /// Skipped because the PID was reused by an unrelated process.
    SkippedStalePid,
    /// Skipped because the process instance could not be verified.
    SkippedUnverified,
    /// Process is owned by another user or requires elevation.
    AccessDenied,
    CloseFailed,
    TerminateFailed,
}

#[derive(Clone, Debug)]
pub struct StopOutcome {
    pub identity: ProcessIdentity,
    pub status: OutcomeStatus,
    pub message: String,
}

impl StopOutcome {
    /// True when the app was not actually stopped — never report a successful stop for these.
    pub fn did_not_stop(&self) -> bool {
        matches!(
            self.status,
            OutcomeStatus::AlreadyExited
                | OutcomeStatus::SkippedStalePid
                | OutcomeStatus::SkippedUnverified
                | OutcomeStatus::AccessDenied
                | OutcomeStatus::CloseFailed
                | OutcomeStatus::TerminateFailed
        )
    }
}

#[derive(Clone, Debug)]
pub struct GracefulCloseSession {
    pub target: AppStopTarget,
    pub outcomes: Vec<StopOutcome>,
    pub still_running: Vec<ProcessIdentity>,
}

impl GracefulCloseSession {
    /// Apps that did not close within the grace window and can now be force-stopped.
    pub fn offers_force_stop(&self) -> bool {
        !self.still_running.is_empty()
    }
}

// ---------- Phase 3 tab data sources (produced by pk-win, consumed by the UI) ----------

/// One startup program from a Run key or a Startup folder. The `enabled` flag reflects the
/// per-user StartupApproved state Task Manager writes (byte0 0x02 = disabled, 0x03 = enabled);
/// toggling it is a reversible registry write, instant like Task Manager's own switch.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StartupEntry {
    /// Value name (Run keys) or file stem (Startup folders).
    pub name: String,
    /// Command line / file path executed at logon.
    pub command: String,
    /// Where it was found: "HKLM", "HKLM (32-bit)", "HKCU", "Startup folder".
    pub location: String,
    /// StartupApproved state; true when never touched (runs by default). Folder entries are
    /// always true — their approval keying is unreliable, so the UI hides their toggle.
    pub enabled: bool,
}

/// One Windows service from EnumServicesStatusExW(SC_ENUM_PROCESS_INFO).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ServiceInfo {
    /// Service key name (e.g. "WinDefend").
    pub name: String,
    /// Human-readable display name.
    pub display_name: String,
    /// True when dwCurrentState == SERVICE_RUNNING.
    pub running: bool,
    /// Host process id; 0 when stopped or hosted in a shared svchost we did not resolve.
    pub pid: u32,
    /// "Own process" / "Shared" / "Other" — from dwServiceType.
    pub service_type: String,
    /// "Automatic" / "Manual" / "Disabled" / "Boot" / "System" / "Unknown" — from
    /// QueryServiceConfigW's dwStartType (delayed-auto is not distinguished; the flag lives
    /// in a separate config level).
    pub start_type: String,
}

/// One logon session from WTSEnumerateSessionsW + WTSQuerySessionInformationW(WTSUserName).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UserSession {
    pub session_id: u32,
    /// Account name; empty when the session has no user logged on yet.
    pub user_name: String,
    /// "Active" / "Disconnected" / "Other" — mapped from WTS_CONNECTSTATE_CLASS.
    pub state: String,
}