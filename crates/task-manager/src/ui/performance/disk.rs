//! The disk card: throughput of one physical disk and the usage of the
//! filesystems on it.

use human_bytes::human_bytes;
use iced::{Element, Length, widget::column};
use neo_widgets::style::COLORS;

use super::{
	Message,
	widgets::{
		Layer, graph, header_value, legend_item, peak_line, percent, section, section_header,
		throughput_scale, usage_bar,
	},
};
use crate::system::disk::{Disk, Sample};

/// The lowest full-scale throughput on the graph, in bytes per second, so
/// background writes don't fill it while the disk is otherwise idle.
const SPEED_FLOOR: f32 = 1024.0 * 1024.0;

/// One disk's card, over its collected [`Disk`] data.
#[derive(Clone, Copy)]
pub struct DiskCard<'a> {
	pub disk: &'a Disk,
}

impl<'a> DiskCard<'a> {
	pub fn view(&self) -> Element<'a, Message> {
		section(
			section_header(
				COLORS.decorative.teal,
				"Disk",
				Some(self.disk.name.clone()),
				header_value(percent(self.disk.total_usage_percentage())),
			),
			self.body(),
		)
	}

	fn body(&self) -> Element<'a, Message> {
		column![self.graph(), self.legend(), self.filesystems()]
			.spacing(16.0)
			.width(Length::Fill)
			.into()
	}

	/// Space in use as a dashed teal area; read and write speeds as lines on
	/// a scale that fits the peak in view with some headroom, but never below
	/// [`SPEED_FLOOR`].
	fn graph(&self) -> Element<'a, Message> {
		let peak = self
			.disk
			.history
			.iter()
			.map(|sample| sample.read.max(sample.write))
			.fold(0.0, f32::max);
		let full_scale = throughput_scale(peak, SPEED_FLOOR);

		let mut layers = vec![
			Layer::new(|sample: &Sample| sample.used).with_fill(COLORS.decorative.teal),
			Layer::new(move |sample: &Sample| sample.read / full_scale)
				.with_stroke(COLORS.decorative.purple),
			Layer::new(move |sample: &Sample| sample.write / full_scale)
				.with_stroke(COLORS.decorative.orange),
		];
		if peak > 0.0 {
			layers.push(peak_line(
				peak,
				full_scale,
				format!("{}/s", human_bytes(f64::from(peak))),
			));
		}

		graph(&self.disk.history, layers, true)
	}

	fn legend(&self) -> Element<'a, Message> {
		let (used, total) = self.disk.total_usage();

		column![
			legend_item(
				COLORS.decorative.teal,
				"Used",
				format!("{} / {}", human_bytes(used), human_bytes(total))
			),
			legend_item(
				COLORS.decorative.purple,
				"Read",
				format!("{} / s", human_bytes(self.disk.read_bytes_per_sec))
			),
			legend_item(
				COLORS.decorative.orange,
				"Write",
				format!("{} / s", human_bytes(self.disk.write_bytes_per_sec))
			),
		]
		.width(Length::Fill)
		.into()
	}

	fn filesystems(&self) -> Element<'a, Message> {
		let mut out = column![].spacing(12.0).width(Length::Fill);

		for fs in &self.disk.filesystems {
			out = out.push(usage_bar(
				fs.mount_point.display().to_string(),
				fs.used,
				fs.size,
				COLORS.decorative.teal,
			));
		}

		out.into()
	}
}
