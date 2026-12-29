//! Pieces shared by the performance cards: the card frame, history buffer,
//! stacked history graph, segmented bars and small text helpers.

use iced::{
	Alignment, Border, Color, Element, Font, Length, Point, Rectangle, Renderer, Theme, alignment,
	font, mouse,
	widget::{
		Id, Row,
		canvas::{self, Frame, Geometry, LineDash, Path, Stroke},
		column, container, mouse_area, row, space, svg, text, tooltip,
	},
};
use neo_widgets::{
	phosphor_icon,
	style::COLORS,
	widgets::{NeoCard, NeoCardStyle, NeoSurfaceStyle, neo_card},
};

pub use neo_widgets::widgets::detail;

pub use crate::system::history::{HISTORY_LEN, History};

pub const GRAPH_HEIGHT: f32 = 180.0;

/// Text size of [`Layer`] labels.
const LABEL_SIZE: f32 = 10.0;

pub const MONO: Font = Font::MONOSPACE;
pub const BOLD: Font = Font {
	weight: font::Weight::Bold,
	..Font::DEFAULT
};

/// Shown in place of a reading that is missing.
pub const MISSING: &str = "—";

pub fn percent(fraction: f32) -> String {
	format!("{:.0}%", fraction * 100.0)
}

/// A header strip's main reading, at the right ([`section_header`]).
pub fn header_value<'a, Message: 'a>(value: impl text::IntoFragment<'a>) -> Element<'a, Message> {
	text(value).size(20.0).font(BOLD).into()
}

/// A header strip's reading in words, where there's no one number to show
/// (the hottest sensor, a count of fans).
pub fn header_note<'a, Message: 'a>(note: impl text::IntoFragment<'a>) -> Element<'a, Message> {
	text(note).size(12.0).font(MONO).into()
}

/// A monospace reading, e.g. the right side of a [`detail`].
pub fn value<'a, Message: 'a>(value: impl text::IntoFragment<'a>) -> Element<'a, Message> {
	text(value).size(12.0).font(MONO).into()
}

/// Small cards inside a card: the CPU's per-thread usage, per-core clocks.
pub fn tile_style() -> NeoCardStyle {
	NeoCardStyle {
		surface: NeoSurfaceStyle {
			shadow_width: 3.0,
			..NeoSurfaceStyle::default()
		},
		padding: [5.0, 6.0].into(),
	}
}

/// A row that opens and closes a part of a card: a caret, `label`, a count
/// badge and an optional monospace `summary`, toggled by pressing anywhere on
/// it.
pub fn disclosure<'a, Message: Clone + 'a>(
	label: &'a str, count: usize, open: bool, summary: Option<String>, toggle: Message,
) -> Element<'a, Message> {
	let caret = if open {
		phosphor_icon!("caret-down")
	} else {
		phosphor_icon!("caret-right")
	};
	let badge = container(text(count).size(11.0).font(MONO))
		.padding([0.0, 5.0])
		.style(|_| container::Style {
			background: Some(COLORS.white.into()),
			border: Border {
				color: COLORS.border,
				width: 1.5,
				radius: 3.0.into(),
			},
			..Default::default()
		});
	let mut header = row![
		svg(caret).width(16.0).height(16.0),
		text(label).size(12.0).font(BOLD),
		badge,
	]
	.spacing(8.0)
	.align_y(Alignment::Center);
	if let Some(summary) = summary {
		header = header.push(
			text(summary)
				.size(11.0)
				.font(MONO)
				.wrapping(text::Wrapping::None)
				.ellipsis(text::Ellipsis::End),
		);
	}
	mouse_area(header)
		.on_press(toggle)
		.interaction(mouse::Interaction::Pointer)
		.into()
}

/// `content` with `tip` in a small card above it on hover.
pub fn with_tip<'a, Message: 'a>(
	content: impl Into<Element<'a, Message>>, tip: impl Into<Element<'a, Message>>,
) -> Element<'a, Message> {
	let tip = neo_card(tip).padding([8.0, 10.0]);
	tooltip(content, tip, tooltip::Position::Top)
		.gap(8.0)
		.into()
}

/// A small graph's label row: its `title` (usually a [`reading`], in bold),
/// a monospace `note` (its limits, see [`reading_note`]) and its current
/// `reading` at the right.
pub fn reading_row<'a, Message: 'a>(
	title: impl Into<Element<'a, Message>>, note: impl Into<Element<'a, Message>>,
	reading: impl Into<Element<'a, Message>>,
) -> Element<'a, Message> {
	row![
		title.into(),
		space::horizontal(),
		note.into(),
		reading.into(),
	]
	.spacing(8.0)
	.align_y(Alignment::Center)
	.into()
}

