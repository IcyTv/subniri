//! CPU usage, clock, load average, package temperature and governor.

use std::{
	collections::{BTreeMap, BTreeSet},
	fs,
	path::{Path as FsPath, PathBuf},
	time::Instant,
};

use procfs::{CpuInfo, CpuTime, Current, CurrentSI, KernelStats, LoadAverage};

use super::{
	core_type::{AmdCoreType, amd_core_types},
	history::History,
	throttle::{
		ClockState, IntelThermal, PackageThrottle, REASON_SHARE, SATURATED, ThrottleReason,
	},
};

/// Shares of all CPU time over one tick, each in `0.0..=1.0`.
#[derive(Debug, Clone, Copy, Default)]
pub struct Sample {
	pub user: f32,
	pub system: f32,
}

/// A core type, where it is known: from sysfs on Intel hybrid CPUs, from CPUID
/// on AMD ones (see [`amd_core_types`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum CoreKind {
	/// AMD's full-size cores (Zen 5).
	Classic,
	/// AMD's compact cores (Zen 5c).
	Compact,
	Performance,
	Efficiency,
	/// Efficiency cores outside the compute tile, boosting much lower than the
	/// others (Meteor Lake's low-power island).
	LowPowerEfficiency,
}

impl CoreKind {
	/// A short name: the Zen generation on AMD (`Zen 5`, `Zen 5c`) where it is
	/// known (see [`zen_generation`]), Intel's own names otherwise.
	fn name(self, zen: Option<&str>) -> String {
		match self {
			Self::Classic => zen.unwrap_or("Classic").to_owned(),
			Self::Compact => zen.map_or_else(|| "Compact".to_owned(), |zen| format!("{zen}c")),
			Self::Performance => "P-cores".to_owned(),
			Self::Efficiency => "E-cores".to_owned(),
			Self::LowPowerEfficiency => "LP E-cores".to_owned(),
		}
	}

	/// A tag for each core of this kind in per-core views, where the fastest
	/// kinds (Zen 5, P-cores) go untagged: `5c`, `E`, `LP E`.
	fn tag(self, zen: Option<&str>) -> Option<String> {
		match self {
			Self::Classic | Self::Performance => None,
			Self::Compact => Some(zen.and_then(|zen| zen.strip_prefix("Zen ")).map_or_else(
				|| "compact".to_owned(),
				|generation| format!("{generation}c"),
			)),
			Self::Efficiency => Some("E".to_owned()),
			Self::LowPowerEfficiency => Some("LP E".to_owned()),
		}
	}
}

/// The Zen generation from the family and model, by the kernel's ranges
/// (`arch/x86/kernel/cpu/amd.c`). Only the generations that have compact
/// cores matter here.
fn zen_generation(cpu_info: &CpuInfo) -> Option<&'static str> {
	if cpu_info.get_field(0, "vendor_id")?.trim() != "AuthenticAMD" {
		return None;
	}
	let family: u32 = cpu_info.get_field(0, "cpu family")?.trim().parse().ok()?;
	let model: u32 = cpu_info.get_field(0, "model")?.trim().parse().ok()?;
	match (family, model) {
		(0x19, 0x10..=0x1f | 0x60..=0xaf) => Some("Zen 4"),
		(0x1a, 0x00..=0x2f | 0x40..=0x4f | 0x60..=0x7f) => Some("Zen 5"),
		(0x1a, 0x50..=0x5f | 0x80..=0xaf | 0xc0..=0xcf) => Some("Zen 6"),
		_ => None,
	}
}

/// Threads of one socket and core type that boost to about the same clock: on
/// hybrid CPUs the full and the compact or efficiency cores (Zen 5 and Zen 5c,
/// P- and E-cores).
pub struct CoreGroup {
	/// Positions of the group's threads in [`Cpu::per_cpu`].
	threads: Vec<usize>,
	/// The socket (`physical id`), only on systems with more than one.
	pub package: Option<usize>,
	/// The core type's short name (`Zen 5c`, `E-cores`), where it is known.
	pub name: Option<String>,
	/// The tag for its cores in per-core views, on hybrid CPUs (see
	/// [`CoreKind::tag`]).
	pub tag: Option<String>,
	pub cores: usize,
	pub base_ghz: Option<f32>,
	/// The highest boost clock in the group; cores in one group may differ
	/// slightly (preferred cores). Follows boost being turned off and on.
	pub boost_ghz: f32,
	/// Load-weighted, as [`Cpu::speed_ghz`] but over the group's threads.
	pub speed_ghz: Option<f32>,
	/// The latest sample's state.
	pub state: ClockState,
	pub history: History<ClockSample>,
	/// The group's physical cores, each with its own clock.
	pub per_core: Vec<CoreClock>,
}

