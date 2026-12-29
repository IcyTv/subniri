//! Per interface throughput, totals, addresses and what NetworkManager
//! knows about its connection.

use std::{
	path::{Path, PathBuf},
	time::Instant,
};

use iced::Task;

use self::link::{Address, Counters};
use self::nm::{Connectivity, DeviceInfo};
use super::history::History;

pub mod link;
pub mod nm;

/// What the async NetworkManager queries report back.
#[derive(Debug, Clone)]
pub enum Message {
	/// The system bus, for NetworkManager's connectivity checks.
	SystemBus(Result<zbus::Connection, String>),
	/// What NetworkManager knows, per interface name.
	Devices(Vec<(String, Option<DeviceInfo>)>),
}

/// Every physical network interface, plus the system bus connection their
/// connectivity is queried over.
pub struct Networks {
	interfaces: Vec<Network>,
	/// `None` until connected, or if the system bus is unreachable; the cards
	/// then go by link state alone.
	system_bus: Option<zbus::Connection>,
}

impl Networks {
	pub fn new() -> (Self, Task<Message>) {
		let networks = Self {
			interfaces: Network::all_physical(),
			system_bus: None,
		};
		(networks, Task::perform(nm::connect(), Message::SystemBus))
	}

	/// Re-reads link state, counters and addresses, and asks NetworkManager
	/// about each interface.
	pub fn sample(&mut self) -> Task<Message> {
		self.interfaces.iter_mut().for_each(Network::sample);
		match &self.system_bus {
			Some(bus) if !self.interfaces.is_empty() => Task::perform(
				nm::query(
					bus.clone(),
					self.interfaces
						.iter()
						.map(|network| network.name.clone())
						.collect(),
				),
				Message::Devices,
			),
			_ => Task::none(),
		}
	}

	pub fn update(&mut self, message: Message) {
		match message {
			Message::SystemBus(Ok(bus)) => self.system_bus = Some(bus),
			Message::SystemBus(Err(error)) => {
				log::warn!("No system bus, network cards show link state only: {error}");
			}
			Message::Devices(devices) => {
				for (name, device) in devices {
					if let Some(network) = self
						.interfaces
						.iter_mut()
						.find(|network| network.name == name)
					{
						network.set_device(device);
					}
				}
			}
		}
	}

	pub fn interfaces(&self) -> &[Network] {
		&self.interfaces
	}
}

/// One tick of an interface's history.
#[derive(Debug, Clone, Copy, Default)]
pub struct Sample {
	/// Bytes per second; scale to the graph when drawing.
	pub download: f32,
	pub upload: f32,
}

pub struct Network {
	pub name: String,
	path: PathBuf,
	pub history: History<Sample>,
	pub state: ConnectionState,

	prev_counters: Option<(Instant, Counters)>,
	/// Bytes per second over the last tick.
	pub download: f64,
	pub upload: f64,
	/// Bytes moved since the interface appeared, usually at boot.
	pub received: u64,
	pub sent: u64,

	/// The negotiated wired link speed, Mbit/s.
	pub link_speed: Option<u32>,
	/// See [`link::usable_addresses`].
	pub addresses: Vec<Address>,
	/// What NetworkManager knows: connectivity, connection name, Wi-Fi or
	/// modem signal, metering. `None` until it answers, or if it doesn't
	/// manage the interface.
	pub device: Option<DeviceInfo>,
}

impl Network {
	fn new(device: PathBuf) -> Self {
		let name = device
			.file_name()
			.map(|name| name.to_string_lossy().into_owned())
			.unwrap_or_default();

		let counters = Counters::read(&device);
		let mut network = Self {
			name,
			state: ConnectionState::Down,
			prev_counters: counters.map(|counters| (Instant::now(), counters)),
			download: 0.0,
			upload: 0.0,
			received: counters.map_or(0, |counters| counters.received),
			sent: counters.map_or(0, |counters| counters.sent),
			link_speed: None,
			addresses: Vec::new(),
			device: None,
			path: device,
			history: History::new(),
		};
		network.read_link();
		network
	}

	/// Link state, wired speed and addresses, which change without traffic.
	fn read_link(&mut self) {
		self.link_speed = link::link_speed(&self.path);
		self.addresses = link::usable_addresses(&self.name);
		self.update_state();
	}

	fn update_state(&mut self) {
		self.state = ConnectionState::get(
			&self.path,
			!self.addresses.is_empty(),
			self.device.as_ref().map(|device| device.connectivity),
		);
	}

	fn all_physical() -> Vec<Self> {
		let mut out = vec![];

		let rd = match std::fs::read_dir("/sys/class/net") {
			Ok(rd) => rd,
			Err(e) => {
				log::warn!("Failed to read network interfaces: {e}");
				return vec![];
			}
		};

		for entry in rd {
			let entry = match entry {
				Ok(e) => e,
				Err(_) => continue,
			};

			if entry.path().join("device").exists() {
				log::trace!("Tracking network interface: {}", entry.path().display());
				out.push(Network::new(entry.path()))
			}
		}

		out
	}

	/// Updates throughput since the previous call, and the link.
	fn sample(&mut self) {
		if let Some(counters) = Counters::read(&self.path) {
			let now = Instant::now();
			if let Some((then, prev)) = &self.prev_counters {
				let seconds = now.duration_since(*then).as_secs_f64();
				if seconds > 0.0 {
					// Counters restart when a driver reloads; count that tick as idle.
					let rate = |cur: u64, prev: u64| cur.saturating_sub(prev) as f64 / seconds;
					self.download = rate(counters.received, prev.received);
					self.upload = rate(counters.sent, prev.sent);
				}
			}
			self.received = counters.received;
			self.sent = counters.sent;
			self.prev_counters = Some((now, counters));
		}
		self.read_link();
		self.history.push(Sample {
			download: self.download as f32,
			upload: self.upload as f32,
		});
	}

	/// Records NetworkManager's latest view of this interface.
	fn set_device(&mut self, device: Option<DeviceInfo>) {
		self.device = device;
		self.update_state();
	}
}

/// Whether an interface is online, as far as we can tell.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConnectionState {
	Up,
	/// Behind a captive portal: online once the user signs in.
	Portal,
	Limited,
	Down,
}

impl ConnectionState {
	/// The link state from sysfs, refined by NetworkManager's `connectivity`
	/// check once the link is up and has a usable address.
	pub fn get(iface: &Path, has_address: bool, connectivity: Option<Connectivity>) -> Self {
		if !has_address || !link::link_up(iface) {
			return Self::Down;
		}

		match connectivity {
			Some(Connectivity::Full) => Self::Up,
			Some(Connectivity::Portal) => Self::Portal,
			Some(Connectivity::Limited | Connectivity::None) => Self::Limited,
			// NetworkManager isn't running, doesn't manage the interface, or
			// has connectivity checking turned off: trust the link.
			Some(Connectivity::Unknown) | None => Self::Up,
		}
	}
}
