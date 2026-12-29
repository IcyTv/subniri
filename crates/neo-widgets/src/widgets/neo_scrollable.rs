use std::{
	ops::Range,
	rc::Rc,
	time::{Duration, Instant},
};

use iced::{
	Color, Element, Event, Length, Padding, Point, Rectangle, Size, Task, Vector,
	advanced::{
		Layout, Shell, Widget, layout, mouse, renderer,
		widget::{self, Tree, operation, tree},
	},
	touch,
	widget::Id,
};

use crate::{
	style::COLORS,
	widgets::{NeoContentSurfaceStyle, NeoSurfaceStyle, neo_surface},
};

const SCROLL_EPSILON: f32 = 0.5;
/// How far a finger must move vertically before a touch becomes a scroll
/// gesture (and stops being a tap for the content).
pub(crate) const TOUCH_SLOP: f32 = 8.0;

pub fn neo_scrollable<'a, Message, Theme, Renderer>(
	content: impl Into<Element<'a, Message, Theme, Renderer>>,
) -> NeoScrollable<'a, Message, Theme, Renderer> {
	NeoScrollable::new(content)
}

/// A [`NeoScrollable`] that only builds, lays out and draws the rows that are
/// currently visible (plus a few rows of overscan).
///
/// All rows must have the same `row_height`. `view` is called lazily with the
/// index of each row that needs to be materialized, so it should be cheap and
/// must not assume any particular call order.
///
/// Note: with an unbounded height (e.g. nested inside another scrollable with
/// `Length::Shrink`) every row is visible, so nothing is saved.
pub fn neo_virtual_list<'a, Message, Theme, Renderer>(
	count: usize, row_height: f32,
	view: impl FnMut(usize) -> Element<'a, Message, Theme, Renderer> + 'a,
) -> NeoScrollable<'a, Message, Theme, Renderer> {
	NeoScrollable::with_content(Content::Virtual(VirtualContent {
		count,
		row_height,
		overscan: 8,
		view: Box::new(view),
		rows: Vec::new(),
	}))
}

enum Content<'a, Message, Theme, Renderer> {
	Single(Element<'a, Message, Theme, Renderer>),
	Virtual(VirtualContent<'a, Message, Theme, Renderer>),
}

struct VirtualContent<'a, Message, Theme, Renderer> {
	count: usize,
	row_height: f32,
	overscan: usize,
	view: Box<dyn FnMut(usize) -> Element<'a, Message, Theme, Renderer> + 'a>,
	/// Materialized rows, in order. Covers `State::rows` and is parallel to
	/// `tree.children`.
	rows: Vec<Element<'a, Message, Theme, Renderer>>,
}

impl<Message, Theme, Renderer> VirtualContent<'_, Message, Theme, Renderer> {
	fn content_height(&self) -> f32 {
		self.count as f32 * self.row_height
	}

	fn visible_range(&self, scroll_y: f32, viewport_height: f32, overscan: usize) -> Range<usize> {
		if self.count == 0 || self.row_height <= 0.0 {
			return 0..0;
		}

		let max_scroll = (self.content_height() - viewport_height).max(0.0);
		let scroll_y = scroll_y.clamp(0.0, max_scroll);

		// `as usize` saturates, so an infinite viewport simply covers everything.
		let first = ((scroll_y / self.row_height).floor() as usize).saturating_sub(overscan);
		let last = (((scroll_y + viewport_height) / self.row_height).ceil() as usize)
			.saturating_add(overscan)
			.min(self.count);

		first.min(last)..last
	}
}

pub struct NeoScrollable<'a, Message, Theme, Renderer> {
	content: Content<'a, Message, Theme, Renderer>,
	id: Id,
	width: Length,
	height: Length,
	track_width: f32,
	spacing: f32,
	on_scroll: Option<Rc<dyn Fn() -> Message + 'a>>,
	on_visible_rows: Option<Box<dyn Fn(Range<usize>) -> Message + 'a>>,
	smooth_scroll: bool,
	scroll_duration: Duration,
	content_style: NeoContentSurfaceStyle,
	track_style: NeoSurfaceStyle,
	handle_style: NeoSurfaceStyle,
}

impl<'a, Message, Theme, Renderer> NeoScrollable<'a, Message, Theme, Renderer> {
	pub fn new(content: impl Into<Element<'a, Message, Theme, Renderer>>) -> Self {
		Self::with_content(Content::Single(content.into()))
	}

	fn with_content(content: Content<'a, Message, Theme, Renderer>) -> Self {
		Self {
			content,
			id: Id::unique(),
			width: Length::Fill,
			height: Length::Fill,
			track_width: 6.0,
			spacing: 4.0,
			on_scroll: None,
			on_visible_rows: None,
			smooth_scroll: true,
			scroll_duration: Duration::from_millis(100),
			content_style: NeoContentSurfaceStyle {
				surface: NeoSurfaceStyle {
					shadow_width: 0.0,
					border_width: 0.0,
					..Default::default()
				},
				padding: 8.0.into(),
			},
			// TODO: make this look better with the border (and/or shadow) actually enabled...
			track_style: NeoSurfaceStyle {
				background: COLORS.white,
				border: COLORS.black,
				radius: 2.0,
				border_width: 0.0,
				shadow_width: 0.0,
			},
			handle_style: NeoSurfaceStyle {
				background: COLORS.decorative.yellow,
				border: COLORS.black,
				radius: 2.0,
				border_width: 2.0,
				shadow_width: 4.0,
			},
		}
	}

