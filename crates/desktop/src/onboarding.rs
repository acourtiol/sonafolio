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

#[derive(Default)]
pub(super) struct Onboarding {
    pub requested: Option<PathBuf>,
    return_to_workspace: bool,
    pub(super) language: LanguagePreference,
    refine_after_recording: bool,
    priority: Priority,
    meeting_audio: AudioPreference,
    setup_requested: bool,
    estimated_bytes: Option<u64>,
    estimated_packs: Vec<(&'static str, u64)>,
    catalog_pending: bool,
    estimated_models: Vec<ModelCandidate>,
    stages: [Option<ModelCandidate>; 2],
    estimated_resources: Vec<Resource>,
    fastflowlm_recommended: bool,
    estimated_fastflowlm_runtime: Option<&'static RuntimeAsset>,
    openvino_recommended: bool,
    estimated_device: Option<String>,
    advanced: bool,
    background: bool,
    show_downloads: bool,
    step: Step,
    name: Option<String>,
    name_input: Option<gpui::Entity<crate::text_entry::TextEntry>>,
    name_subscription: Option<gpui::Subscription>,
}

fn setup_row(label: impl Into<gpui::SharedString>, value: String, cx: &gpui::App) -> gpui::Div {
    crate::controls::action_row()
        .w_full()
        .justify_between()
        .py_1()
        .border_t_1()
        .border_color(colors(cx).border)
        .child(div().min_w_0().max_w_full().text_sm().child(label.into()))
        .child(
            div()
                .text_sm()
                .font_weight(gpui::FontWeight::SEMIBOLD)
                .child(value),
        )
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
            refine_after_recording: self.recording.refine_after_recording,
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
        let section = || {
            div()
                .flex()
                .flex_col()
                .gap_3()
                .pt_4()
                .border_t_1()
                .border_color(p.border)
        };
        let mut setup = section()
            .child(crate::controls::section_title(
                "setup-download-heading",
                l.text("setup-local"),
            ))
            .child(div().text_sm().text_color(p.muted).child(
                match (draft.estimated_bytes, &draft.estimated_device) {
                    (Some(0), _) if draft.stages.iter().all(Option::is_none) => {
                        l.text("local-processing-setup").to_owned()
                    }
                    (Some(0), _) => l.text("your-local-setup-is-ready").to_owned(),
                    (Some(_), Some(device)) => {
                        l.message("recommended-for", &[("device", device.to_owned())])
                    }
                    (Some(_), None) => l.text("recommended-for-this-device").to_owned(),
                    (None, _) => l.text("checking-this-device").to_owned(),
                },
            ))
            .children(self.recording.model_guide.render_hardware_warning(
                "onboarding-hardware-warning",
                true,
                cx,
            ));
        if let Some(bytes) = draft.estimated_bytes.filter(|bytes| *bytes > 0) {
            setup = setup
                .child(
                    crate::controls::action_row()
                        .justify_between()
                        .child(crate::controls::disclosure(
                            "setup-details",
                            l.text("setup-files"),
                            draft.show_downloads,
                            |r, c| {
                                if let Some(d) = &mut r.onboarding {
                                    d.show_downloads = !d.show_downloads;
                                    c.notify();
                                }
                            },
                            cx,
                        ))
                        .child(
                            div()
                                .text_size(gpui::px(19.))
                                .font_weight(gpui::FontWeight::SEMIBOLD)
                                .child(size_label(bytes, l)),
                        ),
                )
                .when(draft.show_downloads, |view| {
                    view.child(self.onboarding_download_details(draft, l, cx))
                });
            let mut timing = gpui_base::RadioGroup::new("setup-timing")
                .aria_label(l.text("setup-files"))
                .axis(gpui::Axis::Vertical)
                .flex()
                .flex_col()
                .items_start();
            let later = if self.runtime_updates.should_plan() {
                "setup-background"
            } else {
                "setup-defer"
            };
            for (background, key) in [(false, "setup-now"), (true, later)] {
                timing = timing.child(crate::controls::radio(
                    key,
                    l.text(key),
                    draft.background == background,
                    move |r, c| {
                        if let Some(d) = &mut r.onboarding {
                            d.background = background;
                            c.notify();
                        }
                    },
                    cx,
                ));
            }
            setup = setup.child(timing);
        }
        let defer = draft.estimated_bytes.is_none()
            || (draft.background && draft.estimated_bytes != Some(0));
        let body = div()
            .w_full()
            .max_w(gpui::px(660.))
            .mx_auto()
            .pb_8()
            .flex()
            .flex_col()
            .flex_shrink_0()
            .gap_4()
            .child(crate::workspace::heading(
                "onboarding-heading",
                l.text("set-up-sonafolio"),
            ))
            .child(
                crate::controls::action_row()
                    .child(crate::button(
                        "welcome-audio-now",
                        l.text("record-audio-now").into(),
                        Reader::onboarding_audio_now,
                        cx,
                    ))
                    .child(crate::controls::help(
                        "setup-record-help",
                        l.text("setup-audio-description"),
                        cx,
                    ))
                    .child(
                        div()
                            .text_sm()
                            .text_color(p.muted)
                            .child(l.text("let-participants-know-before-you-record")),
                    ),
            )
            .child(
                section()
                    .child(crate::controls::section_title(
                        "setup-speech-heading",
                        l.text("transcription"),
                    ))
                    .child(self.onboarding_speech_language(draft, cx))
                    .child(self.onboarding_priority(draft, cx))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .min_w_0()
                            .child(crate::controls::switch(
                                "onboarding-refine-after-recording",
                                l.text("refine-after-recording"),
                                draft.refine_after_recording,
                                |reader, checked, cx| {
                                    if let Some(draft) = &mut reader.onboarding {
                                        draft.refine_after_recording = checked;
                                        reader.save_preferences();
                                        reader.continue_onboarding_setup(cx);
                                        cx.notify();
                                    }
                                },
                                cx,
                            ))
                            .child(
                                div()
                                    .w_full()
                                    .text_sm()
                                    .text_color(p.muted)
                                    .child(l.text("refine-after-recording-help")),
                            ),
                    )
                    .child(crate::controls::disclosure(
                        "welcome-advanced-toggle",
                        l.text("setup-source"),
                        draft.advanced,
                        |reader, cx| {
                            if let Some(draft) = &mut reader.onboarding {
                                draft.advanced = !draft.advanced;
                                cx.notify();
                            }
                        },
                        cx,
                    ))
                    .when(draft.advanced, |body| {
                        body.child(self.onboarding_advanced(draft, cx))
                    }),
            )
            .child(setup)
            .child(
                crate::controls::action_row()
                    .pt_3()
                    .border_t_1()
                    .border_color(p.border)
                    .justify_between()
                    .child(secondary_button(
                        "welcome-connections",
                        l.text("connections-and-name").into(),
                        |reader, cx| reader.go_to_setup_step(Step::Connections, cx),
                        cx,
                    ))
                    .child(crate::workspace::primary(
                        "welcome-local-setup",
                        l.text(if draft.estimated_bytes.is_none() {
                            "setup-skip-scan"
                        } else {
                            "continue"
                        })
                        .into(),
                        move |reader, cx| {
                            if defer {
                                reader.finish_onboarding(cx)
                            } else {
                                reader.confirm_onboarding_setup(cx)
                            }
                        },
                        cx,
                    )),
            );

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