/// One physical core's clock: its threads' (SMT siblings') load-weighted
/// clock, classified on its own (see [`classify`]) against its group's base.
pub struct CoreClock {
	/// The core's place in the kernel's order (by socket, then core ID)
	/// across all groups, from 0.
	pub index: usize,
	/// `C{index}`.
	pub label: String,
	/// Positions of the core's threads in [`Cpu::per_cpu`].
	threads: Vec<usize>,
	pub speed_ghz: Option<f32>,
	pub state: ClockState,
	pub history: History<ClockSample>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ClockSample {
	pub ghz: Option<f32>,
	pub state: ClockState,
}

impl CoreGroup {
	pub fn threads(&self) -> usize {
		self.threads.len()
	}
}

pub struct Cpu {
	/// The model name, without the integrated graphics AMD appends to it
	/// (see [`split_model_name`]): `AMD Ryzen AI 9 HX PRO 470`.
	pub model: String,
	/// The model name as the CPU reports it: `AMD Ryzen AI 9 HX PRO 470 w/
	/// Radeon 890M`.
	pub full_model: String,
	pub cores: usize,
	pub threads: usize,
	/// The kernel's number for each online thread, in `/proc/stat` order.
	cpu_ids: Vec<usize>,
	/// Each thread's maximum clock (`cpuinfo_max_freq`), by position. Read
	/// every tick: power profiles turn boost off and on (power-profiles-daemon's
	/// power-saver drops it to the base clock on amd-pstate).
	max_ghz: Vec<Option<f32>>,
	intel_thermal: Option<IntelThermal>,
	/// When [`Cpu::sample_clocks`] last ran, to turn counters into shares.
	last_clocks: Option<Instant>,
	/// Threads grouped by socket, core type and boost clock (see
	/// [`partition`]). Empty where cpufreq reports no limits.
	pub groups: Vec<CoreGroup>,

	prev_total: Option<CpuTime>,
	prev_per_cpu: Vec<CpuTime>,
	pub history: History<Sample>,
	pub total: f32,
	pub per_cpu: Vec<f32>,

	/// The clock the work ran at: each thread's clock weighted by how busy it
	/// was over the tick (see [`weighted_mean`]).
	pub speed_ghz: Option<f32>,
	pub load: Option<[f32; 3]>,
	temp_input: Option<PathBuf>,
	pub temp: Option<f32>,
	pub governor: Option<String>,
}

impl Cpu {
	pub fn new(cpu_info: &CpuInfo) -> Self {
		let threads = cpu_info.num_cores();
		let (prev_total, prev_per_cpu) = match KernelStats::current() {
			Ok(stats) => (Some(stats.total), stats.cpu_time),
			Err(_) => (None, Vec::new()),
		};

		let full_model = cpu_info.model_name(0).unwrap_or("Unknown CPU");
		let cpu_ids: Vec<usize> = (0..threads)
			.map(|i| {
				cpu_info
					.get_field(i, "processor")
					.and_then(|id| id.trim().parse().ok())
					.unwrap_or(i)
			})
			.collect();
		let max_ghz = read_max_ghz(&cpu_ids);
		let mut cpu = Self {
			model: split_model_name(full_model).0.to_owned(),
			full_model: full_model.to_owned(),
			cores: physical_cores(cpu_info).unwrap_or(threads),
			threads,
			groups: core_groups(cpu_info, &cpu_ids, &max_ghz),
			intel_thermal: IntelThermal::new(&cpu_ids),
			last_clocks: None,
			max_ghz,
			cpu_ids,
			per_cpu: vec![0.0; prev_per_cpu.len()],
			prev_total,
			prev_per_cpu,
			history: History::new(),
			total: 0.0,
			speed_ghz: None,
			load: None,
			temp_input: find_cpu_temp_input(),
			temp: None,
			governor: None,
		};
		cpu.read_sensors();
		cpu
	}

	/// Takes a new sample; usage is measured since the previous call. Clocks
	/// are sampled separately, after the GPUs (see [`Cpu::sample_clocks`]).
	pub fn sample(&mut self) {
		if let Ok(stats) = KernelStats::current() {
			self.per_cpu = self
				.prev_per_cpu
				.iter()
				.zip(&stats.cpu_time)
				.map(|(prev, cur)| Delta::between(prev, cur).busy())
				.collect();
			if let Some(prev) = &self.prev_total {
				let delta = Delta::between(prev, &stats.total);
				self.total = delta.busy();
				self.history.push(Sample {
					user: delta.share(delta.user),
					system: delta.share(delta.system),
				});
			}
			self.prev_total = Some(stats.total);
			self.prev_per_cpu = stats.cpu_time;
		}
		self.read_sensors();
	}

