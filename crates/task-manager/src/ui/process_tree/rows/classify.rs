//! Sorts processes into sections, keeping each app's helpers with it.

use std::sync::Arc;

use rustc_hash::FxHashMap;

use crate::{
	apps::{App, Category},
	processes::Processes,
};

pub type Class<'p> = (Category, Option<&'p Arc<App>>);

/// [`Processes::classify`], except that a background process started by an
/// app counts as part of that app.
///
/// Apps often move what they spawn into cgroups of their own: ghostty runs
/// each tab's shell in an `app-ghostty-surface-transient-….scope`, which
/// shows no window, so by its cgroup the shell (and the editor and language
/// server under it) is background work. Following the parents finds the app.
/// Service managers stop the search, since what they start is not theirs.
pub struct Classes<'p> {
	processes: &'p Processes,
	memo: FxHashMap<i32, Class<'p>>,
	/// Background processes still waiting for an ancestor's class.
	chain: Vec<(i32, Class<'p>)>,
}

impl<'p> Classes<'p> {
	pub fn new(processes: &'p Processes) -> Self {
		Self {
			processes,
			memo: FxHashMap::with_capacity_and_hasher(processes.len(), Default::default()),
			chain: Vec::new(),
		}
	}

	/// The class of the live process `pid`.
	pub fn get(&mut self, pid: i32) -> Class<'p> {
		let processes = self.processes;
		let mut current = pid;
		// Walk up through background processes until reaching one whose class
		// is settled: known already, not background, a service manager, or
		// without a live parent.
		let mut inherited = loop {
			if let Some(&class) = self.memo.get(&current) {
				break class;
			}
			let process = &processes[current];
			let own = processes.classify(process);
			let parent = process.ppid;
			if own.0 != Category::Background
				|| processes.is_service_manager(process)
				|| parent == current
				|| processes.get(parent).is_none()
			{
				self.memo.insert(current, own);
				break own;
			}
			self.chain.push((current, own));
			current = parent;
		};

		// Back down: each background process joins its parent's app, if any.
		while let Some((pid, own)) = self.chain.pop() {
			let class = if inherited.0 == Category::App {
				inherited
			} else {
				own
			};
			self.memo.insert(pid, class);
			inherited = class;
		}
		inherited
	}
}