	pub fn id(mut self, id: impl Into<Id>) -> Self {
		self.id = id.into();
		self
	}

	pub fn with_colors(mut self, colors: crate::style::Colors) -> Self {
		self.content_style.surface.background = colors.surface;
		self.track_style.background = colors.surface;
		self.handle_style.background = colors.decorative.yellow;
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

	pub fn track_width(mut self, width: f32) -> Self {
		self.track_width = width;
		self
	}

	pub fn spacing(mut self, spacing: f32) -> Self {
		self.spacing = spacing;
		self
	}

	pub fn on_scroll<F: Fn() -> Message + 'a>(mut self, func: F) -> Self {
		self.on_scroll = Some(Rc::new(func));
		self
	}

	/// For a virtual list: publishes the indices of the rows on screen
	/// (without overscan) whenever they change, by scrolling, resizing or a
	/// change in the row count. Ignored for other content.
	pub fn on_visible_rows<F: Fn(Range<usize>) -> Message + 'a>(mut self, func: F) -> Self {
		self.on_visible_rows = Some(Box::new(func));
		self
	}

	pub fn smooth_scroll(mut self, smooth_scroll: bool) -> Self {
		self.smooth_scroll = smooth_scroll;
		self
	}

	pub fn scroll_duration(mut self, duration: Duration) -> Self {
		self.scroll_duration = duration;
		self
	}

	pub fn very_quick(mut self) -> Self {
		self.scroll_duration = Duration::from_millis(100);
		self
	}

	pub fn quick(mut self) -> Self {
		self.scroll_duration = Duration::from_millis(200);
		self
	}

	pub fn slow(mut self) -> Self {
		self.scroll_duration = Duration::from_millis(400);
		self
	}

	pub fn very_slow(mut self) -> Self {
		self.scroll_duration = Duration::from_millis(500);
		self
	}

	pub fn content_style(mut self, style: NeoContentSurfaceStyle) -> Self {
		self.content_style = style;
		self
	}

	pub fn track_style(mut self, style: NeoSurfaceStyle) -> Self {
		self.track_style = style;
		self
	}

	pub fn handle_style(mut self, style: NeoSurfaceStyle) -> Self {
		self.handle_style = style;
		self
	}

	pub fn radius(mut self, radius: f32) -> Self {
		self.track_style.radius = radius;
		self
	}

	pub fn background(mut self, color: Color) -> Self {
		self.track_style.background = color;
		self
	}

	pub fn handle(mut self, color: Color) -> Self {
		self.handle_style.background = color;
		self
	}

	pub fn shadow_width(mut self, shadow_width: f32) -> Self {
		self.track_style.shadow_width = shadow_width;
		self
	}

	/// Number of extra rows materialized above and below the viewport of a
	/// [`neo_virtual_list`]. Has no effect on a regular scrollable.
	pub fn overscan(mut self, rows: usize) -> Self {
		if let Content::Virtual(virt) = &mut self.content {
			virt.overscan = rows;
		}
		self
	}

	/// Horizontal space taken up by the scrollbar (including spacing), e.g. to
	/// align a header above the scrollable with its content.
	pub fn gutter_width(&self) -> f32 {
		self.scrollbar_width() + self.spacing
	}

	fn scrollbar_width(&self) -> f32 {
		let handle_width = self.track_width + 8.0;

		handle_width.max(self.track_width) + self.handle_style.shadow_width
	}

	fn viewport_bounds(&self, bounds: Rectangle) -> Rectangle {
		bounds.shrink(Padding {
			top: 0.0,
			bottom: 0.0,
			left: 0.0,
			right: self.gutter_width(),
		})
	}

	fn scrollbar_geometry(
		&self, bounds: Rectangle, content_bounds: Rectangle, scroll: Vector,
	) -> ScrollbarGeometry {
		let viewport_bounds = self.viewport_bounds(bounds);
		let track_bounds = Rectangle {
			y: bounds.y,
			height: bounds.height,
			x: bounds.x
				+ viewport_bounds.width
				+ self.spacing
				+ (self.scrollbar_width() - self.track_width) / 2.0,
			width: self.track_width,
		};

		let max_scroll_y = (content_bounds.height - viewport_bounds.height).max(0.0);
		let scroll_ratio = if max_scroll_y > 0.0 {
			(scroll.y / max_scroll_y).clamp(0.0, 1.0)
		} else {
			0.0
		};

		let visible_ratio = if content_bounds.height > 0.0 {
			(viewport_bounds.height / content_bounds.height).clamp(0.0, 1.0)
		} else {
			1.0
		};

		let min_handle_height = 28.0;
		let handle_height = (track_bounds.height * visible_ratio)
			.max(min_handle_height)
			.min(track_bounds.height);
		let handle_travel = (track_bounds.height - handle_height).max(0.0);
		let handle_width = track_bounds.width + 8.0;
		let handle_bounds = Rectangle {
			x: track_bounds.x + (track_bounds.width - handle_width) / 2.0,
			y: track_bounds.y + handle_travel * scroll_ratio,
			width: handle_width,
			height: handle_height,
		};

		ScrollbarGeometry {
			viewport_bounds,
			track_bounds,
			handle_bounds,
			handle_travel,
			max_scroll_y,
		}
	}

	/// Scrolls immediately (a dragging finger should not lag behind) by `dy`.
	fn touch_scroll_by(
		&self, state: &mut State, dy: f32, bounds: Rectangle, content_bounds: Rectangle,
		shell: &mut Shell<'_, Message>,
	) {
		operation::Scrollable::scroll_by(
			state,
			operation::scrollable::AbsoluteOffset { x: 0.0, y: dy },
			bounds,
			content_bounds,
		);
		state.sync_current(bounds, content_bounds);
		shell.request_redraw();

		if let Some(on_scroll) = &self.on_scroll {
			shell.publish(on_scroll());
		}
	}

	/// Calls `f` for every materialized child together with its tree and layout.
	fn for_each_child<'b>(
		&'b self, children: &'b [Tree], layout: Layout<'b>,
		mut f: impl FnMut(&'b Element<'a, Message, Theme, Renderer>, &'b Tree, Layout<'b>),
	) {
		match &self.content {
			Content::Single(content) => {
				if let Some(tree) = children.first() {
					f(content, tree, layout.child(0));
				}
			}
			Content::Virtual(virt) => {
				for ((row, tree), layout) in virt
					.rows
					.iter()
					.zip(children)
					.zip(layout.child(0).children())
				{
					f(row, tree, layout);
				}
			}
		}
	}

	/// Mutable version of [`Self::for_each_child`].
	fn for_each_child_mut(
		&mut self, children: &mut [Tree], layout: Layout<'_>,
		mut f: impl FnMut(&mut Element<'a, Message, Theme, Renderer>, &mut Tree, Layout<'_>),
	) {
		match &mut self.content {
			Content::Single(content) => {
				if let Some(tree) = children.first_mut() {
					f(content, tree, layout.child(0));
				}
			}
			Content::Virtual(virt) => {
				for ((row, tree), layout) in virt
					.rows
					.iter_mut()
					.zip(children)
					.zip(layout.child(0).children())
				{
					f(row, tree, layout);
				}
			}
		}
	}
}

