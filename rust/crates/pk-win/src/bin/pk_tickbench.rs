//! pk-tickbench — measures the full 1 Hz pipeline (enumerate → sample → group → sort) with the
//! same metrics used for the C# PKiller and Windows Task Manager baselines:
//!   working set, private bytes, sustained CPU % of one core, per-tick pipeline cost.
//!
//! Usage: pk-tickbench [--seconds 20]

use std::time::{Duration, Instant};

use pk_core::{CpuSampler, ProcessListPresenter, SortOrder};
use pk_win::SnapshotSource;

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let seconds: u64 = args
        .iter()
        .position(|a| a == "--seconds")
        .and_then(|i| args.get(i + 1).and_then(|v| v.parse().ok()))
        .unwrap_or(20);

    let mut source = SnapshotSource::new();
    let mut sampler = CpuSampler::new(source.logical_processor_count() as i32);
    let presenter = ProcessListPresenter::default();

    println!(
        "session={} logical_processors={}",
        source.current_session_id(),
        source.logical_processor_count()
    );

    let start = Instant::now();
    let mut snapshot = Vec::new();
    let mut pipeline_ms: Vec<f64> = Vec::new();
    let mut process_counts: Vec<usize> = Vec::new();
    let mut group_counts: Vec<usize> = Vec::new();
    let mut tick = 0u64;

    while start.elapsed().as_secs() < seconds {
        let tick_start = Instant::now();

        source.read_for_display_into(&mut snapshot);
        sampler.sample_in_place(&mut snapshot, 1.0);
        let groups =
            presenter.present(&snapshot, source.current_session_id(), None, SortOrder::DEFAULT);

        // Touch the results so nothing is optimised away.
        let total_ws: i64 = groups.iter().map(|g| g.working_set_bytes).sum();
        std::hint::black_box(&total_ws);

        pipeline_ms.push(tick_start.elapsed().as_secs_f64() * 1000.0);
        process_counts.push(snapshot.len());
        group_counts.push(groups.len());
        tick += 1;

        // Hold the 1 Hz cadence: sleep out whatever is left of the second.
        let elapsed = tick_start.elapsed();
        if elapsed < Duration::from_secs(1) {
            std::thread::sleep(Duration::from_secs(1) - elapsed);
        }
    }

    let wall = start.elapsed().as_secs_f64();
    pipeline_ms.sort_by(|a, b| a.partial_cmp(b).unwrap());
    let median = pipeline_ms[pipeline_ms.len() / 2];
    let p95_idx = ((pipeline_ms.len() as f64) * 0.95).min(pipeline_ms.len() as f64 - 1.0) as usize;
    let p95 = pipeline_ms[p95_idx];
    let max = *pipeline_ms.last().unwrap();

    // Self-process metrics — identical method to the C#/Task Manager baselines.
    let (working_set_mb, private_mb, cpu_pct) = self_metrics(wall);

    println!("ticks={tick} wall_s={wall:.1}");
    println!(
        "processes listed: min={} max={} last={}",
        process_counts.iter().min().unwrap(),
        process_counts.iter().max().unwrap(),
        process_counts.last().unwrap()
    );
    println!("app groups: last={}", group_counts.last().unwrap());
    println!("pipeline per tick (ms): median={median:.2} p95={p95:.2} max={max:.2}");
    println!(
        "self: working_set_MB={working_set_mb:.1} private_MB={private_mb:.1} cpu_pct_of_one_core={cpu_pct:.2}"
    );
}

/// Working set + private bytes + CPU% of one core for this process, same numbers the C# and
/// Task Manager baselines were measured with.
fn self_metrics(wall_seconds: f64) -> (f64, f64, f64) {
    use windows::Win32::Foundation::FILETIME;
    use windows::Win32::System::ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS_EX};
    use windows::Win32::System::Threading::{GetCurrentProcess, GetProcessTimes};

    let (ws_mb, private_mb) = unsafe {
        let h = GetCurrentProcess();
        let mut pmc = PROCESS_MEMORY_COUNTERS_EX {
            cb: std::mem::size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32,
            ..Default::default()
        };
        if GetProcessMemoryInfo(
            h,
            std::ptr::addr_of_mut!(pmc).cast(),
            std::mem::size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32,
        )
        .is_ok()
        {
            (
                pmc.WorkingSetSize as f64 / 1024.0 / 1024.0,
                pmc.PrivateUsage as f64 / 1024.0 / 1024.0,
            )
        } else {
            (0.0, 0.0)
        }
    };

    let cpu_pct = unsafe {
        let h = GetCurrentProcess();
        let mut creation = FILETIME::default();
        let mut exit = FILETIME::default();
        let mut kernel = FILETIME::default();
        let mut user = FILETIME::default();
        if GetProcessTimes(h, &mut creation, &mut exit, &mut kernel, &mut user).is_ok() {
            let to_ticks = |ft: FILETIME| {
                ((ft.dwHighDateTime as i64) << 32) | ft.dwLowDateTime as i64
            };
            let busy_seconds = (to_ticks(kernel) + to_ticks(user)) as f64 / 10_000_000.0;
            if wall_seconds > 0.0 {
                (busy_seconds / wall_seconds) * 100.0
            } else {
                0.0
            }
        } else {
            0.0
        }
    };

    (ws_mb, private_mb, cpu_pct) // pseudo-handle: never closed
}