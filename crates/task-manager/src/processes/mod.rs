//! Tracks live processes and their resource usage, independently of how they
//! are shown.
//!
//! [`Processes::refresh`] re-reads `/proc` and reports every process that
//! appeared, exited or changed, so views can update incrementally. In steady
//! state it allocates nothing: files are read into reused buffers and
//! existing entries are updated in place.

mod children;
mod net;
mod pss;
mod units;

use std::{
	collections::{HashMap, HashSet},
	future::Future,
	ops::{BitOrAssign, Index},
	sync::Arc,
	time::Instant,
};

use daemon_common::{NetMonProxy, ProcessTraffic};
use nix::unistd::{SysconfVar, sysconf};
use procfs::{Current as _, process::ProcState};

use self::{
	children::Children,
	net::{Net, Traffic},
	pss::{PssState, Scheduler},
	units::Units,
};
pub use self::{net::NetError, pss::PssBatch};
use crate::{
	apps::{App, Category},
	procfs_reader::{ProcFs, ReadError, Stat},
	windows::Window,
};

/// A process's cgroup is re-read on its first refreshes, since launchers move
/// it into its own scope only after spawning it, and then every this many
/// refreshes, to catch later moves.
const CGROUP_SETTLE_REFRESHES: u64 = 4;
const CGROUP_RECHECK_REFRESHES: u64 = 10;

#[derive(Debug)]
pub struct Process {
	pub pid: i32,
	pub ppid: i32,
	/// The command name, completed from the command line when the kernel
	/// cut it off; see [`full_name`].
	pub name: String,
	/// The command name as the kernel reports it, at most 15 bytes.
	comm: String,
	pub status: Option<ProcState>,
	/// Percent of one CPU over the last interval.
	pub cpu: f64,
	/// Estimated proportional set size (shared pages split between the
	/// processes using them, so it adds up), or RSS until first measured.
	pub memory_bytes: u64,
	/// Bytes per second read + written over the last interval.
	pub disk_bytes: f64,
	/// Bytes per second sent + received, from the last two netmon snapshots.
	pub network: f64,
	/// For now, the uid... Maybe later we'll use a username?
	pub user: i32,

	/// Has `PF_KTHREAD` set.
	kernel: bool,
	/// Id in [`Units`], or `None` for kernel threads and when the cgroup
	/// couldn't be read.
	unit: Option<u32>,
	/// Set when this process shows a window but shares its unit with
	/// unrelated processes, so the whole unit can't be counted as the app.
	window_app: Option<Arc<App>>,
	/// With `pid`, identifies the process across pid reuse.
	pub starttime: u64,
	/// The refresh generations this process was first and last seen in.
	first_seen: u64,
	last_seen: u64,
	/// Counters from the previous sample, for the rates above.
	counters: Counters,
	/// `/proc/<pid>/io` needs ptrace access; after a denial it isn't retried.
	io_readable: bool,
	/// Resident set size in bytes, as of the last refresh.
	rss_bytes: u64,
	pss: PssState,
}

/// Cumulative counters, diffed between samples into rates.
#[derive(Debug, Clone, Copy)]
struct Counters {
	cpu_ticks: u64,
	io_bytes: u64,
}

/// What happened to a process in a refresh.
#[derive(Debug, Clone, Copy)]
pub enum Change {
	/// New, or a new process reusing the pid of one that exited.
	Added,
	Removed,
	Updated(Fields),
}

/// A set of [`Process`] fields.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Fields(u8);

impl Fields {
	pub const NONE: Self = Self(0);
	pub const NAME: Self = Self(1 << 0);
	pub const STATUS: Self = Self(1 << 1);
	pub const CPU: Self = Self(1 << 2);
	pub const MEMORY: Self = Self(1 << 3);
	pub const DISK: Self = Self(1 << 4);
	pub const NETWORK: Self = Self(1 << 5);
	pub const USER: Self = Self(1 << 6);

