//! The process table: live processes grouped by category and sorted by a column.

mod columns;
mod order;
mod rows;
mod usage;
mod widgets;

use std::{ops::Range, time::Duration};

use daemon_common::{NetMonProxy, ProcessTraffic};
use iced::{
	Alignment, Element, Length, Padding, Subscription, Task, font,
	widget::{column, container, row, text},
};
use neo_widgets::{
	style::COLORS,
	widgets::{TableRow, neo_card, neo_table, neo_text_input, neo_toggle},
};
use rustc_hash::FxHashSet;

pub use self::{
	columns::{Column, Sort, Widths},
	rows::Layout,
};
use self::{
	order::Order,
	rows::{Fold, Row, Rows},
};
use crate::{
	apps::Category,
	processes::{NetError, Processes, PssBatch},
	system::System,
	ui::process_overview::{self, Details, process_overview},
	windows,
};

const REFRESH_INTERVAL: Duration = Duration::from_millis(500);
const ROW_HEIGHT: f32 = 36.0;
/// Space before every name, at the tree's top level.
const NAME_PADDING: f32 = 6.0;
/// How far each tree level indents the name column.
const INDENT: f32 = 24.0;

#[derive(Debug, Clone)]
pub enum Message {
	Tick,
	NetConnected(Result<NetMonProxy<'static>, NetError>),
	NetSnapshot(Result<ProcessTraffic, NetError>),
	PssRead(PssBatch),
	/// The indices of the rows on screen.
	VisibleRows(Range<usize>),
	/// A column header was clicked: sort by it, or reverse.
	SortBy(Column),
	/// A column's edge was dragged to make it this wide.
	ResizeColumn(Column, f32),
	/// The table was scrolled sideways to this offset.
	ScrollX(f32),
	SetLayout(Layout),
	/// Folds or unfolds a process's subtree.
	ToggleProcess(i32),
	/// Shows or hides a section's rows.
	ToggleSection(Category),
	Windows(windows::Event),
	/// Sent after every update, for the sidebar.
	ActiveProcesses(usize),
	/// A process row was clicked: show its overview, or hide it if shown.
	SelectProcess(i32),
	CloseOverview,
}

pub struct ProcessTree {
	processes: Processes,
	order: Order,
	rows: Rows,
	/// Rows on screen, as last reported by the list.
	visible_rows: Range<usize>,
	/// Scratch set of the processes whose memory those rows show.
	visible_pids: FxHashSet<i32>,
	/// The process whose overview is shown, re-read on every refresh.
	selected: Option<Details>,
	widths: Widths,
	/// How far the table is scrolled sideways, when its columns are wider
	/// than it is.
	scroll_x: f32,
}

impl ProcessTree {
	pub fn new() -> (Self, Task<Message>) {
		(
			Self {
				processes: Processes::new(),
				order: Order::new(Sort::new(Column::Pid)),
				rows: Rows::default(),
				visible_rows: 0..0,
				visible_pids: FxHashSet::default(),
				selected: None,
				widths: Widths::default(),
				scroll_x: 0.0,
			},
			Task::perform(Processes::connect_net(), Message::NetConnected),
		)
	}

	pub fn subscription(&self) -> Subscription<Message> {
		Subscription::batch([
			iced::time::every(REFRESH_INTERVAL).map(|_| Message::Tick),
			windows::subscription().map(Message::Windows),
		])
	}

	pub fn update(&mut self, message: Message) -> Task<Message> {
		// Messages that change nothing the rows are built from.
		match message {
			Message::VisibleRows(range) => {
				// Only steers the next PSS reads.
				self.visible_rows = range;
				return Task::none();
			}
			Message::ResizeColumn(column, width) => {
				self.widths.set(column, width);
				return Task::none();
			}
			Message::ScrollX(offset) => {
				self.scroll_x = offset;
				return Task::none();
			}
			_ => {}
		}
		let task = self.handle(message);
		self.rows.rebuild(&self.processes, &self.order);
		task.chain(Task::done(Message::ActiveProcesses(self.processes.len())))
	}

	fn handle(&mut self, message: Message) -> Task<Message> {
		match message {
			Message::Tick => {
				self.processes
					.refresh(|pid, change| self.order.note(pid, change));
				self.order.apply(&self.processes);
				self.refresh_selected();

				let traffic = match self.processes.request_traffic() {
					Some(request) => Task::perform(request, Message::NetSnapshot),
					None => Task::none(),
				};
				self.rows
					.visible_pids(self.visible_rows.clone(), &mut self.visible_pids);
				let visible = &self.visible_pids;
				let pss = match self.processes.request_pss(&|pid| visible.contains(&pid)) {
					Some(request) => Task::perform(request, Message::PssRead),
					None => Task::none(),
				};
				Task::batch([traffic, pss])
			}
			Message::PssRead(batch) => {
				self.processes
					.pss_received(batch, |pid, change| self.order.note(pid, change));
				self.order.apply(&self.processes);
				Task::none()
			}
			Message::NetConnected(result) => {
				self.processes.net_connected(result);
				Task::none()
			}
			Message::NetSnapshot(result) => {
				self.processes
					.traffic_received(result, |pid, change| self.order.note(pid, change));
				self.order.apply(&self.processes);
				Task::none()
			}
			Message::SortBy(column) => {
				self.order.click(column, &self.processes);
				Task::none()
			}
			Message::SetLayout(layout) => {
				self.rows.layout = layout;
				Task::none()
			}
			Message::ToggleProcess(pid) => {
				self.rows.toggle_process(pid);
				Task::none()
			}
			Message::ToggleSection(category) => {
				self.rows.toggle_section(category);
				Task::none()
			}
			Message::Windows(event) => {
				self.processes.set_windows(match event {
					windows::Event::Changed(windows) => Some(windows),
					windows::Event::Unavailable => None,
				});
				Task::none()
			}
			Message::SelectProcess(pid) => {
				self.selected = match &self.selected {
					Some(selected) if selected.pid == pid => None,
					_ => Details::read(pid, None).map(|mut details| {
						let process = &self.processes[pid];
						details.record(process.cpu, process.memory_bytes);
						details
					}),
				};
				Task::none()
			}
			Message::CloseOverview => {
				self.selected = None;
				Task::none()
			}
			Message::ActiveProcesses(_)
			| Message::VisibleRows(_)
			| Message::ResizeColumn(..)
			| Message::ScrollX(_) => Task::none(),
		}
	}

