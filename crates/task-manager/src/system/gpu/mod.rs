//! GPU telemetry: power, temperatures, clocks, memory and per-engine usage
//! for each GPU, normalised to watts, °C, MHz, bytes and shares in
//! `0.0..=1.0`.
//!
//! Sources by driver:
//! - amdgpu: hwmon (power, temperatures, clocks) and the device's sysfs
//!   files (busy percentages, VRAM/GTT, DPM clock states).
//! - i915 and xe: frequencies from sysfs, hwmon on discrete cards (an energy
//!   counter, so power needs two samples), VRAM from the clients' fdinfo.
//! - NVIDIA's proprietary driver: NVML, see [`nvidia`].
//! - Every DRM driver that supports it: per-engine usage from fdinfo, see
//!   [`fdinfo`].
//!
//! GPUs are identified by their PCI address, as `cardN` numbering isn't
//! stable across boots. A runtime-suspended GPU (a laptop's idle discrete
//! GPU) is not read at all, as most reads would wake it; fdinfo doesn't touch
//! the hardware, so its client count still updates.

use std::{
	collections::HashSet,
	fmt, fs,
	path::{Path, PathBuf},
	time::{Duration, Instant},
};

use libdrm_amdgpu_sys::AMDGPU::{GpuMetrics, MetricsInfo, find_device_name};

use self::{
	fdinfo::{DeviceUsage, DrmClients},
	nvidia::Nvidia,
};
use super::hwmon::{PLAUSIBLE_CELSIUS, RESCAN_TICKS, read_number, read_trimmed, suspended};
use super::{
	cpu::split_model_name,
	history::History,
	memory::GpuMemory,
	throttle::{ClockState, PackageThrottle, SATURATED, ThrottleReason, share},
};

mod fdinfo;
mod intel;
mod nvidia;

/// PCI vendor IDs.
const AMD: u16 = 0x1002;
const INTEL: u16 = 0x8086;
const NVIDIA: u16 = 0x10de;

/// DRM drivers for firmware framebuffers and virtual displays: not GPUs.
const NOT_GPUS: [&str; 5] = ["simpledrm", "efidrm", "vesadrm", "ofdrm", "vkms"];

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Driver {
	Amdgpu,
	I915,
	Xe,
	/// The proprietary driver.
	Nvidia,
	Nouveau,
	Other(String),
}

impl Driver {
	fn from_name(name: &str) -> Self {
		match name {
			"amdgpu" => Self::Amdgpu,
			"i915" => Self::I915,
			"xe" => Self::Xe,
			"nvidia" => Self::Nvidia,
			"nouveau" => Self::Nouveau,
			other => Self::Other(other.to_owned()),
		}
	}

	/// The kernel's name for it, as in fdinfo's `drm-driver`.
	pub fn name(&self) -> &str {
		match self {
			Self::Amdgpu => "amdgpu",
			Self::I915 => "i915",
			Self::Xe => "xe",
			Self::Nvidia => "nvidia",
			Self::Nouveau => "nouveau",
			Self::Other(name) => name,
		}
	}
}

/// What kind of work an engine does, across the drivers' names for them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum EngineClass {
	/// 3D; on NVIDIA, 3D and compute together.
	Graphics,
	Compute,
	/// DMA/blitter engines.
	Copy,
	/// Video decode and encode on one engine: Intel's VCS, and AMD's VCN,
	/// which since VCN 4 (RDNA 3) runs decode on the ring amdgpu reports as
	/// `enc`, so the two can't be told apart.
	Video,
	VideoDecode,
	VideoEncode,
	/// Scaling and colour conversion: Intel's VECS, AMD's VPE.
	VideoEnhance,
	Other,
}

impl EngineClass {
	/// Every class, in declaration order: [`EngineShares`] is indexed by
	/// `class as usize`.
	pub const ALL: [Self; 8] = [
		Self::Graphics,
		Self::Compute,
		Self::Copy,
		Self::Video,
		Self::VideoDecode,
		Self::VideoEncode,
		Self::VideoEnhance,
		Self::Other,
	];

	fn of(name: &str) -> Self {
		match name {
			"gfx" | "render" | "rcs" => Self::Graphics,
			"compute" | "ccs" => Self::Compute,
			"dma" | "copy" | "bcs" => Self::Copy,
			"dec" | "enc" | "enc_1" | "jpeg" | "video" | "vcs" => Self::Video,
			"video-enhance" | "vecs" | "vpe" => Self::VideoEnhance,
			_ => Self::Other,
		}
	}

	pub fn name(&self) -> &'static str {
		match self {
			EngineClass::Graphics => "Graphics",
			EngineClass::Compute => "Compute",
			EngineClass::Copy => "Copy",
			EngineClass::Video => "Video",
			EngineClass::VideoDecode => "Video Decode",
			EngineClass::VideoEncode => "Video Encode",
			EngineClass::VideoEnhance => "Video Enhance",
			EngineClass::Other => "Other",
		}
	}
}

/// How busy each [`EngineClass`] was over the last interval, `0.0..=1.0`:
/// the busiest of its engines (Intel's second VCS, amdgpu's `enc` and
/// `jpeg`). `None` for classes the GPU has no engine of.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct EngineShares([Option<f32>; EngineClass::ALL.len()]);

impl EngineShares {
	pub fn get(&self, class: EngineClass) -> Option<f32> {
		self.0.get(class as usize).copied().flatten()
	}

	/// Sets `class` from a device-wide figure, which counts every client,
	/// including those fdinfo can't show.
	fn set(&mut self, class: EngineClass, busy: f32) {
		if let Some(slot) = self.0.get_mut(class as usize) {
			*slot = Some(busy);
		}
	}

	/// Records an engine of `class`, keeping the busiest.
	fn record(&mut self, class: EngineClass, busy: f32) {
		if let Some(slot) = self.0.get_mut(class as usize) {
			*slot = Some(slot.map_or(busy, |known| known.max(busy)));
		}
	}

	/// The classes the GPU has, with their shares, in [`EngineClass::ALL`]
	/// order.
	pub fn iter(&self) -> impl Iterator<Item = (EngineClass, f32)> + '_ {
		EngineClass::ALL
			.into_iter()
			.filter_map(|class| Some((class, self.get(class)?)))
	}

	/// The busiest class's share.
	pub fn max(&self) -> Option<f32> {
		self.iter().map(|(_, busy)| busy).reduce(f32::max)
	}
}

#[derive(Debug, Clone)]
pub struct Temperature {
	/// The driver's label, e.g. `edge`, `junction` or `mem` on amdgpu.
	pub label: String,
	pub celsius: f32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MemoryUsage {
	/// Bytes in use.
	pub used: u64,
	/// The size of the memory, or the most of it the GPU may use; `None`
	/// where the driver doesn't report it.
	pub total: Option<u64>,
}

/// One sample of a GPU. Anything the driver doesn't report is `None` or
/// empty.
#[derive(Debug, Clone, Default)]
pub struct Stats {
	/// Runtime-suspended: nothing but [`Self::clients`] was read.
	pub suspended: bool,
	/// The GPU's own power. On an integrated GPU, the power management
	/// firmware's estimate of the graphics share (AMD's `gpu_metrics`,
	/// Intel's RAPL `uncore` domain), or `None` where there is none: never the
	/// package's.
	pub power_watts: Option<f32>,
	/// The board power limit; `None` on integrated GPUs, whose limit is the
	/// package's.
	pub power_limit_watts: Option<f32>,
	/// On an integrated GPU, the whole package's power, CPU included, where
	/// it can be read (AMD's socket power).
	pub package_power_watts: Option<f32>,
	/// On an integrated GPU, the package's sustained power limit, where it
	/// can be read: hwmon's `power1_cap` or `gpu_metrics`' STAPM limit on AMD
	/// (often unpopulated), RAPL's `long_term` (PL1) on Intel.
	pub package_power_limit_watts: Option<f32>,
	/// On an AMD APU (`gpu_metrics` 3.0), the firmware's estimate of the
	/// whole system's power: the closest to a wall reading there is on AC.
	pub system_power_watts: Option<f32>,
	/// On an AMD APU (`gpu_metrics` 3.0), a discrete GPU's power as the
	/// APU's firmware tracks it, so whether its estimate covers that GPU.
	pub tracked_dgpu_power_watts: Option<f32>,
	/// On an AMD APU, which of the package's readings above may have wrapped
	/// unnoticed. The limit only where it came from `gpu_metrics`.
	pub power_wrap_doubts: WrapDoubts,
	pub temperatures: Vec<Temperature>,
	/// The actual (not the requested) shader clock.
	pub core_mhz: Option<f32>,
	pub memory_mhz: Option<f32>,
	/// Whether something held the shader clock back, and what (see
	/// [`Gpu::sample`] for the sources); [`ClockState::Boosting`] where
	/// nothing tells.
	pub clock_state: ClockState,
	/// The driver's own whole-device busy figure, `0.0..=1.0`: graphics and
	/// compute only on amdgpu and NVIDIA. Intel has none; take the busiest
	/// engine instead.
	pub busy: Option<f32>,
	/// The memory controller's busy share (amdgpu dGPUs, NVIDIA): memory
	/// bandwidth, not an engine's work, so not one of [`Self::engines`].
	pub memory_busy: Option<f32>,
	pub engines: EngineShares,
	/// Dedicated memory: a discrete card's own, or an AMD APU's carve-out,
	/// set aside by the firmware at boot whether used or not.
	pub vram: Option<MemoryUsage>,
	/// Shared system memory: RAM the GPU has mapped (amdgpu's GTT), taken
	/// as needed and free for everything else until then. `total` is the cap
	/// on how much it may map (amdgpu: half of RAM by default). On an APU
	/// the GPU's footprint is this plus `vram`. On Intel an estimate from
	/// fdinfo (see [`fdinfo::RegionUsage::bytes`]), without a cap, which
	/// misses clients we can't read (root's).
	pub gtt: Option<MemoryUsage>,
	/// Open DRM clients we can see (our own user's processes).
	pub clients: usize,
	/// When the device itself was last read. Between reads of a GPU that
	/// could otherwise sleep (see [`Gpu::reading`]), everything but
	/// [`Self::clients`] and the fdinfo engine shares holds the last read's
	/// values.
	pub read_at: Option<Instant>,
	/// `None` where the driver tells nothing, or the GPU is suspended.
	pub profile: Option<Profile>,
}

/// The GPU's performance settings, as far as its driver tells. Names are the
/// driver's own, as each has its own set.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Profile {
	/// amdgpu's `power_dpm_force_performance_level`: `auto`, `low`, `high`,
	/// `manual` or one of the `profile_*` modes.
	pub performance_level: Option<String>,
	/// The active workload profile: amdgpu's `pp_power_profile_mode` (e.g.
	/// `BOOTUP_DEFAULT`, `3D_FULL_SCREEN`, `POWER_SAVING`, `VIDEO`,
	/// `COMPUTE`), or i915/xe's SLPC power profile (`base` or
	/// `power_saving`).
	pub workload: Option<String>,
	/// NVIDIA's current performance state, 0 (fastest) to 15; a state the
	/// driver moves through, not a setting.
	pub pstate: Option<u8>,
}

