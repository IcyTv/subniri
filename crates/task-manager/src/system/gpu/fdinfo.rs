//! Per-engine GPU usage from the DRM client statistics in
//! `/proc/<pid>/fdinfo/<fd>`, as specified by the kernel's
//! Documentation/gpu/drm-usage-stats.rst. Supported by amdgpu, i915, xe,
//! msm, panfrost, v3d and others; not by NVIDIA's proprietary driver.
//!
//! Every open DRM file reports cumulative busy time per engine, so usage is
//! the growth of those counters between two samples. Only processes we may
//! ptrace (normally our own user's) can be read; root's clients are missed.

use std::{
	collections::{HashMap, HashSet},
	fs,
	time::Instant,
};

/// Ticks between rereading every file descriptor of a process, to find DRM
/// files opened since. Staggered by PID so the cost is spread over ticks.
/// Between rescans only the descriptors already known to be DRM files are
/// read.
const FD_RESCAN_TICKS: u32 = 5;

/// One engine's cumulative counter in a client's fdinfo.
#[derive(Debug, Clone, Copy)]
enum Counter {
	/// `drm-engine-<engine>: <n> ns`: busy time.
	Nanos(u64),
	/// xe's `drm-cycles-<engine>` and `drm-total-cycles-<engine>`: busy GPU
	/// cycles, and the GPU timestamp they are measured against.
	Cycles { busy: u64, total: u64 },
}

/// One DRM client (an open DRM file description), as of one sample.
#[derive(Debug, Clone, Default)]
struct Client {
	/// `drm-pdev`, the PCI address (or platform device) the client is on, or
	/// `driver:<drm-driver>` where the driver doesn't report one.
	device: String,
	engines: HashMap<String, Counter>,
	/// `drm-engine-capacity-<engine>`: how many instances of the engine
	/// there are, so a counter can grow by that many times the wall time.
	capacities: HashMap<String, u32>,
	/// `drm-resident-<region>`, in bytes.
	resident: HashMap<String, u64>,
	/// `drm-shared-<region>`: of that, the bytes in buffers shared with other
	/// clients (dma-buf exports and imports, e.g. a window's buffers the
	/// compositor imports).
	shared: HashMap<String, u64>,
}

/// A client, keyed across samples. Several file descriptors (dup'd, or
/// inherited over fork) can share one client; it is counted once.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct ClientKey {
	device: String,
	id: u64,
}

/// What one device's clients used over the last sample.
#[derive(Debug, Clone, Default)]
pub struct DeviceUsage {
	/// Each engine's busy share of the interval, `0.0..=1.0`, by the driver's
	/// engine name (e.g. `gfx`, `render`, `rcs`). Engines whose clients have
	/// only just appeared read 0.
	pub engines: HashMap<String, f32>,
	/// Memory resident in each region, by the driver's region name (e.g.
	/// `vram`, `gtt`, `local0`, `system0`).
	pub memory: HashMap<String, RegionUsage>,
	/// Distinct clients open on the device.
	pub clients: usize,
}

/// A memory region's use over all clients. A shared buffer is resident in
/// every client holding it, so plain sums count it several times.
#[derive(Debug, Clone, Copy, Default)]
pub struct RegionUsage {
	/// Each client's resident bytes not shared with others, summed.
	pub private: u64,
	/// The most shared bytes any one client holds; usually the compositor's,
	/// which imports every window's buffers.
	pub shared: u64,
}

impl RegionUsage {
	/// An estimate of the bytes in use: each private buffer once, and shared
	/// buffers as many as the client holding the most has. Low where
	/// clients share buffers no single client holds all of.
	pub fn bytes(&self) -> u64 {
		self.private + self.shared
	}
}

impl DeviceUsage {
	/// The estimated bytes in use over the regions `matches` picks; `None` if
	/// no client has any of them.
	pub fn memory(&self, matches: impl Fn(&str) -> bool) -> Option<u64> {
		let mut regions = self
			.memory
			.iter()
			.filter(|(region, _)| matches(region))
			.peekable();
		regions.peek()?;
		Some(regions.map(|(_, usage)| usage.bytes()).sum())
	}
}

#[derive(Debug, Default)]
pub struct DrmClients {
	/// Per process, its file descriptors that are DRM files.
	processes: HashMap<i32, Vec<String>>,
	prev: HashMap<ClientKey, Client>,
	prev_at: Option<Instant>,
	tick: u32,
}

