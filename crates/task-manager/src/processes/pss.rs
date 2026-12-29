//! Proportional set size (PSS) per process, read in the background on a budget.
//!
//! RSS counts a shared page once for every process that maps it, so summing
//! RSS over a process tree overcounts, by ~80% for a browser whose renderers
//! share memory. PSS splits each shared page evenly between its users, so it
//! adds up. It comes from `/proc/<pid>/smaps_rollup`, for which the kernel
//! walks every mapping: tens of milliseconds for a process with gigabytes
//! mapped, and no way to stop part-way.
//!
//! So reads happen on a blocking thread, a few per refresh, and between reads
//! memory is estimated from the last reading plus the change in RSS since:
//! what a process allocates is almost always its own, so that is exact for
//! the common case of a growing heap. Reads go where the estimate is most
//! likely off, per millisecond spent, preferring processes on screen. Two
//! token buckets bound the average cost; each read is charged what it
//! actually took, so one slow read just pauses the next few refreshes.

use std::time::{Duration, Instant};

use crate::procfs_reader::{ProcFs, ReadError, Rollup};

/// Budget refilled per refresh for reads where the estimate is likely off.
const PRIORITY_REFILL_MS: f64 = 7.5;
/// Budget refilled per refresh for the background sweep.
const SWEEP_REFILL_MS: f64 = 2.5;
/// Unspent budget saved up; more than the slowest single read, so every read
/// is eventually affordable.
const BUCKET_CAP_MS: f64 = 250.0;
/// Budget for the first refresh, enough to read nearly every process at once
/// (a full sweep takes ~0.3 s). Otherwise memory starts out as RSS and sinks
/// towards PSS over many refreshes, a few processes at a time.
const WARMUP_MS: f64 = 1000.0;
/// A reading's expected error below which it isn't worth renewing early.
const MIN_ERROR_BYTES: f64 = 1024.0 * 1024.0;
/// Refreshes after which the sweep renews a reading anyway.
const SWEEP_AGE: u64 = 120;
/// Cost guess before a process's first read, which scales with what it maps.
const BASE_COST_MS: f64 = 0.1;
const COST_MS_PER_MIB: f64 = 0.03;

/// A process's last PSS reading.
#[derive(Debug, Clone, Copy)]
struct Reading {
	pss: u64,
	/// RSS when read, to estimate from.
	rss: u64,
	generation: u64,
}

/// What a process needs for PSS estimates and scheduling.
#[derive(Debug, Default)]
pub(super) struct PssState {
	reading: Option<Reading>,
	/// How long the last read took.
	cost: Option<Duration>,
	/// A process in the same cgroup started or exited since the reading, so
	/// the shared pages may be split differently now.
	stale: bool,
	/// Reading failed for good (another user's process, without ptrace
	/// access); memory stays RSS.
	unreadable: bool,
	in_flight: bool,
}

impl PssState {
	/// The memory to show for a process with `rss` now: the estimated PSS,
	/// or RSS before the first reading.
	pub fn memory(&self, rss: u64) -> u64 {
		match self.reading {
			None => rss,
			Some(reading) => (reading.pss as i128 + rss as i128 - reading.rss as i128)
				.clamp(0, rss as i128) as u64,
		}
	}

	/// Marks the reading as possibly off because sharing partners changed.
	pub fn mark_stale(&mut self) {
		if self.reading.is_some() {
			self.stale = true;
		}
	}

	/// How far off the estimate may be, in bytes: RSS change since the
	/// reading counts in proportion to how shared the process was, and a
	/// stale reading may be off by all of its shared memory.
	fn expected_error(&self, reading: &Reading, rss: u64) -> f64 {
		let shared = reading.rss.saturating_sub(reading.pss) as f64;
		let shared_fraction = if reading.rss > 0 {
			shared / reading.rss as f64
		} else {
			0.0
		};
		let drift = rss.abs_diff(reading.rss) as f64;
		drift * shared_fraction + if self.stale { shared } else { 0.0 }
	}

	fn predicted_cost_ms(&self, rss: u64) -> f64 {
		self.cost.map_or_else(
			|| BASE_COST_MS + rss as f64 / (1024.0 * 1024.0) * COST_MS_PER_MIB,
			|cost| cost.as_secs_f64() * 1000.0,
		)
	}

