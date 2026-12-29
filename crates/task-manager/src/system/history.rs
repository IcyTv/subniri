//! A fixed window of samples, one per tick.

use std::collections::{VecDeque, vec_deque};

/// One sample per tick; at the 1 s tick this is the 60 s window.
pub const HISTORY_LEN: usize = 60;

/// The last [`HISTORY_LEN`] samples, oldest first.
#[derive(Debug, Clone)]
pub struct History<S>(VecDeque<S>);

impl<S> History<S> {
	pub fn new() -> Self {
		Self(VecDeque::with_capacity(HISTORY_LEN))
	}

	pub fn push(&mut self, sample: S) {
		if self.0.len() == HISTORY_LEN {
			self.0.pop_front();
		}
		self.0.push_back(sample);
	}

	pub fn latest(&self) -> Option<&S> {
		self.0.back()
	}

	pub fn len(&self) -> usize {
		self.0.len()
	}

	pub fn iter(&self) -> vec_deque::Iter<'_, S> {
		self.0.iter()
	}
}
