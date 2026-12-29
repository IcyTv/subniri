//! A table: a header of column titles over a virtual list of rows, in a
//! card. Columns can be resized by dragging their titles' right edges and
//! sorted by clicking them; when they are wider than the table, the rows
//! scroll sideways together.
use std::{marker::PhantomData, ops::Range, rc::Rc};

use iced::{
	Alignment, Color, Element, Length, Padding, Task, font, mouse,
	widget::{Container, Id, Row, column, container, mouse_area, row, space, stack, svg, text},
};

use super::{
	neo_card, neo_horizontal_scroll, neo_virtual_list, resize_edge, scroll_range_into_view, shift_x,
};
use crate::{phosphor_icon, style::COLORS};

/// Horizontal padding inside header and row cells, so their contents line up.
pub const CELL_PADDING_X: f32 = 12.0;
/// Thickness of the lines between columns and rows.
const DIVIDER_WIDTH: f32 = 2.0;
const DEFAULT_HEADER_HEIGHT: f32 = 40.0;
const DEFAULT_ROW_HEIGHT: f32 = 36.0;

/// The columns of a [`neo_table`], usually a fieldless enum.
pub trait TableColumn: Copy + PartialEq + 'static {
	/// Every column, in the order they are shown.
	const ALL: &'static [Self];

	fn title(self) -> &'static str;

	/// Width before the user resizes the column, in pixels.
	fn default_width(self) -> f32;

	/// The narrowest the column can be resized to.
	fn min_width(self) -> f32 {
		64.0
	}

	/// Horizontal alignment of the column's title and cells.
	fn alignment(self) -> Alignment {
		Alignment::Start
	}
}

fn index_of<C: TableColumn>(column: C) -> usize {
	C::ALL
		.iter()
		.position(|&c| c == column)
		.expect("`TableColumn::ALL` holds every column")
}

/// Each column's width, as set by the user.
#[derive(Debug, Clone)]
pub struct ColumnWidths<C> {
	widths: Vec<f32>,
	columns: PhantomData<fn() -> C>,
}

impl<C: TableColumn> Default for ColumnWidths<C> {
	fn default() -> Self {
		Self {
			widths: C::ALL.iter().map(|c| c.default_width()).collect(),
			columns: PhantomData,
		}
	}
}

impl<C: TableColumn> ColumnWidths<C> {
	pub fn get(&self, column: C) -> f32 {
		self.widths[index_of(column)]
	}

	/// Sets `column`'s width, but no narrower than its minimum.
	pub fn set(&mut self, column: C, width: f32) {
		self.widths[index_of(column)] = width.max(column.min_width());
	}

	/// What the columns need side by side; wider rows scroll.
	pub fn total(&self) -> f32 {
		self.widths.iter().sum()
	}

	pub fn length(&self, column: C) -> Length {
		Length::Fixed(self.get(column))
	}

	/// How wide rows are at least: the columns, and the divider that closes
	/// the last one.
	fn row_width(&self) -> f32 {
		self.total() + DIVIDER_WIDTH
	}
}

/// One row of a [`neo_table`].
pub struct TableRow<'a, C, Message> {
	content: RowContent<'a, Message>,
	on_press: Option<Message>,
	selected: bool,
	rule_below: bool,
	columns: PhantomData<fn() -> C>,
}

