//! Discovery of the kernel's hardware monitoring chips under
//! `/sys/class/hwmon`, shared by the temperature and cooling cards: which
//! device each chip belongs to, what to call it, and the channels it has.
//!
//! Nothing here knows individual sensors by name. A chip's device class comes
//! from the bus and device it hangs off (PCI class codes, subsystems, I²C
//! addresses), with driver names only where the kernel gives nothing better.

use std::{
	collections::HashMap,
	fs,
	path::{Path, PathBuf},
};

/// Thresholds outside this range are placeholders, e.g. the 65261.85 °C some
/// NVMe drives report for sensors without a limit.
pub const PLAUSIBLE_CELSIUS: std::ops::RangeInclusive<f32> = 1.0..=150.0;

/// Ticks between rescans of `/sys/class/hwmon`, to pick up hotplugged
/// sensors such as a USB drive's or an AIO cooler's.
pub const RESCAN_TICKS: u32 = 60;

/// What the device behind a chip is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DeviceClass {
	Cpu,
	Gpu,
	/// NVMe and SATA drives.
	Storage,
	Wifi,
	Ethernet,
	/// DIMM temperature sensors.
	Memory,
	Battery,
	/// An ACPI (or device tree) thermal zone: a firmware-defined reading,
	/// often of the board or a copy of another sensor.
	ThermalZone,
	/// A platform device: a laptop's embedded controller or a desktop board's
	/// Super I/O chip, with the board temperatures and system fans.
	Board,
	/// Anything else, e.g. a USB-connected cooler.
	Other,
}

impl DeviceClass {
	/// A device the rest of the page shows a card for, whose main temperature
	/// is a headline rather than one of "more sensors".
	pub fn is_component(self) -> bool {
		matches!(
			self,
			Self::Cpu | Self::Gpu | Self::Storage | Self::Wifi | Self::Ethernet
		)
	}
}

/// One `/sys/class/hwmon/hwmonN` directory.
#[derive(Debug, Clone)]
pub struct Chip {
	pub dir: PathBuf,
	/// The driver's name for the chip, e.g. `k10temp` or `nct6798`.
	pub driver: String,
	pub class: DeviceClass,
	/// What to call it, e.g. `CPU`, `NVMe 2` or `DIMM 1`; numbered when
	/// several chips share a class.
	pub name: String,
	/// The device's own name where it reports one: a drive's model, a network
	/// interface's name.
	// TODO: Name other PCI devices from udev's hardware database, as
	// `gpu::hwdb_model` does for GPUs.
	pub model: Option<String>,
	/// The resolved device path, identifying the chip across rescans, which
	/// may renumber `hwmonN`.
	pub key: PathBuf,
	/// `device/power/runtime_status`, if the device has runtime power
	/// management: reading a suspended device's sensors would wake it, e.g. a
	/// discrete GPU, costing battery.
	runtime_status: Option<PathBuf>,
}

impl Chip {
	pub fn runtime_status(&self) -> Option<PathBuf> {
		self.runtime_status.clone()
	}