/// The monospace note of a [`reading_row`].
pub fn reading_note<'a, Message: 'a>(note: impl text::IntoFragment<'a>) -> Element<'a, Message> {
	text(note).size(11.0).font(MONO).into()
}

/// The current reading of a [`reading_row`], or its title: bold.
pub fn reading<'a, Message: 'a>(reading: impl text::IntoFragment<'a>) -> Element<'a, Message> {
	text(reading).size(12.0).font(BOLD).into()
}

/// A [`graph`] `height` px tall without gridlines, as under a
/// [`reading_row`].
pub fn small_graph<'a, S: 'a, Message: 'a>(
	history: &'a History<S>, layers: Vec<Layer<'a, S>>, height: f32,
) -> Element<'a, Message> {
	container(graph(history, layers, false))
		.width(Length::Fill)
		.height(height)
		.into()
}

/// The top of a throughput graph: the window's peak, but never below
/// `floor` so background trickles don't fill it, with headroom.
pub fn throughput_scale(peak: f32, floor: f32) -> f32 {
	peak.max(floor) * 1.25
}

/// A dashed line at the window's `peak`, labelled with it, on a graph whose
/// top is `full_scale`.
pub fn peak_line<'a, S>(peak: f32, full_scale: f32, label: String) -> Layer<'a, S> {
	Layer::constant(peak / full_scale)
		.with_stroke(COLORS.border)
		.with_line_width(1.5)
		.with_line_dash(LineDash {
			segments: &[4.0, 4.0],
			offset: 0,
		})
		.with_label(label)
}

/// A card with a coloured header strip, a 2 px rule and `body` below it,
/// inset by the cards' padding.
pub fn section<'a, Message: 'a>(
	header: impl Into<Element<'a, Message>>, body: impl Into<Element<'a, Message>>,
) -> Element<'a, Message> {
	section_card(header, body).into()
}

/// A [`section`] named `id` for operations, e.g. for `scroll_into_view` to
/// find it. Name the card rather than wrapping it in a container, which
/// would keep it from stretching in a `stretch_grid`.
pub fn section_with_id<'a, Message: 'a>(
	id: impl Into<Id>, header: impl Into<Element<'a, Message>>,
	body: impl Into<Element<'a, Message>>,
) -> Element<'a, Message> {
	section_card(header, body).id(id).into()
}

fn section_card<'a, Message: 'a>(
	header: impl Into<Element<'a, Message>>, body: impl Into<Element<'a, Message>>,
) -> NeoCard<'a, Message> {
	let body = container(body).padding(14.0).width(Length::Fill);
	neo_card(column![header.into(), divider(), body].width(Length::Fill))
		.width(Length::Fill)
		.height(Length::Fit)
		.align_y(Alignment::Start)
		.pad_to_border()
}

/// The header strip: `title`, an optional monospace `subtitle`, and `value`
/// large at the right.
pub fn section_header<'a, Message: 'a>(
	color: Color, title: impl text::IntoFragment<'a>,
	subtitle: Option<impl text::IntoFragment<'a>>, value: impl Into<Element<'a, Message>>,
) -> Element<'a, Message> {
	let mut header = Row::new()
		.spacing(10.0)
		.align_y(Alignment::Center)
		.push(text(title).size(16.0).font(BOLD));
	// The subtitle takes what the title and value leave, on one line, cut
	// short with an ellipsis rather than squeezing the value onto two lines.
	header = match subtitle {
		Some(subtitle) => header.push(
			text(subtitle)
				.size(12.0)
				.font(MONO)
				.width(Length::Fill)
				.wrapping(text::Wrapping::None)
				.ellipsis(text::Ellipsis::End),
		),
		None => header.push(space::horizontal()),
	};
	let header = header.push(value);

	container(header)
		.padding([10.0, 14.0])
		.width(Length::Fill)
		.style(move |_| container::Style {
			background: Some(color.into()),
			..Default::default()
		})
		.into()
}