impl fmt::Display for Profile {
	/// The profile in effect, in words: NVIDIA's P-state (`P2`); else an
	/// amdgpu forced performance level (`High`, `Peak`), which overrides the
	/// workload profile's clocks; else the workload profile (`3D full
	/// screen`, `Power saving`); else `Auto`.
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		if let Some(pstate) = self.pstate {
			return write!(f, "P{pstate}");
		}
		let level = self.performance_level.as_deref();
		if let Some(level) = level.filter(|level| *level != "auto") {
			return f.write_str(&performance_level_name(level));
		}
		if let Some(workload) = &self.workload {
			return f.write_str(&workload_name(workload));
		}
		if level.is_some() {
			return f.write_str("Auto");
		}
		Ok(())
	}
}

/// amdgpu's forced performance levels, in words.
fn performance_level_name(level: &str) -> String {
	match level {
		"profile_standard" => "Standard".to_owned(),
		"profile_peak" => "Peak".to_owned(),
		"profile_min_sclk" => "Lowest core clock".to_owned(),
		"profile_min_mclk" => "Lowest memory clock".to_owned(),
		"perf_determinism" => "Determinism".to_owned(),
		other => humanize(other),
	}
}

/// A workload profile in words: amdgpu's (`3D_FULL_SCREEN`) or Intel's
/// (`power_saving`).
fn workload_name(workload: &str) -> String {
	match workload {
		"BOOTUP_DEFAULT" => "Default".to_owned(),
		"WINDOW_3D" => "3D windowed".to_owned(),
		other => humanize(other),
	}
}

/// `3D_FULL_SCREEN` → `3D full screen`, `power_saving` → `Power saving`:
/// words lowercased, but those with digits or of two letters (`3D`, `VR`)
/// kept as they are, and the first capitalised.
fn humanize(name: &str) -> String {
	let words: Vec<String> = name
		.split('_')
		.filter(|word| !word.is_empty())
		.map(|word| {
			if word.len() <= 2 || word.bytes().any(|b| b.is_ascii_digit()) {
				word.to_owned()
			} else {
				word.to_ascii_lowercase()
			}
		})
		.collect();
	let mut out = words.join(" ");
	if let Some(first) = out.get(..1) {
		let upper = first.to_ascii_uppercase();
		out.replace_range(..1, &upper);
	}
	out
}

impl Stats {
	/// The whole device's busy share: the driver's figure where it has one,
	/// else (Intel) the busiest engine's.
	pub fn overall_busy(&self) -> Option<f32> {
		self.busy.or_else(|| self.engines.max())
	}
}

/// One tick of a GPU's history. Everything is `None` while the GPU is
/// runtime-suspended, or where the driver doesn't report it, so graphs show a
/// gap rather than a false zero.
#[derive(Debug, Clone, Copy, Default)]
pub struct Sample {
	/// See [`Stats::overall_busy`], `0.0..=1.0`.
	pub busy: Option<f32>,
	pub engines: EngineShares,
	pub core_mhz: Option<f32>,
	pub memory_mhz: Option<f32>,
	/// See [`Stats::clock_state`].
	pub clock_state: ClockState,
	/// See [`Stats::power_watts`].
	pub power_watts: Option<f32>,
	/// See [`Stats::package_power_watts`].
	pub package_power_watts: Option<f32>,
}

impl Sample {
	fn of(stats: &Stats) -> Self {
		if stats.suspended {
			return Self::default();
		}
		Self {
			busy: stats.overall_busy(),
			engines: stats.engines,
			core_mhz: stats.core_mhz,
			memory_mhz: stats.memory_mhz,
			clock_state: stats.clock_state,
			power_watts: stats.power_watts,
			package_power_watts: stats.package_power_watts,
		}
	}
}

pub struct Gpu {
	/// The PCI address, e.g. `0000:c5:00.0`, or the platform device's name.
	pub slot: String,
	pub driver: Driver,
	pub vendor_id: Option<u16>,
	pub device_id: Option<u16>,
	/// The marketing name: the driver's own (amdgpu's `product_name` on some
	/// cards, NVIDIA's model), else libdrm's `amdgpu.ids`, else an AMD APU's
	/// CPU model name (see [`apu_graphics_name`]), else the PCI ID
	/// database's via udev (see [`hwdb_model`]), else the vendor's, e.g.
	/// `AMD GPU`.
	pub name: String,
	/// Part of the CPU package rather than a card of its own.
	pub integrated: bool,
	/// The highest shader clock, for scaling [`Stats::core_mhz`].
	pub core_max_mhz: Option<f32>,
	/// The highest memory clock, for scaling [`Stats::memory_mhz`]. `None`
	/// where the GPU has no memory clock to show: Intel, whose graphics share
	/// the system's memory controller, and drivers without the reading.
	pub memory_max_mhz: Option<f32>,
	pub stats: Stats,
	/// One [`Sample`] per tick.
	pub history: History<Sample>,

	/// The resolved device directory, e.g.
	/// `/sys/devices/pci0000:00/0000:00:08.1/0000:c5:00.0`.
	device: PathBuf,
	/// `/sys/class/drm/cardN`; NVIDIA GPUs without `nvidia-drm` have none.
	card: Option<PathBuf>,
	hwmon: Option<PathBuf>,
	runtime_status: Option<PathBuf>,
	/// The hwmon energy counter (µJ) when last read, for drivers that report
	/// energy rather than power.
	prev_energy: Option<(Instant, u64)>,
	/// On an Intel integrated GPU, the RAPL `uncore` domain, e.g.
	/// `/sys/class/powercap/intel-rapl:0:1`.
	rapl_uncore: Option<PathBuf>,
	prev_rapl: Option<(Instant, u64)>,
	/// `/dev/dri/renderD*`, for Intel's memory region queries.
	render_node: Option<PathBuf>,
	/// Whether we may read i915's region use; see [`intel::perfmon_capable`].
	perfmon: bool,
	/// On an AMD APU, the throttle residency counters when last read.
	prev_throttle: Option<(Instant, ApuThrottle)>,
	/// On an AMD APU read this tick, the package's throttle shares since the
	/// last read.
	package_throttle: Option<PackageThrottle>,
	/// Whether the device's files are read this tick; see [`Self::sample`].
	reading: bool,
	last_read: Option<Instant>,
}