#[derive(Debug, Clone, Copy)]
struct ScrollbarGeometry {
	viewport_bounds: Rectangle,
	track_bounds: Rectangle,
	handle_bounds: Rectangle,
	handle_travel: f32,
	max_scroll_y: f32,
}

impl ScrollbarGeometry {
	fn scroll_for_handle_y(&self, y: f32) -> f32 {
		if self.max_scroll_y <= 0.0 || self.handle_travel <= 0.0 {
			return 0.0;
		}

		let handle_y = y.clamp(
			self.track_bounds.y,
			self.track_bounds.y + self.handle_travel,
		);
		let ratio = (handle_y - self.track_bounds.y) / self.handle_travel;

		self.max_scroll_y * ratio.clamp(0.0, 1.0)
	}
}

#[derive(Debug, Clone, Copy, Default)]
enum ScrollbarInteraction {
	#[default]
	None,
	Dragging {
		grab_offset: f32,
	},
}

#[derive(Debug, Clone, Copy)]
enum Offset {
	Absolute(f32),
	Relative(f32),
}

impl Default for Offset {
	fn default() -> Self {
		Self::Absolute(0.0)
	}
}

impl Offset {
	pub fn absolute(self, viewport: f32, content: f32) -> f32 {
		let max = (content - viewport).max(0.0);

		match self {
			Offset::Absolute(px) => px.clamp(0.0, max),
			Offset::Relative(pct) => (pct.clamp(0.0, 1.0) * max).clamp(0.0, max),
		}
	}
}

#[derive(Debug, Clone, Copy)]
struct TouchScroll {
	finger: touch::Finger,
	/// Where the finger was when it last scrolled the content (or went down).
	last: Point,
	/// Whether the touch has moved past [`TOUCH_SLOP`] and now scrolls.
	dragging: bool,
}

#[derive(Clone, Default)]
struct State {
	current: Vector,
	target: (Offset, Offset),
	last_frame: Option<Instant>,
	interaction: ScrollbarInteraction,
	handle_hovered: bool,
	handle_clicked: bool,
	/// Row indices materialized by a virtual list, parallel to `tree.children`.
	rows: Range<usize>,
	/// The visible rows last published through `on_visible_rows`.
	reported_visible: Option<Range<usize>>,
	/// A finger that went down on the content, possibly scrolling it.
	touch: Option<TouchScroll>,
}

