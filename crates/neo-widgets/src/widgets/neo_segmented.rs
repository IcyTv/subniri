//! A group of joined buttons in one bordered strip, one of them selected.
use iced::{
	Alignment, Element, Font, Length, font,
	widget::{Row, button, container, space, text},
};

use super::neo_card;
use crate::style::COLORS;

const HEIGHT: f32 = 36.0;
const DIVIDER_WIDTH: f32 = 2.0;
const BOLD: Font = Font {
	weight: font::Weight::Bold,
	..Font::DEFAULT
};

/// A strip of `options`, the one at index `selected` in yellow (none if it is
/// out of range). Without [`NeoSegmented::on_select`] the options can't be
/// pressed.
pub fn neo_segmented<'a, Message: 'a>(
	options: impl IntoIterator<Item = impl text::IntoFragment<'a>>, selected: usize,
) -> NeoSegmented<'a, Message> {
	NeoSegmented {
		options: options.into_iter().map(|o| o.into_fragment()).collect(),
		selected,
		on_select: None,
	}
}

pub struct NeoSegmented<'a, Message> {
	options: Vec<text::Fragment<'a>>,
	selected: usize,
	on_select: Option<Box<dyn Fn(usize) -> Message + 'a>>,
}

impl<'a, Message> NeoSegmented<'a, Message> {
	/// Makes the options pressable: pressing one sends its index.
	pub fn on_select(mut self, on_select: impl Fn(usize) -> Message + 'a) -> Self {
		self.on_select = Some(Box::new(on_select));
		self
	}
}

impl<'a, Message: Clone + 'a> From<NeoSegmented<'a, Message>> for Element<'a, Message> {
	fn from(segmented: NeoSegmented<'a, Message>) -> Self {
		let NeoSegmented {
			options,
			selected,
			on_select,
		} = segmented;
		let mut strip = Row::new().height(HEIGHT);
		for (i, option) in options.into_iter().enumerate() {
			if i > 0 {
				strip = strip.push(
					container(space())
						.width(DIVIDER_WIDTH)
						.height(Length::Fill)
						.style(|_| container::Style {
							background: Some(COLORS.border.into()),
							..Default::default()
						}),
				);
			}
			let on = i == selected;
			let option = button(
				text(option)
					.size(13.0)
					.font(BOLD)
					.height(Length::Fill)
					.align_y(Alignment::Center),
			)
			.padding([0.0, 12.0])
			.height(Length::Fill)
			.on_press_maybe(on_select.as_ref().map(|on_select| on_select(i)))
			.style(move |_, status| button::Style {
				background: Some(
					match (on, status) {
						(true, _) => COLORS.decorative.yellow,
						(false, button::Status::Hovered) => COLORS.decorative.yellow70,
						(false, _) => COLORS.white,
					}
					.into(),
				),
				text_color: COLORS.text,
				..button::Style::default()
			});
			strip = strip.push(option);
		}
		// Inset by the border, which the buttons' backgrounds would cover.
		neo_card(strip).pad_to_border().into()
	}
}

/// A [`neo_segmented`] over enum values: one option per value in `options`
/// (such as every variant), labelled by its [`Display`](std::fmt::Display),
/// with `selected` in yellow. Without [`NeoSegmentedEnum::on_select`] the
/// options can't be pressed.
pub fn neo_segmented_enum<'a, T, Message: 'a>(
	options: &'a [T], selected: T,
) -> NeoSegmentedEnum<'a, T, Message>
where
	T: Copy + PartialEq + std::fmt::Display + 'a,
{
	NeoSegmentedEnum {
		options,
		selected,
		on_select: None,
	}
}

pub struct NeoSegmentedEnum<'a, T, Message> {
	options: &'a [T],
	selected: T,
	on_select: Option<Box<dyn Fn(T) -> Message + 'a>>,
}

impl<'a, T, Message> NeoSegmentedEnum<'a, T, Message> {
	/// Makes the options pressable: pressing one sends its value.
	pub fn on_select(mut self, on_select: impl Fn(T) -> Message + 'a) -> Self {
		self.on_select = Some(Box::new(on_select));
		self
	}
}

impl<'a, T, Message: Clone + 'a> From<NeoSegmentedEnum<'a, T, Message>> for Element<'a, Message>
where
	T: Copy + PartialEq + std::fmt::Display + 'a,
{
	fn from(segmented: NeoSegmentedEnum<'a, T, Message>) -> Self {
		let NeoSegmentedEnum {
			options,
			selected,
			on_select,
		} = segmented;
		let index = options
			.iter()
			.position(|&option| option == selected)
			// Out of range: nothing is marked selected.
			.unwrap_or(options.len());
		let mut strip = neo_segmented(options.iter().map(ToString::to_string), index);
		if let Some(on_select) = on_select {
			strip = strip.on_select(move |index| on_select(options[index]));
		}
		strip.into()
	}
}