impl Gpu {
	fn new(device: PathBuf, card: Option<PathBuf>) -> Option<Self> {
		let driver_name = fs::read_link(device.join("driver"))
			.ok()?
			.file_name()?
			.to_str()?
			.to_owned();
		if NOT_GPUS.contains(&driver_name.as_str()) {
			return None;
		}
		let driver = Driver::from_name(&driver_name);
		let slot = device.file_name()?.to_str()?.to_owned();
		let id = |file: &str| {
			read_trimmed(&device.join(file))
				.and_then(|id| u16::from_str_radix(id.trim_start_matches("0x"), 16).ok())
		};
		let runtime_status = Some(device.join("power/runtime_status"))
			.filter(|path| read_trimmed(path).is_some_and(|status| status != "unsupported"));
		let awake = !suspended(runtime_status.as_deref());

		let vendor_id = id("vendor");
		let device_id = id("device");
		let integrated = match driver {
			// Intel's integrated GPUs are always 00:02.0.
			Driver::I915 | Driver::Xe => slot.ends_with(":00:02.0"),
			// gpu_metrics' format revision is 1 on discrete GPUs, 2 or 3 on
			// APUs. APUs don't runtime-suspend, so a suspended GPU is discrete.
			Driver::Amdgpu if awake => fs::read(device.join("gpu_metrics"))
				.ok()
				.and_then(|metrics| metrics.get(2).copied())
				.is_some_and(|revision| revision >= 2),
			_ => false,
		};

		let name = match driver {
			Driver::Amdgpu if awake => read_trimmed(&device.join("product_name")),
			// Read from the kernel module, without waking the GPU.
			Driver::Nvidia => nvidia_model(&slot),
			_ => None,
		}
		.or_else(|| {
			// libdrm's `amdgpu.ids`: the exact marketing name, by revision.
			let revision = read_trimmed(&device.join("revision"))
				.and_then(|id| u32::from_str_radix(id.trim_start_matches("0x"), 16).ok())?;
			(vendor_id == Some(AMD))
				.then(|| find_device_name(u32::from(device_id?), revision))
				.flatten()
		})
		.or_else(|| {
			// An APU's CPU names its graphics, where `amdgpu.ids` doesn't know
			// the revision: `… w/ Radeon 890M`.
			(integrated && driver == Driver::Amdgpu)
				.then(apu_graphics_name)
				.flatten()
		})
		.or_else(|| hwdb_model(&slot))
		.unwrap_or_else(|| {
			match vendor_id {
				Some(AMD) => "AMD GPU",
				Some(INTEL) => "Intel GPU",
				Some(NVIDIA) => "NVIDIA GPU",
				_ => "GPU",
			}
			.to_owned()
		});
		let mut gpu = Self {
			vendor_id,
			device_id,
			hwmon: first_hwmon(&device),
			render_node: render_node(&device),
			perfmon: intel::perfmon_capable(),
			prev_throttle: None,
			package_throttle: None,
			reading: false,
			last_read: None,
			slot,
			driver,
			name,
			integrated,
			core_max_mhz: None,
			memory_max_mhz: None,
			stats: Stats::default(),
			history: History::new(),
			device,
			card,
			runtime_status,
			prev_energy: None,
			rapl_uncore: None,
			prev_rapl: None,
		};
		if gpu.integrated && matches!(gpu.driver, Driver::I915 | Driver::Xe) {
			gpu.rapl_uncore = rapl_uncore();
		}
		if awake {
			gpu.core_max_mhz = gpu.read_core_max_mhz();
			gpu.memory_max_mhz = gpu.read_memory_max_mhz();
		}
		Some(gpu)
	}

	/// Turns the APU's throttle residency counters into the package's shares
	/// of the time since they were last read.
	fn read_throttle(&mut self, metrics: &[u8]) {
		let now = Instant::now();
		let cur = apu_throttle(metrics);
		if let (Some((then, prev)), Some(cur)) = (&self.prev_throttle, &cur) {
			self.package_throttle = Some(prev.shares(cur, now - *then));
		}
		self.prev_throttle = cur.map(|cur| (now, cur));
	}

	fn sample(&mut self, usage: Option<&DeviceUsage>, nvidia: &mut Nvidia) {
		self.package_throttle = None;
		let mut stats = Stats {
			suspended: suspended(self.runtime_status.as_deref()),
			..Stats::default()
		};
		if let Some(usage) = usage {
			stats.clients = usage.clients;
			for (name, &busy) in &usage.engines {
				stats.engines.record(EngineClass::of(name), busy);
			}
		}

		if stats.suspended {
			// Power from an energy counter must not span the suspension.
			self.prev_energy = None;
			self.prev_rapl = None;
			self.prev_throttle = None;
			self.reading = false;
			stats.engines = EngineShares::default();
			self.set_stats(stats);
			return;
		}

		// Reading the device (sysfs, hwmon, NVML, the render node) marks it
		// busy for runtime power management, restarting its autosuspend
		// timer: read every tick, a laptop's idle discrete GPU would never
		// suspend. So a GPU that could suspend is read only while it works
		// (fdinfo shows engine activity, which keeps it awake anyway) or once
		// its timer could have run out since the last read. NVIDIA's driver
		// has no fdinfo, so its GPUs are always read at that slower pace when
		// they could suspend.
		let active = stats.engines.max().is_some_and(|busy| busy > 0.0);
		let due = self
			.last_read
			.is_none_or(|then| then.elapsed() >= self.read_interval());
		self.reading = active || due || !self.can_suspend();
		if !self.reading {
			let mut held = self.stats.clone();
			held.clients = stats.clients;
			if self.driver != Driver::Nvidia {
				// fdinfo saw no work: the driver's figure would read idle too,
				// and nothing holds an idle GPU back.
				held.engines = stats.engines;
				held.busy = held.busy.map(|_| 0.0);
				held.clock_state = ClockState::Boosting;
			}
			self.set_stats(held);
			return;
		}
		self.last_read = Some(Instant::now());
		stats.read_at = self.last_read;

		let mut metrics = None;
		match self.driver {
			Driver::Nvidia => {
				let max = nvidia.sample(&self.slot, &mut stats);
				self.core_max_mhz = self.core_max_mhz.or(max.core_mhz);
				self.memory_max_mhz = self.memory_max_mhz.or(max.memory_mhz);
			}
			Driver::Amdgpu => {
				self.read_hwmon(&mut stats);
				self.read_amdgpu(&mut stats);
				metrics = fs::read(self.device.join("gpu_metrics")).ok();
				if let Some(state) = metrics.as_deref().and_then(amd_throttle_state) {
					stats.clock_state = state;
				}
			}
			Driver::I915 | Driver::Xe => {
				self.read_hwmon(&mut stats);
				stats.clock_state = self.read_intel_throttle();
				stats.core_mhz = self.read_intel_freq("act");
				stats.profile.get_or_insert_default().workload = self.read_intel_power_profile();
				self.read_intel_memory(&mut stats, usage);
			}
			Driver::Nouveau | Driver::Other(_) => self.read_hwmon(&mut stats),
		}

		if self.integrated {
			// Whatever hwmon reported is the package's.
			stats.package_power_watts = stats.power_watts.take();
			stats.package_power_limit_watts = stats.power_limit_watts.take();
			match self.driver {
				Driver::Amdgpu => {
					if let Some(metrics) = &metrics {
						// APUs have neither an hwmon `mclk` nor an active
						// `pp_dpm_mclk` state.
						stats.memory_mhz = stats.memory_mhz.or_else(|| apu_memory_clock(metrics));
						if let Some(power) = apu_power(metrics, stats.package_power_watts) {
							stats.power_watts = power.gfx;
							stats.package_power_watts = power.socket.or(stats.package_power_watts);
							// hwmon's cap first: the table's wraps past 65.5 W
							// (see `ApuPower::limit`).
							let mut doubts = power.doubts;
							doubts.limit &= stats.package_power_limit_watts.is_none();
							stats.power_wrap_doubts = doubts;
							stats.package_power_limit_watts =
								stats.package_power_limit_watts.or(power.limit);
							stats.system_power_watts = power.system;
							stats.tracked_dgpu_power_watts = power.dgpu;
						}
						self.read_throttle(metrics);
						// 3.0 has residency counters instead of a status.
						if let Some(package) = self.package_throttle {
							stats.clock_state = ClockState::of_package(package);
						}
					}
				}
				Driver::I915 | Driver::Xe => {
					stats.power_watts = self.read_rapl_uncore();
					stats.package_power_limit_watts = rapl_package_limit();
				}
				_ => {}
			}
			// The package's limits hold the graphics back only while they
			// have work: the CPU alone may have run into them.
			if stats.overall_busy().is_none_or(|busy| busy < SATURATED) {
				stats.clock_state = ClockState::Boosting;
			}
		}

		self.set_stats(stats);
	}

	/// Whether the device's files are read this tick. Temperatures and
	/// cooling, which read its hwmon chip, follow this too.
	pub fn reading(&self) -> bool {
		self.reading
	}

	/// The resolved device directory, as hwmon chips' keys name it.
	pub fn device(&self) -> &Path {
		&self.device
	}

	/// Whether the GPU could runtime-suspend: runtime power management is
	/// on (`power/control` is `auto`) and it drives no connected display,
	/// which keeps it awake whatever we do.
	fn can_suspend(&self) -> bool {
		self.runtime_status.is_some()
			&& read_trimmed(&self.device.join("power/control")).as_deref() == Some("auto")
			&& !self.drives_display()
	}

	/// Whether any of the card's connectors has a display connected.
	/// Connector status is the kernel's cached state: reading it doesn't
	/// probe, or touch the GPU.
	fn drives_display(&self) -> bool {
		let Some(card) = self
			.card
			.as_ref()
			.and_then(|card| card.file_name()?.to_str().map(|name| format!("{name}-")))
		else {
			return false;
		};
		fs::read_dir("/sys/class/drm")
			.into_iter()
			.flatten()
			.flatten()
			.filter(|entry| entry.file_name().to_string_lossy().starts_with(&card))
			.any(|entry| read_trimmed(&entry.path().join("status")).as_deref() == Some("connected"))
	}

	/// How long to leave an idle GPU that could suspend alone: past its
	/// autosuspend delay (amdgpu's is 5 s), so it can suspend between reads.
	/// NVIDIA's idle timeout isn't exposed; 10 s is assumed.
	fn read_interval(&self) -> Duration {
		const MARGIN: Duration = Duration::from_secs(1);
		const NVIDIA: Duration = Duration::from_secs(10);
		let delay = read_number::<u64>(&self.device.join("power/autosuspend_delay_ms"))
			.map(Duration::from_millis);
		match self.driver {
			Driver::Nvidia => delay.map_or(NVIDIA, |delay| delay.max(NVIDIA)) + MARGIN,
			_ => delay.unwrap_or(NVIDIA) + MARGIN,
		}
	}

