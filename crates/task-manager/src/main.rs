mod apps;
mod portal;
mod processes;
mod procfs_reader;
mod system;
mod ui;
mod windows;

use std::time::Duration;

use clap::Parser;
use iced::{
	Element, Subscription, Task, Theme, theme,
	widget::{row, text},
};
use neo_widgets::{appearance::Appearance, widgets::neo_card};

use crate::{
	system::{Message as SystemMessage, System},
	ui::{
		PerformancePage, ProcessTree, Sidebar, performance, process_overview, process_tree,
		sidebar::{self, Page},
	},
};

#[cfg(feature = "systemd")]
use crate::ui::{ServicesPage, services};

#[derive(Parser)]
struct Args {
	/// Set the page to start the task manager in
	#[clap(short = 'p', long, default_value_t = sidebar::Page::Processes)]
	page: sidebar::Page,
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
	log::init!("task_manager", "icetop")?;

	let app = iced::application(TaskManager::new, TaskManager::update, TaskManager::view)
		.title("Icetop")
		.window(iced::window::Settings {
			// Matches the installed `icetop.desktop`, so compositors and
			// taskbars resolve the window's icon and name.
			platform_specific: iced::window::settings::PlatformSpecific {
				application_id: "icetop".into(),
				..Default::default()
			},
			..Default::default()
		})
		.theme(|task_manager: &TaskManager| task_manager.apperance.colors().iced_theme())
		.style(TaskManager::style)
		.subscription(TaskManager::subscription);

	Ok(app.run()?)
}

#[derive(Debug, Clone)]
enum Message {
	Tick,
	ProcessTree(process_tree::Message),
	PerformancePage(performance::Message),
	Sidebar(sidebar::Message),
	System(SystemMessage),
	#[cfg(feature = "systemd")]
	Services(services::Message),
}

struct TaskManager {
	apperance: Appearance,

	process_tree: ProcessTree,
	performance: PerformancePage,
	#[cfg(feature = "systemd")]
	services: ServicesPage,
	sidebar: Sidebar,

	system: System,
}

impl TaskManager {
	fn new() -> (Self, Task<Message>) {
		let args = Args::parse();

		let mut sidebar = Sidebar::new();
		sidebar.current_page = args.page;

		let (process_tree, process_tree_task) = ProcessTree::new();
		let (performance, performance_task) = PerformancePage::new();
		#[cfg(feature = "systemd")]
		let (services, services_task) = ServicesPage::new();
		let (system, system_task) = System::new();

		(
			Self {
				apperance: Appearance::default(),

				process_tree,
				performance,
				#[cfg(feature = "systemd")]
				services,
				sidebar,
				system,
			},
			Task::batch([
				process_tree_task.map(Message::ProcessTree),
				performance_task.map(Message::PerformancePage),
				#[cfg(feature = "systemd")]
				services_task.map(Message::Services),
				system_task.map(Message::System),
			]),
		)
	}

	fn subscription(&self) -> Subscription<Message> {
		let tick = iced::time::every(Duration::from_secs(1)).map(|_| Message::Tick);
		Subscription::batch([
			self.process_tree.subscription().map(Message::ProcessTree),
			self.performance
				.subscription()
				.map(Message::PerformancePage),
			#[cfg(feature = "systemd")]
			self.services.subscription().map(Message::Services),
			tick,
		])
	}

	fn update(&mut self, message: Message) -> Task<Message> {
		match message {
			// NOTE: The reason to use message passing here is, so the sidebar can (theoretically)
			// reactively change
			Message::ProcessTree(process_tree::Message::ActiveProcesses(processes)) => self
				.sidebar
				.update(sidebar::Message::ChangeActiveProcesses(processes))
				.map(Message::Sidebar),
			Message::ProcessTree(msg) => self.process_tree.update(msg).map(Message::ProcessTree),
			Message::PerformancePage(msg) => {
				self.performance.update(msg).map(Message::PerformancePage)
			}
			#[cfg(feature = "systemd")]
			Message::Services(msg) => self.services.update(msg).map(Message::Services),
			Message::Sidebar(sidebar::Message::ChangeActivePage(page)) => {
				let pt = self
					.process_tree
					.update(process_tree::Message::CloseOverview)
					.map(Message::ProcessTree);
				let sb = self
					.sidebar
					.update(sidebar::Message::ChangeActivePage(page))
					.map(Message::Sidebar);
				Task::batch([pt, sb])
			}
			Message::Sidebar(msg) => self.sidebar.update(msg).map(Message::Sidebar),
			Message::System(msg) => self.system.update(msg).map(Message::System),
			Message::Tick => self.system.sample().map(Message::System),
		}
	}

	fn view(&self) -> Element<'_, Message> {
		let page = match self.sidebar.current_page {
			Page::Processes => self
				.process_tree
				.view(&self.system)
				.map(Message::ProcessTree),
			Page::Performance => self
				.performance
				.view(&self.system)
				.map(Message::PerformancePage),
			#[cfg(feature = "systemd")]
			Page::Services => self.services.view().map(Message::Services),
			Page::StartupApps | Page::Users | Page::History => neo_card(text("TODO")).into(),
		};
		let mut out = row![self.sidebar.view(&self.system).map(Message::Sidebar), page,];

		if let Some(overview) = self.process_tree.overview() {
			out = out.push(overview.map(|message| match message {
				process_overview::Message::Close => {
					Message::ProcessTree(process_tree::Message::CloseOverview)
				}
			}));
		}

		out.into()
	}

	fn style(&self, _theme: &Theme) -> theme::Style {
		let colors = self.apperance.colors();

		theme::Style {
			background_color: colors.canvas,
			text_color: colors.text,
		}
	}
}