/// A 2 px horizontal rule in the border colour.
pub fn divider<'a, Message: 'a>() -> Element<'a, Message> {
	block(COLORS.border).width(Length::Fill).height(2.0).into()
}

pub fn separator<'a, Message: 'a>() -> Element<'a, Message> {
	block(COLORS.separator)
		.width(Length::Fill)
		.height(2.0)
		.into()
}

/// A plain coloured rectangle; size it with `width` and `height`.
pub fn block<'a, Message: 'a>(color: Color) -> container::Container<'a, Message> {
	container(space()).style(move |_| container::Style {
		background: Some(color.into()),
		..Default::default()
	})
}

/// A bordered colour square, as used in legends.
pub fn swatch<'a, Message: 'a>(color: Color, size: f32) -> Element<'a, Message> {
	block(color)
		.width(size)
		.height(size)
		.style(move |_| container::Style {
			background: Some(color.into()),
			border: Border {
				color: COLORS.border,
				width: 2.0,
				radius: 3.0.into(),
			},
			..Default::default()
		})
		.into()
}

/// A swatch and a bold label: a legend entry without a value.
pub fn legend_swatch<'a, Message: 'a>(
	color: Color, label: impl text::IntoFragment<'a>,
) -> Element<'a, Message> {
	row![swatch(color, 14.0), text(label).size(12.0).font(BOLD)]
		.spacing(6.0)
		.align_y(Alignment::Center)
		.into()
}

pub fn legend_item<'a, Message: 'a>(
	color: Color, name: &'static str, usage: impl text::IntoFragment<'a>,
) -> Element<'a, Message> {
	row![
		swatch(color, 12.0),
		text(name).size(12.0),
		space::horizontal(),
		text(usage).size(12.0).font(BOLD)
	]
	.spacing(10.0)
	.into()
}

/// `label` and `used / total` bytes over a bar of the share in `color`: a
/// filesystem's space, a GPU's memory.
pub fn usage_bar<'a, Message: 'a>(
	label: impl text::IntoFragment<'a>, used: u64, total: u64, color: Color,
) -> Element<'a, Message> {
	let share = if total == 0 {
		0.0
	} else {
		used as f32 / total as f32
	};
	column![
		detail(
			label,
			value(format!(
				"{} / {}",
				human_bytes::human_bytes(used as f64),
				human_bytes::human_bytes(total as f64)
			)),
		),
		bar(&[(share, color)], 14.0),
	]
	.spacing(6.0)
	.width(Length::Fill)
	.into()
}

/// A bordered bar `height` px tall inside, filled left to right by `segments`
/// (each a share of the whole and its colour), each closed off by a 2 px edge.
/// Whatever the segments leave over stays white.
pub fn bar<'a, Message: 'a>(segments: &[(f32, Color)], height: f32) -> Element<'a, Message> {
	const STEPS: u16 = 1000;
	let portion = |share: f32| (share.clamp(0.0, 1.0) * f32::from(STEPS)).round() as u16;

	let mut used = 0;
	let mut bar = Row::new().width(Length::Fill).height(Length::Fill);
	for &(share, color) in segments {
		let filled = portion(share).min(STEPS - used);
		if filled == 0 {
			continue;
		}
		used += filled;
		bar = bar.push(
			block(color)
				.width(Length::FillPortion(filled))
				.height(Length::Fill),
		);
		if used < STEPS {
			bar = bar.push(block(COLORS.border).width(2.0).height(Length::Fill));
		}
	}
	if used < STEPS {
		bar = bar.push(space::horizontal().width(Length::FillPortion(STEPS - used)));
	}

	container(bar)
		.padding(2.0)
		.width(Length::Fill)
		.height(height + 4.0)
		.style(|_| container::Style {
			background: Some(COLORS.white.into()),
			border: Border {
				color: COLORS.border,
				width: 2.0,
				radius: 2.0.into(),
			},
			..Default::default()
		})
		.into()
}