	fn set_stats(&mut self, mut stats: Stats) {
		stats.profile = stats
			.profile
			.filter(|profile| *profile != Profile::default());
		self.history.push(Sample::of(&stats));
		self.stats = stats;
	}

	/// Temperatures, power and clocks from the device's hwmon chip.
	fn read_hwmon(&mut self, stats: &mut Stats) {
		let Some(hwmon) = &self.hwmon else {
			return;
		};

		stats.temperatures = channels(hwmon, "temp")
			.into_iter()
			.filter_map(|channel| {
				let millidegrees: f32 = read_number(&hwmon.join(format!("temp{channel}_input")))?;
				let celsius = millidegrees / 1000.0;
				PLAUSIBLE_CELSIUS.contains(&celsius).then(|| Temperature {
					label: read_trimmed(&hwmon.join(format!("temp{channel}_label")))
						.unwrap_or_else(|| format!("temp{channel}")),
					celsius,
				})
			})
			.collect();

		let microwatts = |file: &str| read_number::<f64>(&hwmon.join(file)).map(|uw| uw / 1e6);
		stats.power_limit_watts = microwatts("power1_cap").map(|watts| watts as f32);
		stats.power_watts = microwatts("power1_average")
			.or_else(|| microwatts("power1_input"))
			.map(|watts| watts as f32);
		if stats.power_watts.is_none()
			&& let Some(energy) = read_number::<u64>(&hwmon.join("energy1_input"))
		{
			stats.power_watts = energy_watts(&mut self.prev_energy, energy, None);
		}

		// amdgpu labels its clocks; Hz.
		for channel in channels(hwmon, "freq") {
			let label = read_trimmed(&hwmon.join(format!("freq{channel}_label")));
			let mhz = read_number::<f64>(&hwmon.join(format!("freq{channel}_input")))
				.map(|hz| (hz / 1e6) as f32);
			match label.as_deref() {
				Some("sclk") => stats.core_mhz = mhz,
				Some("mclk") => stats.memory_mhz = mhz,
				_ => {}
			}
		}
	}

	/// The iGPU's share from RAPL. `energy_uj` is root-only since the
	/// PLATYPUS fix unless a udev rule opens it up, so this is usually `None`.
	fn read_rapl_uncore(&mut self) -> Option<f32> {
		let domain = self.rapl_uncore.as_ref()?;
		let energy = match fs::read_to_string(domain.join("energy_uj")) {
			Ok(energy) => energy.trim().parse().ok()?,
			Err(error) => {
				if error.kind() == std::io::ErrorKind::PermissionDenied {
					log::info!(
						"{} is not readable; integrated GPU power is unavailable",
						domain.join("energy_uj").display()
					);
					// Don't try again every tick.
					self.rapl_uncore = None;
				}
				return None;
			}
		};
		let range = read_number(&domain.join("max_energy_range_uj"));
		energy_watts(&mut self.prev_rapl, energy, range)
	}

	fn read_amdgpu(&self, stats: &mut Stats) {
		let file = |name: &str| self.device.join(name);
		let share = |name: &str| read_number::<f32>(&file(name)).map(|percent| percent / 100.0);
		stats.busy = share("gpu_busy_percent");
		// The whole VCN block, decode and encode.
		if let Some(video) = share("vcn_busy_percent") {
			stats.engines.set(EngineClass::Video, video);
		}
		stats.memory_busy = share("mem_busy_percent");

		stats.profile.get_or_insert_default().performance_level =
			read_trimmed(&file("power_dpm_force_performance_level"));
		stats.profile.get_or_insert_default().workload =
			fs::read_to_string(file("pp_power_profile_mode"))
				.ok()
				.and_then(|modes| active_power_profile(&modes));

		let memory = |prefix: &str| {
			Some(MemoryUsage {
				used: read_number(&file(&format!("{prefix}_used")))?,
				total: read_number(&file(&format!("{prefix}_total"))),
			})
		};
		stats.vram = memory("mem_info_vram");
		stats.gtt = memory("mem_info_gtt");

		// Older chips have no hwmon clocks: the active DPM state instead.
		stats.core_mhz = stats
			.core_mhz
			.or_else(|| dpm_clock(&file("pp_dpm_sclk"), true));
		stats.memory_mhz = stats
			.memory_mhz
			.or_else(|| dpm_clock(&file("pp_dpm_mclk"), true));
	}

	/// An i915 or xe GT frequency: `act` (actual), `cur` (requested), `rp0`
	/// (highest), in MHz. Only the primary GT; xe's media GT is separate.
	fn read_intel_freq(&self, kind: &str) -> Option<f32> {
		let paths = match self.driver {
			Driver::I915 => {
				let card = self.card.as_ref()?;
				let upper = kind.to_uppercase();
				let i915_kind = if kind == "rp0" { upper.as_str() } else { kind };
				vec![
					card.join(format!("gt_{i915_kind}_freq_mhz")),
					card.join(format!("gt/gt0/rps_{i915_kind}_freq_mhz")),
				]
			}
			Driver::Xe => vec![self.device.join(format!("tile0/gt0/freq0/{kind}_freq"))],
			_ => return None,
		};
		paths.iter().find_map(|path| read_number::<f32>(path))
	}

	/// What limits an i915 or xe GT's frequency now, from its throttle
	/// reasons: i915's `gt/gt0/throttle_reason_*`, xe's
	/// `tile0/gt0/freq0/throttle/reason_*`. Each is 0 or 1, as is the
	/// `status` that any of them is.
	fn read_intel_throttle(&self) -> ClockState {
		let (dir, prefix) = match self.driver {
			Driver::I915 => match &self.card {
				Some(card) => (card.join("gt/gt0"), "throttle_reason_"),
				None => return ClockState::Boosting,
			},
			Driver::Xe => (self.device.join("tile0/gt0/freq0/throttle"), "reason_"),
			_ => return ClockState::Boosting,
		};
		let set = |name: &str| read_number::<u8>(&dir.join(format!("{prefix}{name}"))) == Some(1);
		// xe's `status` has no prefix.
		let status = match self.driver {
			Driver::Xe => read_number::<u8>(&dir.join("status")) == Some(1),
			_ => set("status"),
		};
		intel_throttle_state(status, set)
	}

	/// VRAM and shared memory: xe's region query has both, sizes and use;
	/// i915's has VRAM's size, and its use only when [`Self::perfmon`]. The
	/// rest is estimated from fdinfo, without sizes (see
	/// [`fdinfo::RegionUsage::bytes`]), which misses clients we can't read.
	fn read_intel_memory(&self, stats: &mut Stats, usage: Option<&DeviceUsage>) {
		// fdinfo's region names: i915's `system0`, `local0`,
		// `stolen-system0`; xe's `system`, `gtt`, `vram0`, `stolen`. Stolen
		// memory is a small firmware reservation, counted in neither.
		let estimate = |matches: fn(&str) -> bool| usage?.memory(matches);
		let local = |region: &str| region.starts_with("local") || region.starts_with("vram");
		let system = |region: &str| region.starts_with("system") || region == "gtt";

		let regions = self.render_node.as_deref().and_then(|node| {
			let regions = match self.driver {
				Driver::Xe => intel::xe_regions(node),
				_ => intel::i915_regions(node, self.perfmon),
			};
			regions
				.inspect_err(|error| {
					log::debug!("Memory region query on {} failed: {error}", node.display());
				})
				.ok()
		});

		match (&self.driver, regions) {
			(Driver::Xe, Some(regions)) => {
				stats.vram = regions.vram;
				stats.gtt = regions.system;
			}
			(_, regions) => {
				// Only discrete cards have local memory. Without perfmon, the
				// i915 query's use reads 0: estimate it.
				let size = regions.and_then(|regions| regions.vram);
				stats.vram = match size {
					Some(vram) if self.perfmon => Some(vram),
					Some(vram) => Some(MemoryUsage {
						used: estimate(local).unwrap_or(0),
						total: vram.total,
					}),
					None => estimate(local).map(|used| MemoryUsage { used, total: None }),
				};
				stats.gtt = estimate(system).map(|used| MemoryUsage { used, total: None });
			}
		}
	}

	/// The SLPC power profile, where the GuC manages frequencies (recent
	/// kernels): `[base]    power_saving`, the active one in brackets.
	fn read_intel_power_profile(&self) -> Option<String> {
		let path = match self.driver {
			Driver::I915 => self.card.as_ref()?.join("gt/gt0/slpc_power_profile"),
			Driver::Xe => self.device.join("tile0/gt0/freq0/power_profile"),
			_ => return None,
		};
		let text = fs::read_to_string(path).ok()?;
		let (_, rest) = text.split_once('[')?;
		let (active, _) = rest.split_once(']')?;
		Some(active.to_owned())
	}

	fn read_core_max_mhz(&self) -> Option<f32> {
		match self.driver {
			Driver::Amdgpu => dpm_clock(&self.device.join("pp_dpm_sclk"), false),
			Driver::I915 | Driver::Xe => self.read_intel_freq("rp0"),
			_ => None,
		}
	}

	/// The highest memory clock in amdgpu's DPM table; NVIDIA's comes from
	/// NVML once it is sampled.
	fn read_memory_max_mhz(&self) -> Option<f32> {
		match self.driver {
			Driver::Amdgpu => dpm_clock(&self.device.join("pp_dpm_mclk"), false),
			_ => None,
		}
	}
}

