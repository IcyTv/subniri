//! AMD's core types (Zen 5 or Zen 5c) from CPUID, which the kernel does not
//! show in sysfs.
//!
//! The extended topology leaf `0x8000_0026` reports the type of the core
//! CPUID runs on, so it is read once per CPU from a helper thread pinned to
//! each in turn.

use std::collections::BTreeMap;

/// The type CPUID reports for one core.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AmdCoreType {
	/// Zen 5 and other full-size cores.
	Performance,
	/// Zen 5c and other compact cores.
	Efficiency,
}

/// Each CPU's core type, by kernel CPU number. `None` unless every CPU could
/// be read and reports heterogeneous cores: not AMD, an older AMD CPU, or a
/// CPU the process may not run on (a restricted affinity or cpuset). Callers
/// then fall back to grouping by clock.
pub fn amd_core_types(cpu_ids: &[usize]) -> Option<BTreeMap<usize, AmdCoreType>> {
	#[cfg(target_arch = "x86_64")]
	{
		x86::core_types(cpu_ids)
	}
	#[cfg(not(target_arch = "x86_64"))]
	{
		let _ = cpu_ids;
		None
	}
}

/// Decodes the core type, `EBX[31:28]` of leaf `0x8000_0026`.
fn decode(ebx: u32) -> Option<AmdCoreType> {
	match (ebx >> 28) & 0xf {
		0 => Some(AmdCoreType::Performance),
		1 => Some(AmdCoreType::Efficiency),
		_ => None,
	}
}

#[cfg(target_arch = "x86_64")]
mod x86 {
	use std::{arch::x86_64::__cpuid_count, collections::BTreeMap, thread};

	use nix::{
		sched::{CpuSet, sched_getcpu, sched_setaffinity},
		unistd::Pid,
	};

	use super::{AmdCoreType, decode};

	const EXTENDED_MAX: u32 = 0x8000_0000;
	const TOPOLOGY: u32 = 0x8000_0026;
	/// `0x8000_0026` EAX: the processor has cores of more than one type.
	const HETEROGENEOUS_CORES: u32 = 1 << 30;

	pub fn core_types(cpu_ids: &[usize]) -> Option<BTreeMap<usize, AmdCoreType>> {
		// Pinning changes the calling thread's affinity, so a helper thread
		// does it and the caller's stays as it was.
		thread::scope(|scope| scope.spawn(|| read_all(cpu_ids)).join().ok().flatten())
	}

	fn read_all(cpu_ids: &[usize]) -> Option<BTreeMap<usize, AmdCoreType>> {
		if !supported() {
			return None;
		}
		cpu_ids
			.iter()
			.map(|&cpu| Some((cpu, read_on(cpu)?)))
			.collect()
	}

	/// Pins this thread to `cpu` and reads that core's type there.
	fn read_on(cpu: usize) -> Option<AmdCoreType> {
		let mut set = CpuSet::new();
		set.set(cpu).ok()?;
		sched_setaffinity(Pid::from_raw(0), &set).ok()?;
		if sched_getcpu().ok()? != cpu || !supported() {
			return None;
		}
		decode(__cpuid_count(TOPOLOGY, 0).ebx)
	}

	/// The leaf exists (the highest extended leaf reaches it) and reports
	/// heterogeneous cores; only then is its core type meaningful.
	fn supported() -> bool {
		__cpuid_count(EXTENDED_MAX, 0).eax >= TOPOLOGY
			&& __cpuid_count(TOPOLOGY, 0).eax & HETEROGENEOUS_CORES != 0
	}
}

#[cfg(test)]
mod tests {
	use super::{AmdCoreType, decode};

	#[test]
	fn decodes_core_type() {
		assert_eq!(decode(0x0000_0018), Some(AmdCoreType::Performance));
		assert_eq!(decode(0x1000_0018), Some(AmdCoreType::Efficiency));
		assert_eq!(decode(0x2000_0000), None);
	}
}
