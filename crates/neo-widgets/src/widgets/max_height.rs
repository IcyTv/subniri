//! Caps the height of its content, which iced's `Container` can't do: a
//! shrinking scrollable inside grows with its content up to the cap, then
//! scrolls.
use iced::{
	Element, Event, Length, Pixels, Rectangle, Size, Vector,
	advanced::{
		Layout, Shell, Widget, layout, mouse, overlay, renderer,
		widget::{self, Tree},
	},
};

pub fn max_height<'a, Message: 'a>(
	max_height: impl Into<Pixels>, content: impl Into<Element<'a, Message>>,
) -> Element<'a, Message> {
	Element::new(MaxHeight {
		max_height: max_height.into().0,
		content: content.into(),
	})
}

struct MaxHeight<'a, Message> {
	max_height: f32,
	content: Element<'a, Message>,
}

impl<Message> Widget<Message, iced::Theme, iced::Renderer> for MaxHeight<'_, Message> {
	fn size(&self) -> Size<Length> {
		self.content.as_widget().size()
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
		let (min, max) = (limits.min(), limits.max());
		let limits = layout::Limits::with_compression(
			Size::new(min.width, min.height.min(self.max_height)),
			Size::new(max.width, max.height.min(self.max_height)),
			limits.compression(),
		);
		let child = self
			.content
			.as_widget_mut()
			.layout(child_tree, renderer, &limits);
		layout::Node::with_children(child.size(), vec![child])
	}

	fn update(
		&mut self, tree: &mut Tree, event: &Event, layout: Layout<'_>, cursor: mouse::Cursor,
		renderer: &iced::Renderer, shell: &mut Shell<'_, Message>, viewport: &Rectangle,
	) {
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
		if let (Some(child), Some(node)) = (tree.children.first(), layout.children().next()) {
			self.content
				.as_widget()
				.draw(child, renderer, theme, style, node, cursor, viewport);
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
		if let (Some(child), Some(node)) = (tree.children.first(), layout.children().next()) {
			self.content
				.as_widget()
				.mouse_interaction(child, node, cursor, viewport, renderer)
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