	/// Reads every thread's clock once, weights it by load over all threads
	/// and over each group, and classifies each group's tick. `package` is
	/// the APU's throttle residency, where there is one (see `gpu`); it needs
	/// this tick's usage, so call this after [`Cpu::sample`].
	pub fn sample_clocks(&mut self, package: Option<PackageThrottle>) {
		let now = Instant::now();
		let elapsed = self.last_clocks.replace(now).map(|last| now - last);
		self.max_ghz = read_max_ghz(&self.cpu_ids);
		// The groups stay as they were found; only their boost follows.
		for group in &mut self.groups {
			if let Some(boost_ghz) = group
				.threads
				.iter()
				.filter_map(|i| self.max_ghz.get(*i).copied().flatten())
				.reduce(f32::max)
			{
				group.boost_ghz = boost_ghz;
			}
		}
		let thermal = match (&mut self.intel_thermal, elapsed) {
			(Some(intel), Some(elapsed)) => intel.shares(elapsed),
			_ => Vec::new(),
		};

		let threads: Vec<ThreadClock> = self
			.cpu_ids
			.iter()
			.enumerate()
			.map(|(i, cpu)| ThreadClock {
				ghz: read_number::<f32>(&cpufreq(*cpu, "scaling_cur_freq"))
					.map(|khz| khz / 1_000_000.0),
				busy: self.per_cpu.get(i).copied().unwrap_or(0.0),
				max_ghz: self.max_ghz.get(i).copied().flatten(),
				thermal: thermal.get(i).copied().unwrap_or(0.0),
			})
			.collect();
		self.speed_ghz = weighted_mean(&readings(threads.iter()));
		// The APU's residency covers its one package.
		let package = package.filter(|_| self.groups.iter().all(|g| g.package.is_none()));
		for group in &mut self.groups {
			let own: Vec<ThreadClock> = group
				.threads
				.iter()
				.filter_map(|i| threads.get(*i).copied())
				.collect();
			group.speed_ghz = weighted_mean(&readings(own.iter()));
			group.state = classify(&own, group.speed_ghz, group.base_ghz, package);
			group.history.push(ClockSample {
				ghz: group.speed_ghz,
				state: group.state,
			});
			for core in &mut group.per_core {
				let own: Vec<ThreadClock> = core
					.threads
					.iter()
					.filter_map(|i| threads.get(*i).copied())
					.collect();
				core.speed_ghz = weighted_mean(&readings(own.iter()));
				core.state = classify(&own, core.speed_ghz, group.base_ghz, package);
				core.history.push(ClockSample {
					ghz: core.speed_ghz,
					state: core.state,
				});
			}
		}
	}

	/// Every physical core with its group, in the kernel's order (see
	/// [`CoreClock::index`]), whatever group each is in.
	pub fn per_core(&self) -> impl Iterator<Item = (&CoreGroup, &CoreClock)> {
		let mut cores: Vec<_> = self
			.groups
			.iter()
			.flat_map(|group| group.per_core.iter().map(move |core| (group, core)))
			.collect();
		cores.sort_by_key(|(_, core)| core.index);
		cores.into_iter()
	}

	fn read_sensors(&mut self) {
		self.load = LoadAverage::current()
			.ok()
			.map(|load| [load.one, load.five, load.fifteen]);
		self.temp = self
			.temp_input
			.as_deref()
			.and_then(read_number::<f32>)
			.map(|millidegrees| millidegrees / 1000.0);
		self.governor = fs::read_to_string("/sys/devices/system/cpu/cpu0/cpufreq/scaling_governor")
			.ok()
			.map(|governor| governor.trim().to_owned());
	}
}

/// Tick deltas between two `/proc/stat` samples of the same CPU.
struct Delta {
	idle: u64,
	user: u64,
	system: u64,
	total: u64,
}

impl Delta {
	fn between(prev: &CpuTime, cur: &CpuTime) -> Self {
		let prev = Ticks::of(prev);
		let cur = Ticks::of(cur);
		Self {
			idle: cur.idle.saturating_sub(prev.idle),
			user: cur.user.saturating_sub(prev.user),
			system: cur.system.saturating_sub(prev.system),
			total: cur.total.saturating_sub(prev.total),
		}
	}

	fn share(&self, ticks: u64) -> f32 {
		if self.total == 0 {
			0.0
		} else {
			(ticks as f32 / self.total as f32).clamp(0.0, 1.0)
		}
	}