	pub fn intersects(self, other: Self) -> bool {
		self.0 & other.0 != 0
	}
}

impl BitOrAssign for Fields {
	fn bitor_assign(&mut self, other: Self) {
		self.0 |= other.0;
	}
}

pub struct Processes {
	proc_fs: ProcFs,
	ticks_per_second: f64,
	page_size: u64,

	by_pid: HashMap<i32, Process>,
	children: Children,
	units: Units,
	/// Open windows, or `None` if no source is available.
	windows: Option<Arc<[Window]>>,
	net: Net,
	pss: Scheduler,
	/// Units a process entered or left this refresh: their other processes'
	/// shared memory may be split differently now.
	units_changed: HashSet<u32>,

	/// Incremented on every refresh; processes not stamped with it have exited.
	generation: u64,
	last_refresh: Instant,
	/// Scratch buffer for the pids in `/proc`.
	pids: Vec<i32>,

	/// Total memory of the machine in bytes
	pub memory_total: u64,
}

impl Processes {
	pub fn new() -> Self {
		let page_size = sysconf(SysconfVar::PAGE_SIZE)
			.inspect_err(|e| log::warn!("Failed to get page size, assuming 4096: {e}"))
			.ok()
			.flatten()
			.unwrap_or(4096) as u64;

		let meminfo = procfs::Meminfo::current().unwrap();

		Self {
			proc_fs: ProcFs::open().expect("Can't open /proc"),
			ticks_per_second: procfs::ticks_per_second() as f64,
			page_size,

			by_pid: HashMap::new(),
			children: Children::default(),
			units: Units::new(),
			windows: None,
			net: Net::Connecting,
			pss: Scheduler::default(),
			units_changed: HashSet::new(),

			generation: 0,
			last_refresh: Instant::now(),
			pids: Vec::new(),

			memory_total: meminfo.mem_total,
		}
	}

	pub fn len(&self) -> usize {
		self.by_pid.len()
	}

	pub fn get(&self, pid: i32) -> Option<&Process> {
		self.by_pid.get(&pid)
	}

	/// The pids of `pid`'s children, in no particular order.
	pub fn children(&self, pid: i32) -> &[i32] {
		self.children.of(pid)
	}

