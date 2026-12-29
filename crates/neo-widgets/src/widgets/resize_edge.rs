//! An invisible layer the size of a column whose right edge can be dragged
//! to resize it. Stack it over the column's header (it ignores the cursor
//! elsewhere, so what's below stays clickable).
use iced::{
	Element, Event, Length, Rectangle, Size,
	advanced::{
		Layout, Shell, Widget, layout, mouse, renderer,
		widget::{Tree, tree},
	},
	touch,
};

/// How far either side of the right edge a press starts a resize.
const GRAB: f32 = 4.0;

/// A `width`-wide area whose right edge, when dragged, calls `on_resize`
/// with the width the column would have: its width when the drag started,
/// plus how far the cursor has moved since. (Not the distance from its left
/// edge to the cursor: if resizing moves that edge, as when a column to the
/// left fills the space the others leave, that would feed back into itself.)
pub fn resize_edge<'a, Message: 'a>(
	width: impl Into<Length>, on_resize: impl Fn(f32) -> Message + 'a,
) -> Element<'a, Message> {
	Element::new(ResizeEdge {
		width: width.into(),
		on_resize: Box::new(on_resize),
	})
}

struct ResizeEdge<'a, Message> {
	width: Length,
	on_resize: Box<dyn Fn(f32) -> Message + 'a>,
}

#[derive(Default)]
struct State {
	/// While dragging: where the cursor and the right edge started.
	drag: Option<Drag>,
}

#[derive(Clone, Copy)]
struct Drag {
	cursor_x: f32,
	width: f32,
}

impl<Message> ResizeEdge<'_, Message> {
	fn grab_area(bounds: Rectangle) -> Rectangle {
		Rectangle {
			x: bounds.x + bounds.width - GRAB,
			width: 2.0 * GRAB,
			..bounds
		}
	}
}

impl<Message> Widget<Message, iced::Theme, iced::Renderer> for ResizeEdge<'_, Message> {
	fn tag(&self) -> tree::Tag {
		tree::Tag::of::<State>()
	}

	fn state(&self) -> tree::State {
		tree::State::new(State::default())
	}

	fn size(&self) -> Size<Length> {
		Size::new(self.width, Length::Fill)
	}

	fn layout(
		&mut self, _tree: &mut Tree, _renderer: &iced::Renderer, limits: &layout::Limits,
	) -> layout::Node {
		layout::Node::new(limits.resolve(self.width, Length::Fill, Size::ZERO))
	}

	fn update(
		&mut self, tree: &mut Tree, event: &Event, layout: Layout<'_>, cursor: mouse::Cursor,
		_renderer: &iced::Renderer, shell: &mut Shell<'_, Message>, _viewport: &Rectangle,
	) {
		let state = tree.state.downcast_mut::<State>();
		let bounds = layout.bounds();
		match event {
			Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left))
			| Event::Touch(touch::Event::FingerPressed { .. }) => {
				// Any other press ends a drag whose release we never saw.
				state.drag = cursor
					.position_over(Self::grab_area(bounds))
					.map(|position| Drag {
						cursor_x: position.x,
						width: bounds.width,
					});
				if state.drag.is_some() {
					shell.capture_event();
				}
			}
			// The event's position, not `cursor`: a drag goes on outside the
			// header, where containers may hide the cursor from us.
			Event::Mouse(mouse::Event::CursorMoved { position })
			| Event::Touch(touch::Event::FingerMoved { position, .. }) => {
				if let Some(drag) = state.drag {
					let width = drag.width + position.x - drag.cursor_x;
					shell.publish((self.on_resize)(width.max(0.0)));
					shell.capture_event();
				}
			}
			Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left))
			| Event::Touch(touch::Event::FingerLifted { .. } | touch::Event::FingerLost { .. })
				if state.drag.is_some() =>
			{
				state.drag = None;
				shell.capture_event();
			}
			Event::Window(iced::window::Event::Unfocused) => state.drag = None,
			_ => {}
		}
	}

	fn draw(
		&self, _tree: &Tree, _renderer: &mut iced::Renderer, _theme: &iced::Theme,
		_style: &renderer::Style, _layout: Layout<'_>, _cursor: mouse::Cursor,
		_viewport: &Rectangle,
	) {
	}

	fn mouse_interaction(
		&self, tree: &Tree, layout: Layout<'_>, cursor: mouse::Cursor, _viewport: &Rectangle,
		_renderer: &iced::Renderer,
	) -> mouse::Interaction {
		if tree.state.downcast_ref::<State>().drag.is_some()
			|| cursor.is_over(Self::grab_area(layout.bounds()))
		{
			mouse::Interaction::ResizingHorizontally
		} else {
			mouse::Interaction::None
		}
	}
}
