//! Ported from tests\PKiller.Tests\AppGrouperTests.cs + TestFixtures.cs (Fixture helper).

use pk_core::classifier::ProcessClassifier;
use pk_core::grouper::AppGrouper;
use pk_core::metrics::MetricsAggregator;
use pk_core::model::ProcessInfo;

/// Mirrors C# Fixture.Process defaults: start time = 2026-01-01T00:00:00Z + pid seconds,
/// CanTerminate mirrors IsAccessible.
fn fixture_process(
    pid: i32,
    parent_pid: i32,
    name: &str,
    image_path: Option<&str>,
    session_id: i32,
    has_main_window: bool,
    is_accessible: bool,
) -> ProcessInfo {
    // 2026-01-01T00:00:00Z in FILETIME ticks (100 ns since 1601-01-01).
    const BASE_TICKS: i64 = 17_407_948_800_000_000; // arbitrary fixed epoch for tests
    ProcessInfo {
        pid,
        parent_pid,
        name: name.to_string(),
        image_path: image_path.map(str::to_string),
        session_id,
        start_time_ticks: BASE_TICKS + i64::from(pid) * 10_000_000,
        working_set_bytes: 0,
            private_bytes: 0,
        kernel_time_ticks: 0,
        user_time_ticks: 0,
        cpu_percent: 0.0,
        read_bytes: 0,
        write_bytes: 0,
        read_operation_count: 0,
        write_operation_count: 0,
        has_main_window,
        is_accessible,
        can_terminate: is_accessible,
    }
}

fn p(pid: i32, parent: i32, name: &str, path: &str) -> ProcessInfo {
    fixture_process(pid, parent, name, Some(path), 1, false, true)
}

fn grouper() -> AppGrouper {
    AppGrouper::default()
}

#[test]
fn name_and_session_classifier_matches_process_classification() {
    // [InlineData("notepad", 1, 1, true)] etc. — both overloads must agree.
    let cases = [
        ("notepad", 1, 1, true),
        ("notepad", 2, 1, false),
        ("svchost", 1, 1, false),
        ("notepad", -1, 1, true),
    ];
    let classifier = ProcessClassifier::default();
    for (name, session_id, current, expected) in cases {
        let process = fixture_process(10, 4, name, None, session_id, false, true);
        assert_eq!(expected, classifier.is_included(&process.name, process.session_id, current), "{name} session {session_id}");
        assert_eq!(expected, classifier.is_included(name, session_id, current));
    }
    let _ = MetricsAggregator::default(); // keep import meaningful if aggregator moves
}

#[test]
fn groups_processes_under_their_app_root() {
    let snapshot = [
        fixture_process(10, 4, "chrome", Some(r"C:\Apps\chrome.exe"), 1, true, true),
        p(11, 10, "chrome", r"C:\Apps\chrome.exe"),
        p(12, 10, "chrome", r"C:\Apps\chrome.exe"),
    ];
    let groups = grouper().group(&snapshot, 1);
    assert_eq!(groups.len(), 1);
    let group = &groups[0];
    assert_eq!(group.display_name, "chrome");
    assert_eq!(group.roots.len(), 1);
    assert_eq!(group.process_count(), 3);
    assert_eq!(group.roots[0].pid, 10);
}

#[test]
fn apps_launched_by_an_excluded_parent_become_their_own_root() {
    // Foreground apps launched by the Windows shell are separate app rows, not children of Explorer.
    let snapshot = [
        fixture_process(4, 0, "explorer", Some(r"C:\Windows\Explorer.EXE"), 1, true, true),
        fixture_process(20, 4, "widget", Some(r"C:\Apps\widget.exe"), 1, true, true),
        p(21, 20, "widget", r"C:\Apps\widget.exe"),
    ];
    let groups = grouper().group(&snapshot, 1);
    assert_eq!(groups.len(), 2);
    let group = groups.iter().find(|g| g.display_name == "widget").expect("widget group");
    assert_eq!(group.roots[0].pid, 20);
    assert_eq!(group.process_count(), 2);
}

#[test]
fn two_instances_of_the_same_app_merge_into_one_group_with_both_roots() {
    let snapshot = [
        fixture_process(10, 4, "notepad", Some(r"C:\Apps\notepad.exe"), 1, true, true),
        fixture_process(20, 4, "notepad", Some(r"C:\Apps\notepad.exe"), 1, true, true),
        p(21, 20, "notepad", r"C:\Apps\notepad.exe"),
    ];
    let groups = grouper().group(&snapshot, 1);
    assert_eq!(groups.len(), 1);
    assert_eq!(groups[0].roots.len(), 2);
    assert_eq!(groups[0].process_count(), 3);
}

