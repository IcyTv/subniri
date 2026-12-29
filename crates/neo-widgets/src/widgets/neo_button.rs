use std::{
	rc::Rc,
	time::{Duration, Instant},
};

use iced::{
	Animation, Color, Element, Event, Length, Padding, Point, Rectangle,
	advanced::{
		Layout, Widget, layout, mouse, renderer,
		widget::{self, Tree, operation::Focusable, tree},
	},
	keyboard, touch,
	widget::Id,
	window,
};

use crate::{
	style::{COLORS, Colors},
	widgets::NeoSurfaceStyle,
};

use super::neo_surface::{self, NeoContentSurfaceStyle};

#[derive(Debug, Clone, Copy)]
pub struct NeoButtonStyle {
	pub surface: NeoContentSurfaceStyle,
	pub hovered: NeoSurfaceStyle,
	pub focused: NeoContentSurfaceStyle,
	pub disabled_background: Color,
}

impl NeoButtonStyle {
	#[must_use]
	pub fn with_colors(colors: Colors) -> Self {
		let surface = NeoContentSurfaceStyle::with_colors(colors);

		Self {
			surface,
			hovered: surface.surface,
			focused: NeoContentSurfaceStyle {
				surface: NeoSurfaceStyle {
					background: colors.surface,
					border_width: 3.0,
					..surface.surface
				},
				..surface
			},
			disabled_background: colors.disabled_background,
		}
	}
}

impl Default for NeoButtonStyle {
	fn default() -> Self {
		let surface = NeoContentSurfaceStyle::default();
		Self {
			surface,
			hovered: surface.surface,
			focused: NeoContentSurfaceStyle {
				surface: NeoSurfaceStyle {
					background: COLORS.decorative.pink,
					border_width: 3.0,
					..Default::default()
				},
				..Default::default()
			},
			disabled_background: COLORS.disabled_background,
		}
	}
}

pub fn neo_button<'a, Message, Theme, Renderer>(
	content: impl Into<Element<'a, Message, Theme, Renderer>>,
) -> NeoButton<'a, Message, Theme, Renderer> {
	NeoButton::new(content)
}

#[must_use]
pub struct NeoButton<'a, Message, Theme = iced::Theme, Renderer = iced::Renderer> {
	content: Element<'a, Message, Theme, Renderer>,
	on_press: Option<OnPress<'a, Message>>,
	on_press_started: Option<OnPress<'a, Message>>,
	on_context_menu: Option<OnPress<'a, Message>>,
	style: NeoButtonStyle,
	width: Length,
	height: Length,
	enabled: bool,
	focusable: bool,
	focus_on_click: bool,
	focus_marker: Option<Color>,
	id: Id,
}

enum OnPress<'a, Message> {
	Message(Message),
	WithBounds(Rc<dyn Fn(Rectangle) -> Message + 'a>),
	WithMousePosition(Rc<dyn Fn(Point) -> Message + 'a>),
}

impl<Message: Clone> Clone for OnPress<'_, Message> {
	fn clone(&self) -> Self {
		match self {
			Self::Message(message) => Self::Message(message.clone()),
			Self::WithBounds(callback) => Self::WithBounds(callback.clone()),
			Self::WithMousePosition(callback) => Self::WithMousePosition(callback.clone()),
		}
	}
}

impl<'a, Message, Theme, Renderer> NeoButton<'a, Message, Theme, Renderer> {
	pub fn new(content: impl Into<Element<'a, Message, Theme, Renderer>>) -> Self {
		Self {
			content: content.into(),
			on_press: None,
			on_press_started: None,
			on_context_menu: None,
			style: NeoButtonStyle::default(),
			width: Length::Shrink,
			height: Length::Shrink,
			enabled: true,
			focusable: false,
			focus_on_click: true,
			focus_marker: None,
			id: Id::unique(),
		}
	}

	/// Reset the style to this palette before applying other style customizations.
	pub fn with_colors(mut self, colors: Colors) -> Self {
		self.style = NeoButtonStyle::with_colors(colors);
		self
	}

	pub fn enabled(mut self, enabled: bool) -> Self {
		self.enabled = enabled;
		self
	}

