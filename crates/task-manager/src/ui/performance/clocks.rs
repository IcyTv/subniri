use std::time::Instant;

use iced::{
	Alignment, Element, Length,
	widget::{Id, canvas::LineDash, column, container, row, space, text},
};
use neo_widgets::{
	style::COLORS,
	widgets::{neo_card, stretch_grid},
};

use super::widgets::{
	BOLD, Layer, MISSING, MONO, Paint, disclosure, header_value, legend_swatch, reading,
	reading_note, reading_row, section_header, section_with_id, small_graph, sparkline, tile_style,
};
use crate::system::{
	cpu::{ClockSample, CoreClock, CoreGroup, Cpu},
	gpu::{self, Gpu, Gpus},
	history::History,
	throttle::{ClockState, LastThrottle},
};

#[derive(Debug, Clone)]
pub enum Message {
	ToggleByCore(bool),
}

#[derive(Clone, Copy)]
pub struct ClocksCard<'a> {
	pub cpu: &'a Cpu,
	pub gpu: &'a Gpus,
	pub last_throttle: Option<LastThrottle>,
	pub by_core: bool,
}

impl<'a> ClocksCard<'a> {
	pub fn view(&self) -> Element<'a, Message> {
		section_with_id(
			Id::new(super::CLOCKS),
			section_header(
				COLORS.decorative.pink,
				"Clocks",
				// Nothing until something has been throttled.
				self.last_throttle.map(|last| last.describe(Instant::now())),
				// The clock the work ran at, as the CPU card's speed.
				header_value(ghz(self.cpu.speed_ghz)),
			),
			self.body(),
		)
		.into()
	}

	fn body(&self) -> Element<'a, Message> {
		let mut out = column![].spacing(16.0).width(Length::Fill);

		if self.cpu.groups.is_empty() {
			// No cpufreq limits: the clock alone, with nothing to scale to.
			out = out.push(reading_row(
				reading("CPU"),
				space(),
				reading(ghz(self.cpu.speed_ghz)),
			));
		} else {
			let hybrid = self.cpu.groups.len() > 1;
			out = out.extend(
				self.cpu
					.groups
					.iter()
					.map(|group| core_group(group, hybrid)),
			);
		}

		for gpu in self.gpu.all() {
			out = out.push(gpu_group(gpu));
		}

		if !self.cpu.groups.is_empty() {
			out = out.push(disclosure(
				"Per core",
				self.cpu.cores,
				self.by_core,
				per_core_summary(self.cpu),
				Message::ToggleByCore(!self.by_core),
			));
			if self.by_core {
				out = out.push(per_core_grid(self.cpu));
			}
		}

		let has_base = self.cpu.groups.iter().any(|group| group.base_ghz.is_some());
		out = out.push(legend(has_base));

		out.into()
	}
}

/// One group's load-weighted clock over time, scaled to its boost clock, with
/// the base clock dashed.
fn core_group<'a, Message: 'a>(group: &'a CoreGroup, hybrid: bool) -> Element<'a, Message> {
	let counts = if group.threads() == group.cores {
		format!("{}C", group.cores)
	} else {
		format!("{}C/{}T", group.cores, group.threads())
	};
	let name: Vec<String> = [
		group.package.map(|package| format!("S{package}")),
		group.name.clone(),
	]
	.into_iter()
	.flatten()
	.collect();
	let title = if !name.is_empty() {
		format!("{} · {counts}", name.join(" · "))
	} else if hybrid {
		counts
	} else {
		format!("CPU · {counts}")
	};
	let limits = group
		.base_ghz
		.map(|ghz| format!("base {ghz:.1} GHz · "))
		.unwrap_or_default()
		+ &format!("boost {:.1} GHz", group.boost_ghz);

	column![
		reading_row(
			reading(title),
			reading_note(limits),
			reading(ghz(group.speed_ghz))
		),
		small_graph(&group.history, clock_layers(group, &[4.0, 4.0]), 44.0),
	]
	.spacing(4.0)
	.into()
}

/// A clock's line scaled to its group's boost clock, colored by state, with
/// the base clock dashed in `segments`.
fn clock_layers<'a>(group: &CoreGroup, segments: &'static [f32]) -> Vec<Layer<'a, ClockSample>> {
	let boost_ghz = group.boost_ghz;
	let speed = Layer::new(move |sample: &ClockSample| sample.ghz.unwrap_or(0.0) / boost_ghz)
		.with_paint(|sample: &ClockSample| paint(sample.state));
	let mut layers = vec![match group.base_ghz {
		// Blue turns green where the line crosses the base clock.
		Some(base_ghz) => speed.with_paint_boundary(base_ghz / boost_ghz),
		None => speed,
	}];
	if let Some(base_ghz) = group.base_ghz {
		layers.push(
			Layer::constant(base_ghz / boost_ghz).with_line_dash(LineDash {
				segments,
				offset: 0,
			}),
		);
	}
	layers
}