impl State {
	fn target(&self, bounds: Rectangle, content_bounds: Rectangle) -> Vector {
		Vector::new(
			self.target.0.absolute(bounds.width, content_bounds.width),
			self.target.1.absolute(bounds.height, content_bounds.height),
		)
	}

	fn is_at(&self, target: Vector) -> bool {
		(self.current.x - target.x).abs() <= SCROLL_EPSILON
			&& (self.current.y - target.y).abs() <= SCROLL_EPSILON
	}

	fn set_target_y(&mut self, y: f32) {
		self.target.1 = Offset::Absolute(y.max(0.0));
		self.last_frame = None;
	}

	fn sync_current(&mut self, bounds: Rectangle, content_bounds: Rectangle) {
		self.current = self.target(bounds, content_bounds);
		self.last_frame = None;
	}

	fn animate_towards(&mut self, target: Vector, now: Instant, duration: Duration) -> bool {
		if self.is_at(target) {
			self.current = target;
			self.last_frame = None;

			return false;
		}

		let last_frame = self.last_frame.replace(now).unwrap_or(now);
		let dt = now.duration_since(last_frame).as_secs_f32();
		let duration = duration.as_secs_f32().max(0.001);
		let progress = (dt / duration).clamp(0.0, 1.0);
		let progress = 1.0 - (1.0 - progress).powi(3);

		self.current = Vector::new(
			self.current.x + (target.x - self.current.x) * progress,
			self.current.y + (target.y - self.current.y) * progress,
		);

		if self.is_at(target) {
			self.current = target;
			self.last_frame = None;

			false
		} else {
			true
		}
	}
}

impl operation::Scrollable for State {
	fn snap_to(&mut self, offset: operation::scrollable::RelativeOffset<Option<f32>>) {
		if let Some(x) = offset.x {
			self.target.0 = Offset::Relative(x.clamp(0.0, 1.0));
		}

		if let Some(y) = offset.y {
			self.target.1 = Offset::Relative(y.clamp(0.0, 1.0));
		}
	}

	fn scroll_to(&mut self, offset: operation::scrollable::AbsoluteOffset<Option<f32>>) {
		if let Some(x) = offset.x {
			self.target.0 = Offset::Absolute(x.max(0.0));
		}

		if let Some(y) = offset.y {
			self.target.1 = Offset::Absolute(y.max(0.0));
		}
	}

	fn scroll_by(
		&mut self, offset: operation::scrollable::AbsoluteOffset, bounds: Rectangle,
		content_bounds: Rectangle,
	) {
		let target = self.target(bounds, content_bounds);

		let max = max_scroll(bounds, content_bounds);

		self.target = (
			Offset::Absolute((target.x + offset.x).clamp(0.0, max.x)),
			Offset::Absolute((target.y + offset.y).clamp(0.0, max.y)),
		);
	}
}

/// Scrolls the scrollable with the id `scrollable` just enough to bring the
/// widget with the id `target` into view, e.g. a card that just expanded. A
/// target taller than the viewport is aligned to its top, so as much of it
/// shows as fits, starting from where it begins.
///
/// `target` must report itself as a container with that id, e.g.
/// `container(card).id(...)`, and be inside the scrollable.
pub fn scroll_into_view<T>(scrollable: impl Into<Id>, target: impl Into<Id>) -> Task<T>
where
	T: Send + 'static,
{
	widget::operate(ScrollIntoView {
		scrollable: scrollable.into(),
		target: Target::Widget(target.into()),
		viewport: None,
		target_bounds: None,
	})
	.discard()
}

/// Scrolls the scrollable with the id `scrollable` just enough to bring the
/// content from `top` down `height` into view, like [`scroll_into_view`].
/// For what may not be built, like a row of a [`neo_virtual_list`].
pub fn scroll_range_into_view<T>(scrollable: impl Into<Id>, top: f32, height: f32) -> Task<T>
where
	T: Send + 'static,
{
	widget::operate(ScrollIntoView {
		scrollable: scrollable.into(),
		target: Target::Range { top, height },
		viewport: None,
		target_bounds: None,
	})
	.discard()
}

struct ScrollIntoView {
	scrollable: Id,
	target: Target,
	/// The scrollable's bounds, content bounds and scroll offset, once found.
	viewport: Option<(Rectangle, Rectangle, Vector)>,
	/// The target widget's bounds, once found.
	target_bounds: Option<Rectangle>,
}

enum Target {
	/// A container with this id.
	Widget(Id),
	/// From `top` of the content, `height` down.
	Range { top: f32, height: f32 },
}

impl widget::Operation for ScrollIntoView {
	fn traverse(&mut self, operate: &mut dyn FnMut(&mut dyn widget::Operation)) {
		operate(self);
	}

	fn scrollable(
		&mut self, id: Option<&Id>, bounds: Rectangle, content_bounds: Rectangle,
		translation: Vector, _state: &mut dyn operation::Scrollable,
	) {
		if id == Some(&self.scrollable) {
			self.viewport = Some((bounds, content_bounds, translation));
		}
	}