	/// The channel numbers present for `kind` (`temp` or `fan`), in order.
	/// Numbered from 1, sometimes with gaps, so the directory is listed rather
	/// than counted up.
	pub fn channels(&self, kind: &str) -> Vec<u32> {
		let mut channels: Vec<u32> = fs::read_dir(&self.dir)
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

	/// `<kind><channel>_<attribute>`, e.g. `temp1_input`.
	pub fn attribute(&self, kind: &str, channel: u32, attribute: &str) -> PathBuf {
		self.dir.join(format!("{kind}{channel}_{attribute}"))
	}

	/// The channel's label from lm-sensors' configuration, which knows a
	/// board's headers, else the driver's own.
	pub fn label(&self, config: &SensorsConfig, kind: &str, channel: u32) -> Option<String> {
		config.label(&self.driver, kind, channel).or_else(|| {
			fs::read_to_string(self.attribute(kind, channel, "label"))
				.ok()
				.map(|label| label.trim().to_owned())
				.filter(|label| !label.is_empty())
		})
	}
}

pub fn suspended(runtime_status: Option<&Path>) -> bool {
	runtime_status
		.and_then(|path| fs::read_to_string(path).ok())
		.is_some_and(|status| status.trim() == "suspended")
}

/// Every hwmon chip, in `hwmonN` order (driver probe order: stable within a
/// boot, not across boots). Chips that aren't batteries under
/// `power_supply` (chargers, USB-C ports) are left out.
pub fn chips() -> Vec<Chip> {
	let entries = match fs::read_dir("/sys/class/hwmon") {
		Ok(entries) => entries,
		Err(error) => {
			log::warn!("Failed to read /sys/class/hwmon: {error}");
			return Vec::new();
		}
	};

	let mut dirs: Vec<PathBuf> = entries.flatten().map(|entry| entry.path()).collect();
	// hwmon10 after hwmon9.
	dirs.sort_by_key(|dir| {
		dir.file_name()
			.and_then(|name| name.to_str()?.strip_prefix("hwmon")?.parse::<u32>().ok())
			.unwrap_or(u32::MAX)
	});

	let mut chips: Vec<Chip> = dirs.iter().filter_map(|dir| read_chip(dir)).collect();
	name_chips(&mut chips);
	chips
}

fn read_chip(dir: &Path) -> Option<Chip> {
	let driver = fs::read_to_string(dir.join("name")).ok()?.trim().to_owned();
	let device = fs::canonicalize(dir.join("device")).ok();
	let (class, model) = match &device {
		Some(device) => classify(&driver, device)?,
		None => (DeviceClass::Other, None),
	};
	let key = device
		.clone()
		.or_else(|| fs::canonicalize(dir).ok())
		.unwrap_or_else(|| dir.to_owned());
	let runtime_status = device
		.as_ref()
		.map(|device| device.join("power/runtime_status"))
		// "unsupported" for devices without runtime power management.
		.filter(|path| read_trimmed(path).is_some_and(|status| status != "unsupported"));

	Some(Chip {
		dir: dir.to_owned(),
		name: String::new(),
		driver,
		class,
		model,
		key,
		runtime_status,
	})
}

/// The device's class and model, from the subsystem it's on. `None` for
/// chips not worth showing at all.
fn classify(driver: &str, device: &Path) -> Option<(DeviceClass, Option<String>)> {
	let subsystem = fs::canonicalize(device.join("subsystem"))
		.ok()
		.and_then(|path| path.file_name()?.to_str().map(str::to_owned))
		.unwrap_or_default();

	let class = match subsystem.as_str() {
		"pci" => {
			// The PCI class code, `0xCCSSPP`: class, subclass, programming
			// interface.
			let code = read_trimmed(&device.join("class"))
				.and_then(|code| u32::from_str_radix(code.trim_start_matches("0x"), 16).ok())
				.unwrap_or_default();
			match (code >> 16, (code >> 8) & 0xff) {
				(0x03, _) => DeviceClass::Gpu,
				(0x01, _) => DeviceClass::Storage,
				(0x02, 0x80) | (0x0d, _) => DeviceClass::Wifi,
				(0x02, _) => DeviceClass::Ethernet,
				// k10temp and zenpower sit on a function of the CPU's data
				// fabric, which presents as a host bridge.
				(0x06, _) => DeviceClass::Cpu,
				_ => DeviceClass::Other,
			}
		}
		"nvme" => DeviceClass::Storage,
		// drivetemp, on the SCSI disk.
		"scsi" => DeviceClass::Storage,
		"ieee80211" => DeviceClass::Wifi,
		"net" if device.join("wireless").exists() => DeviceClass::Wifi,
		"net" => DeviceClass::Ethernet,
		"power_supply" => match read_trimmed(&device.join("type")).as_deref() {
			Some("Battery") => DeviceClass::Battery,
			_ => return None,
		},
		"thermal" => DeviceClass::ThermalZone,
		// DIMM thermal sensors answer at the SPD hub's (0x50–0x57) or the JC-42
		// sensor's (0x18–0x1f) address for their slot.
		"i2c" if dimm_slot(device).is_some() => DeviceClass::Memory,
		// The CPU drivers that aren't on PCI. Intel's coretemp is a platform
		// device like a board's embedded controller, so only its name tells
		// them apart.
		"platform" if matches!(driver, "coretemp" | "via_cputemp") => DeviceClass::Cpu,
		"platform" => DeviceClass::Board,
		_ => DeviceClass::Other,
	};

	let model = match class {
		// The NVMe controller (or SCSI disk) reports its model.
		DeviceClass::Storage => read_trimmed(&device.join("model"))
			.or_else(|| read_trimmed(&device.join("device/model"))),
		// The interface name, from the wireless phy or the PCI device.
		DeviceClass::Wifi | DeviceClass::Ethernet => ["net", "device/net"].iter().find_map(|net| {
			fs::read_dir(device.join(net))
				.ok()?
				.flatten()
				.next()
				.and_then(|entry| entry.file_name().into_string().ok())
		}),
		// The zone's type, e.g. `acpitz`, `x86_pkg_temp`.
		DeviceClass::ThermalZone => read_trimmed(&device.join("type")),
		DeviceClass::Battery => read_trimmed(&device.join("model_name")),
		_ => None,
	};
	Some((class, model))
}

/// The DIMM slot an I²C temperature sensor is for, from its address.
fn dimm_slot(device: &Path) -> Option<u32> {
	// I²C client devices are named `<bus>-<address in hex>`.
	let name = device.file_name()?.to_str()?;
	let address = u32::from_str_radix(name.split_once('-')?.1, 16).ok()?;
	match address {
		0x50..=0x57 | 0x18..=0x1f => Some(address & 0x7),
		_ => None,
	}
}

/// Gives each chip its display name: its class, numbered when several share
/// it, except DIMMs, which are named for their slot.
fn name_chips(chips: &mut [Chip]) {
	let mut counts: HashMap<DeviceClass, usize> = HashMap::new();
	for chip in chips.iter() {
		*counts.entry(chip.class).or_default() += 1;
	}

	let mut seen: HashMap<DeviceClass, usize> = HashMap::new();
	for chip in chips.iter_mut() {
		let ordinal = {
			let seen = seen.entry(chip.class).or_default();
			*seen += 1;
			*seen
		};
		let base = match chip.class {
			DeviceClass::Cpu => "CPU".to_owned(),
			DeviceClass::Gpu => "GPU".to_owned(),
			DeviceClass::Storage if chip.driver == "nvme" => "NVMe".to_owned(),
			DeviceClass::Storage => "Disk".to_owned(),
			DeviceClass::Wifi => "Wi-Fi".to_owned(),
			DeviceClass::Ethernet => "Ethernet".to_owned(),
			DeviceClass::Battery => "Battery".to_owned(),
			DeviceClass::ThermalZone => "Thermal zone".to_owned(),
			DeviceClass::Memory => {
				let slot = fs::canonicalize(chip.dir.join("device"))
					.ok()
					.and_then(|device| dimm_slot(&device));
				chip.name = match slot {
					Some(slot) => format!("DIMM {slot}"),
					None => format!("DIMM {ordinal}"),
				};
				continue;
			}
			// Board chips and others have nothing better than their driver,
			// e.g. `thinkpad` or `nct6798`.
			DeviceClass::Board | DeviceClass::Other => {
				chip.name = chip.driver.clone();
				continue;
			}
		};
		chip.name = if counts[&chip.class] > 1 {
			format!("{base} {ordinal}")
		} else {
			base
		};
	}
}

/// Whether this is a laptop (or tablet), from the SMBIOS chassis type: its
/// fans are the embedded controller's, which stop at idle.
pub fn is_portable() -> bool {
	// Portable, Laptop, Notebook, Hand Held, Sub Notebook, Tablet,
	// Convertible, Detachable.
	read_trimmed(Path::new("/sys/class/dmi/id/chassis_type"))
		.and_then(|kind| kind.parse::<u32>().ok())
		.is_some_and(|kind| matches!(kind, 8 | 9 | 10 | 11 | 14 | 30 | 31 | 32))
}

/// Labels and ignored channels from lm-sensors' configuration
/// (`/etc/sensors3.conf`, `/etc/sensors.d/*`): where users and distributions
/// name a board's headers (`label fan2 "AIO_PUMP"`), which a Super I/O chip's
/// driver can't know.
#[derive(Debug, Default)]
pub struct SensorsConfig {
	/// Per chip name pattern, e.g. `nct6798` or `*`: the channel (`fan2`) and
	/// its label.
	labels: Vec<(String, String, String)>,
	ignored: Vec<(String, String)>,
}

impl SensorsConfig {
	pub fn read() -> Self {
		let mut paths = vec![PathBuf::from("/etc/sensors3.conf")];
		if let Ok(entries) = fs::read_dir("/etc/sensors.d") {
			let mut extra: Vec<PathBuf> = entries.flatten().map(|entry| entry.path()).collect();
			extra.sort();
			paths.extend(extra);
		}

		let mut config = Self::default();
		for path in paths {
			if let Ok(text) = fs::read_to_string(&path) {
				config.parse(&text);
			}
		}
		config
	}

