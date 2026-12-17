//! Presentation shared with the Chrome side panel. Capture state comes from the recorder.

use serde::Deserialize;
use std::{collections::BTreeMap, sync::OnceLock};

#[derive(Deserialize)]
pub(crate) struct Definition {
    pub(super) tabs: Vec<TabDefinition>,
    pub(super) icons: BTreeMap<String, String>,
    pub(crate) colors: Colors,
}

#[derive(Deserialize)]
pub(super) struct TabDefinition {
    pub id: super::view::Tab,
    pub icon: String,
    pub label: Label,
}

#[derive(Deserialize)]
pub(super) struct Label {
    pub en: String,
    pub fr: String,
}

#[derive(Deserialize)]
pub(crate) struct Colors {
    pub light: Theme,
    pub dark: Theme,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Theme {
    pub canvas: String,
    pub surface: String,
    pub ink: String,
    pub muted: String,
    pub line: String,
    pub action: String,
    pub on_action: String,
    pub selected: String,
    pub danger: String,
    pub sidebar: String,
    pub recording: String,
    pub action_hover: String,
    pub warning: String,
}

pub(crate) fn definition() -> &'static Definition {
    static DEFINITION: OnceLock<Definition> = OnceLock::new();
    DEFINITION.get_or_init(|| {
        serde_json::from_str(include_str!("../../../../browser/chrome/companion-ui.json"))
            .expect("bundled meeting companion presentation")
    })
}

pub(crate) fn color(hex: &str) -> gpui::Rgba {
    gpui::rgb(u32::from_str_radix(&hex[1..], 16).expect("bundled RGB color"))
}

pub(crate) fn icon(name: &str) -> &'static [u8] {
    definition().icons[name].as_bytes()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::companion::view::Tab;

    #[test]
    fn text_colors_remain_readable_across_shared_surfaces() {
        fn luminance(value: &str) -> f64 {
            let linear = |i| {
                let channel = f64::from(u8::from_str_radix(&value[i..i + 2], 16).unwrap()) / 255.;
                if channel <= 0.04045 {
                    channel / 12.92
                } else {
                    ((channel + 0.055) / 1.055).powf(2.4)
                }
            };
            0.2126 * linear(1) + 0.7152 * linear(3) + 0.0722 * linear(5)
        }
        let check = |a: &str, b: &str| {
            let x = luminance(a) + 0.05;
            let y = luminance(b) + 0.05;
            assert!(x.max(y) / x.min(y) >= 4.5, "{a} against {b}");
        };
        let colors = &definition().colors;
        for theme in [&colors.light, &colors.dark] {
            for surface in [
                &theme.canvas,
                &theme.sidebar,
                &theme.surface,
                &theme.selected,
            ] {
                for text in [&theme.ink, &theme.muted, &theme.action] {
                    check(text, surface);
                }
            }
            check(&theme.on_action, &theme.action);
            check(&theme.on_action, &theme.action_hover);
        }
    }

    #[test]
    fn shared_companion_assets_match_the_native_controls() {
        let definition = definition();
        let tabs = [
            Tab::Notes,
            Tab::Prep,
            Tab::Transcript,
            Tab::Summary,
            Tab::Ask,
        ];
        assert!(definition.tabs.iter().map(|tab| tab.id).eq(tabs));
        for tab in &definition.tabs {
            assert!(!tab.label.en.is_empty() && !tab.label.fr.is_empty());
            assert!(!icon(&tab.icon).is_empty());
        }
        for name in ["check", "pause", "record", "resume", "stop", "show", "hide"] {
            assert!(!icon(name).is_empty());
        }
        for svg in definition.icons.values() {
            assert!(svg.starts_with("<svg ") && svg.contains("stroke=\"black\""));
        }
        for theme in [&definition.colors.light, &definition.colors.dark] {
            for value in [
                &theme.canvas,
                &theme.surface,
                &theme.ink,
                &theme.muted,
                &theme.line,
                &theme.action,
                &theme.on_action,
                &theme.selected,
                &theme.danger,
                &theme.recording,
                &theme.sidebar,
                &theme.action_hover,
                &theme.warning,
            ] {
                assert!(value.starts_with('#') && value.len() == 7);
                let _ = color(value);
            }
        }
    }
}
