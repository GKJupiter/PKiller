//! Search and sorting for the app rows. Ported from PKiller.Core\Services\ProcessListPresenter.cs.

use crate::grouper::AppGrouper;
use crate::model::{AppGroup, ProcessInfo, SortDirection, SortMetric, SortOrder};

#[derive(Clone, Copy, Debug, Default)]
pub struct ProcessListPresenter {
    grouper: AppGrouper,
}

impl ProcessListPresenter {
    pub fn present(
        &self,
        snapshot: &[ProcessInfo],
        current_session_id: i32,
        search: Option<&str>,
        sort: SortOrder,
    ) -> Vec<AppGroup> {
        let mut groups = self.grouper.group(snapshot, current_session_id);

        if let Some(term) = search.map(str::trim).filter(|t| !t.is_empty()) {
            let term_lower = term.to_lowercase();
            groups.retain(|g| {
                g.display_name.to_lowercase().contains(&term_lower)
                    || g.processes.iter().any(|p| p.name.to_lowercase().contains(&term_lower))
            });
        }

        Self::sort(groups, sort)
    }

    pub fn sort(mut groups: Vec<AppGroup>, sort: SortOrder) -> Vec<AppGroup> {
        // Stable comparators with direction baked in — matches C# OrderBy/OrderByDescending,
        // which are both stable. (sort + reverse would flip equal-key order.)
        let desc = sort.direction == SortDirection::Descending;
        match sort.metric {
            SortMetric::Name => groups.sort_by(|a, b| {
                directed(cmp_case_insensitive(&a.display_name, &b.display_name), desc)
            }),
            SortMetric::Cpu => groups.sort_by(|a, b| {
                directed(
                    a.cpu_percent
                        .partial_cmp(&b.cpu_percent)
                        .unwrap_or(std::cmp::Ordering::Equal),
                    desc,
                )
            }),
            SortMetric::Memory => {
                groups.sort_by(|a, b| directed(a.working_set_bytes.cmp(&b.working_set_bytes), desc))
            }
            SortMetric::Read => groups.sort_by(|a, b| directed(a.read_bytes.cmp(&b.read_bytes), desc)),
            SortMetric::Write => {
                groups.sort_by(|a, b| directed(a.write_bytes.cmp(&b.write_bytes), desc))
            }
        }
        groups
    }
}

fn directed(ord: std::cmp::Ordering, desc: bool) -> std::cmp::Ordering {
    if desc { ord.reverse() } else { ord }
}

/// Unicode case-insensitive comparison without allocation (C# `StringComparer.OrdinalIgnoreCase`
/// is invariant-culture case folding; this covers the same ground for display names).
fn cmp_case_insensitive(a: &str, b: &str) -> std::cmp::Ordering {
    a.chars()
        .flat_map(|c| c.to_lowercase())
        .cmp(b.chars().flat_map(|c| c.to_lowercase()))
}