	/// Everything that is not idle, steal included.
	fn busy(&self) -> f32 {
		if self.total == 0 {
			0.0
		} else {
			1.0 - self.share(self.idle)
		}
	}
}

/// Cumulative ticks. iowait counts as idle, as in top and htop; guest time is
/// already part of user and nice, so it is not added again.
struct Ticks {
	idle: u64,
	user: u64,
	system: u64,
	total: u64,
}

impl Ticks {
	fn of(time: &CpuTime) -> Self {
		let idle = time.idle + time.iowait.unwrap_or(0);
		let user = time.user + time.nice;
		let system = time.system + time.irq.unwrap_or(0) + time.softirq.unwrap_or(0);
		let steal = time.steal.unwrap_or(0);
		Self {
			idle,
			user,
			system,
			total: idle + user + system + steal,
		}
	}
}

/// Splits a model name into the CPU's and the integrated graphics' parts,
/// where AMD appends the latter: `AMD Ryzen AI 9 HX 370 w/ Radeon 890M`,
/// `AMD Ryzen 7 5800U with Radeon Graphics`. Other names are all CPU.
pub fn split_model_name(model: &str) -> (&str, Option<&str>) {
	[" w/ ", " with "]
		.into_iter()
		.find_map(|separator| {
			let (cpu, graphics) = model.split_once(separator)?;
			let graphics = graphics.trim();
			graphics
				.starts_with("Radeon")
				.then(|| (cpu.trim(), Some(graphics)))
		})
		.unwrap_or((model.trim(), None))
}

/// Distinct (package, core) pairs; `None` where cpuinfo has no topology.
fn physical_cores(cpu_info: &CpuInfo) -> Option<usize> {
	let cores: BTreeSet<_> = (0..cpu_info.num_cores())
		.filter_map(|cpu| {
			Some((
				cpu_info.get_field(cpu, "physical id")?,
				cpu_info.get_field(cpu, "core id")?,
			))
		})
		.collect();
	(!cores.is_empty()).then_some(cores.len())
}

/// Each thread's maximum clock, by position; `None` without cpufreq.
fn read_max_ghz(cpu_ids: &[usize]) -> Vec<Option<f32>> {
	cpu_ids
		.iter()
		.map(|cpu| {
			read_number::<f32>(&cpufreq(*cpu, "cpuinfo_max_freq"))
				.filter(|khz| *khz > 0.0)
				.map(|khz| khz / 1_000_000.0)
		})
		.collect()
}

/// One thread's tick, as [`classify`] sees it.
#[derive(Debug, Clone, Copy)]
struct ThreadClock {
	ghz: Option<f32>,
	busy: f32,
	max_ghz: Option<f32>,
	/// The share of the tick it was thermally throttled (Intel), else 0.
	thermal: f32,
}

/// The `(clock, busy share)` pairs of the threads that report a clock.
fn readings<'a>(threads: impl Iterator<Item = &'a ThreadClock>) -> Vec<(f32, f32)> {
	threads
		.filter_map(|thread| Some((thread.ghz?, thread.busy)))
		.collect()
}

/// A saturated thread below this share of its own maximum clock was held
/// back. Unthrottled ones reach about 99 % (5.25 of 5.3 GHz on Zen 5).
const HELD_BELOW: f32 = 0.95;

/// Classifies one group's tick. A group is throttled when a saturated thread
/// ran below [`HELD_BELOW`] of its own maximum clock (each thread's own, as
/// preferred cores in one group differ), whatever held it: power, current or
/// thermal limits, a lowered `scaling_max_freq`, the energy preference, or
/// Intel's turbo ratio limits by active core count. This needs no privileges
/// and works on every CPU. A throttle counter (Intel thermal per thread, the
/// APU's for the package) names the reason, and also counts as throttled by
/// itself; both only for groups with a saturated thread, so package-wide
/// events do not color idle groups. Otherwise the group is below base or
/// boosting by its load-weighted clock.
fn classify(
	threads: &[ThreadClock], speed_ghz: Option<f32>, base_ghz: Option<f32>,
	package: Option<PackageThrottle>,
) -> ClockState {
	let saturated: Vec<&ThreadClock> = threads.iter().filter(|t| t.busy >= SATURATED).collect();
	if !saturated.is_empty() {
		let package = package.unwrap_or_default();
		let thermal = saturated
			.iter()
			.map(|t| t.thermal)
			.fold(package.thermal, f32::max);
		let power = package.power;
		let reason = (thermal.max(power) >= REASON_SHARE).then_some(if thermal >= power {
			ThrottleReason::Thermal
		} else {
			ThrottleReason::Power
		});
		let held = saturated.iter().any(|t| match (t.ghz, t.max_ghz) {
			(Some(ghz), Some(max)) => ghz < max * HELD_BELOW,
			_ => false,
		});
		if held || reason.is_some() {
			return ClockState::Throttled(reason);
		}
	}
	match (speed_ghz, base_ghz) {
		(Some(speed), Some(base)) if speed < base => ClockState::BelowBase,
		_ => ClockState::Boosting,
	}
}

