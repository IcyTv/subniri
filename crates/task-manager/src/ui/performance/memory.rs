use human_bytes::human_bytes;
use iced::{
	Element, Length,
	widget::{column, grid, row, space, text},
};
use neo_widgets::style::COLORS;

use super::{
	Message,
	widgets::{
		BOLD, Layer, bar, graph, header_value, legend_item, percent, section, section_header,
	},
};
use crate::system::memory::{Mem, Memory, Sample};

/// The memory card, over the collected [`Memory`] data.
#[derive(Clone, Copy)]
pub struct MemoryCard<'a> {
	pub memory: &'a Memory,
}

impl<'a> MemoryCard<'a> {
	pub fn view(&self) -> Element<'a, Message> {
		section(
			section_header(
				COLORS.decorative.purple,
				"Memory",
				Option::<String>::None,
				// TODO: Think about what should actually go here... Used + GPU maybe? Should it
				// match up with the sidebar glance?
				header_value(percent(self.memory.percentages().used)),
			),
			self.body(),
		)
	}

	fn body(&self) -> Element<'a, Message> {
		column![self.bar(), self.legend(), self.graph(), self.swap()]
			.spacing(16.0)
			.width(Length::Fill)
			.into()
	}

	fn bar(&self) -> Element<'a, Message> {
		let Mem {
			used,
			gpu,
			cache,
			buffers,
			..
		} = self.memory.percentages();

		bar(
			&[
				(used, COLORS.decorative.purple),
				(gpu, COLORS.decorative.mint),
				(cache, COLORS.decorative.pink),
				(buffers, COLORS.decorative.teal),
			],
			22.0,
		)
	}

	fn legend(&self) -> Element<'a, Message> {
		// TODO: Do we loose precision here?
		let Mem {
			used,
			gpu,
			cache,
			buffers,
			free,
		} = self.memory.percentages();
		let total = self.memory.meminfo.mem_total as f32;
		let bytes = |share: f32| human_bytes(share * total);

		let mut items = vec![legend_item(COLORS.decorative.purple, "Used", bytes(used))];
		// Only where a GPU reports its use of system RAM.
		if gpu > 0.0 {
			items.push(legend_item(COLORS.decorative.mint, "GPU", bytes(gpu)));
		}
		items.extend([
			legend_item(COLORS.decorative.pink, "Cache", bytes(cache)),
			legend_item(COLORS.decorative.teal, "Buffers", bytes(buffers)),
			legend_item(COLORS.white, "Free", bytes(free)),
		]);

		grid(items)
			.columns(2)
			.spacing(10.0)
			.height(Length::Shrink)
			.width(300.0)
			.into()
	}

	/// Used in purple, the GPUs' share in mint, cache in pink and buffers in
	/// teal, stacked.
	fn graph(&self) -> Element<'a, Message> {
		graph(
			&self.memory.history,
			vec![
				Layer::new(|sample: &Sample| {
					sample.used + sample.gpu + sample.cache + sample.buffers
				})
				.with_fill(COLORS.decorative.teal)
				.with_line_width(2.5),
				Layer::new(|sample: &Sample| sample.used + sample.gpu + sample.cache)
					.with_fill(COLORS.decorative.pink),
				Layer::new(|sample: &Sample| sample.used + sample.gpu)
					.with_fill(COLORS.decorative.mint),
				Layer::new(|sample: &Sample| sample.used).with_fill(COLORS.decorative.purple),
			],
			true,
		)
	}

	fn swap(&self) -> Element<'a, Message> {
		// TODO: zram? zswap? Compressed swap?

		let mut out = column![]
			.width(Length::Fill)
			.spacing(12.0)
			.width(Length::Fill);

		for swap in &self.memory.swaps {
			out = out.push(row![
				text(format!("Swap: ({})", swap.filename))
					.size(12.0)
					.font(BOLD),
				space::horizontal(),
				text(format!(
					"{} / {}",
					human_bytes(swap.used as f64 * 1000.0),
					human_bytes(swap.size as f64 * 1000.0)
				))
				.size(12.0)
			])
		}

		out.into()
	}
}
