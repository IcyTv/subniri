use human_bytes::human_bytes;
use iced::{
	Border, Color, Element, Length, Task, font,
	widget::{column, container, responsive, row, space, svg, text},
};
use jiff::fmt::friendly::{Designator, Spacing, SpanPrinter};
use neo_widgets::{
	phosphor_icon,
	style::COLORS,
	widgets::{NeoButtonStyle, NeoContentSurfaceStyle, NeoSurfaceStyle, neo_button, neo_card},
};

use crate::system::System;

#[derive(Debug, Clone)]
pub enum Message {
	ChangeActivePage(Page),
	ChangeActiveProcesses(usize),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
pub enum Page {
	Processes,
	Performance,
	#[cfg(feature = "systemd")]
	Services,
	StartupApps,
	Users,
	History,
}

impl ToString for Page {
	fn to_string(&self) -> String {
		match self {
			Self::Processes => "processes",
			Self::Performance => "performance",

			#[cfg(feature = "systemd")]
			Self::Services => "services",
			Self::StartupApps => "startup",
			Self::Users => "users",
			Self::History => "history",
		}
		.to_string()
	}
}

impl Page {
	pub fn icon(&self) -> svg::Handle {
		match self {
			Self::Processes => phosphor_icon!("list"),
			Self::Performance => phosphor_icon!("pulse"),
			#[cfg(feature = "systemd")]
			Self::Services => phosphor_icon!("hard-drives"),
			Self::StartupApps => phosphor_icon!("power"),
			Self::Users => phosphor_icon!("users"),
			Self::History => phosphor_icon!("clock"),
		}
	}

	pub fn text(&self) -> &'static str {
		match self {
			Self::Processes => "Processes",
			Self::Performance => "Performance",
			#[cfg(feature = "systemd")]
			Self::Services => "Services",
			Self::StartupApps => "Startup Apps",
			Self::Users => "Users",
			Self::History => "History",
		}
	}
}

pub struct Sidebar {
	username: String,
	kernel: String,
	desktop_env: String,
	pub current_page: Page,

	active_processes: usize,
	failing_services: usize,
	users: usize,
}

impl Sidebar {
	pub fn new() -> Self {
		let username = whoami::username().unwrap_or_else(|_| "unknown".to_string());
		let kernel = kernel_version().unwrap_or_else(|_| "unknown".to_string());
		let desktop_env = whoami::desktop_env()
			.map(|de| de.to_string())
			.unwrap_or_else(|| "unknown".to_string());

		Self {
			username,
			kernel,
			desktop_env,

			current_page: Page::Processes,

			active_processes: 1,
			failing_services: 1,
			users: 1,
		}
	}

	pub fn update(&mut self, msg: Message) -> Task<Message> {
		match msg {
			Message::ChangeActivePage(page) => self.current_page = page,
			Message::ChangeActiveProcesses(processes) => self.active_processes = processes,
		}
		Task::none()
	}

	pub fn view<'a>(&'a self, system: &'a System) -> Element<'a, Message> {
		neo_card(
			column![
				self.header(system),
				self.pages(),
				self.glances(system),
				space::vertical(),
				self.footer(system)
			]
			.spacing(16.0)
			.height(Length::Fill),
		)
		.height(Length::Fill)
		.into()
	}

	fn header<'a>(&'a self, system: &'a System) -> Element<'a, Message> {
		row![
			neo_card(svg(phosphor_icon!("pulse")).height(32.0).width(32.0))
				.background(COLORS.decorative.blue),
			column![
				text("Icetop").weight(font::Weight::Bold),
				text(format!("{}@{}", self.username, system.hostname))
			]
		]
		.spacing(8.0)
		.into()
	}