/// The mean of `(clock, busy share)` pairs by busy share, or the plain mean
/// when the weights are (nearly) all zero (nothing busy, or the first tick).
///
/// A plain mean would be dragged down by idle threads parked at their lowest
/// clock, whose readings are often stale too; a maximum would sit near peak
/// boost whenever any background task woke a core.
fn weighted_mean(readings: &[(f32, f32)]) -> Option<f32> {
	if readings.is_empty() {
		return None;
	}
	let weight: f32 = readings.iter().map(|(_, w)| w).sum();
	Some(if weight > 0.01 {
		readings.iter().map(|(v, w)| v * w).sum::<f32>() / weight
	} else {
		readings.iter().map(|(v, _)| v).sum::<f32>() / readings.len() as f32
	})
}

/// Groups the threads (see [`partition`]), with each group's physical core
/// count and base clock.
fn core_groups(cpu_info: &CpuInfo, cpu_ids: &[usize], max_ghz: &[Option<f32>]) -> Vec<CoreGroup> {
	let p_cores = read_cpu_list(FsPath::new("/sys/devices/cpu_core/cpus"));
	let e_cores = read_cpu_list(FsPath::new("/sys/devices/cpu_atom/cpus"));
	let amd_types = amd_core_types(cpu_ids);
	let zen = zen_generation(cpu_info);
	let package = |i: usize| {
		cpu_info
			.get_field(i, "physical id")
			.and_then(|id| id.trim().parse().ok())
			.unwrap_or(0)
	};
	let threads: Vec<Thread> = cpu_ids
		.iter()
		.enumerate()
		.filter_map(|(i, cpu)| {
			let boost_ghz = max_ghz.get(i).copied().flatten()?;
			Some(Thread {
				position: i,
				package: package(i),
				kind: if p_cores.contains(cpu) {
					Some(CoreKind::Performance)
				} else if e_cores.contains(cpu) {
					Some(CoreKind::Efficiency)
				} else {
					amd_types
						.as_ref()
						.and_then(|types| types.get(cpu))
						.map(|kind| match kind {
							AmdCoreType::Performance => CoreKind::Classic,
							AmdCoreType::Efficiency => CoreKind::Compact,
						})
				},
				boost_ghz,
			})
		})
		.collect();
	let packages: BTreeSet<usize> = threads.iter().map(|t| t.package).collect();
	let multi_socket = packages.len() > 1;

	// Cores are numbered in the kernel's order over all threads, not by
	// group: the compact or efficiency cores may come first.
	let positions: Vec<usize> = threads.iter().map(|t| t.position).collect();
	let core_index: BTreeMap<usize, usize> = physical_cores_of(cpu_info, &positions)
		.into_iter()
		.enumerate()
		.flat_map(|(index, threads)| threads.into_iter().map(move |i| (i, index)))
		.collect();
	let parts = partition(&threads);
	let kinds: BTreeSet<CoreKind> = parts.iter().filter_map(|part| part.kind).collect();
	let hybrid = kinds.len() > 1;
	parts
		.into_iter()
		.map(|part| {
			let per_core: Vec<CoreClock> = physical_cores_of(cpu_info, &part.threads)
				.into_iter()
				.map(|threads| {
					let index = core_index.get(&threads[0]).copied().unwrap_or(threads[0]);
					CoreClock {
						index,
						label: format!("C{index}"),
						threads,
						speed_ghz: None,
						state: ClockState::Boosting,
						history: History::new(),
					}
				})
				.collect();
			CoreGroup {
				package: multi_socket.then_some(part.package),
				name: part.kind.map(|kind| kind.name(zen)),
				tag: part.kind.filter(|_| hybrid).and_then(|kind| kind.tag(zen)),
				cores: per_core.len(),
				base_ghz: part
					.threads
					.iter()
					.filter_map(|i| base_clock_ghz(cpu_ids[*i]))
					.reduce(f32::max),
				boost_ghz: part.boost_ghz,
				speed_ghz: None,
				state: ClockState::Boosting,
				history: History::new(),
				per_core,
				threads: part.threads,
			}
		})
		.collect()
}

/// Splits thread positions into physical cores by `(physical id, core id)`,
/// ordered by those, each core's threads in order. A thread without topology
/// in cpuinfo is a core of its own.
fn physical_cores_of(cpu_info: &CpuInfo, threads: &[usize]) -> Vec<Vec<usize>> {
	let field = |i: usize, name: &str| -> Option<usize> {
		cpu_info.get_field(i, name)?.trim().parse().ok()
	};
	let mut cores: BTreeMap<(usize, usize, usize), Vec<usize>> = BTreeMap::new();
	for &i in threads {
		let key = match (field(i, "physical id"), field(i, "core id")) {
			(Some(package), Some(core)) => (package, core, 0),
			// After every real core, by position.
			_ => (usize::MAX, usize::MAX, i),
		};
		cores.entry(key).or_default().push(i);
	}
	cores
		.into_values()
		.map(|mut threads| {
			threads.sort_unstable();
			threads
		})
		.collect()
}

