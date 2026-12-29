//! Arranges one section's processes as a forest of parent/child trees, each
//! row showing its whole subtree's usage.

use std::{cmp::Ordering, ops::Range};

use rustc_hash::FxHashMap;

use super::{Fold, Row};
use crate::ui::process_tree::usage::Usage;

/// What the tree needs to know about a process.
pub struct Node {
	pub ppid: i32,
	pub usage: Usage,
	/// A service manager: its children are listed beside it, as roots, rather
	/// than under it, and its usage is only its own.
	pub manager: bool,
	/// Folded: its descendants are left out of the rows, though still counted.
	pub collapsed: bool,
}

/// The descendants of each collapsed row, which its usage still includes.
#[derive(Default)]
pub struct Hidden {
	pids: Vec<i32>,
	under: FxHashMap<i32, Range<usize>>,
}

impl Hidden {
	pub fn clear(&mut self) {
		self.pids.clear();
		self.under.clear();
	}

	/// The descendants hidden under the collapsed row of `pid`.
	pub fn under(&self, pid: i32) -> &[i32] {
		self.under
			.get(&pid)
			.map_or(&[], |range| &self.pids[range.clone()])
	}
}

/// Buffers reused across rebuilds.
#[derive(Default)]
pub struct TreeScratch {
	/// Subtree totals of the section's processes, which are its keys.
	totals: FxHashMap<i32, Usage>,
	/// The parent each nested process is listed under.
	parents: FxHashMap<i32, i32>,
	children: FxHashMap<i32, Vec<i32>>,
	roots: Vec<i32>,
	/// Parents before their children.
	preorder: Vec<i32>,
	stack: Vec<(i32, u16)>,
	/// For walking a collapsed row's descendants during the main walk.
	hidden_stack: Vec<(i32, u16)>,
}

/// Appends `pids` (one section) to `out` as trees, each process directly below
/// its parent and showing the sum of its own and its descendants' usage.
///
/// Only parents in the same section nest: a process whose parent is elsewhere
/// (another section, gone, or a service manager) starts a tree of its own.
/// Roots and siblings are sorted by `compare`, given subtree totals. A
/// collapsed process's descendants are left out and recorded in `hidden`.
pub fn build_section(
	pids: &[i32], node: impl Fn(i32) -> Node,
	compare: impl Fn(i32, &Usage, i32, &Usage) -> Ordering, scratch: &mut TreeScratch,
	hidden: &mut Hidden, out: &mut Vec<Row>,
) {
	let TreeScratch {
		totals,
		parents,
		children,
		roots,
		preorder,
		stack,
		hidden_stack,
	} = scratch;

	totals.clear();
	parents.clear();
	// Keep the child lists' allocations, unless stale parents pile up.
	if children.len() > 2 * pids.len() + 64 {
		children.clear();
	} else {
		children.values_mut().for_each(Vec::clear);
	}
	roots.clear();
	preorder.clear();

	for &pid in pids {
		totals.insert(pid, node(pid).usage);
	}
	for &pid in pids {
		let parent = node(pid).ppid;
		if parent != pid && totals.contains_key(&parent) && !node(parent).manager {
			parents.insert(pid, parent);
			children.entry(parent).or_default().push(pid);
		} else {
			roots.push(pid);
		}
	}

	// Totals: add each process to its parent, children before parents.
	visit(roots, children, stack, |pid, _| {
		preorder.push(pid);
		true
	});
	for &pid in preorder.iter().rev() {
		if let Some(parent) = parents.get(&pid) {
			let total = totals[&pid];
			*totals.get_mut(parent).expect("parents are in the section") += total;
		}
	}

	let by_total = |a: &i32, b: &i32| compare(*a, &totals[a], *b, &totals[b]);
	roots.sort_by(by_total);
	for siblings in children.values_mut() {
		siblings.sort_by(by_total);
	}

	visit(roots, children, stack, |pid, depth| {
		let has_children = children.get(&pid).is_some_and(|kids| !kids.is_empty());
		let fold = match (has_children, node(pid).collapsed) {
			(false, _) => Fold::Leaf,
			(true, false) => Fold::Expanded,
			(true, true) => Fold::Collapsed,
		};
		out.push(Row::Process {
			pid,
			depth,
			usage: totals[&pid],
			fold,
		});
		if fold == Fold::Collapsed {
			let start = hidden.pids.len();
			let kids = &children[&pid];
			visit(kids, children, hidden_stack, |kid, _| {
				hidden.pids.push(kid);
				true
			});
			hidden.under.insert(pid, start..hidden.pids.len());
		}
		fold != Fold::Collapsed
	});
}

/// Calls `f` with each process and its depth, depth first from each root in
/// order, visiting siblings in order. Descends into a process's children only
/// when `f` returns true for it.
fn visit(
	roots: &[i32], children: &FxHashMap<i32, Vec<i32>>, stack: &mut Vec<(i32, u16)>,
	mut f: impl FnMut(i32, u16) -> bool,
) {
	for &root in roots {
		stack.push((root, 0));
		while let Some((pid, depth)) = stack.pop() {
			if !f(pid, depth) {
				continue;
			}
			if let Some(kids) = children.get(&pid) {
				// Reversed, so the first child is popped first.
				stack.extend(kids.iter().rev().map(|&kid| (kid, depth + 1)));
			}
		}
	}
}

#[cfg(test)]
mod tests {
	use std::collections::HashMap;

	use super::*;

