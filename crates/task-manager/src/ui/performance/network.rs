//! The network cards: per interface throughput, totals, addresses and what
//! NetworkManager knows about its connection.

use human_bytes::human_bytes;
use iced::widget::{column, container, mouse_area, row, svg, text};
use iced::{Alignment, Color, Element, Length, mouse};
use neo_widgets::{phosphor_icon, style::COLORS};

use super::widgets::{
	Layer, MONO, detail, graph, legend_item, peak_line, section, section_header, throughput_scale,
};
use crate::system::network::{
	ConnectionState, Network, Sample,
	link::{self, Address},
};

#[derive(Debug, Clone)]
pub enum Message {
	/// Show or mask the public addresses of the named interface.
	ToggleReveal(String),
}

/// One interface's card, over its collected [`Network`] data.
#[derive(Clone, Copy)]
pub struct NetworkCard<'a> {
	pub network: &'a Network,
	pub revealed: bool,
}

impl<'a> NetworkCard<'a> {
	pub fn view(&self) -> Element<'a, Message> {
		section(
			section_header(
				COLORS.decorative.green70,
				"Network",
				Some(self.network.name.clone()),
				self.badge(),
			),
			self.body(),
		)
	}

	fn badge(&self) -> Element<'a, Message> {
		let state = self.network.state;
		container(text(state_text(state)))
			.style(move |_| container::Style {
				background: Some(state_color(state).into()),
				border: iced::Border {
					color: COLORS.border,
					width: 2.0,
					radius: 3.0.into(),
				},
				..Default::default()
			})
			.padding(4.0)
			.into()
	}

	fn body(&self) -> Element<'a, Message> {
		column![self.graph(), self.legend(), self.details()]
			.spacing(16.0)
			.width(Length::Fill)
			.into()
	}

	fn graph(&self) -> Element<'a, Message> {
		/// As the disk card's: 1 MiB/s at least.
		const SPEED_FLOOR: f32 = 1024.0 * 1024.0;

		let peak = self
			.network
			.history
			.iter()
			.map(|sample| sample.upload.max(sample.download))
			.fold(0.0, f32::max);
		let full_scale = throughput_scale(peak, SPEED_FLOOR);

		let mut layers = vec![
			Layer::new(move |sample: &Sample| sample.download / full_scale)
				.with_fill(COLORS.decorative.green70),
			Layer::new(move |sample: &Sample| sample.upload / full_scale)
				.with_stroke(COLORS.decorative.purple),
		];

		if peak > 0.0 {
			layers.push(peak_line(
				peak,
				full_scale,
				format!("{}/s", human_bytes(f64::from(peak))),
			));
		}

		graph(&self.network.history, layers, true).into()
	}

	fn legend(&self) -> Element<'a, Message> {
		column![
			legend_item(
				COLORS.decorative.green70,
				"Download",
				format!("{}/s", human_bytes(self.network.download))
			),
			legend_item(
				COLORS.decorative.purple,
				"Upload",
				format!("{}/s", human_bytes(self.network.upload))
			),
		]
		.width(Length::Fill)
		.into()
	}

	fn details(&self) -> Element<'a, Message> {
		let mut out = column![].width(Length::Fill);

		if let Some(name) = self.network.device.as_ref().and_then(|d| d.network_name()) {
			out = out.push(detail("SSID", name));
		}

		let primary = link::primary_addresses(&self.network.addresses);
		// One toggle per card, on the first row it applies to.
		let mut toggle_shown = false;
		for (label, address) in [("IPv4", primary.ipv4), ("IPv6", primary.ipv6)] {
			let Some(address) = address else { continue };
			let mut value = row![self.address_text(address)]
				.spacing(6.0)
				.align_y(Alignment::Center);
			if address.is_public() && !toggle_shown {
				value = value.push(self.reveal_toggle());
				toggle_shown = true;
			}
			out = out.push(detail(label, value));
		}
		// TODO: Show `primary.rest` (temporary and unique local addresses,
		// tagged as such and masked like the others) in a "+N" tooltip once
		// we have tooltips.

		out.into()
	}

	/// `address` with its prefix length, or a placeholder of the same kind if
	/// it is public and not revealed. The placeholder has a fixed length, so
	/// it gives nothing about the address away.
	fn address_text(&self, address: &Address) -> Element<'a, Message> {
		let content = if address.is_public() && !self.revealed {
			match address.ip {
				std::net::IpAddr::V4(_) => "•••.•••.•••.•••".to_owned(),
				std::net::IpAddr::V6(_) => "••••:••••:••••:••••::••••".to_owned(),
			}
		} else {
			format!("{}/{}", address.ip, address.prefix_len)
		};
		text(content).size(12.0).font(MONO).into()
	}

	/// An eye that shows or masks this card's public addresses.
	fn reveal_toggle(&self) -> Element<'a, Message> {
		let icon = if self.revealed {
			phosphor_icon!("eye-slash")
		} else {
			phosphor_icon!("eye")
		};
		mouse_area(svg(icon).width(14.0).height(14.0))
			.on_press(Message::ToggleReveal(self.network.name.clone()))
			.interaction(mouse::Interaction::Pointer)
			.into()
	}
}

fn state_text(state: ConnectionState) -> &'static str {
	match state {
		ConnectionState::Up => "Connected",
		ConnectionState::Portal => "Sign-in Required",
		ConnectionState::Limited => "No Internet",
		ConnectionState::Down => "Disconnected",
	}
}

fn state_color(state: ConnectionState) -> Color {
	match state {
		ConnectionState::Up => COLORS.feedback.success,
		ConnectionState::Portal | ConnectionState::Limited => COLORS.feedback.warning,
		ConnectionState::Down => COLORS.separator,
	}
}
