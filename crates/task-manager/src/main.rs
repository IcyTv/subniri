mod procfs_reader;

use std::{
	cmp::Ordering,
	collections::HashMap,
	time::{Duration, Instant},
};

use daemon_common::{NetMonProxy, ProcessTraffic};

use float_ord::FloatOrd;
use human_bytes::human_bytes;
use iced::{
	Color, Element, Length, Padding, Subscription, Task, Theme,
	alignment::Vertical,
	mouse::Interaction,
	theme,
	widget::{column, container, mouse_area, row, text},
};
use neo_widgets::{appearance::Appearance, style::Colors, widgets::neo_virtual_list};
use nix::unistd::{SysconfVar, sysconf};
use procfs::process::ProcState;
use strum::VariantArray;

use crate::procfs_reader::{ProcFs, ReadError};

fn main() -> Result<(), Box<dyn std::error::Error>> {
	log::init!("task-manager")?;

	let app = iced::application(TaskManager::new, TaskManager::update, TaskManager::view)
		.theme(|task_manager: &TaskManager| task_manager.apperance.colors().iced_theme())
		.style(TaskManager::style)
		.subscription(TaskManager::subscription);

	Ok(app.run()?)
}

#[derive(Debug, Clone)]
enum Message {
	Tick,
	NetConnected(Result<NetMonProxy<'static>, NetError>),
	NetSnapshot(Result<ProcessTraffic, NetError>),
	SortBy(Header),
	Noop,
}

#[derive(Debug, Clone)]
enum NetError {
	/// The helper isn't installed or can't attach its probes; stop asking.
	Unavailable(String),
	/// A single request failed; try again on the next tick.
	Transient(String),
}

impl From<zbus::Error> for NetError {
	fn from(error: zbus::Error) -> Self {
		match &error {
			zbus::Error::FDO(fdo)
				if matches!(
					**fdo,
					zbus::fdo::Error::ServiceUnknown(_) | zbus::fdo::Error::NotSupported(_)
				) =>
			{
				Self::Unavailable(error.to_string())
			}
			_ => Self::Transient(error.to_string()),
		}
	}
}

impl From<zbus::fdo::Error> for NetError {
	fn from(error: zbus::fdo::Error) -> Self {
		zbus::Error::from(error).into()
	}
}

/// Connection to the privileged `subniri-netmon` helper on the system bus.
enum Net {
	Connecting,
	Ready {
		proxy: NetMonProxy<'static>,
		pending: bool,
		previous: Option<(Instant, ProcessTraffic)>,
	},
	Unavailable,
}

async fn connect_netmon() -> Result<NetMonProxy<'static>, NetError> {
	let connection = zbus::Connection::system().await?;
	// Building the proxy reads its properties, which D-Bus activates the helper.
	let proxy = NetMonProxy::new(&connection).await?;
	if proxy.available().await? {
		Ok(proxy)
	} else {
		Err(NetError::Unavailable("eBPF probes not attached".into()))
	}
}

struct TaskManager {
	apperance: Appearance,
	every: Duration,
	proc_fs: ProcFs,
	ticks_per_second: f64,
	page_size: u64,

	/// Every live process, updated in place on each refresh.
	processes: HashMap<i32, Process>,
	/// Pids in display order, kept sorted by `sort_order`.
	order: Vec<i32>,
	/// Incremented on every refresh; processes not stamped with it have exited.
	generation: u64,
	last_sample: Instant,
	/// Scratch buffers reused across refreshes.
	pids: Vec<i32>,
	/// Pids that are new or whose sort key changed and must be (re)inserted into `order`.
	moved: Vec<i32>,

	net: Net,
	sort_order: Header,
}