	fn pages(&self) -> Element<'_, Message> {
		let page_selector = |page: Page| {
			let style = if page == self.current_page {
				NeoButtonStyle {
					surface: NeoContentSurfaceStyle {
						surface: NeoSurfaceStyle {
							// TODO: dynamically switch based on theme
							background: COLORS.decorative.blue90,
							..Default::default()
						},
						..Default::default()
					},
					hovered: NeoSurfaceStyle {
						background: COLORS.decorative.blue70,
						..Default::default()
					},
					..Default::default()
				}
			} else {
				NeoButtonStyle {
					surface: NeoContentSurfaceStyle {
						surface: NeoSurfaceStyle {
							// TODO: dynamically switch based on theme
							background: COLORS.white,
							border: Color::TRANSPARENT,
							border_width: 0.,
							shadow_width: 0.,
							..Default::default()
						},
						// TODO: This makes the layout shifting slightly better, but it's not
						// perfect. It's also pretty hacky...
						padding: iced::Padding {
							top: 10.0,
							right: 14.0,
							bottom: 14.0,
							left: 10.0,
						},
					},
					..Default::default()
				}
			};

			let mut content = row![svg(page.icon()).height(24.0).width(24.0), text(page.text())]
				.width(Length::Fill)
				.spacing(8.0);

			// TODO: Move to neo_widgets
			fn badge<'a>(
				content: impl text::IntoFragment<'a>, bg: Color,
			) -> container::Container<'a, Message> {
				container(text(content))
					.style(move |_| {
						// TODO: Factor out into a neo_badge
						container::Style {
							border: Border {
								color: COLORS.border,
								width: 2.0,         //TODO
								radius: 3.0.into(), // TODO
							},
							background: Some(bg.into()),
							..Default::default()
						}
					})
					.padding([2.0, 8.0])
					.into()
			}

			match page {
				Page::Processes => {
					content = content
						.push(space::horizontal())
						.push(badge(format!("{}", &self.active_processes), COLORS.white))
				}
				#[cfg(feature = "systemd")]
				Page::Services => {
					content = content.push(space::horizontal()).push(badge(
						format!("{}", &self.failing_services),
						COLORS.feedback.danger,
					))
				}
				Page::Users => {
					content = content
						.push(space::horizontal())
						.push(badge(format!("{}", &self.users), COLORS.white))
				}
				_ => (),
			}

			neo_button(content)
				.style(style)
				.width(Length::Fill)
				.on_press(Message::ChangeActivePage(page))
		};

		let pages = [
			page_selector(Page::Processes),
			page_selector(Page::Performance),
			#[cfg(feature = "systemd")]
			page_selector(Page::Services),
			page_selector(Page::StartupApps),
			page_selector(Page::Users),
			page_selector(Page::History),
		];

		column(pages.map(Into::into)).spacing(8.0).into()
	}

	fn glances<'a>(&'a self, system: &'a System) -> Element<'a, Message> {
		fn glance<'b>(
			name: impl text::IntoFragment<'b>, value: impl text::IntoFragment<'b>, percentage: f32,
			color: Color,
		) -> Element<'b, Message> {
			column![
				row![
					text(name).weight(font::Weight::Bold).size(12.0),
					space::horizontal(),
					text(value).size(10.0)
				],
				neo_card(responsive(move |size| {
					let fill_size = size.width * percentage;

					container("")
						.style(move |_| container::Style {
							background: Some(color.into()),
							..Default::default()
						})
						.width(fill_size)
						.height(size.height)
				}))
				.width(Length::Fill)
				.height(18.0)
				.pad_to_border()
			]
			.into()
		}

		let mem = &system.memory.meminfo;
		let swaps = &system.memory.swaps;
		let (swaps_used, swaps_total) = swaps
			.iter()
			.fold((0, 0), |acc, s| (acc.0 + s.used, acc.1 + s.size));

		let mut out = column![
			text("AT A GLANCE").weight(font::Weight::Bold).size(10.0),
			glance(
				"CPU",
				format!("{:.0}%", system.cpu.total * 100.0),
				system.cpu.total,
				COLORS.decorative.yellow
			),
			glance(
				"Memory",
				format!(
					"{} / {}",
					human_bytes((mem.mem_total - mem.mem_free) as f64),
					human_bytes(mem.mem_total as f64)
				),
				(mem.mem_total - mem.mem_free) as f32 / mem.mem_total as f32,
				COLORS.decorative.purple
			),
			glance(
				"Swap",
				format!(
					"{} / {}",
					human_bytes(swaps_used as f64 * 1000.0),
					human_bytes(swaps_total as f64 * 1000.0)
				),
				swaps_used as f32 / swaps_total as f32,
				COLORS.decorative.mint
			),
			// glance(
			// 	"nvme0n1 /",
			// 	"412 / 953 G",
			// 	412.0 / 953.0,
			// 	COLORS.decorative.teal
			// ),
		]
		.spacing(6.0);

		for disk in &system.disks {
			let (used, total) = disk.total_usage();

			out = out.push(glance(
				&disk.name,
				format!("{} / {}", human_bytes(used), human_bytes(total)),
				used / total,
				COLORS.decorative.teal,
			));
		}

		out.into()
	}

	fn footer<'a>(&'a self, system: &'a System) -> Element<'a, Message> {
		column![
			container("")
				.style(|_| container::Style {
					background: Some(COLORS.separator.into()),
					..Default::default()
				})
				.height(2.0)
				.width(Length::Fill),
			row![
				text("Kernel").weight(font::Weight::Bold),
				space::horizontal(),
				text(&self.kernel)
			],
			row![
				text("DE").weight(font::Weight::Bold),
				space::horizontal(),
				text(&self.desktop_env),
			],
			row![
				text("Uptime").weight(font::Weight::Bold),
				space::horizontal(),
				text(UPTIME_PRINTER.span_to_string(&system.uptime)),
			]
		]
		.into()
	}
}

fn kernel_version() -> nix::Result<String> {
	let info = nix::sys::utsname::uname()?;
	Ok(info.release().to_string_lossy().into_owned())
}

// FIXME: THis exact same code is in bar and in perf... Factor this out to a shared module
pub const UPTIME_PRINTER: SpanPrinter = SpanPrinter::new()
	.spacing(Spacing::BetweenUnitsAndDesignators)
	.designator(Designator::Compact)
	.comma_after_designator(true);