enum RowContent<'a, Message> {
	Cells(Vec<Element<'a, Message>>),
	Span(Element<'a, Message>),
}

impl<'a, C: TableColumn, Message> TableRow<'a, C, Message> {
	/// A row of cells, one per column, made by `cell`. Each is centered
	/// vertically, aligned like its column and clipped to it.
	pub fn cells(cell: impl FnMut(C) -> Element<'a, Message>) -> Self {
		Self::new(RowContent::Cells(
			C::ALL.iter().copied().map(cell).collect(),
		))
	}

	/// A row that spans the table's visible width rather than its columns,
	/// such as a section header. Ruled below by default.
	pub fn span(content: impl Into<Element<'a, Message>>) -> Self {
		Self::new(RowContent::Span(content.into())).rule_below(true)
	}

	fn new(content: RowContent<'a, Message>) -> Self {
		Self {
			content,
			on_press: None,
			selected: false,
			rule_below: false,
			columns: PhantomData,
		}
	}

	/// Sends `message` when the row is clicked. Widgets in the row that
	/// handle their own clicks get them first.
	pub fn on_press(mut self, message: Message) -> Self {
		self.on_press = Some(message);
		self
	}

	/// Highlights the row.
	pub fn selected(mut self, selected: bool) -> Self {
		self.selected = selected;
		self
	}

	/// Draws the line below the row in the border color, like the one under
	/// the header, rather than as a faint divider.
	pub fn rule_below(mut self, rule: bool) -> Self {
		self.rule_below = rule;
		self
	}
}

/// A table of `rows` rows, made by `row` from their index as they scroll into
/// view, with columns `widths` wide.
pub fn neo_table<'a, C: TableColumn, Message: Clone + 'a>(
	widths: &'a ColumnWidths<C>, rows: usize, row: impl Fn(usize) -> TableRow<'a, C, Message> + 'a,
) -> NeoTable<'a, C, Message> {
	NeoTable {
		widths,
		rows,
		row: Box::new(row),
		row_height: DEFAULT_ROW_HEIGHT,
		header_height: DEFAULT_HEADER_HEIGHT,
		subtitle: None,
		sort: None,
		on_sort: None,
		on_resize: None,
		scroll_x: None,
		on_visible_rows: None,
		id: None,
	}
}

/// Scrolls the table with the id `table` just enough to show its row
/// `index`, if it isn't already. `row_height` as given to
/// [`NeoTable::row_height`].
pub fn scroll_row_into_view<T: Send + 'static>(
	table: impl Into<Id>, index: usize, row_height: f32,
) -> Task<T> {
	scroll_range_into_view(table, index as f32 * row_height, row_height)
}

type ScrollX<'a, Message> = (f32, Box<dyn Fn(f32) -> Message + 'a>);

pub struct NeoTable<'a, C, Message> {
	widths: &'a ColumnWidths<C>,
	rows: usize,
	row: Box<dyn Fn(usize) -> TableRow<'a, C, Message> + 'a>,
	row_height: f32,
	header_height: f32,
	subtitle: Option<Box<dyn Fn(C) -> Option<String> + 'a>>,
	sort: Option<(C, bool)>,
	on_sort: Option<Box<dyn Fn(C) -> Message + 'a>>,
	on_resize: Option<Rc<dyn Fn(C, f32) -> Message + 'a>>,
	scroll_x: Option<ScrollX<'a, Message>>,
	on_visible_rows: Option<Box<dyn Fn(Range<usize>) -> Message + 'a>>,
	id: Option<Id>,
}

impl<'a, C: TableColumn, Message: Clone + 'a> NeoTable<'a, C, Message> {
	/// Height of every row, including the line below it.
	pub fn row_height(mut self, height: f32) -> Self {
		self.row_height = height;
		self
	}

	pub fn header_height(mut self, height: f32) -> Self {
		self.header_height = height;
		self
	}

	/// Text under a column's title, such as a total.
	pub fn subtitle(mut self, subtitle: impl Fn(C) -> Option<String> + 'a) -> Self {
		self.subtitle = Some(Box::new(subtitle));
		self
	}

	/// Marks `column` as the one sorted by, with an arrow for the direction.
	pub fn sorted(mut self, column: C, descending: bool) -> Self {
		self.sort = Some((column, descending));
		self
	}

	/// Makes the titles clickable, sending `on_sort` with their column.
	pub fn on_sort(mut self, on_sort: impl Fn(C) -> Message + 'a) -> Self {
		self.on_sort = Some(Box::new(on_sort));
		self
	}

	/// Makes the columns resizable by dragging their titles' right edges;
	/// `on_resize` gets the width asked for, which [`ColumnWidths::set`]
	/// keeps above the column's minimum.
	pub fn on_resize(mut self, on_resize: impl Fn(C, f32) -> Message + 'a) -> Self {
		self.on_resize = Some(Rc::new(on_resize));
		self
	}

	/// Scrolls the columns sideways to `offset` when they are wider than the
	/// table; the wheel and the scrollbar send `on_scroll` with a new one.
	/// Without this, columns that don't fit are cut off.
	pub fn scroll_x(mut self, offset: f32, on_scroll: impl Fn(f32) -> Message + 'a) -> Self {
		self.scroll_x = Some((offset, Box::new(on_scroll)));
		self
	}

	/// For [`scroll_row_into_view`].
	pub fn id(mut self, id: impl Into<Id>) -> Self {
		self.id = Some(id.into());
		self
	}

	/// Sends the indices of the rows on screen when they change.
	pub fn on_visible_rows(
		mut self, on_visible_rows: impl Fn(Range<usize>) -> Message + 'a,
	) -> Self {
		self.on_visible_rows = Some(Box::new(on_visible_rows));
		self
	}
}