    fn onboarding_speech_language(&self, draft: &Onboarding, cx: &mut Context<Self>) -> gpui::Div {
        let l = language(cx);
        let languages = l.text("meeting-languages");
        let several = draft.language == LanguagePreference::Detect;
        div()
            .flex()
            .flex_col()
            .gap_2()
            .child(field(
                languages,
                select(
                    "welcome-language-mode",
                    languages,
                    Some(several),
                    vec![
                        (false, l.text("one-meeting-language").into(), true),
                        (true, l.text("several-meeting-languages").into(), true),
                    ],
                    None,
                    move |reader, several, cx| {
                        let choice = if several {
                            LanguagePreference::Detect
                        } else if language(cx) == Language::FRENCH {
                            LanguagePreference::FRENCH
                        } else {
                            LanguagePreference::ENGLISH
                        };
                        reader.set_onboarding_speech_language(choice, cx);
                    },
                    cx,
                ),
            ))
            .when(!several, |view| {
                let label = l.text("transcription-language");
                view.child(field(
                    label,
                    select(
                        "welcome-language",
                        label,
                        Some(draft.language),
                        super::model_guide::speech_language_options(l)
                            .into_iter()
                            .filter(|(choice, _, _)| *choice != LanguagePreference::Detect)
                            .collect(),
                        None,
                        Reader::set_onboarding_speech_language,
                        cx,
                    )
                    .searchable(),
                ))
            })
    }

