//! Why a CPU runs below its maximum clock, where an unprivileged process can
//! tell.
//!
//! Throttling itself is detected for every CPU from clocks and load alone (see
//! `cpu::classify`): a fully busy thread runs at its maximum clock unless
//! something holds it back. This module only adds the *reason*, from the two
//! sources a normal user can read:
//!
//! - Intel's `thermal_throttle` time counters in sysfs ([`IntelThermal`]),
//!   per CPU, thermal only.
//! - An AMD APU's `gpu_metrics` throttle residency (read in `gpu`), for the
//!   whole package, power and thermal limits. Systems with a dedicated GPU and
//!   no APU do not have it.
//!
//! # A privileged helper, later
//!
//! The full picture (power limits on Intel, anything on AMD desktops) needs
//! root. The plan is a separate helper following `subniri-netmon`: a D-Bus
//! activated system-bus service with only the capabilities it needs, exiting
//! when idle, that the task manager asks once per tick. It would read:
//!
//! - **Intel:** the MSRs through `/dev/cpu/*/msr` (CAP_SYS_RAWIO and the `msr`
//!   module). `IA32_THERM_STATUS` (`0x19C`, per core) and
//!   `IA32_PACKAGE_THERM_STATUS` (`0x1B1`): bit 0 is thermal throttling now,
//!   bit 1 its sticky log; bits 10 and 11 cover power limits.
//!   `MSR_CORE_PERF_LIMIT_REASONS` (`0x64F`, not on every model) breaks the
//!   cause down into thermal, PL1, PL2, current, VR and more. Reads only;
//!   kernel lockdown under Secure Boot blocks MSR writes, not reads.
//! - **AMD:** the SMU's power-management table through the out-of-tree
//!   `ryzen_smu` module: PPT, TDC, EDC and THM values next to their limits (a
//!   value at its limit is what holds the CPU back), and per-core
//!   temperatures, clocks and power, which k10temp does not have. Caveats:
//!   - The table's layout differs per family and firmware version and is
//!     undocumented; tools like ZenStates and ryzenadj keep per-SKU offset
//!     tables, and Strix Point support exists only in community forks. Each
//!     new CPU is maintenance.
//!   - `ryzen_smu` also accepts SMU commands, which can change power limits.
//!     The helper must only ever read the table, and the module's sysfs must
//!     stay root-only.
//!   - Out-of-tree modules must be signed under Secure Boot (limine) and pass
//!     nixpkgs' module aggregation, as the `nxp-pn5xx` override on peregrine
//!     already has to.
//!   - zenpower3 was considered for temperatures and rejected: per-CCD
//!     temperatures only, conflicts with k10temp, unmaintained.
//!
//! The helper would only be another source of [`ThrottleReason`]s (and
//! temperatures); the clock check, the history and the graphs stay as they
//! are.

use std::{
	fs,
	path::{Path, PathBuf},
	time::{Duration, Instant},
};

/// Busy enough that the governor asks for the maximum clock: a CPU thread's
/// or a GPU's busy share.
pub const SATURATED: f32 = 0.9;
/// The share of the tick a counter must report to name a reason.
pub const REASON_SHARE: f32 = 0.25;

/// How a clock relates to its limits over one tick: a CPU core group's (see
/// `cpu::classify`) or a GPU's (see `gpu`). GPUs have no base clock to fall
/// below, only [`Self::Boosting`] and [`Self::Throttled`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ClockState {
	/// Below the base clock: idle or lightly loaded.
	BelowBase,
	/// At or above the base clock (a GPU: running freely), held back by
	/// nothing.
	#[default]
	Boosting,
	/// Held below the maximum clock; the reason where one could be read.
	Throttled(Option<ThrottleReason>),
}

impl ClockState {
	/// Throttled when the package spent at least [`REASON_SHARE`] of the tick
	/// at a limit, for the larger reason; else boosting.
	pub fn of_package(package: PackageThrottle) -> Self {
		let PackageThrottle { power, thermal } = package;
		if power.max(thermal) < REASON_SHARE {
			return Self::Boosting;
		}
		Self::Throttled(Some(if thermal >= power {
			ThrottleReason::Thermal
		} else {
			ThrottleReason::Power
		}))
	}
}

