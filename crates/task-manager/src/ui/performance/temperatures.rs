//! The temperatures card: every temperature the hwmon drivers report, sorted
//! into each component's headline reading, the rest, and per core readings.

use iced::{
	Alignment, Element, Length,
	widget::{Id, column, row, svg},
};
use neo_widgets::{phosphor_icon, style::COLORS};

use super::widgets::{
	Layer, MISSING, disclosure, header_note, reading, reading_note, reading_row, section_header,
	section_with_id, separator, small_graph,
};
use crate::system::temperatures::{Temperature, Temperatures};

#[derive(Debug, Clone)]
pub enum Message {
	ToggleShowMore(bool),
}

/// The temperatures card, over the collected [`Temperatures`] data.
#[derive(Clone, Copy)]
pub struct TemperaturesCard<'a> {
	pub temperatures: &'a Temperatures,
	pub showing_more: bool,
}

impl<'a> TemperaturesCard<'a> {
	pub fn view(&self) -> Element<'a, Message> {
		// The header cuts it short where it doesn't fit.
		let model = &self.temperatures.cpu_model;
		let subtitle = match self.temperatures.cpu_driver() {
			Some(driver) => format!("{model} · {driver}"),
			None => model.clone(),
		};
		let hottest = Temperatures::hottest(self.temperatures.all().iter())
			.and_then(|sensor| sensor.current)
			.map(|celsius| format!("hottest {celsius:.0} °C"))
			.unwrap_or_default();

		section_with_id(
			Id::new(super::TEMPERATURES),
			section_header(
				COLORS.decorative.orange,
				"Temperatures",
				Some(subtitle),
				header_note(hottest),
			),
			self.body(),
		)
	}

	fn body(&self) -> Element<'a, Message> {
		let mut out = column![].spacing(16.0).width(Length::Fill);

		for temp in self.temperatures.headlines() {
			out = out.push(self.temperature(temp));
		}

		out = out.extend([
			separator(),
			disclosure(
				"More sensors",
				self.temperatures.more().count(),
				self.showing_more,
				None,
				Message::ToggleShowMore(!self.showing_more),
			),
		]);
		if self.showing_more {
			out = out.extend(self.temperatures.more().map(|temp| self.temperature(temp)));
		}

		out.into()
	}

	fn temperature(&self, temp: &'a Temperature) -> Element<'a, Message> {
		let limit = match (temp.max, temp.crit) {
			(None, None) => "no limit reported".to_string(),
			(None, Some(crit)) => format!("crit {crit:.0} °C"),
			(Some(max), None) => format!("max {max:.0} °C"),
			(Some(max), Some(crit)) => format!("max {max:.0} · crit {crit:.0} °C"),
		};

		let mut title = row![reading(&temp.name)]
			.spacing(6.0)
			.align_y(Alignment::Center);
		if temp.possible_copy_of.is_some() {
			// TODO: Tooltip
			title = title.push(svg(phosphor_icon!("copy")).width(10.0).height(10.0));
		}

		let scale = 1.0 / temp.crit.unwrap_or(100.0);

		let layers = vec![
			Layer::new(move |s: &Option<f32>| s.unwrap_or(0.0) * scale)
				.with_fill(COLORS.decorative.yellow),
		];

		let current = temp
			.current
			.map_or_else(|| MISSING.to_owned(), |celsius| format!("{celsius:.0} °C"));
		column![
			reading_row(title, reading_note(limit), reading(current)),
			small_graph(&temp.history, layers, 36.0),
		]
		.spacing(4.0)
		.into()
	}
}
