//! Power: the whole system's draw, the CPU package's, and the battery.
//!
//! What can be read without root:
//! - The system's draw: the battery's discharge rate while on battery; on
//!   AC an AMD APU's firmware estimate (`gpu_metrics` 3.0, see
//!   [`estimate_covers`] and `gpu::unwrap_system_power` for its limits);
//!   else the sum of the CPU package and the discrete GPUs, a lower bound.
//!   Laptops don't measure what the adapter delivers, desktops what the
//!   power supply does (a few PSUs report it over USB; not read here).
//! - The CPU package: RAPL's `package-0` energy counter where it is readable
//!   (root-only since the PLATYPUS fix unless a udev rule opens it), else an
//!   AMD APU's socket power. Its limit: RAPL's long-term limit (PL1) or the
//!   APU's STAPM limit, where either is set.
//! - The battery: `/sys/class/power_supply`, the system's own batteries (not
//!   a mouse's or a headset's).

use std::{
	collections::VecDeque,
	fs,
	io::ErrorKind,
	path::{Path, PathBuf},
	time::{Duration, Instant},
};

use super::{
	gpu::Gpus,
	history::History,
	hwmon::{read_number, read_trimmed},
	throttle::SATURATED,
};

/// One tick of [`Power`], in watts.
#[derive(Debug, Clone, Copy, Default)]
pub struct Sample {
	pub package: Option<f32>,
}

/// Where [`Power::system_watts`] came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SystemSource {
	/// The battery's discharge rate: measured.
	Battery,
	/// An APU's firmware estimate.
	Estimate,
	/// The CPU package plus any discrete GPUs (`gpus`): less than the
	/// system's whole draw, which also feeds drives, memory, fans, the
	/// display and the power supply's losses.
	Components { gpus: bool },
}

/// A discrete GPU drawing more than this, by its own driver, should show in
/// the APU firmware's tracking if its estimate covers it.
const UNTRACKED_DGPU_WATTS: f32 = 5.0;

/// Which of [`Power`]'s readings may be 65.5 W (or a multiple) low: from an
/// APU's 16-bit fields that may have wrapped with nothing to tell by (see
/// `gpu::WrapDoubts`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Doubts {
	pub system: bool,
	pub package: bool,
	pub limit: bool,
	/// The limit's wraps were guessed from a stretch under load (see
	/// [`LimitGuess`]) rather than left as read.
	pub limit_guessed: bool,
}

pub struct Power {
	pub system_watts: Option<(f32, SystemSource)>,
	pub package_watts: Option<f32>,
	pub package_limit_watts: Option<f32>,
	pub doubts: Doubts,
	limit_guess: LimitGuess,
	pub battery: Option<Battery>,
	pub history: History<Sample>,
	/// RAPL's `package-0` domain while its energy counter can be read.
	rapl: Option<PathBuf>,
	prev_rapl: Option<(Instant, u64)>,
}

impl Power {
	pub fn new() -> Self {
		Self {
			system_watts: None,
			package_watts: None,
			package_limit_watts: None,
			doubts: Doubts::default(),
			limit_guess: LimitGuess::default(),
			battery: Battery::read(),
			history: History::new(),
			rapl: rapl_package(),
			prev_rapl: None,
		}
	}

