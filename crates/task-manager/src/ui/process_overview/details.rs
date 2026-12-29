//! What the overview shows beyond the table's columns, read from `/proc` for
//! the one selected process on every refresh.

use std::{
	path::PathBuf,
	sync::OnceLock,
	time::{Duration, Instant},
};

use nix::unistd::{SysconfVar, Uid, User, sysconf};
use procfs::process::{FDTarget, Process as ProcfsProcess};

/// Samples kept for the graphs: a minute, at one per refresh.
pub const HISTORY_LEN: usize = 120;

/// `SCHED_FIFO` and `SCHED_RR`, the real-time policies.
const REALTIME_POLICIES: [u32; 2] = [1, 2];

/// Disk throughput in bytes per second.
#[derive(Debug, Clone, Copy)]
pub struct DiskRates {
	pub read: f64,
	pub write: f64,
}

#[derive(Debug, Clone, Copy)]
pub struct OpenFiles {
	pub total: usize,
	pub sockets: usize,
}

/// Recent usage, oldest first, for the graphs.
#[derive(Debug, Clone, Default)]
pub struct History {
	/// Percent of one CPU.
	pub cpu: Vec<f32>,
	/// Bytes.
	pub memory: Vec<f32>,
}

impl History {
	fn push(&mut self, cpu: f32, memory: f32) {
		for (samples, value) in [(&mut self.cpu, cpu), (&mut self.memory, memory)] {
			if samples.len() == HISTORY_LEN {
				samples.remove(0);
			}
			samples.push(value);
		}
	}
}

#[derive(Debug, Clone)]
pub struct Details {
	pub pid: i32,
	/// With `pid`, identifies the process across pid reuse.
	pub starttime: u64,
	/// The arguments joined by spaces; empty for kernel threads.
	pub command: String,
	/// The cgroup v2 path, such as `/user.slice/…/app-foo.scope`.
	pub cgroup: Option<String>,
	pub nice: i64,
	/// Scheduled with a real-time policy.
	pub realtime: bool,
	pub threads: i64,
	/// User plus system time.
	pub cpu_time: Duration,
	pub started: Option<jiff::Timestamp>,
	pub uid: u32,
	pub user: Option<String>,
	/// Resident set size and its file-backed and shared-memory part, in bytes.
	pub resident: Option<u64>,
	pub shared: Option<u64>,
	pub virtual_bytes: u64,
	/// `None` without access, or until a second sample.
	pub disk: Option<DiskRates>,
	/// `None` without access.
	pub files: Option<OpenFiles>,
	pub cwd: Option<PathBuf>,
	/// Per CPU, whether the process may run on it.
	pub affinity: Option<Vec<bool>>,
	pub history: History,
	/// When `/proc/<pid>/io` was read, and its read and write byte counters.
	io_sample: Option<(Instant, u64, u64)>,
}

