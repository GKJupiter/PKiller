//! pk-core — pure process-listing logic ported 1:1 from PKiller.Core (C#).
//!
//! Behavior spec lives in `..\..\PKiller-PLAN.md`; the C# test suite under
//! `..\..\tests\PKiller.Tests` is the acceptance criteria for this port.
//! No dependencies, no I/O: everything here is deterministic and testable.

pub mod classifier;
pub mod cpu_sampler;
pub mod grouper;
pub mod metrics;
pub mod model;
pub mod presenter;
pub mod stop_planner;

pub use classifier::ProcessClassifier;
pub use cpu_sampler::CpuSampler;
pub use grouper::AppGrouper;
pub use model::tree_order;
pub use model::subtree_pids;
pub use metrics::MetricsAggregator;
pub use model::{
    AppGroup, AppStopTarget, GracefulCloseSession, OutcomeStatus, ProcessIdentity, ProcessInfo,
    Resolution, ResolutionStatus, ServiceInfo, SortDirection, SortMetric, SortOrder, StartupEntry,
    StopAction, StopOutcome, UserSession,
};
pub use presenter::ProcessListPresenter;
pub use stop_planner::StopPlanner;