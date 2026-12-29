//! The power card: the system's draw, the CPU package's and each GPU's over
//! time against their limits, and the battery.

use std::time::Duration;

use iced::{
	Alignment, Element, Length,
	widget::{Column, Row, canvas::LineDash, column, container, row, space, svg, text},
};
use neo_widgets::{phosphor_icon, style::COLORS};

use super::{
	Message,
	widgets::{
		BOLD, Layer, MISSING, MONO, bar, detail, header_value, reading, reading_note, reading_row,
		section, section_header, separator, small_graph, value, with_tip,
	},
};
use crate::system::{
	gpu::{self, Gpus},
	history::History,
	power::{self, Battery, BatteryStatus, Power, SystemSource},
};

#[derive(Clone, Copy)]
pub struct PowerCard<'a> {
	pub power: &'a Power,
	pub gpus: &'a Gpus,
}

impl<'a> PowerCard<'a> {
	/// Whether there is anything to show: a desktop without a battery, RAPL
	/// access or a GPU that reports power has nothing.
	pub fn is_empty(&self) -> bool {
		self.power.system_watts.is_none()
			&& !self.has_package()
			&& self.power.battery.is_none()
			&& self.gpus().next().is_none()
	}

	pub fn view(&self) -> Element<'a, Message> {
		let subtitle = self.power.system_watts.map(|(_, source)| match source {
			SystemSource::Battery => "system draw",
			SystemSource::Estimate => "system estimate",
			SystemSource::Components { gpus: true } => "CPU + GPU",
			SystemSource::Components { gpus: false } => "CPU package",
		});
		section(
			section_header(
				COLORS.decorative.coral,
				"Power",
				subtitle,
				with_doubt(
					header_value(watts(self.power.system_watts.map(|(watts, _)| watts))),
					self.power.doubts.system.then_some(MAY_BE_LOW),
				),
			),
			self.body(),
		)
	}

	fn body(&self) -> Element<'a, Message> {
		let mut body = Column::new().spacing(12.0).width(Length::Fill);
		let mut has_limit = false;

		if self.has_package() {
			let limit = self.power.package_limit_watts;
			has_limit |= limit.is_some();
			let doubts = self.power.doubts;
			body = body.push(power_row(
				"CPU package".to_owned(),
				&self.power.history,
				|sample: &power::Sample| sample.package,
				Reading {
					now: self.power.package_watts,
					doubt: doubts.package.then_some(MAY_BE_LOW),
				},
				Reading {
					now: limit,
					doubt: doubts.limit.then_some(if doubts.limit_guessed {
						LIMIT_GUESSED
					} else {
						LIMIT_AS_READ
					}),
				},
			));
		}
		for gpu in self.gpus() {
			let limit = gpu.stats.power_limit_watts;
			has_limit |= limit.is_some();
			body = body.push(power_row(
				format!("GPU · {}", gpu.name),
				&gpu.history,
				|sample: &gpu::Sample| sample.power_watts,
				Reading {
					now: gpu.stats.power_watts,
					doubt: None,
				},
				Reading {
					now: limit,
					doubt: None,
				},
			));
		}
		if has_limit {
			body = body.push(reading_note("dashed = power limit"));
		}

		if let Some(battery) = &self.power.battery {
			body = body.push(separator()).push(battery_section(battery));
		}
		body.into()
	}

	fn has_package(&self) -> bool {
		self.power
			.history
			.iter()
			.any(|sample| sample.package.is_some())
	}

	/// GPUs that have reported their power at least once in the window. An
	/// integrated GPU's is the graphics share of the package's.
	fn gpus(&self) -> impl Iterator<Item = &'a gpu::Gpu> {
		self.gpus.all().iter().filter(|gpu| {
			gpu.history
				.iter()
				.any(|sample| sample.power_watts.is_some())
		})
	}
}

/// Shown by a reading that may be a wrap (or more) low; see
/// `power::Doubts`.
const MAY_BE_LOW: &str = "May read 65.5 W low: the firmware reports this in a 16-bit \
	field that wraps past 65.5 W, and nothing here can tell whether it did.";
const LIMIT_GUESSED: &str = "The firmware's limit wraps past 65.5 W. Guessed from the \
	power drawn under sustained load; may be 65.5 W off.";
