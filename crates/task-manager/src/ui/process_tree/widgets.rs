//! The building blocks of the process table.

use human_bytes::human_bytes;
use iced::{
	Alignment, Element, Length, font, mouse,
	widget::{Text, container, mouse_area, row, svg, text},
};
use neo_widgets::{phosphor_icon, style::COLORS, widgets::CELL_PADDING_X};

use super::Message;
use crate::{
	apps::Category,
	ui::{BadgeSize, initials_badge},
};

/// Width of the fold toggle before tree names and section titles.
const TOGGLE_WIDTH: f32 = 18.0;

/// A full-width section header, such as "Apps (9)".
pub fn category<'a>(category: Category, processes: usize, collapsed: bool) -> Element<'a, Message> {
	container(
		row![
			caret(collapsed),
			text(format!("{} ({processes})", category.name()))
				.size(12.0)
				.weight(font::Weight::Bold),
		]
		.align_y(Alignment::Center),
	)
	.padding([0.0, CELL_PADDING_X])
	.center_y(Length::Fill)
	.width(Length::Fill)
	.style(|_| container::Style {
		background: Some(COLORS.decorative.pink90.into()),
		..Default::default()
	})
	.into()
}

/// The toggle that folds a tree row: given whether it is collapsed and the
/// message to send, or `None` for a row without children, which keeps the
/// toggle's room empty so names line up.
pub fn fold_toggle<'a>(toggle: Option<(bool, Message)>) -> Element<'a, Message> {
	let Some((collapsed, on_toggle)) = toggle else {
		return container("").width(TOGGLE_WIDTH).into();
	};
	mouse_area(caret(collapsed))
		.on_press(on_toggle)
		.interaction(mouse::Interaction::Pointer)
		.into()
}

/// Points right when collapsed, down when expanded.
fn caret<'a>(collapsed: bool) -> Element<'a, Message> {
	let icon = if collapsed {
		phosphor_icon!("caret-right", "bold")
	} else {
		phosphor_icon!("caret-down", "bold")
	};
	container(svg(icon).width(12.0).height(12.0))
		.center_x(TOGGLE_WIDTH)
		.center_y(Length::Fill)
		.into()
}

/// A process name with a colored badge of its first letters. The name is cut
/// off with an ellipsis where the cell is too narrow for it.
pub fn name(name: &str) -> Element<'_, Message> {
	name_with_width(name, Length::Shrink)
}

/// [`name`], with the name text `width` wide.
fn name_with_width(name: &str, width: Length) -> Element<'_, Message> {
	row![
		initials_badge(name, BadgeSize::Small),
		single_line(name).width(width)
	]
	.spacing(8.0)
	.height(Length::Fill)
	.align_y(Alignment::Center)
	.into()
}

/// A group of kernel threads: the family's badge and name, and how many
/// threads it has when there is more than one.
pub fn kernel_family(name: &str, count: usize) -> Element<'_, Message> {
	if count == 1 {
		return self::name(name);
	}
	// A row lays out its shrinking children first come, first served, so a
	// long shrinking name would take the count's room. Filling instead, the
	// name gets what is left after the count, which stays at the cell's end.
	row![
		name_with_width(name, Length::Fill),
		text(format!("({count})")).color(COLORS.text.scale_alpha(0.7)),
	]
	.spacing(6.0)
	.height(Length::Fill)
	.align_y(Alignment::Center)
	.into()
}

/// Text on one line, cut off with an ellipsis if it doesn't fit, rather than
/// wrapping or spilling into the next cell.
pub fn single_line<'a>(content: impl text::IntoFragment<'a>) -> Text<'a> {
	text(content)
		.wrapping(text::Wrapping::None)
		.ellipsis(text::Ellipsis::End)
}

/// A CPU percentage, tinted warmer the busier the process is.
pub fn cpu<'a>(cpu: f64) -> Element<'a, Message> {
	let color = match cpu {
		1.0..5.0 => COLORS.decorative.yellow90,
		5.0..15.0 => COLORS.decorative.yellow70,
		15.0..40.0 => COLORS.decorative.orange70,
		40.0.. => COLORS.feedback.danger50,
		_ => COLORS.white,
	};

	container(text(format!("{cpu:.01}%")))
		.style(move |_| container::Style {
			background: Some(color.into()),
			..Default::default()
		})
		.center_y(Length::Fill)
		.width(Length::Fill)
		.align_x(Alignment::End)
		.into()
}

pub fn memory<'a>(total: u64, memory: u64) -> Element<'a, Message> {
	let color = match (memory as f64 / total as f64) * 100.0 {
		0.5..2.0 => COLORS.decorative.yellow90,
		2.0..5.0 => COLORS.decorative.yellow70,
		5.0..15.0 => COLORS.decorative.orange70,
		15.0.. => COLORS.feedback.danger50,
		_ => COLORS.white,
	};

	container(text(human_bytes(memory as f64)))
		.style(move |_| container::Style {
			background: Some(color.into()),
			..Default::default()
		})
		.center_y(Length::Fill)
		.width(Length::Fill)
		.align_x(Alignment::End)
		.into()
}
