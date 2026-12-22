//! Groups processes by app. Ported from PKiller.Core\Services\AppGrouper.cs.
//! Each group is the process tree rooted at an app's top-level process; trees that share the same
//! image path are merged into one app row.
//!
//! Root rules (faithful to C#):
//! - parent outside the included set, or self-parent  -> root
//! - different group key AND (has main window OR parent is explorer) -> root
//!   (foreground apps launched by the shell are their own rows; headless children of explorer
//!   also become roots — the C# condition disjunctions on parent name)
//! - parent chain reaches a cycle -> root (so cyclic processes are never hidden)

use std::collections::{HashMap, HashSet};

use crate::classifier::ProcessClassifier;
use crate::metrics::MetricsAggregator;
use crate::model::{AppGroup, ProcessInfo};

#[derive(Clone, Copy, Debug, Default)]
pub struct AppGrouper {
    classifier: ProcessClassifier,
    metrics: MetricsAggregator,
}

impl AppGrouper {
    pub fn group(&self, snapshot: &[ProcessInfo], current_session_id: i32) -> Vec<AppGroup> {
        // Filter + index. Indices into `included` replace C#'s reference-identity dance; the
        // first occurrence of a PID wins (C# `TryAdd` defensive rule).
        let included: Vec<&ProcessInfo> = snapshot
            .iter()
            .filter(|p| self.classifier.is_included(&p.name, p.session_id, current_session_id))
            .collect();

        // Group keys computed once per tick (C# recomputed them via GroupKeyFor on every call).
        let keys: Vec<String> = included.iter().map(|p| p.group_key()).collect();

        let mut by_pid: HashMap<i32, usize> = HashMap::with_capacity(included.len());
        for (i, p) in included.iter().enumerate() {
            by_pid.entry(p.pid).or_insert(i);
        }

        let mut children: HashMap<i32, Vec<usize>> = HashMap::with_capacity(included.len());
        let mut roots: Vec<usize> = Vec::with_capacity(included.len() / 4 + 1);
        let mut cycle_cache: HashMap<i32, bool> = HashMap::new();
        let mut cycle_path: Vec<i32> = Vec::new();
        let mut cycle_seen: HashSet<i32> = HashSet::new();

        for (i, p) in included.iter().enumerate() {
            let canonical = by_pid[&p.pid] == i;
            if self.is_root(
                i,
                &included,
                &keys,
                &by_pid,
                canonical,
                &mut cycle_cache,
                &mut cycle_path,
                &mut cycle_seen,
            ) {
                roots.push(i);
            } else {
                children.entry(p.parent_pid).or_default().push(i);
            }
        }

        let root_pids: HashSet<i32> = roots.iter().map(|&i| included[i].pid).collect();

        // Deterministic first-seen group order (C# relied on Dictionary insertion order, which is
        // an implementation detail; the presenter sorts anyway, but tests deserve determinism).
        let mut group_order: Vec<String> = Vec::new();
        let mut group_index: HashMap<String, usize> = HashMap::new();
        let mut group_members: Vec<Vec<usize>> = Vec::new();
        let mut group_roots: Vec<Vec<usize>> = Vec::new();

        for &root_i in &roots {
            let key = keys[root_i].clone();
            let slot = match group_index.get(&key) {
                Some(&slot) => slot,
                None => {
                    let slot = group_order.len();
                    group_order.push(key.clone());
                    group_index.insert(key, slot);
                    group_members.push(Vec::new());
                    group_roots.push(Vec::new());
                    slot
                }
            };
            group_roots[slot].push(root_i);
            group_members[slot].extend(self.depth_first(root_i, &included, &children, &root_pids));
        }

        group_order
            .iter()
            .enumerate()
            .map(|(slot, key)| {
                let members: Vec<ProcessInfo> =
                    group_members[slot].iter().map(|&i| (*included[i]).clone()).collect();
                let roots_owned: Vec<ProcessInfo> =
                    group_roots[slot].iter().map(|&i| (*included[i]).clone()).collect();
                self.metrics.build(
                    key,
                    &display_name_for(included[group_roots[slot][0]]),
                    members,
                    roots_owned,
                )
            })
            .collect()
    }

