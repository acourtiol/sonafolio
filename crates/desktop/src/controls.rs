use crate::{Reader, appearance::colors};
use gpui::{Context, SharedString, div, prelude::*, px};

mod select;
pub(crate) use select::{Select, select};

pub(super) fn meeting_languages() -> Vec<(sonafolio_languages::Language, SharedString)> {
    let mut languages = sonafolio_languages::ALL.to_vec();
    languages.sort_unstable_by_key(|language| language.name);
    languages
        .into_iter()
        .map(|language| {
            let label = if language.name == language.native_name {
                format!("{} ({})", language.name, language.code)
            } else {
                format!(
                    "{} / {} ({})",
                    language.name, language.native_name, language.code
                )
            };
            (language, label.into())
        })
        .collect()
}

/// Let the label wrap inside the padded control, including translated labels.
pub(super) fn action_label(text: impl Into<SharedString>) -> gpui::Div {
    div()
        .min_w_0()
        .max_w_full()
        .flex_shrink(1.)
        .whitespace_normal()
        .text_center()
        .text_size(px(14.))
        .line_height(px(19.))
        .child(text.into())
}

pub(super) fn metadata(values: Vec<String>, cx: &gpui::App) -> gpui::Div {
    let p = colors(cx);
    div()
        .flex()
        .min_w_0()
        .flex_wrap()
        .items_center()
        .gap_2()
        .text_color(p.muted)
        .text_size(px(13.))
        .line_height(px(18.))
        .children(
            values
                .into_iter()
                .filter(|v| !v.is_empty())
                .enumerate()
                .map(|(index, value)| {
                    div()
                        .min_w_0()
                        .max_w_full()
                        .when(index > 0, |item| {
                            item.pl_2().border_l_1().border_color(p.border)
                        })
                        .child(value)
                }),
        )
}

pub(super) fn section_title(id: &'static str, text: &'static str) -> impl IntoElement {
    div()
        .id(id)
        .role(gpui::Role::Heading)
        .aria_level(3)
        .aria_label(text)
        .text_size(px(19.))
        .line_height(px(25.))
        .font_weight(gpui::FontWeight::SEMIBOLD)
        .child(text)
}

/// Keep related actions on one baseline and wrap them on narrow windows.
pub(super) fn action_row() -> gpui::Div {
    div()
        .min_w_0()
        .max_w_full()
        .flex()
        .flex_wrap()
        .items_center()
        .gap_2()
}

pub(super) fn field(label: impl Into<SharedString>, control: impl IntoElement) -> gpui::Div {
    div()
        .w_full()
        .min_w_0()
        .flex()
        .flex_wrap()
        .items_center()
        .justify_between()
        .gap_2()
        .child(
            div()
                .text_size(px(14.))
                .font_weight(gpui::FontWeight::MEDIUM)
                .child(label.into()),
        )
        .child(control)
}

/// A controlled, branded switch for settings that take effect immediately.
pub(crate) fn switch<F>(
    id: impl Into<gpui::ElementId>,
    label: impl Into<SharedString>,
    checked: bool,
    on_change: F,
    cx: &mut Context<Reader>,
) -> impl IntoElement
where
    F: Fn(&mut Reader, bool, &mut Context<Reader>) + Clone + 'static,
{
    let label = label.into();
    let palette = colors(cx);
    let reader = cx.weak_entity();
    gpui_base::Switch::new(id)
        .checked(checked)
        .accessibility_label(label.clone())
        .on_change(move |checked, _, _, cx| {
            let _ = reader.update(cx, |reader, cx| on_change(reader, checked, cx));
        })
        .flex()
        .min_w_0()
        .max_w_full()
        .flex_shrink_0()
        .items_center()
        .gap_2()
        .min_h(px(32.))
        .rounded_md()
        .border_1()
        .border_color(gpui::transparent_black())
        .focus_visible(|style| style.border_color(palette.accent))
        .cursor_pointer()
        .text_sm()
        .text_color(palette.text)
        .child(
            div()
                .w(px(34.))
                .h(px(20.))
                .flex()
                .flex_shrink_0()
                .items_center()
                .justify_start()
                .when(checked, |track| track.justify_end())
                .px(px(3.))
                .rounded_full()
                .border_1()
                .border_color(if checked {
                    palette.accent
                } else {
                    palette.muted
                })
                .bg(if checked {
                    palette.accent
                } else {
                    palette.selected
                })
                .child(div().size(px(12.)).rounded_full().bg(if checked {
                    palette.on_accent
                } else {
                    palette.muted
                })),
        )
        .child(div().min_w_0().whitespace_normal().child(label))
}

pub(super) fn checkbox(
    id: impl Into<gpui::ElementId>,
    label: impl Into<SharedString>,
    checked: bool,
    toggle: impl Fn(&mut Reader, &mut Context<Reader>) + 'static,
    cx: &mut Context<Reader>,
) -> impl IntoElement {
    let label = label.into();
    let p = colors(cx);
    let reader = cx.weak_entity();
    gpui_base::Checkbox::new(id)
        .checked(checked)
        .accessibility_label(label.clone())
        .on_change(move |_, _, _, cx| {
            let _ = reader.update(cx, &toggle);
        })
        .flex()
        .items_center()
        .min_h(px(32.))
        .max_w_full()
        .min_w_0()
        .flex_shrink_0()
        .gap_2()
        .py_1()
        .rounded_md()
        .border_1()
        .border_color(gpui::transparent_black())
        .focus_visible(|style| style.border_color(p.accent))
        .cursor_pointer()
        .text_sm()
        .child(
            div()
                .size(px(17.))
                .flex_shrink_0()
                .flex()
                .items_center()
                .justify_center()
                .rounded_sm()
                .border_1()
                .border_color(if checked { p.accent } else { p.muted })
                .bg(if checked { p.accent } else { p.surface })
                .when(checked, |indicator| {
                    indicator.child(crate::workspace::glyph(
                        crate::workspace::icon!("check"),
                        12.,
                        p.on_accent,
                    ))
                }),
        )
        .child(div().min_w_0().flex_shrink(1.).child(label))
}