	pub fn on_press(mut self, message: Message) -> Self {
		self.on_press = Some(OnPress::Message(message));
		self
	}

	pub fn on_press_with_bounds<F>(mut self, callback: F) -> Self
	where
		F: Fn(Rectangle) -> Message + 'a,
	{
		self.on_press = Some(OnPress::WithBounds(Rc::new(callback)));
		self
	}

	pub fn on_press_with_mouse_position<F>(mut self, callback: F) -> Self
	where
		F: Fn(Point) -> Message + 'a,
	{
		self.on_press = Some(OnPress::WithMousePosition(Rc::new(callback)));
		self
	}

	pub fn on_press_started_with_bounds<F>(mut self, callback: F) -> Self
	where
		F: Fn(Rectangle) -> Message + 'a,
	{
		self.on_press_started = Some(OnPress::WithBounds(Rc::new(callback)));
		self
	}

	pub fn on_press_started_with_mouse_position<F>(mut self, callback: F) -> Self
	where
		F: Fn(Point) -> Message + 'a,
	{
		self.on_press_started = Some(OnPress::WithMousePosition(Rc::new(callback)));
		self
	}

	pub fn on_context_menu(mut self, message: Message) -> Self {
		self.on_context_menu = Some(OnPress::Message(message));
		self
	}

	pub fn on_context_menu_with_bounds<F>(mut self, callback: F) -> Self
	where
		F: Fn(Rectangle) -> Message + 'a,
	{
		self.on_context_menu = Some(OnPress::WithBounds(Rc::new(callback)));
		self
	}

	pub fn on_context_menu_with_mouse_position<F>(mut self, callback: F) -> Self
	where
		F: Fn(Point) -> Message + 'a,
	{
		self.on_context_menu = Some(OnPress::WithMousePosition(Rc::new(callback)));
		self
	}

	pub fn style(mut self, style: NeoButtonStyle) -> Self {
		self.style = style;
		self
	}

	pub fn width(mut self, width: impl Into<Length>) -> Self {
		self.width = width.into();
		self
	}

	pub fn height(mut self, height: impl Into<Length>) -> Self {
		self.height = height.into();
		self
	}

	pub fn background(mut self, color: Color) -> Self {
		self.style.surface.surface.background = color;
		self.style.hovered.background = color;
		// A custom fill may have an explicit contrasting foreground. Keep it
		// readable on focus; callers can still opt into a separate focus_color.
		self.style.focused.surface.background = color;
		self
	}

	pub fn disabled_background(mut self, color: Color) -> Self {
		self.style.disabled_background = color;
		self
	}

	pub fn hover_background(mut self, color: Color) -> Self {
		self.style.hovered.background = color;
		self
	}

	pub fn radius(mut self, radius: f32) -> Self {
		self.style.surface.surface.radius = radius;
		self.style.hovered.radius = radius;
		self
	}

	pub fn padding(mut self, padding: impl Into<Padding>) -> Self {
		self.style.surface.padding = padding.into();
		self
	}

	pub fn shadow_width(mut self, shadow_width: f32) -> Self {
		self.style.surface.surface.shadow_width = shadow_width;
		self.style.hovered.shadow_width = shadow_width;
		self
	}

	pub fn id<I: Into<Id>>(mut self, id: I) -> Self {
		self.id = id.into();
		self
	}

	pub fn focus_color(mut self, color: Color) -> Self {
		self.style.focused.surface.background = color;
		self
	}

	/// Draw an inset focus accent without replacing any edge of the surface border.
	pub fn focus_marker(mut self, color: Color) -> Self {
		self.focus_marker = Some(color);
		self
	}

	pub fn focusable(mut self, focusable: bool) -> Self {
		self.focusable = focusable;
		self
	}

	/// Keep keyboard/programmatic focus, but optionally avoid persistent focus
	/// decoration from pointer clicks. Existing consumers retain the old default.
	pub fn focus_on_click(mut self, focus_on_click: bool) -> Self {
		self.focus_on_click = focus_on_click;
		self
	}