/// One thread's place in the topology.
#[derive(Debug, Clone, Copy)]
struct Thread {
	position: usize,
	package: usize,
	kind: Option<CoreKind>,
	boost_ghz: f32,
}

#[derive(Debug, PartialEq)]
struct Partition {
	package: usize,
	kind: Option<CoreKind>,
	threads: Vec<usize>,
	boost_ghz: f32,
}

/// Splits threads by socket and reported core type, then each of those by
/// boost clock (see [`group_by_boost`]): the core type where it is known, as some E-cores boost within a few percent of the P-cores (Core Ultra
/// 5 245K: 4.6 vs 5.2 GHz); the clock for the rest, and for E-cores, which
/// include the much slower low-power ones. Ordered by socket, then fastest
/// first.
fn partition(threads: &[Thread]) -> Vec<Partition> {
	let mut buckets: BTreeMap<(usize, Option<CoreKind>), Vec<(usize, f32)>> = BTreeMap::new();
	for thread in threads {
		buckets
			.entry((thread.package, thread.kind))
			.or_default()
			.push((thread.position, thread.boost_ghz));
	}
	let mut parts: Vec<Partition> = buckets
		.into_iter()
		.flat_map(|((package, kind), boosts)| {
			group_by_boost(&boosts)
				.into_iter()
				.enumerate()
				.map(move |(n, (threads, boost_ghz))| Partition {
					package,
					kind: match kind {
						Some(CoreKind::Efficiency) if n > 0 => Some(CoreKind::LowPowerEfficiency),
						kind => kind,
					},
					threads,
					boost_ghz,
				})
		})
		.collect();
	parts.sort_by(|a, b| {
		a.package
			.cmp(&b.package)
			.then(b.boost_ghz.total_cmp(&a.boost_ghz))
	});
	parts
}

/// A kernel CPU list such as `0-7,16-19`; empty where the file is missing.
fn read_cpu_list(path: &FsPath) -> BTreeSet<usize> {
	fs::read_to_string(path)
		.map(|list| parse_cpu_list(&list))
		.unwrap_or_default()
}

fn parse_cpu_list(list: &str) -> BTreeSet<usize> {
	list.trim()
		.split(',')
		.filter_map(|range| match range.split_once('-') {
			Some((first, last)) => Some(first.trim().parse().ok()?..=last.trim().parse().ok()?),
			None => {
				let cpu = range.trim().parse().ok()?;
				Some(cpu..=cpu)
			}
		})
		.flatten()
		.collect()
}

/// Splits `(position, boost GHz)` pairs into groups, fastest first, with each
/// group's top boost. A thread joins the current group while its boost is
/// within 15 % of the group's top, so preferred cores a few hundred MHz apart
/// stay together while compact or efficiency cores split off.
fn group_by_boost(boosts: &[(usize, f32)]) -> Vec<(Vec<usize>, f32)> {
	let mut sorted = boosts.to_vec();
	sorted.sort_by(|a, b| b.1.total_cmp(&a.1).then(a.0.cmp(&b.0)));
	let mut groups: Vec<(Vec<usize>, f32)> = Vec::new();
	for (i, ghz) in sorted {
		match groups.last_mut() {
			Some((threads, top)) if ghz >= *top * 0.85 => threads.push(i),
			_ => groups.push((vec![i], ghz)),
		}
	}
	for (threads, _) in &mut groups {
		threads.sort_unstable();
	}
	groups
}

/// The base clock: `base_frequency` (kHz) where intel_pstate provides it,
/// otherwise the ACPI CPPC nominal frequency (MHz), which AMD reports.
fn base_clock_ghz(cpu: usize) -> Option<f32> {
	read_number::<f32>(&cpufreq(cpu, "base_frequency"))
		.map(|khz| khz / 1_000_000.0)
		.or_else(|| {
			read_number::<f32>(FsPath::new(&format!(
				"/sys/devices/system/cpu/cpu{cpu}/acpi_cppc/nominal_freq"
			)))
			.map(|mhz| mhz / 1000.0)
		})
		.filter(|ghz| *ghz > 0.0)
}

fn cpufreq(cpu: usize, file: &str) -> PathBuf {
	PathBuf::from(format!("/sys/devices/system/cpu/cpu{cpu}/cpufreq/{file}"))
}