/// All GPUs, sampled together.
pub struct Gpus {
	gpus: Vec<Gpu>,
	clients: DrmClients,
	nvidia: Nvidia,
	ticks: u32,
}

impl Gpus {
	pub fn new() -> Self {
		let mut gpus = Self {
			gpus: discover()
				.into_iter()
				.filter_map(|(device, card)| Gpu::new(device, card))
				.collect(),
			clients: DrmClients::default(),
			nvidia: Nvidia::default(),
			ticks: 0,
		};
		// Rates need a baseline: engine counters and energy. Its engine shares
		// are all 0, so it stays out of the history.
		gpus.sample();
		for gpu in &mut gpus.gpus {
			gpu.history = History::new();
		}
		gpus
	}

	pub fn all(&self) -> &[Gpu] {
		&self.gpus
	}

	/// The system RAM all GPUs use (their [`Stats::gtt`]), by where
	/// `/proc/meminfo` counts it.
	pub fn system_memory(&self) -> GpuMemory {
		let mut memory = GpuMemory::default();
		for gpu in &self.gpus {
			let Some(gtt) = gpu.stats.gtt else {
				continue;
			};
			match gpu.driver {
				// GEM objects are shmem files.
				Driver::I915 => memory.in_cache += gtt.used,
				// TTM's own pages.
				_ => memory.in_used += gtt.used,
			}
		}
		memory
	}

	/// The devices (as hwmon chips' keys name them) not to read this tick:
	/// GPUs left alone so they can suspend; see [`Gpu::reading`].
	pub fn held_devices(&self) -> HashSet<PathBuf> {
		self.gpus
			.iter()
			.filter(|gpu| !gpu.reading())
			.map(|gpu| gpu.device().to_owned())
			.collect()
	}

	pub fn sample(&mut self) {
		self.ticks = self.ticks.wrapping_add(1);
		if self.ticks.is_multiple_of(RESCAN_TICKS) {
			self.rescan();
		}

		let usage = self.clients.sample();
		for gpu in &mut self.gpus {
			let usage = usage
				.get(&gpu.slot)
				.or_else(|| usage.get(&format!("driver:{}", gpu.driver.name())));
			gpu.sample(usage, &mut self.nvidia);
		}
	}

	/// The CPU package's throttle shares from the AMD APU's firmware, on the
	/// ticks its integrated GPU was read; `None` on every other system.
	pub fn package_throttle(&self) -> Option<PackageThrottle> {
		self.gpus
			.iter()
			.filter(|gpu| gpu.integrated)
			.find_map(|gpu| gpu.package_throttle)
	}

	/// Picks up hotplugged GPUs (e.g. over Thunderbolt), keeping those still
	/// present as they are: only new ones are read, as reading one would
	/// restart its autosuspend timer.
	fn rescan(&mut self) {
		let mut old = std::mem::take(&mut self.gpus);
		self.gpus = discover()
			.into_iter()
			.filter_map(
				|(device, card)| match old.iter().position(|gpu| gpu.device == device) {
					Some(index) => Some(old.swap_remove(index)),
					None => Gpu::new(device, card),
				},
			)
			.collect();
	}
}

/// Every GPU's resolved device directory and DRM card: each DRM card's
/// device, plus PCI devices bound to NVIDIA's driver, which have no card
/// without `nvidia-drm`. Sorted by address. Reads only sysfs's structure,
/// not the devices.
fn discover() -> Vec<(PathBuf, Option<PathBuf>)> {
	let mut devices: Vec<(PathBuf, Option<PathBuf>)> = Vec::new();

	for entry in fs::read_dir("/sys/class/drm")
		.into_iter()
		.flatten()
		.flatten()
	{
		let name = entry.file_name();
		let is_card = name
			.to_str()
			.and_then(|name| name.strip_prefix("card"))
			.is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()));
		if !is_card {
			continue;
		}
		if let Ok(device) = fs::canonicalize(entry.path().join("device")) {
			devices.push((device, Some(entry.path())));
		}
	}

	for entry in fs::read_dir("/sys/bus/pci/drivers/nvidia")
		.into_iter()
		.flatten()
		.flatten()
	{
		// Besides the devices, the driver's directory holds `bind`, `module`,
		// …; PCI addresses are the entries with a `:`.
		if !entry.file_name().to_string_lossy().contains(':') {
			continue;
		}
		if let Ok(device) = fs::canonicalize(entry.path())
			&& !devices.iter().any(|(known, _)| *known == device)
		{
			devices.push((device, None));
		}
	}

	devices.sort_by(|(a, _), (b, _)| a.file_name().cmp(&b.file_name()));
	devices
}

/// Watts from a cumulative energy counter in µJ, given its previous reading
/// (updated here). `range` is where the counter wraps, if known. A counter
/// that didn't move reads `None`: some platforms (Meteor Lake's RAPL
/// `uncore`) keep a domain whose counter is never updated.
fn energy_watts(prev: &mut Option<(Instant, u64)>, energy: u64, range: Option<u64>) -> Option<f32> {
	let now = Instant::now();
	let watts = prev.and_then(|(then, prev)| {
		let seconds = now.duration_since(then).as_secs_f64();
		let delta = if energy >= prev {
			energy - prev
		} else {
			range?.checked_sub(prev)? + energy
		};
		(seconds > 0.0 && delta > 0).then(|| (delta as f64 / 1e6 / seconds) as f32)
	});
	*prev = Some((now, energy));
	watts
}

/// The RAPL `uncore` domain of package 0, which on Intel's client CPUs is
/// the integrated GPU. Matched by name, as the index varies.
fn rapl_uncore() -> Option<PathBuf> {
	fs::read_dir("/sys/class/powercap")
		.ok()?
		.flatten()
		.map(|entry| entry.path())
		.find(|path| {
			path.file_name()
				.and_then(|name| name.to_str())
				.is_some_and(|name| name.starts_with("intel-rapl:0:"))
				&& read_trimmed(&path.join("name")).as_deref() == Some("uncore")
		})
}

/// The sustained power limit (PL1, `long_term`) of RAPL's `package-0`
/// domain, in watts. Unlike `energy_uj`, the constraints are readable by
/// everyone. AMD's RAPL has none.
fn rapl_package_limit() -> Option<f32> {
	let package = fs::read_dir("/sys/class/powercap")
		.ok()?
		.flatten()
		.map(|entry| entry.path())
		.find(|path| read_trimmed(&path.join("name")).as_deref() == Some("package-0"))?;
	(0..)
		.map_while(|n| {
			let name = read_trimmed(&package.join(format!("constraint_{n}_name")))?;
			Some((n, name))
		})
		.find(|(_, name)| name == "long_term")
		.and_then(|(n, _)| {
			read_number::<f64>(&package.join(format!("constraint_{n}_power_limit_uw")))
		})
		.filter(|microwatts| *microwatts > 0.0)
		.map(|microwatts| (microwatts / 1e6) as f32)
}

/// Which of an APU's power readings come from 16-bit fields that may have
/// wrapped past 65.5 W with nothing to tell by (see [`unwrap_16_bit`]).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct WrapDoubts {
	/// The socket's, on 2.x without per-core readings to unwrap against.
	pub socket: bool,
	/// The system estimate's, without the socket's to unwrap against.
	pub system: bool,
	/// The STAPM limit's: always, as nothing bounds it (see
	/// [`ApuPower::limit`]); `power` guesses at it under load.
	pub limit: bool,
}

/// An APU's power split, in watts, from `gpu_metrics`.
#[derive(Debug, Clone, Copy, PartialEq)]
struct ApuPower {
	/// The graphics share.
	gfx: Option<f32>,
	/// The whole socket's; on 2.x unwrapped (see [`socket_floor`]).
	socket: Option<f32>,
	/// The firmware's estimate of the whole system's, unwrapped (see
	/// [`system_floor`]); 3.0 only.
	system: Option<f32>,
	/// The discrete GPU's, as the APU's firmware tracks it (AMD SmartShift
	/// laptops); 0 where it tracks none or it is idle. 3.0 only.
	dgpu: Option<f32>,
	/// The current STAPM (sustained) limit; 3.0 only.
	///
	/// Shortcoming: a 16-bit mW field like the others, so a limit above
	/// 65.5 W (Strix Halo's go to 120 W) wraps, and reads e.g. 54.5 W for
	/// 120 W. Nothing bounds a limit from below (the socket may run above it
	/// for a while, at its fast limit), so it can't be unwrapped. hwmon's
	/// `power1_cap`, in µW, is preferred where the driver has it; else this
	/// is shown as read, and `power` guesses at the wrap under load. A
	/// privileged helper reading the SMU's own table (see `throttle`) would
	/// have the limits at full width.
	limit: Option<f32>,
	doubts: WrapDoubts,
}