    /// A process is a group root when its parent is outside the app list (or unreachable),
    /// it is a foreground app split from a different-key parent (or an explorer child),
    /// or its parent chain cycles.
    #[allow(clippy::too_many_arguments)]
    fn is_root(
        &self,
        i: usize,
        included: &[&ProcessInfo],
        keys: &[String],
        by_pid: &HashMap<i32, usize>,
        canonical: bool,
        cycle_cache: &mut HashMap<i32, bool>,
        cycle_path: &mut Vec<i32>,
        cycle_seen: &mut HashSet<i32>,
    ) -> bool {
        let process = included[i];

        let parent_i = match by_pid.get(&process.parent_pid) {
            Some(&pi) => pi,
            None => return true,
        };
        if parent_i == i {
            return true; // self-parent (C#: ReferenceEquals(parent, process))
        }
        let parent = included[parent_i];

        if keys[i] != keys[parent_i] && (process.has_main_window || parent.name.eq_ignore_ascii_case("explorer"))
        {
            return true;
        }

        if !canonical {
            // Duplicate-PID defensive path (C#: HasCyclicParentChainWithoutCache) — no cache writes.
            return self.has_cyclic_parent_chain_uncached(i, included, by_pid);
        }
        self.has_cyclic_parent_chain(i, included, by_pid, cycle_cache, cycle_path, cycle_seen)
    }

    fn has_cyclic_parent_chain_uncached(
        &self,
        start: usize,
        included: &[&ProcessInfo],
        by_pid: &HashMap<i32, usize>,
    ) -> bool {
        let mut seen: HashSet<i32> = HashSet::from([included[start].pid]);
        let mut cursor_i = match by_pid.get(&included[start].parent_pid) {
            Some(&pi) => pi,
            None => return false,
        };
        loop {
            if !seen.insert(included[cursor_i].pid) {
                return true;
            }
            match by_pid.get(&included[cursor_i].parent_pid) {
                Some(&next) => cursor_i = next,
                None => return false,
            }
        }
    }

    fn has_cyclic_parent_chain(
        &self,
        start: usize,
        included: &[&ProcessInfo],
        by_pid: &HashMap<i32, usize>,
        cycle_cache: &mut HashMap<i32, bool>,
        cycle_path: &mut Vec<i32>,
        cycle_seen: &mut HashSet<i32>,
    ) -> bool {
        cycle_path.clear();
        cycle_seen.clear();
        let mut cursor_i = start;
        let reaches_cycle;

        loop {
            let pid = included[cursor_i].pid;
            if let Some(&cached) = cycle_cache.get(&pid) {
                reaches_cycle = cached;
                break;
            }
            if !cycle_seen.insert(pid) {
                reaches_cycle = true;
                break;
            }
            cycle_path.push(pid);
            match by_pid.get(&included[cursor_i].parent_pid) {
                Some(&next) => cursor_i = next,
                None => {
                    reaches_cycle = false;
                    break;
                }
            }
        }

        for &pid in cycle_path.iter() {
            cycle_cache.insert(pid, reaches_cycle);
        }
        reaches_cycle
    }

    /// Iterative DFS from a root, children in creation order. Other roots encountered as
    /// "children" are skipped (the C# `rootPids` rule) so overlapping trees never duplicate members.
    fn depth_first(
        &self,
        root: usize,
        included: &[&ProcessInfo],
        children: &HashMap<i32, Vec<usize>>,
        root_pids: &HashSet<i32>,
    ) -> Vec<usize> {
        let mut visited: HashSet<i32> = HashSet::new();
        let mut stack: Vec<usize> = vec![root];
        let mut out: Vec<usize> = Vec::new();
        let root_pid = included[root].pid;

        while let Some(current) = stack.pop() {
            let pid = included[current].pid;
            if pid != root_pid && root_pids.contains(&pid) {
                continue;
            }
            if !visited.insert(pid) {
                continue;
            }
            out.push(current);
            if let Some(kids) = children.get(&pid) {
                // Push in reverse so children come out in creation order.
                for &k in kids.iter().rev() {
                    stack.push(k);
                }
            }
        }
        out
    }
}

/// C# `DisplayNameFor`: file stem of the image path, falling back to the process name when the
/// path is missing or the stem is blank. Handles both `/` and `\` separators on every platform
/// (C# `Path.GetFileNameWithoutExtension` is platform-aware; process paths here are Windows).
fn display_name_for(root: &ProcessInfo) -> String {
    let source = match root.image_path.as_deref() {
        None => root.name.clone(),
        Some(path) => {
            let name_part = path.rsplit(['/', '\\']).next().unwrap_or(path);
            match name_part.rfind('.') {
                Some(dot) if dot > 0 => name_part[..dot].to_string(),
                _ => name_part.to_string(),
            }
        }
    };
    if source.trim().is_empty() {
        root.name.clone()
    } else {
        source
    }
}