impl TaskManager {
	fn new() -> (Self, Task<Message>) {
		let every = Duration::from_millis(500);
		let apperance = Appearance::default();
		let page_size = sysconf(SysconfVar::PAGE_SIZE)
			.inspect_err(|e| log::warn!("Failed to get page size, assuming 4096: {e}"))
			.ok()
			.flatten()
			.unwrap_or(4096) as u64;

		(
			Self {
				apperance,
				every,
				proc_fs: ProcFs::open().expect("Can't open /proc"),
				ticks_per_second: procfs::ticks_per_second() as f64,
				page_size,

				processes: HashMap::new(),
				order: Vec::new(),
				generation: 0,
				last_sample: Instant::now(),
				pids: Vec::new(),
				moved: Vec::new(),

				net: Net::Connecting,
				sort_order: Header::Pid,
			},
			Task::perform(connect_netmon(), Message::NetConnected),
		)
	}

	fn subscription(&self) -> Subscription<Message> {
		let tick = iced::time::every(self.every).map(|_| Message::Tick);

		Subscription::batch([tick])
	}

	fn update(&mut self, message: Message) -> Task<Message> {
		match message {
			Message::Tick => {
				self.refresh();
				self.request_net_snapshot()
			}
			Message::NetConnected(Ok(proxy)) => {
				self.net = Net::Ready {
					proxy,
					pending: false,
					previous: None,
				};
				Task::none()
			}
			Message::NetConnected(Err(error)) => {
				self.handle_net_error(error);
				Task::none()
			}
			Message::NetSnapshot(result) => {
				if let Net::Ready { pending, .. } = &mut self.net {
					*pending = false;
				}
				match result {
					Ok(snapshot) => self.apply_net_snapshot(snapshot),
					Err(error) => self.handle_net_error(error),
				}
				Task::none()
			}
			Message::SortBy(header) => {
				self.sort_order = header;
				self.resort();
				Task::none()
			}
			Message::Noop => Task::none(),
		}
	}

	/// Re-reads `/proc`. In steady state this allocates nothing: files are read
	/// into reused buffers and existing entries are updated in place.
	///
	/// Every process's `stat` is read on every refresh, whatever its state: the
	/// state is only a snapshot of the main thread, so a "sleeping" process may
	/// have run for most of the interval (or have busy worker threads), and its
	/// RSS can change while it sleeps (reclaim, swap-out, other threads).
	fn refresh(&mut self) {
		let now = Instant::now();
		let elapsed = now.duration_since(self.last_sample).as_secs_f64();
		self.last_sample = now;
		self.generation += 1;
		let generation = self.generation;
		let sort_order = self.sort_order;

		if let Err(e) = self.proc_fs.list_pids(&mut self.pids) {
			log::error!("Failed to list /proc: {e}");
			return;
		}

		for &pid in &self.pids {
			let stat = match self.proc_fs.stat(pid) {
				Ok(stat) => stat,
				Err(ReadError::Gone) => continue,
				Err(e) => {
					log::error!("Failed to read stat of process {pid}: {e}");
					continue;
				}
			};
			let total_ticks = stat.utime + stat.stime;
			let memory_bytes = stat.rss * self.page_size;

			// Only diff against the previous sample if it's the *same* process
			// (same pid *and* starttime) - otherwise the pid was reused.
			if let Some(process) = self
				.processes
				.get_mut(&pid)
				.filter(|process| process.starttime == stat.starttime)
			{
				let (read_bytes, write_bytes) =
					read_io(&mut self.proc_fs, pid, &mut process.io_readable);
				let (cpu, disk) = if elapsed > 0.0 {
					let delta_ticks = total_ticks.saturating_sub(process.total_ticks);
					let delta_io = read_bytes.saturating_sub(process.read_bytes)
						+ write_bytes.saturating_sub(process.write_bytes);
					(
						(delta_ticks as f64 / self.ticks_per_second) / elapsed * 100.0,
						delta_io as f64 / elapsed,
					)
				} else {
					(0.0, 0.0)
				};

				let comm = self.proc_fs.comm(&stat);
				let name = process.name.as_bytes() != comm;
				if name {
					// Only on exec or prctl(PR_SET_NAME).
					process.name = String::from_utf8_lossy(comm).into_owned();
				}
				let status = replace(&mut process.status, stat.state);
				let cpu = replace(&mut process.cpu, cpu);
				let memory = replace(&mut process.memory_bytes, memory_bytes);
				let disk = replace(&mut process.disk_bytes, disk);
				process.total_ticks = total_ticks;
				process.read_bytes = read_bytes;
				process.write_bytes = write_bytes;
				process.seen = generation;

				let key_changed = match sort_order {
					Header::Name => name,
					Header::Status => status,
					Header::Cpu => cpu,
					Header::Memory => memory,
					Header::Disk => disk,
					Header::Network | Header::Pid => false,
				};
				if key_changed {
					process.moved = true;
					self.moved.push(pid);
				}
			} else {
				let mut io_readable = true;
				let (read_bytes, write_bytes) = read_io(&mut self.proc_fs, pid, &mut io_readable);
				// Replaces the old entry if the pid was reused; `moved` makes
				// `reposition` drop its stale slot in `order`.
				self.processes.insert(
					pid,
					Process {
						name: String::from_utf8_lossy(self.proc_fs.comm(&stat)).into_owned(),
						pid,
						starttime: stat.starttime,
						status: stat.state,
						cpu: 0.0,
						memory_bytes,
						disk_bytes: 0.0,
						network: 0.0,
						total_ticks,
						read_bytes,
						write_bytes,
						io_readable,
						seen: generation,
						moved: true,
					},
				);
				self.moved.push(pid);
			}
		}

		let before = self.processes.len();
		self.processes
			.retain(|_, process| process.seen == generation);
		let exited = self.processes.len() != before;

		if exited || !self.moved.is_empty() {
			self.reposition();
		}
	}

