//! Throughput of each physical disk and the usage of the filesystems on it.

use std::{
	collections::BTreeMap,
	fs,
	path::{Path, PathBuf},
	time::Instant,
};

use nix::sys::statvfs::statvfs;

use super::history::History;

/// `/sys/block/<dev>/stat` counts sectors in 512 byte units, whatever the
/// device's own sector size.
const SECTOR_SIZE: u64 = 512;

/// One tick of the disk's history.
#[derive(Debug, Clone, Copy, Default)]
pub struct Sample {
	/// Share of the filesystems' space in use, `0.0..=1.0`.
	pub used: f32,
	/// Bytes per second; scaled to the graph when drawn, as the scale follows
	/// the peak in view.
	pub read: f32,
	pub write: f32,
}

pub struct Disk {
	/// The kernel name, e.g. `nvme0n1`.
	pub name: String,
	/// `/sys/block/<name>`.
	sys_path: PathBuf,

	prev_io: Option<(Instant, IoCounters)>,
	pub read_bytes_per_sec: f64,
	pub write_bytes_per_sec: f64,

	pub filesystems: Vec<Filesystem>,

	pub history: History<Sample>,
}

impl Disk {
	pub fn new(sys_path: PathBuf) -> Self {
		let name = sys_path
			.file_name()
			.map(|name| name.to_string_lossy().into_owned())
			.unwrap_or_default();
		let mut disk = Self {
			prev_io: IoCounters::read(&sys_path).map(|io| (Instant::now(), io)),
			name,
			sys_path,
			read_bytes_per_sec: 0.0,
			write_bytes_per_sec: 0.0,
			filesystems: Vec::new(),
			history: History::new(),
		};
		disk.filesystems = disk.read_filesystems();
		disk
	}

	pub fn all_physical() -> Vec<Self> {
		let mut out = vec![];

		for entry in std::fs::read_dir("/sys/block").expect("to be able to read /sys/block") {
			let entry = match entry {
				Ok(e) => e,
				Err(_) => continue,
			};

			if entry.path().join("device").exists() {
				log::trace!("Tracking disk: {}", entry.path().display());
				out.push(Disk::new(entry.path()));
			}
		}

		out
	}

	/// Updates throughput since the previous call, and filesystem usage.
	pub fn sample(&mut self) {
		if let Some(io) = IoCounters::read(&self.sys_path) {
			let now = Instant::now();
			if let Some((then, prev)) = &self.prev_io {
				let seconds = now.duration_since(*then).as_secs_f64();
				if seconds > 0.0 {
					let rate = |cur: u64, prev: u64| {
						(cur.saturating_sub(prev) * SECTOR_SIZE) as f64 / seconds
					};
					self.read_bytes_per_sec = rate(io.sectors_read, prev.sectors_read);
					self.write_bytes_per_sec = rate(io.sectors_written, prev.sectors_written);
				}
			}
			self.prev_io = Some((now, io));
		}
		self.filesystems = self.read_filesystems();
		self.history.push(Sample {
			used: self.total_usage_percentage(),
			read: self.read_bytes_per_sec as f32,
			write: self.write_bytes_per_sec as f32,
		});
	}

	/// The mounted filesystems whose device is on this disk: a partition of
	/// it, the disk itself, or a device-mapper/md device (LUKS, LVM, RAID)
	/// built on either.
	fn read_filesystems(&self) -> Vec<Filesystem> {
		let mounts = match procfs::mounts() {
			Ok(mounts) => mounts,
			Err(error) => {
				log::warn!("Failed to read mounts: {error}");
				return Vec::new();
			}
		};

		// Keyed by the resolved device, so each filesystem is counted once.
		let mut by_device: BTreeMap<PathBuf, (String, String, PathBuf)> = BTreeMap::new();
		for mount in mounts {
			let source = mount.fs_spec;
			if !source.starts_with("/dev/") {
				continue;
			}
			let Ok(device) = fs::canonicalize(&source) else {
				continue;
			};
			let Some(device_name) = device.file_name().and_then(|name| name.to_str()) else {
				continue;
			};
			let mut disks = Vec::new();
			physical_disks(device_name, &mut disks);
			if !disks.contains(&self.name) {
				continue;
			}

			let mount_point = PathBuf::from(mount.fs_file);
			let entry = by_device
				.entry(device)
				.or_insert_with(|| (source, mount.fs_vfstype, mount_point.clone()));
			if mount_point.as_os_str().len() < entry.2.as_os_str().len() {
				entry.2 = mount_point;
			}
		}

		let mut filesystems: Vec<Filesystem> = by_device
			.into_values()
			.filter_map(|(source, fs_type, mount_point)| {
				let stats = statvfs(&mount_point)
					.inspect_err(|error| {
						log::debug!("statvfs {} failed: {error}", mount_point.display());
					})
					.ok()?;
				let fragment = stats.fragment_size() as u64;
				let size = stats.blocks() as u64 * fragment;
				let free = stats.blocks_free() as u64 * fragment;
				Some(Filesystem {
					mount_point,
					source,
					fs_type,
					size,
					used: size.saturating_sub(free),
					available: stats.blocks_available() as u64 * fragment,
				})
			})
			.collect();
		filesystems.sort_by(|a, b| a.mount_point.cmp(&b.mount_point));
		filesystems
	}