	pub fn map<F, Out>(self, func: F) -> NeoButton<'a, Out, Theme, Renderer>
	where
		F: Fn(Message) -> Out + Clone + 'a,
		Renderer: iced::advanced::Renderer + 'a,
		Message: 'a,
		Theme: 'a,
		Out: 'a,
	{
		NeoButton {
			focus_marker: self.focus_marker,
			content: self.content.map(func.clone()),
			on_press: self.on_press.map(|on_press| match on_press {
				OnPress::Message(message) => OnPress::Message(func.clone()(message)),
				OnPress::WithBounds(callback) => {
					let func = func.clone();

					OnPress::WithBounds(Rc::new(move |bounds| func(callback(bounds))))
				}
				OnPress::WithMousePosition(callback) => {
					let func = func.clone();

					OnPress::WithMousePosition(Rc::new(move |position| func(callback(position))))
				}
			}),
			on_press_started: self.on_press_started.map(
				|on_press_started| match on_press_started {
					OnPress::Message(message) => OnPress::Message(func.clone()(message)),
					OnPress::WithBounds(callback) => {
						let func = func.clone();

						OnPress::WithBounds(Rc::new(move |bounds| func(callback(bounds))))
					}
					OnPress::WithMousePosition(callback) => {
						let func = func.clone();

						OnPress::WithMousePosition(Rc::new(move |position| {
							func(callback(position))
						}))
					}
				},
			),
			on_context_menu: self
				.on_context_menu
				.map(|on_context_menu| match on_context_menu {
					OnPress::Message(message) => OnPress::Message(func.clone()(message)),
					OnPress::WithBounds(callback) => {
						let func = func.clone();

						OnPress::WithBounds(Rc::new(move |bounds| func(callback(bounds))))
					}
					OnPress::WithMousePosition(callback) => {
						let func = func.clone();

						OnPress::WithMousePosition(Rc::new(move |position| {
							func(callback(position))
						}))
					}
				}),
			style: self.style,
			width: self.width,
			height: self.height,
			enabled: self.enabled,
			focusable: self.focusable,
			focus_on_click: self.focus_on_click,
			id: self.id,
		}
	}
}

impl<'a, Message, Theme: 'a, Renderer: iced::advanced::Renderer + 'a>
	From<NeoButton<'a, Message, Theme, Renderer>> for Element<'a, Message, Theme, Renderer>
where
	Message: Clone + 'a,
{
	fn from(button: NeoButton<'a, Message, Theme, Renderer>) -> Self {
		Self::new(button)
	}
}

impl<'a, Message, Theme: 'a, Renderer: 'a> Widget<Message, Theme, Renderer>
	for NeoButton<'a, Message, Theme, Renderer>
