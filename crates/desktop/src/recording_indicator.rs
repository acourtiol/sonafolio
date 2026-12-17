use crate::{
    Reader,
    appearance::{Language, colors, language},
};
use gpui::{App, Context, Pixels, Point, Role, div, point, prelude::*, px, relative};
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Deserialize, Serialize)]
#[serde(default, rename_all = "camelCase")]
pub(super) struct IndicatorSettings {
    pub enabled: bool,
    pub show_level_meter: bool,
    pub show_session_name: bool,
    pub exclude_from_capture: bool,
    pub position: Option<IndicatorPosition>,
}

impl Default for IndicatorSettings {
    fn default() -> Self {
        Self {
            enabled: true,
            show_level_meter: true,
            show_session_name: false,
            exclude_from_capture: true,
            position: None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Deserialize, Serialize)]
pub(super) struct IndicatorPosition {
    x: f32,
    y: f32,
    #[serde(default)]
    display_id: Option<u64>,
}

impl IndicatorPosition {
    pub(super) fn from_window(window: &gpui::Window, cx: &App) -> Self {
        let origin = window.window_bounds().get_bounds().origin;
        Self {
            x: origin.x.into(),
            y: origin.y.into(),
            display_id: window.display(cx).map(|display| display.id().into()),
        }
    }

    pub(super) fn origin(self) -> Option<Point<Pixels>> {
        (self.x.is_finite() && self.y.is_finite()).then(|| point(px(self.x), px(self.y)))
    }

    pub(super) fn display(self) -> Option<gpui::DisplayId> {
        self.display_id.map(gpui::DisplayId::new)
    }
}

pub(super) fn microphone_button(muted: bool, locale: Language) -> &'static str {
    if muted {
        locale.text("unmute-microphone")
    } else {
        locale.text("mute-microphone")
    }
}

pub(super) fn indicator_meter(
    id: &'static str,
    label: &str,
    level: u8,
    cx: &App,
) -> impl IntoElement {
    let palette = colors(cx);
    div()
        .id(id)
        .role(Role::Meter)
        .aria_label(format!("{label} {level}%"))
        .flex()
        .flex_1()
        .items_center()
        .gap_2()
        .text_xs()
        .text_color(palette.muted)
        .child(label.to_owned())
        .child(
            div()
                .flex_1()
                .h_1()
                .rounded_full()
                .bg(palette.selected)
                .child(
                    div()
                        .w(relative(f32::from(level) / 100.))
                        .h_full()
                        .rounded_full()
                        .bg(palette.accent),
                ),
        )
}

impl Reader {
    pub(super) fn render_indicator_settings(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let locale = language(cx);
        let heading = locale.text("floating-recording-controls");
        let settings = self.recording_indicator;
        let controls = div()
            .flex()
            .flex_wrap()
            .gap_3()
            .child(crate::controls::switch(
                "indicator-enabled",
                locale.text("show-while-recording"),
                settings.enabled,
                |reader, checked, cx| {
                    reader.change_indicator(|settings| settings.enabled = checked, cx)
                },
                cx,
            ));
        let mut controls = controls
            .child(crate::controls::switch(
                "indicator-levels",
                locale.text("audio-levels"),
                settings.show_level_meter,
                |reader, checked, cx| {
                    reader.change_indicator(|settings| settings.show_level_meter = checked, cx)
                },
                cx,
            ))
            .child(crate::controls::switch(
                "indicator-name",
                locale.text("recording-name"),
                settings.show_session_name,
                |reader, checked, cx| {
                    reader.change_indicator(|settings| settings.show_session_name = checked, cx)
                },
                cx,
            ));
        if crate::window_privacy::available() {
            controls = controls.child(crate::controls::switch(
                "indicator-hide-in-share",
                locale.text("hide-in-screen-capture"),
                settings.exclude_from_capture,
                |reader, checked, cx| {
                    reader.change_indicator(|settings| settings.exclude_from_capture = checked, cx)
                },
                cx,
            ));
        }
        div()
            .flex()
            .flex_col()
            .gap_2()
            .child(
                div()
                    .id("indicator-settings")
                    .role(Role::Heading)
                    .aria_level(3)
                    .aria_label(heading)
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .child(heading),
            )
            .child(controls)
    }

    fn change_indicator(
        &mut self,
        change: impl FnOnce(&mut IndicatorSettings),
        cx: &mut Context<Self>,
    ) {
        let previous = self.recording_indicator;
        change(&mut self.recording_indicator);
        let exclude = self.recording_indicator.exclude_from_capture;
        if crate::window_privacy::available()
            && exclude != previous.exclude_from_capture
            && let Err(error) =
                self.apply_companion_capture_privacy(self.exclude_app_windows_from_capture, cx)
        {
            self.recording_indicator = previous;
            self.status = language(cx).message(
                "could-not-change-protection-for-the-floating",
                &[("error", (error).to_string())],
            );
            cx.notify();
            return;
        }
        self.save_preferences();
        cx.notify();
    }
}