	pub fn total_usage(&self) -> (f32, f32) {
		self.filesystems
			.iter()
			.fold((0.0, 0.0), |(used, total), fs| {
				(used + fs.used as f32, total + fs.size as f32)
			})
	}

	pub fn total_usage_percentage(&self) -> f32 {
		let (used, total) = self.total_usage();
		// No mounted filesystems would otherwise give NaN.
		if total > 0.0 { used / total } else { 0.0 }
	}
}

/// A mounted filesystem on the disk, counted once however many times it is
/// mounted (bind mounts, btrfs subvolumes).
#[derive(Debug, Clone)]
pub struct Filesystem {
	/// The shortest mount point, e.g. `/` rather than `/home` for a btrfs
	/// filesystem mounted once per subvolume.
	pub mount_point: PathBuf,
	/// The device as mounted, e.g. `/dev/mapper/root`.
	pub source: String,
	pub fs_type: String,
	/// Bytes in the filesystem.
	pub size: u64,
	/// Bytes in use.
	pub used: u64,
	/// Bytes free for unprivileged users; reserved blocks are not counted.
	pub available: u64,
}

impl Filesystem {
	/// Used space as a share of what users can fill, as `df` reports it, so a
	/// filesystem with reserved blocks shows 100% when users can write no
	/// more.
	pub fn usage(&self) -> f32 {
		let usable = self.used + self.available;
		if usable == 0 {
			0.0
		} else {
			self.used as f32 / usable as f32
		}
	}
}

/// Cumulative counters from `/sys/block/<dev>/stat`.
#[derive(Debug, Clone, Copy)]
struct IoCounters {
	sectors_read: u64,
	sectors_written: u64,
}

impl IoCounters {
	/// Fields 3 and 7 (1-based) of the stat file; see the kernel's
	/// Documentation/block/stat.rst.
	fn read(sys_path: &Path) -> Option<Self> {
		let stat = fs::read_to_string(sys_path.join("stat")).ok()?;
		let mut fields = stat.split_ascii_whitespace();
		Some(Self {
			sectors_read: fields.nth(2)?.parse().ok()?,
			sectors_written: fields.nth(3)?.parse().ok()?,
		})
	}
}

/// Collects into `out` the whole disks (as named under `/sys/block`) that the
/// block device `name` lives on: a partition resolves to its disk, and a
/// device-mapper or md device to the disks under each of its slaves.
fn physical_disks(name: &str, out: &mut Vec<String>) {
	let class = Path::new("/sys/class/block").join(name);

	let slaves: Vec<String> = fs::read_dir(class.join("slaves"))
		.into_iter()
		.flatten()
		.flatten()
		.map(|entry| entry.file_name().to_string_lossy().into_owned())
		.collect();
	if !slaves.is_empty() {
		for slave in slaves {
			physical_disks(&slave, out);
		}
		return;
	}

	if class.join("partition").exists() {
		// /sys/class/block/<part> links into its disk's directory.
		let parent = fs::canonicalize(&class)
			.ok()
			.and_then(|path| path.parent()?.file_name()?.to_str().map(str::to_owned));
		if let Some(parent) = parent {
			physical_disks(&parent, out);
		}
		return;
	}

	if !out.iter().any(|disk| disk == name) {
		out.push(name.to_owned());
	}
}
