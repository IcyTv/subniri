//! What the table shows, as a flat list of rows built once per update, so the
//! view only renders the rows that are on screen.

mod classify;
mod kernel;
mod tree;

use std::{collections::HashSet, fmt, ops::Range, sync::Arc};

use rustc_hash::FxHashSet;

use strum::VariantArray;

pub use self::kernel::KernelFamily;
use self::{
	classify::Classes,
	tree::{Hidden, Node, TreeScratch},
};
use super::{Column, Sort, order::Order, usage::Usage};
use crate::{
	apps::{App, Category},
	processes::Processes,
};

/// How processes are arranged within each section.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Layout {
	/// Every process on its own row, in display order.
	Flat,
	/// Processes nested under their parents, and kernel threads grouped into
	/// families.
	#[default]
	Tree,
}

impl fmt::Display for Layout {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		match self {
			Self::Flat => write!(f, "Flat"),
			Self::Tree => write!(f, "Tree"),
		}
	}
}

/// Whether a row can be folded, and whether it is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Fold {
	/// Not in a tree, so there is nothing to fold and no room kept for a toggle.
	Flat,
	/// In a tree, without children.
	Leaf,
	Expanded,
	Collapsed,
}

#[derive(Debug, Clone, Copy)]
pub enum Row {
	/// A section header, such as "Apps (9)".
	Category {
		category: Category,
		processes: usize,
		collapsed: bool,
	},
	/// A process, indented `depth` levels, with its usage: in the tree layout,
	/// its subtree's total, collapsed or not. Always at depth 0 with its own
	/// usage when flat.
	Process {
		pid: i32,
		depth: u16,
		usage: Usage,
		fold: Fold,
	},
	/// A group of kernel threads; an index for [`Rows::family`].
	KernelFamily { family: usize },
}

/// Each category's header, then its processes in display order. Rebuilt
/// after every change, reusing the buffers.
#[derive(Default)]
pub struct Rows {
	pub layout: Layout,
	rows: Vec<Row>,
	/// Pids by category, in display order.
	sections: [Vec<i32>; Category::VARIANTS.len()],
	families: Vec<KernelFamily>,
	/// Sections showing only their header.
	collapsed_sections: [bool; Category::VARIANTS.len()],
	/// Processes whose subtrees are folded away. Forgotten when they exit.
	collapsed: FxHashSet<i32>,
	/// What the collapsed rows hide.
	hidden: Hidden,
	tree: TreeScratch,
	/// `Desktop` caches every `App` it hands out, so one app is one allocation.
	seen_apps: HashSet<*const App>,
}

impl Rows {
	pub fn rebuild(&mut self, processes: &Processes, order: &Order) {
		for section in &mut self.sections {
			section.clear();
		}
		self.seen_apps.clear();
		self.hidden.clear();
		self.collapsed.retain(|&pid| processes.get(pid).is_some());

		let mut classes = Classes::new(processes);
		for &pid in order.pids() {
			let (category, app) = classes.get(pid);
			self.sections[category as usize].push(pid);
			if let Some(app) = app {
				self.seen_apps.insert(Arc::as_ptr(app));
			}
		}

		self.rows.clear();
		self.families.clear();
		for (&category, pids) in Category::VARIANTS.iter().zip(&self.sections) {
			if pids.is_empty() {
				continue;
			}
			let collapsed = self.collapsed_sections[category as usize];
			self.rows.push(Row::Category {
				category,
				processes: pids.len(),
				collapsed,
			});
			if collapsed {
				continue;
			}

			match (self.layout, category) {
				(Layout::Flat, _) => self.rows.extend(pids.iter().map(|&pid| Row::Process {
					pid,
					depth: 0,
					usage: Usage::of(&processes[pid]),
					fold: Fold::Flat,
				})),
				(Layout::Tree, Category::Kernel) => {
					kernel::families(
						pids.iter().map(|&pid| {
							let process = &processes[pid];
							(process.name.as_str(), Usage::of(process))
						}),
						&mut self.families,
					);
					sort_families(&mut self.families, order.sort());
					self.rows.extend(
						(0..self.families.len()).map(|family| Row::KernelFamily { family }),
					);
				}
				(Layout::Tree, _) => tree::build_section(
					pids,
					|pid| {
						let process = &processes[pid];
						Node {
							ppid: process.ppid,
							usage: Usage::of(process),
							manager: processes.is_service_manager(process),
							collapsed: self.collapsed.contains(&pid),
						}
					},
					|a, a_usage, b, b_usage| {
						order
							.sort()
							.compare_with(&processes[a], a_usage, &processes[b], b_usage)
					},
					&mut self.tree,
					&mut self.hidden,
					&mut self.rows,
				),
			}
		}
	}

