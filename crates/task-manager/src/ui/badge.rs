//! A name's first two letters in a box of a colour derived from the name, so
//! the same process or unit is recognisable everywhere.

use std::hash::{Hash, Hasher};

use iced::{
	Border, Color, Element, Font, Shadow, Vector,
	color::Oklch,
	font,
	widget::{container, text},
};
use neo_widgets::style::COLORS;
use rustc_hash::FxHasher;

/// How large an [`initials_badge`] is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BadgeSize {
	/// For table rows and lists, beside the name.
	Small,
	/// For headers, with a hard shadow.
	Large,
}

/// The [`initials`] of `name` on `name`'s colour.
pub fn initials_badge<'a, Message: 'a>(name: &str, size: BadgeSize) -> Element<'a, Message> {
	let color = color_hash(name);
	let initials = initials(name);

	let (side, text_size, font, padding, shadow) = match size {
		BadgeSize::Small => (
			24.0,
			12.0,
			Font::MONOSPACE.weight(font::Weight::Black),
			2.0,
			Shadow::default(),
		),
		BadgeSize::Large => (
			40.0,
			16.0,
			Font::DEFAULT.weight(font::Weight::Bold),
			0.0,
			Shadow {
				color: COLORS.border,
				offset: Vector::new(3.0, 3.0),
				blur_radius: 0.0,
			},
		),
	};

	container(text(initials).size(text_size).font(font).center())
		.style(move |_| container::Style {
			background: Some(color.into()),
			border: Border {
				color: COLORS.border,
				width: 2.0,
				radius: 3.0.into(),
			},
			shadow,
			..Default::default()
		})
		.padding(padding)
		.center(side)
		.into()
}

/// The first two letters or digits of `name`, upper-cased, skipping
/// punctuation, symbols and the like: `.pipewire-wrapped` is `PI`. One if
/// `name` has only one, `?` if it has none.
fn initials(name: &str) -> String {
	let initials: String = name
		.chars()
		.filter(|c| c.is_alphanumeric())
		// Upper-casing first, as it can make more than one character (`ß`).
		.flat_map(char::to_uppercase)
		.take(2)
		.collect();
	if initials.is_empty() {
		"?".to_string()
	} else {
		initials
	}
}

/// A stable pastel for `item`, like the neo decorative palette.
fn color_hash(item: impl Hash) -> Color {
	// Bright pastels (L ≈ 0.78–0.90, C ≈ 0.10–0.19), light enough for black
	// text and the black border. Chroma stays modest so `from_oklch`'s
	// per-channel clamping barely shifts out-of-gamut hues.
	const CHROMA: [f32; 3] = [0.10, 0.12, 0.14];
	const LIGHTNESS: [f32; 3] = [0.78, 0.82, 0.86];

	let mut hasher = FxHasher::with_seed(0);
	item.hash(&mut hasher);
	let hash = hasher.finish() as usize;

	// Prime modulus, so the hue doesn't correlate with the low bits used below.
	let hue = (hash % 359) as f32;
	let chroma = CHROMA[(hash / 360) % CHROMA.len()];
	let lightness = LIGHTNESS[(hash / 360 / CHROMA.len()) % LIGHTNESS.len()];

	Color::from_oklch(Oklch {
		l: lightness,
		c: chroma,
		// `from_oklch` takes the hue in radians.
		h: hue.to_radians(),
		a: 1.0,
	})
}

#[cfg(test)]
mod tests {
	use super::initials;

	#[test]
	fn initials_skip_punctuation() {
		assert_eq!(initials(".pipewire-wrapped"), "PI");
		assert_eq!(initials("-.slice"), "SL");
		assert_eq!(initials("kworker/0:1"), "KW");
		assert_eq!(initials("a-b"), "AB");
		assert_eq!(initials("[kthreadd]"), "KT");
	}

	#[test]
	fn initials_of_short_names() {
		assert_eq!(initials("X"), "X");
		assert_eq!(initials(".x"), "X");
		assert_eq!(initials("-"), "?");
		assert_eq!(initials(""), "?");
	}

	#[test]
	fn initials_of_unicode_names() {
		assert_eq!(initials("éa"), "ÉA");
		// The combining accent is not alphanumeric.
		assert_eq!(initials("e\u{301}a"), "EA");
		assert_eq!(initials("ßa"), "SS");
		assert_eq!(initials("日本語"), "日本");
		assert_eq!(initials("🎵music"), "MU");
		assert_eq!(initials("٣x"), "٣X");
	}
}
