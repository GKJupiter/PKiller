//! Aggregates app-level metrics over the processes included in a group.
//! Ported from PKiller.Core\Services\MetricsAggregator.cs.

use crate::model::{AppGroup, ProcessInfo};

#[derive(Clone, Copy, Debug, Default)]
pub struct MetricsAggregator;

impl MetricsAggregator {
    pub fn build(
        &self,
        key: &str,
        display_name: &str,
        processes: Vec<ProcessInfo>,
        roots: Vec<ProcessInfo>,
    ) -> AppGroup {
        let mut cpu_percent = 0.0f64;
        let mut working_set_bytes = 0i64;
        let mut read_bytes = 0i64;
        let mut write_bytes = 0i64;
        let mut private_bytes = 0i64;
        let mut has_closeable_window = false;
        let mut is_accessible = true;
        let mut can_terminate = true;

        for process in &processes {
            cpu_percent += process.cpu_percent;
            // C# used `checked` arithmetic (throws on overflow); Rust saturates instead —
            // i64 bytes cannot realistically overflow, and a saturated total beats a panic.
            working_set_bytes = working_set_bytes.saturating_add(process.working_set_bytes);
            read_bytes = read_bytes.saturating_add(process.read_bytes);
            write_bytes = write_bytes.saturating_add(process.write_bytes);
            private_bytes = private_bytes.saturating_add(process.private_bytes);
            has_closeable_window |= process.has_main_window;
            is_accessible &= process.is_accessible;
            can_terminate &= process.can_terminate;
        }

        AppGroup {
            key: key.to_string(),
            display_name: display_name.to_string(),
            roots,
            processes,
            cpu_percent: cpu_percent.clamp(0.0, 100.0),
            working_set_bytes,
            read_bytes,
            write_bytes,
            private_bytes,
            has_closeable_window,
            is_accessible,
            can_terminate,
        }
    }

    pub fn working_set_mb(bytes: i64) -> f64 {
        bytes as f64 / 1024.0 / 1024.0
    }
}