/// One tile per physical core, each scaled to its own group's boost clock,
/// so a compact core at its peak reads as full as a classic one at its own.
fn per_core_grid<'a, Message: 'a>(cpu: &'a Cpu) -> Element<'a, Message> {
	stretch_grid(cpu.per_core().map(|(group, core)| {
		neo_card(
			column![
				row![
					text(match &group.tag {
						Some(tag) => format!("{} · {tag}", core.label),
						None => core.label.clone(),
					})
					.size(10.0)
					.font(MONO),
					space::horizontal(),
					text(ghz(core.speed_ghz)).size(10.0).font(BOLD),
				],
				container(sparkline(&core.history, clock_layers(group, &[3.0, 3.0])))
					.width(Length::Fill)
					.height(22.0),
			]
			.spacing(3.0)
			.width(Length::Fill),
		)
		.style(tile_style())
		.width(Length::Fill)
		.into()
	}))
	.fluid(190.0)
	.spacing(8.0)
	.into()
}

/// The fastest and the slowest core now: `fastest C3 · 5.04 GHz · slowest C9
/// · 2.10 GHz`. `None` until a clock has been read.
fn per_core_summary(cpu: &Cpu) -> Option<String> {
	let cores: Vec<(&CoreClock, f32)> = cpu
		.per_core()
		.filter_map(|(_, core)| Some((core, core.speed_ghz?)))
		.collect();
	let fastest = cores.iter().max_by(|a, b| a.1.total_cmp(&b.1))?;
	let slowest = cores.iter().min_by(|a, b| a.1.total_cmp(&b.1))?;
	Some(format!(
		"fastest {} · {:.2} GHz · slowest {} · {:.2} GHz",
		fastest.0.label, fastest.1, slowest.0.label, slowest.1
	))
}

/// What the line colors mean, and the dashed base clock where a group has
/// one.
fn legend<'a, Message: 'a>(has_base: bool) -> Element<'a, Message> {
	let feedback = &COLORS.feedback;
	let mut legend = row![
		legend_swatch(feedback.info, "Not boosting"),
		legend_swatch(feedback.success, "Boosting"),
		legend_swatch(feedback.danger, "Throttled"),
	]
	.spacing(14.0)
	.align_y(Alignment::Center);
	if has_base {
		legend = legend.push(reading_note("dashed = base clock"));
	}
	legend.wrap().vertical_spacing(6.0).into()
}

fn ghz(ghz: Option<f32>) -> String {
	ghz.map_or_else(|| MISSING.to_owned(), |ghz| format!("{ghz:.2} GHz"))
}

/// A GPU's shader and memory clocks, each scaled to its maximum: the shader
/// clock colored by throttling, the memory clock (which isn't throttled)
/// plain.
fn gpu_group<'a, Message: 'a>(gpu: &'a Gpu) -> Element<'a, Message> {
	let mut out = column![].spacing(16.0);
	if let Some(max) = gpu.core_max_mhz {
		out = out.push(gpu_clock(
			format!("GPU {} core", gpu.name),
			max,
			gpu.stats.core_mhz,
			&gpu.history,
			Layer::new(move |s: &gpu::Sample| s.core_mhz.unwrap_or(0.0) / max)
				.with_paint(|s: &gpu::Sample| paint(s.clock_state)),
		));
	}
	// Only GPUs with a memory clock of their own report a maximum.
	if let Some(max) = gpu.memory_max_mhz {
		out = out.push(gpu_clock(
			format!("GPU {} memory", gpu.name),
			max,
			gpu.stats.memory_mhz,
			&gpu.history,
			Layer::new(move |s: &gpu::Sample| s.memory_mhz.unwrap_or(0.0) / max)
				.with_stroke(COLORS.decorative.purple)
				.with_fill(COLORS.decorative.purple90),
		));
	}
	out.into()
}

fn gpu_clock<'a, Message: 'a>(
	title: String, max: f32, now: Option<f32>, history: &'a History<gpu::Sample>,
	layer: Layer<'a, gpu::Sample>,
) -> Element<'a, Message> {
	column![
		reading_row(
			reading(title),
			reading_note(format!("max {max:.0} MHz")),
			reading(now.map_or_else(|| MISSING.to_owned(), |mhz| format!("{mhz:.0} MHz"))),
		),
		small_graph(history, vec![layer], 44.0),
	]
	.spacing(4.0)
	.into()
}

/// Blue below base, green boosting (a GPU: running freely), red throttled: a
/// line with a faint fill.
fn paint(state: ClockState) -> Paint {
	let feedback = &COLORS.feedback;
	let (stroke, fill) = match state {
		ClockState::BelowBase => (feedback.info, feedback.info90),
		ClockState::Boosting => (feedback.success, feedback.success90),
		ClockState::Throttled(_) => (feedback.danger, feedback.danger90),
	};
	Paint { stroke, fill }
}
