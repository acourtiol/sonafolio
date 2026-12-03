use crate::{
    Reader,
    appearance::language,
    button,
    recording::{AudioPreference, render_audio_preference},
    settings::option,
};
use gpui::{Context, Role, div, prelude::*};
use localscribe_speech::catalog::{LanguagePreference, Priority};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

#[derive(Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct ConsentNotice {
    acknowledged_at_utc: String,
    app_version: String,
}

#[derive(Default)]
pub(super) struct Onboarding {
    pub requested: Option<PathBuf>,
    language: LanguagePreference,
    priority: Priority,
    meeting_audio: AudioPreference,
}

pub(super) fn first_run() -> bool {
    crate::preferences::preference_file()
        .and_then(|path| std::fs::symlink_metadata(path).err())
        .is_some_and(|error| error.kind() == std::io::ErrorKind::NotFound)
}

impl Reader {
    pub(super) fn render_onboarding(
        &self,
        draft: &Onboarding,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let locale = language(cx);
        let heading = locale.pick("Before you record", "Avant d’enregistrer");
        let mut languages = div().flex().flex_wrap().gap_2();
        for (index, (choice, label)) in [
            (
                LanguagePreference::Detect,
                locale.pick("Multiple languages", "Plusieurs langues"),
            ),
            (
                LanguagePreference::English,
                locale.pick("English only", "Anglais uniquement"),
            ),
            (
                LanguagePreference::French,
                locale.pick("French only", "Français uniquement"),
            ),
        ]
        .into_iter()
        .enumerate()
        {
            languages = languages.child(option(
                ("welcome-language", index),
                label,
                choice == draft.language,
                move |reader, cx| {
                    if let Some(draft) = &mut reader.onboarding {
                        draft.language = choice;
                        cx.notify();
                    }
                },
                cx,
            ));
        }
        let mut priorities = div().flex().flex_wrap().gap_2();
        for (index, (choice, label)) in [
            (Priority::Balanced, locale.pick("Balanced", "Équilibré")),
            (Priority::Speed, locale.pick("Faster", "Plus rapide")),
            (
                Priority::Detail,
                locale.pick("More detail", "Plus détaillé"),
            ),
        ]
        .into_iter()
        .enumerate()
        {
            priorities = priorities.child(option(
                ("welcome-priority", index),
                label,
                choice == draft.priority,
                move |reader, cx| {
                    if let Some(draft) = &mut reader.onboarding {
                        draft.priority = choice;
                        cx.notify();
                    }
                },
                cx,
            ));
        }
        div().id("onboarding").flex().flex_col().min_h_0().overflow_y_scroll().gap_4()
            .child(div().id("onboarding-heading").role(Role::Heading).aria_level(2)
                .aria_label(heading).text_2xl().child(heading))
            .child(locale.pick(
                "LocalScribe saves the sources you choose to record on this computer. You decide when to share a notebook or connect a remote service. Let participants know when you record them.",
                "LocalScribe enregistre sur cet ordinateur les sources que vous sélectionnez. Vous choisissez quand partager un carnet ou connecter un service distant. Informez les participants lorsque vous les enregistrez.",
            ))
            .child(div().flex().flex_col().gap_2()
                .child(locale.pick("Languages you record", "Langues des enregistrements"))
                .child(languages))
            .child(div().flex().flex_col().gap_2()
                .child(locale.pick("Transcription preference", "Préférence de transcription"))
                .child(priorities)
                .child(div().text_sm().child(locale.pick(
                    "Automatic uses these preferences and your hardware to recommend a model.",
                    "La sélection automatique tient compte de vos préférences et de votre matériel pour recommander un modèle.",
                ))))
            .child(render_audio_preference(
                "welcome-meeting-audio",
                draft.meeting_audio,
                |reader, choice, cx| {
                    if let Some(draft) = &mut reader.onboarding {
                        draft.meeting_audio = choice;
                        cx.notify();
                    }
                },
                cx,
            ))
            .child(div().flex().flex_wrap().gap_2()
                .child(button(
                    "welcome-continue",
                    locale.pick("I understand, continue", "J’ai compris, continuer").into(),
                    Reader::finish_onboarding,
                    cx,
                ))
                .child(button(
                    "welcome-decline",
                    locale.pick("Decline and quit", "Refuser et quitter").into(),
                    |_, cx| cx.quit(),
                    cx,
                )))
    }

    fn finish_onboarding(&mut self, cx: &mut Context<Self>) {
        let Some(draft) = self.onboarding.take() else {
            return;
        };
        self.recording
            .model_guide
            .set_initial_preferences(draft.language, draft.priority);
        self.recording
            .set_default_meeting_audio(draft.meeting_audio);
        self.consent_notice = Some(ConsentNotice {
            acknowledged_at_utc: chrono::Utc::now().to_rfc3339(),
            app_version: env!("CARGO_PKG_VERSION").to_owned(),
        });
        if let Err(error) = self.try_save_preferences() {
            self.consent_notice = None;
            self.onboarding = Some(draft);
            self.status = language(cx).pick(
                format!("Could not save your app settings. {error}"),
                format!("Impossible d’enregistrer les paramètres de l’application. {error}"),
            );
        } else {
            self.status.clear();
            self.open_at_startup(draft.requested, cx);
        }
        cx.notify();
    }
}