/// One filled series of a [`graph`]: its height as a share of the scale, its
/// fill and the width of its outline.
/// Where a [`Layer`]'s line runs, as a share of the graph's height,
/// `0.0..=1.0`.
pub enum Value<'a, S> {
	/// One point per sample in the history, newest at the right edge.
	PerSample(Box<dyn Fn(&S) -> f32 + 'a>),
	/// A level line across the whole graph, whatever the history holds, e.g.
	/// a peak or a limit.
	Constant(f32),
}

/// A layer's colors for one stretch of the history (see [`Layer::with_paint`]).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Paint {
	pub stroke: Color,
	pub fill: Color,
}

pub struct Layer<'a, S> {
	pub value: Value<'a, S>,
	pub fill: Option<Color>,
	pub stroke: Option<Color>,
	/// Colors per sample, in place of `fill` and `stroke`.
	pub paint: Option<Box<dyn Fn(&S) -> Paint + 'a>>,
	/// The level, as a share of the height, where the paint changes when the
	/// line crosses it (see [`Layer::with_paint_boundary`]).
	pub paint_boundary: Option<f32>,
	pub line_dash: Option<LineDash<'a>>,
	pub line_width: f32,
	/// Text drawn small at the left end of the line, above it.
	pub label: Option<String>,
}

impl<'a, S> Layer<'a, S> {
	/// A layer following the history, `value` giving each sample's height.
	pub fn new(value: impl Fn(&S) -> f32 + 'a) -> Self {
		Self::with_value(Value::PerSample(Box::new(value)))
	}

	/// A level line at `share` of the graph's height across its full width.
	pub fn constant(share: f32) -> Self {
		Self::with_value(Value::Constant(share))
	}

	fn with_value(value: Value<'a, S>) -> Self {
		Self {
			value,
			fill: None,
			stroke: Some(COLORS.border),
			paint: None,
			paint_boundary: None,
			line_dash: None,
			line_width: 2.0,
			label: None,
		}
	}

	pub fn with_fill(mut self, color: Color) -> Self {
		self.fill = Some(color);
		self
	}

	pub fn with_stroke(mut self, color: Color) -> Self {
		self.stroke = Some(color);
		self
	}

	pub fn with_line_dash(mut self, dash: LineDash<'a>) -> Self {
		self.line_dash = Some(dash);
		self
	}

	pub fn with_label(mut self, label: impl Into<String>) -> Self {
		self.label = Some(label.into());
		self
	}

	/// Colors each segment by the sample it ends at, line and fill under it,
	/// in place of [`Self::with_fill`] and [`Self::with_stroke`]. Only for
	/// per-sample layers.
	pub fn with_paint(mut self, paint: impl Fn(&S) -> Paint + 'a) -> Self {
		self.paint = Some(Box::new(paint));
		self
	}

	/// Where the paint changes on a segment that crosses `share` of the
	/// height, it changes at the crossing rather than halfway: for paints
	/// that follow the value, such as a colour below and above a limit.
	pub fn with_paint_boundary(mut self, share: f32) -> Self {
		self.paint_boundary = Some(share);
		self
	}

	pub fn with_line_width(mut self, line_width: f32) -> Self {
		self.line_width = line_width;
		self
	}
}

/// The history as filled areas on a fixed 0–100 % scale with quarter
/// gridlines, newest at the right edge. `layers` are drawn back to front, so
/// list cumulative totals first.
pub fn graph<'a, S: 'a, Message: 'a>(
	history: &'a History<S>, layers: Vec<Layer<'a, S>>, gridlines: bool,
) -> Element<'a, Message> {
	container(
		canvas::Canvas::new(Graph {
			history,
			layers,
			gridlines,
		})
		.width(Length::Fill)
		.height(Length::Fill),
	)
	.padding(2.0)
	.width(Length::Fill)
	.height(GRAPH_HEIGHT)
	.style(|_| container::Style {
		background: Some(COLORS.white.into()),
		border: Border {
			color: COLORS.border,
			width: 2.0,
			radius: 3.0.into(),
		},
		..Default::default()
	})
	.into()
}

