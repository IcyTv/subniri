//! Every fan and pump the hwmon drivers report, with what drives it and its
//! fan control duty.

use std::{collections::HashSet, path::PathBuf};

use super::{
	history::History,
	hwmon::{self, Chip, DeviceClass, Match, MatchRule, RESCAN_TICKS, SensorsConfig},
};

/// When two fans count as one reported twice; see [`hwmon::compare`].
const DUPLICATE: MatchRule = MatchRule {
	tolerance: 1.0,
	share: 0.9,
	samples: 30,
	distinct: 3,
};

pub struct Cooling {
	config: SensorsConfig,
	/// A laptop or tablet: its fans belong to the embedded controller.
	portable: bool,
	/// In chip order.
	fans: Vec<Fan>,
	ticks_since_scan: u32,
}

/// What a fan cools, from its label and the device it's on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FanKind {
	Cpu,
	Gpu,
	/// An AIO's or custom loop's pump.
	Pump,
	/// A case fan, or a motherboard header nothing says more about.
	Case,
	/// A laptop's fan, cooling everything.
	System,
}

/// How a fan's speed is set, from `pwmN_enable`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PwmMode {
	/// No control: always full speed.
	FullSpeed,
	/// A fixed duty, set by the user or a fan control program.
	Manual,
	/// The chip or firmware follows a curve.
	Automatic,
}

/// One `fanN` channel.
pub struct Fan {
	/// The chip's name, e.g. `GPU` or `nct6798`.
	pub chip: String,
	pub class: DeviceClass,
	pub driver: String,
	chip_key: PathBuf,
	pub channel: u32,
	/// From lm-sensors' configuration or the driver, e.g. `CPU_FAN` or
	/// `Pump`.
	pub label: Option<String>,
	/// The label, or the chip and channel, e.g. `nct6798 · fan 2`.
	pub name: String,
	pub kind: FanKind,

	input: PathBuf,
	/// `pwmN` and `pwmN_enable`, for the fan with the same number. Most
	/// drivers pair them so; a board may wire them otherwise.
	pwm: Option<PathBuf>,
	pwm_enable: Option<PathBuf>,
	runtime_status: Option<PathBuf>,

	/// Revolutions per minute; `Some(0)` when stopped, `None` if the last read
	/// failed.
	pub rpm: Option<u32>,
	/// The driver's limits, where it reports them.
	pub min: Option<u32>,
	pub max: Option<u32>,
	/// Fan control duty, `0.0..=1.0`.
	pub duty: Option<f32>,
	pub mode: Option<PwmMode>,
	/// RPM per tick, `None` for failed reads.
	pub history: History<Option<u32>>,

	/// Whether it has turned since launch.
	spun: bool,
	/// Why it is under "Show more" rather than in the list, if it is.
	pub extra: Option<Extra>,
}

/// Why a fan is under "Show more": likely not a fan of its own, but shown so
/// the user can judge, marked with the reason.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Extra {
	/// Its readings match another fan's while they change: probably the same
	/// fan reported twice, e.g. a single fan laptop reporting `fan1` and
	/// `fan2`. Holds that fan's chip and channel; see [`Cooling::original`].
	/// Kept for the session once found, so the fan doesn't flick between the
	/// list and "Show more" as the speeds drift.
	PossibleDuplicate(PathBuf, u32),
	/// Hasn't turned since launch where it should have, e.g. an unconnected
	/// header, or `acpi_fan` reading 0 beside a laptop's real fan.
	NeverTurned,
}

impl Fan {
	/// Stopped though it can turn: a GPU's or laptop's fan resting at idle
	/// ("zero RPM").
	pub fn stopped(&self) -> bool {
		self.rpm == Some(0)
	}
}

impl Cooling {
	pub fn new() -> Self {
		let mut cooling = Self {
			config: SensorsConfig::read(),
			portable: hwmon::is_portable(),
			fans: Vec::new(),
			ticks_since_scan: 0,
		};
		cooling.scan(&HashSet::new());
		cooling.sample_fans(&HashSet::new());
		cooling
	}

	/// `held` are devices not to read this tick (see
	/// [`super::gpu::Gpus::held_devices`]): their readings hold.
	pub fn sample(&mut self, held: &HashSet<PathBuf>) {
		self.ticks_since_scan += 1;
		if self.ticks_since_scan >= RESCAN_TICKS {
			self.ticks_since_scan = 0;
			self.scan(held);
		}
		self.sample_fans(held);
	}

