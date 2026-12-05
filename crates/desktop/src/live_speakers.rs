use crate::{Reader, appearance::language, button};
use gpui::{AppContext, Context, Role, div, prelude::*};
use sonafolio_recorder::{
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
            div()
                .text_sm()
                .child(locale.text("optional-choose-a-teams-window-for-speaking")),
        );
        if let Some(selected) = &self.selected {
            let label = locale.message(
                "teams-speaker-cues",
                &[("selected", (selected).to_string())],
            );
            panel = panel.child(cue_status("teams-cue-selected", label));
        }
        let problem = problem.map(|problem| match problem {
            NativeCueProblem::AccessibilityPermission => {
                locale.text("allow-sonafolio-in-system-accessibility-settings-to")
            }
            NativeCueProblem::WindowUnavailable => {
                locale.text("speaker-cues-are-unavailable-from-this-teams")
            }
        });
        if let Some(notice) = self.notice.clone().or_else(|| problem.map(str::to_owned)) {
            panel = panel.child(cue_status("teams-cue-notice", notice));
        }
        if self.loading {
            panel = panel.child(cue_status(
                "teams-cue-loading",
                locale.text("finding-teams-windows").into(),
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
                .child(locale.text("choose-a-teams-meeting-window-suggestions-depend"))
                .child(list)
                .child(button(
                    "teams-cue-close-list",
                    locale.text("cancel").into(),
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
                            locale.text("choose-another-teams-window")
                        } else {
                            locale.text("watch-teams-speaker-cues")
                        }
                        .into(),
                        Reader::pick_teams_speaker_window,
                        cx,
                    ))
                    .when(self.selected.is_some(), |actions| {
                        actions.child(button(
                            "teams-cue-stop",
                            locale.text("stop-teams-speaker-cues").into(),
                            |reader, cx| reader.set_teams_speaker_window(None, cx),
                            cx,
                        ))
                    }),
            );
        }
        if meeting_audio {
            let label = if self.remembered {
                locale.text("stop-using-saved-voices")
            } else {
                locale.text("suggest-names-from-saved-voices")
            };
            let status = match voices {
                Some(RememberedVoiceStatus::Checking) => Some(locale.text("checking-saved-voices")),
                Some(RememberedVoiceStatus::NoVoices) => {
                    Some(locale.text("save-a-voice-in-speaker-review-to"))
                }
                Some(RememberedVoiceStatus::Unavailable) => {
                    Some(locale.text("saved-voices-are-unavailable-check-the-speaker"))
                }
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
                panel.remembered_notice = Some(language(cx).message(
                    "could-not-change-saved-voice-suggestions",
                    &[("error", (error).to_string())],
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
                        panel.notice = Some(locale.text("no-visible-teams-window-was-found").into())
                    }
                    Err(error) => {
                        panel.notice = Some(locale.message(
                            "could-not-find-teams-windows",
                            &[("error", (error).to_string())],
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
                panel.notice = Some(language(cx).message(
                    "could-not-change-the-teams-speaker-cue",
                    &[("error", (error).to_string())],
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