	/// The section `process` is listed under, and for apps, which app.
	pub fn classify<'a>(&'a self, process: &'a Process) -> (Category, Option<&'a Arc<App>>) {
		if process.kernel {
			return (Category::Kernel, None);
		}
		if let Some(app) = &process.window_app {
			return (Category::App, Some(app));
		}
		match process.unit.and_then(|unit| self.units.get(unit)) {
			Some(unit) => unit.category(self.windows.is_some()),
			// The cgroup couldn't be read; most likely the process just exited.
			None => (Category::Background, None),
		}
	}

	/// Whether `process` is a service manager, whose children are services
	/// rather than its own work: init, which is pid 1 on any system, or on
	/// systemd, a user's `systemd --user`. Other user-level managers can't
	/// be told apart, and nest like any parent.
	pub fn is_service_manager(&self, process: &Process) -> bool {
		process.pid == 1
			|| process
				.unit
				.and_then(|unit| self.units.get(unit))
				.is_some_and(|unit| unit.is_service_manager())
	}

	/// Re-reads `/proc`, calling `on_change` for each process that changed.
	///
	/// Every process's `stat` is read every time, whatever its state: the
	/// state is only a snapshot of the main thread, so a "sleeping" process may
	/// have run for most of the interval (or have busy worker threads), and its
	/// RSS can change while it sleeps (reclaim, swap-out, other threads).
	pub fn refresh(&mut self, mut on_change: impl FnMut(i32, Change)) {
		let now = Instant::now();
		let elapsed = now.duration_since(self.last_refresh).as_secs_f64();
		self.last_refresh = now;
		self.generation += 1;

		if let Err(e) = self.proc_fs.list_pids(&mut self.pids) {
			log::error!("Failed to list /proc: {e}");
			return;
		}
		let pids = std::mem::take(&mut self.pids);
		for &pid in &pids {
			match self.proc_fs.stat(pid) {
				Ok(stat) => {
					if let Some(change) = self.sample(pid, &stat, elapsed) {
						on_change(pid, change);
					}
				}
				Err(ReadError::Gone) => {}
				Err(e) => log::error!("Failed to read stat of process {pid}: {e}"),
			}
		}
		self.pids = pids;

		self.remove_exited(&mut on_change);
		self.mark_sharing_changed();
		self.match_windows();
	}

	pub fn set_windows(&mut self, windows: Option<Arc<[Window]>>) {
		self.windows = windows;
		self.match_windows();
	}

	/// Connects to the netmon helper; pass the result to [`Self::net_connected`].
	pub fn connect_net() -> impl Future<Output = Result<NetMonProxy<'static>, NetError>> {
		net::connect()
	}

	pub fn net_connected(&mut self, result: Result<NetMonProxy<'static>, NetError>) {
		self.net.connected(result);
	}

	/// Whether network usage is being measured.
	pub fn net_available(&self) -> bool {
		self.net.is_ready()
	}

	/// Asks the netmon helper for a traffic snapshot, unless it is unavailable
	/// or a request is already in flight. Pass the result to
	/// [`Self::traffic_received`].
	pub fn request_traffic(
		&mut self,
	) -> Option<impl Future<Output = Result<ProcessTraffic, NetError>> + use<>> {
		self.net.request()
	}

	/// Updates network rates, calling `on_change` for each process whose rate changed.
	pub fn traffic_received(
		&mut self, result: Result<ProcessTraffic, NetError>, mut on_change: impl FnMut(i32, Change),
	) {
		let mut set_rate = |rate: &dyn Fn(i32) -> f64| {
			for (&pid, process) in &mut self.by_pid {
				let mut changed = Fields::NONE;
				set(
					&mut process.network,
					rate(pid),
					Fields::NETWORK,
					&mut changed,
				);
				if changed != Fields::NONE {
					on_change(pid, Change::Updated(changed));
				}
			}
		};
		match self.net.received(result) {
			Traffic::Unchanged => {}
			Traffic::Rates(rates) => set_rate(&|pid| rates.rate(pid)),
			Traffic::Unavailable => set_rate(&|_| 0.0),
		}
	}

	/// Picks the processes whose PSS to read next and returns a future reading
	/// them, unless nothing fits the budget or a batch is in flight. Processes
	/// for which `visible` is true go first. Pass the result to
	/// [`Self::pss_received`]. Call once per refresh: it also refills the budget.
	pub fn request_pss(
		&mut self, visible: &dyn Fn(i32) -> bool,
	) -> Option<impl Future<Output = PssBatch> + use<>> {
		let generation = self.generation;
		let candidates = self
			.by_pid
			.values()
			.filter(|process| !process.kernel)
			.filter_map(|process| {
				process.pss.candidate(
					process.pid,
					process.starttime,
					process.rss_bytes,
					visible(process.pid),
					generation,
				)
			})
			.collect();
		let requests = self.pss.plan(candidates);
		if requests.is_empty() {
			return None;
		}
		for request in &requests {
			if let Some(process) = self.by_pid.get_mut(&request.pid) {
				process.pss.sent();
			}
		}
		Some(pss::read(requests))
	}

	/// Applies PSS readings, calling `on_change` for each process whose
	/// memory changed.
	pub fn pss_received(&mut self, batch: PssBatch, mut on_change: impl FnMut(i32, Change)) {
		self.pss.received(&batch);
		for (request, outcome) in &batch.0 {
			// Skip processes that exited, including ones whose pid was reused.
			let Some(process) = self
				.by_pid
				.get_mut(&request.pid)
				.filter(|process| process.starttime == request.starttime)
			else {
				continue;
			};
			process.pss.received(outcome, self.generation);
			let mut changed = Fields::NONE;
			set(
				&mut process.memory_bytes,
				process.pss.memory(process.rss_bytes),
				Fields::MEMORY,
				&mut changed,
			);
			if changed != Fields::NONE {
				on_change(request.pid, Change::Updated(changed));
			}
		}
	}

	/// Updates the process with `pid` from `stat`, or adds it if it is new.
	fn sample(&mut self, pid: i32, stat: &Stat, elapsed: f64) -> Option<Change> {
		// Only diff against the previous sample if it's the *same* process
		// (same pid *and* starttime); otherwise the pid was reused.
		let Some(process) = self
			.by_pid
			.get_mut(&pid)
			.filter(|process| process.starttime == stat.starttime)
		else {
			self.add(pid, stat);
			return Some(Change::Added);
		};

		let counters = Counters {
			cpu_ticks: stat.utime + stat.stime,
			io_bytes: read_io(&mut self.proc_fs, pid, &mut process.io_readable),
		};
		let rate = |current: u64, previous: u64| {
			if elapsed > 0.0 {
				current.saturating_sub(previous) as f64 / elapsed
			} else {
				0.0
			}
		};
		let cpu =
			rate(counters.cpu_ticks, process.counters.cpu_ticks) / self.ticks_per_second * 100.0;
		let disk = rate(counters.io_bytes, process.counters.io_bytes);
		process.counters = counters;

		let mut changed = Fields::NONE;
		if process.comm.as_bytes() != self.proc_fs.comm(stat) {
			// Only on exec or prctl(PR_SET_NAME).
			process.comm = String::from_utf8_lossy(self.proc_fs.comm(stat)).into_owned();
			process.name = if process.kernel {
				// Kernel threads have no command line, and the kernel already
				// reports their full names.
				process.comm.clone()
			} else {
				full_name(&mut self.proc_fs, pid, &process.comm)
			};
			changed |= Fields::NAME;
		}
		set(
			&mut process.status,
			stat.state,
			Fields::STATUS,
			&mut changed,
		);
		set(&mut process.cpu, cpu, Fields::CPU, &mut changed);
		process.rss_bytes = stat.rss * self.page_size;
		let memory = process.pss.memory(process.rss_bytes);
		set(
			&mut process.memory_bytes,
			memory,
			Fields::MEMORY,
			&mut changed,
		);
		set(&mut process.disk_bytes, disk, Fields::DISK, &mut changed);

		if process.ppid != stat.ppid {
			// Reparented, e.g. to a subreaper after its parent exited.
			self.children.unlink(process.ppid, pid);
			self.children.link(stat.ppid, pid);
			process.ppid = stat.ppid;
		}

		let age = self.generation - process.first_seen;
		if !process.kernel
			&& (age < CGROUP_SETTLE_REFRESHES
				|| self.generation.is_multiple_of(CGROUP_RECHECK_REFRESHES))
			&& let Ok(path) = self.proc_fs.cgroup(pid)
		{
			process.unit = Some(self.units.intern(path));
		}

		process.last_seen = self.generation;
		(changed != Fields::NONE).then_some(Change::Updated(changed))
	}

	fn add(&mut self, pid: i32, stat: &Stat) {
		let mut io_readable = true;
		let io_bytes = read_io(&mut self.proc_fs, pid, &mut io_readable);
		let kernel = stat.is_kernel_thread();
		let comm = String::from_utf8_lossy(self.proc_fs.comm(stat)).into_owned();
		let name = if kernel {
			comm.clone()
		} else {
			full_name(&mut self.proc_fs, pid, &comm)
		};
		// Kernel threads all live in the root cgroup.
		let unit = if kernel {
			None
		} else {
			self.proc_fs
				.cgroup(pid)
				.ok()
				.map(|path| self.units.intern(path))
		};

		if let Some(unit) = unit {
			self.units_changed.insert(unit);
		}

		let process = Process {
			pid,
			ppid: stat.ppid,
			name,
			comm,
			status: stat.state,
			cpu: 0.0,
			memory_bytes: stat.rss * self.page_size,
			disk_bytes: 0.0,
			network: 0.0,
			user: stat.uid,
			kernel,
			unit,
			window_app: None,
			starttime: stat.starttime,
			first_seen: self.generation,
			last_seen: self.generation,
			counters: Counters {
				cpu_ticks: stat.utime + stat.stime,
				io_bytes,
			},
			io_readable,
			rss_bytes: stat.rss * self.page_size,
			pss: PssState::default(),
		};
		if let Some(previous) = self.by_pid.insert(pid, process) {
			// The pid was reused.
			self.children.unlink(previous.ppid, pid);
		}
		self.children.link(stat.ppid, pid);
	}

	fn remove_exited(&mut self, on_change: &mut impl FnMut(i32, Change)) {
		let generation = self.generation;
		let children = &mut self.children;
		let units_changed = &mut self.units_changed;
		self.by_pid.retain(|&pid, process| {
			let live = process.last_seen == generation;
			if !live {
				children.unlink(process.ppid, pid);
				units_changed.extend(process.unit);
				on_change(pid, Change::Removed);
			}
			live
		});

		// Every launch creates a scope; forget those whose processes are gone.
		if generation.is_multiple_of(CGROUP_RECHECK_REFRESHES) {
			self.units
				.retain_used(self.by_pid.values().filter_map(|process| process.unit));
		}
	}

	/// Flags the PSS readings of processes sharing a cgroup with one that
	/// started or exited. Sharing happens mostly within an app (a browser's
	/// renderers fork from one zygote), which usually has its own cgroup.
	fn mark_sharing_changed(&mut self) {
		if self.units_changed.is_empty() {
			return;
		}
		for process in self.by_pid.values_mut() {
			if process
				.unit
				.is_some_and(|unit| self.units_changed.contains(&unit))
			{
				process.pss.mark_stale();
			}
		}
		self.units_changed.clear();
	}

	/// Marks the units (or, inside shared services, the processes) that show a
	/// window. Cheap enough to redo on every refresh: it's linear in the
	/// number of windows and units, and app lookups are cached.
	fn match_windows(&mut self) {
		self.units.clear_windows();
		for process in self.by_pid.values_mut() {
			process.window_app = None;
		}
		let Some(windows) = &self.windows else {
			return;
		};

		for window in windows.iter() {
			let app = window
				.app_id
				.as_deref()
				.map(|id| self.units.desktop.find_or_raw(id));

			// niri knows the window's pid.
			if let Some(process) = window.pid.and_then(|pid| self.by_pid.get_mut(&pid))
				&& let Some((desktop, unit)) =
					process.unit.and_then(|unit| self.units.with_desktop(unit))
			{
				let app = app
					.or_else(|| unit.named_app.clone())
					.unwrap_or_else(|| desktop.find_or_raw(&process.name));
				if unit.is_dedicated() {
					unit.window_app = Some(app);
				} else {
					// E.g. an app the compositor spawned into its own service.
					process.window_app = Some(app);
				}
			} else if let Some(app) = app {
				// Otherwise, every unit named after the window's app shows it.
				self.units.mark_named(&app);
			}
		}
	}
}