	/// Folds or unfolds the subtree under `pid`. Takes effect on the next
	/// rebuild.
	pub fn toggle_process(&mut self, pid: i32) {
		if !self.collapsed.remove(&pid) {
			self.collapsed.insert(pid);
		}
	}

	/// Shows or hides a section's rows. Takes effect on the next rebuild.
	pub fn toggle_section(&mut self, category: Category) {
		let collapsed = &mut self.collapsed_sections[category as usize];
		*collapsed = !*collapsed;
	}

	pub fn len(&self) -> usize {
		self.rows.len()
	}

	pub fn get(&self, index: usize) -> Option<Row> {
		self.rows.get(index).copied()
	}

	/// Replaces `pids` with the processes whose usage the rows in `range`
	/// show: in the tree layout, each row's whole subtree. Rows are in
	/// depth-first order, so the subtrees continue past the range until a row
	/// as shallow as the shallowest one in it; collapsed rows add what they
	/// hide.
	pub fn visible_pids(&self, range: Range<usize>, pids: &mut FxHashSet<i32>) {
		pids.clear();
		let start = range.start.min(self.rows.len());
		let end = range.end.min(self.rows.len());
		let mut add = |pid, fold| {
			pids.insert(pid);
			if fold == Fold::Collapsed {
				pids.extend(self.hidden.under(pid));
			}
		};
		let mut shallowest = None::<u16>;
		for row in &self.rows[start..end] {
			if let Row::Process {
				pid, depth, fold, ..
			} = *row
			{
				add(pid, fold);
				shallowest = Some(shallowest.map_or(depth, |min| min.min(depth)));
			}
		}
		let Some(shallowest) = shallowest else {
			return;
		};
		for row in &self.rows[end..] {
			match *row {
				Row::Process {
					pid, depth, fold, ..
				} if depth > shallowest => add(pid, fold),
				_ => break,
			}
		}
	}

	pub fn family(&self, index: usize) -> &KernelFamily {
		&self.families[index]
	}

	/// Distinct apps with a process in the apps section.
	pub fn app_count(&self) -> usize {
		self.seen_apps.len()
	}
}

/// Sorts kernel families by `sort` where it applies, keeping their default
/// order (largest first) otherwise and for ties.
fn sort_families(families: &mut [KernelFamily], sort: Sort) {
	if sort.column == Column::Name {
		families.sort_by(|a, b| sort.directed(a.name.cmp(&b.name)));
	} else if sort.column.is_usage() {
		families.sort_by(|a, b| {
			sort.compare_usage(&a.usage, &b.usage)
				.expect("a usage column")
		});
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn visible_pids_extend_to_the_end_of_visible_subtrees() {
		let process = |pid, depth| Row::Process {
			pid,
			depth,
			usage: Usage::default(),
			fold: Fold::Leaf,
		};
		let rows = Rows {
			rows: vec![
				Row::Category {
					category: Category::App,
					processes: 6,
					collapsed: false,
				},
				process(1, 0),
				process(2, 1),
				process(3, 2),
				process(4, 1),
				process(5, 0),
				Row::Category {
					category: Category::Background,
					processes: 1,
					collapsed: false,
				},
				process(6, 0),
			],
			..Rows::default()
		};
		let mut pids = FxHashSet::default();

		// Rows 1..3 show pids 1 and 2: pid 1's subtree continues past the
		// range (pids 3 and 4) and ends at pid 5, as shallow as pid 1.
		rows.visible_pids(1..3, &mut pids);
		assert_eq!(pids, [1, 2, 3, 4].into_iter().collect());

		// Only pid 2's subtree continues; its sibling pid 4 isn't shown.
		rows.visible_pids(2..3, &mut pids);
		assert_eq!(pids, [2, 3].into_iter().collect());

		// Section headers end the extension.
		rows.visible_pids(5..6, &mut pids);
		assert_eq!(pids, [5].into_iter().collect());

		rows.visible_pids(0..1, &mut pids);
		assert!(pids.is_empty());
	}

	#[test]
	fn visible_pids_include_what_collapsed_rows_hide() {
		let mut rows = Rows {
			rows: vec![
				Row::Process {
					pid: 1,
					depth: 0,
					usage: Usage::default(),
					fold: Fold::Collapsed,
				},
				Row::Process {
					pid: 5,
					depth: 0,
					usage: Usage::default(),
					fold: Fold::Leaf,
				},
			],
			..Rows::default()
		};
		tree::build_section(
			&[1, 2, 3],
			|pid| Node {
				ppid: pid - 1,
				usage: Usage::default(),
				manager: false,
				collapsed: pid == 1,
			},
			|a, _, b, _| a.cmp(&b),
			&mut TreeScratch::default(),
			&mut rows.hidden,
			&mut Vec::new(),
		);
		let mut pids = FxHashSet::default();
		rows.visible_pids(0..1, &mut pids);
		assert_eq!(pids, [1, 2, 3].into_iter().collect());
	}
}