	/// Removes exited and moved pids from `order`, then inserts the moved ones
	/// at their sorted positions.
	fn reposition(&mut self) {
		let processes = &self.processes;
		let sort_order = self.sort_order;
		let cmp = |a: &i32, b: &i32| compare(sort_order, &processes[a], &processes[b]);

		// Removing elements from a sorted list keeps it sorted.
		self.order
			.retain(|pid| processes.get(pid).is_some_and(|process| !process.moved));

		// Each binary insert costs O(log n) comparisons plus a memmove of the
		// tail; appending and re-sorting costs O(n + k log k) comparisons
		// because the sort merges the existing sorted run. Cheap memmoves of
		// `i32`s make inserts win until k comparisons per element approach n.
		let n = self.order.len();
		let log_n = (usize::BITS - n.leading_zeros()) as usize;
		if self.moved.len() * log_n <= n {
			for &pid in &self.moved {
				let index = self
					.order
					.partition_point(|other| cmp(other, &pid) == Ordering::Less);
				self.order.insert(index, pid);
			}
		} else {
			self.order.extend_from_slice(&self.moved);
			self.order.sort_by(cmp);
		}

		for pid in self.moved.drain(..) {
			if let Some(process) = self.processes.get_mut(&pid) {
				process.moved = false;
			}
		}
	}

	fn resort(&mut self) {
		let processes = &self.processes;
		let sort_order = self.sort_order;
		self.order
			.sort_by(|a, b| compare(sort_order, &processes[a], &processes[b]));
	}

	fn request_net_snapshot(&mut self) -> Task<Message> {
		let Net::Ready { proxy, pending, .. } = &mut self.net else {
			return Task::none();
		};
		if *pending {
			return Task::none();
		}
		*pending = true;
		let proxy = proxy.clone();
		Task::perform(
			async move { proxy.snapshot().await.map_err(NetError::from) },
			Message::NetSnapshot,
		)
	}

	fn apply_net_snapshot(&mut self, snapshot: ProcessTraffic) {
		let Net::Ready { previous, .. } = &mut self.net else {
			return;
		};
		let now = Instant::now();
		let by_network = self.sort_order == Header::Network;

		if let Some((at, prev)) = previous.as_ref() {
			let elapsed = now.duration_since(*at).as_secs_f64();
			if elapsed > 0.0 {
				for (&pid, process) in &mut self.processes {
					// Entries are dropped when a process exits, so a reused pid starts
					// below its old counters; saturating_sub turns that into 0.
					let rate = u32::try_from(pid)
						.ok()
						.and_then(|pid| {
							let (tx, rx) = snapshot.get(&pid)?;
							let (prev_tx, prev_rx) = prev.get(&pid).copied().unwrap_or((0, 0));
							let delta = tx.saturating_sub(prev_tx) + rx.saturating_sub(prev_rx);
							Some(delta as f64 / elapsed)
						})
						.unwrap_or(0.0);
					if replace(&mut process.network, rate) && by_network {
						process.moved = true;
						self.moved.push(pid);
					}
				}
			}
		}
		*previous = Some((now, snapshot));

		if !self.moved.is_empty() {
			self.reposition();
		}
	}

