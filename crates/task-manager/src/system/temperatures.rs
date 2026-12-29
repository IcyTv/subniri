//! Every temperature the hwmon drivers report, sorted into each
//! component's headline reading, the rest, and per core readings.

use std::{collections::HashSet, fs, path::PathBuf};

use procfs::CpuInfo;

use super::{
	history::History,
	hwmon::{
		self, Chip, DeviceClass, Match, MatchRule, PLAUSIBLE_CELSIUS, RESCAN_TICKS, SensorsConfig,
	},
};

/// When a reading counts as a possible copy of another; see
/// [`hwmon::compare`].
const COPY: MatchRule = MatchRule {
	tolerance: 1.0,
	share: 0.9,
	samples: 30,
	distinct: 3,
};

pub struct Temperatures {
	pub cpu_model: String,
	cpu_vendor: String,
	config: SensorsConfig,
	/// Headlines first, in chip order; then the rest, then per core readings.
	sensors: Vec<Temperature>,
	ticks_since_scan: u32,
}

/// Where a reading goes on the card.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
	/// The main reading of a component (CPU, GPU, drive, network card).
	Headline,
	/// Everything else: a component's other readings, board, battery and
	/// memory sensors.
	More,
	/// One CPU core's reading.
	Core(Core),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Core {
	/// The core's `topology/core_id`.
	pub id: u32,
	/// `None` on CPUs with one kind of core.
	pub kind: Option<CoreKind>,
}

/// The core kinds of hybrid CPUs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CoreKind {
	Performance,
	Efficiency,
}

/// Something the user can install or enable for readings we can't get yet.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Unlock {
	/// AMD's k10temp reports the package (and on desktop parts each chiplet),
	/// never single cores; those are in the SMU's power metrics table, which
	/// the out of tree `ryzen_smu` module exposes.
	RyzenSmu,
}

impl Unlock {
	// TODO: Show this from the card's header in a tooltip or context menu
	// once we have those.
	pub fn hint(self) -> &'static str {
		match self {
			Self::RyzenSmu => {
				"Per-core temperatures need the ryzen_smu kernel module \
				 (github.com/amkillam/ryzen_smu)."
			}
		}
	}
}

/// One `tempN` channel.
pub struct Temperature {
	/// The chip's name, e.g. `GPU` or `NVMe 2`.
	pub chip: String,
	pub class: DeviceClass,
	/// The chip's driver, e.g. `k10temp`.
	pub driver: String,
	chip_key: PathBuf,
	pub channel: u32,
	/// From lm-sensors' configuration or the driver, e.g. `Tctl`,
	/// `Composite` or `edge`.
	pub label: Option<String>,
	/// What to call it: the chip's name, with the label where it has one, or
	/// the channel's number where the chip has several unlabelled readings.
	pub name: String,
	pub role: Role,
	/// The chip and channel of a reading this one possibly copies, e.g. an
	/// embedded controller relaying the CPU's temperature; see
	/// [`Temperatures::original`]. A mark only: copies stay listed, as
	/// readings can match by coincidence. Kept while the readings hold
	/// still, and only revised once they move.
	pub possible_copy_of: Option<(PathBuf, u32)>,
	input: PathBuf,
	runtime_status: Option<PathBuf>,

	/// °C; `None` if the last read failed.
	pub current: Option<f32>,
	/// The driver's high and critical thresholds, °C, where plausible.
	pub max: Option<f32>,
	pub crit: Option<f32>,
	/// °C per tick, `None` for failed reads.
	pub history: History<Option<f32>>,
}

impl Temperatures {
	pub fn new(cpu_info: &CpuInfo) -> Self {
		let mut temperatures = Self {
			cpu_model: cpu_info.model_name(0).unwrap_or("Unknown CPU").to_owned(),
			cpu_vendor: cpu_info.vendor_id(0).unwrap_or_default().to_owned(),
			config: SensorsConfig::read(),
			sensors: Vec::new(),
			ticks_since_scan: 0,
		};
		temperatures.scan(&HashSet::new());
		temperatures
	}