/// Reads the power fields of an APU's `gpu_metrics`, parsed by
/// `libdrm_amdgpu_sys` (formats 2.x and 3.0 are the APUs'; 2.0 has no
/// graphics power). Fields the firmware leaves unpopulated (all ones, or 0)
/// read `None`.
///
/// 3.0 is in mW. 2.x copies the firmware's table, whose unit varies (Renoir
/// with newer firmware reports W), so the unit is the one that brings the
/// socket power closest to `socket_watts` from hwmon; mW without it.
fn apu_power(metrics: &[u8], socket_watts: Option<f32>) -> Option<ApuPower> {
	// The parser zero-fills a short table, but needs its header.
	if metrics.len() < 4 {
		return None;
	}
	let table = GpuMetrics::from_raw(metrics);
	let format = table.get_header()?.format_revision;
	// The accessors widen 2.x's 16-bit fields, so its "unpopulated" is 0xFFFF.
	let unpopulated = match format {
		2 => u32::from(u16::MAX),
		3 => u32::MAX,
		_ => return None,
	};
	let valid = |raw: Option<u32>| raw.filter(|raw| *raw != 0 && *raw != unpopulated);
	let socket = valid(table.get_average_socket_power());
	let gfx = valid(table.get_average_gfx_power_u32());
	// 16-bit fields in 3.0 as well, in mW.
	let milliwatts = |raw: Option<u16>| {
		raw.filter(|raw| !matches!(*raw, 0 | u16::MAX))
			.map(|milliwatts| f32::from(milliwatts) / 1000.0)
	};
	let limit = milliwatts(table.get_current_stapm_power_limit());
	let system = milliwatts(table.get_average_sys_power()).filter(|_| format == 3);

	let divisor = match (format, socket, socket_watts) {
		(2, Some(socket), Some(reference)) => {
			let socket = socket as f32;
			if (socket - reference).abs() < (socket / 1000.0 - reference).abs() {
				1.0
			} else {
				1000.0
			}
		}
		_ => 1000.0,
	};
	let watts = |raw: Option<u32>| raw.map(|raw| raw as f32 / divisor);
	let gfx = watts(gfx);
	let mut socket = watts(socket);
	let mut doubts = WrapDoubts::default();
	// 2.x's socket power is 16 bits; in W (divisor 1) it can't wrap.
	if format == 2 && divisor == 1000.0 {
		let cores: Vec<f32> = table
			.get_average_core_power()
			.unwrap_or_default()
			.into_iter()
			.filter(|raw| *raw != u16::MAX)
			.map(|milliwatts| f32::from(milliwatts) / 1000.0)
			.collect();
		let floor = socket_floor(&cores, gfx);
		doubts.socket = socket.is_some() && floor.is_none();
		socket = socket.map(|socket| unwrap_16_bit(socket, floor));
	}
	// 0 is a reading here: no discrete GPU tracked, or an idle one.
	let dgpu = table
		.get_average_dgpu_power()
		.filter(|raw| format == 3 && *raw != u32::MAX)
		.map(|milliwatts| milliwatts as f32 / 1000.0);
	let floor = system_floor(socket, dgpu);
	doubts.system = system.is_some() && floor.is_none();
	doubts.limit = limit.is_some();
	Some(ApuPower {
		socket,
		gfx,
		system: system.map(|system| unwrap_16_bit(system, floor)),
		dgpu,
		limit,
		doubts,
	})
}

/// 16-bit mW fields wrap every 65.536 W: whole wraps are added back to
/// `watts` until it is no lower than `floor`, a lower bound for it from
/// fields that don't wrap at that value (see [`socket_floor`] and
/// [`system_floor`] for which, and how sure each is). Without a floor the
/// reading stays as it is.
///
/// Within a wrap of the floor a reading is ambiguous whatever is done: with
/// a floor of 50 W, a real 70 W and a real 4.5 W read the same, and the floor
/// decides for 70 W. A floor more than a wrap below the truth leaves it a
/// wrap low; one above it adds a wrap too many.
fn unwrap_16_bit(watts: f32, floor: Option<f32>) -> f32 {
	const WRAP: f32 = 65.536;
	let Some(floor) = floor else {
		return watts;
	};
	let wraps = ((floor - watts) / WRAP).ceil().max(0.0);
	watts + wraps * WRAP
}

/// For 2.x's socket power (Renoir to Hawk Point), which wraps past 65.5 W:
/// desktop APUs (5700G, 8700G) draw up to 88 W, so 80 W would read 14.5 W.
/// The socket draws at least its cores and its graphics, each its own small
/// field that never wraps by itself. `None` without per-core readings (all
/// zero counts as none).
///
/// Shortcomings, untested (this was written on a 3.0 APU):
/// - The SoC's own share (memory controller, fabric, I/O) is outside the
///   floor; it is assumed to stay under 65.5 W, which no APU's comes near.
/// - That the cores and graphics are part of the socket figure, in the same
///   unit, is inferred from the fields, not documented.
fn socket_floor(cores: &[f32], gfx: Option<f32>) -> Option<f32> {
	// All zero: unpopulated, as no socket draws power with every core idle
	// at exactly 0.
	let cores: f32 = cores.iter().sum();
	(cores > 0.0).then(|| cores + gfx.unwrap_or(0.0))
}

/// For 3.0's system estimate, which a laptop under load passes 65.5 W with
/// (a Strix Point at 51 W socket power read 7 W): the system draws at least
/// the socket and the discrete GPU, as the same table reports them.
///
/// Shortcomings, untested on real hardware beyond a Strix Point laptop
/// without a discrete GPU:
/// - Everything outside the floor (display, storage, memory, fans,
///   conversion losses) is assumed to draw less than one wrap, 65.5 W. True
///   of laptops; a desktop APU with many drives and fans might not hold to
///   it, and would read 65.5 W low.
/// - The estimate is assumed to include the discrete GPU whenever the
///   firmware tracks one (`average_dgpu_power`), which the field's purpose
///   (SmartShift balances one budget across both) suggests but nothing
///   documents. If the firmware tracks the discrete GPU without counting it
///   in the estimate, the floor is too high and a wrap too many is added.
fn system_floor(socket: Option<f32>, dgpu: Option<f32>) -> Option<f32> {
	Some(socket? + dgpu.unwrap_or(0.0))
}

/// An APU's memory clock (UCLK, the memory controller's, as its `pp_dpm_mclk`
/// counts it) in MHz, averaged by the firmware; `None` on discrete GPUs'
/// formats and where it is unpopulated.
fn apu_memory_clock(metrics: &[u8]) -> Option<f32> {
	if metrics.len() < 4 {
		return None;
	}
	let table = GpuMetrics::from_raw(metrics);
	if !matches!(table.get_header()?.format_revision, 2 | 3) {
		return None;
	}
	table
		.get_average_uclk_frequency()
		.filter(|mhz| !matches!(*mhz, 0 | u16::MAX))
		.map(f32::from)
}

/// The thermal and power reasons Intel's GT reports, by file name.
const INTEL_THERMAL: [&str; 4] = ["thermal", "prochot", "ratl", "vr_thermalert"];
const INTEL_POWER: [&str; 4] = ["pl1", "pl2", "pl4", "vr_tdc"];

/// Throttled when `status` or any reason is set; thermal before power, the
/// rarer and more serious of the two.
fn intel_throttle_state(status: bool, set: impl Fn(&str) -> bool) -> ClockState {
	if INTEL_THERMAL.iter().any(|reason| set(reason)) {
		ClockState::Throttled(Some(ThrottleReason::Thermal))
	} else if INTEL_POWER.iter().any(|reason| set(reason)) {
		ClockState::Throttled(Some(ThrottleReason::Power))
	} else if status {
		ClockState::Throttled(None)
	} else {
		ClockState::Boosting
	}
}

/// From `gpu_metrics`' `indep_throttle_status` (1.3 on discrete GPUs, 2.1
/// to 2.4 on APUs before Strix Point): the SMU's limiters active now, in
/// the driver's own bit layout across chips (`SMU_THROTTLER_*` in
/// `amdgpu_smu.h`). `None` where the format has none.
fn amd_throttle_state(metrics: &[u8]) -> Option<ClockState> {
	if metrics.len() < 4 {
		return None;
	}
	let status = GpuMetrics::from_raw(metrics)
		.get_indep_throttle_status()
		.filter(|status| *status != u64::MAX)?;
	Some(amd_throttle_bits(status))
}

/// Bits 0–15 are power limits (PPT, SPL, fPPT, sPPT), 16–31 current limits
/// (TDC, EDC), counted as power; 32–47 temperatures, VRHOT and PROCHOT;
/// the rest other limiters (PPM, FIT), throttled for no named reason.
fn amd_throttle_bits(status: u64) -> ClockState {
	if status & 0xffff_0000_0000 != 0 {
		ClockState::Throttled(Some(ThrottleReason::Thermal))
	} else if status & 0xffff_ffff != 0 {
		ClockState::Throttled(Some(ThrottleReason::Power))
	} else if status != 0 {
		ClockState::Throttled(None)
	} else {
		ClockState::Boosting
	}
}

/// An APU's cumulative throttle residency, in milliseconds at each limit,
/// from `gpu_metrics` 3.0 (Strix Point and later; older formats have none).
#[derive(Debug, Clone, Copy, PartialEq)]
struct ApuThrottle {
	/// SPL (sustained), fPPT (fast) and sPPT (slow) power limits.
	power: [Option<u64>; 3],
	/// PROCHOT and the core, graphics and SoC temperature limits.
	thermal: [Option<u64>; 4],
}

impl ApuThrottle {
	/// Each kind's largest share of `elapsed` since `self`.
	fn shares(&self, cur: &Self, elapsed: Duration) -> PackageThrottle {
		let largest = |prev: &[Option<u64>], cur: &[Option<u64>]| {
			prev.iter()
				.zip(cur)
				.map(|(prev, cur)| share(*prev, *cur, elapsed))
				.fold(0.0, f32::max)
		};
		PackageThrottle {
			power: largest(&self.power, &cur.power),
			thermal: largest(&self.thermal, &cur.thermal),
		}
	}
}

