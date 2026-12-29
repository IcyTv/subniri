use std::collections::HashSet;

use human_bytes::human_bytes;
use iced::{
	Alignment, Element, Length, Padding, Subscription, Task,
	widget::{Id, column, row, space, svg, text},
};
use neo_widgets::{
	phosphor_icon,
	style::COLORS,
	widgets::{
		neo_button, neo_card, neo_scrollable, neo_segmented, scroll_into_view, stretch_grid,
	},
};

use self::{
	clocks::ClocksCard,
	widgets::{BOLD, MONO},
};
use self::{
	cooling::CoolingCard, cpu::CpuCard, disk::DiskCard, gpu::GpuCard, memory::MemoryCard,
	network::NetworkCard, power::PowerCard, temperatures::TemperaturesCard,
};
use crate::{system::System, ui::sidebar::UPTIME_PRINTER};

mod clocks;
mod cooling;
mod cpu;
mod disk;
mod gpu;
mod memory;
mod network;
mod power;
mod temperatures;
mod widgets;

/// The page's scrollable, and the cards that grow, to scroll them into view.
const SCROLL: &str = "performance";
const TEMPERATURES: &str = "performance-temperatures";
const COOLING: &str = "performance-cooling";
const CLOCKS: &str = "performance-clocks";

#[derive(Debug, Clone)]
pub enum Message {
	// Tick,
	// System(system::Message),
	Network(network::Message),
	Temperatures(temperatures::Message),
	Cooling(cooling::Message),
	Clocks(clocks::Message),
}

/// Space between the cards, and between the header and the cards.
const GAP: f32 = 16.0;
/// Room right of and below the cards for their hard shadows, which the
/// scrollable would otherwise cut off.
const SHADOW: f32 = 4.0;

pub struct PerformancePage {
	/// Whether the temperatures and cooling cards show their "more" lists.
	temperatures_more: bool,
	cooling_more: bool,
	clocks_by_core: bool,
	/// Interfaces whose public addresses are shown rather than masked. Empty
	/// at start, and never saved, so a screen share doesn't show them unless
	/// the user just revealed them.
	revealed: HashSet<String>,
}

impl PerformancePage {
	pub fn new() -> (Self, Task<Message>) {
		let page = Self {
			temperatures_more: false,
			cooling_more: false,
			clocks_by_core: false,
			revealed: HashSet::new(),
		};
		(page, Task::none())
	}

	pub fn subscription(&self) -> Subscription<Message> {
		// iced::time::every(Duration::from_secs(1)).map(|_| Message::Tick)
		Subscription::none()
	}

	pub fn update(&mut self, msg: Message) -> Task<Message> {
		match msg {
			// Message::Tick => self.system.sample().map(Message::System),
			// Message::System(message) => {
			// 	self.system.update(message);
			// 	Task::none()
			// }
			Message::Network(network::Message::ToggleReveal(name)) => {
				if !self.revealed.remove(&name) {
					self.revealed.insert(name);
				}
				Task::none()
			}
			Message::Temperatures(temperatures::Message::ToggleShowMore(show)) => {
				self.temperatures_more = show;
				Self::scroll_to_grown(show, TEMPERATURES)
			}
			Message::Cooling(cooling::Message::ToggleShowMore(show)) => {
				self.cooling_more = show;
				Self::scroll_to_grown(show, COOLING)
			}
			Message::Clocks(clocks::Message::ToggleByCore(by_core)) => {
				self.clocks_by_core = by_core;
				Self::scroll_to_grown(by_core, CLOCKS)
			}
		}
	}

	/// Scrolls a card that grew into view.
	fn scroll_to_grown(grew: bool, card: &'static str) -> Task<Message> {
		if grew {
			scroll_into_view(Id::new(SCROLL), Id::new(card))
		} else {
			Task::none()
		}
	}

	/// The header stays put above the cards, which scroll beneath it.
	pub fn view<'a>(&'a self, system: &'a System) -> Element<'a, Message> {
		let cards = column![CpuCard { cpu: &system.cpu }.view(), self.grid(system)]
			.spacing(GAP)
			.padding(Padding {
				right: SHADOW,
				bottom: SHADOW,
				..Padding::ZERO
			})
			.width(Length::Fill);

		neo_card(
			column![
				self.header(system),
				neo_scrollable(cards)
					.spacing(8.0)
					.height(Length::Fill)
					.id(Id::new(SCROLL)),
			]
			.spacing(GAP)
			.height(Length::Fill),
		)
		.padding(20.0)
		.width(Length::Fill)
		.height(Length::Fill)
		.into()
	}

	/// Every card but the CPU's, three to a row, each row as tall as its
	/// tallest card.
	fn grid<'a>(&'a self, system: &'a System) -> Element<'a, Message> {
		let networks = system.networks.interfaces().iter().map(|network| {
			NetworkCard {
				network,
				revealed: self.revealed.contains(&network.name),
			}
			.view()
			.map(Message::Network)
		});
		let gpus = system.gpus.all().iter().map(|gpu| {
			GpuCard {
				gpu,
				system_ram: system.memory.meminfo.mem_total,
			}
			.view()
		});
		let temperatures = TemperaturesCard {
			temperatures: &system.temperatures,
			showing_more: self.temperatures_more,
		};
		let cooling = CoolingCard {
			cooling: &system.cooling,
			showing_more: self.cooling_more,
		};
		let clocks = ClocksCard {
			cpu: &system.cpu,
			gpu: &system.gpus,
			last_throttle: system.last_throttle,
			by_core: self.clocks_by_core,
		};
		let power = PowerCard {
			power: &system.power,
			gpus: &system.gpus,
		};

		stretch_grid(
			std::iter::once(
				MemoryCard {
					memory: &system.memory,
				}
				.view(),
			)
			.chain(system.disks.iter().map(|disk| DiskCard { disk }.view()))
			.chain(networks)
			.chain(gpus)
			.chain([
				temperatures.view().map(Message::Temperatures),
				cooling.view().map(Message::Cooling),
				clocks.view().map(Message::Clocks),
			])
			.chain((!power.is_empty()).then(|| power.view())),
		)
		.columns(3)
		.spacing(GAP)
		.into()
	}

	/// `PEREGRINE · AMD RYZEN AI 9 HX PRO 470 · 30.6 GiB · UP 2d 4h 17m` over
	/// the page title, with the time range and layout controls at the right.
	fn header<'a>(&'a self, system: &'a System) -> Element<'a, Message> {
		let machine = format!(
			"{} · {} · {} · up {}",
			system.hostname,
			system.cpu.model,
			human_bytes(system.memory.meminfo.mem_total as f64),
			UPTIME_PRINTER.span_to_string(&system.uptime)
		)
		.to_uppercase();

		row![
			column![
				text(machine).size(12.0).font(MONO),
				text("Performance").size(40.0).font(BOLD),
			]
			.spacing(4.0),
			space::horizontal(),
			// TODO: Only the last minute is kept so far; the longer ranges
			// need a history that keeps averages.
			neo_segmented(["60 s", "5 min", "1 h", "24 h"], 0),
			neo_button(
				row![
					svg(phosphor_icon!("squares-four")).width(16.0).height(16.0),
					text("Layout").size(13.0).font(BOLD),
				]
				.spacing(8.0)
				.align_y(Alignment::Center)
			)
			.hover_background(COLORS.decorative.yellow70),
		]
		.spacing(12.0)
		.align_y(Alignment::End)
		.into()
	}
}