	fn container(&mut self, id: Option<&Id>, bounds: Rectangle) {
		// Only after the scrollable: the target must be inside it.
		if let Target::Widget(target) = &self.target
			&& self.viewport.is_some()
			&& id == Some(target)
		{
			self.target_bounds = Some(bounds);
		}
	}

	fn finish(&self) -> operation::Outcome<()> {
		let Some((bounds, content_bounds, translation)) = self.viewport else {
			return operation::Outcome::None;
		};
		// In the scrollable's unscrolled content coordinates.
		let (top, height) = match self.target {
			Target::Widget(_) => {
				let Some(target) = self.target_bounds else {
					return operation::Outcome::None;
				};
				(target.y - content_bounds.y, target.height)
			}
			Target::Range { top, height } => (top, height),
		};
		let bottom = top + height;

		let y = if bottom > translation.y + bounds.height {
			// Below the fold: bring the bottom up, but never past the top.
			(bottom - bounds.height).min(top)
		} else if top < translation.y {
			top
		} else {
			return operation::Outcome::None;
		};

		operation::Outcome::Chain(Box::new(operation::scrollable::scroll_to(
			self.scrollable.clone(),
			operation::scrollable::AbsoluteOffset {
				x: None,
				y: Some(y),
			},
		)))
	}
}

fn max_scroll(bounds: Rectangle, content_bounds: Rectangle) -> Vector {
	Vector::new(
		(content_bounds.width - bounds.width).max(0.0),
		(content_bounds.height - bounds.height).max(0.0),
	)
}

fn wheel_delta(delta: mouse::ScrollDelta) -> Vector {
	match delta {
		mouse::ScrollDelta::Lines { x, y } => -Vector::new(x, y) * 60.0,
		mouse::ScrollDelta::Pixels { x, y } => -Vector::new(x, y),
	}
}

impl<'a, Message, Theme: 'a, Renderer: iced::advanced::Renderer + 'a>
	From<NeoScrollable<'a, Message, Theme, Renderer>> for Element<'a, Message, Theme, Renderer>
where
	Message: Clone + 'a,
{
	fn from(button: NeoScrollable<'a, Message, Theme, Renderer>) -> Self {
		Self::new(button)
	}
}