    fn set_onboarding_speech_language(
        &mut self,
        choice: LanguagePreference,
        cx: &mut Context<Self>,
    ) {
        if let Some(draft) = &mut self.onboarding {
            draft.language = choice;
            self.start_onboarding_setup(cx);
            self.save_preferences();
        }
    }

    fn onboarding_priority(&self, draft: &Onboarding, cx: &mut Context<Self>) -> gpui::Div {
        let l = language(cx);
        let priority = l.text("transcription-preference");
        let mut choices = gpui_base::RadioGroup::new("welcome-priority")
            .aria_label(priority)
            .axis(gpui::Axis::Horizontal)
            .flex()
            .flex_wrap()
            .gap_1();
        for (choice, key) in [
            (Priority::Balanced, "balanced"),
            (Priority::Speed, "faster"),
            (Priority::Detail, "more-detail"),
        ] {
            choices = choices.child(crate::controls::radio(
                key,
                l.text(key),
                draft.priority == choice,
                move |reader, cx| {
                    if let Some(draft) = &mut reader.onboarding {
                        draft.priority = choice;
                        reader.start_onboarding_setup(cx);
                        reader.save_preferences();
                    }
                },
                cx,
            ));
        }
        div()
            .flex()
            .flex_col()
            .gap_3()
            .child(field(priority, choices))
            .child(div().text_sm().text_color(colors(cx).muted).child(l.text(
                match draft.priority {
                    Priority::Speed => "setup-speed-help",
                    Priority::Detail => "setup-detail-help",
                    Priority::Balanced => "setup-balanced-help",
                },
            )))
    }

    fn onboarding_advanced(&self, draft: &Onboarding, cx: &mut Context<Self>) -> gpui::Div {
        let l = language(cx);
        div()
            .flex()
            .flex_col()
            .gap_3()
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
            .child(div().flex().gap_2().flex_wrap().when(
                draft.estimated_bytes.is_none(),
                |actions| {
                    actions.child(secondary_button(
                        "welcome-recheck-device",
                        l.text("recheck-device").into(),
                        Reader::start_onboarding_setup,
                        cx,
                    ))
                },
            ))
    }