	fn handle_net_error(&mut self, error: NetError) {
		match error {
			NetError::Unavailable(reason) => {
				log::info!("Per-process network usage unavailable: {reason}");
				self.net = Net::Unavailable;
				for process in self.processes.values_mut() {
					process.network = 0.0;
				}
				if self.sort_order == Header::Network {
					self.resort();
				}
			}
			NetError::Transient(reason) => {
				log::debug!("Network snapshot failed: {reason}");
				if matches!(self.net, Net::Connecting) {
					self.net = Net::Unavailable;
				}
			}
		}
	}

	fn view(&self) -> Element<'_, Message> {
		const ROW_HEIGHT: f32 = 20.0;
		const COLUMNS: [u16; 7] = [3, 1, 1, 1, 1, 1, 1];

		let colors = self.apperance.colors();
		let net_ready = matches!(self.net, Net::Ready { .. });

		// Values are formatted here rather than on refresh: the virtual list only
		// builds the visible rows, so this formats a few dozen values, not all.
		let list = neo_virtual_list(self.order.len(), ROW_HEIGHT, move |index| {
			let proc = &self.processes[&self.order[index]];
			let bg = if index % 2 == 0 {
				colors.white
			} else {
				colors.disabled_background
			};

			row![
				cell(&proc.name, COLUMNS[0], bg),
				cell(state_name(proc.status), COLUMNS[1], bg),
				cell(format!("{:.1}%", proc.cpu), COLUMNS[2], bg),
				cell(human_bytes(proc.memory_bytes as f64), COLUMNS[3], bg),
				cell(human_bytes(proc.disk_bytes), COLUMNS[4], bg),
				if net_ready {
					cell(human_bytes(proc.network), COLUMNS[5], bg)
				} else {
					cell("—", COLUMNS[5], bg)
				},
				cell(&proc.pid, COLUMNS[6], bg),
			]
			.into()
		});

		let header = row(Header::VARIANTS
			.into_iter()
			.zip(COLUMNS)
			.map(|(header, portion)| header.view(portion, &colors)))
		.height(ROW_HEIGHT)
		.padding(Padding::ZERO.right(list.gutter_width()));

		column![header, list].into()
	}

	fn style(&self, _theme: &Theme) -> theme::Style {
		let colors = self.apperance.colors();

		theme::Style {
			background_color: colors.canvas,
			text_color: colors.text,
		}
	}
}

/// Reads `(read_bytes, write_bytes)`, or zeros if unavailable. `/proc/<pid>/io`
/// needs ptrace access, so after a denial it isn't retried for that process.
fn read_io(proc_fs: &mut ProcFs, pid: i32, readable: &mut bool) -> (u64, u64) {
	if !*readable {
		return (0, 0);
	}
	match proc_fs.io(pid) {
		Ok(io) => io,
		Err(ReadError::Denied) => {
			*readable = false;
			(0, 0)
		}
		Err(_) => (0, 0),
	}
}

/// Stores `value` in `slot`, returning whether it differed.
fn replace<T: PartialEq>(slot: &mut T, value: T) -> bool {
	if *slot == value {
		false
	} else {
		*slot = value;
		true
	}
}