	/// `(pid, ppid, cpu)` triples. Siblings sort by cpu, heaviest first, then
	/// by pid.
	fn build(processes: &[(i32, i32, f64)], managers: &[i32]) -> Vec<(i32, u16, f64)> {
		build_collapsed(processes, managers, &[], &mut Hidden::default())
			.into_iter()
			.map(|(pid, depth, cpu, _)| (pid, depth, cpu))
			.collect()
	}

	fn build_collapsed(
		processes: &[(i32, i32, f64)], managers: &[i32], collapsed: &[i32], hidden: &mut Hidden,
	) -> Vec<(i32, u16, f64, Fold)> {
		let by_pid: HashMap<_, _> = processes
			.iter()
			.map(|&(pid, ppid, cpu)| (pid, (ppid, cpu)))
			.collect();
		let pids = processes.iter().map(|&(pid, ..)| pid).collect::<Vec<_>>();
		let mut out = Vec::new();
		build_section(
			&pids,
			|pid| {
				let (ppid, cpu) = by_pid.get(&pid).copied().unwrap_or((0, 0.0));
				Node {
					ppid,
					usage: Usage {
						cpu,
						..Usage::default()
					},
					manager: managers.contains(&pid),
					collapsed: collapsed.contains(&pid),
				}
			},
			|a, a_usage, b, b_usage| b_usage.cpu.total_cmp(&a_usage.cpu).then(a.cmp(&b)),
			&mut TreeScratch::default(),
			hidden,
			&mut out,
		);
		out.into_iter()
			.map(|row| match row {
				Row::Process {
					pid,
					depth,
					usage,
					fold,
				} => (pid, depth, usage.cpu, fold),
				other => panic!("unexpected row {other:?}"),
			})
			.collect()
	}

	#[test]
	fn nests_children_with_subtree_totals() {
		let processes = [(10, 1, 1.0), (11, 10, 2.0), (12, 11, 4.0), (13, 10, 0.0)];
		assert_eq!(
			build(&processes, &[]),
			[(10, 0, 7.0), (11, 1, 6.0), (12, 2, 4.0), (13, 1, 0.0)]
		);
	}

	#[test]
	fn sorts_by_totals_not_own_usage() {
		// 20 is busier on its own, but 10's subtree is busier.
		let processes = [(10, 1, 1.0), (11, 10, 5.0), (20, 1, 3.0)];
		assert_eq!(
			build(&processes, &[]),
			[(10, 0, 6.0), (11, 1, 5.0), (20, 0, 3.0)]
		);
	}

	#[test]
	fn sorts_siblings() {
		let processes = [(10, 1, 0.0), (11, 10, 1.0), (12, 10, 3.0), (13, 10, 2.0)];
		assert_eq!(
			build(&processes, &[]),
			[(10, 0, 6.0), (12, 1, 3.0), (13, 1, 2.0), (11, 1, 1.0)]
		);
	}

	#[test]
	fn child_in_another_section_is_skipped_and_its_children_become_roots() {
		// 11 is in another section, so 12 has no parent here.
		let processes = [(10, 1, 1.0), (12, 11, 2.0)];
		assert_eq!(build(&processes, &[]), [(12, 0, 2.0), (10, 0, 1.0)]);
	}

	#[test]
	fn manager_children_are_roots_and_not_counted() {
		let processes = [(1, 0, 1.0), (10, 1, 2.0), (11, 10, 1.0), (20, 1, 0.5)];
		assert_eq!(
			build(&processes, &[1]),
			[(10, 0, 3.0), (11, 1, 1.0), (1, 0, 1.0), (20, 0, 0.5)]
		);
	}

	#[test]
	fn collapsed_rows_hide_their_descendants_but_count_them() {
		let processes = [
			(10, 1, 1.0),
			(11, 10, 2.0),
			(12, 11, 4.0),
			(13, 10, 0.5),
			(20, 1, 0.0),
		];
		let mut hidden = Hidden::default();
		assert_eq!(
			build_collapsed(&processes, &[], &[11, 20], &mut hidden),
			[
				(10, 0, 7.5, Fold::Expanded),
				(11, 1, 6.0, Fold::Collapsed),
				(13, 1, 0.5, Fold::Leaf),
				// Nothing to fold.
				(20, 0, 0.0, Fold::Leaf),
			]
		);
		assert_eq!(hidden.under(11), [12]);
		assert_eq!(hidden.under(10), [] as [i32; 0]);

		hidden.clear();
		build_collapsed(&processes, &[], &[10], &mut hidden);
		assert_eq!(hidden.under(10), [11, 12, 13]);
	}

	#[test]
	fn orphan_is_a_root() {
		assert_eq!(build(&[(10, 999, 1.0)], &[]), [(10, 0, 1.0)]);
	}

	#[test]
	fn scratch_is_reusable() {
		let mut scratch = TreeScratch::default();
		let mut out = Vec::new();
		for _ in 0..2 {
			out.clear();
			build_section(
				&[10, 11],
				|pid| Node {
					ppid: if pid == 11 { 10 } else { 1 },
					usage: Usage {
						cpu: 1.0,
						..Usage::default()
					},
					manager: false,
					collapsed: false,
				},
				|a, _, b, _| a.cmp(&b),
				&mut scratch,
				&mut Hidden::default(),
				&mut out,
			);
			assert!(matches!(
				out.as_slice(),
				[
					Row::Process {
						pid: 10,
						depth: 0,
						usage: Usage { cpu: 2.0, .. },
						fold: Fold::Expanded,
					},
					Row::Process {
						pid: 11,
						depth: 1,
						..
					},
				]
			));
		}
	}
}
