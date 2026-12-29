//! A filled line graph of recent samples, like the design's usage sparklines.

use iced::{
	Border, Color, Element, Length, Point, Rectangle, Renderer, Theme, mouse,
	widget::{
		canvas::{self, Frame, Geometry, Path, Stroke},
		container,
	},
};
use neo_widgets::style::COLORS;

use super::details::HISTORY_LEN;

const HEIGHT: f32 = 64.0;
const BORDER: f32 = 2.0;

/// `samples`, oldest first, filled with `fill` and drawn from the right edge,
/// so a fresh selection grows in from the right. The scale fits the peak with
/// some headroom, but never goes below `floor`, so idle noise stays flat.
pub fn graph<'a, Message: 'a>(samples: &'a [f32], floor: f32, fill: Color) -> Element<'a, Message> {
	container(
		canvas::Canvas::new(Graph {
			samples,
			floor,
			fill,
		})
		.width(Length::Fill)
		.height(Length::Fill),
	)
	.padding(BORDER)
	.width(Length::Fill)
	.height(HEIGHT)
	.style(|_| container::Style {
		background: Some(COLORS.white.into()),
		border: Border {
			color: COLORS.border,
			width: BORDER,
			radius: 3.0.into(),
		},
		..Default::default()
	})
	.into()
}

struct Graph<'a> {
	samples: &'a [f32],
	floor: f32,
	fill: Color,
}

impl<Message> canvas::Program<Message> for Graph<'_> {
	type State = ();

	fn draw(
		&self, _state: &(), renderer: &Renderer, _theme: &Theme, bounds: Rectangle,
		_cursor: mouse::Cursor,
	) -> Vec<Geometry> {
		let mut frame = Frame::new(renderer, bounds.size());
		if let [.., _, _] = self.samples {
			let peak = self.samples.iter().copied().fold(self.floor, f32::max);
			let scale = (bounds.height - 2.0) / (peak * 1.25);
			let step = bounds.width / (HISTORY_LEN - 1) as f32;
			let start = bounds.width - step * (self.samples.len() - 1) as f32;
			let points = self.samples.iter().enumerate().map(|(index, &value)| {
				Point::new(
					start + step * index as f32,
					bounds.height - value.max(0.0) * scale,
				)
			});

			let line = Path::new(|path| {
				for (index, point) in points.clone().enumerate() {
					if index == 0 {
						path.move_to(point);
					} else {
						path.line_to(point);
					}
				}
			});
			let area = Path::new(|path| {
				path.move_to(Point::new(start, bounds.height));
				for point in points {
					path.line_to(point);
				}
				path.line_to(Point::new(bounds.width, bounds.height));
				path.close();
			});
			frame.fill(&area, self.fill);
			frame.stroke(
				&line,
				Stroke::default().with_color(COLORS.border).with_width(2.0),
			);
		}
		vec![frame.into_geometry()]
	}
}
