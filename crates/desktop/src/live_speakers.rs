use crate::{Reader, appearance::language, button};
use gpui::{AppContext, Context, Role, div, prelude::*};
use localscribe_recorder::{
    NativeCueProblem, Phase, RememberedVoiceStatus, TeamsWindow, teams_windows,
};

#[derive(Default)]
pub(super) struct SpeakerCuePanel {
    selected: Option<String>,
    choices: Option<Vec<TeamsWindow>>,
    loading: bool,
    generation: u64,
    notice: Option<String>,
    remembered: bool,
    remembered_notice: Option<String>,
}

impl SpeakerCuePanel {
    pub(super) fn reset(&mut self) {
        *self = Self {
            generation: self.generation.wrapping_add(1),
            ..Self::default()
        };
    }

    pub(super) fn render(
        &self,
        problem: Option<NativeCueProblem>,
        meeting_audio: bool,
        voices: Option<RememberedVoiceStatus>,
        cx: &mut Context<Reader>,
    ) -> impl IntoElement {
        let locale = language(cx);
        let mut panel = div().flex().flex_col().gap_2().child(
            div().text_sm().child(locale.pick(
                "Optional: choose a Teams window for speaking suggestions. Review names after the meeting.",
                "Facultatif : choisissez une fenêtre Teams pour suggérer qui parle. Vérifiez les noms après la réunion.",
            )),
        );
        if let Some(selected) = &self.selected {
            let label = locale.pick(
                format!("Teams speaker cues · {selected}"),
                format!("Indices de prise de parole dans Teams · {selected}"),
            );
            panel = panel.child(cue_status("teams-cue-selected", label));
        }
        let problem = problem.map(|problem| match problem {
            NativeCueProblem::AccessibilityPermission => locale.pick(
                "Allow Sonafolio in system Accessibility settings to read speaker cues from this Teams window.",
                "Autorisez Sonafolio dans les réglages d’accessibilité du système pour lire les indices de prise de parole de cette fenêtre Teams.",
            ),
            NativeCueProblem::WindowUnavailable => locale.pick(
                "Speaker cues are unavailable from this Teams window. Choose another window or bring it back into view.",
                "Les indices de prise de parole sont indisponibles pour cette fenêtre Teams. Choisissez une autre fenêtre ou rendez-la de nouveau visible.",
            ),
        });
        if let Some(notice) = self.notice.clone().or_else(|| problem.map(str::to_owned)) {
            panel = panel.child(cue_status("teams-cue-notice", notice));
        }
        if self.loading {
            panel = panel.child(cue_status(
                "teams-cue-loading",
                locale
                    .pick("Finding Teams windows…", "Recherche des fenêtres Teams…")
                    .into(),
            ));
        } else if let Some(choices) = &self.choices {
            let mut list = div().flex().flex_wrap().gap_2();
            for (index, window) in choices.iter().enumerate() {
                let window = window.clone();
                list = list.child(button(
                    ("teams-cue-window", index),
                    window.title().to_owned(),
                    move |reader, cx| reader.set_teams_speaker_window(Some(window.clone()), cx),
                    cx,
                ));
            }
            panel = panel
                .child(locale.pick(
                    "Choose a Teams meeting window. Suggestions depend on the speaking labels Teams exposes and may be unavailable.",
                    "Choisissez une fenêtre de réunion Teams. Les suggestions dépendent des indications de prise de parole fournies par Teams et peuvent être indisponibles.",
                ))
                .child(list)
                .child(button(
                    "teams-cue-close-list",
                    locale.pick("Cancel", "Annuler").into(),
                    |reader, cx| {
                        reader.recording.speaker_cues.choices = None;
                        cx.notify();
                    },
                    cx,
                ));
        } else {
            panel = panel.child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap_2()
                    .child(button(
                        "teams-cue-picker",
                        if self.selected.is_some() {
                            locale.pick(
                                "Choose another Teams window…",
                                "Choisir une autre fenêtre Teams…",
                            )
                        } else {
                            locale
                                .pick("Watch Teams speaker cues…", "Repérer qui parle dans Teams…")
                        }
                        .into(),
                        Reader::pick_teams_speaker_window,
                        cx,
                    ))
                    .when(self.selected.is_some(), |actions| {
                        actions.child(button(
                            "teams-cue-stop",
                            locale
                                .pick(
                                    "Stop Teams speaker cues",
                                    "Arrêter les indices de prise de parole",
                                )
                                .into(),
                            |reader, cx| reader.set_teams_speaker_window(None, cx),
                            cx,
                        ))
                    }),
            );
        }
        if meeting_audio {
            let label = if self.remembered {
                locale.pick(
                    "Stop using saved voices",
                    "Cesser d’utiliser les voix enregistrées",
                )
            } else {
                locale.pick(
                    "Suggest names from saved voices",
                    "Suggérer des noms à partir des voix enregistrées",
                )
            };
            let status = match voices {
                Some(RememberedVoiceStatus::Checking) => Some(locale.pick(
                    "Checking saved voices…",
                    "Vérification des voix enregistrées…",
                )),
                Some(RememberedVoiceStatus::NoVoices) => Some(locale.pick(
                    "Save a voice in speaker review to use it during future recordings.",
                    "Enregistrez une voix lors de la révision des intervenants pour l’utiliser pendant de futurs enregistrements.",
                )),
                Some(RememberedVoiceStatus::Unavailable) => Some(locale.pick(
                    "Saved voices are unavailable. Check the speaker component in Settings.",
                    "Les voix enregistrées sont indisponibles. Vérifiez le composant de reconnaissance des intervenants dans les paramètres.",
                )),
                Some(RememberedVoiceStatus::Listening) | None => None,
            };
            panel = panel
                .child(div().flex().child(button(
                    "live-voice-toggle",
                    label.into(),
                    Reader::toggle_live_saved_voices,
                    cx,
                )))
                .when_some(
                    self.remembered_notice
                        .clone()
                        .or_else(|| status.map(str::to_owned)),
                    |panel, notice| panel.child(cue_status("live-voice-problem", notice)),
                );
        }
        panel
    }
}

