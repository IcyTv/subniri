//! Resource usage that adds up across processes, for subtree and kernel
//! family totals.

use std::ops::AddAssign;

use crate::processes::Process;

/// The summable columns of one or more processes.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Usage {
	/// Percent of one CPU.
	pub cpu: f64,
	pub memory_bytes: u64,
	/// Bytes per second.
	pub disk_bytes: f64,
	/// Bytes per second.
	pub network: f64,
}

impl Usage {
	pub fn of(process: &Process) -> Self {
		Self {
			cpu: process.cpu,
			memory_bytes: process.memory_bytes,
			disk_bytes: process.disk_bytes,
			network: process.network,
		}
	}
}

impl AddAssign for Usage {
	fn add_assign(&mut self, other: Self) {
		self.cpu += other.cpu;
		self.memory_bytes += other.memory_bytes;
		self.disk_bytes += other.disk_bytes;
		self.network += other.network;
	}
}