/// Reads the throttle residency counters of an APU's `gpu_metrics`; `None`
/// before format 3. Counters the firmware leaves unpopulated (all ones) read
/// `None`.
fn apu_throttle(metrics: &[u8]) -> Option<ApuThrottle> {
	if metrics.len() < 4 {
		return None;
	}
	let table = GpuMetrics::from_raw(metrics);
	if table.get_header()?.format_revision != 3 {
		return None;
	}
	let valid = |raw: Option<u32>| raw.filter(|raw| *raw != u32::MAX).map(u64::from);
	Some(ApuThrottle {
		power: [
			valid(table.get_throttle_residency_spl()),
			valid(table.get_throttle_residency_fppt()),
			valid(table.get_throttle_residency_sppt()),
		],
		thermal: [
			valid(table.get_throttle_residency_prochot()),
			valid(table.get_throttle_residency_thm_core()),
			valid(table.get_throttle_residency_thm_gfx()),
			valid(table.get_throttle_residency_thm_soc()),
		],
	})
}

/// The device's render node, e.g. `/dev/dri/renderD128`, from its `drm`
/// directory.
fn render_node(device: &Path) -> Option<PathBuf> {
	fs::read_dir(device.join("drm"))
		.ok()?
		.flatten()
		.filter_map(|entry| entry.file_name().into_string().ok())
		.find(|name| name.starts_with("renderD"))
		.map(|name| Path::new("/dev/dri").join(name))
}

fn first_hwmon(device: &Path) -> Option<PathBuf> {
	let mut dirs: Vec<PathBuf> = fs::read_dir(device.join("hwmon"))
		.ok()?
		.flatten()
		.map(|entry| entry.path())
		.collect();
	dirs.sort();
	dirs.into_iter().next()
}

/// The channel numbers of `kind` in a hwmon directory, in order.
fn channels(hwmon: &Path, kind: &str) -> Vec<u32> {
	let mut channels: Vec<u32> = fs::read_dir(hwmon)
		.into_iter()
		.flatten()
		.flatten()
		.filter_map(|entry| {
			let name = entry.file_name().into_string().ok()?;
			name.strip_suffix("_input")?
				.strip_prefix(kind)?
				.parse()
				.ok()
		})
		.collect();
	channels.sort_unstable();
	channels
}

/// From an amdgpu `pp_dpm_*` file (`0: 600Mhz\n1: 882Mhz *\n…`), the active
/// state's clock, or with `active` false the highest, in MHz.
fn dpm_clock(path: &Path, active: bool) -> Option<f32> {
	let text = fs::read_to_string(path).ok()?;
	let states = text.lines().filter_map(|line| {
		let (_, rest) = line.split_once(':')?;
		let rest = rest.trim();
		let mhz = rest
			.split_whitespace()
			.next()?
			.to_ascii_lowercase()
			.strip_suffix("mhz")?
			.parse::<f32>()
			.ok()?;
		Some((mhz, rest.ends_with('*')))
	});
	if active {
		states
			.filter(|(_, current)| *current)
			.map(|(mhz, _)| mhz)
			.next()
	} else {
		states.map(|(mhz, _)| mhz).reduce(f32::max)
	}
}

/// The active mode in amdgpu's `pp_power_profile_mode`: the name marked `*`,
/// in its list (` 1 3D_FULL_SCREEN*`, APUs) or table (` 1 3D_FULL_SCREEN*:`
/// heading each mode's settings; older chips put a space before the `*`).
fn active_power_profile(modes: &str) -> Option<String> {
	modes.lines().find_map(|line| {
		let (before, _) = line.split_once('*')?;
		let name = before.trim_end().rsplit(char::is_whitespace).next()?;
		let is_name = !name.is_empty()
			&& name
				.bytes()
				.all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_');
		is_name.then(|| name.to_owned())
	})
}

/// The graphics an AMD APU's model name gives, as AMD names its mobile APUs:
/// `AMD Ryzen AI 9 HX 370 w/ Radeon 890M` → `Radeon 890M`, `AMD Ryzen 7
/// 7840U w/ Radeon 780M Graphics` → `Radeon 780M Graphics`. `None` where the
/// name doesn't say, or names no model (`with Radeon Graphics`, `with Radeon
/// Vega Mobile Gfx` on older APUs).
fn apu_graphics_name() -> Option<String> {
	let cpuinfo = fs::read_to_string("/proc/cpuinfo").ok()?;
	let model = cpuinfo
		.lines()
		.find_map(|line| line.strip_prefix("model name")?.split_once(':'))?
		.1;
	graphics_in_cpu_name(model).map(str::to_owned)
}

fn graphics_in_cpu_name(model: &str) -> Option<&str> {
	split_model_name(model)
		.1
		.filter(|graphics| graphics.bytes().any(|b| b.is_ascii_digit()))
}

/// The model from the PCI ID database (`pci.ids`), as udev's hardware
/// database recorded it for the device: no data files of our own. Names are
/// a codename with the marketing names in brackets, `Strix [Radeon 880M /
/// 890M]`, `AD104 [GeForce RTX 4070]`: the bracketed part where there is
/// one.
fn hwdb_model(slot: &str) -> Option<String> {
	let data = fs::read_to_string(format!("/run/udev/data/+pci:{slot}")).ok()?;
	let model = data
		.lines()
		.find_map(|line| line.strip_prefix("E:ID_MODEL_FROM_DATABASE="))?;
	Some(marketing_name(model).to_owned())
}

/// `Strix [Radeon 880M / 890M]` → `Radeon 880M / 890M`; names without
/// brackets as they are.
fn marketing_name(model: &str) -> &str {
	model
		.split_once('[')
		.and_then(|(_, rest)| rest.rsplit_once(']'))
		.map(|(name, _)| name.trim())
		.filter(|name| !name.is_empty())
		.unwrap_or(model.trim())
}