	fn sample_fans(&mut self, held: &HashSet<PathBuf>) {
		for fan in &mut self.fans {
			if hwmon::suspended(fan.runtime_status.as_deref()) {
				continue;
			}
			if held.contains(&fan.chip_key) {
				fan.history.push(fan.rpm);
				continue;
			}
			fan.rpm = hwmon::read_number(&fan.input);
			fan.spun |= fan.rpm.is_some_and(|rpm| rpm > 0);
			fan.duty = fan
				.pwm
				.as_deref()
				.and_then(hwmon::read_number::<f32>)
				.map(|raw| (raw / 255.0).clamp(0.0, 1.0));
			fan.mode = fan
				.pwm_enable
				.as_deref()
				.and_then(hwmon::read_number::<u32>)
				.map(|mode| match mode {
					0 => PwmMode::FullSpeed,
					1 => PwmMode::Manual,
					_ => PwmMode::Automatic,
				});
			fan.history.push(fan.rpm);
		}
		self.find_extras();
	}

	/// Finds every fan. Chips that are `held` or suspended keep the fans
	/// they had: reading them would restart a GPU's autosuspend timer, or
	/// fail.
	fn scan(&mut self, held: &HashSet<PathBuf>) {
		let mut old = std::mem::take(&mut self.fans);
		for chip in hwmon::chips() {
			if held.contains(&chip.key) || hwmon::suspended(chip.runtime_status().as_deref()) {
				self.fans
					.extend(old.extract_if(.., |fan| fan.chip_key == chip.key));
				continue;
			}
			for channel in chip.channels("fan") {
				if self.config.ignores(&chip.driver, "fan", channel) {
					continue;
				}
				if let Some(fan) = self.read_channel(&chip, channel) {
					self.fans.push(fan);
				}
			}
		}
		hwmon::carry_state(
			&mut self.fans,
			old,
			|fan| (&fan.chip_key, fan.channel),
			|new, old| {
				new.history = old.history;
				new.spun = old.spun;
				new.extra = old.extra;
			},
		);
	}

	fn read_channel(&self, chip: &Chip, channel: u32) -> Option<Fan> {
		let input = chip.attribute("fan", channel, "input");
		// A stopped fan reads 0, so only a failed read rules one out.
		let rpm = hwmon::read_number::<u32>(&input)?;
		let label = chip.label(&self.config, "fan", channel);
		let limit = |attribute: &str| {
			hwmon::read_number::<u32>(&chip.attribute("fan", channel, attribute))
				.filter(|&rpm| rpm > 0)
		};
		let pwm = chip.dir.join(format!("pwm{channel}"));
		let pwm_enable = chip.dir.join(format!("pwm{channel}_enable"));

		Some(Fan {
			name: match &label {
				Some(label) => label.clone(),
				None => format!("{} · fan {channel}", chip.name),
			},
			kind: self.kind(chip, label.as_deref()),
			chip: chip.name.clone(),
			class: chip.class,
			driver: chip.driver.clone(),
			chip_key: chip.key.clone(),
			channel,
			label,
			input,
			pwm: pwm.exists().then_some(pwm),
			pwm_enable: pwm_enable.exists().then_some(pwm_enable),
			runtime_status: chip.runtime_status(),
			rpm: Some(rpm),
			min: limit("min"),
			max: limit("max"),
			duty: None,
			mode: None,
			history: History::new(),
			spun: false,
			extra: None,
		})
	}

	/// The label says best where a board or cooler driver gives one (`AIO
	/// Pump`, `CPU_OPT`, `Water Pump`), or lm-sensors' configuration names
	/// the header; otherwise the device it's on.
	fn kind(&self, chip: &Chip, label: Option<&str>) -> FanKind {
		if let Some(label) = label.map(str::to_lowercase) {
			let has = |words: &[&str]| words.iter().any(|word| label.contains(word));
			if has(&["pump", "aio", "water"]) {
				return FanKind::Pump;
			}
			if has(&["cpu"]) {
				return FanKind::Cpu;
			}
			if has(&["gpu", "vga"]) {
				return FanKind::Gpu;
			}
			if has(&["sys", "cha", "case", "chassis", "rear", "front", "top"]) {
				return FanKind::Case;
			}
		}
		match chip.class {
			DeviceClass::Gpu => FanKind::Gpu,
			DeviceClass::Board if self.portable => FanKind::System,
			// A Super I/O header or a cooler without labels. Super I/O chips
			// can't tell which header is the pump; lm-sensors' configuration
			// can, where the user or distribution set it up.
			_ => FanKind::Case,
		}
	}

