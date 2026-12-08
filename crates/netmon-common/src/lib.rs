//! Types shared between `netmon-ebpf` (kernel side) and `netmon` (userspace).
//!
//! Also a path dependency of the separate `netmon-ebpf` workspace, so it must
//! stay `no_std` and dependency-free without the `user` feature.
#![no_std]

/// Per-process (thread-group) byte counters, keyed by tgid in the `TRAFFIC` map.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Traffic {
	/// Bytes successfully sent through TCP/UDP sockets.
	pub tx: u64,
	/// Bytes successfully received through TCP/UDP sockets.
	pub rx: u64,
}

/// Name of the per-process counter map in the eBPF object.
pub const TRAFFIC_MAP: &str = "TRAFFIC";

/// Maximum number of tracked processes. Entries are removed on process exit;
/// the map is an LRU so a burst of short-lived processes can't fill it.
pub const MAX_PROCESSES: u32 = 16384;

// SAFETY: `Traffic` is `repr(C)`, `Copy`, and consists only of integers, so any
// bit pattern is valid and it has no padding.
#[cfg(feature = "user")]
unsafe impl aya::Pod for Traffic {}