pub(super) fn radio(
    id: impl Into<gpui::ElementId>,
    label: impl Into<SharedString>,
    checked: bool,
    activate: impl Fn(&mut Reader, &mut Context<Reader>) + 'static,
    cx: &mut Context<Reader>,
) -> gpui_base::Radio {
    let label = label.into();
    let p = colors(cx);
    let reader = cx.weak_entity();
    gpui_base::Radio::new(id)
        .checked(checked)
        .accessibility_label(label.clone())
        .on_change(move |_, _, _, cx| {
            let _ = reader.update(cx, &activate);
        })
        .flex()
        .items_center()
        .gap_2()
        .min_h(px(34.))
        .min_w_0()
        .max_w_full()
        .flex_shrink_0()
        .px_2()
        .py_1()
        .rounded_md()
        .border_1()
        .border_color(gpui::transparent_black())
        .focus_visible(|style| style.border_color(p.accent))
        .hover(|style| style.bg(p.selected))
        .cursor_pointer()
        .text_sm()
        .child(
            div()
                .size(px(16.))
                .flex_shrink_0()
                .flex()
                .items_center()
                .justify_center()
                .rounded_full()
                .border_1()
                .border_color(if checked { p.accent } else { p.muted })
                .when(checked, |indicator| {
                    indicator.child(div().size(px(8.)).rounded_full().bg(p.accent))
                }),
        )
        .child(div().min_w_0().whitespace_normal().child(label))
}

pub(super) fn disclosure<F>(
    id: impl Into<gpui::ElementId>,
    label: &str,
    expanded: bool,
    activate: F,
    cx: &mut Context<Reader>,
) -> impl IntoElement
where
    F: Fn(&mut Reader, &mut Context<Reader>) + Clone + 'static,
{
    let label = gpui::SharedString::from(label.to_owned());
    let p = colors(cx);
    crate::workspace::action(id, label.to_string(), activate, cx)
        .aria_expanded(expanded)
        .w(px(320.))
        .max_w_full()
        .flex()
        .gap_3()
        .items_center()
        .justify_between()
        .px_4()
        .py_3()
        .border_1()
        .border_color(p.border)
        .rounded_md()
        .bg(p.surface)
        .hover(|style| style.bg(p.selected))
        .focus_visible(|style| style.border_color(p.accent))
        .child(
            div()
                .min_w_0()
                .whitespace_normal()
                .text_sm()
                .font_weight(gpui::FontWeight::SEMIBOLD)
                .child(label),
        )
        .child(
            div()
                .w(px(14.))
                .flex_shrink_0()
                .text_color(p.muted)
                .child(if expanded { "▾" } else { "▸" }),
        )
}

pub(super) fn download_progress(
    id: &'static str,
    label: &str,
    phase: String,
    bytes: Option<(u64, u64)>,
    cx: &Context<Reader>,
) -> gpui::Div {
    let p = colors(cx);
    let mut row = div()
        .flex_1()
        .min_w_0()
        .flex()
        .flex_col()
        .gap_2()
        .child(
            div()
                .font_weight(gpui::FontWeight::SEMIBOLD)
                .child(label.to_owned()),
        )
        .child(
            div()
                .id((id, 0usize))
                .role(gpui::Role::Status)
                .text_sm()
                .child(phase),
        );
    if let Some((received, total)) = bytes.filter(|(_, total)| *total > 0) {
        let fraction = (received.min(total) as f64 / total as f64) as f32;
        row = row.child(
            div()
                .id((id, 1usize))
                .role(gpui::Role::ProgressIndicator)
                .aria_label(label.to_owned())
                .aria_min_numeric_value(0.)
                .aria_max_numeric_value(100.)
                .aria_numeric_value(f64::from(fraction) * 100.)
                .w_full()
                .h(px(6.))
                .rounded_full()
                .bg(p.selected)
                .child(
                    div()
                        .w(gpui::relative(fraction))
                        .h_full()
                        .rounded_full()
                        .bg(p.accent),
                ),
        );
    }
    row
}

pub(crate) fn help(id: &'static str, text: &'static str, cx: &gpui::App) -> impl IntoElement {
    let p = colors(cx);
    gpui_base::Popover::new(id)
        .trigger_with(move |_, _, _| {
            gpui_base::Button::new((id, 0usize))
                .accessibility_label(text)
                .size(px(26.))
                .rounded_full()
                .border_1()
                .border_color(p.border)
                .flex()
                .items_center()
                .justify_center()
                .text_color(p.muted)
                .hover(|s| s.bg(p.selected))
                .focus_visible(|s| s.border_color(p.accent))
                .child("?")
                .into_any_element()
        })
        .content(move |_, _, _| {
            div()
                .w(px(270.))
                .rounded_md()
                .shadow_md()
                .p_3()
                .bg(p.surface)
                .text_color(p.text)
                .text_sm()
                .child(text)
        })
}