/// The hwmon input for the CPU package temperature: k10temp/zenpower Tctl on
/// AMD, coretemp "Package id 0" on Intel, cpu_thermal on ARM boards.
fn find_cpu_temp_input() -> Option<PathBuf> {
	let mut found = None;
	for entry in fs::read_dir("/sys/class/hwmon").ok()?.flatten() {
		let dir = entry.path();
		let Ok(name) = fs::read_to_string(dir.join("name")) else {
			continue;
		};
		match name.trim() {
			"k10temp" | "zenpower" | "coretemp" => {
				let input = labelled_input(&dir, &["Tctl", "Package id 0"])
					.unwrap_or_else(|| dir.join("temp1_input"));
				return Some(input);
			}
			"cpu_thermal" => found = Some(dir.join("temp1_input")),
			_ => {}
		}
	}
	found
}

fn labelled_input(dir: &FsPath, labels: &[&str]) -> Option<PathBuf> {
	fs::read_dir(dir).ok()?.flatten().find_map(|entry| {
		let file_name = entry.file_name();
		let sensor = file_name.to_str()?.strip_suffix("_label")?;
		let label = fs::read_to_string(entry.path()).ok()?;
		labels
			.contains(&label.trim())
			.then(|| dir.join(format!("{sensor}_input")))
	})
}

fn read_number<T: std::str::FromStr>(path: &FsPath) -> Option<T> {
	fs::read_to_string(path).ok()?.trim().parse().ok()
}

#[cfg(test)]
mod tests {
	use super::{
		ClockState, CoreKind, PackageThrottle, Partition, Thread, ThreadClock, ThrottleReason,
		classify, group_by_boost, parse_cpu_list, partition, split_model_name, weighted_mean,
	};

	fn thread(position: usize, package: usize, kind: Option<CoreKind>, boost_ghz: f32) -> Thread {
		Thread {
			position,
			package,
			kind,
			boost_ghz,
		}
	}

	fn busy(ghz: f32, busy: f32, max_ghz: f32) -> ThreadClock {
		ThreadClock {
			ghz: Some(ghz),
			busy,
			max_ghz: Some(max_ghz),
			thermal: 0.0,
		}
	}

	#[test]
	fn classifies_clock_states() {
		let base = Some(2.0);
		// Saturated at 74 % of its maximum: held back, reason unknown.
		assert_eq!(
			classify(&[busy(3.93, 1.0, 5.3)], Some(3.93), base, None),
			ClockState::Throttled(None)
		);
		// Saturated at 99 %: boosting freely.
		assert_eq!(
			classify(&[busy(5.25, 1.0, 5.3)], Some(5.25), base, None),
			ClockState::Boosting
		);
		// Lightly loaded at a low clock: below base, not throttled.
		assert_eq!(
			classify(&[busy(0.6, 0.2, 5.3)], Some(0.6), base, None),
			ClockState::BelowBase
		);
		// Without a base clock, never below it.
		assert_eq!(
			classify(&[busy(0.6, 0.2, 5.3)], Some(0.6), None, None),
			ClockState::Boosting
		);
	}

	#[test]
	fn names_throttle_reasons() {
		let base = Some(2.0);
		let power = PackageThrottle {
			power: 0.8,
			thermal: 0.0,
		};
		assert_eq!(
			classify(&[busy(3.93, 1.0, 5.3)], Some(3.93), base, Some(power)),
			ClockState::Throttled(Some(ThrottleReason::Power))
		);
		// A counter alone counts, even at full clock.
		let mut hot = busy(5.25, 1.0, 5.3);
		hot.thermal = 0.5;
		assert_eq!(
			classify(&[hot], Some(5.25), base, None),
			ClockState::Throttled(Some(ThrottleReason::Thermal))
		);
		// Below the reason threshold: idle bursts of fPPT residency.
		let blip = PackageThrottle {
			power: 0.002,
			thermal: 0.0,
		};
		assert_eq!(
			classify(&[busy(5.25, 1.0, 5.3)], Some(5.25), base, Some(blip)),
			ClockState::Boosting
		);
		// Package-wide throttling leaves a group without busy threads alone.
		assert_eq!(
			classify(&[busy(1.9, 0.1, 3.35)], Some(1.9), base, Some(power)),
			ClockState::BelowBase
		);
	}

	#[test]
	fn parses_cpu_lists() {
		assert_eq!(
			parse_cpu_list("0-3,8,10-11\n")
				.into_iter()
				.collect::<Vec<_>>(),
			[0, 1, 2, 3, 8, 10, 11]
		);
		assert!(parse_cpu_list("").is_empty());
	}