	/// `held` are devices not to read this tick (see
	/// [`super::gpu::Gpus::held_devices`]): their readings hold.
	pub fn sample(&mut self, held: &HashSet<PathBuf>) {
		self.ticks_since_scan += 1;
		if self.ticks_since_scan >= RESCAN_TICKS {
			self.ticks_since_scan = 0;
			self.scan(held);
		}

		for sensor in &mut self.sensors {
			if hwmon::suspended(sensor.runtime_status.as_deref()) {
				continue;
			}
			if held.contains(&sensor.chip_key) {
				sensor.history.push(sensor.current);
				continue;
			}
			sensor.current = read_celsius(&sensor.input);
			sensor.history.push(sensor.current);
		}
		self.find_copies();
	}

	/// Finds every reading. Chips that are `held` or suspended keep the
	/// readings they had: reading them would restart a GPU's autosuspend
	/// timer, or fail.
	fn scan(&mut self, held: &HashSet<PathBuf>) {
		let mut old = std::mem::take(&mut self.sensors);
		let chips = hwmon::chips();
		let core_kinds = hybrid_core_kinds();

		let mut headlines = Vec::new();
		let mut more = Vec::new();
		let mut cores = Vec::new();
		for chip in &chips {
			if held.contains(&chip.key) || hwmon::suspended(chip.runtime_status().as_deref()) {
				for reading in old.extract_if(.., |reading| reading.chip_key == chip.key) {
					match reading.role {
						Role::Headline => headlines.push(reading),
						Role::More => more.push(reading),
						Role::Core(_) => cores.push(reading),
					}
				}
				continue;
			}
			let mut readings: Vec<Temperature> = chip
				.channels("temp")
				.into_iter()
				.filter(|&channel| !self.config.ignores(&chip.driver, "temp", channel))
				.filter_map(|channel| self.read_channel(chip, channel))
				.collect();
			name_readings(chip, &mut readings);

			for reading in &mut readings {
				if chip.class == DeviceClass::Cpu
					&& let Some(id) = core_id(reading.label.as_deref())
				{
					reading.role = Role::Core(Core {
						id,
						kind: core_kinds
							.as_ref()
							.and_then(|kinds| kinds.get(&id).copied()),
					});
				}
			}
			if chip.class.is_component() {
				// The reading the driver gives limits for: they set them on the
				// one that matters (an NVMe drive's Composite, not its raw
				// sensors). Else the first: hwmon drivers put the main reading
				// in temp1 (Tctl, Package, edge, Composite).
				let headline = readings
					.iter()
					.position(|r| r.role == Role::More && (r.max.is_some() || r.crit.is_some()))
					.or_else(|| readings.iter().position(|r| r.role == Role::More));
				if let Some(index) = headline {
					readings[index].role = Role::Headline;
				}
			}

			for reading in readings {
				match reading.role {
					Role::Headline => headlines.push(reading),
					Role::More => more.push(reading),
					Role::Core(_) => cores.push(reading),
				}
			}
		}

		cores.sort_by_key(|reading| match reading.role {
			Role::Core(core) => (core.kind != Some(CoreKind::Performance), core.id),
			_ => (true, u32::MAX),
		});
		self.sensors = headlines;
		self.sensors.append(&mut more);
		self.sensors.append(&mut cores);
		hwmon::carry_state(
			&mut self.sensors,
			old,
			|sensor| (&sensor.chip_key, sensor.channel),
			|new, old| {
				new.history = old.history;
				new.possible_copy_of = old.possible_copy_of;
			},
		);
	}