impl<'a, Message, Theme: 'a, Renderer: 'a> Widget<Message, Theme, Renderer>
	for NeoScrollable<'a, Message, Theme, Renderer>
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
		match &mut self.content {
			Content::Single(content) => {
				tree.state.downcast_mut::<State>().rows = 0..0;
				tree.diff_children(std::slice::from_mut(content));
			}
			// Rows depend on the scroll position and viewport size, so they are
			// materialized and diffed in `layout` instead.
			Content::Virtual(_) => {}
		}
	}

	fn state(&self) -> tree::State {
		tree::State::new(State::default())
	}

	fn operate(
		&mut self, tree: &mut Tree, layout: Layout<'_>, renderer: &Renderer,
		operation: &mut dyn widget::Operation,
	) {
		let state = tree.state.downcast_mut::<State>();
		let bounds = self.viewport_bounds(layout.bounds());
		let content_bounds = layout.child(0).bounds();
		let translation = state.current;

		operation.scrollable(Some(&self.id), bounds, content_bounds, translation, state);

		operation.traverse(&mut |operation| {
			self.for_each_child_mut(&mut tree.children, layout, |child, tree, layout| {
				child
					.as_widget_mut()
					.operate(tree, layout, renderer, operation);
			});
		});
	}

	fn layout(
		&mut self, tree: &mut Tree, renderer: &Renderer, limits: &layout::Limits,
	) -> layout::Node {
		let gutter = self.gutter_width();

		let virt = match &mut self.content {
			Content::Single(content) => {
				return layout::padded(
					limits,
					self.width,
					self.height,
					Padding {
						right: gutter,
						..Padding::ZERO
					},
					|limits| {
						let child_limits = layout::Limits::with_compression(
							limits.min(),
							Size::new(limits.max().width, f32::INFINITY),
							Size::new(false, true),
						);

						#[allow(clippy::indexing_slicing)]
						content.as_widget_mut().layout(
							&mut tree.children[0],
							renderer,
							&child_limits,
						)
					},
				);
			}
			Content::Virtual(virt) => virt,
		};

		let limits = limits.width(self.width).height(self.height);
		let content_height = virt.content_height();
		let size = limits.resolve(
			self.width,
			self.height,
			Size::new(limits.max().width, content_height),
		);
		let viewport_width = (size.width - gutter).max(0.0);

		let state = tree.state.downcast_mut::<State>();
		let range = virt.visible_range(state.current.y, size.height, virt.overscan);

		// Reuse the trees of rows that stay materialized so their widget state
		// (text caches, hover state, ...) survives scrolling.
		let mut old_trees: Vec<Option<Tree>> = std::mem::take(&mut tree.children)
			.into_iter()
			.map(Some)
			.collect();
		let old_range = if old_trees.len() == state.rows.len() {
			state.rows.clone()
		} else {
			0..0
		};

		virt.rows = range.clone().map(|index| (virt.view)(index)).collect();
		tree.children = range
			.clone()
			.zip(virt.rows.iter_mut())
			.map(|(index, row)| {
				// `Tree::new` doesn't populate children, so always diff (which
				// also replaces the tree if the widget type changed).
				let mut tree = old_range
					.contains(&index)
					.then(|| old_trees.get_mut(index - old_range.start)?.take())
					.flatten()
					.unwrap_or_else(|| Tree::new(row.as_widget()));

				tree.diff(row.as_widget_mut());
				tree
			})
			.collect();
		state.rows = range.clone();

		let row_limits = layout::Limits::new(
			Size::new(0.0, virt.row_height),
			Size::new(viewport_width, virt.row_height),
		);
		let children = range
			.zip(virt.rows.iter_mut().zip(tree.children.iter_mut()))
			.map(|(index, (row, tree))| {
				row.as_widget_mut()
					.layout(tree, renderer, &row_limits)
					.move_to(Point::new(0.0, index as f32 * virt.row_height))
			})
			.collect();

		layout::Node::with_children(
			size,
			vec![layout::Node::with_children(
				Size::new(viewport_width, content_height),
				children,
			)],
		)
	}

	fn update(
		&mut self, tree: &mut Tree, event: &Event, layout: Layout<'_>, cursor: mouse::Cursor,
		renderer: &Renderer, shell: &mut Shell<'_, Message>, _viewport: &Rectangle,
	) {
		let state = tree.state.downcast_mut::<State>();
		let bounds = self.viewport_bounds(layout.bounds());
		let content_bounds = layout.child(0).bounds();
		let target = state.target(bounds, content_bounds);

		if !self.smooth_scroll {
			state.current = target;
			state.last_frame = None;
		} else if let Event::Window(iced::window::Event::RedrawRequested(now)) = event {
			if state.animate_towards(target, *now, self.scroll_duration) {
				shell.request_redraw();
			}
		} else if !state.is_at(target) {
			shell.request_redraw();
		}

		let geometry = self.scrollbar_geometry(layout.bounds(), content_bounds, state.current);
		state.handle_hovered = cursor.is_over(geometry.handle_bounds);

		let is_over_viewport = cursor.is_over(bounds);
		let is_over_track = cursor.is_over(geometry.track_bounds);
		let mut handled = false;

		match event {
			Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left))
			| Event::Touch(touch::Event::FingerPressed { .. })
				if geometry.max_scroll_y > 0.0 && state.handle_hovered =>
			{
				if let Some(position) = cursor.position() {
					state.interaction = ScrollbarInteraction::Dragging {
						grab_offset: position.y - geometry.handle_bounds.y,
					};
					state.handle_clicked = true;
					handled = true;
					shell.request_redraw();
					shell.capture_event();
				}
			}
			Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left))
			| Event::Touch(touch::Event::FingerPressed { .. })
				if geometry.max_scroll_y > 0.0 && is_over_track =>
			{
				if let Some(position) = cursor.position() {
					state.handle_clicked = true;
					state.set_target_y(
						geometry
							.scroll_for_handle_y(position.y - geometry.handle_bounds.height / 2.0),
					);
					if !self.smooth_scroll {
						state.sync_current(bounds, content_bounds);
					}
					handled = true;
					shell.request_redraw();
					shell.capture_event();

					if let Some(on_scroll) = &self.on_scroll {
						shell.publish(on_scroll());
					}
				}
			}
			Event::Mouse(mouse::Event::CursorMoved { position })
			| Event::Touch(touch::Event::FingerMoved { position, .. })
				if matches!(state.interaction, ScrollbarInteraction::Dragging { .. }) =>
			{
				let ScrollbarInteraction::Dragging { grab_offset } = state.interaction else {
					unreachable!();
				};
				state.set_target_y(geometry.scroll_for_handle_y(position.y - grab_offset));
				state.sync_current(bounds, content_bounds);
				handled = true;
				shell.request_redraw();
				shell.capture_event();

				if let Some(on_scroll) = &self.on_scroll {
					shell.publish(on_scroll());
				}
			}
			Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left))
			| Event::Touch(touch::Event::FingerLifted { .. } | touch::Event::FingerLost { .. })
				if state.handle_clicked =>
			{
				state.interaction = ScrollbarInteraction::None;
				state.handle_clicked = false;
				handled = true;
				shell.request_redraw();
				shell.capture_event();
			}
			Event::Mouse(mouse::Event::CursorLeft)
				if matches!(state.interaction, ScrollbarInteraction::Dragging { .. })
					|| state.handle_clicked =>
			{
				state.interaction = ScrollbarInteraction::None;
				state.handle_clicked = false;
				handled = true;
				shell.request_redraw();
				shell.capture_event();
			}
			Event::Mouse(mouse::Event::WheelScrolled { delta })
				if is_over_viewport || is_over_track =>
			{
				let delta = wheel_delta(*delta);
				operation::Scrollable::scroll_by(
					state,
					operation::scrollable::AbsoluteOffset {
						x: delta.x,
						y: delta.y,
					},
					bounds,
					content_bounds,
				);
				if !self.smooth_scroll {
					state.sync_current(bounds, content_bounds);
				}
				handled = true;
				shell.request_redraw();
				shell.capture_event();

				if let Some(on_scroll) = &self.on_scroll {
					shell.publish(on_scroll());
				}
			}
			Event::Touch(touch::Event::FingerMoved { id, .. })
				if state
					.touch
					.is_some_and(|touch| touch.finger == *id && touch.dragging) =>
			{
				if let Some(position) = cursor.position()
					&& let Some(touch) = &mut state.touch
				{
					let dy = touch.last.y - position.y;
					touch.last = position;
					self.touch_scroll_by(state, dy, bounds, content_bounds, shell);
				}
				handled = true;
				shell.capture_event();
			}
			Event::Touch(
				touch::Event::FingerLifted { id, .. } | touch::Event::FingerLost { id, .. },
			) if state.touch.is_some_and(|touch| touch.finger == *id) => {
				// The content already got a `FingerLost` when the drag started.
				if state.touch.take().is_some_and(|touch| touch.dragging) {
					handled = true;
					shell.capture_event();
				}
			}
			_ => (),
		}

		let current = state.current;
		let built_rows = state.rows.clone();
		let child_viewport = Rectangle {
			x: bounds.x + current.x,
			y: bounds.y + current.y,
			..bounds
		};

		if !handled {
			self.for_each_child_mut(&mut tree.children, layout, |child, tree, layout| {
				child.as_widget_mut().update(
					tree,
					event,
					layout,
					cursor + current,
					renderer,
					shell,
					&child_viewport,
				);
			});
		}

		// Touch scrolling is decided after the content saw the event, so taps
		// still reach it and a nested scrollable that captures the move wins.
		if !handled && let Event::Touch(touch_event) = event {
			let state = tree.state.downcast_mut::<State>();

			match *touch_event {
				touch::Event::FingerPressed { id, .. }
					if geometry.max_scroll_y > 0.0 && is_over_viewport =>
				{
					state.touch = cursor.position().map(|position| TouchScroll {
						finger: id,
						last: position,
						dragging: false,
					});
				}
				touch::Event::FingerMoved { id, position } => {
					if let Some(touch) = state.touch.filter(|t| t.finger == id && !t.dragging) {
						if shell.is_event_captured() {
							state.touch = None;
						} else if let Some(cursor_position) = cursor.position()
							&& (cursor_position.y - touch.last.y).abs() > TOUCH_SLOP
						{
							state.touch = Some(TouchScroll {
								last: cursor_position,
								dragging: true,
								..touch
							});
							self.touch_scroll_by(
								state,
								touch.last.y - cursor_position.y,
								bounds,
								content_bounds,
								shell,
							);

							// The touch is a scroll now, not a press on the content.
							let lost = Event::Touch(touch::Event::FingerLost { id, position });
							self.for_each_child_mut(
								&mut tree.children,
								layout,
								|child, tree, layout| {
									child.as_widget_mut().update(
										tree,
										&lost,
										layout,
										cursor + current,
										renderer,
										shell,
										&child_viewport,
									);
								},
							);
							shell.capture_event();
						}
					}
				}
				_ => {}
			}
		}

		// Re-materialize rows once the visible ones are no longer all built.
		if let Content::Virtual(virt) = &self.content {
			let visible = virt.visible_range(current.y, bounds.height, 0);

			if !visible.is_empty()
				&& (visible.start < built_rows.start || visible.end > built_rows.end)
			{
				shell.invalidate_layout();
			}

			if let Some(on_visible_rows) = &self.on_visible_rows {
				let state = tree.state.downcast_mut::<State>();
				if state.reported_visible.as_ref() != Some(&visible) {
					state.reported_visible = Some(visible.clone());
					shell.publish(on_visible_rows(visible));
				}
			}
		}
	}

	fn mouse_interaction(
		&self, tree: &Tree, layout: Layout<'_>, cursor: mouse::Cursor, viewport: &Rectangle,
		renderer: &Renderer,
	) -> mouse::Interaction {
		let state = tree.state.downcast_ref::<State>();
		let geometry =
			self.scrollbar_geometry(layout.bounds(), layout.child(0).bounds(), state.current);

		if state.handle_clicked {
			mouse::Interaction::Grabbing
		} else if geometry.max_scroll_y > 0.0
			&& (cursor.is_over(geometry.handle_bounds) || cursor.is_over(geometry.track_bounds))
		{
			mouse::Interaction::Pointer
		} else {
			let mut interaction = mouse::Interaction::default();
			self.for_each_child(&tree.children, layout, |child, tree, layout| {
				interaction = interaction.max(child.as_widget().mouse_interaction(
					tree,
					layout,
					cursor + state.current,
					viewport,
					renderer,
				));
			});
			interaction
		}
	}

	fn draw(
		&self, tree: &Tree, renderer: &mut Renderer, theme: &Theme, style: &renderer::Style,
		layout: Layout<'_>, cursor: mouse::Cursor, parent_viewport: &Rectangle,
	) {
		let state = tree.state.downcast_ref::<State>();
		let bounds = layout.bounds();

		let content_bounds = self.viewport_bounds(bounds);
		let full_content_bounds = layout.child(0).bounds();
		let geometry = self.scrollbar_geometry(bounds, full_content_bounds, state.current);

		neo_surface::draw(
			renderer,
			content_bounds,
			self.content_style.surface,
			self.content_style.surface.shadow_width,
			|_renderer| {},
		);

		// Layers don't inherit their parent's clip, so clip to the part that is
		// actually visible (e.g. when nested inside another scrollable).
		if let Some(clip_bounds) = content_bounds.intersection(parent_viewport) {
			let viewport = clip_bounds + state.current;

			renderer.with_layer(clip_bounds, |renderer| {
				renderer.with_translation(-state.current, |renderer| {
					self.for_each_child(&tree.children, layout, |child, tree, layout| {
						if layout.bounds().intersects(&viewport) {
							child
								.as_widget()
								.draw(tree, renderer, theme, style, layout, cursor, &viewport);
						}
					});
				});
			});
		}

		neo_surface::draw(
			renderer,
			geometry.track_bounds,
			self.track_style,
			0.0,
			|_renderer| {},
		);

		if geometry.max_scroll_y > 0.0 {
			let handle = self.handle_style;
			let shadow_offset = if state.handle_clicked {
				handle.shadow_width / 2.0
			} else {
				handle.shadow_width
			};

			let handle_shadow = Rectangle {
				x: geometry.handle_bounds.x + shadow_offset,
				y: geometry.handle_bounds.y + shadow_offset,
				width: geometry.handle_bounds.width,
				height: geometry.handle_bounds.height,
			};
			let handle_surface = Rectangle {
				x: geometry.handle_bounds.x,
				y: geometry.handle_bounds.y,
				width: geometry.handle_bounds.width,
				height: geometry.handle_bounds.height,
			};

			renderer.fill_quad(
				renderer::Quad {
					bounds: handle_shadow,
					border: iced::Border {
						radius: handle.radius.into(),
						..Default::default()
					},
					snap: true,
					..Default::default()
				},
				handle.border,
			);
			renderer.fill_quad(
				renderer::Quad {
					bounds: handle_surface,
					border: iced::Border {
						radius: handle.radius.into(),
						width: handle.border_width,
						color: handle.border,
					},
					snap: true,
					..Default::default()
				},
				handle.background,
			);
		}
	}
}

