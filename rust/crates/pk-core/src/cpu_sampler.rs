//! CPU usage normalised to total machine capacity. Ported from PKiller.Core\Services\CpuSampler.cs.
//! A single logical processor at full tilt reports 100 / logical_processor_count, so the whole
//! machine busy is 100%.

use std::collections::HashMap;

use crate::model::{ProcessIdentity, ProcessInfo};

/// Windows process CPU times are in 100 ns units.
const TICKS_PER_SECOND: f64 = 10_000_000.0;

pub struct CpuSampler {
    logical_processor_count: usize,
    previous: HashMap<ProcessIdentity, (i64, i64)>,
    next: HashMap<ProcessIdentity, (i64, i64)>,
}

impl CpuSampler {
    pub fn new(logical_processor_count: i32) -> Self {
        CpuSampler {
            logical_processor_count: (logical_processor_count as usize).max(1),
            previous: HashMap::new(),
            next: HashMap::new(),
        }
    }

    pub fn logical_processor_count(&self) -> usize {
        self.logical_processor_count
    }

    /// Zero-allocation tick path: rewrites `cpu_percent` in place on a snapshot the caller owns.
    /// This is what pk-app should call once per second; `sample` below exists for tests and any
    /// caller that needs the C#-style returned list.
    pub fn sample_in_place(&mut self, snapshot: &mut [ProcessInfo], elapsed_seconds: f64) {
        self.next.clear();
        self.next.reserve(snapshot.len());

        for process in snapshot.iter_mut() {
            let identity = process.identity();
            let previous = if !elapsed_seconds.is_finite() || elapsed_seconds <= 0.0 {
                None
            } else {
                self.previous.get(&identity).copied()
            };

            match previous {
                Some((prev_kernel, prev_user)) => {
                    // Counters can look negative after a wrap, so clamp (same as C#).
                    let mut delta_ticks =
                        process.kernel_time_ticks - prev_kernel + (process.user_time_ticks - prev_user);
                    if delta_ticks < 0 {
                        delta_ticks = 0;
                    }

                    let busy_seconds = delta_ticks as f64 / TICKS_PER_SECOND;
                    let capacity_seconds = elapsed_seconds * self.logical_processor_count as f64;
                    process.cpu_percent = if capacity_seconds <= 0.0 || !busy_seconds.is_finite() {
                        0.0
                    } else {
                        ((busy_seconds / capacity_seconds) * 100.0).clamp(0.0, 100.0)
                    };
                }
                // First-seen processes (or invalid elapsed) report 0 because there is no baseline.
                None => process.cpu_percent = 0.0,
            }

            self.next.insert(identity, (process.kernel_time_ticks, process.user_time_ticks));
        }

        std::mem::swap(&mut self.previous, &mut self.next);
    }

    /// C#-style API: returns a new list with `cpu_percent` filled in. First-seen processes report 0.
    pub fn sample(&mut self, snapshot: &[ProcessInfo], elapsed_seconds: f64) -> Vec<ProcessInfo> {
        let mut result = snapshot.to_vec();
        self.sample_in_place(&mut result, elapsed_seconds);
        result
    }

    /// Drop the baseline so a pause/resume does not produce a spike from stale data.
    pub fn reset(&mut self) {
        self.previous.clear();
    }
}