use std::path::{Path, PathBuf};

use futures::future::BoxFuture;
use human_bytes::human_bytes;
use iced::{
	Alignment, Border, Color, Element, Length, Padding, Subscription, Task, font,
	widget::{Column, column, container, row, space, svg, text},
};
use jiff::{
	RoundMode, SignedDuration, Span, SpanRelativeTo, SpanRound, Timestamp, Unit as TimeUnit,
	ZonedDifference,
	fmt::friendly::{Designator, Spacing, SpanPrinter},
	tz::TimeZone,
};
use neo_widgets::{
	phosphor_icon,
	style::COLORS,
	widgets::{
		CELL_PADDING_X, ColumnWidths, NeoButtonStyle, NeoContentSurfaceStyle, NeoSurfaceStyle,
		TableColumn, TableRow, detail, neo_button, neo_card, neo_scrollable, neo_segmented,
		neo_segmented_enum, neo_table, neo_text_input, neo_toggle, scroll_row_into_view, spinner,
	},
};
use zbus_systemd::zbus;

use crate::ui::{BadgeSize, initials_badge};

use self::unit::{
	Automount, AutomountState, Device, Mount, PathUnit, Relation, ResourceScope, Resources, Scope,
	Service, Socket, Swap, Timer, Unit, Units,
};

mod unit;

const MONO: font::Font = font::Font::MONOSPACE;
const ROW_HEIGHT: f32 = 44.0;
const UNITS_TABLE: &str = "services-units";

#[derive(Debug, Clone)]
pub enum Message {
	UnitsLoaded(Result<Units, zbus::Error>),
	/// A change from systemd or from a request.
	Units(unit::Event),
	/// Time to re-read the focused unit's unsignalled properties.
	Poll,
	/// A column's edge was dragged to make it this wide.
	ResizeColumn(UnitColumn, f32),
	/// The table was scrolled sideways to this offset.
	ScrollX(f32),

	ChangeScope(Scope),

	/// Focus a unit by name, or none.
	Focus(Option<String>),
	/// Open a file or directory in the user's default application for it.
	Open(PathBuf),
}

pub struct ServicesPage {
	units: Option<Units>,
	widths: ColumnWidths<UnitColumn>,
	scroll_x: f32,

	scope: Scope,
}

impl ServicesPage {
	pub fn new() -> (Self, Task<Message>) {
		let scope = Scope::User;
		(
			Self {
				units: None,
				widths: ColumnWidths::default(),
				scroll_x: 0.0,

				scope,
			},
			Task::perform(Units::new(scope), Message::UnitsLoaded),
		)
	}

	pub fn subscription(&self) -> Subscription<Message> {
		let poll = self
			.units
			.as_ref()
			.and_then(Units::focused)
			.map(|_| iced::time::every(unit::POLL_INTERVAL).map(|_| Message::Poll));

		Subscription::batch([
			unit::subscription(self.scope).map(Message::Units),
			poll.unwrap_or_else(Subscription::none),
		])
	}

	pub fn update(&mut self, msg: Message) -> Task<Message> {
		match msg {
			// Unless the scope changed again while loading.
			Message::UnitsLoaded(Ok(units)) if units.scope() == self.scope => {
				self.units = Some(units);
			}
			Message::UnitsLoaded(Ok(_)) => {}
			Message::UnitsLoaded(Err(e)) => {
				log::error!("Failed to connect to systemd: {e}");
			}
			Message::Units(event) => {
				if let Some(units) = &mut self.units {
					return follow_up(units.apply(event));
				}
			}
			Message::Poll => {
				if let Some(units) = &self.units {
					return follow_up(units.poll());
				}
			}
			Message::ResizeColumn(column, width) => self.widths.set(column, width),
			Message::ScrollX(offset) => self.scroll_x = offset,
			Message::ChangeScope(scope) => {
				if scope != self.scope {
					self.scope = scope;
					self.units = None;
					return Task::perform(Units::new(scope), Message::UnitsLoaded);
				}
			}
			Message::Focus(name) => {
				if let Some(units) = &mut self.units {
					// E.g. when followed from another unit's relations.
					let scroll = name
						.as_deref()
						.and_then(|name| units.index_of(name))
						.map_or_else(Task::none, |index| {
							scroll_row_into_view(UNITS_TABLE, index, ROW_HEIGHT)
						});
					return Task::batch([follow_up(units.focus(name.as_deref())), scroll]);
				}
			}
			Message::Open(path) => {
				return Task::future(async move {
					if let Err(e) = crate::portal::open_file(&path).await {
						log::error!("Failed to open {}: {e}", path.display());
					}
				})
				.discard();
			}
		}

		Task::none()
	}