const LIMIT_AS_READ: &str = "The firmware's limit wraps past 65.5 W, so this may be \
	65.5 W low. A stretch of sustained load lets it be guessed.";

/// A watt reading, with why it may be wrong.
struct Reading {
	now: Option<f32>,
	doubt: Option<&'static str>,
}

/// `content` with an orange warning icon after it where `doubt` says why it
/// may be wrong, explained on hover.
fn with_doubt<'a>(
	content: impl Into<Element<'a, Message>>, doubt: Option<&'static str>,
) -> Element<'a, Message> {
	let Some(doubt) = doubt else {
		return content.into();
	};
	let icon = svg(phosphor_icon!("warning"))
		.width(14.0)
		.height(14.0)
		.style(|_, _| svg::Style {
			color: Some(COLORS.decorative.orange),
		});
	Row::new()
		.spacing(4.0)
		.align_y(Alignment::Center)
		.push(content)
		.push(with_tip(
			icon,
			container(text(doubt).size(11.0)).width(240.0),
		))
		.into()
}

/// A title, limit and current value over a graph of `value` against the
/// limit, scaled to the higher of the limit and the window's peak.
fn power_row<'a, S: 'a>(
	title: String, history: &'a History<S>, value: fn(&S) -> Option<f32>, now: Reading,
	limit: Reading,
) -> Element<'a, Message> {
	let Reading { now, doubt } = now;
	let Reading {
		now: limit,
		doubt: limit_doubt,
	} = limit;
	let peak = history.iter().filter_map(value).fold(0.0, f32::max);
	// Headroom above both, so a line at the limit stays visible.
	let scale = (peak.max(limit.unwrap_or(0.0)) * 1.15).max(1.0);

	let mut layers = vec![
		Layer::new(move |sample: &S| value(sample).unwrap_or(0.0) / scale)
			.with_fill(COLORS.decorative.mint70),
	];
	if let Some(limit) = limit {
		layers.push(Layer::constant(limit / scale).with_line_dash(LineDash {
			segments: &[5.0, 4.0],
			offset: 0,
		}));
	}

	let note = limit.map(|limit| format!("limit {limit:.0} W"));
	column![
		reading_row(
			reading(title),
			with_doubt(
				reading_note(note.unwrap_or_default()),
				limit_doubt.filter(|_| limit.is_some()),
			),
			with_doubt(reading(watts(now)), doubt),
		),
		small_graph(history, layers, 36.0),
	]
	.spacing(4.0)
	.into()
}

fn battery_section<'a>(battery: &Battery) -> Element<'a, Message> {
	let mut details = Column::new().spacing(6.0);
	if let Some(left) = battery.time_left() {
		let label = match battery.status {
			BatteryStatus::Charging => "Until full",
			_ => "Time left",
		};
		details = details.push(detail(label, value(duration(left))));
	}
	if let (Some(now), Some(full)) = (battery.energy_wh, battery.full_wh) {
		details = details.push(detail(
			"Capacity",
			value(format!("{now:.0} / {full:.0} Wh")),
		));
	}
	if let Some(health) = battery.health() {
		let cycles = battery
			.cycles
			.map(|cycles| format!(" · {cycles} cycles"))
			.unwrap_or_default();
		details = details.push(detail(
			"Health",
			value(format!("{:.0}%{cycles}", health * 100.0)),
		));
	}

	column![
		row![
			text("Battery").size(12.0).font(BOLD),
			space::horizontal(),
			text(format!("{:.0}%", battery.charge * 100.0))
				.size(12.0)
				.font(BOLD),
			text(format!("· {}", battery.status.label()))
				.size(12.0)
				.font(MONO),
		]
		.spacing(4.0),
		container(bar(&[(battery.charge, COLORS.decorative.mint)], 14.0)).width(Length::Fill),
		details,
	]
	.spacing(8.0)
	.into()
}

fn watts(watts: Option<f32>) -> String {
	watts.map_or_else(|| MISSING.to_owned(), |watts| format!("{watts:.1} W"))
}

/// `4h 05m`, or `35m` under an hour.
fn duration(duration: Duration) -> String {
	let minutes = duration.as_secs() / 60;
	match minutes / 60 {
		0 => format!("{minutes}m"),
		hours => format!("{hours}h {:02}m", minutes % 60),
	}
}
