//! Everything about one process: the selected row of the process table.

mod details;
mod graph;

use std::time::Duration;

use human_bytes::human_bytes;
use iced::{
	Alignment, Border, Color, Element, Font, Length, Padding, Shadow, Vector, font,
	widget::{column, container, row, space, svg, text},
};
use neo_widgets::{
	phosphor_icon,
	style::COLORS,
	widgets::{
		NeoContentSurfaceStyle, NeoSurfaceStyle, max_height, neo_button, neo_card, neo_scrollable,
	},
};
use procfs::process::ProcState;

pub use self::details::Details;
use self::graph::graph;
use crate::{
	processes::Process,
	ui::{BadgeSize, initials_badge},
};

#[derive(Debug, Clone)]
pub enum Message {
	/// The close button was pressed.
	Close,
}

/// The command box's height limit, padding included: about six lines.
const COMMAND_MAX_HEIGHT: f32 = 120.0;

const MONO: Font = Font::MONOSPACE;
const BOLD: Font = Font {
	weight: font::Weight::Bold,
	..Font::DEFAULT
};

/// The overview of `process`, with `details` read for it, and its parent if
/// that is still running.
pub fn process_overview<'a>(
	process: &'a Process, details: &'a Details, parent: Option<&'a Process>,
) -> Element<'a, Message> {
	let parent = match parent {
		Some(parent) => format!("child of {} ({})", parent.name, process.ppid),
		None => format!("child of {}", process.ppid),
	};
	let header = row![
		initials_badge(&process.name, BadgeSize::Large),
		column![
			text(&process.name).size(18.0).font(BOLD),
			text(format!("PID {} · {parent}", process.pid))
				.size(11.0)
				.font(MONO),
		]
		.spacing(2.0)
		.width(Length::Fill),
		icon_button(phosphor_icon!("x", "bold"), Message::Close),
	]
	.spacing(10.0)
	.align_y(Alignment::Center);

	let mut chips = row![
		chip(state_name(process.status), state_color(process.status)),
		chip(format!("nice {}", details.nice), COLORS.white),
	]
	.spacing(6.0);
	if let Some(cgroup) = details.cgroup_name() {
		let cgroup = ellipsize_middle(cgroup, CHIP_MAX_CHARS);
		chips = chips.push(chip(format!("cgroup {cgroup}"), COLORS.white));
	}
	// Wraps onto more lines rather than running past the panel.
	let chips = chips.wrap().vertical_spacing(6.0);

	let graphs = row![
		graph_cell(
			"CPU",
			format!("{:.1}%", process.cpu),
			graph(&details.history.cpu, 5.0, COLORS.decorative.yellow),
		),
		graph_cell(
			"Memory",
			human_bytes(process.memory_bytes as f64),
			graph(
				&details.history.memory,
				1024.0 * 1024.0,
				COLORS.decorative.purple70
			),
		),
	]
	.spacing(12.0);

	// Kernel threads have no command line; `ps` shows them bracketed.
	let command = if details.command.is_empty() {
		format!("[{}]", process.name)
	} else {
		details.command.clone()
	};
	let command = column![
		label("Command"),
		max_height(
			COMMAND_MAX_HEIGHT,
			container(
				neo_scrollable(
					text(command)
						.size(11.0)
						.font(MONO)
						.line_height(1.5)
						.wrapping(text::Wrapping::WordOrGlyph),
				)
				.height(Length::Shrink)
				.content_style(NeoContentSurfaceStyle {
					surface: NeoSurfaceStyle {
						background: COLORS.body,
						border_width: 0.0,
						shadow_width: 0.0,
						..NeoSurfaceStyle::default()
					},
					padding: Padding::ZERO,
				})
				.background(COLORS.body)
			)
			.padding([8.0, 10.0])
			.width(Length::Fill)
			.style(|_| hard_box(COLORS.body, 3.0)),
		),
	]
	.spacing(6.0);

	let facts = column![
		fact(
			"User",
			match &details.user {
				Some(name) => format!("{name} ({})", details.uid),
				None => details.uid.to_string(),
			}
		),
		fact(
			"State",
			format!(
				"{} · {} threads",
				display_status(process.status),
				details.threads
			)
		),
		fact(
			"Started",
			details
				.started
				.map_or_else(|| UNKNOWN.to_owned(), display_started)
		),
		fact("CPU time", display_cpu_time(details.cpu_time)),
		fact(
			"Resident / Shared",
			format!(
				"{} / {}",
				optional_bytes(details.resident),
				optional_bytes(details.shared)
			)
		),
		fact("Virtual", human_bytes(details.virtual_bytes as f64)),
		fact(
			"Disk read / write",
			match details.disk {
				Some(disk) => format!(
					"{}/s / {}/s",
					human_bytes(disk.read),
					human_bytes(disk.write)
				),
				None => UNKNOWN.to_owned(),
			}
		),
		fact(
			"Open files",
			match details.files {
				Some(files) => format!("{} · {} sockets", files.total, files.sockets),
				None => UNKNOWN.to_owned(),
			}
		),
		fact(
			"Working dir",
			details
				.cwd
				.as_ref()
				.map_or_else(|| UNKNOWN.to_owned(), |cwd| cwd.display().to_string())
		),
		wrapped_fact(
			"Cgroup",
			details.cgroup.clone().unwrap_or_else(|| UNKNOWN.to_owned())
		),
	]
	.spacing(6.0);

	let priority = column![
		label("Priority"),
		segmented(Priority::ALL.map(|p| (p.name(), p == Priority::of(details)))),
	]
	.spacing(8.0);

	let cpus = details.affinity.as_deref().unwrap_or_default();
	let allowed = cpus.iter().filter(|&&allowed| allowed).count();
	let affinity = column![
		row![
			label("CPU affinity"),
			space::horizontal(),
			text(format!("{allowed} / {} cores", cpus.len()))
				.size(11.0)
				.font(MONO),
		],
		column(
			cpus.chunks(CORES_PER_ROW)
				.enumerate()
				.map(|(row_index, cpus)| {
					let first = row_index * CORES_PER_ROW;
					let mut cores = row(cpus
						.iter()
						.enumerate()
						.map(|(index, &allowed)| core(first + index, allowed)))
					.spacing(4.0);
					// Keep a short last row's cells as wide as the others.
					for _ in cpus.len()..CORES_PER_ROW {
						cores = cores.push(space::horizontal());
					}
					cores.into()
				})
		)
		.spacing(4.0),
	]
	.spacing(8.0);

	let actions = row![
		action("Open files", COLORS.white),
		action("Send signal…", COLORS.white),
		action("Kill", COLORS.feedback.danger),
	]
	.spacing(8.0);

	neo_card(
		column![
			header,
			chips,
			graphs,
			command,
			facts,
			priority,
			affinity,
			space::vertical(),
			actions,
		]
		.spacing(16.0)
		.height(Length::Fill),
	)
	.padding(16.0)
	.width(400.0)
	.height(Length::Fill)
	.into()
}