	/// This process as a read candidate, or `None` if it shouldn't be read.
	pub fn candidate(
		&self, pid: i32, starttime: u64, rss: u64, visible: bool, generation: u64,
	) -> Option<Candidate> {
		if self.unreadable || self.in_flight {
			return None;
		}
		let cost_ms = self.predicted_cost_ms(rss);
		let (error, age) = match &self.reading {
			// Unknown until read; shared memory is often a large part.
			None => (rss as f64 / 2.0, u64::MAX),
			Some(reading) => (
				self.expected_error(reading, rss),
				generation - reading.generation,
			),
		};
		Some(Candidate {
			pid,
			starttime,
			never_read: self.reading.is_none(),
			visible,
			error,
			cost_ms,
			age,
		})
	}

	pub fn sent(&mut self) {
		self.in_flight = true;
	}

	/// Applies the outcome of a read, as of refresh `generation`.
	pub fn received(&mut self, outcome: &Outcome, generation: u64) {
		self.in_flight = false;
		match outcome {
			Outcome::Read { rollup, cost } => {
				self.reading = Some(Reading {
					pss: rollup.pss,
					rss: rollup.rss,
					generation,
				});
				self.cost = Some(*cost);
				self.stale = false;
			}
			Outcome::Unreadable => self.unreadable = true,
			Outcome::Gone => {}
		}
	}
}

#[derive(Debug, Clone, Copy)]
pub(super) struct Candidate {
	pid: i32,
	starttime: u64,
	never_read: bool,
	visible: bool,
	/// Expected error of the current estimate, in bytes.
	error: f64,
	cost_ms: f64,
	/// Refreshes since the last reading.
	age: u64,
}

impl Candidate {
	/// Lower tiers are read first; `None` if only the sweep would read it.
	fn tier(&self) -> Option<u8> {
		match (
			self.visible,
			self.never_read || self.error >= MIN_ERROR_BYTES,
		) {
			(true, _) if self.never_read => Some(0),
			(true, true) => Some(1),
			(false, true) => Some(2),
			(_, false) => None,
		}
	}

	fn value(&self) -> f64 {
		self.error / self.cost_ms.max(0.01)
	}
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Bucket {
	Priority,
	Sweep,
}

#[derive(Debug, Clone, Copy)]
pub(super) struct Request {
	pub pid: i32,
	pub starttime: u64,
	bucket: Bucket,
	predicted_ms: f64,
}

#[derive(Debug, Clone)]
pub enum Outcome {
	Read {
		rollup: Rollup,
		cost: Duration,
	},
	/// Can't be read, now or later.
	Unreadable,
	/// Exited, or a read error worth retrying later.
	Gone,
}

/// The results of one batch of reads, for `Processes::pss_received`.
#[derive(Debug, Clone)]
pub struct PssBatch(pub(super) Vec<(Request, Outcome)>);

/// Decides what to read and keeps the budget.
pub(super) struct Scheduler {
	/// Milliseconds of reading left; negative after a read that took longer
	/// than predicted.
	priority: f64,
	sweep: f64,
	pending: bool,
}

impl Default for Scheduler {
	fn default() -> Self {
		Self {
			priority: WARMUP_MS,
			sweep: SWEEP_REFILL_MS,
			pending: false,
		}
	}
}

impl Scheduler {
	/// Refills the budget for one refresh and picks the reads to make, unless
	/// a batch is still in flight.
	pub fn plan(&mut self, mut candidates: Vec<Candidate>) -> Vec<Request> {
		// The cap limits refills only, so the warm-up budget isn't clipped.
		refill(&mut self.priority, PRIORITY_REFILL_MS);
		refill(&mut self.sweep, SWEEP_REFILL_MS);
		if self.pending {
			return Vec::new();
		}

		let mut requests = Vec::new();
		let mut take = |tokens: &mut f64, bucket, candidate: &Candidate| {
			// Wait for the most valuable read rather than letting cheaper
			// ones starve it; the cap keeps any read affordable eventually.
			if *tokens < candidate.cost_ms.min(BUCKET_CAP_MS) {
				return false;
			}
			*tokens -= candidate.cost_ms;
			requests.push(Request {
				pid: candidate.pid,
				starttime: candidate.starttime,
				bucket,
				predicted_ms: candidate.cost_ms,
			});
			true
		};

		// Tier, then the most error removed per millisecond.
		candidates.sort_by(|a, b| {
			let tier = |c: &Candidate| c.tier().unwrap_or(u8::MAX);
			tier(a).cmp(&tier(b)).then(b.value().total_cmp(&a.value()))
		});
		let split = candidates.partition_point(|c| c.tier().is_some());
		let (prioritized, rest) = candidates.split_at_mut(split);
		for candidate in prioritized.iter() {
			if !take(&mut self.priority, Bucket::Priority, candidate) {
				break;
			}
		}

		// The sweep renews the oldest readings, so every estimate is
		// corrected eventually. With nothing more urgent, it may use the
		// priority budget too.
		let mut sweepable = rest
			.iter_mut()
			.filter(|c| c.age >= SWEEP_AGE)
			.collect::<Vec<_>>();
		sweepable.sort_by(|a, b| b.age.cmp(&a.age));
		for candidate in sweepable {
			if !take(&mut self.sweep, Bucket::Sweep, candidate)
				&& !(prioritized.is_empty()
					&& take(&mut self.priority, Bucket::Priority, candidate))
			{
				break;
			}
		}

		self.pending = !requests.is_empty();
		requests
	}