where
	Message: Clone,
	Renderer: renderer::Renderer,
{
	fn size(&self) -> iced::Size<Length> {
		neo_surface::size(self.width, self.height)
	}

	fn tag(&self) -> tree::Tag {
		tree::Tag::of::<State>()
	}

	fn diff(&mut self, tree: &mut Tree) {
		tree.diff_children(std::slice::from_mut(&mut self.content));
	}

	fn state(&self) -> iced::advanced::widget::tree::State {
		iced::advanced::widget::tree::State::new(State::default())
	}

	fn operate(
		&mut self, tree: &mut Tree, layout: Layout<'_>, renderer: &Renderer,
		operation: &mut dyn widget::Operation,
	) {
		if self.focusable {
			let state = tree.state.downcast_mut::<State>();

			operation.focusable(Some(&self.id), layout.bounds(), state);
		}

		operation.traverse(&mut |operation| {
			#[allow(clippy::indexing_slicing)]
			self.content.as_widget_mut().operate(
				&mut tree.children[0],
				layout.child(0),
				renderer,
				operation,
			);
		});
	}

	fn layout(
		&mut self, tree: &mut widget::Tree, renderer: &Renderer, limits: &layout::Limits,
	) -> layout::Node {
		neo_surface::layout(
			&mut self.content,
			tree,
			renderer,
			limits,
			self.width,
			self.height,
			self.style.surface,
		)
	}

	fn update(
		&mut self, tree: &mut Tree, event: &Event, layout: Layout<'_>, cursor: mouse::Cursor,
		renderer: &Renderer, shell: &mut iced::advanced::Shell<'_, Message>, viewport: &Rectangle,
	) {
		let state = tree.state.downcast_mut::<State>();
		let bounds = layout.bounds();
		let over = cursor.is_over(bounds);
		if !self.focus_on_click
			&& matches!(
				event,
				Event::Mouse(mouse::Event::ButtonPressed(_))
					| Event::Touch(touch::Event::FingerPressed { .. })
			) {
			// Also clear a previous keyboard ring when clicking another control.
			if state.focused {
				shell.request_redraw();
			}
			state.focused = false;
		}

		if state.hovered != over {
			shell.request_redraw();
		}
		state.hovered = over;

		if self.enabled {
			Widget::update(
				self.content.as_widget_mut(),
				#[allow(clippy::indexing_slicing)]
				&mut tree.children[0],
				event,
				layout.child(0),
				cursor,
				renderer,
				shell,
				viewport,
			);
		}

		let is_captured = shell.is_event_captured();

		match event {
			Event::Keyboard(keyboard::Event::KeyPressed {
				key: keyboard::Key::Named(keyboard::key::Named::Enter | keyboard::key::Named::Space),
				..
			}) if self.enabled
				&& self.focusable
				&& state.focused
				&& self.enabled
				&& !is_captured =>
			{
				if let Some(message) = self.on_press.clone() {
					shell.publish(match message {
						OnPress::Message(message) => message,
						OnPress::WithBounds(callback) => callback(bounds),
						OnPress::WithMousePosition(callback) => {
							callback(cursor.position().unwrap_or_else(|| bounds.center()))
						}
					});
					shell.capture_event();
				}
			}
			// Backends move the cursor to the finger before dispatching, so
			// `over` (and the translated cursor inside scrollables) holds for touch.
			Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left))
			| Event::Touch(touch::Event::FingerPressed { .. })
				if self.enabled && over && !is_captured =>
			{
				state.focused = self.focusable && self.focus_on_click;
				state.pressed = state.pressed.clone().go(true, Instant::now());
				if let Some(message) = self.on_press_started.clone() {
					shell.publish(match message {
						OnPress::Message(message) => message,
						OnPress::WithBounds(callback) => callback(bounds),
						OnPress::WithMousePosition(callback) => {
							callback(cursor.position().unwrap_or_else(|| bounds.center()))
						}
					});
				}

				shell.request_redraw();
				shell.capture_event();
			}
			Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Right))
				if self.enabled && over && !is_captured =>
			{
				if let Some(message) = self.on_context_menu.clone() {
					shell.publish(match message {
						OnPress::Message(message) => message,
						OnPress::WithBounds(callback) => callback(bounds),
						OnPress::WithMousePosition(callback) => {
							callback(cursor.position().unwrap_or_else(|| bounds.center()))
						}
					});
					shell.capture_event();
				}
			}
			Event::Mouse(mouse::Event::CursorLeft)
			| Event::Touch(touch::Event::FingerLost { .. })
			| Event::Window(window::Event::Unfocused)
				if self.enabled && state.pressed.value() =>
			{
				state.pressed = state.pressed.clone().go(false, Instant::now());
				shell.request_redraw();
				shell.capture_event();
			}
			Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left))
			| Event::Touch(touch::Event::FingerLifted { .. })
				if self.enabled && state.pressed.value() =>
			{
				if over
					&& !is_captured
					&& let Some(message) = self.on_press.clone()
				{
					shell.publish(match message {
						OnPress::Message(message) => message,
						OnPress::WithBounds(callback) => callback(bounds),
						OnPress::WithMousePosition(callback) => {
							callback(cursor.position().unwrap_or_else(|| bounds.center()))
						}
					});
				}
				// state.pressed = false;
				state.pressed = state.pressed.clone().go(false, Instant::now());
				shell.request_redraw();
				shell.capture_event();
			}
			Event::Window(window::Event::RedrawRequested(now))
				if state.pressed.is_animating(*now) =>
			{
				shell.request_redraw();
			}
			_ => (),
		}
	}

	fn mouse_interaction(
		&self, _tree: &Tree, layout: Layout<'_>, cursor: mouse::Cursor, _viewport: &Rectangle,
		_renderer: &Renderer,
	) -> mouse::Interaction {
		if self.enabled
			&& (self.on_press.is_some()
				|| self.on_press_started.is_some()
				|| self.on_context_menu.is_some())
			&& cursor.is_over(layout.bounds())
		{
			mouse::Interaction::Pointer
		} else {
			mouse::Interaction::None
		}
	}

	fn draw(
		&self, tree: &iced::advanced::widget::Tree, renderer: &mut Renderer, theme: &Theme,
		style: &renderer::Style, layout: Layout<'_>, cursor: mouse::Cursor, viewport: &Rectangle,
	) {
		let state = tree.state.downcast_ref::<State>();
		let bounds = layout.bounds();

		let offset =
			state
				.pressed
				.interpolate(0.0, self.style.surface.surface.shadow_width, Instant::now());

		let child_layout = layout.child(0);
		let surface = if state.focused {
			self.style.focused.surface
		} else if self.enabled && cursor.is_over(bounds) {
			self.style.hovered
		} else {
			self.style.surface.surface
		};

		neo_surface::draw(
			renderer,
			bounds,
			super::NeoSurfaceStyle {
				background: if self.enabled {
					surface.background
				} else {
					self.style.disabled_background
				},
				..surface
			},
			offset,
			|renderer| {
				if state.focused
					&& self.enabled
					&& let Some(color) = self.focus_marker
				{
					renderer.fill_quad(
						renderer::Quad {
							bounds: Rectangle {
								x: bounds.x + 6.0 + offset,
								y: bounds.y + 6.0 + offset,
								width: 3.0,
								height: (bounds.height - surface.shadow_width - 12.0).max(0.0),
							},
							..Default::default()
						},
						color,
					);
				}

				self.content.as_widget().draw(
					#[allow(clippy::indexing_slicing)]
					&tree.children[0],
					renderer,
					theme,
					style,
					child_layout,
					cursor,
					viewport,
				);
			},
		);
	}
}

