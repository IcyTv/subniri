//! The CPU card: total and per-thread usage, a user/system history graph, and
//! clock, load average, temperature and governor.

use iced::{
	Alignment, Color, Element, Length,
	widget::{Row, column, grid, row, space, svg, text},
};
use neo_widgets::{phosphor_icon, style::COLORS, widgets::neo_card};

use super::{
	Message,
	widgets::{
		BOLD, HISTORY_LEN, Layer, MISSING, MONO, bar, detail, graph, legend_swatch, percent,
		section, section_header, tile_style, value, with_tip,
	},
};
use crate::system::cpu::{Cpu, Sample};
const CORE_GRID_WIDTH: f32 = 280.0;

/// The CPU card, over the collected [`Cpu`] data.
#[derive(Clone, Copy)]
pub struct CpuCard<'a> {
	pub cpu: &'a Cpu,
}

impl<'a> CpuCard<'a> {
	pub fn view(&self) -> Element<'a, Message> {
		section(
			section_header(
				COLORS.decorative.yellow,
				"CPU",
				Some(format!(
					"{} · {}C / {}T",
					self.cpu.model, self.cpu.cores, self.cpu.threads
				)),
				text(percent(self.cpu.total)).size(28.0).font(BOLD),
			),
			self.body(),
		)
	}

	fn body(&self) -> Element<'a, Message> {
		row![
			column![self.graph(), self.legend(), self.details()]
				.spacing(10.0)
				.width(Length::Fill),
			self.core_grid(),
		]
		.spacing(16.0)
		.width(Length::Fill)
		.into()
	}

	/// Total usage in yellow with system time in orange over it.
	fn graph(&self) -> Element<'a, Message> {
		graph(
			&self.cpu.history,
			vec![
				Layer::new(|sample: &Sample| sample.user + sample.system)
					.with_fill(COLORS.decorative.yellow)
					.with_line_width(2.5),
				Layer::new(|sample: &Sample| sample.system).with_fill(COLORS.decorative.orange),
			],
			true,
		)
	}

	fn legend(&self) -> Element<'a, Message> {
		let latest = self.cpu.history.latest().copied().unwrap_or_default();
		row![
			legend_swatch(
				COLORS.decorative.yellow,
				format!("User {}", percent(latest.user))
			),
			legend_swatch(
				COLORS.decorative.orange,
				format!("System {}", percent(latest.system))
			),
			space::horizontal(),
			text(format!("−{HISTORY_LEN} s → now"))
				.size(12.0)
				.font(MONO),
		]
		.spacing(14.0)
		.align_y(Alignment::Center)
		.width(Length::Fill)
		.into()
	}

	fn details(&self) -> Element<'a, Message> {
		let speed = self
			.cpu
			.speed_ghz
			.map_or_else(|| MISSING.to_owned(), |ghz| format!("{ghz:.2} GHz"));
		let temp = self
			.cpu
			.temp
			.map_or_else(|| MISSING.to_owned(), |celsius| format!("{celsius:.0} °C"));
		let governor = self
			.cpu
			.governor
			.clone()
			.unwrap_or_else(|| MISSING.to_owned());

		row![
			detail("Speed", value(speed)),
			detail("Load", self.load()),
			detail("Temp", value(temp)),
			detail("Governor", value(governor)),
		]
		.spacing(12.0)
		.width(Length::Fill)
		.into()
	}

	/// The 1, 5 and 15 minute load averages as a share of all threads, with
	/// a tooltip giving the raw averages.
	fn load(&self) -> Element<'a, Message> {
		let Some(load) = self.cpu.load else {
			return value(MISSING);
		};
		let [one, _, fifteen] = load;
		let threads = self.cpu.threads.max(1) as f32;
		let share = |average: f32| percent(average / threads);

		let (arrow, trend) = if one > fifteen {
			(
				Some(phosphor_icon!("arrow-up-right")),
				"Rising: 1 min is above the 15 min average",
			)
		} else if one < fifteen {
			(
				Some(phosphor_icon!("arrow-down-right")),
				"Falling: 1 min is below the 15 min average",
			)
		} else {
			(None, "Steady: 1 min matches the 15 min average")
		};

		let mut summary = Row::new().spacing(4.0).align_y(Alignment::Center);
		if let Some(arrow) = arrow {
			summary = summary.push(svg(arrow).width(14.0).height(14.0));
		}
		let summary = summary.push(text(load.map(share).join(" · ")).size(12.0));

		let rows = ["1 min", "5 min", "15 min"]
			.into_iter()
			.zip(load)
			.map(|(window, average)| {
				row![
					text(window).size(11.0).font(MONO).width(52.0),
					text(format!("{average:.2}"))
						.size(11.0)
						.font(MONO)
						.width(40.0)
						.align_x(Alignment::End),
					text(share(average))
						.size(11.0)
						.font(MONO)
						.width(40.0)
						.align_x(Alignment::End),
				]
				.spacing(12.0)
				.into()
			});

		let tip = column![
			text("Load average").size(12.0).font(BOLD),
			column(rows).spacing(2.0),
			text(trend).size(11.0),
			text(format!(
				"Tasks running or waiting, ÷ {} threads",
				self.cpu.threads
			))
			.size(11.0),
		]
		.spacing(6.0);

		with_tip(summary, tip)
	}

	fn core_grid(&self) -> Element<'a, Message> {
		grid(self.cpu.per_cpu.iter().enumerate().map(|(index, &usage)| {
			neo_card(
				column![
					row![
						text(format!("C{index}")).size(10.0),
						space::horizontal(),
						text(percent(usage)).size(10.0).font(BOLD),
					]
					.width(Length::Fill),
					bar(&[(usage, usage_color(usage))], 6.0),
				]
				.spacing(4.0)
				.width(Length::Fill),
			)
			.style(tile_style())
			.width(Length::Fill)
			.into()
		}))
		.columns(4)
		.spacing(8.0)
		.width(CORE_GRID_WIDTH)
		.height(Length::Shrink)
		.into()
	}
}

/// Cool to hot: light blue when near idle, green under moderate load, then
/// yellow from 40 %, orange from 60 % and red from 80 %.
fn usage_color(usage: f32) -> Color {
	match usage {
		0.8.. => COLORS.feedback.danger,
		0.6.. => COLORS.decorative.orange,
		0.4.. => COLORS.decorative.yellow,
		0.1.. => COLORS.decorative.green,
		_ => COLORS.decorative.blue,
	}
}