	/// Charges the difference between what reads took and what was predicted.
	pub fn received(&mut self, batch: &PssBatch) {
		self.pending = false;
		for (request, outcome) in &batch.0 {
			let actual_ms = match outcome {
				Outcome::Read { cost, .. } => cost.as_secs_f64() * 1000.0,
				Outcome::Unreadable | Outcome::Gone => 0.0,
			};
			let tokens = match request.bucket {
				Bucket::Priority => &mut self.priority,
				Bucket::Sweep => &mut self.sweep,
			};
			*tokens -= actual_ms - request.predicted_ms;
		}
	}
}

fn refill(tokens: &mut f64, amount: f64) {
	if *tokens < BUCKET_CAP_MS {
		*tokens = (*tokens + amount).min(BUCKET_CAP_MS);
	}
}

/// Reads `requests` on a blocking thread.
pub(super) async fn read(requests: Vec<Request>) -> PssBatch {
	let to_read = requests.clone();
	let outcomes = tokio::task::spawn_blocking(move || {
		let mut proc_fs = match ProcFs::open() {
			Ok(proc_fs) => proc_fs,
			Err(error) => {
				log::error!("Failed to open /proc for PSS reads: {error}");
				return to_read.iter().map(|_| Outcome::Gone).collect();
			}
		};
		to_read
			.iter()
			.map(|request| {
				let start = Instant::now();
				match proc_fs.smaps_rollup(request.pid) {
					Ok(rollup) => Outcome::Read {
						rollup,
						cost: start.elapsed(),
					},
					Err(ReadError::Denied) => Outcome::Unreadable,
					Err(ReadError::Gone) => Outcome::Gone,
					Err(error) => {
						log::warn!("Failed to read PSS of process {}: {error}", request.pid);
						Outcome::Unreadable
					}
				}
			})
			.collect::<Vec<_>>()
	})
	.await
	.unwrap_or_else(|error| {
		log::error!("PSS reader failed: {error}");
		Vec::new()
	});
	PssBatch(requests.into_iter().zip(outcomes).collect())
}

#[cfg(test)]
mod tests {
	use super::*;

	const MIB: u64 = 1024 * 1024;

	fn read_state(pss: u64, rss: u64) -> PssState {
		let mut state = PssState::default();
		state.received(
			&Outcome::Read {
				rollup: Rollup { rss, pss },
				cost: Duration::from_millis(1),
			},
			0,
		);
		state
	}

	#[test]
	fn estimates_from_rss_change() {
		assert_eq!(PssState::default().memory(100 * MIB), 100 * MIB);

		let state = read_state(60 * MIB, 100 * MIB);
		assert_eq!(state.memory(100 * MIB), 60 * MIB);
		// Growth counts in full; shrinking can't go below zero or above RSS.
		assert_eq!(state.memory(150 * MIB), 110 * MIB);
		assert_eq!(state.memory(20 * MIB), 0);
	}