#[derive(Debug)]
struct State {
	pressed: Animation<bool>,
	hovered: bool,
	focused: bool,
}

impl Default for State {
	fn default() -> Self {
		Self {
			pressed: Animation::new(false)
				.delay(Duration::ZERO)
				.duration(Duration::from_millis(50)),
			hovered: false,
			focused: false,
		}
	}
}

impl Focusable for State {
	fn is_focused(&self) -> bool {
		self.focused
	}

	fn focus(&mut self) {
		self.focused = true;
	}

	fn unfocus(&mut self) {
		self.focused = false;
	}
}

#[cfg(test)]
mod tests {
	#[test]
	fn focus_marker_preserves_all_surface_borders_and_survives_message_mapping() {
		for colors in [crate::style::LIGHT, crate::style::DARK] {
			let button = super::NeoButton::<u8>::new(iced::widget::Space::new())
				.with_colors(colors)
				.focus_marker(colors.decorative.pink)
				.focus_color(colors.raised)
				.map(u16::from);

			assert_eq!(button.focus_marker, Some(colors.decorative.pink));
			assert_eq!(button.style.focused.surface.border, colors.black);
			assert!(button.style.focused.surface.border_width >= 2.0);
			assert_eq!(button.style.focused.surface.background, colors.raised);
		}
	}

	#[test]
	fn custom_fill_preserves_foreground_contrast_on_focus() {
		let colors = crate::style::DARK;
		let button: super::NeoButton<'_, ()> = super::neo_button(iced::widget::text("Action"))
			.with_colors(colors)
			.background(colors.decorative.pink);

		assert_eq!(
			button.style.focused.surface.background,
			colors.decorative.pink
		);
		assert!(
			button.style.focused.surface.border_width > button.style.surface.surface.border_width
		);
	}

	use super::*;