impl DrmClients {
	/// Reads every client's counters and returns, per device (as keyed in
	/// [`Client::device`]), the usage since the previous call. The first call
	/// only sets the baseline, so its shares are all 0.
	pub fn sample(&mut self) -> HashMap<String, DeviceUsage> {
		self.tick = self.tick.wrapping_add(1);
		let now = Instant::now();
		let clients = self.read_clients();

		let wall_nanos = self
			.prev_at
			.map(|then| now.duration_since(then).as_nanos() as f64)
			.filter(|nanos| *nanos > 0.0);

		let mut usage: HashMap<String, DeviceUsage> = HashMap::new();
		// Per device and engine: busy nanoseconds, or busy and elapsed cycles.
		let mut busy: HashMap<(&str, &str), (f64, f64)> = HashMap::new();
		let mut capacities: HashMap<(&str, &str), u32> = HashMap::new();

		for (key, client) in &clients {
			let device = usage.entry(client.device.clone()).or_default();
			device.clients += 1;
			for (region, &resident) in &client.resident {
				let shared = client
					.shared
					.get(region)
					.copied()
					.unwrap_or(0)
					.min(resident);
				let usage = device.memory.entry(region.clone()).or_default();
				usage.private += resident - shared;
				usage.shared = usage.shared.max(shared);
			}

			for (engine, counter) in &client.engines {
				let slot = (client.device.as_str(), engine.as_str());
				let capacity = client.capacities.get(engine).copied().unwrap_or(1).max(1);
				capacities
					.entry(slot)
					.and_modify(|known| *known = (*known).max(capacity))
					.or_insert(capacity);
				let entry = busy.entry(slot).or_default();

				let Some(prev) = self.prev.get(key).and_then(|prev| prev.engines.get(engine))
				else {
					continue;
				};
				match (*prev, *counter) {
					(Counter::Nanos(prev), Counter::Nanos(cur)) => {
						entry.0 += cur.saturating_sub(prev) as f64;
					}
					(
						Counter::Cycles {
							busy: prev_busy,
							total: prev_total,
						},
						Counter::Cycles { busy, total },
					) => {
						entry.0 += busy.saturating_sub(prev_busy) as f64;
						// Every client's total counts the same GPU timestamp.
						entry.1 = entry.1.max(total.saturating_sub(prev_total) as f64);
					}
					_ => {}
				}
			}
		}

		for ((device, engine), (busy, cycles)) in busy {
			let capacity = f64::from(capacities.get(&(device, engine)).copied().unwrap_or(1));
			// Clients reporting cycles have their own time base; the rest
			// count against the wall clock.
			let elapsed = if cycles > 0.0 {
				Some(cycles)
			} else {
				wall_nanos
			};
			let share = elapsed.map_or(0.0, |elapsed| busy / (elapsed * capacity));
			if let Some(device) = usage.get_mut(device) {
				// amdgpu sums every ring of an engine type without reporting a
				// capacity, so the share can pass 1.
				device
					.engines
					.insert(engine.to_owned(), share.clamp(0.0, 1.0) as f32);
			}
		}

		self.prev = clients;
		self.prev_at = Some(now);
		usage
	}

	/// Every distinct DRM client we can read, with its counters now.
	fn read_clients(&mut self) -> HashMap<ClientKey, Client> {
		let mut clients = HashMap::new();
		let Ok(entries) = fs::read_dir("/proc") else {
			return clients;
		};

		let mut seen = HashSet::new();
		for entry in entries.flatten() {
			let Some(pid) = entry
				.file_name()
				.to_str()
				.and_then(|name| name.parse::<i32>().ok())
			else {
				continue;
			};
			seen.insert(pid);

			let rescan = !self.processes.contains_key(&pid)
				|| (pid.unsigned_abs().wrapping_add(self.tick)) % FD_RESCAN_TICKS == 0;
			if rescan {
				self.processes.insert(pid, drm_fds(pid));
			}
			let Some(fds) = self.processes.get_mut(&pid) else {
				continue;
			};

			// A descriptor that no longer reads as a DRM client was closed
			// (or reused for something else) since the last rescan.
			fds.retain(|fd| {
				let Ok(text) = fs::read_to_string(format!("/proc/{pid}/fdinfo/{fd}")) else {
					return false;
				};
				let Some((key, client)) = parse(&text) else {
					return false;
				};
				clients.entry(key).or_insert(client);
				true
			});
		}
		self.processes.retain(|pid, _| seen.contains(pid));

		clients
	}
}

/// The process's file descriptors open on a `/dev/dri` node; empty where we
/// may not look.
fn drm_fds(pid: i32) -> Vec<String> {
	let Ok(entries) = fs::read_dir(format!("/proc/{pid}/fd")) else {
		return Vec::new();
	};
	entries
		.flatten()
		.filter(|entry| {
			fs::read_link(entry.path()).is_ok_and(|target| target.starts_with("/dev/dri/"))
		})
		.filter_map(|entry| entry.file_name().into_string().ok())
		.collect()
}