	pub fn view(&self) -> Element<'_, Message> {
		let content: Element<'_, Message> = if let Some(units) = &self.units {
			column![
				text(format!("SYSTEMD · {} UNITS · 0 FAILED", units.num_units()))
					.font(MONO)
					.size(12.0),
				row![
					text("Services").size(40.0).weight(font::Weight::Bold),
					space::horizontal(),
					neo_segmented_enum(&[Scope::User, Scope::System], self.scope)
						.on_select(Message::ChangeScope),
				],
				row![
					neo_text_input("Filter units...", ""),
					neo_segmented(["All", "Running", "Failed", "Inactive"], 0),
				]
				.align_y(Alignment::Center)
				.spacing(12.0),
				self.units(units),
			]
			.height(Length::Fill)
			.spacing(16.0)
			.into()
		} else {
			row![spinner(), text("Connecting to systemd...")]
				.align_y(Alignment::Center)
				.width(Length::Fill)
				.height(Length::Fill)
				.into()
		};

		let sidebar = self
			.units
			.as_ref()
			.and_then(Units::focused)
			.map(|unit| self.sidebar(unit));

		row![
			neo_card(content).width(Length::Fill).height(Length::Fill),
			sidebar
		]
		.width(Length::Fill)
		.height(Length::Fill)
		.into()
	}

	fn units<'a>(&'a self, data: &'a Units) -> Element<'a, Message> {
		let focused = data.focused_name();
		neo_table(&self.widths, data.num_units(), move |index| {
			let unit = &data.units()[index];
			TableRow::cells(move |column: UnitColumn| match column {
				UnitColumn::Unit => column![
					text(&unit.name).wrapping(text::Wrapping::None),
					text(&unit.description)
						.size(12.0)
						.wrapping(text::Wrapping::None),
				]
				.padding([0.0, CELL_PADDING_X])
				.into(),
				// UnitColumn::Load => cell(&unit.load_state),
				UnitColumn::Active => container(unit.active_state.view(&unit.sub_state))
					.center_y(Length::Fill)
					.width(Length::Fill)
					.padding(6.0)
					.into(),
			})
			.selected(focused == Some(unit.name.as_str()))
			.on_press(Message::Focus(Some(unit.name.clone())))
		})
		.row_height(ROW_HEIGHT)
		.id(UNITS_TABLE)
		.on_resize(Message::ResizeColumn)
		.scroll_x(self.scroll_x, Message::ScrollX)
		.into()
	}

	fn sidebar<'a>(&'a self, unit: &'a Unit) -> Element<'a, Message> {
		let name = &unit.name;

		neo_card(
			column![
				row![
					initials_badge(name, BadgeSize::Large),
					column![
						text(name).size(16.0).weight(font::Weight::Bold),
						text(&unit.description).size(12.0)
					]
					.spacing(4.0)
					.width(Length::Fill),
					neo_button(svg(phosphor_icon!("x")).width(16.0).height(16.0))
						.on_press(Message::Focus(None)),
				]
				.spacing(12.0)
				.width(Length::Fill),
				row![
					unit.state.view_with_substate(&unit.sub_state),
					unit.active_since().map(|since| chip(
						format!("since {}", display_elapsed(since)),
						COLORS.white
					)),
				]
				.spacing(6.0)
				.width(Length::Fill),
				self.unit_controls(),
				self.start_on_login(unit),
				neo_scrollable(self.details(unit)).height(Length::Fill),
			]
			.width(Length::Fill)
			.height(Length::Fill)
			.spacing(16.0),
		)
		.width(480.0)
		.padding(16.0)
		.height(Length::Fill)
		.into()
	}

	fn unit_controls(&self) -> Element<'_, Message> {
		row![
			neo_button(
				row![
					svg(phosphor_icon!("stop")).width(14.0).height(14.0),
					text("Stop").weight(font::Weight::Bold).size(14.0)
				]
				.align_y(Alignment::Center)
				.spacing(8.0)
			),
			neo_button(
				row![
					svg(phosphor_icon!("arrow-clockwise"))
						.width(14.0)
						.height(14.0),
					text("Restart").weight(font::Weight::Bold).size(14.0)
				]
				.align_y(Alignment::Center)
				.spacing(8.0)
			),
			neo_button(text("Reload").weight(font::Weight::Bold).size(14.0))
		]
		.spacing(12.0)
		.into()
	}

	fn start_on_login<'a>(&self, unit: &'a Unit) -> Element<'a, Message> {
		row![
			text("Start on login").size(12.0).weight(font::Weight::Bold),
			space::horizontal(),
			neo_toggle()
				.toggled(unit.start_on_login)
				.width(40.0)
				.height(18.0)
		]
		.width(Length::Fill)
		.into()
	}

	fn details<'a>(&self, unit: &'a Unit) -> Element<'a, Message> {
		let mut out = column![
			unit.unit_file
				.as_ref()
				.map(|f| detail("Unit file", openable_path(f))),
		]
		.width(Length::Fill);

		out = match &unit.kind {
			unit::UnitKind::Service(service) => self.service(out, service),
			unit::UnitKind::Socket(socket) => self.socket(out, socket),
			unit::UnitKind::Timer(timer) => self.timer(out, timer),
			unit::UnitKind::Path(path_unit) => self.path_unit(out, path_unit),
			unit::UnitKind::Mount(mount) => self.mount(out, mount),
			unit::UnitKind::Automount(automount) => self.automount(out, unit, automount),
			unit::UnitKind::Swap(swap) => self.swap(out, swap),
			unit::UnitKind::Slice(slice) => self.resources(out, &slice.resources),
			unit::UnitKind::Scope(resource_scope) => self.resource_scope(out, resource_scope),
			unit::UnitKind::Device(device) => self.device(out, device),
			unit::UnitKind::Target => out,
		};

		self.relations(out, unit).into()
	}

	/// Every unit related to this one, as links to them.
	fn relations<'a>(&self, mut out: Column<'a, Message>, unit: &'a Unit) -> Column<'a, Message> {
		for (relation, names) in unit.relations() {
			out = out.push(
				column![
					text(relation.label()).size(12.0).weight(font::Weight::Bold),
					row(names.iter().map(|name| self.unit_link(name)))
						.spacing(4.0)
						.wrap()
						.vertical_spacing(4.0),
				]
				.spacing(6.0)
				.padding(Padding::ZERO.top(6.0))
				.width(Length::Fill),
			);
		}
		out
	}

	/// A unit's name that focuses it when pressed, if it's loaded.
	fn unit_link<'a>(&self, name: &'a str) -> Element<'a, Message> {
		let listed = self
			.units
			.as_ref()
			.is_some_and(|units| units.is_listed(name));
		if !listed {
			// Can't be focused: only named, e.g. by a `Wants=` of a unit
			// that doesn't exist.
			return container(text(name).font(MONO).size(12.0).color(COLORS.muted))
				.padding(Padding::ZERO.horizontal(6.0).vertical(2.0))
				.into();
		}

		let surface = NeoSurfaceStyle {
			background: COLORS.white,
			border: COLORS.border,
			border_width: 2.0,
			radius: 4.0,
			shadow_width: 0.0,
		};
		neo_button(text(name).font(MONO).size(12.0))
			.style(NeoButtonStyle {
				surface: NeoContentSurfaceStyle {
					surface,
					padding: Padding::ZERO.horizontal(6.0).vertical(2.0),
				},
				hovered: NeoSurfaceStyle {
					background: COLORS.decorative.yellow70,
					..surface
				},
				..Default::default()
			})
			.on_press(Message::Focus(Some(name.to_string())))
			.into()
	}

	fn service<'a>(
		&self, mut out: Column<'a, Message>, service: &'a Service,
	) -> Column<'a, Message> {
		out = out.push(
			service
				.main_process
				.as_ref()
				.map(|proc| detail("Main PID", value(format!("{} ({})", proc.pid, proc.name)))),
		);

		out = self.resources(out, &service.resources);

		out.push(detail("Restart", value(format!("{}", service.restart))))
	}

	fn socket<'a>(&self, mut out: Column<'a, Message>, socket: &'a Socket) -> Column<'a, Message> {
		out = out.push(detail("Connections", value(socket.connections)));
		out = out.push(detail("Accepted", value(socket.accepted)));

		match socket.listen.as_slice() {
			[] => (),
			[first] => {
				out = out.push(detail("Listening", value(&first.kind)));
				out = out.push(detail("Address", value(&first.address)));
			}
			multi => {
				for (idx, listen) in multi.iter().enumerate() {
					out = out.push(detail(format!("Listening {idx}"), value(&listen.kind)));
					out = out.push(detail(format!("Address {idx}"), value(&listen.address)));
				}
			}
		}

		let accept_text = if socket.accept {
			"Accepting"
		} else {
			"Not Accepting"
		};
		out = out.push(detail("Accept", value(accept_text)));

		self.resources(out, &socket.resources)
	}

	fn timer<'a>(&self, mut out: Column<'a, Message>, timer: &'a Timer) -> Column<'a, Message> {
		out = out.push(detail(
			"Persistent",
			value(if timer.persistent { "Yes" } else { "No" }),
		));

		let last_triggered_text = if let Some(last) = timer.last {
			format!("{} ago", display_elapsed(last))
		} else {
			"Never".into()
		};
		out = out.push(detail("Last triggered", value(last_triggered_text)));

		let next_trigger_text = if let Some(next) = timer.next() {
			format!("in {}", display_until(next))
		} else {
			"Not scheduled".into()
		};
		out.push(detail("Next trigger", value(next_trigger_text)))
	}

	fn path_unit<'a>(
		&self, out: Column<'a, Message>, path_unit: &'a PathUnit,
	) -> Column<'a, Message> {
		// One line per watch, reading as a rule: "When changed  /etc/foo".
		out.extend(
			path_unit
				.watches
				.iter()
				.map(|watch| detail(watch.when(), openable_path(&watch.path))),
		)
	}

	fn mount<'a>(&self, mut out: Column<'a, Message>, mount: &'a Mount) -> Column<'a, Message> {
		out = out.push(detail("What", value(&mount.what)));
		out = out.push(detail("Where", openable_path(&mount.mount_point)));

		out = self.resources(out, &mount.resources);

		out = out.push(detail("Filesystem type", value(&mount.fs_type)));
		// Options are one long, unbreakable line: as chips, wrapping under the
		// label instead.
		if !mount.options.is_empty() {
			out = out.push(
				column![
					text("With options").size(12.0).weight(font::Weight::Bold),
					row(mount
						.options
						.split(',')
						.filter(|option| !option.is_empty())
						.map(|option| chip(option, COLORS.white)))
					.spacing(4.0)
					.wrap()
					.vertical_spacing(4.0),
				]
				.spacing(6.0)
				.width(Length::Fill),
			);
		}

		out
	}

	fn automount<'a>(
		&self, mut out: Column<'a, Message>, unit: &Unit, automount: &'a Automount,
	) -> Column<'a, Message> {
		// systemd lists the mount unit behind an automount as what it triggers.
		let mount_unit = unit
			.related(Relation::Triggers)
			.iter()
			.find(|name| name.ends_with(".mount"))
			.filter(|mount| {
				self.units
					.as_ref()
					.is_some_and(|units| units.is_listed(mount))
			})
			.cloned();

		out = out.push(detail(
			"Mount point",
			row![
				value(automount.mount_point.display().to_string()),
				mount_unit.map(|mount| ghost_icon_button(
					phosphor_icon!("copy"),
					Message::Focus(Some(mount))
				)),
			]
			.spacing(4.0)
			.align_y(Alignment::Center),
		));

		// Whether it's idle can't be known: the kernel tracks the last access
		// and unmounts on its own. Only the unmount itself shows.
		if let Some(state) = unit.automount_state() {
			let since = |time: Option<Timestamp>, format: fn(String) -> String| {
				time.map(|time| format(display_elapsed(time)))
			};
			let text = match state {
				AutomountState::NeverMounted => "Not mounted yet".to_string(),
				AutomountState::Mounted(at) => {
					since(at, |e| format!("Mounted for {e}")).unwrap_or_else(|| "Mounted".into())
				}
				AutomountState::Unmounted(at) => since(at, |e| format!("Unmounted {e} ago"))
					.unwrap_or_else(|| "Unmounted".into()),
			};
			out = out.push(detail("State", value(text)));
		}

		out.push(detail(
			"Idle timeout",
			value(
				automount
					.idle_timeout
					.map_or_else(|| "Never".into(), display_span),
			),
		))
	}

	fn swap<'a>(&self, mut out: Column<'a, Message>, swap: &'a Swap) -> Column<'a, Message> {
		out = out.push(detail("What", value(swap.what.display().to_string())));
		out = out.push(detail("Priority", value(swap.priority)));
		self.resources(out, &swap.resources)
	}

	fn resource_scope<'a>(
		&self, mut out: Column<'a, Message>, resource_scope: &'a ResourceScope,
	) -> Column<'a, Message> {
		if let Some(cont) = &resource_scope.controller {
			out = out.push(detail("Controller", value(cont)));
		}

		self.resources(out, &resource_scope.resources)
	}

	fn device<'a>(&self, out: Column<'a, Message>, device: &'a Device) -> Column<'a, Message> {
		let path_text = if let Some(dev) = &device.sysfs_path {
			dev.display().to_string()
		} else {
			"Virtual".into()
		};

		out.push(detail("Device Path", value(path_text)))
	}

	fn resources<'a>(
		&self, mut out: Column<'a, Message>, resources: &'a Resources,
	) -> Column<'a, Message> {
		if let Some(tasks) = resources.tasks {
			let task_text = resources.task_limit.map_or_else(
				|| format!("{tasks}"),
				|limit| format!("{tasks} (limit {limit})"),
			);
			out = out.push(detail("Tasks", value(task_text)));
		}

		if let Some(memory) = resources.memory {
			let memory_text = resources.memory_peak.map_or_else(
				|| human_bytes(memory as f64),
				|peak| {
					format!(
						"{} (peak {})",
						human_bytes(memory as f64),
						human_bytes(peak as f64)
					)
				},
			);
			out = out.push(detail("Memory", value(memory_text)));
		}

		if let Some(cpu_time) = resources.cpu_time {
			out = out.push(detail("CPU time", value(display_span(cpu_time))));
		}

		out
	}
}