	/// The subset of the format that names channels: `chip` statements
	/// scoping the `label` and `ignore` statements after them. Bus and
	/// address parts of chip names are not matched; two identical chips on
	/// one board are rare.
	fn parse(&mut self, text: &str) {
		let mut chips: Vec<String> = Vec::new();
		for line in text.lines() {
			let line = line.split('#').next().unwrap_or_default().trim();
			let mut words = split_words(line).into_iter();
			match words.next().as_deref() {
				Some("chip") => {
					chips = words
						// `nct6798-isa-0290` → `nct6798`; hwmon names have no `-`.
						.map(|name| name.split('-').next().unwrap_or_default().to_owned())
						.collect();
				}
				Some("label") => {
					if let (Some(channel), Some(label)) = (words.next(), words.next()) {
						for chip in &chips {
							self.labels
								.push((chip.clone(), channel.clone(), label.clone()));
						}
					}
				}
				Some("ignore") => {
					if let Some(channel) = words.next() {
						for chip in &chips {
							self.ignored.push((chip.clone(), channel.clone()));
						}
					}
				}
				_ => {}
			}
		}
	}

	fn label(&self, driver: &str, kind: &str, channel: u32) -> Option<String> {
		let name = format!("{kind}{channel}");
		// Later statements override earlier ones.
		self.labels
			.iter()
			.rev()
			.find(|(chip, channel, _)| chip_matches(chip, driver) && *channel == name)
			.map(|(_, _, label)| label.clone())
	}