impl<'a, C: TableColumn, Message: Clone + 'a> From<NeoTable<'a, C, Message>>
	for Element<'a, Message>
{
	fn from(table: NeoTable<'a, C, Message>) -> Self {
		let NeoTable {
			widths,
			rows,
			row: row_view,
			row_height,
			header_height,
			subtitle,
			sort,
			on_sort,
			on_resize,
			scroll_x,
			on_visible_rows,
			id,
		} = table;
		let offset = scroll_x.as_ref().map_or(0.0, |(offset, _)| *offset);

		let mut list = neo_virtual_list(rows, row_height, move |index| {
			let TableRow {
				content,
				on_press,
				selected,
				rule_below,
				..
			} = row_view(index);
			let content: Element<'a, Message> = match content {
				// The rows of cells scroll sideways together.
				RowContent::Cells(cells_) => {
					shift_x(widths.row_width(), offset, cells(widths, cells_, true))
				}
				// Spans cover the visible width.
				RowContent::Span(content) => content,
			};
			let content = container(content)
				.width(Length::Fill)
				.height(Length::Fill)
				.style(move |_| container::Style {
					background: selected.then(|| COLORS.decorative.blue90.into()),
					..Default::default()
				});
			let content: Element<'a, Message> = match on_press {
				Some(message) => mouse_area(content)
					.on_press(message)
					.interaction(mouse::Interaction::Pointer)
					.into(),
				None => content.into(),
			};
			let line = filled(if rule_below {
				COLORS.border
			} else {
				COLORS.separator
			});
			column![content, line.width(Length::Fill).height(DIVIDER_WIDTH)].into()
		});
		if let Some(on_visible_rows) = on_visible_rows {
			list = list.on_visible_rows(on_visible_rows);
		}
		if let Some(id) = id {
			list = list.id(id);
		}
		// The list always reserves room for its scrollbar; the header
		// reserves the same so the columns line up.
		let gutter = list.gutter_width();

		let header = header(
			widths,
			header_height,
			gutter,
			offset,
			sort,
			subtitle.as_deref(),
			on_sort.as_deref(),
			on_resize,
		);
		let content = column![
			header,
			filled(COLORS.border)
				.height(DIVIDER_WIDTH)
				.width(Length::Fill),
			list,
		];
		let content: Element<'a, Message> = match scroll_x {
			Some((offset, on_scroll)) => {
				neo_horizontal_scroll(widths.row_width(), offset, on_scroll, content)
					.inset_right(gutter)
					.into()
			}
			None => content.into(),
		};
		neo_card(content)
			.width(Length::Fill)
			.height(Length::Fill)
			.padding(2.0)
			.into()
	}
}

