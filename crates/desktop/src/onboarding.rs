mod journey;
use crate::{
    Reader,
    appearance::{Language, colors, language},
    controls::{field, select, switch},
    model_guide::{family_label, size_label},
    recording::{AudioPreference, render_audio_preference},
    runtime_setup::Resource,
    secondary_button,
};
use gpui::{Context, div, prelude::*};
pub(crate) use journey::Progress;
use journey::Step;
use serde::{Deserialize, Serialize};
use sonafolio_speech::catalog::{LanguagePreference, Priority};
use sonafolio_speech::{SpeechAccelerator, catalog::ModelCandidate, managed_runtime::RuntimeAsset};
use std::path::PathBuf;

#[derive(Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct ConsentNotice {
    acknowledged_at_utc: String,
    app_version: String,
}

fn quoted_size(bytes: u64, locale: Language) -> String {
    format!(
        "{} · {bytes} {}",
        size_label(bytes, locale),
        locale.pick("bytes", "octets")
    )
}

#[derive(Default)]
pub(super) struct Onboarding {
    pub requested: Option<PathBuf>,
    return_to_workspace: bool,
    language: LanguagePreference,
    priority: Priority,
    meeting_audio: AudioPreference,
    setup_requested: bool,
    estimated_bytes: Option<u64>,
    estimated_models: Vec<ModelCandidate>,
    stages: [Option<ModelCandidate>; 2],
    estimated_resources: Vec<Resource>,
    fastflowlm_recommended: bool,
    estimated_fastflowlm_runtime: Option<&'static RuntimeAsset>,
    openvino_recommended: bool,
    estimated_device: Option<String>,
    advanced: bool,
    assistant_downloads: bool,
    step: Step,
    name: Option<String>,
    name_input: Option<gpui::Entity<crate::text_entry::TextEntry>>,
    name_subscription: Option<gpui::Subscription>,
}

impl Onboarding {
    fn opens_sample_during_setup(&self) -> bool {
        !self.return_to_workspace
            && self.requested.is_none()
            && self.estimated_bytes.is_some_and(|bytes| bytes > 0)
    }

    fn setup_label(&self, bytes: u64, locale: Language) -> String {
        if bytes == 0 {
            return locale.pick("Continue", "Continuer").into();
        }
        let label = if self.opens_sample_during_setup() {
            locale.pick(
                "Download and open sample",
                "Télécharger et ouvrir l’exemple",
            )
        } else {
            locale.pick("Download and continue", "Télécharger et continuer")
        };
        format!("{label} · {}", size_label(bytes, locale))
    }
}

pub(super) fn first_run() -> bool {
    crate::preferences::preference_file()
        .and_then(|path| std::fs::symlink_metadata(path).err())
        .is_some_and(|error| error.kind() == std::io::ErrorKind::NotFound)
}

impl Reader {
    pub(super) fn review_device_setup(&mut self, cx: &mut Context<Self>) {
        if self.loading || self.editing_notebook() || self.recording.busy_with_audio() {
            return;
        }
        let mut current = crate::preferences::Preferences::default();
        self.recording.model_guide.save_to(&mut current);
        self.onboarding = Some(Onboarding {
            return_to_workspace: true,
            step: Step::Device,
            language: current.speech_language,
            priority: current.speech_priority,
            meeting_audio: self.recording.default_meeting_audio(),
            ..Default::default()
        });
        self.start_onboarding_setup(cx);
    }

