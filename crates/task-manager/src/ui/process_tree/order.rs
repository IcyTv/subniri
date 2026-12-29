use std::cmp::Ordering;

use rustc_hash::FxHashSet;

use super::columns::{Column, Sort};
use crate::processes::{Change, Processes};

/// Pids in display order, kept sorted by a column as processes change.
pub struct Order {
	sort: Sort,
	pids: Vec<i32>,
	/// Pids that are new or whose sort key changed; their slots in `pids`
	/// are stale until [`Self::apply`].
	moved: FxHashSet<i32>,
	/// Some process exited since the last [`Self::apply`].
	removed: bool,
}

impl Order {
	pub fn new(sort: Sort) -> Self {
		Self {
			sort,
			pids: Vec::new(),
			moved: FxHashSet::default(),
			removed: false,
		}
	}

	pub fn sort(&self) -> Sort {
		self.sort
	}

	pub fn pids(&self) -> &[i32] {
		&self.pids
	}

	/// Records a change, to be applied by [`Self::apply`].
	pub fn note(&mut self, pid: i32, change: Change) {
		match change {
			Change::Added => {
				self.moved.insert(pid);
			}
			Change::Removed => self.removed = true,
			Change::Updated(fields) => {
				if fields.intersects(self.sort.column.sort_fields()) {
					self.moved.insert(pid);
				}
			}
		}
	}

	/// Drops removed and moved pids, then inserts the moved ones at their
	/// sorted positions.
	pub fn apply(&mut self, processes: &Processes) {
		if !self.removed && self.moved.is_empty() {
			return;
		}
		let sort = self.sort;
		let cmp = |a: &i32, b: &i32| sort.compare(&processes[*a], &processes[*b]);

		// Removing elements from a sorted list keeps it sorted.
		self.pids
			.retain(|pid| processes.get(*pid).is_some() && !self.moved.contains(pid));

		// Each binary insert costs O(log n) comparisons plus a memmove of the
		// tail; appending and re-sorting costs O(n + k log k) comparisons
		// because the sort merges the existing sorted run. Cheap memmoves of
		// `i32`s make inserts win until k comparisons per element approach n.
		let n = self.pids.len();
		let log_n = (usize::BITS - n.leading_zeros()) as usize;
		if self.moved.len() * log_n <= n {
			for &pid in &self.moved {
				let index = self
					.pids
					.partition_point(|other| cmp(other, &pid) == Ordering::Less);
				self.pids.insert(index, pid);
			}
		} else {
			self.pids.extend(&self.moved);
			self.pids.sort_by(cmp);
		}

		self.moved.clear();
		self.removed = false;
	}

	/// Sorts by `column`, or reverses the order if already sorted by it.
	pub fn click(&mut self, column: Column, processes: &Processes) {
		self.sort_by(self.sort.clicked(column), processes);
	}

	pub fn sort_by(&mut self, sort: Sort, processes: &Processes) {
		self.apply(processes);
		self.sort = sort;
		self.pids
			.sort_by(|a, b| sort.compare(&processes[*a], &processes[*b]));
	}
}