#[test]
fn services_and_core_system_processes_are_excluded() {
    let snapshot = [
        fixture_process(1, 0, "svchost", Some(r"C:\Windows\System32\svchost.exe"), 0, false, true),
        fixture_process(2, 0, "System", None, 0, false, true),
        fixture_process(3, 0, "dwm", Some(r"C:\Windows\System32\dwm.exe"), 1, false, true),
        fixture_process(4, 0, "notepad", Some(r"C:\Apps\notepad.exe"), 1, true, true),
    ];
    let groups = grouper().group(&snapshot, 1);
    assert_eq!(groups.len(), 1);
    assert_eq!(groups[0].display_name, "notepad");
}

#[test]
fn processes_from_another_session_are_excluded() {
    let snapshot = [
        fixture_process(10, 4, "otheruser", Some(r"C:\Apps\other.exe"), 2, true, true),
        fixture_process(11, 4, "mine", Some(r"C:\Apps\mine.exe"), 1, true, true),
    ];
    let groups = grouper().group(&snapshot, 1);
    assert_eq!(groups.len(), 1);
    assert_eq!(groups[0].display_name, "mine");
}

#[test]
fn process_with_unknown_session_is_shown_as_unavailable_rather_than_silently_dropped() {
    let snapshot = [fixture_process(10, 4, "unknown", Some(r"C:\Apps\unknown.exe"), -1, false, false)];
    let groups = grouper().group(&snapshot, 1);
    assert_eq!(groups.len(), 1);
    assert_eq!(groups[0].display_name, "unknown");
    assert!(!groups[0].is_accessible);
}

#[test]
fn parent_cycle_does_not_hide_the_tree() {
    let snapshot = [
        fixture_process(10, 11, "app", Some(r"C:\Apps\app.exe"), 1, true, true),
        p(11, 10, "app", r"C:\Apps\app.exe"),
    ];
    let groups = grouper().group(&snapshot, 1);
    assert_eq!(groups.len(), 1);
    assert_eq!(groups[0].process_count(), 2);
}

#[test]
fn foreground_child_app_is_not_included_in_its_parents_process_tree() {
    let snapshot = [
        fixture_process(4, 0, "explorer", Some(r"C:\Windows\explorer.exe"), 1, true, true),
        fixture_process(10, 4, "launcher", Some(r"C:\Apps\launcher.exe"), 1, true, true),
        fixture_process(20, 10, "editor", Some(r"C:\Apps\editor.exe"), 1, true, true),
        p(21, 20, "editor", r"C:\Apps\editor.exe"),
    ];
    let groups = grouper().group(&snapshot, 1);
    let launcher = groups.iter().find(|g| g.display_name == "launcher").expect("launcher");
    let editor = groups.iter().find(|g| g.display_name == "editor").expect("editor");
    let launcher_pids: Vec<i32> = launcher.processes.iter().map(|p| p.pid).collect();
    let editor_pids: Vec<i32> = editor.processes.iter().map(|p| p.pid).collect();
    assert_eq!(launcher_pids, vec![10]);
    assert_eq!(editor_pids, vec![20, 21]);
}

#[test]
fn headless_process_launched_by_explorer_is_not_part_of_explorers_stop_tree() {
    let snapshot = [
        fixture_process(4, 0, "explorer", Some(r"C:\Windows\explorer.exe"), 1, true, true),
        p(10, 4, "helper", r"C:\Apps\helper.exe"),
    ];
    let groups = grouper().group(&snapshot, 1);
    let explorer = groups.iter().find(|g| g.display_name == "explorer").expect("explorer");
    let helper = groups.iter().find(|g| g.display_name == "helper").expect("helper");
    let explorer_pids: Vec<i32> = explorer.processes.iter().map(|p| p.pid).collect();
    let helper_pids: Vec<i32> = helper.processes.iter().map(|p| p.pid).collect();
    assert_eq!(explorer_pids, vec![4]);
    assert_eq!(helper_pids, vec![10]);
}

#[test]
fn interactive_app_in_system_directory_is_not_assumed_to_be_a_core_process() {
    let snapshot = [fixture_process(
        10,
        4,
        "SystemSettings",
        Some(r"C:\Windows\System32\SystemSettings.exe"),
        1,
        true,
        true,
    )];
    let groups = grouper().group(&snapshot, 1);
    assert_eq!(groups.len(), 1);
    assert_eq!(groups[0].display_name, "SystemSettings");
}