#[cfg(test)]
mod touch_tests {
	use iced::advanced::{Layout, Widget, layout, mouse, shell, widget::Tree};
	use iced::{Event, Point, Rectangle, Size, touch, window};

	use super::{NeoScrollable, State};
	use crate::widgets::neo_button;

	/// A 100x100 scrollable over a 1000px tall button publishing `1`. Each
	/// finger y is sent at x = 10 (press, moves..., lift); returns the scroll
	/// offset and the published messages.
	fn swipe(ys: &[f32]) -> (f32, Vec<u8>) {
		let mut scrollable = NeoScrollable::<u8, (), ()>::new(
			neo_button(iced::widget::Space::new().width(50).height(1000)).on_press(1),
		);
		let mut tree = Tree::new(&scrollable as &dyn Widget<u8, (), ()>);
		scrollable.diff(&mut tree);
		let node = scrollable.layout(
			&mut tree,
			&(),
			&layout::Limits::new(Size::ZERO, Size::new(100.0, 100.0)),
		);
		let mut bus = shell::Bus::new();
		let finger = touch::Finger(0);

		for (index, &y) in ys.iter().enumerate() {
			let position = Point::new(10.0, y);
			let event = if index == 0 {
				touch::Event::FingerPressed {
					id: finger,
					position,
				}
			} else if index == ys.len() - 1 {
				touch::Event::FingerLifted {
					id: finger,
					position,
				}
			} else {
				touch::Event::FingerMoved {
					id: finger,
					position,
				}
			};
			scrollable.update(
				&mut tree,
				&Event::Touch(event),
				Layout::new(&node),
				mouse::Cursor::Available(position),
				&(),
				&mut iced::advanced::Shell::new(&window::Headless, shell::Waker::noop(), &mut bus),
				&Rectangle::with_size(Size::new(100.0, 100.0)),
			);
		}

		let messages = bus.into_iter().collect();
		(tree.state.downcast_ref::<State>().current.y, messages)
	}

	#[test]
	fn tap_reaches_content() {
		assert_eq!(swipe(&[50.0, 52.0, 52.0]), (0.0, vec![1]));
	}

	#[test]
	fn drag_scrolls_and_cancels_content_press() {
		// 5px stays under the slop; then the content follows the finger.
		assert_eq!(swipe(&[50.0, 45.0, 20.0, 10.0, 10.0]), (40.0, vec![]));
	}

	#[test]
	fn drag_clamps_to_content() {
		assert_eq!(swipe(&[50.0, 70.0, 90.0, 90.0]).0, 0.0);
	}
}
