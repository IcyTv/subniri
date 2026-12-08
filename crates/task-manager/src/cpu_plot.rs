use std::{
	sync::atomic::AtomicBool,
	time::{Duration, Instant},
};

use iced::{
	Element, Subscription, Task, Theme, theme,
	widget::{column, container, text},
};
use iced_plot::{
	Fill, HLine, LineStyle, PlotUiMessage, PlotWidget, PlotWidgetBuilder, Series, ShapeId,
};
use neo_widgets::{appearance::Appearance, widgets::neo_card};
use procfs::{CpuTime, CurrentSI, KernelStats};

fn main() -> Result<(), Box<dyn std::error::Error>> {
	log::init!("task-manager")?;

	let app = iced::application(TaskManager::new, TaskManager::update, TaskManager::view)
		.theme(|task_manager: &TaskManager| task_manager.apperance.colors().iced_theme())
		.style(TaskManager::style)
		.subscription(TaskManager::subscription);

	Ok(app.run()?)
}

#[derive(Debug, Clone)]
enum Message {
	NewStats(Instant, KernelStats),
	NewUsagePercentage(f64),
	CpuPlot(PlotUiMessage),
	Noop,
}

struct TaskManager {
	apperance: Appearance,
	every: Duration,
	last_stats: Option<KernelStats>,
	usage_percentage: f64,

	startup: Instant,

	cpu_plot: PlotWidget,
	cpu_series: ShapeId,
}

impl TaskManager {
	fn new() -> (Self, Task<Message>) {
		let every = Duration::from_millis(500);
		let apperance = Appearance::default();
		let startup = Instant::now();

		let (cpu_plot, cpu_series) = Self::cpu_plot(&apperance, every, startup);

		(
			Self {
				apperance,
				every,
				last_stats: None,
				usage_percentage: 0.0,

				startup,

				cpu_plot,
				cpu_series,
			},
			Task::none(),
		)
	}

	fn subscription(&self) -> Subscription<Message> {
		let tick = iced::time::every(self.every).map(|instant| {
			//
			let stats = match KernelStats::current() {
				Ok(stats) => stats,
				Err(e) => {
					log::error!("Failed to get kernel stats: {e}");
					return Message::Noop;
				}
			};

			Message::NewStats(instant, stats)
		});

		Subscription::batch([tick])
	}

	fn update(&mut self, message: Message) -> Task<Message> {
		match message {
			Message::NewStats(instant, stats) => {
				self.update_stats(instant, stats).unwrap_or_else(|e| {
					log::error!("{e}");
					Task::none()
				})
			}
			Message::NewUsagePercentage(percentage) => {
				self.usage_percentage = percentage;
				Task::none()
			}

			Message::CpuPlot(msg) => {
				self.cpu_plot.update(msg);
				Task::none()
			}

			Message::Noop => Task::none(),
		}
	}

	fn view(&self) -> Element<'_, Message> {
		column![
			neo_card(text(format!("CPU Usage: {:.0}%", self.usage_percentage))),
			container(self.cpu_plot.view().map(Message::CpuPlot))
				.width(100.0)
				.height(100.0),
		]
		.into()
	}

	fn style(&self, _theme: &Theme) -> theme::Style {
		let colors = self.apperance.colors();

		theme::Style {
			background_color: colors.canvas,
			text_color: colors.text,
		}
	}
}

impl TaskManager {
	fn update_stats(
		&mut self, instant: Instant, stats: KernelStats,
	) -> Result<Task<Message>, Box<dyn std::error::Error>> {
		let Some(last) = &self.last_stats else {
			self.last_stats = Some(stats);
			return Ok(Task::none());
		};

		let delta = stats.total.total_ms() - last.total.total_ms();
		let idle = (stats.total.idle_ms() + stats.total.iowait_ms().unwrap_or(0))
			- (last.total.idle_ms() + last.total.iowait_ms().unwrap_or(0));

		let used = delta - idle;

		log::trace!("CPU active {}/500ms", used);

		let percentage = 100.0 * used as f64 / delta as f64;

		self.last_stats = Some(stats);

		let startup = self.startup;

		let display_duration = Duration::from_secs(60);
		let amount_of_items = display_duration.as_millis() / self.every.as_millis();

		self.cpu_plot
			.update_series(&self.cpu_series, |series| {
				static INITIALIZED: AtomicBool = AtomicBool::new(false);

				if !INITIALIZED.swap(true, std::sync::atomic::Ordering::AcqRel) {
					series.positions.remove(0);
				}

				let diff = instant - startup;
				let diff_ms = diff.as_millis() as f64;

				series.positions.push([diff_ms, percentage]);

				if series.positions.len() > amount_of_items as usize {
					series.positions.remove(0);
				}
			})
			.unwrap();

		Ok(Task::done(Message::NewUsagePercentage(percentage)))
	}

	fn cpu_plot(
		apperance: &Appearance, every: Duration, startup: Instant,
	) -> (PlotWidget, ShapeId) {
		let colors = apperance.colors();

		let series = Series::line_only(vec![[0.0, 0.0]], LineStyle::solid())
			.with_label("cpu usage")
			.with_color(colors.feedback.danger);

		let id = series.id;

		let hline_zero = HLine::new(0.0).with_label("Idle");

		let fill = Fill::new(id, hline_zero.id)
			.with_label("Usage")
			.with_color(colors.feedback.danger);

		let plot = PlotWidgetBuilder::new()
			// .with_x_label("time")
			// .with_y_label("usage")
			.with_y_lim(0.0, 100.0)
			.with_autoscale_on_updates(true)
			.disable_legend()
			.with_cursor_overlay(false)
			.disable_controls_help()
			.with_x_tick_labels(true)
			.with_x_tick_formatter(move |tick| {
				let val = tick.value as u64;
				let duration = Duration::from_millis(val);
				let instant = startup + duration;

				let elapsed = instant.elapsed();

				format!("{:.02}s", elapsed.as_secs_f32())
			})
			// .with_x_tick_producer(move |min, max, _| {
			// 	((min as u64)..=(max as u64))
			// 		.into_iter()
			// 		.step_by(every.as_millis() as usize)
			// 		.map(|val| Tick::new(val as f64, every.as_millis() as f64, TickWeight::Major))
			// 		.collect()
			// })
			// .without_grid()
			.add_series(series)
			.with_hover_highlight_provider(|_ctx, point| {
				let usage = point.y;
				Some(format!("{usage:.0}%"))
			})
			.with_crosshairs(true)
			.with_hover_radius_px(10000.0)
			.add_hline(hline_zero)
			.add_fill(fill)
			.build()
			.unwrap();

		(plot, id)
	}
}

trait CpuTimeExt {
	fn total_ms(&self) -> u64;
}

impl CpuTimeExt for CpuTime {
	fn total_ms(&self) -> u64 {
		self.user_ms()
			+ self.nice_ms()
			+ self.system_ms()
			+ self.idle_ms()
			+ self.iowait_ms().unwrap_or(0)
			+ self.irq_ms().unwrap_or(0)
			+ self.softirq_ms().unwrap_or(0)
			+ self.steal_ms().unwrap_or(0)
			+ self.guest_ms().unwrap_or(0)
			+ self.guest_nice_ms().unwrap_or(0)
	}
}
