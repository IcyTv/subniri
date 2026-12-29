//! NVIDIA's proprietary driver, through NVML (`libnvidia-ml.so`, what
//! `nvidia-smi` uses). Its sysfs and fdinfo give almost nothing.
//!
//! The library is loaded at runtime, and only once an NVIDIA GPU is awake:
//! initialising NVML wakes runtime-suspended GPUs, as any query does.

use std::ffi::OsStr;

use nvml_wrapper::{
	Nvml,
	bitmasks::device::ThrottleReasons,
	enum_wrappers::device::{Clock, PerformanceState, TemperatureSensor},
};

use super::{EngineClass, MemoryUsage, Stats, Temperature};
use crate::system::throttle::{ClockState, ThrottleReason};

/// Where the library is: the loader's search path, then NixOS's driver
/// directory, which isn't on it for programs that don't set it up.
const LIBRARY_PATHS: [&str; 2] = [
	"libnvidia-ml.so.1",
	"/run/opengl-driver/lib/libnvidia-ml.so.1",
];

#[derive(Default)]
pub struct Nvidia {
	nvml: Option<Nvml>,
	tried: bool,
}

impl Nvidia {
	fn nvml(&mut self) -> Option<&Nvml> {
		if !self.tried {
			self.tried = true;
			self.nvml = load();
		}
		self.nvml.as_ref()
	}

	/// Fills `stats` for the GPU at PCI address `slot` (`0000:01:00.0`), and
	/// returns its highest clocks.
	pub fn sample(&mut self, slot: &str, stats: &mut Stats) -> MaxClocks {
		let Some(nvml) = self.nvml() else {
			return MaxClocks::default();
		};
		let device = match nvml.device_by_pci_bus_id(slot) {
			Ok(device) => device,
			Err(error) => {
				log::debug!("NVML has no device at {slot}: {error}");
				return MaxClocks::default();
			}
		};

		stats.power_watts = device
			.power_usage()
			.ok()
			.map(|milliwatts| milliwatts as f32 / 1000.0);
		stats.power_limit_watts = device
			.enforced_power_limit()
			.ok()
			.map(|milliwatts| milliwatts as f32 / 1000.0);
		stats.temperatures = device
			.temperature(TemperatureSensor::Gpu)
			.ok()
			.map(|celsius| Temperature {
				label: "GPU".to_owned(),
				celsius: celsius as f32,
			})
			.into_iter()
			.collect();
		stats.core_mhz = device
			.clock_info(Clock::Graphics)
			.ok()
			.map(|mhz| mhz as f32);
		stats.memory_mhz = device.clock_info(Clock::Memory).ok().map(|mhz| mhz as f32);
		stats.vram = device.memory_info().ok().map(|memory| MemoryUsage {
			used: memory.used,
			total: Some(memory.total),
		});

		if let Ok(reasons) = device.current_throttle_reasons() {
			stats.clock_state = clock_state(reasons);
		}

		stats.profile.get_or_insert_default().pstate =
			device.performance_state().ok().and_then(pstate);

		// NVML doesn't split 3D from compute: both are "GPU".
		if let Ok(utilization) = device.utilization_rates() {
			stats.busy = Some(percent(utilization.gpu));
			stats.memory_busy = Some(percent(utilization.memory));
			stats
				.engines
				.record(EngineClass::Graphics, percent(utilization.gpu));
		}
		if let Ok(encoder) = device.encoder_utilization() {
			stats
				.engines
				.record(EngineClass::VideoEncode, percent(encoder.utilization));
		}
		if let Ok(decoder) = device.decoder_utilization() {
			stats
				.engines
				.record(EngineClass::VideoDecode, percent(decoder.utilization));
		}

		let max = |clock| device.max_clock_info(clock).ok().map(|mhz| mhz as f32);
		MaxClocks {
			core_mhz: max(Clock::Graphics),
			memory_mhz: max(Clock::Memory),
		}
	}
}

/// A GPU's highest graphics and memory clocks, in MHz.
#[derive(Debug, Default)]
pub struct MaxClocks {
	pub core_mhz: Option<f32>,
	pub memory_mhz: Option<f32>,
}

/// NVML's reasons the clocks are below their maximum, those that hold the GPU
/// back: idling, application or user clocks, sync boost and the display's
/// clock are choices, not limits. HW slowdown on its own (the driver halving
/// the clock at a hardware signal) names no reason.
fn clock_state(reasons: ThrottleReasons) -> ClockState {
	if reasons
		.intersects(ThrottleReasons::SW_THERMAL_SLOWDOWN | ThrottleReasons::HW_THERMAL_SLOWDOWN)
	{
		ClockState::Throttled(Some(ThrottleReason::Thermal))
	} else if reasons
		.intersects(ThrottleReasons::SW_POWER_CAP | ThrottleReasons::HW_POWER_BRAKE_SLOWDOWN)
	{
		ClockState::Throttled(Some(ThrottleReason::Power))
	} else if reasons.contains(ThrottleReasons::HW_SLOWDOWN) {
		ClockState::Throttled(None)
	} else {
		ClockState::Boosting
	}
}

fn percent(value: u32) -> f32 {
	(value as f32 / 100.0).clamp(0.0, 1.0)
}

fn load() -> Option<Nvml> {
	for path in LIBRARY_PATHS {
		match Nvml::builder().lib_path(OsStr::new(path)).init() {
			Ok(nvml) => return Some(nvml),
			Err(error) => log::debug!("Loading NVML from {path} failed: {error}"),
		}
	}
	log::warn!("An NVIDIA GPU is present, but NVML could not be loaded");
	None
}

/// The P-state's number; `None` for `Unknown`.
fn pstate(state: PerformanceState) -> Option<u8> {
	Some(match state {
		PerformanceState::Zero => 0,
		PerformanceState::One => 1,
		PerformanceState::Two => 2,
		PerformanceState::Three => 3,
		PerformanceState::Four => 4,
		PerformanceState::Five => 5,
		PerformanceState::Six => 6,
		PerformanceState::Seven => 7,
		PerformanceState::Eight => 8,
		PerformanceState::Nine => 9,
		PerformanceState::Ten => 10,
		PerformanceState::Eleven => 11,
		PerformanceState::Twelve => 12,
		PerformanceState::Thirteen => 13,
		PerformanceState::Fourteen => 14,
		PerformanceState::Fifteen => 15,
		PerformanceState::Unknown => return None,
	})
}