/// A small square button holding an icon.
fn icon_button<'a>(icon: svg::Handle, on_press: Message) -> Element<'a, Message> {
	neo_button(container(svg(icon).width(16.0).height(16.0)).center(Length::Fill))
		.width(32.0)
		.height(32.0)
		.padding(0.0)
		.shadow_width(3.0)
		.hover_background(COLORS.decorative.yellow70)
		.on_press(on_press)
		.into()
}

/// The longest text a chip shows before [`ellipsize_middle`] shortens it.
const CHIP_MAX_CHARS: usize = 28;

/// `text`, or if longer than `max` characters, its start and end around an
/// ellipsis, `max` characters in all. The end is what tells scopes apart.
fn ellipsize_middle(text: &str, max: usize) -> std::borrow::Cow<'_, str> {
	let count = text.chars().count();
	if count <= max || max == 0 {
		return text.into();
	}
	let kept = max - 1;
	let head = kept / 2;
	let tail = kept - head;
	let start: String = text.chars().take(head).collect();
	let end: String = text.chars().skip(count - tail).collect();
	format!("{start}…{end}").into()
}

/// A small bordered tag, such as the process's state.
fn chip<'a>(content: impl text::IntoFragment<'a>, background: Color) -> Element<'a, Message> {
	container(text(content).size(13.0).font(BOLD))
		.padding([3.0, 8.0])
		.style(move |_| container::Style {
			background: Some(background.into()),
			border: Border {
				color: COLORS.border,
				width: 2.0,
				radius: 3.0.into(),
			},
			..Default::default()
		})
		.into()
}