impl Index<i32> for Processes {
	type Output = Process;

	fn index(&self, pid: i32) -> &Process {
		&self.by_pid[&pid]
	}
}

/// Stores `value` in `slot`, adding `field` to `changed` if it differed.
fn set<T: PartialEq>(slot: &mut T, value: T, field: Fields, changed: &mut Fields) {
	if *slot != value {
		*slot = value;
		*changed |= field;
	}
}

/// Reads the bytes read + written, or 0 if unavailable.
fn read_io(proc_fs: &mut ProcFs, pid: i32, readable: &mut bool) -> u64 {
	if !*readable {
		return 0;
	}
	match proc_fs.io(pid) {
		Ok((read, write)) => read + write,
		Err(ReadError::Denied) => {
			*readable = false;
			0
		}
		Err(_) => 0,
	}
}

/// `TASK_COMM_LEN - 1`: the kernel keeps at most this many bytes of a user
/// process's name, so a name this long may have been cut off. Not
/// configurable, and not queryable at runtime: a fixed part of the ABI
/// (`prctl(PR_SET_NAME)` documents it). Longer names do appear, for kernel
/// threads, whose full names the kernel keeps separately; those pass through.
const COMM_MAX_LEN: usize = 15;

/// `comm`, completed from the command line where the kernel cut it off, and
/// with Nix's wrapper naming undone: `wrapProgram` renames `foo` to
/// `.foo-wrapped`, which becomes the `comm`, and passes `foo` as `argv[0]`.
fn full_name(proc_fs: &mut ProcFs, pid: i32, comm: &str) -> String {
	if comm.len() < COMM_MAX_LEN && !comm.starts_with('.') {
		return comm.to_owned();
	}
	let Ok(argv0) = proc_fs.argv0(pid) else {
		return comm.to_owned();
	};
	complete_name(comm, &String::from_utf8_lossy(argv0)).to_owned()
}

