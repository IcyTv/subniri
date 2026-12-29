//! Horizontal scrolling for content that lays itself out shifted (see
//! [`shift_x`](super::shift_x)), such as a table whose rows scroll inside a
//! vertical list: the offset lives in the application, this widget only
//! changes it, by wheel or by its scrollbar.
use std::time::{Duration, Instant};

use iced::{
	Animation, Element, Event, Length, Point, Rectangle, Size, Vector,
	advanced::{
		Layout, Shell, Widget, layout, mouse, overlay, renderer,
		widget::{self, Tree, tree},
	},
	keyboard, touch, window,
};

use super::{
	neo_scrollable::TOUCH_SLOP,
	neo_surface::{self, NeoSurfaceStyle},
};
use crate::style::COLORS;

const TRACK_HEIGHT: f32 = 6.0;
const HANDLE_HEIGHT: f32 = TRACK_HEIGHT + 8.0;
const HANDLE_SHADOW: f32 = 4.0;
const MIN_HANDLE_WIDTH: f32 = 28.0;
/// Space between the content and the scrollbar.
const SPACING: f32 = 4.0;
/// Room the scrollbar takes below the content, when shown.
const BAR_HEIGHT: f32 = SPACING + HANDLE_HEIGHT + HANDLE_SHADOW;

/// `content`, `content_width` wide, scrolled to `offset`. Horizontal wheel
/// movement (or the vertical one with Shift held) and the scrollbar, shown
/// below the content when it overflows, call `on_scroll` with a new offset.
pub fn neo_horizontal_scroll<'a, Message: 'a>(
	content_width: f32, offset: f32, on_scroll: impl Fn(f32) -> Message + 'a,
	content: impl Into<Element<'a, Message>>,
) -> NeoHorizontalScroll<'a, Message> {
	NeoHorizontalScroll {
		content_width,
		offset,
		inset_right: 0.0,
		on_scroll: Box::new(on_scroll),
		content: content.into(),
	}
}

pub struct NeoHorizontalScroll<'a, Message> {
	content_width: f32,
	offset: f32,
	inset_right: f32,
	on_scroll: Box<dyn Fn(f32) -> Message + 'a>,
	content: Element<'a, Message>,
}

impl<Message> NeoHorizontalScroll<'_, Message> {
	/// Space at the right that isn't part of the scrolled view, such as a
	/// vertical scrollbar's gutter. The horizontal scrollbar stops short of it.
	pub fn inset_right(mut self, inset: f32) -> Self {
		self.inset_right = inset;
		self
	}

	fn viewport_width(&self, bounds: Rectangle) -> f32 {
		(bounds.width - self.inset_right).max(0.0)
	}

	fn max_offset(&self, bounds: Rectangle) -> f32 {
		(self.content_width - self.viewport_width(bounds)).max(0.0)
	}

	/// The track and handle, if the content overflows.
	fn geometry(&self, bounds: Rectangle) -> Option<(Rectangle, Rectangle)> {
		let max_offset = self.max_offset(bounds);
		if max_offset <= 0.0 {
			return None;
		}
		let viewport = self.viewport_width(bounds);
		let top = bounds.y + bounds.height - BAR_HEIGHT + SPACING;
		let track = Rectangle {
			x: bounds.x,
			y: top + (HANDLE_HEIGHT - TRACK_HEIGHT) / 2.0,
			width: viewport,
			height: TRACK_HEIGHT,
		};
		let handle_width = (viewport * viewport / self.content_width)
			.max(MIN_HANDLE_WIDTH)
			.min(viewport);
		let ratio = (self.offset / max_offset).clamp(0.0, 1.0);
		let handle = Rectangle {
			x: bounds.x + (viewport - handle_width) * ratio,
			y: top,
			width: handle_width,
			height: HANDLE_HEIGHT,
		};
		Some((track, handle))
	}

	/// The offset for a swiping finger now at `position`.
	fn swipe_offset(&self, bounds: Rectangle, touch: TouchSwipe, position: Point) -> f32 {
		(touch.start_offset + touch.origin.x - position.x).clamp(0.0, self.max_offset(bounds))
	}

	/// The offset putting the handle's left edge at `x`.
	fn offset_at(&self, bounds: Rectangle, handle: Rectangle, x: f32) -> f32 {
		let travel = self.viewport_width(bounds) - handle.width;
		if travel <= 0.0 {
			return 0.0;
		}
		((x - bounds.x) / travel).clamp(0.0, 1.0) * self.max_offset(bounds)
	}
}