/// A small uppercase heading over a group.
fn label<'a>(title: &str) -> Element<'a, Message> {
	text(title.to_uppercase()).size(11.0).font(BOLD).into()
}

fn graph_cell<'a>(
	title: &'a str, value: String, graph: Element<'a, Message>,
) -> Element<'a, Message> {
	column![
		row![
			text(title).size(12.0).font(BOLD),
			space::horizontal(),
			text(value).size(12.0).font(MONO),
		],
		graph,
	]
	.spacing(4.0)
	.width(Length::Fill)
	.into()
}

/// One line of the facts list: the name, and the value right-aligned.
/// Like [`fact`], but a long value wraps onto more lines, anywhere if it
/// has no spaces (such as a path), instead of being cut off.
fn wrapped_fact<'a>(name: &'a str, value: String) -> Element<'a, Message> {
	row![
		text(name).size(12.0).font(BOLD),
		space::horizontal().width(12.0),
		text(value)
			.size(12.0)
			.font(MONO)
			.wrapping(text::Wrapping::WordOrGlyph)
			.align_x(Alignment::End)
			.width(Length::Fill),
	]
	.into()
}

fn fact<'a>(name: &'a str, value: String) -> Element<'a, Message> {
	row![
		text(name).size(12.0).font(BOLD),
		space::horizontal().width(12.0),
		container(
			text(value)
				.size(12.0)
				.font(MONO)
				.wrapping(text::Wrapping::None),
		)
		.align_right(Length::Fill)
		.clip(true),
	]
	.into()
}

/// Joined buttons, one of them marked as selected. For show only: changing
/// the priority isn't wired up yet.
fn segmented<'a>(options: [(&'a str, bool); 4]) -> Element<'a, Message> {
	let mut buttons = row![];
	for (index, (name, selected)) in options.into_iter().enumerate() {
		if index != 0 {
			buttons = buttons.push(rule());
		}
		buttons = buttons.push(
			container(text(name).size(13.0).font(BOLD))
				.padding([0.0, 12.0])
				.center_y(36.0)
				.style(move |_| container::Style {
					background: selected.then(|| COLORS.decorative.yellow.into()),
					..Default::default()
				}),
		);
	}
	container(buttons)
		.padding(2.0)
		.style(|_| hard_box(COLORS.white, 4.0))
		.into()
}

/// A vertical line between joined buttons.
fn rule<'a>() -> Element<'a, Message> {
	container(space())
		.width(2.0)
		.height(36.0)
		.style(|_| container::Style {
			background: Some(COLORS.border.into()),
			..Default::default()
		})
		.into()
}

const CORES_PER_ROW: usize = 8;

/// A CPU in the affinity grid, green when the process may run on it.
fn core<'a>(cpu: usize, allowed: bool) -> Element<'a, Message> {
	let background = if allowed {
		COLORS.decorative.green70
	} else {
		COLORS.white
	};
	container(text(cpu.to_string()).size(11.0).font(MONO))
		.center_x(Length::Fill)
		.center_y(24.0)
		.style(move |_| container::Style {
			background: Some(background.into()),
			border: Border {
				color: COLORS.border,
				width: 2.0,
				radius: 2.0.into(),
			},
			..Default::default()
		})
		.into()
}

/// A button for an action on the process. None are wired up yet.
fn action<'a>(name: &'a str, background: Color) -> Element<'a, Message> {
	let hover = if background == COLORS.white {
		COLORS.decorative.yellow70
	} else {
		COLORS.decorative.coral
	};
	neo_button(text(name).size(13.0).font(BOLD))
		.background(background)
		.hover_background(hover)
		.into()
}

/// A box with a black border and a hard shadow `shadow` pixels down and right.
fn hard_box(background: Color, shadow: f32) -> container::Style {
	container::Style {
		background: Some(background.into()),
		border: Border {
			color: COLORS.border,
			width: 2.0,
			radius: 3.0.into(),
		},
		shadow: Shadow {
			color: COLORS.border,
			offset: Vector::new(shadow, shadow),
			blur_radius: 0.0,
		},
		..Default::default()
	}
}