	/// Re-reads the selected process, dropping it once it exited.
	fn refresh_selected(&mut self) {
		let Some(selected) = &self.selected else {
			return;
		};
		let process = self
			.processes
			.get(selected.pid)
			.filter(|process| process.starttime == selected.starttime);
		self.selected = process.and_then(|process| {
			let mut details = Details::read(selected.pid, Some(selected))?;
			details.record(process.cpu, process.memory_bytes);
			Some(details)
		});
	}

	/// The selected process's overview, if one is selected.
	pub fn overview(&self) -> Option<Element<'_, process_overview::Message>> {
		let details = self.selected.as_ref()?;
		let process = self.processes.get(details.pid)?;
		let parent = self.processes.get(process.ppid);
		Some(process_overview(process, details, parent))
	}

	pub fn view<'a>(&'a self, system: &'a System) -> Element<'a, Message> {
		let summary = format!(
			"{} PROCESSES • {} THREADS • {} APPS",
			self.processes.len(),
			"some",
			self.rows.app_count()
		);

		neo_card(
			column![
				text(summary).color(COLORS.text.scale_alpha(0.9)).size(14.0),
				text("Processes").size(24.0).weight(font::Weight::Bold),
				self.search_bar(),
				self.filters(),
				self.table(system),
			]
			.width(Length::Fill),
		)
		.width(Length::Fill)
		.height(Length::Fill)
		.into()
	}

	fn search_bar(&self) -> Element<'_, Message> {
		row![
			neo_text_input("Filter by name, PID, ...", ""),
			neo_toggle()
				.width(40.0)
				.height(20.0)
				.toggled(self.rows.layout == Layout::Tree)
				.on_toggled(|tree| {
					Message::SetLayout(if tree { Layout::Tree } else { Layout::Flat })
				}),
			text(format!("{}", self.rows.layout)).width(40.0)
		]
		.align_y(Alignment::Center)
		.spacing(12.0)
		.into()
	}

	fn filters(&self) -> Element<'_, Message> {
		row![].into()
	}

	fn table<'a>(&'a self, system: &'a System) -> Element<'a, Message> {
		let net_available = self.processes.net_available();
		let mem_total = self.processes.memory_total;
		let sort = self.order.sort();

		neo_table(&self.widths, self.rows.len(), move |index| {
			let row = self.rows.get(index).expect("index is below `rows.len()`");
			let table_row = match row {
				Row::Category {
					category,
					processes,
					collapsed,
				} => TableRow::span(widgets::category(category, processes, collapsed))
					.on_press(Message::ToggleSection(category)),
				Row::Process {
					pid,
					depth,
					usage,
					fold,
				} => {
					let process = &self.processes[pid];
					let selected = self.selected.as_ref().is_some_and(|s| s.pid == pid);
					TableRow::cells(|column: Column| {
						let cell = column.cell(process, &usage, mem_total, net_available);
						match column {
							Column::Name => name_cell(cell, depth, fold, pid),
							_ => cell,
						}
					})
					.selected(selected)
					// The fold toggle inside handles its own clicks first.
					.on_press(Message::SelectProcess(pid))
				}
				Row::KernelFamily { family } => {
					let family = self.rows.family(family);
					TableRow::cells(|column: Column| match column {
						Column::Name => name_cell(
							widgets::kernel_family(&family.name, family.count),
							0,
							Fold::Leaf,
							0,
						),
						_ => column
							.usage_cell(&family.usage, mem_total, net_available)
							.unwrap_or_else(|| text("").into()),
					})
				}
			};
			// Section headers are ruled above and below, like the header
			// row; the rule above is the previous row's bottom line.
			if matches!(self.rows.get(index + 1), Some(Row::Category { .. })) {
				table_row.rule_below(true)
			} else {
				table_row
			}
		})
		.row_height(ROW_HEIGHT)
		.header_height(48.0)
		.subtitle(|column| column.subtitle(system))
		.sorted(sort.column, sort.descending)
		.on_sort(Message::SortBy)
		.on_resize(Message::ResizeColumn)
		.scroll_x(self.scroll_x, Message::ScrollX)
		.on_visible_rows(Message::VisibleRows)
		.into()
	}
}

/// A name cell, padded for its tree `depth`, after the toggle that folds
/// `pid`'s subtree (or, for a leaf, the room for one, so names line up).
fn name_cell(cell: Element<'_, Message>, depth: u16, fold: Fold, pid: i32) -> Element<'_, Message> {
	let toggle = match fold {
		Fold::Flat => None,
		Fold::Leaf => Some(widgets::fold_toggle(None)),
		Fold::Expanded => Some(widgets::fold_toggle(Some((
			false,
			Message::ToggleProcess(pid),
		)))),
		Fold::Collapsed => Some(widgets::fold_toggle(Some((
			true,
			Message::ToggleProcess(pid),
		)))),
	};
	container(
		row(toggle)
			.push(cell)
			.height(Length::Fill)
			.align_y(Alignment::Center),
	)
	.padding(Padding::ZERO.left(NAME_PADDING + f32::from(depth) * INDENT))
	.into()
}