struct State {
	modifiers: keyboard::Modifiers,
	/// While dragging the handle: where on it it was grabbed.
	grabbed_at: Option<f32>,
	/// The handle sinks into its shadow while held, like a neo button.
	pressed: Animation<bool>,
	/// A finger that went down on the content, possibly swiping it sideways.
	touch: Option<TouchSwipe>,
}

#[derive(Debug, Clone, Copy)]
struct TouchSwipe {
	finger: touch::Finger,
	origin: Point,
	/// The offset when the finger went down. The offset follows the finger
	/// from there, as `self.offset` lags until the view is rebuilt.
	start_offset: f32,
	/// Whether the touch has moved past [`TOUCH_SLOP`] and now scrolls.
	dragging: bool,
}

impl Default for State {
	fn default() -> Self {
		Self {
			modifiers: keyboard::Modifiers::default(),
			grabbed_at: None,
			pressed: Animation::new(false)
				.delay(Duration::ZERO)
				.duration(Duration::from_millis(50)),
			touch: None,
		}
	}
}

impl State {
	/// Starts dragging the handle from `grabbed_at`, or with `None`, stops.
	fn grab<Message>(&mut self, grabbed_at: Option<f32>, shell: &mut Shell<'_, Message>) {
		self.grabbed_at = grabbed_at;
		self.pressed = self
			.pressed
			.clone()
			.go(grabbed_at.is_some(), Instant::now());
		// The animation's frames: the first now, the rest on redraws.
		shell.request_redraw();
	}
}