impl Details {
	/// Reads `pid`, or `None` if it exited. `previous`, the last reading of the
	/// same process, supplies the disk rates and the user name.
	pub fn read(pid: i32, previous: Option<&Self>) -> Option<Self> {
		let process = ProcfsProcess::new(pid).ok()?;
		let stat = process.stat().ok()?;
		let previous =
			previous.filter(|previous| previous.pid == pid && previous.starttime == stat.starttime);
		let status = process.status().ok();
		let uid = process.uid().unwrap_or(0);

		let ticks = procfs::ticks_per_second() as f64;
		let cpu_time = Duration::from_secs_f64((stat.utime + stat.stime) as f64 / ticks);
		let started = boot_time().and_then(|boot| {
			let since_boot = jiff::SignedDuration::from_secs_f64(stat.starttime as f64 / ticks);
			boot.checked_add(since_boot).ok()
		});

		let io_sample = process
			.io()
			.ok()
			.map(|io| (Instant::now(), io.read_bytes, io.write_bytes));
		let disk = match (previous.and_then(|p| p.io_sample), io_sample) {
			(Some((then, read_then, write_then)), Some((now, read, write))) => {
				let elapsed = now.duration_since(then).as_secs_f64();
				(elapsed > 0.0).then(|| DiskRates {
					read: read.saturating_sub(read_then) as f64 / elapsed,
					write: write.saturating_sub(write_then) as f64 / elapsed,
				})
			}
			_ => None,
		};

		let files = process.fd().ok().map(|fds| {
			let mut files = OpenFiles {
				total: 0,
				sockets: 0,
			};
			for fd in fds.flatten() {
				files.total += 1;
				if matches!(fd.target, FDTarget::Socket(_)) {
					files.sockets += 1;
				}
			}
			files
		});

		let user = match previous {
			Some(previous) if previous.uid == uid => previous.user.clone(),
			_ => User::from_uid(Uid::from_raw(uid))
				.ok()
				.flatten()
				.map(|user| user.name),
		};

		let kb = |value: Option<u64>| value.map(|kb| kb * 1024);
		let (resident, shared, affinity) = match &status {
			Some(status) => (
				kb(status.vmrss),
				kb(status.rssfile)
					.zip(kb(status.rssshmem))
					.map(|(file, shmem)| file + shmem),
				status.cpus_allowed_list.as_deref().map(affinity),
			),
			None => (None, None, None),
		};

		Some(Self {
			pid,
			starttime: stat.starttime,
			command: process
				.cmdline()
				.map(|args| args.join(" "))
				.unwrap_or_default(),
			cgroup: cgroup(pid),
			nice: stat.nice,
			realtime: stat
				.policy
				.is_some_and(|policy| REALTIME_POLICIES.contains(&policy)),
			threads: stat.num_threads,
			cpu_time,
			started,
			uid,
			user,
			resident,
			shared,
			virtual_bytes: stat.vsize,
			disk,
			files,
			cwd: process.cwd().ok(),
			affinity,
			history: previous.map(|p| p.history.clone()).unwrap_or_default(),
			io_sample,
		})
	}

	/// Adds a sample of the table's usage figures to the history.
	pub fn record(&mut self, cpu: f64, memory_bytes: u64) {
		self.history.push(cpu as f32, memory_bytes as f32);
	}
}

impl Details {
	/// The cgroup's last path segment, such as `app-foo.scope`; `None` for
	/// the root cgroup.
	pub fn cgroup_name(&self) -> Option<&str> {
		let path = self.cgroup.as_deref()?;
		path.rsplit('/').next().filter(|name| !name.is_empty())
	}
}

/// The process's cgroup v2 path.
fn cgroup(pid: i32) -> Option<String> {
	let contents = std::fs::read_to_string(format!("/proc/{pid}/cgroup")).ok()?;
	let path = contents.lines().find_map(|line| line.strip_prefix("0::"))?;
	Some(path.to_owned())
}

/// Which of the machine's CPUs the ranges of `Cpus_allowed_list` include.
fn affinity(allowed: &[(u32, u32)]) -> Vec<bool> {
	let cpus = sysconf(SysconfVar::_NPROCESSORS_CONF)
		.ok()
		.flatten()
		.map_or(1, |cpus| cpus.max(1) as usize);
	(0..cpus as u32)
		.map(|cpu| {
			allowed
				.iter()
				.any(|&(first, last)| (first..=last).contains(&cpu))
		})
		.collect()
}

fn boot_time() -> Option<jiff::Timestamp> {
	static BOOT_TIME: OnceLock<Option<jiff::Timestamp>> = OnceLock::new();
	*BOOT_TIME.get_or_init(|| {
		let seconds = procfs::boot_time_secs()
			.inspect_err(|e| log::warn!("Failed to read the boot time: {e}"))
			.ok()?;
		jiff::Timestamp::from_second(seconds as i64).ok()
	})
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn reads_own_process() {
		let pid = std::process::id() as i32;
		let first = Details::read(pid, None).unwrap();
		assert!(!first.command.is_empty());
		assert!(first.threads >= 1);
		assert!(first.started.is_some());
		assert!(first.disk.is_none());
		assert!(
			first
				.affinity
				.as_ref()
				.is_some_and(|cpus| cpus.contains(&true))
		);

		let second = Details::read(pid, Some(&first)).unwrap();
		assert!(second.disk.is_some());
	}

	#[test]
	fn affinity_covers_ranges() {
		let cpus = affinity(&[(0, 0), (2, 3)]);
		assert!(cpus.len() >= 1);
		assert!(cpus[0]);
		if cpus.len() >= 4 {
			assert_eq!(&cpus[..4], [true, false, true, true]);
		}
	}
}