/// Runs a [`Units`] follow-up request, feeding its result back.
fn follow_up(request: Option<BoxFuture<'static, unit::Event>>) -> Task<Message> {
	request.map_or_else(Task::none, |request| Task::perform(request, Message::Units))
}

/// A label in a bordered box of `color`, like a unit's state.
fn chip<'a>(label: impl text::IntoFragment<'a>, color: Color) -> Element<'a, Message> {
	container(text(label).font(MONO).size(12.0))
		.style(move |_| container::Style {
			background: Some(color.into()),
			border: Border {
				color: COLORS.border,
				width: 2.0,
				radius: 4.0.into(),
			},
			..Default::default()
		})
		.padding(Padding::ZERO.horizontal(6.0).vertical(2.0))
		.into()
}

/// How long ago `since` was: `42s`, `12m 5s`, `4h 15m`, `3d 4h 15m`. Down to
/// the second under an hour, to the minute from then on.
fn display_elapsed(since: Timestamp) -> String {
	display_between(since, Timestamp::now(), &TimeZone::system())
}

/// How long until `at`, like [`display_elapsed`].
fn display_until(at: Timestamp) -> String {
	display_between(Timestamp::now(), at, &TimeZone::system())
}

static PRINTER: SpanPrinter = SpanPrinter::new()
	.designator(Designator::Compact)
	.spacing(Spacing::BetweenUnits);