	/// Finds the fans for "Show more": possible duplicates, and fans that
	/// haven't turned since launch where stopping isn't normal. GPU fans rest
	/// at idle. So do a laptop's, unless another of its board fans has
	/// turned, as then the one that never has is a stand-in.
	fn find_extras(&mut self) {
		// Release duplicates whose original is gone or no longer stands on
		// its own, so a fan is never hidden behind a fan that is itself
		// hidden.
		for index in 0..self.fans.len() {
			let Some(Extra::PossibleDuplicate(chip, channel)) = &self.fans[index].extra else {
				continue;
			};
			let stands = self.fans.iter().any(|other| {
				other.chip_key == *chip
					&& other.channel == *channel
					&& other.spun
					&& !matches!(other.extra, Some(Extra::PossibleDuplicate(..)))
			});
			if !stands {
				self.fans[index].extra = None;
			}
		}

		for index in 0..self.fans.len() {
			if matches!(self.fans[index].extra, Some(Extra::PossibleDuplicate(..))) {
				continue;
			}
			let fan = &self.fans[index];
			let original = self.fans[..index].iter().find(|other| {
				// A fan that never turned can't be the one this repeats.
				other.spun
					&& !matches!(other.extra, Some(Extra::PossibleDuplicate(..)))
					&& same_fan(&fan.history, &other.history)
			});
			self.fans[index].extra = original
				.map(|other| Extra::PossibleDuplicate(other.chip_key.clone(), other.channel));
		}

		let board_spun = self
			.fans
			.iter()
			.any(|fan| fan.class == DeviceClass::Board && fan.spun);
		for fan in &mut self.fans {
			if matches!(fan.extra, Some(Extra::PossibleDuplicate(..))) {
				continue;
			}
			// Not sticky: a fan that starts turning joins the list.
			let rests_at_idle = fan.kind == FanKind::Gpu
				|| (self.portable && fan.class == DeviceClass::Board && !board_spun);
			fan.extra = (!fan.spun && !rests_at_idle).then_some(Extra::NeverTurned);
		}
	}

	/// The fan `fan` possibly repeats.
	pub fn original(&self, fan: &Fan) -> Option<&Fan> {
		let Some(Extra::PossibleDuplicate(chip, channel)) = &fan.extra else {
			return None;
		};
		self.fans
			.iter()
			.find(|other| other.chip_key == *chip && other.channel == *channel)
	}

	/// Pumps in the list.
	pub fn pumps(&self) -> impl Iterator<Item = &Fan> {
		self.fans
			.iter()
			.filter(|fan| fan.extra.is_none() && fan.kind == FanKind::Pump)
	}

	/// Fans in the list, pumps excluded.
	pub fn fans(&self) -> impl Iterator<Item = &Fan> {
		self.fans
			.iter()
			.filter(|fan| fan.extra.is_none() && fan.kind != FanKind::Pump)
	}

	/// For "Show more", each with its [`Fan::extra`] reason to mark it by.
	pub fn more(&self) -> impl Iterator<Item = &Fan> {
		self.fans.iter().filter(|fan| fan.extra.is_some())
	}
}

/// Whether two fans' histories repeat each other while they turn. Ticks
/// where both are stopped say nothing (laptop fans rest at 0 for minutes,
/// beside channels like `acpi_fan` that always read 0), and both must move,
/// so a stopped fan never matches one that briefly spun. Aligned from the
/// newest tick, as a fan found at a rescan has a shorter history.
fn same_fan(a: &History<Option<u32>>, b: &History<Option<u32>>) -> bool {
	let (a, b): (Vec<_>, Vec<_>) = a
		.iter()
		.rev()
		.zip(b.iter().rev())
		.map(|(&a, &b)| match (a, b) {
			(Some(0), Some(0)) => (None, None),
			(a, b) => (a.map(|rpm| rpm as f32), b.map(|rpm| rpm as f32)),
		})
		.unzip();
	let same = |a: &[Option<f32>], b: &[Option<f32>]| {
		hwmon::compare(a.iter().copied(), b.iter().copied(), &DUPLICATE) == Match::Same
	};
	same(&a, &b) && same(&b, &a)
}

#[cfg(test)]
mod tests {
	use super::{History, same_fan};

	fn history(samples: impl IntoIterator<Item = u32>) -> History<Option<u32>> {
		let mut history = History::new();
		for rpm in samples {
			history.push(Some(rpm));
		}
		history
	}

	#[test]
	fn idle_fan_is_not_a_duplicate_of_a_dead_channel() {
		// Resting at 0 with a short spin-up, beside `acpi_fan` reading 0.
		let mut thinkpad = vec![0; 55];
		thinkpad.extend([1800, 2200, 2400, 2100, 1900]);
		let thinkpad = history(thinkpad);
		let acpi = history([0; 60]);
		assert!(!same_fan(&thinkpad, &acpi));
		assert!(!same_fan(&acpi, &thinkpad));
	}

	#[test]
	fn one_fan_reported_twice_is_a_duplicate() {
		let rpm: Vec<u32> = (0..60).map(|tick| 2000 + (tick % 7) * 50).collect();
		assert!(same_fan(&history(rpm.clone()), &history(rpm)));
	}

	#[test]
	fn aligns_histories_from_the_newest_tick() {
		let rpm: Vec<u32> = (0..60).map(|tick| 2000 + tick * 20).collect();
		let late = history(rpm[20..].iter().copied());
		assert!(same_fan(&late, &history(rpm)));
	}
}
