mod journey;
use crate::{
    Reader,
    appearance::{Language, colors, language},
    controls::{field, select},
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
        locale.text("bytes")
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
            return locale.text("continue").into();
        }
        let label = locale.text(if !self.return_to_workspace && self.requested.is_none() {
            "download-and-open-sample"
        } else {
            "download-and-continue"
        });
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
        let sample_first = !draft.return_to_workspace && draft.requested.is_none();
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
                l.text(if sample_first {
                    "a-notebook-for-your-meetings"
                } else {
                    "set-up-sonafolio"
                }),
            ))
            .child(
                div()
                    .text_color(p.muted)
                    .child(l.text("let-participants-know-before-you-record")),
            )
            .when(sample_first, |body| {
                body.child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_2()
                        .rounded_lg()
                        .bg(p.selected)
                        .p_4()
                        .child(
                            div()
                                .font_family(crate::workspace::DISPLAY)
                                .text_size(gpui::px(24.))
                                .child(l.text("meeting-sample-preview")),
                        )
                        .child(div().text_sm().text_color(p.muted).child(
                            if l == Language::FRENCH {
                                "00:04 · FR"
                            } else {
                                "00:00 · EN"
                            },
                        ))
                        .child(if l == Language::FRENCH {
                            "Je prépare le prototype jeudi. Alex présentera les résultats vendredi."
                        } else {
                            "For the pilot, we agreed to test the new design on Friday."
                        })
                        .child(
                            div()
                                .text_sm()
                                .text_color(p.muted)
                                .child(l.text("meeting-sample-offline")),
                        ),
                )
            })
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
                        (Some(0), _) if draft.stages.iter().all(Option::is_none) => {
                            l.text("local-processing-setup").into()
                        }
                        (Some(0), _) => l.text("your-local-setup-is-ready").into(),
                        (Some(_), Some(device)) => {
                            l.message("recommended-for", &[("device", (device).to_string())])
                        }
                        (Some(_), None) => l.text("recommended-for-this-device").into(),
                        (None, _) => l.text("checking-this-device").into(),
                    })
                    .children(self.recording.model_guide.render_hardware_warning(
                        "onboarding-hardware-warning",
                        true,
                        cx,
                    ))
                    .when(draft.estimated_fastflowlm_runtime.is_some(), |card| {
                        card.child(
                            div()
                                .text_sm()
                                .text_color(p.muted)
                                .child(l.text("uses-fastflowlm-on-the-amd-xdna2-npu")),
                        )
                    })
                    .when_some(
                        draft.estimated_bytes.filter(|_| draft.advanced),
                        |card, bytes| card.child(self.onboarding_download_details(draft, bytes, l)),
                    )
                    .child(
                        div()
                            .text_sm()
                            .text_color(p.muted)
                            .child(l.text("local-transcription-and-an-assistant-for-meeting")),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap_2()
                    .when(sample_first, |actions| {
                        actions.child(crate::workspace::primary(
                            "welcome-sample",
                            l.text("try-the-sample").into(),
                            Reader::open_onboarding_sample,
                            cx,
                        ))
                    })
                    .when_some(draft.estimated_bytes, |actions, bytes| {
                        let label = draft.setup_label(bytes, l);
                        let setup = if sample_first {
                            secondary_button(
                                "welcome-local-setup",
                                label,
                                Reader::confirm_onboarding_setup,
                                cx,
                            )
                        } else {
                            crate::workspace::primary(
                                "welcome-local-setup",
                                label,
                                Reader::confirm_onboarding_setup,
                                cx,
                            )
                        };
                        actions.child(setup)
                    })
                    .when(
                        draft.return_to_workspace
                            || draft.requested.is_some()
                            || draft.estimated_bytes.is_none(),
                        |actions| {
                            actions.child(secondary_button(
                                "welcome-continue",
                                l.text("set-up-later").into(),
                                Reader::finish_onboarding,
                                cx,
                            ))
                        },
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap_2()
                    .child(secondary_button(
                        "welcome-connections",
                        l.text("connections-and-name").into(),
                        |reader, cx| reader.go_to_setup_step(Step::Connections, cx),
                        cx,
                    ))
                    .child(
                        secondary_button(
                            "welcome-advanced-toggle",
                            l.text("advanced-options").into(),
                            |reader, cx| {
                                if let Some(draft) = &mut reader.onboarding {
                                    draft.advanced = !draft.advanced;
                                    cx.notify();
                                }
                            },
                            cx,
                        )
                        .aria_expanded(draft.advanced),
                    ),
            )
            .when(draft.advanced, |body| {
                body.child(self.onboarding_advanced(draft, cx))
            });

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
        let languages = l.text("transcription-language");
        let priority = l.text("transcription-preference");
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
                    super::model_guide::speech_language_options(l),
                    None,
                    |reader, choice, cx| {
                        if let Some(draft) = &mut reader.onboarding {
                            draft.language = choice;
                            reader.start_onboarding_setup(cx);
                            reader.save_preferences();
                        }
                    },
                    cx,
                )
                .searchable(),
            ))
            .child(field(
                priority,
                select(
                    "welcome-priority",
                    priority,
                    Some(draft.priority),
                    vec![
                        (Priority::Balanced, l.text("balanced").into(), true),
                        (Priority::Speed, l.text("faster").into(), true),
                        (Priority::Detail, l.text("more-detail").into(), true),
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
                        l.text("record-audio-now").into(),
                        Reader::onboarding_audio_now,
                        cx,
                    ))
                    .when(draft.estimated_bytes.is_none(), |actions| {
                        actions.child(secondary_button(
                            "welcome-recheck-device",
                            l.text("recheck-device").into(),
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
        let mut details = div().text_sm().flex().flex_col().gap_1().child(l.message(
            "estimated-download",
            &[("value1", (quoted_size(bytes, l)).to_string())],
        ));
        if draft.estimated_fastflowlm_runtime.is_some() {
            details = details.child(l.text("amd-xdna2-npu-fastflowlm-and-local-whisper"));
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
                l.text("during-the-meeting")
            } else {
                l.text("final-transcript")
            };
            let detail = draft
                .estimated_models
                .iter()
                .find(|file| file.path == model.path)
                .map_or_else(
                    || l.text("installed").into(),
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
            self.status = language(cx).message(
                "could-not-save-your-app-settings",
                &[("error", (error).to_string())],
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
            .text("checking-this-computer-for-recommended-local-tools")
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
        let resources = self
            .local_setup
            .onboarding_download_resources(fastflowlm_asset);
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
            self.start_workspace_services(false, cx);
            self.open_sample_notebook(cx);
        } else if !draft.return_to_workspace {
            self.open_at_startup(draft.requested, cx);
        }
        cx.notify();
    }

    fn open_onboarding_sample(&mut self, cx: &mut Context<Self>) {
        if self.accept_onboarding(cx).is_some() {
            self.start_workspace_services(true, cx);
            self.open_sample_notebook(cx);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn first_setup_opens_the_sample_only_for_a_new_unaddressed_download() {
        let l = Language::ENGLISH;
        let mut draft = Onboarding::default();
        assert!(!draft.opens_sample_during_setup());
        draft.estimated_bytes = Some(0);
        assert!(!draft.opens_sample_during_setup());
        assert_eq!(draft.setup_label(0, l), l.text("continue"));
        draft.estimated_bytes = Some(10);
        assert!(draft.opens_sample_during_setup());
        assert!(
            draft
                .setup_label(10, l)
                .starts_with(l.text("download-and-open-sample"))
        );
        draft.requested = Some(PathBuf::from("a-specific-notebook"));
        assert!(!draft.opens_sample_during_setup());
        assert!(
            draft
                .setup_label(10, l)
                .starts_with(l.text("download-and-continue"))
        );
        draft.requested = None;
        draft.return_to_workspace = true;
        assert!(!draft.opens_sample_during_setup());
        assert!(
            draft
                .setup_label(10, l)
                .starts_with(l.text("download-and-continue"))
        );
    }

    #[test]
    fn fastflowlm_setup_counts_the_runtime_and_turbo_model() {
        let flm = &sonafolio_speech::managed_runtime::fastflowlm::ASSET;
        let expected = if cfg!(all(target_os = "linux", target_arch = "x86_64")) {
            716_876_115
        } else {
            706_681_796
        };
        assert_eq!(Resource::WhisperRuntime(flm).bytes(), expected);
    }
}
