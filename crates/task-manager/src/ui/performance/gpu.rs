use iced::{
	Color, Element, Length,
	widget::{column, grid},
};
use neo_widgets::style::COLORS;

use super::{
	Message,
	widgets::{
		Layer, detail, graph, header_value, legend_item, percent, section, section_header,
		separator, usage_bar, value,
	},
};
use crate::system::gpu::{EngineClass, Gpu, Sample};

/// One GPU's card, over its collected [`Gpu`] data.
#[derive(Clone, Copy)]
pub struct GpuCard<'a> {
	pub gpu: &'a Gpu,
	/// `MemTotal`, in bytes: the most shared memory the GPU could take,
	/// where its driver reports no cap of its own.
	pub system_ram: u64,
}

impl<'a> GpuCard<'a> {
	pub fn view(&self) -> Element<'a, Message> {
		section(
			section_header(
				COLORS.decorative.mint,
				"GPU",
				Some(&self.gpu.name),
				header_value(percent(self.gpu.stats.overall_busy().unwrap_or(0.0))),
			),
			self.body(),
		)
	}

	fn body(&self) -> Element<'a, Message> {
		column![
			self.graph(),
			self.legend(),
			self.vram(),
			self.shared_ram(),
			separator(),
			self.details()
		]
		.spacing(16.0)
		.width(Length::Fill)
		.into()
	}

	fn graph(&self) -> Element<'a, Message> {
		let mut layers = Vec::with_capacity(EngineClass::ALL.len() + 1);

		if self.gpu.stats.busy.is_some() {
			layers.push(
				Layer::new(|s: &Sample| s.busy.unwrap_or(0.0)).with_fill(COLORS.decorative.mint),
			);
		}

		for class in EngineClass::ALL {
			if self.gpu.stats.engines.get(class).is_some() {
				layers.push(
					Layer::new(move |s: &Sample| s.engines.get(class).unwrap_or(0.0))
						.with_stroke(color_for_class(&class)),
				)
			}
		}

		graph(&self.gpu.history, layers, true).into()
	}

	fn legend(&self) -> Element<'a, Message> {
		grid(
			std::iter::once((COLORS.decorative.mint, "Overall", self.gpu.stats.busy))
				.chain(EngineClass::ALL.iter().map(|class| {
					(
						color_for_class(class),
						class.name(),
						self.gpu.stats.engines.get(*class),
					)
				}))
				.map(|(color, name, usage)| {
					usage.map(|usage| legend_item(color, name, percent(usage)))
				})
				.map(Into::into),
		)
		.fluid(150.0)
		.spacing(10.0)
		.height(Length::Shrink)
		.into()
	}

	fn vram(&self) -> Option<Element<'a, Message>> {
		let vram = self.gpu.stats.vram?;
		let label = if self.gpu.integrated {
			"Dedicated VRAM"
		} else {
			"VRAM"
		};
		Some(usage_bar(
			label,
			vram.used,
			vram.total?,
			COLORS.decorative.mint,
		))
	}

	/// System RAM the GPU uses, only where it's an integrated GPU's working
	/// memory: discrete cards map a little for transfers, which says little.
	/// Out of the driver's cap on it (amdgpu's GTT size, xe's), else all of
	/// RAM (i915).
	fn shared_ram(&self) -> Option<Element<'a, Message>> {
		if !self.gpu.integrated {
			return None;
		}
		let shared = self.gpu.stats.gtt?;
		let total = shared.total.unwrap_or(self.system_ram);
		Some(usage_bar(
			"Shared RAM",
			shared.used,
			total,
			COLORS.decorative.mint,
		))
	}

	fn details(&self) -> Element<'a, Message> {
		let mut avg_temp = None;
		let mut max_temp = None;

		for temp in &self.gpu.stats.temperatures {
			avg_temp = Some(avg_temp.unwrap_or(0.0) + temp.celsius);
			max_temp = Some(max_temp.unwrap_or(0.0f32).max(temp.celsius));
		}

		avg_temp = avg_temp.map(|t| t / self.gpu.stats.temperatures.len() as f32);

		grid![
			self.gpu
				.stats
				.core_mhz
				.map(|mhz| detail("Clock", value(format!("{mhz} MHz")))),
			self.gpu.stats.power_watts.map(|power| {
				match self
					.gpu
					.stats
					.power_limit_watts
					.or(self.gpu.stats.package_power_limit_watts)
				{
					Some(limit) => detail("Power", value(format!("{power:.02} / {limit:.02} W"))),
					None => detail("Power", value(format!("{power:.02} W"))),
				}
			}),
			avg_temp.zip(max_temp).map(|(avg, max)| {
				if avg == max {
					detail("Temp", value(format!("{avg:.0} °C")))
				} else {
					detail("Temp", value(format!("{avg:.0} °C · hot {max:.0} °C")))
				}
			}),
			self.gpu
				.stats
				.profile
				.as_ref()
				.map(|p| detail("Profile", value(format!("{p}")))),
		]
		.columns(2)
		.height(Length::Shrink)
		.spacing(12.0)
		.into()
	}
}

fn color_for_class(class: &EngineClass) -> Color {
	match class {
		EngineClass::Graphics => COLORS.black,
		EngineClass::Compute => COLORS.feedback.danger,
		EngineClass::Copy => COLORS.feedback.info,
		EngineClass::Video => COLORS.decorative.purple,
		EngineClass::VideoDecode => COLORS.decorative.purple,
		EngineClass::VideoEncode => COLORS.decorative.coral,
		EngineClass::VideoEnhance => COLORS.decorative.green,
		EngineClass::Other => COLORS.decorative.pink,
	}
}