	/// Takes one sample; call after the GPUs, whose APU reports the package.
	/// `cpu_busy` is the CPU's busy share over the tick.
	pub fn sample(&mut self, gpus: &Gpus, cpu_busy: f32) {
		self.battery = Battery::read();
		let apu = gpus
			.all()
			.iter()
			.find(|gpu| gpu.integrated && !gpu.stats.suspended);
		let apu_doubts = apu
			.map(|gpu| gpu.stats.power_wrap_doubts)
			.unwrap_or_default();

		let rapl = self.read_rapl();
		self.package_watts = rapl.or_else(|| apu.and_then(|gpu| gpu.stats.package_power_watts));
		let apu_busy = apu
			.and_then(|gpu| gpu.stats.overall_busy())
			.unwrap_or(0.0)
			.max(cpu_busy);
		self.package_limit_watts =
			apu.and_then(|gpu| gpu.stats.package_power_limit_watts)
				.map(|limit| match apu_doubts.limit {
					true => self.limit_guess.update(limit, self.package_watts, apu_busy),
					false => limit,
				});
		self.doubts = Doubts {
			system: false,
			package: rapl.is_none() && apu_doubts.socket,
			limit: apu_doubts.limit,
			limit_guessed: apu_doubts.limit && self.limit_guess.guessed,
		};

		let discharging = self
			.battery
			.as_ref()
			.filter(|battery| battery.status == BatteryStatus::Discharging)
			.and_then(|battery| battery.watts);
		// A suspended discrete GPU reads nothing, and draws next to nothing.
		let discrete: Vec<f32> = gpus
			.all()
			.iter()
			.filter(|gpu| !gpu.integrated)
			.map(|gpu| gpu.stats.power_watts.unwrap_or(0.0))
			.collect();
		let estimate = apu
			.filter(|gpu| estimate_covers(gpu.stats.tracked_dgpu_power_watts, &discrete))
			.and_then(|gpu| gpu.stats.system_power_watts);
		let components = self.package_watts.map(|package| {
			(
				package + discrete.iter().sum::<f32>(),
				SystemSource::Components {
					gpus: !discrete.is_empty(),
				},
			)
		});
		self.system_watts = match (discharging, estimate) {
			(Some(watts), _) => Some((watts, SystemSource::Battery)),
			(None, Some(watts)) => Some((watts, SystemSource::Estimate)),
			(None, None) => components,
		};
		self.doubts.system = match self.system_watts {
			Some((_, SystemSource::Estimate)) => apu_doubts.system,
			Some((_, SystemSource::Components { .. })) => self.doubts.package,
			_ => false,
		};

		self.history.push(Sample {
			package: self.package_watts,
		});
	}

	fn read_rapl(&mut self) -> Option<f32> {
		let domain = self.rapl.as_ref()?;
		let energy = match fs::read_to_string(domain.join("energy_uj")) {
			Ok(energy) => energy.trim().parse::<u64>().ok()?,
			Err(error) => {
				if error.kind() == ErrorKind::PermissionDenied {
					// Root-only: don't try again every tick.
					self.rapl = None;
				}
				return None;
			}
		};
		let range = read_number::<u64>(&domain.join("max_energy_range_uj"));
		let now = Instant::now();
		let watts = self.prev_rapl.and_then(|(then, prev)| {
			let delta = match energy.checked_sub(prev) {
				Some(delta) => delta,
				// The counter wrapped.
				None => range? - prev + energy,
			};
			let secs = (now - then).as_secs_f64();
			(secs > 0.0).then(|| (delta as f64 / 1e6 / secs) as f32)
		});
		self.prev_rapl = Some((now, energy));
		watts
	}
}

/// Busy ticks in a row before [`LimitGuess`] trusts the socket's power to
/// have settled at its limit.
const LOADED_TICKS: usize = 10;
const WRAP: f32 = 65.536;

/// A guess at how often an APU's STAPM limit wrapped, the 16-bit field that
/// reads 54.5 W for Strix Halo's 120 W (see `gpu::ApuPower::limit`). Under
/// sustained high load the socket settles at its power limit, so after
/// [`LOADED_TICKS`] busy ticks in a row the limit is taken to be the
/// candidate (the value read plus whole wraps) nearest the socket's mean
/// power over them. The guess holds until the value read changes (a power
/// profile switch), which starts over at no wraps.
///
/// Shortcomings: it is an educated guess, and still shown as one.
/// - Before the first loaded stretch the limit stays as read.
/// - A load that is thermally held, or bound by something else, sits below
///   the limit; with the true limit a wrap above the value read, a socket
///   held at less than half a wrap above it keeps the guess a wrap low.
/// - A wrap too many needs the socket to average over half a wrap (33 W)
///   above the true limit for the whole stretch, past what any fast limit
///   allows for long; not ruled out, though.
#[derive(Debug, Default)]
struct LimitGuess {
	raw: Option<f32>,
	wraps: u32,
	guessed: bool,
	loaded: VecDeque<f32>,
}

