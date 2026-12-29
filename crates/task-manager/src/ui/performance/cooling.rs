//! The cooling card: every fan and pump the hwmon drivers report, with what
//! drives it and its fan control duty.

use iced::{
	Alignment, Element, Length,
	widget::{Id, column, container, row, svg, text},
};
use neo_widgets::{phosphor_icon, style::COLORS};
use thousands::Separable;

use super::widgets::{
	BOLD, Layer, disclosure, header_note, reading, section_header, section_with_id, small_graph,
};
use crate::system::cooling::{Cooling, Extra, Fan, FanKind};

#[derive(Debug, Clone)]
pub enum Message {
	ToggleShowMore(bool),
}

/// The cooling card, over the collected [`Cooling`] data.
#[derive(Clone, Copy)]
pub struct CoolingCard<'a> {
	pub cooling: &'a Cooling,
	pub showing_more: bool,
}

impl<'a> CoolingCard<'a> {
	pub fn view(&self) -> Element<'a, Message> {
		let count = |n: usize, one: &str, many: &str| match n {
			0 => None,
			1 => Some(format!("1 {one}")),
			n => Some(format!("{n} {many}")),
		};
		let summary = [
			count(self.cooling.pumps().count(), "pump", "pumps"),
			count(self.cooling.fans().count(), "fan", "fans"),
		]
		.into_iter()
		.flatten()
		.collect::<Vec<_>>()
		.join(" · ");

		section_with_id(
			Id::new(super::COOLING),
			section_header(
				COLORS.decorative.teal,
				"Cooling",
				Option::<String>::None,
				header_note(summary),
			),
			self.body(),
		)
	}

	fn body(&self) -> Element<'a, Message> {
		column![
			self.view_pumps(),
			self.view_fans(),
			disclosure(
				"More fans",
				self.cooling.more().count(),
				self.showing_more,
				None,
				Message::ToggleShowMore(!self.showing_more),
			),
			self.showing_more
				.then(|| column(self.cooling.more().map(view_fan)).spacing(10.0)),
		]
		.spacing(16.0)
		.width(Length::Fill)
		.into()
	}

	fn view_pumps(&self) -> Option<Element<'a, Message>> {
		let num = self.cooling.pumps().count();

		if num > 0 {
			let mut out = column![section_label("PUMPS")]
				.spacing(8.0)
				.width(Length::Fill);

			for pump in self.cooling.pumps() {
				out = out.push(view_fan(pump));
			}

			Some(out.into())
		} else {
			None
		}
	}

	fn view_fans(&self) -> Element<'a, Message> {
		column(std::iter::once(section_label("FANS")).chain(self.cooling.fans().map(view_fan)))
			.spacing(8.0)
			.width(Length::Fill)
			.into()
	}
}

/// A small upper-case heading over a list in the card.
fn section_label<'a>(label: &'a str) -> Element<'a, Message> {
	text(label).size(11.0).font(BOLD).into()
}

fn view_fan<'a>(fan: &'a Fan) -> Element<'a, Message> {
	let icon = match fan.kind {
		FanKind::Cpu => phosphor_icon!("fan"),
		FanKind::Gpu => phosphor_icon!("graphics-card"),
		FanKind::Pump => phosphor_icon!("drop"),
		FanKind::Case => phosphor_icon!("desktop-tower"),
		FanKind::System => phosphor_icon!("laptop"),
	};

	let dup: Option<Element<Message>> = if matches!(fan.extra, Some(Extra::PossibleDuplicate(_, _)))
	{
		// TODO: Tooltip
		Some(svg(phosphor_icon!("copy")).width(10.0).height(10.0).into())
	} else {
		None
	};

	let max = fan.max.unwrap_or(4000);
	let min = fan.min.unwrap_or(0);

	let layers = vec![
		// TODO: Think about, if we want to actually treat the x axis as the min line, or as 0
		Layer::new(move |sample: &Option<u32>| (sample.unwrap_or(0) - min) as f32 / max as f32)
			.with_fill(COLORS.decorative.teal),
	];

	row![
		container(svg(icon))
			.center(32.0)
			.padding(8.0)
			.style(|_| container::Style {
				background: Some(COLORS.decorative.teal.into()),
				border: iced::Border {
					color: COLORS.border,
					width: 2.0,
					radius: 3.0.into(),
				},
				..Default::default()
			}),
		column![
			row![reading(&fan.name), dup]
				.width(Length::Fill)
				.spacing(6.0),
			fan.duty
				.map(|duty| text(format!("PWM {:.0}%", duty * 100.0)).size(12.0)),
		]
		.width(Length::FillPortion(2)),
		small_graph(&fan.history, layers, 36.0),
		fan.rpm
			.map_or(text("idle"), |rpm| text(format!(
				"{} rpm",
				rpm.separate_with_commas()
			)))
			.size(12.0)
			.font(BOLD)
			.width(Length::Fill)
			.align_x(Alignment::End)
	]
	.align_y(Alignment::Center)
	.width(Length::Fill)
	.spacing(14.0)
	.into()
}