impl<Message> Widget<Message, iced::Theme, iced::Renderer> for NeoHorizontalScroll<'_, Message> {
	fn tag(&self) -> tree::Tag {
		tree::Tag::of::<State>()
	}

	fn state(&self) -> tree::State {
		tree::State::new(State::default())
	}

	fn size(&self) -> Size<Length> {
		Size::new(Length::Fill, Length::Fill)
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
		let size = limits.resolve(Length::Fill, Length::Fill, Size::ZERO);
		let overflows = self.content_width > size.width - self.inset_right;
		let bar = if overflows { BAR_HEIGHT } else { 0.0 };
		let child_limits = layout::Limits::new(
			Size::ZERO,
			Size::new(size.width, (size.height - bar).max(0.0)),
		);
		let child = self
			.content
			.as_widget_mut()
			.layout(child_tree, renderer, &child_limits);
		layout::Node::with_children(size, vec![child])
	}

	fn update(
		&mut self, tree: &mut Tree, event: &Event, layout: Layout<'_>, cursor: mouse::Cursor,
		renderer: &iced::Renderer, shell: &mut Shell<'_, Message>, viewport: &Rectangle,
	) {
		let bounds = layout.bounds();
		let geometry = self.geometry(bounds);
		let state = tree.state.downcast_mut::<State>();

		match event {
			Event::Keyboard(keyboard::Event::ModifiersChanged(modifiers)) => {
				state.modifiers = *modifiers;
			}
			// Before the content, which may scroll vertically and would take
			// the event.
			Event::Mouse(mouse::Event::WheelScrolled { delta }) if cursor.is_over(bounds) => {
				let (x, y) = match *delta {
					mouse::ScrollDelta::Lines { x, y } => (x * 60.0, y * 60.0),
					mouse::ScrollDelta::Pixels { x, y } => (x, y),
				};
				let horizontal = if x != 0.0 {
					x
				} else if state.modifiers.shift() {
					y
				} else {
					0.0
				};
				if horizontal != 0.0 && geometry.is_some() {
					let offset = self.offset.clamp(0.0, self.max_offset(bounds));
					let offset = (offset - horizontal).clamp(0.0, self.max_offset(bounds));
					shell.publish((self.on_scroll)(offset));
					shell.capture_event();
					return;
				}
			}
			Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left))
			| Event::Touch(touch::Event::FingerPressed { .. }) => {
				if let Some((track, handle)) = geometry
					&& let Some(position) = cursor.position()
				{
					if handle.contains(position) {
						state.grab(Some(position.x - handle.x), shell);
						shell.capture_event();
						return;
					}
					let bar = Rectangle {
						y: handle.y,
						height: HANDLE_HEIGHT,
						..track
					};
					if bar.contains(position) {
						// Jump so the handle is centered on the click, and
						// keep dragging from there.
						let grab = handle.width / 2.0;
						state.grab(Some(grab), shell);
						shell.publish((self.on_scroll)(self.offset_at(
							bounds,
							handle,
							position.x - grab,
						)));
						shell.capture_event();
						return;
					}
				}
			}
			Event::Mouse(mouse::Event::CursorMoved { position })
			| Event::Touch(touch::Event::FingerMoved { position, .. })
				if state.grabbed_at.is_some() =>
			{
				if let (Some(grab), Some((_, handle))) = (state.grabbed_at, geometry) {
					shell.publish((self.on_scroll)(self.offset_at(
						bounds,
						handle,
						position.x - grab,
					)));
					shell.capture_event();
					return;
				}
			}
			Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left))
			| Event::Touch(touch::Event::FingerLifted { .. } | touch::Event::FingerLost { .. })
				if state.grabbed_at.is_some() =>
			{
				state.grab(None, shell);
				shell.capture_event();
				return;
			}
			Event::Touch(touch::Event::FingerMoved { id, .. })
				if state
					.touch
					.is_some_and(|touch| touch.finger == *id && touch.dragging) =>
			{
				if let (Some(touch), Some(position)) = (state.touch, cursor.position()) {
					shell.publish((self.on_scroll)(self.swipe_offset(bounds, touch, position)));
				}
				shell.capture_event();
				return;
			}
			Event::Touch(
				touch::Event::FingerLifted { id, .. } | touch::Event::FingerLost { id, .. },
			) if state.touch.is_some_and(|touch| touch.finger == *id) => {
				// The content already got a `FingerLost` when the swipe started.
				if state.touch.take().is_some_and(|touch| touch.dragging) {
					shell.capture_event();
					return;
				}
			}
			Event::Window(window::Event::Unfocused) if state.grabbed_at.is_some() => {
				state.grab(None, shell);
			}
			Event::Window(window::Event::RedrawRequested(now))
				if state.pressed.is_animating(*now) =>
			{
				shell.request_redraw();
			}
			_ => {}
		}

		if let (Some(child), Some(node)) = (tree.children.first_mut(), layout.children().next()) {
			self.content
				.as_widget_mut()
				.update(child, event, node, cursor, renderer, shell, viewport);
		}

		// After the content, so taps reach it and a vertical scrollable in it
		// that claims the gesture wins.
		if let Event::Touch(touch_event) = event {
			let state = tree.state.downcast_mut::<State>();

			match *touch_event {
				touch::Event::FingerPressed { id, .. }
					if geometry.is_some() && cursor.is_over(bounds) =>
				{
					state.touch = cursor.position().map(|origin| TouchSwipe {
						finger: id,
						origin,
						start_offset: self.offset.clamp(0.0, self.max_offset(bounds)),
						dragging: false,
					});
				}
				touch::Event::FingerMoved { id, position } => {
					if let Some(touch) = state.touch.filter(|t| t.finger == id && !t.dragging) {
						if shell.is_event_captured() {
							state.touch = None;
						} else if let Some(cursor_position) = cursor.position()
							&& (cursor_position.x - touch.origin.x).abs() > TOUCH_SLOP
						{
							state.touch = Some(TouchSwipe {
								dragging: true,
								..touch
							});
							shell.publish((self.on_scroll)(self.swipe_offset(
								bounds,
								touch,
								cursor_position,
							)));

							// The touch is a swipe now, not a press on the content.
							if let (Some(child), Some(node)) =
								(tree.children.first_mut(), layout.children().next())
							{
								self.content.as_widget_mut().update(
									child,
									&Event::Touch(touch::Event::FingerLost { id, position }),
									node,
									cursor,
									renderer,
									shell,
									viewport,
								);
							}
							shell.capture_event();
						}
					}
				}
				_ => {}
			}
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
		let Some((track, handle)) = self.geometry(layout.bounds()) else {
			return;
		};
		// Like the neo vertical scrollbar.
		neo_surface::draw(
			renderer,
			track,
			NeoSurfaceStyle {
				background: COLORS.white,
				border: COLORS.black,
				radius: 2.0,
				border_width: 0.0,
				shadow_width: 0.0,
			},
			0.0,
			|_| {},
		);
		let pressed = tree.state.downcast_ref::<State>().pressed.interpolate(
			0.0,
			HANDLE_SHADOW,
			Instant::now(),
		);
		neo_surface::draw(
			renderer,
			handle,
			NeoSurfaceStyle {
				background: COLORS.decorative.yellow,
				border: COLORS.black,
				radius: 2.0,
				border_width: 2.0,
				shadow_width: HANDLE_SHADOW,
			},
			pressed,
			|_| {},
		);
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
		let state = tree.state.downcast_ref::<State>();
		if state.grabbed_at.is_some() {
			return mouse::Interaction::Grabbing;
		}
		if let Some((_, handle)) = self.geometry(layout.bounds())
			&& cursor.is_over(handle)
		{
			return mouse::Interaction::Grab;
		}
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

impl<'a, Message: 'a> From<NeoHorizontalScroll<'a, Message>> for Element<'a, Message> {
	fn from(scroll: NeoHorizontalScroll<'a, Message>) -> Self {
		Element::new(scroll)
	}
}