	#[test]
	fn private_growth_has_no_expected_error() {
		let state = read_state(100 * MIB, 100 * MIB);
		let reading = state.reading.unwrap();
		assert_eq!(state.expected_error(&reading, 500 * MIB), 0.0);
	}

	#[test]
	fn stale_shared_reading_may_be_off_by_its_shared_memory() {
		let mut state = read_state(40 * MIB, 100 * MIB);
		state.mark_stale();
		let reading = state.reading.unwrap();
		assert_eq!(state.expected_error(&reading, 100 * MIB), (60 * MIB) as f64);
	}

	fn candidate(pid: i32, visible: bool, never_read: bool, error: f64, cost_ms: f64) -> Candidate {
		Candidate {
			pid,
			starttime: 0,
			never_read,
			visible,
			error,
			cost_ms,
			age: if never_read { u64::MAX } else { 0 },
		}
	}

	fn pids(requests: &[Request]) -> Vec<i32> {
		requests.iter().map(|request| request.pid).collect()
	}

	#[test]
	fn visible_first_then_by_value() {
		let mut scheduler = Scheduler {
			priority: 100.0,
			..Scheduler::default()
		};
		let requests = scheduler.plan(vec![
			candidate(1, false, false, 10.0 * MIB as f64, 1.0),
			candidate(2, true, false, 2.0 * MIB as f64, 1.0),
			candidate(3, true, true, 1.0, 1.0),
			candidate(4, false, false, 20.0 * MIB as f64, 1.0),
			// Too small an error to read early.
			candidate(5, true, false, 1000.0, 1.0),
		]);
		assert_eq!(pids(&requests), [3, 2, 4, 1]);
	}

	#[test]
	fn waits_for_an_expensive_read_and_charges_actual_cost() {
		let mut scheduler = Scheduler {
			priority: 0.0,
			..Scheduler::default()
		};
		let expensive = || vec![candidate(1, true, true, 0.0, 60.0)];
		let mut refreshes = 0;
		let requests = loop {
			refreshes += 1;
			let requests = scheduler.plan(expensive());
			if !requests.is_empty() {
				break requests;
			}
		};
		assert_eq!(refreshes, 8);

		// It took longer than predicted: the next refreshes read nothing.
		scheduler.received(&PssBatch(vec![(
			requests[0],
			Outcome::Read {
				rollup: Rollup { rss: 0, pss: 0 },
				cost: Duration::from_millis(100),
			},
		)]));
		assert!(scheduler.priority < 0.0);
		assert!(
			scheduler
				.plan(vec![candidate(2, true, true, 0.0, 1.0)])
				.is_empty()
		);
	}

	#[test]
	fn warmup_reads_everything_at_once() {
		let mut scheduler = Scheduler::default();
		let candidates = (0..100)
			.map(|pid| candidate(pid, false, true, 0.0, 5.0))
			.collect();
		assert_eq!(scheduler.plan(candidates).len(), 100);

		// After that, refills don't restore the warm-up budget.
		scheduler.pending = false;
		scheduler.priority = 0.0;
		let candidates = (0..100)
			.map(|pid| candidate(pid, false, true, 0.0, 5.0))
			.collect();
		assert_eq!(scheduler.plan(candidates).len(), 1);
	}

	#[test]
	fn nothing_planned_while_a_batch_is_in_flight() {
		let mut scheduler = Scheduler::default();
		assert_eq!(
			pids(&scheduler.plan(vec![candidate(1, true, true, 0.0, 1.0)])),
			[1]
		);
		assert!(
			scheduler
				.plan(vec![candidate(2, true, true, 0.0, 1.0)])
				.is_empty()
		);
	}

	#[test]
	fn sweep_renews_old_readings() {
		let mut scheduler = Scheduler::default();
		let mut old = candidate(1, false, false, 0.0, 1.0);
		old.age = SWEEP_AGE;
		let fresh = candidate(2, false, false, 0.0, 1.0);
		assert_eq!(pids(&scheduler.plan(vec![fresh, old])), [1]);
	}
}
