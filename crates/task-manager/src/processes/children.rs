use std::collections::{HashMap, hash_map::Entry};

/// Child pids by parent pid.
#[derive(Debug, Default)]
pub(super) struct Children(HashMap<i32, Vec<i32>>);

impl Children {
	pub fn of(&self, ppid: i32) -> &[i32] {
		self.0.get(&ppid).map_or(&[], Vec::as_slice)
	}

	pub fn link(&mut self, ppid: i32, pid: i32) {
		self.0.entry(ppid).or_default().push(pid);
	}

	/// Undoes [`Self::link`], dropping `ppid`'s entry once it has no children left.
	pub fn unlink(&mut self, ppid: i32, pid: i32) {
		let Entry::Occupied(mut entry) = self.0.entry(ppid) else {
			return;
		};
		let children = entry.get_mut();
		if let Some(index) = children.iter().position(|&child| child == pid) {
			// Sibling order isn't meaningful.
			children.swap_remove(index);
		}
		if children.is_empty() {
			entry.remove();
		}
	}
}