	#[test]
	fn pointer_focus_can_be_disabled_without_disabling_keyboard_focus() {
		let mut button =
			NeoButton::<u8, (), ()>::new(iced::widget::Space::new().width(40).height(30))
				.focusable(true)
				.focus_on_click(false)
				.on_press(1);
		let mut tree = Tree::new(&button as &dyn Widget<u8, (), ()>);
		button.diff(&mut tree);
		let layout = button.layout(
			&mut tree,
			&(),
			&layout::Limits::new(iced::Size::ZERO, iced::Size::new(100.0, 100.0)),
		);
		// Tab/focus operations still set the ordinary focused state.
		tree.state.downcast_mut::<State>().focus();
		assert!(tree.state.downcast_ref::<State>().is_focused());
		let mut bus = iced::advanced::shell::Bus::new();
		button.update(
			&mut tree,
			&Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left)),
			Layout::new(&layout),
			mouse::Cursor::Available(Point::new(10.0, 10.0)),
			&(),
			&mut iced::advanced::Shell::new(
				&window::Headless,
				iced::advanced::shell::Waker::noop(),
				&mut bus,
			),
			&Rectangle::with_size(iced::Size::new(100.0, 100.0)),
		);
		assert!(!tree.state.downcast_ref::<State>().is_focused());
		button.update(
			&mut tree,
			&Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left)),
			Layout::new(&layout),
			mouse::Cursor::Available(Point::new(10.0, 10.0)),
			&(),
			&mut iced::advanced::Shell::new(
				&window::Headless,
				iced::advanced::shell::Waker::noop(),
				&mut bus,
			),
			&Rectangle::with_size(iced::Size::new(100.0, 100.0)),
		);
		assert_eq!(bus.into_iter().collect::<Vec<_>>(), vec![1]);
		assert!(!tree.state.downcast_ref::<State>().is_focused());
		tree.state.downcast_mut::<State>().focus();
		assert!(tree.state.downcast_ref::<State>().is_focused());
		// Other applications retain the original opt-in click-to-focus behavior.
		assert!(NeoButton::<u8, (), ()>::new(iced::widget::Space::new()).focus_on_click);
	}

	/// Sends `events` to a 40x30 button with the cursor at (10, 10) and
	/// returns the published messages.
	fn tap_button(button: &mut NeoButton<'_, u8, (), ()>, events: &[Event]) -> Vec<u8> {
		let mut tree = Tree::new(&*button as &dyn Widget<u8, (), ()>);
		button.diff(&mut tree);
		let layout = button.layout(
			&mut tree,
			&(),
			&layout::Limits::new(iced::Size::ZERO, iced::Size::new(100.0, 100.0)),
		);
		let mut bus = iced::advanced::shell::Bus::new();
		for event in events {
			button.update(
				&mut tree,
				event,
				Layout::new(&layout),
				mouse::Cursor::Available(Point::new(10.0, 10.0)),
				&(),
				&mut iced::advanced::Shell::new(
					&window::Headless,
					iced::advanced::shell::Waker::noop(),
					&mut bus,
				),
				&Rectangle::with_size(iced::Size::new(100.0, 100.0)),
			);
		}
		bus.into_iter().collect()
	}

	fn finger(event: fn(touch::Finger, Point) -> touch::Event) -> Event {
		Event::Touch(event(touch::Finger(0), Point::new(10.0, 10.0)))
	}

	#[test]
	fn tap_presses_button() {
		let mut button =
			NeoButton::<u8, (), ()>::new(iced::widget::Space::new().width(40).height(30))
				.on_press_started_with_bounds(|_| 1)
				.on_press(2);
		let messages = tap_button(
			&mut button,
			&[
				finger(|id, position| touch::Event::FingerPressed { id, position }),
				finger(|id, position| touch::Event::FingerLifted { id, position }),
			],
		);
		assert_eq!(messages, vec![1, 2]);
	}

	#[test]
	fn lost_touch_does_not_press_button() {
		let mut button =
			NeoButton::<u8, (), ()>::new(iced::widget::Space::new().width(40).height(30))
				.on_press(2);
		let messages = tap_button(
			&mut button,
			&[
				finger(|id, position| touch::Event::FingerPressed { id, position }),
				finger(|id, position| touch::Event::FingerLost { id, position }),
				finger(|id, position| touch::Event::FingerLifted { id, position }),
			],
		);
		assert!(messages.is_empty());
	}
}