impl LimitGuess {
	/// The limit for one tick: `raw` as read, the socket's power then, and
	/// the APU's busy share (CPU or graphics, the busier).
	fn update(&mut self, raw: f32, socket: Option<f32>, busy: f32) -> f32 {
		if self.raw != Some(raw) {
			*self = Self {
				raw: Some(raw),
				..Self::default()
			};
		}
		match socket.filter(|_| busy >= SATURATED) {
			Some(socket) => {
				self.loaded.push_back(socket);
				if self.loaded.len() > LOADED_TICKS {
					self.loaded.pop_front();
				}
				if self.loaded.len() == LOADED_TICKS {
					let mean = self.loaded.iter().sum::<f32>() / LOADED_TICKS as f32;
					self.wraps = ((mean - raw) / WRAP).round().max(0.0) as u32;
					self.guessed = true;
				}
			}
			None => self.loaded.clear(),
		}
		raw + self.wraps as f32 * WRAP
	}
}

/// Whether the APU firmware's system estimate covers the discrete GPUs, whose
/// own drivers report `discrete` watts: it tracks the discrete GPU's power
/// (`tracked`, AMD SmartShift laptops), or none draws noticeably. A discrete
/// GPU busy while the firmware tracks nothing (a desktop APU with a graphics
/// card, a laptop without SmartShift) is presumably outside the estimate,
/// which would then leave out the largest consumer; the components' sum is
/// shown instead.
///
/// Shortcoming: untested on any system with a discrete GPU. That the
/// estimate includes what the firmware tracks is inferred from the fields,
/// not documented (see `gpu::unwrap_system_power`). An idle discrete GPU
/// can't tell either way, so the estimate is kept until one draws more than
/// [`UNTRACKED_DGPU_WATTS`]; the header may switch sources when it does.
fn estimate_covers(tracked: Option<f32>, discrete: &[f32]) -> bool {
	let drawn: f32 = discrete.iter().sum();
	drawn <= UNTRACKED_DGPU_WATTS || tracked.is_some_and(|tracked| tracked > 0.0)
}

/// RAPL's `package-0` domain, if its energy counter can be read.
fn rapl_package() -> Option<PathBuf> {
	let domain = fs::read_dir("/sys/class/powercap")
		.ok()?
		.flatten()
		.map(|entry| entry.path())
		.find(|path| read_trimmed(&path.join("name")).as_deref() == Some("package-0"))?;
	fs::read_to_string(domain.join("energy_uj"))
		.is_ok()
		.then_some(domain)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BatteryStatus {
	Charging,
	Discharging,
	/// On AC but held, usually at a charge limit.
	NotCharging,
	Full,
	Unknown,
}

impl BatteryStatus {
	fn parse(status: &str) -> Self {
		match status {
			"Charging" => Self::Charging,
			"Discharging" => Self::Discharging,
			"Not charging" => Self::NotCharging,
			"Full" => Self::Full,
			_ => Self::Unknown,
		}
	}

	pub fn label(self) -> &'static str {
		match self {
			Self::Charging => "charging",
			Self::Discharging => "discharging",
			Self::NotCharging => "not charging",
			Self::Full => "full",
			Self::Unknown => "unknown",
		}
	}
}

/// The system's batteries, summed where there are several (some ThinkPads
/// have two).
#[derive(Debug, Clone, PartialEq)]
pub struct Battery {
	/// `0.0..=1.0`, from the energy, else the driver's own percentage.
	pub charge: f32,
	pub status: BatteryStatus,
	/// The rate it charges or discharges at.
	pub watts: Option<f32>,
	pub energy_wh: Option<f32>,
	pub full_wh: Option<f32>,
	pub design_wh: Option<f32>,
	/// `None` where the firmware reports none (or 0).
	pub cycles: Option<u32>,
}