	fn read_channel(&self, chip: &Chip, channel: u32) -> Option<Temperature> {
		let input = chip.attribute("temp", channel, "input");
		// Unpopulated channels fail to read (ENXIO), or read 0 or -128 °C.
		let current = read_celsius(&input).filter(|&celsius| celsius > 0.0)?;
		let threshold = |attribute: &str| {
			read_celsius(&chip.attribute("temp", channel, attribute))
				.filter(|celsius| PLAUSIBLE_CELSIUS.contains(celsius))
		};

		Some(Temperature {
			chip: chip.name.clone(),
			class: chip.class,
			driver: chip.driver.clone(),
			chip_key: chip.key.clone(),
			channel,
			label: chip.label(&self.config, "temp", channel),
			name: String::new(),
			role: Role::More,
			possible_copy_of: None,
			input,
			runtime_status: chip.runtime_status(),
			current: Some(current),
			max: threshold("max"),
			crit: threshold("crit"),
			history: History::new(),
		})
	}

	/// Marks board and thermal zone readings that possibly copy another.
	/// Only those are candidates: a component's own readings are its own,
	/// though two can coincide, e.g. an APU's CPU and GPU.
	///
	/// A reading can only copy one ranked above it by [`rank`], so of a set
	/// of copies the most telling one goes unmarked, and none mark each
	/// other.
	fn find_copies(&mut self) {
		for index in 0..self.sensors.len() {
			let sensor = &self.sensors[index];
			let candidate = sensor.role == Role::More
				&& matches!(sensor.class, DeviceClass::Board | DeviceClass::ThermalZone);
			if !candidate {
				continue;
			}

			let own_rank = rank(index, sensor);
			let mut above: Vec<usize> = (0..self.sensors.len())
				.filter(|&other| {
					!matches!(self.sensors[other].role, Role::Core(_))
						&& rank(other, &self.sensors[other]) < own_rank
				})
				.collect();
			above.sort_by_key(|&other| rank(other, &self.sensors[other]));

			let mut unclear = false;
			let mut original = None;
			for other in above {
				match hwmon::compare(
					sensor.history.iter().copied(),
					self.sensors[other].history.iter().copied(),
					&COPY,
				) {
					Match::Same => {
						original = Some(other);
						break;
					}
					Match::Unclear => unclear = true,
					Match::Different => {}
				}
			}
			// Readings holding still can't revise the verdict either way.
			if original.is_none() && unclear {
				continue;
			}
			self.sensors[index].possible_copy_of = original.map(|other| {
				let other = &self.sensors[other];
				(other.chip_key.clone(), other.channel)
			});
		}
	}

	/// The reading `sensor` possibly copies.
	pub fn original(&self, sensor: &Temperature) -> Option<&Temperature> {
		let (chip, channel) = sensor.possible_copy_of.as_ref()?;
		self.sensors
			.iter()
			.find(|other| other.chip_key == *chip && other.channel == *channel)
	}

	/// For the header: the CPU's model.
	pub fn cpu_model(&self) -> &str {
		&self.cpu_model
	}

	/// For the header: the driver the CPU's readings come from, e.g. `k10temp`
	/// or `coretemp`; `None` if no CPU sensor was found.
	pub fn cpu_driver(&self) -> Option<&str> {
		self.sensors
			.iter()
			.find(|sensor| sensor.class == DeviceClass::Cpu)
			.map(|sensor| sensor.driver.as_str())
	}

	/// Every reading: headlines, then the rest, then per core readings.
	pub fn all(&self) -> &[Temperature] {
		&self.sensors
	}

	pub fn headlines(&self) -> impl Iterator<Item = &Temperature> {
		self.sensors
			.iter()
			.filter(|sensor| sensor.role == Role::Headline)
	}

	/// The readings under "More sensors", some marked as possible copies;
	/// see [`Self::original`].
	pub fn more(&self) -> impl Iterator<Item = &Temperature> {
		self.sensors
			.iter()
			.filter(|sensor| sensor.role == Role::More)
	}