impl Reader {
    fn toggle_live_saved_voices(&mut self, cx: &mut Context<Self>) {
        let Some(recording) = &self.recording.active else {
            return;
        };
        let panel = &mut self.recording.speaker_cues;
        let enable = !panel.remembered;
        let result = if enable {
            crate::speakers::profile_path()
                .and_then(|path| recording.watch_remembered_voices(Some(path)))
        } else {
            recording.watch_remembered_voices(None)
        };
        match result {
            Ok(()) => {
                panel.remembered = enable;
                panel.remembered_notice = None;
            }
            Err(error) => {
                panel.remembered_notice = Some(language(cx).pick(
                    format!("Could not change saved voice suggestions. {error}"),
                    format!("Impossible de modifier les suggestions à partir des voix enregistrées. {error}"),
                ));
            }
        }
        cx.notify();
    }

    fn pick_teams_speaker_window(&mut self, cx: &mut Context<Self>) {
        let Some(recording) = &self.recording.active else {
            return;
        };
        let panel = &mut self.recording.speaker_cues;
        if panel.loading || recording.progress().phase != Phase::Recording {
            return;
        }
        panel.loading = true;
        panel.notice = None;
        let generation = panel.generation;
        cx.notify();
        cx.spawn(async move |reader, cx| {
            let result = cx.background_spawn(async move { teams_windows() }).await;
            _ = reader.update(cx, |reader, cx| {
                let panel = &mut reader.recording.speaker_cues;
                if panel.generation != generation {
                    return;
                }
                panel.loading = false;
                let locale = language(cx);
                match result {
                    Ok(windows) if !windows.is_empty() => panel.choices = Some(windows),
                    Ok(_) => {
                        panel.notice = Some(
                            locale
                                .pick(
                                    "No visible Teams window was found.",
                                    "Aucune fenêtre Teams visible n’a été trouvée.",
                                )
                                .into(),
                        )
                    }
                    Err(error) => {
                        panel.notice = Some(locale.pick(
                            format!("Could not find Teams windows. {error}"),
                            format!("Impossible de trouver les fenêtres Teams. {error}"),
                        ))
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn set_teams_speaker_window(&mut self, target: Option<TeamsWindow>, cx: &mut Context<Self>) {
        let Some(recording) = &self.recording.active else {
            return;
        };
        let name = target.as_ref().map(|window| window.title().to_owned());
        let panel = &mut self.recording.speaker_cues;
        match recording.watch_teams_speaker_names(target) {
            Ok(()) => {
                panel.selected = name;
                panel.choices = None;
                panel.notice = None;
            }
            Err(error) => {
                panel.notice = Some(language(cx).pick(
                    format!("Could not change the Teams speaker cue source. {error}"),
                    format!("Impossible de changer la source des indices de prise de parole de Teams. {error}"),
                ));
            }
        }
        cx.notify();
    }
}

fn cue_status(id: &'static str, text: String) -> impl IntoElement {
    div()
        .id(id)
        .role(Role::Status)
        .aria_label(text.clone())
        .text_sm()
        .child(text)
}