fn display_status(status: Option<ProcState>) -> &'static str {
	match status {
		None => "Unknown",
		Some(ProcState::Running) => "R (Running)",
		Some(ProcState::Sleeping) => "S (Sleeping)",
		Some(ProcState::Waiting) => "D (Waiting)",
		Some(ProcState::Zombie) => "Z (Zombie)",
		Some(ProcState::Stopped) => "T (Stopped)",
		Some(ProcState::Tracing) => "t (Tracing)",
		Some(ProcState::Dead) => "X (Dead)",
		Some(ProcState::Wakekill) => "K (Wakekill)",
		Some(ProcState::Waking) => "W (Waking)",
		Some(ProcState::Parked) => "P (Parked)",
		Some(ProcState::Idle) => "I (Idle)",
	}
}

/// Shown for what couldn't be read, usually for lack of access.
const UNKNOWN: &str = "–";

fn optional_bytes(bytes: Option<u64>) -> String {
	bytes.map_or_else(|| UNKNOWN.to_owned(), |bytes| human_bytes(bytes as f64))
}

/// Like `Today, 9:05 · 2h 13m`: when the process started, and how long ago.
fn display_started(started: jiff::Timestamp) -> String {
	let zone = jiff::tz::TimeZone::system();
	let now = jiff::Timestamp::now();
	let start = started.to_zoned(zone.clone());
	let today = now.to_zoned(zone).date();

	let day = if start.date() == today {
		"Today".to_owned()
	} else if today
		.yesterday()
		.is_ok_and(|yesterday| start.date() == yesterday)
	{
		"Yesterday".to_owned()
	} else if start.year() == today.year() {
		start.strftime("%a %-d %b").to_string()
	} else {
		start.strftime("%-d %b %Y").to_string()
	};
	// Whole seconds; the friendly format would otherwise list milliseconds.
	let running = jiff::SignedDuration::from_secs(now.duration_since(started).as_secs());
	format!("{day}, {} · {running:#}", start.strftime("%-H:%M"))
}

/// `HH:MM:SS`, with as many hours as it takes.
fn display_cpu_time(time: Duration) -> String {
	let seconds = time.as_secs();
	format!(
		"{:02}:{:02}:{:02}",
		seconds / 3600,
		seconds / 60 % 60,
		seconds % 60
	)
}

fn state_name(status: Option<ProcState>) -> &'static str {
	display_status(status)
		.split_once('(')
		.map_or("Unknown", |(_, name)| name.trim_end_matches(')'))
}

fn state_color(status: Option<ProcState>) -> Color {
	match status {
		Some(ProcState::Running) => COLORS.feedback.success,
		Some(ProcState::Zombie | ProcState::Dead) => COLORS.feedback.danger,
		Some(ProcState::Stopped | ProcState::Tracing) => COLORS.feedback.warning,
		_ => COLORS.white,
	}
}

/// The scheduling class, as the priority buttons group it.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Priority {
	Low,
	Normal,
	High,
	Realtime,
}

impl Priority {
	const ALL: [Self; 4] = [Self::Low, Self::Normal, Self::High, Self::Realtime];

	fn of(details: &Details) -> Self {
		if details.realtime {
			Self::Realtime
		} else if details.nice > 0 {
			Self::Low
		} else if details.nice < 0 {
			Self::High
		} else {
			Self::Normal
		}
	}

	fn name(self) -> &'static str {
		match self {
			Self::Low => "Low",
			Self::Normal => "Normal",
			Self::High => "High",
			Self::Realtime => "RT",
		}
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn ellipsizes_in_the_middle() {
		assert_eq!(ellipsize_middle("app-foo.scope", 28), "app-foo.scope");
		assert_eq!(ellipsize_middle("abcdefghij", 5), "ab…ij");
		assert_eq!(ellipsize_middle("abcdefghij", 6), "ab…hij");
		assert_eq!(ellipsize_middle("äöüßäöü", 4), "ä…öü");
	}
}
