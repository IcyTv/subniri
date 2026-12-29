//! A grid whose rows are as tall as their tallest item, with every item in a
//! row stretched to that height, like a CSS grid's default `align-items:
//! stretch`. Iced's own grid either forces a fixed cell height or leaves each
//! item at its own height.
use iced::{
	Element, Event, Length, Pixels, Rectangle, Size, Vector,
	advanced::{
		Layout, Shell, Widget, layout, mouse, overlay, renderer,
		widget::{Operation, Tree},
	},
};

pub fn stretch_grid<'a, Message, Theme, Renderer>(
	children: impl IntoIterator<Item = Element<'a, Message, Theme, Renderer>>,
) -> StretchGrid<'a, Message, Theme, Renderer> {
	StretchGrid {
		children: children.into_iter().collect(),
		columns: Columns::Amount(2),
		spacing: 0.0,
	}
}

#[must_use]
pub struct StretchGrid<'a, Message, Theme = iced::Theme, Renderer = iced::Renderer> {
	children: Vec<Element<'a, Message, Theme, Renderer>>,
	columns: Columns,
	spacing: f32,
}

#[derive(Debug, Clone, Copy)]
enum Columns {
	Amount(usize),
	/// As many columns as fit with none wider than this.
	MaxWidth(f32),
}

impl<'a, Message, Theme, Renderer> StretchGrid<'a, Message, Theme, Renderer> {
	/// A fixed number of columns.
	pub fn columns(mut self, columns: usize) -> Self {
		self.columns = Columns::Amount(columns.max(1));
		self
	}

	/// As many columns as needed to keep each no wider than `max_width`.
	pub fn fluid(mut self, max_width: impl Into<Pixels>) -> Self {
		self.columns = Columns::MaxWidth(max_width.into().0);
		self
	}

	/// The gap between items, both across and down.
	pub fn spacing(mut self, spacing: impl Into<Pixels>) -> Self {
		self.spacing = spacing.into().0;
		self
	}

	pub fn push(mut self, child: impl Into<Element<'a, Message, Theme, Renderer>>) -> Self {
		self.children.push(child.into());
		self
	}
}

impl<Message, Theme, Renderer> Widget<Message, Theme, Renderer>
	for StretchGrid<'_, Message, Theme, Renderer>
where
	Renderer: renderer::Renderer,
{
	fn size(&self) -> Size<Length> {
		Size::new(Length::Fill, Length::Shrink)
	}

	fn diff(&mut self, tree: &mut Tree) {
		tree.diff_children(&mut self.children);
	}

	fn layout(
		&mut self, tree: &mut Tree, renderer: &Renderer, limits: &layout::Limits,
	) -> layout::Node {
		let width = limits.max().width;
		if self.children.is_empty() || !width.is_finite() {
			return layout::Node::new(Size::new(0.0, 0.0));
		}

		let columns = match self.columns {
			Columns::Amount(amount) => amount,
			Columns::MaxWidth(max) => ((width + self.spacing) / (max + self.spacing))
				.ceil()
				.max(1.0) as usize,
		};
		let cell_width = ((width - self.spacing * (columns - 1) as f32) / columns as f32).max(0.0);
		let max_height = limits.max().height;

		let mut nodes = Vec::with_capacity(self.children.len());
		let mut y = 0.0;
		let rows = self
			.children
			.chunks_mut(columns)
			.zip(tree.children.chunks_mut(columns));
		for (row, (children, trees)) in rows.enumerate() {
			if row > 0 {
				y += self.spacing;
			}

			// Measure each item at its natural height...
			let measure = layout::Limits::new(
				Size::new(cell_width, 0.0),
				Size::new(cell_width, max_height),
			);
			let row_height = children
				.iter_mut()
				.zip(trees.iter_mut())
				.map(|(child, tree)| {
					child
						.as_widget_mut()
						.layout(tree, renderer, &measure)
						.size()
						.height
				})
				.fold(0.0, f32::max);

			// ...then lay every item out again at the tallest one's height.
			let stretch = layout::Limits::new(
				Size::new(cell_width, row_height),
				Size::new(cell_width, row_height),
			);
			for (column, (child, tree)) in children.iter_mut().zip(trees.iter_mut()).enumerate() {
				let x = column as f32 * (cell_width + self.spacing);
				nodes.push(
					child
						.as_widget_mut()
						.layout(tree, renderer, &stretch)
						.move_to((x, y)),
				);
			}
			y += row_height;
		}

		layout::Node::with_children(Size::new(width, y), nodes)
	}

	fn operate(
		&mut self, tree: &mut Tree, layout: Layout<'_>, renderer: &Renderer,
		operation: &mut dyn Operation,
	) {
		operation.container(None, layout.bounds());
		operation.traverse(&mut |operation| {
			self.children
				.iter_mut()
				.zip(&mut tree.children)
				.zip(layout.children())
				.for_each(|((child, state), layout)| {
					child
						.as_widget_mut()
						.operate(state, layout, renderer, operation);
				});
		});
	}

	fn update(
		&mut self, tree: &mut Tree, event: &Event, layout: Layout<'_>, cursor: mouse::Cursor,
		renderer: &Renderer, shell: &mut Shell<'_, Message>, viewport: &Rectangle,
	) {
		for ((child, tree), layout) in self
			.children
			.iter_mut()
			.zip(&mut tree.children)
			.zip(layout.children())
		{
			child
				.as_widget_mut()
				.update(tree, event, layout, cursor, renderer, shell, viewport);
		}
	}

	fn mouse_interaction(
		&self, tree: &Tree, layout: Layout<'_>, cursor: mouse::Cursor, viewport: &Rectangle,
		renderer: &Renderer,
	) -> mouse::Interaction {
		self.children
			.iter()
			.zip(&tree.children)
			.zip(layout.children())
			.map(|((child, tree), layout)| {
				child
					.as_widget()
					.mouse_interaction(tree, layout, cursor, viewport, renderer)
			})
			.max()
			.unwrap_or_default()
	}

	fn draw(
		&self, tree: &Tree, renderer: &mut Renderer, theme: &Theme, style: &renderer::Style,
		layout: Layout<'_>, cursor: mouse::Cursor, viewport: &Rectangle,
	) {
		for ((child, tree), layout) in self
			.children
			.iter()
			.zip(&tree.children)
			.zip(layout.children())
		{
			child
				.as_widget()
				.draw(tree, renderer, theme, style, layout, cursor, viewport);
		}
	}

	fn overlay<'b>(
		&'b mut self, tree: &'b mut Tree, layout: Layout<'b>, renderer: &Renderer,
		viewport: &Rectangle, translation: Vector,
	) -> Vec<overlay::Element<'b, Message, Theme, Renderer>> {
		overlay::from_children(
			&mut self.children,
			tree,
			layout,
			renderer,
			viewport,
			translation,
		)
	}
}

impl<'a, Message, Theme, Renderer> From<StretchGrid<'a, Message, Theme, Renderer>>
	for Element<'a, Message, Theme, Renderer>
where
	Message: 'a,
	Theme: 'a,
	Renderer: renderer::Renderer + 'a,
{
	fn from(grid: StretchGrid<'a, Message, Theme, Renderer>) -> Self {
		Self::new(grid)
	}
}
