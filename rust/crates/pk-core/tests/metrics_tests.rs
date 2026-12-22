//! Ported from tests\PKiller.Tests\MetricsTests.cs.

mod common;

use pk_core::cpu_sampler::CpuSampler;
use pk_core::grouper::AppGrouper;
use pk_core::metrics::MetricsAggregator;

#[test]
fn app_row_aggregates_cpu_memory_and_io_over_included_children() {
    let mut a = common::process(10, 4, "app");
    a.image_path = Some(r"C:\Apps\app.exe".to_string());
    a.working_set_bytes = 100 * 1024 * 1024;
    a.cpu_percent = 2.5;
    a.read_bytes = 1000;
    a.write_bytes = 500;
    a.has_main_window = true;

    let mut b = common::process(11, 10, "app");
    b.image_path = Some(r"C:\Apps\app.exe".to_string());
    b.working_set_bytes = 40 * 1024 * 1024;
    b.cpu_percent = 1.5;
    b.read_bytes = 200;
    b.write_bytes = 100;

    let mut c = common::process(12, 10, "app");
    c.image_path = Some(r"C:\Apps\app.exe".to_string());
    c.working_set_bytes = 10 * 1024 * 1024;
    c.cpu_percent = 0.5;
    c.read_bytes = 50;
    c.write_bytes = 25;

    let groups = AppGrouper::default().group(&[a, b, c], 1);
    assert_eq!(groups.len(), 1);
    let g = &groups[0];
    assert!((g.cpu_percent - 4.5).abs() < 1e-9);
    assert_eq!(g.working_set_bytes, 150 * 1024 * 1024);
    assert_eq!(g.read_bytes, 1250);
    assert_eq!(g.write_bytes, 625);
}

#[test]
fn working_set_is_reported_in_megabytes() {
    assert!((MetricsAggregator::working_set_mb(150 * 1024 * 1024) - 150.0).abs() < 1e-9);
}

#[test]
fn group_is_marked_unavailable_when_any_child_cannot_be_accessed() {
    let mut a = common::process(10, 4, "app");
    a.image_path = Some(r"C:\Apps\app.exe".to_string());
    a.has_main_window = true;
    a.is_accessible = false;
    a.can_terminate = false;

    let b = common::process(11, 10, "app");

    let groups = AppGrouper::default().group(&[a, b], 1);
    assert_eq!(groups.len(), 1);
    assert!(!groups[0].is_accessible);
}

#[test]
fn closeable_window_flag_comes_from_any_process_in_the_group() {
    let a = common::process(10, 4, "app"); // no window
    let mut b = common::process(11, 10, "app");
    b.has_main_window = true;

    let groups = AppGrouper::default().group(&[a, b], 1);
    assert_eq!(groups.len(), 1);
    assert!(groups[0].has_closeable_window);
}

#[test]
fn cpu_is_normalised_to_whole_machine_capacity() {
    // 8 logical processors. One process busy for 1s of CPU time over a 1s window = 12.5% of the machine.
    let mut sampler = CpuSampler::new(8);
    let baseline = common::process(10, 4, "app");
    sampler.sample(std::slice::from_ref(&baseline), 1.0);

    let mut second = baseline.clone();
    second.kernel_time_ticks = 5_000_000;
    second.user_time_ticks = 5_000_000;
    let sampled = sampler.sample(std::slice::from_ref(&second), 1.0);

    assert!((sampled[0].cpu_percent - 12.5).abs() < 1e-3);
}

#[test]
fn process_using_multiple_cores_is_normalised_to_whole_machine_capacity() {
    let mut sampler = CpuSampler::new(8);
    let baseline = common::process(10, 4, "app");
    sampler.sample(std::slice::from_ref(&baseline), 1.0);

    // Four cores fully busy for one second use half of an eight-core machine's capacity.
    let mut second = baseline.clone();
    second.kernel_time_ticks = 20_000_000;
    second.user_time_ticks = 20_000_000;
    let sampled = sampler.sample(std::slice::from_ref(&second), 1.0);

    assert!((sampled[0].cpu_percent - 50.0).abs() < 1e-3);
}

#[test]
fn process_cpu_never_exceeds_one_hundred_percent() {
    let mut sampler = CpuSampler::new(8);
    let baseline = common::process(10, 4, "app");
    sampler.sample(std::slice::from_ref(&baseline), 1.0);

    // More than eight seconds of process CPU in a one-second window is an inconsistent sample.
    let mut second = baseline.clone();
    second.kernel_time_ticks = 100_000_000;
    let sampled = sampler.sample(std::slice::from_ref(&second), 1.0);

    assert!((sampled[0].cpu_percent - 100.0).abs() < 1e-9);
    assert!((0.0..=100.0).contains(&sampled[0].cpu_percent));
}

#[test]
fn app_cpu_aggregates_children_but_never_exceeds_one_hundred_percent() {
    let mut a = common::process(10, 4, "app");
    a.image_path = Some(r"C:\Apps\app.exe".to_string());
    a.cpu_percent = 80.0;
    a.has_main_window = true;

    let mut b = common::process(11, 10, "app");
    b.image_path = Some(r"C:\Apps\app.exe".to_string());
    b.cpu_percent = 80.0;

    let groups = AppGrouper::default().group(&[a, b], 1);
    assert_eq!(groups.len(), 1);
    let g = &groups[0];
    assert!((g.cpu_percent - 100.0).abs() < 1e-9);
    assert!((0.0..=100.0).contains(&g.cpu_percent));
    assert_eq!(g.processes[0].cpu_percent, 80.0);
    assert_eq!(g.processes[1].cpu_percent, 80.0);
}

#[test]
fn first_sample_has_no_baseline_so_cpu_is_zero() {
    let mut sampler = CpuSampler::new(4);
    let mut p = common::process(10, 4, "app");
    p.kernel_time_ticks = 100_000;
    p.user_time_ticks = 100_000;
    let sampled = sampler.sample(std::slice::from_ref(&p), 1.0);
    assert_eq!(sampled[0].cpu_percent, 0.0);
}

#[test]
fn reset_after_pause_prevents_a_spike_from_stale_baseline() {
    let mut sampler = CpuSampler::new(4);
    let first = common::process(10, 4, "app");
    sampler.sample(std::slice::from_ref(&first), 1.0);

    let mut second = first.clone();
    second.kernel_time_ticks = 40_000;
    second.user_time_ticks = 40_000;
    sampler.sample(std::slice::from_ref(&second), 10.0);

    // After a pause the baseline is dropped, so the next sample reports 0 rather than the whole gap.
    sampler.reset();
    let mut third = second.clone();
    third.kernel_time_ticks = 80_000;
    third.user_time_ticks = 80_000;
    let sampled = sampler.sample(std::slice::from_ref(&third), 1.0);
    assert_eq!(sampled[0].cpu_percent, 0.0);
}