/// What held the CPU below its maximum clock.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ThrottleReason {
	/// A power limit (AMD's SPL, fPPT, sPPT; Intel's PL1, PL2).
	Power,
	/// A temperature limit, PROCHOT included.
	Thermal,
}

impl ThrottleReason {
	/// In words, for the Clocks card's header.
	pub fn label(self) -> &'static str {
		match self {
			Self::Power => "power limit",
			Self::Thermal => "thermal",
		}
	}
}

/// When the CPU or a GPU was last throttled, for longer than the graphs'
/// history reaches.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LastThrottle {
	/// The last tick it was throttled.
	pub at: Instant,
	/// Whether it still was on the latest tick.
	pub ongoing: bool,
	/// A GPU rather than the CPU.
	pub gpu: bool,
	pub reason: Option<ThrottleReason>,
}

impl LastThrottle {
	/// Records one tick: `cpu` and `gpus` are the states of the CPU's core
	/// groups and of the GPUs. The CPU wins when both are throttled, and a
	/// known reason over none.
	pub fn record(
		last: &mut Option<Self>, cpu: impl IntoIterator<Item = ClockState>,
		gpus: impl IntoIterator<Item = ClockState>, now: Instant,
	) {
		let throttled = |states: &mut dyn Iterator<Item = ClockState>| {
			states
				.filter_map(|state| match state {
					ClockState::Throttled(reason) => Some(reason),
					_ => None,
				})
				.max_by_key(Option::is_some)
		};
		let found = match throttled(&mut cpu.into_iter()) {
			Some(reason) => Some((false, reason)),
			None => throttled(&mut gpus.into_iter()).map(|reason| (true, reason)),
		};
		match (found, last.as_mut()) {
			(Some((gpu, reason)), _) => {
				*last = Some(Self {
					at: now,
					ongoing: true,
					gpu,
					reason,
				})
			}
			(None, Some(last)) => last.ongoing = false,
			(None, None) => {}
		}
	}

	/// `throttled now · power limit`, `GPU throttled 22 s ago`.
	pub fn describe(&self, now: Instant) -> String {
		let who = if self.gpu {
			"GPU throttled"
		} else {
			"throttled"
		};
		let when = if self.ongoing {
			"now".to_owned()
		} else {
			let secs = now.saturating_duration_since(self.at).as_secs();
			match secs {
				..60 => format!("{secs} s ago"),
				..3600 => format!("{} min ago", secs / 60),
				_ => format!("{} h ago", secs / 3600),
			}
		};
		match self.reason {
			Some(reason) => format!("{who} {when} · {}", reason.label()),
			None => format!("{who} {when}"),
		}
	}
}

/// The share of the last tick the whole package spent at a power or thermal
/// limit, each in `0.0..=1.0`.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct PackageThrottle {
	pub power: f32,
	pub thermal: f32,
}

/// The share of `elapsed` a cumulative millisecond counter advanced by.
/// Missing readings and counters that went backwards (a reset) count as 0.
pub fn share(prev: Option<u64>, cur: Option<u64>, elapsed: Duration) -> f32 {
	let (Some(prev), Some(cur)) = (prev, cur) else {
		return 0.0;
	};
	let elapsed_ms = elapsed.as_secs_f32() * 1000.0;
	if elapsed_ms <= 0.0 {
		return 0.0;
	}
	(cur.saturating_sub(prev) as f32 / elapsed_ms).clamp(0.0, 1.0)
}

/// Intel's per-CPU thermal throttle time,
/// `cpuN/thermal_throttle/{core,package}_throttle_total_time_ms`.
pub struct IntelThermal {
	/// `/sys/devices/system/cpu`, or a fake one in tests.
	root: PathBuf,
	cpu_ids: Vec<usize>,
	/// The previous `(core, package)` totals, per position.
	prev: Vec<(Option<u64>, Option<u64>)>,
}

impl IntelThermal {
	/// `None` where the counters do not exist: AMD, or a kernel without the
	/// time totals.
	pub fn new(cpu_ids: &[usize]) -> Option<Self> {
		Self::with_root(Path::new("/sys/devices/system/cpu"), cpu_ids)
	}