/// A [`graph`] without its frame or background, filling its parent: for
/// small graphs inside a card of their own.
pub fn sparkline<'a, S: 'a, Message: 'a>(
	history: &'a History<S>, layers: Vec<Layer<'a, S>>,
) -> Element<'a, Message> {
	canvas::Canvas::new(Graph {
		history,
		layers,
		gridlines: false,
	})
	.width(Length::Fill)
	.height(Length::Fill)
	.into()
}

struct Graph<'a, S> {
	history: &'a History<S>,
	layers: Vec<Layer<'a, S>>,
	gridlines: bool,
}

impl<S, Message> canvas::Program<Message> for Graph<'_, S> {
	type State = ();

	fn draw(
		&self, _state: &(), renderer: &Renderer, _theme: &Theme, bounds: Rectangle,
		_cursor: mouse::Cursor,
	) -> Vec<Geometry> {
		let mut frame = Frame::new(renderer, bounds.size());
		let (width, height) = (bounds.width, bounds.height);

		if self.gridlines {
			for quarter in [0.25, 0.5, 0.75] {
				let y = (height * quarter).round();
				frame.stroke(
					&Path::line(Point::new(0.0, y), Point::new(width, y)),
					Stroke::default()
						.with_color(COLORS.separator)
						.with_width(2.0),
				);
			}
		}

		let step = width / (HISTORY_LEN - 1) as f32;
		let start = width - step * self.history.len().saturating_sub(1) as f32;
		let y = |share: f32| height - share.clamp(0.0, 1.0) * height;

		for layer in &self.layers {
			let points: Vec<Point> = match &layer.value {
				Value::PerSample(value) if self.history.len() >= 2 => self
					.history
					.iter()
					.enumerate()
					.map(|(index, sample)| {
						Point::new(start + step * index as f32, y(value(sample)))
					})
					.collect(),
				Value::PerSample(_) => continue,
				Value::Constant(share) => {
					vec![Point::new(0.0, y(*share)), Point::new(width, y(*share))]
				}
			};

			if let (Some(paint), Value::PerSample(_)) = (&layer.paint, &layer.value) {
				let paints: Vec<Paint> = self.history.iter().map(paint).collect();
				let stroke = |color| {
					let mut stroke = Stroke::default()
						.with_color(color)
						.with_width(layer.line_width);
					if let Some(dash) = layer.line_dash {
						stroke.line_dash = dash;
					}
					stroke
				};
				let runs = paint_runs(&points, &paints, layer.paint_boundary.map(y));
				// Fills first, so no run's fill covers its neighbour's line.
				for (paint, points) in &runs {
					if let Some((area, _)) = series(points, height) {
						frame.fill(&area, paint.fill);
					}
				}
				for (paint, points) in &runs {
					if let Some((_, line)) = series(points, height) {
						frame.stroke(&line, stroke(paint.stroke));
					}
				}
			} else if let Some((area, line)) = series(&points, height) {
				if let Some(fill) = layer.fill {
					frame.fill(&area, fill);
				}
				if let Some(stroke) = layer.stroke {
					let mut stroke = Stroke::default()
						.with_color(stroke)
						.with_width(layer.line_width);

					if let Some(dash) = layer.line_dash {
						stroke.line_dash = dash;
					}

					frame.stroke(&line, stroke);
				}
			}

			if let (Some(label), Some(first)) = (&layer.label, points.first()) {
				// Above the line, or below it where there is no room above.
				let above = first.y >= LABEL_SIZE + 4.0;
				frame.fill_text(canvas::Text {
					content: label.clone(),
					position: Point::new(
						first.x + 4.0,
						if above { first.y - 2.0 } else { first.y + 2.0 },
					),
					color: COLORS.text,
					size: LABEL_SIZE.into(),
					font: MONO,
					align_y: if above {
						alignment::Vertical::Bottom
					} else {
						alignment::Vertical::Top
					},
					..canvas::Text::default()
				});
			}
		}

		vec![frame.into_geometry()]
	}
}