/// The model from `/proc/driver/nvidia/gpus/<slot>/information`.
fn nvidia_model(slot: &str) -> Option<String> {
	let text = fs::read_to_string(format!("/proc/driver/nvidia/gpus/{slot}/information")).ok()?;
	text.lines()
		.find_map(|line| line.strip_prefix("Model:"))
		.map(|model| model.trim().to_owned())
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn displays_profile() {
		let show = |profile: Profile| profile.to_string();
		let level = |level: &str| Some(level.to_owned());
		assert_eq!(show(Profile::default()), "");
		assert_eq!(
			show(Profile {
				pstate: Some(2),
				..Profile::default()
			}),
			"P2"
		);
		assert_eq!(
			show(Profile {
				performance_level: level("auto"),
				..Profile::default()
			}),
			"Auto"
		);
		assert_eq!(
			show(Profile {
				performance_level: level("auto"),
				workload: level("3D_FULL_SCREEN"),
				..Profile::default()
			}),
			"3D full screen"
		);
		assert_eq!(
			show(Profile {
				performance_level: level("profile_peak"),
				workload: level("COMPUTE"),
				..Profile::default()
			}),
			"Peak"
		);
		assert_eq!(
			show(Profile {
				performance_level: level("high"),
				..Profile::default()
			}),
			"High"
		);
		assert_eq!(
			show(Profile {
				workload: level("power_saving"),
				..Profile::default()
			}),
			"Power saving"
		);
		assert_eq!(
			show(Profile {
				workload: level("VR"),
				..Profile::default()
			}),
			"VR"
		);
		assert_eq!(
			show(Profile {
				workload: level("BOOTUP_DEFAULT"),
				..Profile::default()
			}),
			"Default"
		);
	}

	#[test]
	fn parses_power_profile_mode() {
		let apu = " 0 BOOTUP_DEFAULT \n 1 3D_FULL_SCREEN*\n 2   POWER_SAVING \n";
		assert_eq!(active_power_profile(apu).as_deref(), Some("3D_FULL_SCREEN"));
		let table = "PROFILE_INDEX(NAME) CLOCK_TYPE(NAME) FPS MinActiveFreqType\n \
		             0 BOOTUP_DEFAULT*:\n                    0(       GFXCLK)       0\n \
		             1 3D_FULL_SCREEN :\n";
		assert_eq!(
			active_power_profile(table).as_deref(),
			Some("BOOTUP_DEFAULT")
		);
		let powerplay = "NUM        MODE_NAME     SCLK_UP_HYST\n  0   BOOTUP_DEFAULT:  -\n  \
		                 1 3D_FULL_SCREEN *:  0\n";
		assert_eq!(
			active_power_profile(powerplay).as_deref(),
			Some("3D_FULL_SCREEN")
		);
		assert_eq!(active_power_profile("0 BOOTUP_DEFAULT\n"), None);
	}

	#[test]
	fn finds_graphics_in_cpu_names() {
		let name = graphics_in_cpu_name;
		assert_eq!(
			name("AMD Ryzen AI 9 HX PRO 470 w/ Radeon 890M"),
			Some("Radeon 890M")
		);
		assert_eq!(
			name("AMD Ryzen 7 7840U w/ Radeon 780M Graphics"),
			Some("Radeon 780M Graphics")
		);
		assert_eq!(name("AMD Ryzen 7 5800U with Radeon Graphics"), None);
		assert_eq!(name("AMD Ryzen 5 3500U with Radeon Vega Mobile Gfx"), None);
		assert_eq!(name("AMD Ryzen 9 7950X 16-Core Processor"), None);
		assert_eq!(name("Intel(R) Core(TM) Ultra 7 155H"), None);
	}

	#[test]
	fn takes_marketing_names() {
		assert_eq!(
			marketing_name("Strix [Radeon 880M / 890M]"),
			"Radeon 880M / 890M"
		);
		assert_eq!(
			marketing_name("AD104 [GeForce RTX 4070]"),
			"GeForce RTX 4070"
		);
		assert_eq!(
			marketing_name("Navi 31 [Radeon RX 7900 XT/7900 XTX/7900 GRE/7900M]"),
			"Radeon RX 7900 XT/7900 XTX/7900 GRE/7900M"
		);
		assert_eq!(
			marketing_name("Meteor Lake-P [Intel Arc Graphics]"),
			"Intel Arc Graphics"
		);
		assert_eq!(marketing_name("Some GPU"), "Some GPU");
		assert_eq!(marketing_name("Odd []"), "Odd []");
		assert_eq!(
			find_device_name(0x150e, 0xc1).as_deref(),
			Some("AMD Radeon 890M Graphics")
		);
	}

	#[test]
	fn reads_throttle_states() {
		use ThrottleReason::{Power, Thermal};
		let throttled = |reason| ClockState::Throttled(reason);
		// AMD: nothing; fPPT; TDC_GFX; hotspot with fPPT; FIT.
		assert_eq!(amd_throttle_bits(0), ClockState::Boosting);
		assert_eq!(amd_throttle_bits(1 << 5), throttled(Some(Power)));
		assert_eq!(amd_throttle_bits(1 << 16), throttled(Some(Power)));
		assert_eq!(
			amd_throttle_bits(1 << 36 | 1 << 5),
			throttled(Some(Thermal))
		);
		assert_eq!(amd_throttle_bits(1 << 57), throttled(None));
		// Intel.
		let none = |_: &str| false;
		assert_eq!(intel_throttle_state(false, none), ClockState::Boosting);
		assert_eq!(intel_throttle_state(true, none), throttled(None));
		assert_eq!(
			intel_throttle_state(true, |reason| reason == "pl1"),
			throttled(Some(Power))
		);
		assert_eq!(
			intel_throttle_state(true, |reason| matches!(reason, "pl2" | "prochot")),
			throttled(Some(Thermal))
		);
		// An APU's package residency.
		let package = |power, thermal| ClockState::of_package(PackageThrottle { power, thermal });
		assert_eq!(package(0.1, 0.0), ClockState::Boosting);
		assert_eq!(package(0.9, 0.3), throttled(Some(Power)));
		assert_eq!(package(0.3, 0.9), throttled(Some(Thermal)));
	}

	#[test]
	fn parses_dpm_states() {
		let dir = std::env::temp_dir().join(format!("gpu-dpm-{}", std::process::id()));
		fs::write(&dir, "0: 600Mhz \n1: 882Mhz *\n2: 3100Mhz \n").unwrap();
		assert_eq!(dpm_clock(&dir, true), Some(882.0));
		assert_eq!(dpm_clock(&dir, false), Some(3100.0));
		fs::remove_file(&dir).unwrap();
	}

	#[test]
	fn parses_apu_power() {
		let mut v3 = vec![0u8; 264];
		v3[0..4].copy_from_slice(&[8, 1, 3, 0]);
		v3[112..116].copy_from_slice(&9549u32.to_le_bytes());
		v3[124..128].copy_from_slice(&2847u32.to_le_bytes());
		assert_eq!(
			apu_power(&v3, None),
			Some(ApuPower {
				socket: Some(9.549),
				gfx: Some(2.847),
				system: None,
				dgpu: Some(0.0),
				limit: None,
				doubts: WrapDoubts::default(),
			})
		);
		v3[168..170].copy_from_slice(&37657u16.to_le_bytes());
		assert_eq!(apu_power(&v3, None).unwrap().system, Some(37.657));
		// Wrapped: 7.158 W read with 50.851 W at the socket is 72.694 W.
		v3[112..116].copy_from_slice(&50851u32.to_le_bytes());
		v3[168..170].copy_from_slice(&7158u16.to_le_bytes());
		let system = apu_power(&v3, None).unwrap().system.unwrap();
		assert!((system - 72.694).abs() < 0.001, "{system}");
		// A tracked discrete GPU at 80 W raises the floor past another wrap.
		v3[128..132].copy_from_slice(&80000u32.to_le_bytes());
		let system = apu_power(&v3, None).unwrap().system.unwrap();
		assert!((system - 138.23).abs() < 0.001, "{system}");
		v3[172..174].copy_from_slice(&15000u16.to_le_bytes());
		assert_eq!(apu_power(&v3, None).unwrap().limit, Some(15.0));
		assert!(apu_power(&v3, None).unwrap().doubts.limit);
		v3[172..174].copy_from_slice(&u16::MAX.to_le_bytes());
		assert_eq!(apu_power(&v3, None).unwrap().limit, None);

		let mut v2 = vec![0u8; 120];
		v2[0..4].copy_from_slice(&[120, 0, 2, 1]);
		v2[46..48].copy_from_slice(&u16::MAX.to_le_bytes());
		// Socket power in W, as Renoir's newer firmware reports it.
		v2[40..42].copy_from_slice(&15u16.to_le_bytes());
		assert_eq!(
			apu_power(&v2, Some(15.2)),
			Some(ApuPower {
				socket: Some(15.0),
				gfx: None,
				system: None,
				dgpu: None,
				limit: None,
				doubts: WrapDoubts::default(),
			})
		);
		v2[40..42].copy_from_slice(&15200u16.to_le_bytes());
		assert_eq!(apu_power(&v2, Some(15.2)).unwrap().socket, Some(15.2));

		// 80 W at the socket wraps to 14.464 W; eight cores at 9 W and 2 W of
		// graphics put the floor at 74 W.
		v2[40..42].copy_from_slice(&14464u16.to_le_bytes());
		v2[46..48].copy_from_slice(&2000u16.to_le_bytes());
		for core in 0..8 {
			let at = 48 + core * 2;
			v2[at..at + 2].copy_from_slice(&9000u16.to_le_bytes());
		}
		let socket = apu_power(&v2, None).unwrap().socket.unwrap();
		assert!((socket - 80.0).abs() < 0.001, "{socket}");
		// Below the floor's reach, nothing changes: 30 W with 20 W of cores.
		v2[40..42].copy_from_slice(&30000u16.to_le_bytes());
		for core in 0..8 {
			let at = 48 + core * 2;
			v2[at..at + 2].copy_from_slice(&2500u16.to_le_bytes());
		}
		assert_eq!(apu_power(&v2, None).unwrap().socket, Some(30.0));
		// Without per-core readings it can't be told.
		v2[48..64].fill(0);
		let power = apu_power(&v2, None).unwrap();
		assert_eq!(power.socket, Some(30.0));
		assert!(power.doubts.socket);
	}

	#[test]
	fn samples_busy_per_class() {
		let mut engines = EngineShares::default();
		engines.record(EngineClass::Graphics, 0.4);
		engines.record(EngineClass::Video, 0.1);
		engines.record(EngineClass::Video, 0.3);
		let stats = Stats {
			core_mhz: Some(1200.0),
			power_watts: Some(5.0),
			engines,
			..Stats::default()
		};
		let sample = Sample::of(&stats);
		// No driver figure (Intel): the busiest engine.
		assert_eq!(sample.busy, Some(0.4));
		assert_eq!(sample.engines.get(EngineClass::Video), Some(0.3));
		assert_eq!(sample.engines.get(EngineClass::Compute), None);
		assert_eq!(sample.core_mhz, Some(1200.0));
		assert_eq!(sample.power_watts, Some(5.0));

		let suspended = Sample::of(&Stats {
			suspended: true,
			..stats
		});
		assert_eq!(suspended.busy, None);
		assert_eq!(suspended.power_watts, None);
	}

	#[test]
	fn engine_classes_index_in_order() {
		for (index, class) in EngineClass::ALL.into_iter().enumerate() {
			assert_eq!(class as usize, index);
		}
	}

	#[test]
	fn energy_wraps() {
		let mut prev = Some((Instant::now() - std::time::Duration::from_secs(1), 900));
		let watts = energy_watts(&mut prev, 100, Some(1000)).unwrap();
		assert!((watts * 1e6 - 200.0).abs() < 5.0, "{watts}");
		assert_eq!(energy_watts(&mut prev, 100, Some(1000)), None);
	}

	/// Prints what this machine's GPUs report:
	/// `cargo test -p task-manager live_gpus -- --ignored --nocapture`.
	#[test]
	#[ignore = "reads the real system"]
	fn live_gpus() {
		let mut gpus = Gpus::new();
		std::thread::sleep(std::time::Duration::from_secs(1));
		gpus.sample();
		// The fdinfo estimate of shared memory, to set against amdgpu's own
		// `mem_info_gtt_used`.
		for (device, usage) in &DrmClients::default().sample() {
			println!(
				"{device}: fdinfo gtt estimate {:?}, {:?}",
				usage.memory(|region| region == "gtt"),
				usage.memory.get("gtt")
			);
		}
		for gpu in gpus.all() {
			println!("history: {:?}", gpu.history.latest());
			println!(
				"{} {} {:04x?}:{:04x?} {:?} integrated={} max={:?} memory max={:?}\n{:#?}",
				gpu.slot,
				gpu.driver.name(),
				gpu.vendor_id,
				gpu.device_id,
				gpu.name,
				gpu.integrated,
				gpu.core_max_mhz,
				gpu.memory_max_mhz,
				gpu.stats
			);
		}
	}
}
