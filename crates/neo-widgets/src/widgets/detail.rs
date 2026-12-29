//! A labelled row: a bold label at the left and its value at the right.
use iced::{
	Alignment, Element, Font, Length, font,
	widget::{row, space, text},
};

const BOLD: Font = Font {
	weight: font::Weight::Bold,
	..Font::DEFAULT
};

/// `label` in bold at the left and `value` at the right, filling the width.
pub fn detail<'a, Message: 'a>(
	label: impl text::IntoFragment<'a>, value: impl Into<Element<'a, Message>>,
) -> Element<'a, Message> {
	row![
		text(label).size(12.0).font(BOLD),
		space::horizontal(),
		value.into()
	]
	.spacing(12.0)
	.align_y(Alignment::Center)
	.width(Length::Fill)
	.into()
}