	fn with_root(root: &Path, cpu_ids: &[usize]) -> Option<Self> {
		let first = *cpu_ids.first()?;
		if !counter(root, first, "core").exists() {
			return None;
		}
		let mut thermal = Self {
			root: root.to_owned(),
			cpu_ids: cpu_ids.to_vec(),
			prev: Vec::new(),
		};
		thermal.prev = thermal.read();
		Some(thermal)
	}

	fn read(&self) -> Vec<(Option<u64>, Option<u64>)> {
		self.cpu_ids
			.iter()
			.map(|&cpu| {
				let read = |scope| {
					fs::read_to_string(counter(&self.root, cpu, scope))
						.ok()?
						.trim()
						.parse()
						.ok()
				};
				(read("core"), read("package"))
			})
			.collect()
	}

	/// Each position's thermal share of the `elapsed` since the last call:
	/// the larger of its core's and its package's.
	pub fn shares(&mut self, elapsed: Duration) -> Vec<f32> {
		let cur = self.read();
		let shares = self
			.prev
			.iter()
			.zip(&cur)
			.map(|(prev, cur)| share(prev.0, cur.0, elapsed).max(share(prev.1, cur.1, elapsed)))
			.collect();
		self.prev = cur;
		shares
	}
}

fn counter(root: &Path, cpu: usize, scope: &str) -> PathBuf {
	root.join(format!(
		"cpu{cpu}/thermal_throttle/{scope}_throttle_total_time_ms"
	))
}

#[cfg(test)]
mod tests {
	use std::{fs, time::Duration};

	use std::time::Instant;

	use super::{ClockState, IntelThermal, LastThrottle, ThrottleReason, share};

	#[test]
	fn remembers_the_last_throttle() {
		let start = Instant::now();
		let mut last = None;
		LastThrottle::record(&mut last, [ClockState::Boosting], [], start);
		assert_eq!(last, None);

		// The GPU alone; then the CPU with a reason, which wins.
		let gpu = [ClockState::Throttled(None)];
		LastThrottle::record(&mut last, [ClockState::BelowBase], gpu, start);
		assert_eq!(last.unwrap().describe(start), "GPU throttled now");
		let cpu = [
			ClockState::Throttled(None),
			ClockState::Throttled(Some(ThrottleReason::Power)),
		];
		LastThrottle::record(&mut last, cpu, gpu, start);
		assert_eq!(last.unwrap().describe(start), "throttled now · power limit");

		// It ends, and ages.
		LastThrottle::record(&mut last, [ClockState::Boosting], [], start);
		let describe = |secs| last.unwrap().describe(start + Duration::from_secs(secs));
		assert_eq!(describe(22), "throttled 22 s ago · power limit");
		assert_eq!(describe(4 * 60 + 5), "throttled 4 min ago · power limit");
		assert_eq!(describe(2 * 3600), "throttled 2 h ago · power limit");
	}

	#[test]
	fn shares_of_the_tick() {
		let second = Duration::from_secs(1);
		assert_eq!(share(Some(100), Some(350), second), 0.25);
		assert_eq!(share(Some(0), Some(5000), second), 1.0);
		// A reset, or a missing reading.
		assert_eq!(share(Some(500), Some(10), second), 0.0);
		assert_eq!(share(None, Some(10), second), 0.0);
		assert_eq!(share(Some(0), Some(10), Duration::ZERO), 0.0);
	}

	#[test]
	fn reads_intel_counters() {
		let root = std::env::temp_dir().join(format!("subniri-thermal-{}", std::process::id()));
		let write = |cpu: usize, core: u64, package: u64| {
			let dir = root.join(format!("cpu{cpu}/thermal_throttle"));
			fs::create_dir_all(&dir).unwrap();
			fs::write(dir.join("core_throttle_total_time_ms"), format!("{core}\n")).unwrap();
			fs::write(
				dir.join("package_throttle_total_time_ms"),
				format!("{package}\n"),
			)
			.unwrap();
		};
		write(0, 0, 0);
		write(1, 0, 0);
		let mut thermal = IntelThermal::with_root(&root, &[0, 1]).unwrap();
		// cpu0's core throttled half the tick; the package a tenth.
		write(0, 500, 100);
		write(1, 0, 100);
		assert_eq!(thermal.shares(Duration::from_secs(1)), [0.5, 0.1]);
		fs::remove_dir_all(&root).unwrap();

		assert!(IntelThermal::with_root(&root, &[0]).is_none());
	}
}