    fn onboarding_download_details(
        &self,
        draft: &Onboarding,
        l: Language,
        cx: &gpui::App,
    ) -> gpui::Div {
        let mut details = div().flex().flex_col().gap_1();
        for (stage, model) in draft.stages.iter().enumerate() {
            let Some(model) = model else {
                continue;
            };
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
                        size_label(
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
            details = details.child(setup_row(
                format!("{label} ({})", family_label(model.family, l)),
                detail,
                cx,
            ));
        }
        for (id, bytes) in &draft.estimated_packs {
            details = details.child(setup_row(
                crate::runtime_updates::view::name(id),
                size_label(*bytes, l),
                cx,
            ));
        }
        for resource in &draft.estimated_resources {
            details = details.child(setup_row(
                resource.label(l),
                size_label(resource.bytes(), l),
                cx,
            ));
        }
        details
    }

    fn accept_onboarding(&mut self, cx: &mut Context<Self>) -> Option<Onboarding> {
        let draft = self.onboarding.take()?;
        // Save the proposed configuration before touching live models or the pending audio setup.
        let mut next = self.current_preferences();
        next.refine_after_recording = Some(draft.refine_after_recording);
        next.speech_language = draft.language;
        next.speech_priority = draft.priority;
        use sonafolio_speech::catalog::ModelChoice;
        if let Some(ModelChoice::Family(family)) = next.speech_choice
            && !family.supports(draft.language)
        {
            next.speech_choice = Some(ModelChoice::Automatic);
        }
        next.recording_audio = Some(draft.meeting_audio);
        next.prefer_browser_audio = draft.meeting_audio == AudioPreference::Browser;
        if let Some(name) = draft
            .name_input
            .as_ref()
            .map(|input| input.read(cx).value())
            .or(draft.name.as_deref())
        {
            next.local_identity.name = name.trim().chars().take(200).collect();
        }
        next.consent_notice = Some(ConsentNotice {
            acknowledged_at_utc: chrono::Utc::now().to_rfc3339(),
            app_version: env!("CARGO_PKG_VERSION").to_owned(),
        });
        if let Err(error) = next.save() {
            self.onboarding = Some(draft);
            self.status = language(cx).message(
                "could-not-save-your-app-settings",
                &[("error", (error).to_string())],
            );
            cx.notify();
            return None;
        }
        self.local_identity = next.local_identity;
        self.consent_notice = next.consent_notice;
        self.recording.refine_after_recording = draft.refine_after_recording;
        self.recording
            .model_guide
            .set_initial_preferences(draft.language, draft.priority);
        self.recording
            .set_default_meeting_audio(draft.meeting_audio);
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
        draft.estimated_packs.clear();
        if sonafolio_app_updates::runtimes::catalog::enabled() && !draft.catalog_pending {
            draft.catalog_pending = true;
            cx.spawn(async move |reader, cx| {
                let result = cx
                    .background_spawn(async {
                        sonafolio_app_updates::runtimes::catalog::prefetch()
                    })
                    .await;
                _ = reader.update(cx, |reader, cx| {
                    if let Some(draft) = &mut reader.onboarding {
                        draft.catalog_pending = false;
                        reader.continue_onboarding_setup(cx);
                        if let Err(error) = result {
                            reader.status = error.to_string();
                        }
                        cx.notify();
                    }
                });
            })
            .detach();
        }
        draft.estimated_device = None;
        draft.fastflowlm_recommended = fastflowlm_recommended;
        draft.openvino_recommended = openvino_recommended;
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
            .is_some_and(|draft| draft.setup_requested && !draft.catalog_pending)
            || !self.recording.model_guide.scan_ready()
            || !self.local_setup.ready_for_onboarding()
        {
            return;
        }
        let Some(draft) = self.onboarding.as_ref() else {
            return;
        };
        let npu_accelerator = draft
            .openvino_recommended
            .then_some(SpeechAccelerator::OpenVino);
        let accelerator_models_recommended = npu_accelerator.is_some();
        let (stages, models) = self.recording.model_guide.onboarding_plan(
            draft.language,
            draft.priority,
            draft.refine_after_recording,
            npu_accelerator,
        );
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
        let packs: Vec<_> = self
            .recommended_downloads()
            .into_iter()
            .filter(|(id, _)| {
                !resources
                    .iter()
                    .any(|r| r.package_id().as_deref() == Some(*id))
            })
            .collect();
        let bytes = speech_bytes
            + resources
                .iter()
                .map(|resource| resource.bytes())
                .sum::<u64>()
            + packs.iter().map(|(_, size)| size).sum::<u64>();
        let Some(draft) = self.onboarding.as_mut() else {
            return;
        };
        draft.estimated_bytes = Some(bytes);
        draft.estimated_packs = packs;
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
        if let Some(size) = self.onboarding.as_ref().and_then(|d| d.estimated_bytes)
            && !self.setup_space_available(size)
        {
            self.status = language(cx).text("setup-space").into();
            cx.notify();
            return;
        }
        let Some(draft) = self.accept_onboarding(cx) else {
            return;
        };
        self.runtime_updates.planned = true;
        self.runtime_updates.settings.setup_paused = false;
        self.runtime_updates.planned_bytes = draft.estimated_bytes.unwrap_or_default();
        self.request_recommended_runtime_packs(cx);
        if draft.estimated_fastflowlm_runtime.is_none() {
            self.start_onboarding_model_downloads(draft.estimated_models, cx);
        }
        self.local_setup_recommended(draft.estimated_resources, cx);
        if !draft.return_to_workspace {
            self.open_at_startup(draft.requested, cx);
        }
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn download_sizes_use_the_language_of_the_setup_screen() {
        assert_eq!(size_label(7_800_000_000, Language::FRENCH), "7,8 Go");
        assert_eq!(size_label(7_800_000_000, Language::ENGLISH), "7.8 GB");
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
