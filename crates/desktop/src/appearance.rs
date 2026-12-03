//! Preferences and resolved colors for the desktop interface.
use gpui::{App, Context, Global, Rgba, Subscription, WindowAppearance, rgb};
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(default, rename_all = "camelCase")]
pub(super) struct AppearanceSettings {
    pub language: UiLanguage,
    pub theme: UiTheme,
}

struct UiStyle {
    language: Language,
    palette: Palette,
}

impl Global for UiStyle {}

impl AppearanceSettings {
    pub fn apply(self, appearance: WindowAppearance, cx: &mut App) {
        cx.set_global(UiStyle {
            language: self.language.resolve(),
            palette: self.theme.palette(appearance),
        });
    }
}

pub(super) fn language(cx: &App) -> Language {
    cx.global::<UiStyle>().language
}

pub(super) fn colors(cx: &App) -> Palette {
    cx.global::<UiStyle>().palette
}

pub(super) fn observe_style<T: 'static>(cx: &mut Context<T>) -> Subscription {
    cx.observe_global::<UiStyle>(|_, cx| cx.notify())
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) enum UiLanguage {
    #[default]
    System,
    English,
    French,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Language {
    English,
    French,
}

impl UiLanguage {
    pub fn resolve(self) -> Language {
        match self {
            Self::System => preferred_language(sys_locale::get_locales()),
            Self::English => Language::English,
            Self::French => Language::French,
        }
    }
}

impl Language {
    pub fn pick<T>(self, english: T, french: T) -> T {
        match self {
            Self::English => english,
            Self::French => french,
        }
    }
}

fn preferred_language(locales: impl IntoIterator<Item = String>) -> Language {
    for locale in locales {
        let primary = locale
            .split(['-', '_', '.', '@'])
            .next()
            .unwrap_or_default();
        if primary.eq_ignore_ascii_case("fr") {
            return Language::French;
        }
        if primary.eq_ignore_ascii_case("en") {
            return Language::English;
        }
    }
    Language::English
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) enum UiTheme {
    #[default]
    System,
    Light,
    Dark,
}

#[derive(Clone, Copy, Debug)]
pub(super) struct Palette {
    pub background: Rgba,
    pub text: Rgba,
    pub muted: Rgba,
    pub surface: Rgba,
    pub border: Rgba,
    pub accent: Rgba,
    pub accent_hover: Rgba,
    pub on_accent: Rgba,
    pub selected: Rgba,
    pub warning: Rgba,
}

impl UiTheme {
    pub fn native_override(self) -> Option<WindowAppearance> {
        match self {
            Self::System => None,
            Self::Light => Some(WindowAppearance::Light),
            Self::Dark => Some(WindowAppearance::Dark),
        }
    }

    pub fn palette(self, appearance: WindowAppearance) -> Palette {
        let dark = match self {
            Self::System => matches!(
                appearance,
                WindowAppearance::Dark | WindowAppearance::VibrantDark
            ),
            Self::Light => false,
            Self::Dark => true,
        };
        if dark {
            Palette {
                background: rgb(0x171e2b),
                text: rgb(0xf5f2ea),
                muted: rgb(0xb9c3d1),
                surface: rgb(0x242e3e),
                border: rgb(0x465368),
                accent: rgb(0xf5a27f),
                accent_hover: rgb(0xffba97),
                on_accent: rgb(0x202d45),
                selected: rgb(0x343e50),
                warning: rgb(0xf5b88d),
            }
        } else {
            Palette {
                background: rgb(0xf8f6f1),
                text: rgb(0x202d45),
                muted: rgb(0x546273),
                surface: rgb(0xfffdfa),
                border: rgb(0xd5d7d6),
                accent: rgb(0x9c432e),
                accent_hover: rgb(0x823321),
                on_accent: rgb(0xffffff),
                selected: rgb(0xf4e3d8),
                warning: rgb(0x89452e),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn system_language_uses_the_first_supported_preference() {
        let locales = |values: &[&str]| {
            values
                .iter()
                .map(|value| (*value).to_owned())
                .collect::<Vec<_>>()
        };
        assert_eq!(preferred_language(locales(&["fr-FR"])), Language::French);
        assert_eq!(
            preferred_language(locales(&["fr_CA.UTF-8"])),
            Language::French
        );
        assert_eq!(
            preferred_language(locales(&["de-DE", "en-US", "fr-FR"])),
            Language::English
        );
        assert_eq!(
            preferred_language(locales(&["de-DE", "fr-CA"])),
            Language::French
        );
        assert_eq!(preferred_language(locales(&["de-DE"])), Language::English);
        assert_eq!(UiLanguage::English.resolve(), Language::English);
        assert_eq!(UiLanguage::French.resolve(), Language::French);
    }

    #[test]
    fn system_theme_tracks_appearance_and_explicit_choice_takes_precedence() {
        let light = UiTheme::Light.palette(WindowAppearance::Dark).background;
        let dark = UiTheme::Dark.palette(WindowAppearance::Light).background;
        assert_ne!(light, dark);
        assert_eq!(
            UiTheme::System
                .palette(WindowAppearance::VibrantDark)
                .background,
            dark
        );
        assert_eq!(
            UiTheme::System
                .palette(WindowAppearance::VibrantLight)
                .background,
            light
        );
    }
}