    pub(super) fn render_onboarding(
        &self,
        draft: &Onboarding,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        if draft.step == Step::Connections {
            return self.connections_step(draft, cx);
        }

        let l = language(cx);
        let p = colors(cx);
        let body = div()
            .w_full()
            .max_w(gpui::px(560.))
            .mx_auto()
            .pt_4()
            .flex()
            .flex_col()
            .flex_shrink_0()
            .gap_4()
            .child(crate::workspace::heading(
                "onboarding-heading",
                l.pick("Set up Sonafolio", "Configurer Sonafolio"),
            ))
            .child(div().text_color(p.muted).child(l.pick(
                "Sonafolio picks local transcription tools for your device. Let participants know before you record.",
                "Sonafolio choisit les outils de transcription locale adaptés à cet appareil. Prévenez les participants avant d’enregistrer.",
            )))
            .child(
                div()
                    .p_4()
                    .rounded_lg()
                    .bg(p.surface)
                    .border_1()
                    .border_color(p.border)
                    .flex()
                    .flex_col()
                    .gap_3()
                    .child(match (draft.estimated_bytes, &draft.estimated_device) {
                        (Some(0), _) => l.pick(
                            "Your local setup is ready".into(),
                            "Votre configuration locale est prête".into(),
                        ),
                        (Some(_), Some(device)) => l.pick(
                            format!("Recommended for {device}"),
                            format!("Recommandé pour {device}"),
                        ),
                        (Some(_), None) => l.pick(
                            "Recommended for this device".into(),
                            "Recommandé pour cet appareil".into(),
                        ),
                        (None, _) => l.pick(
                            "Checking this device…".into(),
                            "Vérification de cet appareil…".into(),
                        ),
                    })
                    .when(draft.estimated_fastflowlm_runtime.is_some(), |card| {
                        card.child(div().text_sm().text_color(p.muted).child(l.pick(
                            "Uses experimental AMD XDNA2 acceleration",
                            "Utilise l’accélération AMD XDNA2 expérimentale",
                        )))
                    })
                    .when_some(draft.estimated_bytes.filter(|_| draft.advanced), |card, bytes| {
                        card.child(self.onboarding_download_details(draft, bytes, l))
                    })
                    .child(switch(
                        "welcome-assistant-downloads",
                        l.pick(
                            "Include models for summaries, Q&A and related passages",
                            "Inclure les modèles de résumé, de questions et de recherche de passages",
                        ),
                        draft.assistant_downloads,
                        |reader, enabled, cx| {
                            if let Some(draft) = &mut reader.onboarding {
                                draft.assistant_downloads = enabled;
                                reader.continue_onboarding_setup(cx);
                                reader.save_preferences();
                                cx.notify();
                            }
                        },
                        cx,
                    )),
            )
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap_2()
                    .when_some(draft.estimated_bytes, |actions, bytes| {
                        actions.child(crate::workspace::primary(
                            "welcome-local-setup",
                            draft.setup_label(bytes, l),
                            Reader::confirm_onboarding_setup,
                            cx,
                        ))
                    })
                    .child(secondary_button(
                        "welcome-continue",
                        l.pick("Set up later", "Configurer plus tard").into(),
                        Reader::finish_onboarding,
                        cx,
                    )),
            )
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap_2()
                    .when(!draft.return_to_workspace && draft.requested.is_none(), |row| {
                        row.child(secondary_button(
                            "welcome-sample",
                            l.pick("Try the sample", "Essayer l’exemple").into(),
                            Reader::open_onboarding_sample,
                            cx,
                        ))
                    })
                    .child(secondary_button(
                        "welcome-connections",
                        l.pick("Connections and name", "Connexions et nom").into(),
                        |reader, cx| reader.go_to_setup_step(Step::Connections, cx),
                        cx,
                    ))
                    .child(secondary_button(
                        "welcome-advanced-toggle",
                        l.pick("Advanced options", "Options avancées").into(),
                        |reader, cx| {
                            if let Some(draft) = &mut reader.onboarding {
                                draft.advanced = !draft.advanced;
                                cx.notify();
                            }
                        },
                        cx,
                    ).aria_expanded(draft.advanced)),
            )
            .when(draft.advanced, |body| body.child(self.onboarding_advanced(draft, cx)));

        div()
            .id("onboarding")
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .gap_5()
            .p_3()
            .child(self.journey_header())
            .child(body)
    }

    fn onboarding_advanced(&self, draft: &Onboarding, cx: &mut Context<Self>) -> gpui::Div {
        let l = language(cx);
        let languages = l.pick("Recording languages", "Langues des enregistrements");
        let priority = l.pick("Transcription preference", "Préférence de transcription");
        div()
            .flex()
            .flex_col()
            .gap_3()
            .child(field(
                languages,
                select(
                    "welcome-language",
                    languages,
                    Some(draft.language),
                    vec![
                        (
                            LanguagePreference::Detect,
                            l.pick("Auto-detect", "Détection automatique").into(),
                            true,
                        ),
                        (
                            LanguagePreference::English,
                            l.pick("English", "Anglais").into(),
                            true,
                        ),
                        (
                            LanguagePreference::French,
                            l.pick("French", "Français").into(),
                            true,
                        ),
                    ],
                    None,
                    |reader, choice, cx| {
                        if let Some(draft) = &mut reader.onboarding {
                            draft.language = choice;
                            reader.start_onboarding_setup(cx);
                            reader.save_preferences();
                        }
                    },
                    cx,
                ),
            ))
            .child(field(
                priority,
                select(
                    "welcome-priority",
                    priority,
                    Some(draft.priority),
                    vec![
                        (
                            Priority::Balanced,
                            l.pick("Balanced", "Équilibré").into(),
                            true,
                        ),
                        (
                            Priority::Speed,
                            l.pick("Faster", "Plus rapide").into(),
                            true,
                        ),
                        (
                            Priority::Detail,
                            l.pick("More detail", "Plus détaillé").into(),
                            true,
                        ),
                    ],
                    None,
                    |reader, choice, cx| {
                        if let Some(draft) = &mut reader.onboarding {
                            draft.priority = choice;
                            reader.start_onboarding_setup(cx);
                            reader.save_preferences();
                        }
                    },
                    cx,
                ),
            ))
            .child(render_audio_preference(
                "welcome-meeting-audio",
                draft.meeting_audio,
                |reader, choice, cx| {
                    if let Some(draft) = &mut reader.onboarding {
                        draft.meeting_audio = choice;
                        reader.save_preferences();
                        cx.notify();
                    }
                },
                cx,
            ))
            .child(
                div()
                    .flex()
                    .gap_2()
                    .flex_wrap()
                    .child(secondary_button(
                        "welcome-audio-now",
                        l.pick("Record audio now", "Enregistrer l’audio maintenant")
                            .into(),
                        Reader::onboarding_audio_now,
                        cx,
                    ))
                    .when(draft.estimated_bytes.is_none(), |actions| {
                        actions.child(secondary_button(
                            "welcome-recheck-device",
                            l.pick("Recheck device", "Revérifier l’appareil").into(),
                            Reader::start_onboarding_setup,
                            cx,
                        ))
                    }),
            )
    }

    fn onboarding_download_details(
        &self,
        draft: &Onboarding,
        bytes: u64,
        l: Language,
    ) -> gpui::Div {
        let mut details = div().text_sm().flex().flex_col().gap_1().child(l.pick(
            format!("Download total · {}", quoted_size(bytes, l)),
            format!("Total du téléchargement · {}", quoted_size(bytes, l)),
        ));
        if draft.estimated_fastflowlm_runtime.is_some() {
            details = details.child(l.pick(
                "Experimental AMD XDNA2 NPU · FastFlowLM and local Whisper",
                "NPU AMD XDNA2 expérimental · FastFlowLM et Whisper local",
            ));
        }
        for (stage, model) in draft.stages.iter().enumerate() {
            let Some(model) = model else {
                continue;
            };
            let name = model
                .path
                .file_name()
                .and_then(|name| name.to_str())
                .unwrap_or(model.family.label());
            let label = if stage == 0 {
                l.pick("During the meeting", "Pendant la réunion")
            } else {
                l.pick("Final transcript", "Transcription finale")
            };
            let detail = draft
                .estimated_models
                .iter()
                .find(|file| file.path == model.path)
                .map_or_else(
                    || l.pick("installed", "installé").into(),
                    |download| {
                        quoted_size(
                            crate::model_guide::speech_model_download_bytes(
                                download,
                                draft
                                    .openvino_recommended
                                    .then_some(SpeechAccelerator::OpenVino),
                            ),
                            l,
                        )
                    },
                );
            details = details.child(format!(
                "{label} · {} · {name} · {detail}",
                family_label(model.family, l),
            ));
        }
        for resource in &draft.estimated_resources {
            details = details.child(format!(
                "{} · {}",
                resource.label(l),
                quoted_size(resource.bytes(), l),
            ));
        }
        details
    }

    fn accept_onboarding(&mut self, cx: &mut Context<Self>) -> Option<Onboarding> {
        let draft = self.onboarding.take()?;
        self.recording
            .model_guide
            .set_initial_preferences(draft.language, draft.priority);
        self.recording
            .set_default_meeting_audio(draft.meeting_audio);
        let previous_name = self.local_identity.name.clone();
        let previous_notice = self.consent_notice.clone();
        if let Some(name) = draft
            .name_input
            .as_ref()
            .map(|input| input.read(cx).value())
            .or(draft.name.as_deref())
        {
            self.local_identity.name = name.trim().chars().take(200).collect();
        }
        self.consent_notice = Some(ConsentNotice {
            acknowledged_at_utc: chrono::Utc::now().to_rfc3339(),
            app_version: env!("CARGO_PKG_VERSION").to_owned(),
        });
        if let Err(error) = self.try_save_preferences() {
            self.consent_notice = previous_notice;
            self.local_identity.name = previous_name;
            self.onboarding = Some(draft);
            self.status = language(cx).pick(
                format!("Could not save your app settings. {error}"),
                format!("Impossible d’enregistrer les paramètres de l’application. {error}"),
            );
            cx.notify();
            return None;
        }
        self.status.clear();
        cx.notify();
        Some(draft)
    }

    fn finish_onboarding(&mut self, cx: &mut Context<Self>) {
        if let Some(draft) = self.accept_onboarding(cx)
            && !draft.return_to_workspace
        {
            self.open_at_startup(draft.requested, cx);
        }
    }

    fn onboarding_audio_now(&mut self, cx: &mut Context<Self>) {
        if let Some(draft) = self.accept_onboarding(cx) {
            if self.settings_open {
                self.close_settings(cx);
                if self.settings_open {
                    return;
                }
            }
            self.show_recording_setup(cx);
            if !draft.return_to_workspace {
                self.open_at_startup(draft.requested, cx);
            }
        }
    }

    pub(super) fn start_onboarding_setup(&mut self, cx: &mut Context<Self>) {
        self.recording.engines.refresh(cx);
        let fastflowlm_recommended = self.recording.engines.supports_amd_fastflowlm_device();
        let openvino_recommended = self.recording.engines.supports_openvino_hardware();
        let Some(draft) = &mut self.onboarding else {
            return;
        };
        draft.setup_requested = true;
        draft.estimated_bytes = None;
        draft.estimated_models.clear();
        draft.estimated_resources.clear();
        draft.estimated_device = None;
        draft.fastflowlm_recommended = fastflowlm_recommended;
        draft.openvino_recommended = openvino_recommended;
        self.recording
            .model_guide
            .set_initial_preferences(draft.language, draft.priority);
        self.status = language(cx)
            .pick(
                "Checking this computer for recommended local tools and models…",
                "Recherche des outils et modèles locaux recommandés sur cet ordinateur…",
            )
            .into();
        self.scan_models(cx);
        self.refresh_local_setup(cx);
        cx.notify();
    }

    pub(super) fn continue_onboarding_setup(&mut self, cx: &mut Context<Self>) {
        if !self
            .onboarding
            .as_ref()
            .is_some_and(|draft| draft.setup_requested)
            || !self.recording.model_guide.scan_ready()
            || !self.local_setup.ready_for_onboarding()
        {
            return;
        }
        let stages = self.recording.model_guide.onboarding_stages();
        let openvino_hardware = self
            .onboarding
            .as_ref()
            .is_some_and(|draft| draft.openvino_recommended);
        let npu_accelerator = openvino_hardware.then_some(SpeechAccelerator::OpenVino);
        let accelerator_models_recommended = npu_accelerator.is_some();
        let models = self
            .recording
            .model_guide
            .onboarding_download_models(&stages, npu_accelerator);
        let fastflowlm_asset = self
            .onboarding
            .as_ref()
            .filter(|draft| draft.fastflowlm_recommended)
            .and_then(|_| self.recording.engines.onboarding_fastflowlm_asset());
        let include_assistant = self
            .onboarding
            .as_ref()
            .is_some_and(|draft| draft.assistant_downloads);
        let resources = self
            .local_setup
            .onboarding_download_resources(fastflowlm_asset, include_assistant);
        let device = self
            .recording
            .model_guide
            .onboarding_device_label()
            .map(str::to_owned);
        let speech_bytes = models
            .iter()
            .map(|model| crate::model_guide::speech_model_download_bytes(model, npu_accelerator))
            .sum::<u64>();
        let bytes = speech_bytes
            + resources
                .iter()
                .map(|resource| resource.bytes())
                .sum::<u64>()
            + self.recommended_component_bytes();
        let Some(draft) = self.onboarding.as_mut() else {
            return;
        };
        draft.estimated_bytes = Some(bytes);
        draft.stages = stages;
        draft.estimated_models = models;
        draft.estimated_resources = resources;
        draft.estimated_device = device;
        draft.estimated_fastflowlm_runtime = fastflowlm_asset;
        self.local_setup
            .set_onboarding_speech_models(if accelerator_models_recommended {
                draft.estimated_models.clone()
            } else {
                Vec::new()
            });
        self.status.clear();
        cx.notify();
    }

    fn confirm_onboarding_setup(&mut self, cx: &mut Context<Self>) {
        let Some(draft) = self.accept_onboarding(cx) else {
            return;
        };
        let open_sample = draft.opens_sample_during_setup();
        self.request_recommended_runtime_packs(cx);
        if draft.estimated_fastflowlm_runtime.is_none() {
            self.start_onboarding_model_downloads(draft.estimated_models, cx);
        }
        self.local_setup_recommended(draft.estimated_resources, cx);
        if open_sample {
            self.start_workspace_services(cx);
            self.open_sample_notebook(cx);
        } else if !draft.return_to_workspace {
            self.open_at_startup(draft.requested, cx);
        }
        cx.notify();
    }

    fn open_onboarding_sample(&mut self, cx: &mut Context<Self>) {
        if self.accept_onboarding(cx).is_some() {
            self.start_workspace_services(cx);
            self.open_sample_notebook(cx);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn first_setup_opens_the_sample_only_for_a_new_unaddressed_download() {
        let mut draft = Onboarding::default();
        assert!(!draft.opens_sample_during_setup());
        draft.estimated_bytes = Some(0);
        assert!(!draft.opens_sample_during_setup());
        draft.estimated_bytes = Some(10);
        assert!(draft.opens_sample_during_setup());
        draft.requested = Some(PathBuf::from("a-specific-notebook"));
        assert!(!draft.opens_sample_during_setup());
        draft.requested = None;
        draft.return_to_workspace = true;
        assert!(!draft.opens_sample_during_setup());
    }

    #[test]
    fn fastflowlm_setup_counts_the_runtime_and_turbo_model() {
        let flm = &sonafolio_speech::managed_runtime::fastflowlm::ASSET;
        assert_eq!(Resource::WhisperRuntime(flm).bytes(), 694_716_521);
    }
}
