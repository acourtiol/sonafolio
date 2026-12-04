use super::*;
use crate::{button, text_entry::TextEntry, workspace};
use gpui::{Entity, FontWeight, px};
use localscribe_google::Scope;

#[derive(Clone, Copy, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) enum Step {
    #[default]
    Welcome,
    Connections,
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
}

impl Onboarding {
    pub(crate) fn progress(&self) -> Progress {
        Progress {
            step: self.step,
            name: self.name.clone(),
            language: self.language,
            priority: self.priority,
            audio: self.meeting_audio,
        }
    }

    pub(crate) fn resume(progress: &Progress) -> Self {
        Self {
            step: progress.step,
            name: progress.name.clone(),
            language: progress.language,
            priority: progress.priority,
            meeting_audio: progress.audio,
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
        self.go_to_setup_step(Step::Welcome, cx);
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

    pub(super) fn welcome_step(
        &self,
        compact: bool,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        let l = language(cx);
        let p = colors(cx);
        let intro = div().flex_1().min_w_0().flex().flex_col().items_start().justify_center().gap_4()
            .child(workspace::heading("onboarding-heading", l.pick("Your meeting notebook", "Votre carnet de réunion")))
            .child(div().max_w(px(385.)).line_height(px(24.)).text_color(p.muted).child(l.pick(
                "Record a conversation, write your own notes, and come back to what was decided. Let participants know before you record.",
                "Enregistrez une conversation, prenez des notes et retrouvez les décisions. Prévenez les participants avant d’enregistrer.")))
            .child(workspace::primary("welcome-begin", l.pick("Get started", "Commencer").into(),
                |r, c| r.go_to_setup_step(Step::Connections,c),cx))
            .when(compact, |s| s.child(secondary_button("welcome-sample", l.pick("Try the sample notebook", "Essayer le carnet exemple").into(), Reader::open_onboarding_sample, cx)));
        div()
            .id("onboarding")
            .flex()
            .flex_1()
            .min_h_0()
            .flex_col()
            .overflow_y_scroll()
            .gap_5()
            .p_3()
            .child(self.journey_header(Step::Welcome, cx))
            .child(
                div()
                    .flex()
                    .flex_1()
                    .items_center()
                    .gap_5()
                    .when(compact, |s| s.flex_col().items_stretch())
                    .child(intro)
                    .when(!compact, |s| s.child(self.welcome_sample(cx))),
            )
            .child(
                div()
                    .border_t_1()
                    .border_color(p.border)
                    .pt_3()
                    .text_sm()
                    .text_color(p.muted)
                    .child(l.pick(
                        "Local library · No account required",
                        "Bibliothèque locale · Aucun compte requis",
                    )),
            )
    }

    pub(super) fn journey_header(&self, step: Step, cx: &Context<Self>) -> gpui::Div {
        let l = language(cx);
        let p = colors(cx);
        let stages = [
            (Step::Welcome, l.pick("Welcome", "Bienvenue")),
            (
                Step::Connections,
                l.pick("Connections & name", "Connexions et nom"),
            ),
            (Step::Device, l.pick("Device setup", "Configuration locale")),
        ];
        let mut row = div().flex().flex_wrap().gap_3().items_center().text_sm();
        for (stage, label) in stages {
            row = row.child(
                div()
                    .py_1()
                    .when(stage == step, |s| {
                        s.font_weight(FontWeight::SEMIBOLD)
                            .border_b_2()
                            .border_color(p.accent)
                    })
                    .text_color(if stage == step { p.text } else { p.muted })
                    .child(label),
            );
        }
        div()
            .flex()
            .flex_wrap()
            .items_center()
            .justify_between()
            .gap_3()
            .child(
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
                    ),
            )
            .child(row)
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
                l.pick("Connect your tools", "Connectez vos outils"),
            ));
        for (i, (scope, title, detail)) in [
            (
                Scope::Calendar,
                l.pick("Google Calendar", "Google Agenda"),
                l.pick(
                    "See the next 14 days of meetings in Agenda.",
                    "Affichez les réunions des 14 prochains jours dans l’agenda.",
                ),
            ),
            (
                Scope::Drive,
                "Google Drive",
                l.pick(
                    "Back up notebooks to Sonafolio’s private folder in Drive.",
                    "Sauvegardez vos carnets dans le dossier privé de Sonafolio sur Drive.",
                ),
            ),
        ]
        .into_iter()
        .enumerate()
        {
            let connected = self.onboarding_google_connected(scope);
            let (busy, status) = self.onboarding_google_status(scope);
            let status = status.to_owned();
            let connect = if self.agenda.has_client() {
                l.pick("Connect", "Connecter")
            } else {
                l.pick("Choose Google client…", "Choisir un client Google…")
            };
            let mut row = div()
                .flex()
                .flex_col()
                .gap_2()
                .py_3()
                .border_b_1()
                .border_color(p.border)
                .child(
                    div()
                        .flex()
                        .items_center()
                        .flex_wrap()
                        .gap_3()
                        .justify_between()
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(180.))
                                .flex()
                                .flex_col()
                                .gap_1()
                                .child(div().font_weight(FontWeight::SEMIBOLD).child(title))
                                .child(div().text_sm().text_color(p.muted).child(detail)),
                        )
                        .when(connected, |s| {
                            s.child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap_1()
                                    .text_sm()
                                    .child(workspace::glyph(
                                        workspace::icon!("check"),
                                        15.,
                                        p.accent,
                                    ))
                                    .child(l.pick("Connected", "Connecté")),
                            )
                        })
                        .when(!connected && !busy, |s| {
                            s.child(
                                button(
                                    ("onboarding-google", i),
                                    connect.into(),
                                    move |r, c| r.onboarding_connect_google(scope, c),
                                    cx,
                                )
                                .aria_label(format!("{connect} · {title}")),
                            )
                        })
                        .when(busy && !connected, |s| {
                            s.child(secondary_button(
                                ("onboarding-cancel", i),
                                l.pick("Cancel", "Annuler").into(),
                                move |r, c| r.onboarding_cancel_google(scope, c),
                                cx,
                            ))
                        }),
                );
            if !status.is_empty() {
                row = row.child(
                    div()
                        .id(("onboarding-google-status", i))
                        .role(Role::Status)
                        .text_sm()
                        .text_color(p.muted)
                        .child(status),
                );
            }
            if scope == Scope::Drive && connected {
                let enabled = self.onboarding_drive_backups_enabled();
                let disclosure = l.pick(
                    "Back up new and edited notebooks, including private notes, transcripts, slides and saved audio. Drive keeps the latest two automatic versions, up to 2 GiB each.",
                    "Sauvegardez les carnets nouveaux ou modifiés, avec leurs notes privées, transcriptions, diapositives et fichiers audio. Drive conserve les deux dernières versions automatiques, de 2 Gio chacune au maximum.",
                );
                let toggle = if enabled {
                    l.pick(
                        "Turn off automatic backups",
                        "Désactiver les sauvegardes automatiques",
                    )
                } else {
                    l.pick(
                        "Turn on automatic backups",
                        "Activer les sauvegardes automatiques",
                    )
                };
                row = row
                    .child(div().text_sm().child(disclosure))
                    .child(div().flex().child(button(
                        "onboarding-auto-backup",
                        toggle.into(),
                        move |r, c| r.onboarding_enable_drive_backups(!enabled, c),
                        cx,
                    )));
            }
            body = body.child(row);
        }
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
            l.pick("Continue", "Continuer").into(),
            |r, c| r.go_to_setup_step(Step::Device, c),
            cx,
        );
        let back = secondary_button(
            "setup-back",
            l.pick("Back", "Retour").into(),
            |r, c| r.go_to_setup_step(Step::Welcome, c),
            cx,
        );
        body = body
            .child(name)
            .child(div().flex().gap_3().pt_2().child(next).child(back));
        div()
            .id("onboarding")
            .flex()
            .flex_1()
            .min_h_0()
            .flex_col()
            .overflow_y_scroll()
            .gap_5()
            .p_3()
            .child(self.journey_header(Step::Connections, cx))
            .child(body)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn setup_resumes_step_explicit_empty_name_and_selected_preferences() {
        let draft = Onboarding {
            step: Step::Connections,
            name: Some(String::new()),
            meeting_audio: AudioPreference::Browser,
            ..Onboarding::default()
        };
        let json = serde_json::to_string(&draft.progress()).unwrap();
        let restored = Onboarding::resume(&serde_json::from_str(&json).unwrap());
        assert!(restored.step == Step::Connections);
        assert_eq!(restored.name.as_deref(), Some(""));
        assert_eq!(restored.meeting_audio, AudioPreference::Browser);
        assert!(!restored.setup_requested);
    }
}