/// The part of [`full_name`] that doesn't read `/proc`.
///
/// The program's file name from `argv[0]` replaces `comm` only when they
/// agree, since some programs name themselves (`Isolated Web Co`) or rewrite
/// their command line into a title (`helium --type=renderer …`).
fn complete_name<'a>(comm: &'a str, argv0: &'a str) -> &'a str {
	let file_name = |path: &'a str| path.rsplit('/').next().unwrap_or(path);
	// The first argument's first word, for titles that put the program and
	// its options in one string, then all of it, for paths with spaces.
	let first_word = argv0.split(' ').next().unwrap_or(argv0);
	let candidates = [first_word, argv0].map(file_name);

	for name in candidates {
		if name.is_empty() {
			continue;
		}
		// `ghostty` for `.ghostty-wrappe(d)`.
		if comm.starts_with('.') && format!(".{name}-wrapped").starts_with(comm) {
			return name;
		}
		if name.len() > comm.len() && name.starts_with(comm) {
			// `Discord` for `.Discord-wrapped`, when that is `argv[0]`.
			return name
				.strip_prefix('.')
				.and_then(|name| name.strip_suffix("-wrapped"))
				.unwrap_or(name);
		}
	}
	comm
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn completes_cut_off_names_from_the_command_line() {
		let comm = "rust-analyzer-p";
		assert_eq!(
			complete_name(comm, "/nix/store/abc-ra/bin/rust-analyzer-proc-macro-srv"),
			"rust-analyzer-proc-macro-srv"
		);
		// A title with options, some holding slashes.
		assert_eq!(
			complete_name(
				"xdg-desktop-por",
				"/usr/libexec/xdg-desktop-portal-gtk --opt=/a/b"
			),
			"xdg-desktop-portal-gtk"
		);
		// Names that don't match the command line stay as they are.
		assert_eq!(
			complete_name("Isolated Web Co", "/usr/lib/firefox/firefox"),
			"Isolated Web Co"
		);
		assert_eq!(complete_name("kworker/u8:2-ev", ""), "kworker/u8:2-ev");
		// Nix wrappers, cut off or not, with the real name as `argv[0]`...
		assert_eq!(complete_name(".ghostty-wrappe", "ghostty"), "ghostty");
		assert_eq!(
			complete_name(".claude-wrapped", "/etc/profiles/bin/claude"),
			"claude"
		);
		assert_eq!(
			complete_name(".foo-wrapped", "/nix/store/x-foo/bin/foo"),
			"foo"
		);
		// ...or the wrapped file itself.
		assert_eq!(
			complete_name(".Discord-wrappe", "/opt/Discord/.Discord-wrapped --flag"),
			"Discord"
		);
		// A dotted name that isn't a wrapper stays.
		assert_eq!(complete_name(".hidden", "/home/me/.hidden"), ".hidden");
	}
}