/// The time from `start` to `end`, like [`display_elapsed`], counting days in
/// `zone`. Zero if `end` isn't after `start`.
fn display_between(start: Timestamp, end: Timestamp, zone: &TimeZone) -> String {
	// A clock that went backwards, or a time just passed.
	if start >= end {
		return PRINTER.span_to_string(&Span::new());
	}
	let smallest = if end.duration_since(start) < SignedDuration::from_hours(1) {
		TimeUnit::Second
	} else {
		TimeUnit::Minute
	};

	// Between zoned times, so that a day is a calendar day, DST or not.
	let start = start.to_zoned(zone.clone());
	let difference = ZonedDifference::new(&start)
		.largest(TimeUnit::Day)
		.smallest(smallest)
		.mode(RoundMode::Trunc);
	end.to_zoned(zone.clone())
		.since(difference)
		.map_or_else(|_| "?".to_string(), |span| PRINTER.span_to_string(&span))
}

/// A duration, like a CPU time, in its two largest units, truncated: `2d 3h`,
/// `4h 15m`, `12m 5s`, `3s 250ms`, `340ms 12µs`.
fn display_span(time: Span) -> String {
	const UNITS: [TimeUnit; 6] = [
		TimeUnit::Day,
		TimeUnit::Hour,
		TimeUnit::Minute,
		TimeUnit::Second,
		TimeUnit::Millisecond,
		TimeUnit::Microsecond,
	];
	// Durations, not calendar spans.
	let relative = SpanRelativeTo::days_are_24_hours();

	let largest = UNITS
		.iter()
		.position(|&unit| time.total((unit, relative)).is_ok_and(|total| total >= 1.0))
		.unwrap_or(UNITS.len() - 1);
	let smallest = UNITS[(largest + 1).min(UNITS.len() - 1)];

	time.round(
		SpanRound::new()
			.largest(UNITS[largest])
			.smallest(smallest)
			.mode(RoundMode::Trunc)
			.relative(relative),
	)
	.map_or_else(|_| "?".to_string(), |span| PRINTER.span_to_string(&span))
}

