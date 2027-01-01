//! Text roles for the desktop and floating companion. Set the weight explicitly
//! on controls and popovers because GPUI inherits it from the surrounding row.
use gpui::{FontWeight, Styled, px};

fn role<T: Styled>(element: T, size: f32, height: f32, weight: FontWeight) -> T {
    element
        .font_family("Instrument Sans")
        .text_size(px(size))
        .line_height(px(height))
        .font_weight(weight)
        .not_italic()
}

pub(super) fn page<T: Styled>(element: T) -> T {
    role(element, 24., 32., FontWeight::SEMIBOLD)
}

pub(super) fn section<T: Styled>(element: T) -> T {
    role(element, 19., 26., FontWeight::SEMIBOLD)
}

pub(super) fn group<T: Styled>(element: T) -> T {
    role(element, 16., 22., FontWeight::SEMIBOLD)
}

pub(super) fn body<T: Styled>(element: T) -> T {
    role(element, 15., 22., FontWeight::NORMAL)
}

pub(super) fn control<T: Styled>(element: T) -> T {
    role(element, 14., 20., FontWeight::MEDIUM)
}

pub(super) fn help<T: Styled>(element: T) -> T {
    role(element, 14., 20., FontWeight::NORMAL).whitespace_normal()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn help_resets_heading_and_emphasis_styles() {
        let mut trigger = help(group(gpui::div()).italic());
        let mut explanation = help(section(gpui::div()).truncate());
        for style in [trigger.text_style(), explanation.text_style()] {
            assert_eq!(style.font_weight, Some(FontWeight::NORMAL));
            assert_eq!(style.font_style, Some(gpui::FontStyle::Normal));
            assert_eq!(style.font_size, Some(px(14.).into()));
            assert_eq!(style.white_space, Some(gpui::WhiteSpace::Normal));
        }
    }
}