/// Splits the line into runs of one paint each. Every sample owns the half
/// step on either side of its point, so where two neighbours' paints differ
/// the run changes halfway between them; or, with a `boundary_y`, where the
/// segment crosses that height, if it does. Neighbouring runs share the
/// split point, so line and fill stay continuous.
fn paint_runs(
	points: &[Point], paints: &[Paint], boundary_y: Option<f32>,
) -> Vec<(Paint, Vec<Point>)> {
	let (Some(&first), Some(&first_paint)) = (points.first(), paints.first()) else {
		return Vec::new();
	};
	let mut runs = vec![(first_paint, vec![first])];
	for (pair, paint_pair) in points.windows(2).zip(paints.windows(2)) {
		let (a, b) = (pair[0], pair[1]);
		let Some((paint, run)) = runs.last_mut() else {
			break;
		};
		if paint_pair[1] == *paint {
			run.push(b);
			continue;
		}
		let split = boundary_y
			.and_then(|y| crossing(a, b, y))
			.unwrap_or_else(|| Point::new((a.x + b.x) / 2.0, (a.y + b.y) / 2.0));
		run.push(split);
		runs.push((paint_pair[1], vec![split, b]));
	}
	runs
}

/// Where the segment from `a` to `b` crosses height `y`, strictly between
/// its ends.
fn crossing(a: Point, b: Point, y: f32) -> Option<Point> {
	if (a.y - y) * (b.y - y) >= 0.0 {
		return None;
	}
	let t = (y - a.y) / (b.y - a.y);
	Some(Point::new(a.x + t * (b.x - a.x), y))
}

/// The filled area under `points` and the line along them.
fn series(points: &[Point], baseline: f32) -> Option<(Path, Path)> {
	let (first, rest) = points.split_first()?;
	let last = points.last()?;
	let line = Path::new(|path| {
		path.move_to(*first);
		for point in rest {
			path.line_to(*point);
		}
	});
	let area = Path::new(|path| {
		path.move_to(Point::new(first.x, baseline));
		for point in points {
			path.line_to(*point);
		}
		path.line_to(Point::new(last.x, baseline));
		path.close();
	});
	Some((area, line))
}

#[cfg(test)]
mod tests {
	use iced::{Color, Point};

	use super::{Paint, paint_runs};

	const BLUE: Paint = Paint {
		stroke: Color::from_rgb(0.0, 0.0, 1.0),
		fill: Color::from_rgb(0.0, 0.0, 1.0),
	};
	const GREEN: Paint = Paint {
		stroke: Color::from_rgb(0.0, 1.0, 0.0),
		fill: Color::from_rgb(0.0, 1.0, 0.0),
	};

	#[test]
	fn splits_paint_halfway() {
		let points = [
			Point::new(0.0, 10.0),
			Point::new(10.0, 10.0),
			Point::new(20.0, 0.0),
		];
		let runs = paint_runs(&points, &[BLUE, BLUE, GREEN], None);
		assert_eq!(runs.len(), 2);
		assert_eq!(
			runs[0],
			(BLUE, vec![points[0], points[1], Point::new(15.0, 5.0)])
		);
		assert_eq!(runs[1], (GREEN, vec![Point::new(15.0, 5.0), points[2]]));
	}

	#[test]
	fn splits_paint_at_the_boundary() {
		// Rising through y = 8 a fifth of the way along.
		let points = [Point::new(0.0, 10.0), Point::new(10.0, 0.0)];
		let runs = paint_runs(&points, &[BLUE, GREEN], Some(8.0));
		assert_eq!(runs[0].1.last(), Some(&Point::new(2.0, 8.0)));
		// A segment that does not cross it splits halfway.
		let runs = paint_runs(&points, &[BLUE, GREEN], Some(20.0));
		assert_eq!(runs[0].1.last(), Some(&Point::new(5.0, 5.0)));
	}
}
