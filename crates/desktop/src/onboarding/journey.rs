use super::*;
use crate::{text_entry::TextEntry, workspace};
use gpui::{Entity, FontWeight, px};
use sonafolio_google::Scope;

#[derive(Clone, Copy, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) enum Step {
    Connections,
    #[default]
    #[serde(alias = "welcome")]
    Device,
}

#[derive(Clone, Default, Deserialize, Serialize)]
#[serde(default, rename_all = "camelCase")]
pub(crate) struct Progress {
    step: Step,
    name: Option<String>,
    language: LanguagePreference,
    priority: Priority,
    audio: AudioPreference,
    assistant_downloads: bool,
}

impl Onboarding {
    pub(crate) fn progress(&self) -> Progress {
        Progress {
            step: self.step,
            name: self.name.clone(),
            language: self.language,
            priority: self.priority,
            audio: self.meeting_audio,
            assistant_downloads: self.assistant_downloads,
        }
    }

    pub(crate) fn resume(progress: &Progress) -> Self {
        Self {
            step: progress.step,
            name: progress.name.clone(),
            language: progress.language,
            priority: progress.priority,
            meeting_audio: progress.audio,
            assistant_downloads: progress.assistant_downloads,
            ..Self::default()
        }
    }

    pub(crate) fn device_step(&self) -> bool {
        self.step == Step::Device
    }
}

impl Reader {
    pub(crate) fn reopen_onboarding(&mut self, cx: &mut Context<Self>) {
        if self.loading || self.editing_notebook() || self.recording.busy_with_audio() {
            return;
        }
        let mut current = crate::preferences::Preferences::default();
        self.recording.model_guide.save_to(&mut current);
        self.onboarding = Some(Onboarding {
            return_to_workspace: true,
            language: current.speech_language,
            priority: current.speech_priority,
            meeting_audio: self.recording.default_meeting_audio(),
            ..Onboarding::default()
        });
        self.go_to_setup_step(Step::Device, cx);
    }

    pub(super) fn go_to_setup_step(&mut self, step: Step, cx: &mut Context<Self>) {
        let Some(draft) = &mut self.onboarding else {
            return;
        };
        draft.step = step;
        if step == Step::Device && !draft.setup_requested {
            self.start_onboarding_setup(cx);
        }
        self.prepare_onboarding_name(cx);
        self.save_preferences();
        cx.notify();
    }

    pub(crate) fn prepare_onboarding_name(&mut self, cx: &mut Context<Self>) {
        let Some(draft) = self
            .onboarding
            .as_ref()
            .filter(|draft| draft.step == Step::Connections)
        else {
            return;
        };
        let suggestion = self.onboarding_google_name().unwrap_or("").to_owned();
        if let Some(input) = &draft.name_input {
            if draft.name.is_none() && input.read(cx).value().is_empty() && !suggestion.is_empty() {
                input.update(cx, |input, c| input.set_value(&suggestion, c));
            }
            return;
        }
        let initial = draft
            .name
            .clone()
            .or_else(|| {
                (!self.local_identity.name.is_empty()).then(|| self.local_identity.name.clone())
            })
            .or_else(|| (!suggestion.is_empty()).then_some(suggestion));
        let input: Entity<TextEntry> = cx.new(|c| {
            TextEntry::localized_with_value(
                c.focus_handle(),
                "Your name",
                "Votre nom",
                initial.as_deref().unwrap_or(""),
            )
        });
        let subscription = cx.observe(&input, |r, input, c| {
            let Some(draft) = &mut r.onboarding else {
                return;
            };
            let name = input.read(c).value();
            if draft.name_input.as_ref() == Some(&input)
                && draft.name.as_deref().unwrap_or("") != name
            {
                draft.name = Some(name.to_owned());
                r.save_preferences();
            }
        });
        if let Some(draft) = &mut self.onboarding {
            draft.name = initial;
            draft.name_input = Some(input);
            draft.name_subscription = Some(subscription);
        }
    }

    pub(super) fn journey_header(&self) -> gpui::Div {
        div()
            .flex()
            .gap_2()
            .items_center()
            .child(workspace::mark(30.))
            .child(
                div()
                    .font_family(workspace::DISPLAY)
                    .text_size(px(29.))
                    .child("Sonafolio"),
            )
    }

    pub(super) fn connections_step(
        &self,
        draft: &Onboarding,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        let l = language(cx);
        let p = colors(cx);
        let mut body = div()
            .flex()
            .flex_col()
            .gap_3()
            .w_full()
            .max_w(px(680.))
            .mx_auto()
            .pt_4()
            .child(workspace::heading(
                "onboarding-heading",
                l.pick("Connections and name", "Connexions et nom"),
            ))
            .child(self.google_connection_card(Scope::Calendar, true, cx))
            .child(self.google_connection_card(Scope::Drive, true, cx));
        let help = l.pick(
            "Used for your speaker label and assigned actions. You can leave this blank.",
            "Utilisé pour identifier votre voix et vos actions. Ce champ est facultatif.",
        );
        let name = div()
            .pt_2()
            .flex()
            .flex_col()
            .gap_1()
            .child(
                div()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(l.pick("Your name", "Votre nom")),
            )
            .children(draft.name_input.clone())
            .child(div().text_sm().text_color(p.muted).child(help));
        let next = workspace::primary(
            "setup-device",
            l.pick("Back to setup", "Retour à la configuration").into(),
            |r, c| r.go_to_setup_step(Step::Device, c),
            cx,
        );
        body = body.child(name).child(div().flex().pt_2().child(next));
        div()
            .id("onboarding")
            .flex()
            .flex_1()
            .min_h_0()
            .flex_col()
            .overflow_y_scroll()
            .gap_5()
            .p_3()
            .child(self.journey_header())
            .child(body)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn new_and_legacy_welcome_profiles_start_with_device_setup() {
        assert!(Onboarding::default().device_step());
        let progress = serde_json::from_str(r#"{"step":"welcome","name":"Alex"}"#).unwrap();
        let draft = Onboarding::resume(&progress);
        assert!(draft.device_step());
        assert_eq!(draft.name.as_deref(), Some("Alex"));
        assert!(!draft.assistant_downloads);
    }

    #[test]
    fn setup_resumes_step_explicit_empty_name_and_selected_preferences() {
        let draft = Onboarding {
            step: Step::Connections,
            name: Some(String::new()),
            meeting_audio: AudioPreference::Browser,
            assistant_downloads: true,
            ..Onboarding::default()
        };
        let json = serde_json::to_string(&draft.progress()).unwrap();
        let restored = Onboarding::resume(&serde_json::from_str(&json).unwrap());
        assert!(restored.step == Step::Connections);
        assert_eq!(restored.name.as_deref(), Some(""));
        assert_eq!(restored.meeting_audio, AudioPreference::Browser);
        assert!(!restored.setup_requested);
        assert!(restored.assistant_downloads);
    }
}