/// A small borderless button holding an icon, filled only when hovered.
fn ghost_icon_button<'a>(icon: svg::Handle, on_press: Message) -> Element<'a, Message> {
	let surface = NeoSurfaceStyle {
		background: Color::TRANSPARENT,
		border: Color::TRANSPARENT,
		border_width: 0.0,
		shadow_width: 0.0,
		..Default::default()
	};
	neo_button(container(svg(icon).width(14.0).height(14.0)).center(Length::Fill))
		.style(NeoButtonStyle {
			surface: NeoContentSurfaceStyle {
				surface,
				padding: Padding::ZERO,
			},
			hovered: NeoSurfaceStyle {
				background: COLORS.decorative.yellow70,
				..surface
			},
			..Default::default()
		})
		.width(22.0)
		.height(22.0)
		.on_press(on_press)
		.into()
}

/// A path, with a button opening it if it exists. Not for an automount's
/// mount point: opening that would mount it.
fn openable_path<'a>(path: &Path) -> Element<'a, Message> {
	row![
		value(path.display().to_string()),
		path.exists().then(|| ghost_icon_button(
			phosphor_icon!("arrow-square-out"),
			Message::Open(path.to_owned())
		)),
	]
	.spacing(4.0)
	.align_y(Alignment::Center)
	.into()
}

