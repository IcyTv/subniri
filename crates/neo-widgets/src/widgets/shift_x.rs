//! Lays out content at least a given width and shows the part of it starting
//! at a horizontal offset, so rows wider than their space can be scrolled in
//! step (each row shifted by the same offset) without each being a
//! scrollable.
use iced::{
	Element, Event, Length, Point, Rectangle, Size, Vector,
	advanced::{
		Layout, Shell, Widget, layout, mouse, overlay, renderer,
		widget::{self, Tree},
	},
};

/// `content`, laid out as wide as the space it gets but at least
/// `min_width`, and moved left by `offset` (clamped to what overflows).
/// What falls outside is clipped and can't be clicked.
pub fn shift_x<'a, Message: 'a>(
	min_width: f32, offset: f32, content: impl Into<Element<'a, Message>>,
) -> Element<'a, Message> {
	Element::new(ShiftX {
		min_width,
		offset,
		content: content.into(),
	})
}

struct ShiftX<'a, Message> {
	min_width: f32,
	offset: f32,
	content: Element<'a, Message>,
}

impl<Message> Widget<Message, iced::Theme, iced::Renderer> for ShiftX<'_, Message> {
	fn size(&self) -> Size<Length> {
		Size::new(Length::Fill, self.content.as_widget().size().height)
	}

	fn diff(&mut self, tree: &mut Tree) {
		tree.diff_children(std::slice::from_mut(&mut self.content));
	}

	fn layout(
		&mut self, tree: &mut Tree, renderer: &iced::Renderer, limits: &layout::Limits,
	) -> layout::Node {
		let Some(child_tree) = tree.children.first_mut() else {
			return layout::Node::new(Size::ZERO);
		};
		let available = limits.max().width;
		let width = available.max(self.min_width);
		let child_limits = layout::Limits::new(
			Size::new(width, limits.min().height),
			Size::new(width, limits.max().height),
		);
		let offset = self.offset.clamp(0.0, width - available);
		let child = self
			.content
			.as_widget_mut()
			.layout(child_tree, renderer, &child_limits)
			.move_to(Point::new(-offset, 0.0));
		let height = child.size().height;
		layout::Node::with_children(Size::new(available, height), vec![child])
	}

	fn update(
		&mut self, tree: &mut Tree, event: &Event, layout: Layout<'_>, cursor: mouse::Cursor,
		renderer: &iced::Renderer, shell: &mut Shell<'_, Message>, viewport: &Rectangle,
	) {
		// The parts scrolled out of view mustn't react to the cursor.
		let cursor = if cursor.is_over(layout.bounds()) {
			cursor
		} else {
			cursor.levitate()
		};
		if let (Some(child), Some(node)) = (tree.children.first_mut(), layout.children().next()) {
			self.content
				.as_widget_mut()
				.update(child, event, node, cursor, renderer, shell, viewport);
		}
	}

	fn draw(
		&self, tree: &Tree, renderer: &mut iced::Renderer, theme: &iced::Theme,
		style: &renderer::Style, layout: Layout<'_>, cursor: mouse::Cursor, viewport: &Rectangle,
	) {
		let Some(clip) = layout.bounds().intersection(viewport) else {
			return;
		};
		if let (Some(child), Some(node)) = (tree.children.first(), layout.children().next()) {
			use iced::advanced::Renderer as _;
			renderer.with_layer(clip, |renderer| {
				self.content
					.as_widget()
					.draw(child, renderer, theme, style, node, cursor, &clip);
			});
		}
	}

	fn operate(
		&mut self, tree: &mut Tree, layout: Layout<'_>, renderer: &iced::Renderer,
		operation: &mut dyn widget::Operation,
	) {
		if let (Some(child), Some(node)) = (tree.children.first_mut(), layout.children().next()) {
			self.content
				.as_widget_mut()
				.operate(child, node, renderer, operation);
		}
	}

	fn mouse_interaction(
		&self, tree: &Tree, layout: Layout<'_>, cursor: mouse::Cursor, viewport: &Rectangle,
		renderer: &iced::Renderer,
	) -> mouse::Interaction {
		let (Some(child), Some(node)) = (tree.children.first(), layout.children().next()) else {
			return mouse::Interaction::None;
		};
		let interaction = self
			.content
			.as_widget()
			.mouse_interaction(child, node, cursor, viewport, renderer);
		// Dragging a resize edge keeps its cursor even outside the row.
		if cursor.is_over(layout.bounds())
			|| interaction == mouse::Interaction::ResizingHorizontally
		{
			interaction
		} else {
			mouse::Interaction::None
		}
	}

	fn overlay<'a>(
		&'a mut self, tree: &'a mut Tree, layout: Layout<'a>, renderer: &iced::Renderer,
		viewport: &Rectangle, offset: Vector,
	) -> Vec<overlay::Element<'a, Message, iced::Theme, iced::Renderer>> {
		if let (Some(child), Some(node)) = (tree.children.first_mut(), layout.children().next()) {
			self.content
				.as_widget_mut()
				.overlay(child, node, renderer, viewport, offset)
		} else {
			Vec::new()
		}
	}
}