	/// Whether the configuration hides the channel, e.g. an unconnected
	/// header that reads garbage.
	pub fn ignores(&self, driver: &str, kind: &str, channel: u32) -> bool {
		let name = format!("{kind}{channel}");
		self.ignored
			.iter()
			.any(|(chip, channel)| chip_matches(chip, driver) && *channel == name)
	}
}

/// lm-sensors chip name prefixes: exact, or `*` for any.
fn chip_matches(pattern: &str, driver: &str) -> bool {
	pattern == "*" || pattern == driver
}

/// Splits on whitespace, keeping double quoted strings whole.
fn split_words(line: &str) -> Vec<String> {
	let mut words = Vec::new();
	let mut rest = line.trim_start();
	while !rest.is_empty() {
		if let Some(quoted) = rest.strip_prefix('"') {
			let end = quoted.find('"').unwrap_or(quoted.len());
			words.push(quoted[..end].to_owned());
			rest = quoted.get(end + 1..).unwrap_or_default();
		} else {
			let end = rest.find(char::is_whitespace).unwrap_or(rest.len());
			words.push(rest[..end].to_owned());
			rest = &rest[end..];
		}
		rest = rest.trim_start();
	}
	words
}

/// How two readings compare over a window: whether one is probably the
/// other reported twice.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Match {
	/// Equal on nearly every tick while the value moved.
	Same,
	Different,
	/// Too few ticks, or the value barely moved: readings that hold still
	/// match by coincidence (two sensors at an idle 51 °C, two stopped fans),
	/// so they say nothing either way.
	Unclear,
}

/// What [`compare`] counts as the same reading.
pub struct MatchRule {
	/// Readings this close count as equal; also the step in which a reading
	/// must take [`Self::distinct`] values to have moved.
	pub tolerance: f32,
	/// The share of ticks that must be equal. Not all: the two are read a
	/// moment apart, and the source may update in between.
	pub share: f32,
	/// Ticks where both read, at least.
	pub samples: usize,
	/// Different values `a` must take, in steps of [`Self::tolerance`].
	pub distinct: usize,
}

/// Whether `a` repeats `b` over their histories; see [`Match`].
pub fn compare(
	a: impl Iterator<Item = Option<f32>>, b: impl Iterator<Item = Option<f32>>, rule: &MatchRule,
) -> Match {
	let pairs: Vec<(f32, f32)> = a.zip(b).filter_map(|(a, b)| Some((a?, b?))).collect();
	if pairs.len() < rule.samples {
		return Match::Unclear;
	}
	let mut steps: Vec<i64> = pairs
		.iter()
		.map(|&(a, _)| (a / rule.tolerance).round() as i64)
		.collect();
	steps.sort_unstable();
	steps.dedup();
	if steps.len() < rule.distinct {
		return Match::Unclear;
	}
	let equal = pairs
		.iter()
		.filter(|&&(a, b)| (a - b).abs() <= rule.tolerance)
		.count();
	if equal as f32 >= pairs.len() as f32 * rule.share {
		Match::Same
	} else {
		Match::Different
	}
}

/// Hands each channel's state in `old` (its history, and whatever else
/// builds up over time) to the channel in `new` with the same chip and
/// number, for a rescan.
pub fn carry_state<T>(
	new: &mut [T], old: Vec<T>, key: impl Fn(&T) -> (&Path, u32), transfer: impl Fn(&mut T, T),
) {
	for old in old {
		let (chip, channel) = key(&old);
		let (chip, channel) = (chip.to_owned(), channel);
		if let Some(new) = new.iter_mut().find(|new| key(new) == (&*chip, channel)) {
			transfer(new, old);
		}
	}
}

pub fn read_number<T: std::str::FromStr>(path: &Path) -> Option<T> {
	read_trimmed(path)?.parse().ok()
}

pub fn read_trimmed(path: &Path) -> Option<String> {
	Some(fs::read_to_string(path).ok()?.trim().to_owned())
}