/// The column titles, which sort by their column when clicked if sorting is
/// set up; the sorted one has an arrow showing the direction. Their right
/// edges can be dragged to resize the columns, if resizing is set up.
#[allow(clippy::too_many_arguments)]
fn header<'a, C: TableColumn, Message: Clone + 'a>(
	widths: &'a ColumnWidths<C>, height: f32, gutter: f32, scroll_x: f32, sort: Option<(C, bool)>,
	subtitle: Option<&dyn Fn(C) -> Option<String>>, on_sort: Option<&dyn Fn(C) -> Message>,
	on_resize: Option<Rc<dyn Fn(C, f32) -> Message + 'a>>,
) -> Element<'a, Message> {
	let titles = cells(
		widths,
		C::ALL.iter().map(|&column| {
			let title = text(column.title()).size(12.0).weight(font::Weight::Bold);
			let title: Element<'a, Message> = match sort {
				Some((sorted, descending)) if sorted == column => {
					let arrow = sort_arrow(descending);
					// The arrow goes on the side away from the alignment, so
					// the title stays in line with the cells below.
					match column.alignment() {
						Alignment::End => row![arrow, title],
						_ => row![title, arrow],
					}
					.spacing(4.0)
					.align_y(Alignment::Center)
					.into()
				}
				_ => title.into(),
			};
			let mut contents = column![title]
				.align_x(column.alignment())
				.width(Length::Fill);
			if let Some(subtitle) = subtitle.and_then(|subtitle| subtitle(column)) {
				contents = contents.push(
					text(subtitle)
						.size(12.0)
						.color(COLORS.text.scale_alpha(0.9)),
				);
			}
			let title = container(contents)
				.padding([8.0, CELL_PADDING_X])
				.height(Length::Fill)
				.center_y(Length::Fill);
			match on_sort {
				Some(on_sort) => mouse_area(title)
					.on_press(on_sort(column))
					.interaction(mouse::Interaction::Pointer)
					.into(),
				None => title.into(),
			}
		}),
		// The titles are padded and aligned above.
		false,
	);
	let mut header = stack![titles].height(Length::Fill);
	if let Some(on_resize) = on_resize {
		// Over the titles, so a press on an edge resizes rather than sorts.
		header = header.push(row(C::ALL.iter().map(|&column| {
			let on_resize = on_resize.clone();
			resize_edge(widths.length(column), move |width| on_resize(column, width))
		})));
	}
	container(shift_x(widths.row_width(), scroll_x, header))
		.padding(Padding::ZERO.right(gutter))
		.height(height)
		.into()
}

/// A row of `contents`, one per column, `widths` wide. With `fit`, each is
/// centered vertically, aligned like its column and clipped to it.
///
/// Space left over by rows wider than the columns goes after the last one,
/// rather than to a column: then resizing a column never moves the ones to
/// its left.
fn cells<'a, C: TableColumn, Message: 'a>(
	widths: &ColumnWidths<C>, contents: impl IntoIterator<Item = Element<'a, Message>>, fit: bool,
) -> Element<'a, Message> {
	let columns = C::ALL
		.iter()
		.zip(contents)
		.enumerate()
		.map(|(index, (&column, content))| {
			let content = if fit {
				// Clipped, so content too wide for a narrow column can't draw
				// over its neighbour.
				container(content)
					.center_y(Length::Fill)
					.align_x(column.alignment())
					.width(Length::Fill)
					.clip(true)
					.into()
			} else {
				content
			};
			column_slot(index, widths.length(column), content)
		});
	let rest = column_slot(C::ALL.len(), Length::Fill, space().into());
	Row::with_children(columns)
		.push(rest)
		.height(Length::Fill)
		.into()
}

/// One column of the header or of a row, `width` wide, with a divider on the
/// left of every column but the first. Sharing this keeps the header and the
/// rows aligned, and leaves no border next to the scrollbar.
fn column_slot<'a, Message: 'a>(
	index: usize, width: Length, content: Element<'a, Message>,
) -> Element<'a, Message> {
	let mut slot = row![].width(width);
	if index != 0 {
		slot = slot.push(
			filled(COLORS.separator)
				.width(DIVIDER_WIDTH)
				.height(Length::Fill),
		);
	}
	slot.push(content).into()
}

/// Shows which way the sorted column runs: down for descending.
fn sort_arrow<'a, Message: 'a>(descending: bool) -> Element<'a, Message> {
	let icon = if descending {
		phosphor_icon!("arrow-down", "bold")
	} else {
		phosphor_icon!("arrow-up", "bold")
	};
	svg(icon).width(12.0).height(12.0).into()
}

fn filled<'a, Message: 'a>(color: Color) -> Container<'a, Message> {
	container(space()).style(move |_| container::Style {
		background: Some(color.into()),
		..Default::default()
	})
}
