//! Data collection for the performance page: CPU, memory, disks, network,
//! temperatures, fans and GPUs, each sampled once per tick with its history.
//!
//! Nothing here draws anything. One [`System`] is sampled per tick, and every
//! card reads from it, so readings several cards show (clocks, power) are
//! read once.

use std::time::Instant;

use iced::Task;
use procfs::{CpuInfo, Current, Meminfo};

use self::{
	cooling::Cooling, cpu::Cpu, disk::Disk, gpu::Gpus, memory::Memory, network::Networks,
	power::Power, temperatures::Temperatures, throttle::LastThrottle,
};

pub mod cooling;
pub mod core_type;
pub mod cpu;
pub mod disk;
// Collected each tick; the GPU, clocks and power cards that show it are
// still to come.
#[allow(dead_code)]
pub mod gpu;
pub mod history;
pub mod host;
pub mod hwmon;
pub mod memory;
pub mod network;
pub mod power;
pub mod temperatures;
pub mod throttle;

/// What async collectors (NetworkManager's D-Bus queries) report back.
#[derive(Debug, Clone)]
pub enum Message {
	Network(network::Message),
}

pub struct System {
	pub cpu: Cpu,
	pub memory: Memory,
	pub disks: Vec<Disk>,
	pub networks: Networks,
	pub temperatures: Temperatures,
	pub cooling: Cooling,
	pub gpus: Gpus,
	pub power: Power,
	pub hostname: String,
	/// Re-read every tick; zero where it can't be read.
	pub uptime: jiff::Span,
	/// When the CPU or a GPU was last throttled; `None` if never since start.
	pub last_throttle: Option<LastThrottle>,
}

impl System {
	pub fn new() -> (Self, Task<Message>) {
		// As before the split: the page can't do without these.
		let cpu_info = CpuInfo::current().unwrap();
		let meminfo = Meminfo::current().unwrap();
		let (networks, networks_task) = Networks::new();
		let gpus = Gpus::new();

		let system = Self {
			cpu: Cpu::new(&cpu_info),
			memory: Memory::new(meminfo, gpus.system_memory()),
			disks: Disk::all_physical(),
			networks,
			temperatures: Temperatures::new(&cpu_info),
			cooling: Cooling::new(),
			gpus,
			power: Power::new(),
			hostname: host::hostname(),
			uptime: host::uptime().unwrap_or_default(),
			last_throttle: None,
		};
		(system, networks_task.map(Message::Network))
	}

	/// Takes one sample of everything; rates are measured since the previous
	/// call.
	pub fn sample(&mut self) -> Task<Message> {
		if let Ok(uptime) = host::uptime() {
			self.uptime = uptime;
		}
		self.cpu.sample();
		// Before memory, which splits out the GPUs' share.
		self.gpus.sample();
		// After the GPUs: an AMD APU's firmware reports the package's
		// throttling through its integrated GPU.
		self.cpu.sample_clocks(self.gpus.package_throttle());
		self.power.sample(&self.gpus, self.cpu.total);
		LastThrottle::record(
			&mut self.last_throttle,
			self.cpu.groups.iter().map(|group| group.state),
			self.gpus.all().iter().map(|gpu| gpu.stats.clock_state),
			Instant::now(),
		);
		self.memory.sample(self.gpus.system_memory());
		self.disks.iter_mut().for_each(Disk::sample);
		// GPUs left alone this tick so they can suspend: their hwmon chips too.
		let held = self.gpus.held_devices();
		self.temperatures.sample(&held);
		self.cooling.sample(&held);
		self.networks.sample().map(Message::Network)
	}

	pub fn update(&mut self, message: Message) -> Task<Message> {
		match message {
			Message::Network(message) => self.networks.update(message),
		}

		Task::none()
	}
}