impl Battery {
	fn read() -> Option<Self> {
		let batteries: Vec<Self> = fs::read_dir("/sys/class/power_supply")
			.ok()?
			.flatten()
			.filter_map(|entry| Self::read_one(&entry.path()))
			.collect();
		Self::combine(batteries)
	}

	fn read_one(dir: &Path) -> Option<Self> {
		if read_trimmed(&dir.join("type")).as_deref() != Some("Battery")
			|| read_trimmed(&dir.join("scope")).as_deref() == Some("Device")
			|| read_number::<u8>(&dir.join("present")) == Some(0)
		{
			return None;
		}
		let micro = |file: &str| read_number::<f64>(&dir.join(file)).map(|value| value / 1e6);
		// Some report charge (µAh) rather than energy (µWh): the design
		// voltage turns one into the other.
		let volts = micro("voltage_min_design").or_else(|| micro("voltage_now"));
		let wh = |kind: &str| {
			micro(&format!("energy_{kind}"))
				.or_else(|| Some(micro(&format!("charge_{kind}"))? * volts?))
				.filter(|wh| *wh > 0.0)
				.map(|wh| wh as f32)
		};
		let energy_wh = wh("now");
		let full_wh = wh("full");
		let charge = match (energy_wh, full_wh) {
			(Some(now), Some(full)) => now / full,
			_ => read_number::<f32>(&dir.join("capacity"))? / 100.0,
		};
		let watts = micro("power_now")
			.or_else(|| Some(micro("current_now")? * micro("voltage_now")?))
			.map(|watts| watts.abs() as f32);
		Some(Self {
			charge: charge.clamp(0.0, 1.0),
			status: BatteryStatus::parse(&read_trimmed(&dir.join("status")).unwrap_or_default()),
			watts,
			energy_wh,
			full_wh,
			design_wh: wh("full_design"),
			cycles: read_number(&dir.join("cycle_count")).filter(|cycles| *cycles > 0),
		})
	}

	/// One battery as is; several summed, discharging if any is.
	fn combine(mut batteries: Vec<Self>) -> Option<Self> {
		if batteries.len() <= 1 {
			return batteries.pop();
		}
		let sum = |get: fn(&Self) -> Option<f32>| -> Option<f32> {
			batteries.iter().map(get).sum::<Option<f32>>()
		};
		let energy_wh = sum(|b| b.energy_wh);
		let full_wh = sum(|b| b.full_wh);
		let charge = match (energy_wh, full_wh) {
			(Some(now), Some(full)) => now / full,
			_ => batteries.iter().map(|b| b.charge).sum::<f32>() / batteries.len() as f32,
		};
		let status = [
			BatteryStatus::Discharging,
			BatteryStatus::Charging,
			BatteryStatus::NotCharging,
			BatteryStatus::Full,
		]
		.into_iter()
		.find(|status| batteries.iter().any(|b| b.status == *status))
		.unwrap_or(BatteryStatus::Unknown);
		Some(Self {
			charge: charge.clamp(0.0, 1.0),
			status,
			watts: batteries
				.iter()
				.filter_map(|b| b.watts)
				.reduce(|a, b| a + b),
			energy_wh,
			full_wh,
			design_wh: sum(|b| b.design_wh),
			cycles: batteries.iter().filter_map(|b| b.cycles).max(),
		})
	}

	/// Until empty while discharging, until full while charging.
	pub fn time_left(&self) -> Option<Duration> {
		let watts = self.watts.filter(|watts| *watts > 0.1)?;
		let wh = match self.status {
			BatteryStatus::Discharging => self.energy_wh?,
			BatteryStatus::Charging => self.full_wh? - self.energy_wh?,
			_ => return None,
		};
		Some(Duration::from_secs_f32((wh / watts * 3600.0).max(0.0)))
	}

	/// Full capacity as a share of the design capacity.
	pub fn health(&self) -> Option<f32> {
		Some(self.full_wh? / self.design_wh?)
	}
}