	#[test]
	fn splits_by_core_type_even_when_clocks_are_close() {
		// Core Ultra 5 245K: E-cores boost within 15 % of the P-cores.
		use CoreKind::*;
		let threads = [
			thread(0, 0, Some(Performance), 5.2),
			thread(1, 0, Some(Performance), 5.2),
			thread(2, 0, Some(Efficiency), 4.6),
			thread(3, 0, Some(Efficiency), 4.6),
		];
		let parts = partition(&threads);
		assert_eq!(parts.len(), 2);
		assert_eq!(parts[0].kind, Some(Performance));
		assert_eq!(parts[1].kind, Some(Efficiency));
	}

	#[test]
	fn tags_the_slower_core_kinds() {
		assert_eq!(CoreKind::Classic.tag(Some("Zen 5")), None);
		assert_eq!(CoreKind::Compact.tag(Some("Zen 5")).as_deref(), Some("5c"));
		assert_eq!(CoreKind::Compact.tag(None).as_deref(), Some("compact"));
		assert_eq!(CoreKind::Performance.tag(None), None);
		assert_eq!(CoreKind::Efficiency.tag(None).as_deref(), Some("E"));
		assert_eq!(
			CoreKind::LowPowerEfficiency.tag(None).as_deref(),
			Some("LP E")
		);
	}

	#[test]
	fn names_slow_e_cores_low_power() {
		// Core Ultra 7 155H: P 4.8, E 3.8, LP E 2.5 GHz.
		use CoreKind::*;
		let threads = [
			thread(0, 0, Some(Performance), 4.8),
			thread(1, 0, Some(Efficiency), 3.8),
			thread(2, 0, Some(Efficiency), 2.5),
		];
		let kinds: Vec<_> = partition(&threads).into_iter().map(|p| p.kind).collect();
		assert_eq!(
			kinds,
			[
				Some(Performance),
				Some(Efficiency),
				Some(LowPowerEfficiency)
			]
		);
	}

	#[test]
	fn splits_by_socket() {
		let threads = [
			thread(0, 0, None, 3.7),
			thread(1, 1, None, 3.7),
			thread(2, 0, None, 3.7),
			thread(3, 1, None, 3.7),
		];
		assert_eq!(
			partition(&threads),
			[
				Partition {
					package: 0,
					kind: None,
					threads: vec![0, 2],
					boost_ghz: 3.7
				},
				Partition {
					package: 1,
					kind: None,
					threads: vec![1, 3],
					boost_ghz: 3.7
				},
			]
		);
	}

	#[test]
	fn groups_hybrid_cores_by_boost() {
		// Ryzen AI 9 HX 470: Zen 5 at 5.3 GHz, Zen 5c at 3.35 GHz, interleaved.
		let boosts: Vec<_> = (0..24)
			.map(|i| (i, if i % 12 < 4 { 5.297 } else { 3.351 }))
			.collect();
		let groups = group_by_boost(&boosts);
		assert_eq!(groups.len(), 2);
		assert_eq!(groups[0].0, [0, 1, 2, 3, 12, 13, 14, 15]);
		assert_eq!(groups[0].1, 5.297);
		assert_eq!(groups[1].0.len(), 16);
		assert_eq!(groups[1].1, 3.351);
	}

	#[test]
	fn keeps_preferred_cores_together() {
		let boosts = [(0, 5.75), (1, 5.5), (2, 5.45), (3, 5.75)];
		let groups = group_by_boost(&boosts);
		assert_eq!(groups, [(vec![0, 1, 2, 3], 5.75)]);
	}

	#[test]
	fn weights_clocks_by_busy_share() {
		// One busy thread at 5 GHz, three idle ones parked at 1 GHz.
		let readings = [(5.0, 1.0), (1.0, 0.0), (1.0, 0.0), (1.0, 0.0)];
		assert_eq!(weighted_mean(&readings), Some(5.0));
		// All idle: the plain mean.
		let idle = [(4.0, 0.0), (2.0, 0.0)];
		assert_eq!(weighted_mean(&idle), Some(3.0));
		assert_eq!(weighted_mean(&[]), None);
	}

	#[test]
	fn splits_off_integrated_graphics() {
		assert_eq!(
			split_model_name("AMD Ryzen AI 9 HX PRO 470 w/ Radeon 890M"),
			("AMD Ryzen AI 9 HX PRO 470", Some("Radeon 890M"))
		);
		assert_eq!(
			split_model_name("AMD Ryzen 7 5800U with Radeon Graphics"),
			("AMD Ryzen 7 5800U", Some("Radeon Graphics"))
		);
		assert_eq!(
			split_model_name("AMD Ryzen 9 7950X 16-Core Processor"),
			("AMD Ryzen 9 7950X 16-Core Processor", None)
		);
		assert_eq!(
			split_model_name("Intel(R) Core(TM) Ultra 7 155H"),
			("Intel(R) Core(TM) Ultra 7 155H", None)
		);
	}
}
