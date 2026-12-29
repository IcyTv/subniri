use std::{
	collections::{HashMap, HashSet},
	sync::Arc,
};

use crate::apps::{App, Desktop, Unit};

/// The cgroups live processes are in, interned so processes refer to them by id.
pub(super) struct Units {
	pub desktop: Desktop,
	by_id: HashMap<u32, Unit>,
	by_path: HashMap<Box<str>, u32>,
	next_id: u32,
}

impl Units {
	pub fn new() -> Self {
		Self {
			desktop: Desktop::load(),
			by_id: HashMap::new(),
			by_path: HashMap::new(),
			next_id: 0,
		}
	}

	pub fn get(&self, id: u32) -> Option<&Unit> {
		self.by_id.get(&id)
	}

	/// The unit with `id`, along with the desktop entries to look apps up in.
	pub fn with_desktop(&mut self, id: u32) -> Option<(&mut Desktop, &mut Unit)> {
		let unit = self.by_id.get_mut(&id)?;
		Some((&mut self.desktop, unit))
	}

	pub fn intern(&mut self, path: &str) -> u32 {
		if let Some(&id) = self.by_path.get(path) {
			return id;
		}
		let id = self.next_id;
		self.next_id += 1;
		self.by_id.insert(id, Unit::new(path, &mut self.desktop));
		self.by_path.insert(path.into(), id);
		id
	}

	/// Forgets every unit not in `used`.
	pub fn retain_used(&mut self, used: impl Iterator<Item = u32>) {
		let used = used.collect::<HashSet<_>>();
		self.by_id.retain(|id, _| used.contains(id));
		self.by_path.retain(|_, id| used.contains(id));
	}

	pub fn clear_windows(&mut self) {
		for unit in self.by_id.values_mut() {
			unit.window_app = None;
		}
	}

	/// Marks every unit named after `app` as showing its window.
	pub fn mark_named(&mut self, app: &App) {
		for unit in self.by_id.values_mut() {
			if let Some(named) = &unit.named_app
				&& named.same(app)
			{
				unit.window_app = Some(Arc::clone(named));
			}
		}
	}
}