	/// Per core readings, performance cores first; empty where the driver
	/// has none (see [`Self::unlock`]).
	pub fn cores(&self) -> impl Iterator<Item = &Temperature> {
		self.sensors
			.iter()
			.filter(|sensor| matches!(sensor.role, Role::Core(_)))
	}

	/// The hottest current reading among `sensors`.
	pub fn hottest<'a>(sensors: impl Iterator<Item = &'a Temperature>) -> Option<&'a Temperature> {
		sensors
			.filter(|sensor| sensor.current.is_some())
			.max_by(|a, b| {
				a.current
					.partial_cmp(&b.current)
					.unwrap_or(std::cmp::Ordering::Equal)
			})
	}

	/// What would give readings this machine lacks, for the header.
	pub fn unlock(&self) -> Option<Unlock> {
		let amd = matches!(self.cpu_vendor.as_str(), "AuthenticAMD" | "HygonGenuine");
		if !amd || self.cores().next().is_some() {
			return None;
		}
		if std::path::Path::new("/sys/kernel/ryzen_smu_drv").exists() {
			// TODO: Read per core temperatures from ryzen_smu's `pm_table`.
			// Its layout differs per CPU generation (identified by
			// `pm_table_version`), so it needs a table of offsets.
			return None;
		}
		Some(Unlock::RyzenSmu)
	}
}

/// Names each of a chip's readings: the chip with the reading's label, or
/// its channel number where the chip has several readings without one.
fn name_readings(chip: &Chip, readings: &mut [Temperature]) {
	let several = readings.len() > 1;
	for reading in readings {
		reading.name = match &reading.label {
			Some(label) => format!("{} {label}", chip.name),
			None if several => format!("{} sensor {}", chip.name, reading.channel),
			None => chip.name.clone(),
		};
	}
}

/// The core a CPU reading is for, from coretemp's `Core <core_id>` labels.
fn core_id(label: Option<&str>) -> Option<u32> {
	label?.strip_prefix("Core ")?.trim().parse().ok()
}

/// On hybrid Intel CPUs, which `core_id`s are performance and which are
/// efficiency cores; `None` elsewhere. The kernel registers a PMU per core
/// type, each listing its logical CPUs.
fn hybrid_core_kinds() -> Option<std::collections::HashMap<u32, CoreKind>> {
	let mut kinds = std::collections::HashMap::new();
	for (pmu, kind) in [
		("cpu_core", CoreKind::Performance),
		("cpu_atom", CoreKind::Efficiency),
	] {
		let list = fs::read_to_string(format!("/sys/devices/{pmu}/cpus")).ok()?;
		for cpu in parse_cpu_list(list.trim()) {
			let core_id = hwmon::read_number(&PathBuf::from(format!(
				"/sys/devices/system/cpu/cpu{cpu}/topology/core_id"
			)));
			if let Some(core_id) = core_id {
				kinds.insert(core_id, kind);
			}
		}
	}
	Some(kinds)
}

/// The kernel's CPU list format, e.g. `0-7,16,18-19`.
fn parse_cpu_list(list: &str) -> Vec<u32> {
	list.split(',')
		.filter_map(|range| match range.split_once('-') {
			Some((start, end)) => Some(start.parse().ok()?..=end.parse().ok()?),
			None => {
				let cpu = range.parse().ok()?;
				Some(cpu..=cpu)
			}
		})
		.flatten()
		.collect()
}

fn read_celsius(path: &std::path::Path) -> Option<f32> {
	hwmon::read_number::<f32>(path).map(|milli| milli / 1000.0)
}

/// How telling a reading is, best first: headlines, a component's other
/// readings, labelled ones, then the rest; ties by position.
fn rank(index: usize, sensor: &Temperature) -> (u8, usize) {
	let tier = match sensor.role {
		Role::Headline => 0,
		_ if sensor.class.is_component() => 1,
		_ if sensor.label.is_some() => 2,
		_ => 3,
	};
	(tier, index)
}