#[cfg(test)]
mod tests {
	use std::{fs, time::Duration};

	use super::{Battery, BatteryStatus, LimitGuess, estimate_covers};

	#[test]
	fn guesses_wrapped_limits_under_load() {
		// Strix Halo's 120 W reads 54.464 W.
		let mut guess = LimitGuess::default();
		assert_eq!(guess.update(54.464, Some(10.0), 0.1), 54.464);
		for _ in 0..9 {
			assert_eq!(guess.update(54.464, Some(118.0), 1.0), 54.464);
		}
		assert!((guess.update(54.464, Some(118.0), 1.0) - 120.0).abs() < 0.001);
		// It holds when the load ends.
		assert!((guess.update(54.464, Some(10.0), 0.1) - 120.0).abs() < 0.001);
		assert!(guess.guessed);

		// A 15 W chip boosting to 30 W stays at 15 W.
		let mut guess = LimitGuess::default();
		for _ in 0..10 {
			guess.update(15.0, Some(30.0), 1.0);
		}
		assert_eq!(guess.update(15.0, Some(30.0), 1.0), 15.0);

		// A new value read starts over.
		assert_eq!(guess.update(25.0, Some(30.0), 0.0), 25.0);
		assert!(!guess.guessed);
	}

	#[test]
	fn trusts_the_estimate_only_with_the_discrete_gpu_in_it() {
		// No discrete GPU, or an idle one.
		assert!(estimate_covers(Some(0.0), &[]));
		assert!(estimate_covers(Some(0.0), &[2.0]));
		// One at work that the firmware tracks, or doesn't.
		assert!(estimate_covers(Some(78.0), &[80.0]));
		assert!(!estimate_covers(Some(0.0), &[80.0]));
		assert!(!estimate_covers(None, &[80.0]));
	}

	#[test]
	fn reads_batteries() {
		let root = std::env::temp_dir().join(format!("subniri-battery-{}", std::process::id()));
		let write = |name: &str, files: &[(&str, &str)]| {
			let dir = root.join(name);
			fs::create_dir_all(&dir).unwrap();
			for (file, value) in files {
				fs::write(dir.join(file), format!("{value}\n")).unwrap();
			}
			dir
		};
		// Energy in µWh.
		let energy = write(
			"BAT0",
			&[
				("type", "Battery"),
				("status", "Discharging"),
				("energy_now", "57000000"),
				("energy_full", "75000000"),
				("energy_full_design", "80000000"),
				("power_now", "14250000"),
				("cycle_count", "312"),
			],
		);
		// Charge in µAh at 10 V, power from current and voltage.
		let charge = write(
			"BAT1",
			&[
				("type", "Battery"),
				("status", "Charging"),
				("charge_now", "2000000"),
				("charge_full", "4000000"),
				("voltage_min_design", "10000000"),
				("voltage_now", "12000000"),
				("current_now", "1000000"),
				("cycle_count", "0"),
			],
		);
		let mouse = write(
			"hidpp_battery_0",
			&[("type", "Battery"), ("scope", "Device")],
		);

		let first = Battery::read_one(&energy).unwrap();
		assert_eq!(first.charge, 0.76);
		assert_eq!(first.watts, Some(14.25));
		assert_eq!(first.health(), Some(0.9375));
		assert_eq!(first.time_left(), Some(Duration::from_secs(4 * 3600)));

		let second = Battery::read_one(&charge).unwrap();
		assert_eq!(second.full_wh, Some(40.0));
		assert_eq!(second.watts, Some(12.0));
		assert_eq!(second.cycles, None);
		assert_eq!(second.time_left(), Some(Duration::from_secs(6000)));
		assert!(Battery::read_one(&mouse).is_none());

		let both = Battery::combine(vec![first, second]).unwrap();
		assert_eq!(both.status, BatteryStatus::Discharging);
		assert_eq!(both.full_wh, Some(115.0));
		assert_eq!(both.cycles, Some(312));
		fs::remove_dir_all(&root).unwrap();
	}
}