/// Parses one fdinfo file; `None` if it isn't a DRM client's.
fn parse(text: &str) -> Option<(ClientKey, Client)> {
	let mut driver = None;
	let mut pdev = None;
	let mut id = None;
	let mut client = Client::default();
	// xe's busy and total cycles come on separate lines.
	let mut cycles: HashMap<String, (Option<u64>, Option<u64>)> = HashMap::new();

	for line in text.lines() {
		let Some((key, value)) = line.split_once(':') else {
			continue;
		};
		let value = value.trim();
		let Some(key) = key.trim().strip_prefix("drm-") else {
			continue;
		};

		if key == "driver" {
			driver = Some(value.to_owned());
		} else if key == "pdev" {
			pdev = Some(value.to_owned());
		} else if key == "client-id" {
			id = value.parse().ok();
		} else if let Some(engine) = key.strip_prefix("engine-capacity-") {
			if let Ok(capacity) = value.parse() {
				client.capacities.insert(engine.to_owned(), capacity);
			}
		} else if let Some(engine) = key.strip_prefix("engine-") {
			if let Some(nanos) = value
				.strip_suffix("ns")
				.and_then(|nanos| nanos.trim().parse().ok())
			{
				client
					.engines
					.insert(engine.to_owned(), Counter::Nanos(nanos));
			}
		} else if let Some(engine) = key.strip_prefix("total-cycles-") {
			cycles.entry(engine.to_owned()).or_default().1 = value.parse().ok();
		} else if let Some(engine) = key.strip_prefix("cycles-") {
			cycles.entry(engine.to_owned()).or_default().0 = value.parse().ok();
		} else if let Some(region) = key.strip_prefix("resident-")
			&& let Some(bytes) = parse_size(value)
		{
			client.resident.insert(region.to_owned(), bytes);
		} else if let Some(region) = key.strip_prefix("shared-")
			&& let Some(bytes) = parse_size(value)
		{
			client.shared.insert(region.to_owned(), bytes);
		}
	}

	for (engine, (busy, total)) in cycles {
		if let (Some(busy), Some(total)) = (busy, total) {
			client
				.engines
				.insert(engine, Counter::Cycles { busy, total });
		}
	}

	let driver = driver?;
	client.device = pdev.unwrap_or_else(|| format!("driver:{driver}"));
	let key = ClientKey {
		device: client.device.clone(),
		id: id?,
	};
	Some((key, client))
}

/// A memory figure: bytes, optionally with a `KiB`, `MiB` or `GiB` unit.
fn parse_size(value: &str) -> Option<u64> {
	let (number, unit) = value
		.split_once(char::is_whitespace)
		.map_or((value, ""), |(number, unit)| (number, unit.trim()));
	let scale = match unit {
		"" => 1,
		"KiB" => 1 << 10,
		"MiB" => 1 << 20,
		"GiB" => 1 << 30,
		_ => return None,
	};
	Some(number.parse::<u64>().ok()? * scale)
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn parses_amdgpu_client() {
		let text = "pos:\t0\nflags:\t0100002\ndrm-driver:\tamdgpu\ndrm-client-id:\t3635\n\
		            drm-pdev:\t0000:c5:00.0\ndrm-resident-vram:\t12 KiB\n\
		            drm-resident-gtt:\t2 MiB\ndrm-shared-gtt:\t1 MiB\n\
		            drm-engine-gfx:\t9973151024 ns\n";
		let (key, client) = parse(text).unwrap();
		assert_eq!(key.device, "0000:c5:00.0");
		assert_eq!(key.id, 3635);
		assert_eq!(client.resident["vram"], 12 * 1024);
		assert_eq!(client.resident["gtt"], 2 * 1024 * 1024);
		assert_eq!(client.shared["gtt"], 1024 * 1024);
		assert!(matches!(
			client.engines["gfx"],
			Counter::Nanos(9_973_151_024)
		));
	}

	#[test]
	fn parses_xe_cycles() {
		let text = "drm-driver:\txe\ndrm-client-id:\t7\ndrm-pdev:\t0000:03:00.0\n\
		            drm-cycles-rcs:\t100\ndrm-total-cycles-rcs:\t4000\n\
		            drm-engine-capacity-vcs:\t2\n";
		let (_, client) = parse(text).unwrap();
		assert!(matches!(
			client.engines["rcs"],
			Counter::Cycles {
				busy: 100,
				total: 4000
			}
		));
		assert_eq!(client.capacities["vcs"], 2);
	}

	#[test]
	fn ignores_other_files() {
		assert!(parse("pos:\t0\nflags:\t02\nmnt_id:\t36\n").is_none());
	}
}
