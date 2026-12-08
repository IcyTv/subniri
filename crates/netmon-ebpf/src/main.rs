//! Per-process TCP/UDP byte accounting.
//!
//! `fexit` hooks on the socket-layer send/receive functions run in the context
//! of the task doing the I/O, so `bpf_get_current_pid_tgid()` attributes the
//! bytes to the right process. Payload bytes are counted (no headers or
//! retransmits). Unix sockets are deliberately not hooked: Wayland and D-Bus
//! traffic would swamp the numbers.
#![no_std]
#![no_main]
// The BPF target has no `AtomicU64` (no CAS), but LLVM lowers an atomic add
// whose result is unused to the BPF `lock add` instruction.
#![feature(core_intrinsics)]
#![allow(internal_features)]

use core::intrinsics::{AtomicOrdering, atomic_xadd};

use aya_ebpf::{
	bindings::BPF_NOEXIST,
	helpers::bpf_get_current_pid_tgid,
	macros::{btf_tracepoint, fexit, map},
	maps::LruHashMap,
	programs::{BtfTracePointContext, FExitContext},
};
use netmon_common::{MAX_PROCESSES, Traffic};

#[map(name = "TRAFFIC")]
static TRAFFIC: LruHashMap<u32, Traffic> = LruHashMap::with_max_entries(MAX_PROCESSES, 0);

#[derive(Clone, Copy)]
enum Direction {
	Tx,
	Rx,
}

#[inline(always)]
fn account(ctx: &FExitContext, direction: Direction) {
	let Ok(bytes) = ctx.ret::<i32>() else {
		return;
	};
	let Ok(bytes) = u64::try_from(bytes) else {
		return;
	};
	if bytes == 0 {
		return;
	}

	#[expect(
		clippy::cast_possible_truncation,
		reason = "upper 32 bits are the tgid"
	)]
	let tgid = (bpf_get_current_pid_tgid() >> 32) as u32;

	let entry = match TRAFFIC.get_ptr_mut(&tgid) {
		Some(entry) => entry,
		None => {
			// Another CPU may insert concurrently; NOEXIST makes that harmless.
			let _ = TRAFFIC.insert(&tgid, &Traffic::default(), u64::from(BPF_NOEXIST));
			let Some(entry) = TRAFFIC.get_ptr_mut(&tgid) else {
				return;
			};
			entry
		}
	};

	// SAFETY: `entry` points into a live map value of type `Traffic`, which is
	// `repr(C)` with naturally aligned `u64` fields. Threads of one process can
	// account concurrently on different CPUs, so the adds must be atomic.
	unsafe {
		let counter = match direction {
			Direction::Tx => &raw mut (*entry).tx,
			Direction::Rx => &raw mut (*entry).rx,
		};
		atomic_xadd::<u64, u64, { AtomicOrdering::Relaxed }>(counter, bytes);
	}
}

#[fexit(function = "tcp_sendmsg")]
pub fn tcp_sendmsg_exit(ctx: FExitContext) {
	account(&ctx, Direction::Tx);
}

#[fexit(function = "tcp_recvmsg")]
pub fn tcp_recvmsg_exit(ctx: FExitContext) {
	account(&ctx, Direction::Rx);
}

#[fexit(function = "udp_sendmsg")]
pub fn udp_sendmsg_exit(ctx: FExitContext) {
	account(&ctx, Direction::Tx);
}

#[fexit(function = "udp_recvmsg")]
pub fn udp_recvmsg_exit(ctx: FExitContext) {
	account(&ctx, Direction::Rx);
}

#[fexit(function = "udpv6_sendmsg")]
pub fn udpv6_sendmsg_exit(ctx: FExitContext) {
	account(&ctx, Direction::Tx);
}

#[fexit(function = "udpv6_recvmsg")]
pub fn udpv6_recvmsg_exit(ctx: FExitContext) {
	account(&ctx, Direction::Rx);
}

/// `sched_process_exit(struct task_struct *p, bool group_dead)` fires in the
/// exiting task's context. Drop the entry once the whole thread group is gone,
/// so a reused PID starts from zero.
#[btf_tracepoint(function = "sched_process_exit")]
pub fn sched_process_exit(ctx: BtfTracePointContext) {
	let group_dead: u64 = ctx.arg(1);
	if group_dead & 0xff == 0 {
		return;
	}
	#[expect(
		clippy::cast_possible_truncation,
		reason = "upper 32 bits are the tgid"
	)]
	let tgid = (bpf_get_current_pid_tgid() >> 32) as u32;
	let _ = TRAFFIC.remove(&tgid);
}

#[unsafe(link_section = "license")]
#[unsafe(no_mangle)]
static LICENSE: [u8; 13] = *b"Dual MIT/GPL\0";

#[cfg(not(test))]
#[panic_handler]
fn panic(_info: &core::panic::PanicInfo) -> ! {
	loop {}
}