/// A total order (ties broken by pid), as required for binary-search inserts.
fn compare(order: Header, a: &Process, b: &Process) -> Ordering {
	match order {
		Header::Name => a.name.cmp(&b.name),
		Header::Status => cmp_status(a.status, b.status),
		Header::Cpu => FloatOrd(b.cpu).cmp(&FloatOrd(a.cpu)),
		Header::Memory => b.memory_bytes.cmp(&a.memory_bytes),
		Header::Disk => FloatOrd(b.disk_bytes).cmp(&FloatOrd(a.disk_bytes)),
		Header::Network => FloatOrd(b.network).cmp(&FloatOrd(a.network)),
		Header::Pid => Ordering::Equal,
	}
	.then(a.pid.cmp(&b.pid))
}

fn cmp_status(a: Option<ProcState>, b: Option<ProcState>) -> Ordering {
	match (a, b) {
		(Some(a), Some(b)) => cmp_proc_state(a, b),
		(Some(_), None) => Ordering::Less,
		(None, Some(_)) => Ordering::Greater,
		(None, None) => Ordering::Equal,
	}
}

fn cmp_proc_state(a: ProcState, b: ProcState) -> Ordering {
	use ProcState::*;
	const ORDER: [ProcState; 11] = [
		Running, Sleeping, Waiting, Zombie, Stopped, Tracing, Dead, Wakekill, Waking, Parked, Idle,
	];

	match (
		ORDER.iter().position(|x| *x == a),
		ORDER.iter().position(|x| *x == b),
	) {
		(Some(a), Some(b)) => a.cmp(&b),
		(Some(_), None) => Ordering::Greater,
		(None, Some(_)) => Ordering::Less,
		(None, None) => Ordering::Equal,
	}
}

fn state_name(state: Option<ProcState>) -> &'static str {
	match state {
		Some(ProcState::Running) => "Running",
		Some(ProcState::Sleeping) => "Sleeping",
		Some(ProcState::Waiting) => "Waiting",
		Some(ProcState::Zombie) => "Zombie",
		Some(ProcState::Stopped) => "Stopped",
		Some(ProcState::Tracing) => "Tracing",
		Some(ProcState::Dead) => "Dead",
		Some(ProcState::Wakekill) => "Wakekill",
		Some(ProcState::Waking) => "Waking",
		Some(ProcState::Parked) => "Parked",
		Some(ProcState::Idle) => "Idle",
		None => "Unknown",
	}
}

#[derive(strum::VariantArray, Clone, Copy, Debug, PartialEq, Eq)]
enum Header {
	Name,
	Status,
	Cpu,
	Memory,
	Disk,
	Network,
	Pid,
}

impl Header {
	fn name(&self) -> &'static str {
		match self {
			Self::Name => "Name",
			Self::Status => "Status",
			Self::Cpu => "CPU",
			Self::Memory => "Memory",
			Self::Disk => "Disk",
			Self::Network => "Network",
			Self::Pid => "Pid",
		}
	}

	fn view<'a>(&'a self, portion: u16, colors: &Colors) -> Element<'a, Message> {
		mouse_area(cell(self.name(), portion, colors.canvas))
			.interaction(Interaction::Pointer)
			.on_press(Message::SortBy(*self))
			.into()
	}
}

fn cell<'a>(content: impl text::IntoFragment<'a>, portion: u16, bg: Color) -> Element<'a, Message> {
	container(text(content))
		.width(Length::FillPortion(portion))
		.height(Length::Fill)
		.align_y(Vertical::Center)
		.padding(Padding::ZERO.left(4.0))
		.style(move |_| container::Style {
			background: Some(bg.into()),
			..Default::default()
		})
		.into()
}

#[derive(Debug)]
struct Process {
	name: String,
	pid: i32,
	/// With `pid`, identifies the process across pid reuse.
	starttime: u64,
	status: Option<ProcState>,
	/// Percent of one CPU over the last interval.
	cpu: f64,
	memory_bytes: u64,
	/// Bytes per second read + written over the last interval.
	disk_bytes: f64,
	/// Bytes per second sent + received, from the last two helper snapshots.
	network: f64,

	// Counters from the previous sample, for the rates above.
	total_ticks: u64,
	read_bytes: u64,
	write_bytes: u64,
	io_readable: bool,
	/// The refresh generation this process was last seen in.
	seen: u64,
	/// Queued in `TaskManager::moved`; its slot in `order` is stale.
	moved: bool,
}