fn value<'a>(value: impl text::IntoFragment<'a>) -> Element<'a, Message> {
	text(value).size(12.0).font(MONO).into()
}

fn cell(value: &str) -> Element<'_, Message> {
	container(
		text(value)
			.font(MONO)
			.size(12.0)
			.wrapping(text::Wrapping::None),
	)
	.padding([0.0, CELL_PADDING_X])
	.into()
}

/// The columns of the units table.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnitColumn {
	Unit,
	Active,
}

impl TableColumn for UnitColumn {
	const ALL: &'static [Self] = &[Self::Unit, Self::Active];

	fn title(self) -> &'static str {
		match self {
			Self::Unit => "UNIT",
			Self::Active => "ACTIVE",
		}
	}

	fn default_width(self) -> f32 {
		match self {
			Self::Unit => 420.0,
			_ => 110.0,
		}
	}

	fn min_width(self) -> f32 {
		match self {
			Self::Unit => 160.0,
			_ => 64.0,
		}
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	fn ago(secs: i64) -> String {
		let now: Timestamp = "2026-07-01T12:00:00Z".parse().unwrap();
		display_between(now - SignedDuration::from_secs(secs), now, &TimeZone::UTC)
	}

	#[test]
	fn elapsed() {
		assert_eq!(ago(0), "0s");
		assert_eq!(ago(-5), "0s");
		assert_eq!(ago(42), "42s");
		assert_eq!(ago(12 * 60 + 5), "12m 5s");
		assert_eq!(ago(4 * 3600 + 15 * 60 + 59), "4h 15m");
		assert_eq!(ago(3 * 86400 + 4 * 3600 + 15 * 60 + 30), "3d 4h 15m");
		assert_eq!(ago(40 * 86400), "40d");
	}

	#[test]
	fn cpu_time() {
		let cpu = |ns: i64| display_span(Span::new().nanoseconds(ns));
		const MS: i64 = 1_000_000;
		const S: i64 = 1000 * MS;
		assert_eq!(cpu(0), "0s");
		assert_eq!(cpu(999), "0s");
		assert_eq!(cpu(12_345), "12µs");
		assert_eq!(cpu(340 * MS + 12_999), "340ms 12µs");
		assert_eq!(cpu(3 * S + 250 * MS + 999), "3s 250ms");
		assert_eq!(cpu(12 * 60 * S + 5 * S + 999 * MS), "12m 5s");
		assert_eq!(cpu((4 * 3600 + 15 * 60 + 59) * S), "4h 15m");
		assert_eq!(cpu((2 * 86400 + 3 * 3600 + 59 * 60) * S), "2d 3h");
		assert_eq!(cpu(3600 * S), "1h");
	}
}
