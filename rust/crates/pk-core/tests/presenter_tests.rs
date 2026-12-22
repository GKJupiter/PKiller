//! Ported from tests\PKiller.Tests\ProcessListPresenterTests.cs.

mod common;

use pk_core::model::{SortDirection, SortMetric, SortOrder};
use pk_core::presenter::ProcessListPresenter;

#[test]
fn sorts_every_displayed_column_in_requested_direction() {
    let mut alpha = common::process(10, 4, "alpha");
    alpha.image_path = Some(r"C:\Apps\alpha.exe".to_string());
    alpha.working_set_bytes = 100;
    alpha.cpu_percent = 1.0;
    alpha.read_bytes = 10;
    alpha.write_bytes = 20;
    alpha.has_main_window = true;

    let mut beta = common::process(20, 4, "beta");
    beta.image_path = Some(r"C:\Apps\beta.exe".to_string());
    beta.working_set_bytes = 200;
    beta.cpu_percent = 3.0;
    beta.read_bytes = 30;
    beta.write_bytes = 10;
    beta.has_main_window = true;

    let presenter = ProcessListPresenter::default();
    let snapshot = [alpha, beta];

    let order = |metric: SortMetric, direction: SortDirection| {
        let result = presenter.present(&snapshot, 1, None, SortOrder { metric, direction });
        result.iter().map(|g| g.display_name.clone()).collect::<Vec<_>>()
    };

    assert_eq!(order(SortMetric::Name, SortDirection::Ascending), vec!["alpha", "beta"]);
    assert_eq!(order(SortMetric::Cpu, SortDirection::Descending), vec!["beta", "alpha"]);
    assert_eq!(order(SortMetric::Memory, SortDirection::Descending), vec!["beta", "alpha"]);
    assert_eq!(order(SortMetric::Read, SortDirection::Descending), vec!["beta", "alpha"]);
    assert_eq!(order(SortMetric::Write, SortDirection::Descending), vec!["alpha", "beta"]);
}

#[test]
fn default_sort_is_highest_memory_first() {
    assert_eq!(SortOrder::DEFAULT.metric, SortMetric::Memory);
    assert_eq!(SortOrder::DEFAULT.direction, SortDirection::Descending);
}