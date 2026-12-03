use crate::{
    Reader,
    appearance::{Language, colors, language},
    model_guide::{family_label, size_label},
    recording::{AudioPreference, render_audio_preference},
    runtime_setup::Resource,
    secondary_button,
    settings::option,
};
use gpui::{Context, Role, div, prelude::*};
use localscribe_speech::catalog::{LanguagePreference, Priority};
use localscribe_speech::{
    SpeechAccelerator, catalog::ModelCandidate, managed_runtime::RuntimeAsset,
};
use serde::{Deserialize, Serialize};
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

fn onboarding_vitis_ai_model_accelerator(ryzen_ai_300_series: bool) -> Option<SpeechAccelerator> {
    ryzen_ai_300_series.then_some(SpeechAccelerator::VitisAi)
}

fn onboarding_speech_accelerator(
    ryzen_ai_300_series: bool,
    openvino_hardware: bool,
) -> Option<SpeechAccelerator> {
    onboarding_vitis_ai_model_accelerator(ryzen_ai_300_series)
        .or_else(|| openvino_hardware.then_some(SpeechAccelerator::OpenVino))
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
    npu_recommended: bool,
    estimated_npu_runtime: Option<&'static RuntimeAsset>,
    fastflowlm_recommended: bool,
    estimated_fastflowlm_runtime: Option<&'static RuntimeAsset>,
    openvino_recommended: bool,
    estimated_device: Option<String>,
    advanced: bool,
}

impl Onboarding {
    fn opens_sample_during_setup(&self) -> bool {
        !self.return_to_workspace
            && self.requested.is_none()
            && self.estimated_bytes.is_some_and(|bytes| bytes > 0)
    }

    fn setup_label(&self, bytes: u64, locale: Language) -> String {
        if bytes == 0 {
            return locale
                .pick("Use installed setup", "Utiliser la configuration installée")
                .into();
        }
        let label = if self.opens_sample_during_setup() {
            locale.pick("Set up and open sample", "Configurer et ouvrir l’exemple")
        } else {
            locale.pick("Set up Sonafolio", "Configurer Sonafolio")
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
            language: current.speech_language,
            priority: current.speech_priority,
            meeting_audio: self.recording.default_meeting_audio(),
            ..Default::default()
        });
        self.start_onboarding_setup(cx);
    }

    fn welcome_sample(&self, cx: &mut Context<Reader>) -> impl IntoElement {
        use crate::workspace::{DISPLAY, glyph, icon};
        use std::sync::{Arc, OnceLock};
        static SAMPLE: OnceLock<Arc<gpui::Image>> = OnceLock::new();
        let l = language(cx);
        let p = colors(cx);
        div()
            .flex_1()
            .min_w_0()
            .flex()
            .flex_col()
            .gap_3()
            .bg(p.surface)
            .rounded_lg()
            .border_1()
            .border_color(p.border)
            .p_5()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .text_sm()
                    .text_color(p.muted)
                    .child(glyph(icon!("notes"), 17., p.accent))
                    .child(l.pick("Sample meeting", "Réunion d’exemple")),
            )
            .child(
                div()
                    .font_family(DISPLAY)
                    .text_size(gpui::px(34.))
                    .child(l.pick("Pilot schedule", "Calendrier du pilote")),
            )
            .child(
                gpui::img(
                    SAMPLE
                        .get_or_init(|| {
                            Arc::new(gpui::Image::from_bytes(
                                gpui::ImageFormat::Jpeg,
                                include_bytes!("../../../assets/sample/pilot.jpg").to_vec(),
                            ))
                        })
                        .clone(),
                )
                .object_fit(gpui::ObjectFit::Contain)
                .w_full()
                .h(gpui::px(142.))
                .rounded_md()
                .bg(p.background),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .text_xs()
                    .text_color(p.muted)
                    .child(glyph(icon!("slides"), 15., p.accent))
                    .child(l.pick("Presentation · 00:00", "Présentation · 00:00")),
            )
            .child(
                div()
                    .border_t_1()
                    .border_color(p.border)
                    .pt_3()
                    .flex()
                    .gap_2()
                    .items_center()
                    .child(glyph(icon!("check"), 17., p.accent))
                    .child("« Je prépare le prototype jeudi. »"),
            )
            .child(
                div().flex().child(super::button(
                    "welcome-sample",
                    l.pick("Try a bilingual sample", "Essayer un exemple bilingue")
                        .into(),
                    Reader::open_onboarding_sample,
                    cx,
                )),
            )
    }

    pub(super) fn render_onboarding(
        &self,
        draft: &Onboarding,
        compact: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let locale = language(cx);
        let heading = locale.pick("Set up Sonafolio", "Configurer Sonafolio");
        let palette = colors(cx);
        if !draft.advanced {
            let intro=div().flex_1().min_w_0().flex().flex_col().gap_4().justify_center().items_start()
                .child(div().font_family(crate::workspace::DISPLAY).text_size(gpui::px(if compact {42.}else{53.})).line_height(gpui::px(56.)).id("onboarding-heading").role(Role::Heading).aria_level(1).child(locale.pick("Your meeting notebook","Votre carnet de réunion")))
                .child(div().max_w(gpui::px(355.)).line_height(gpui::px(24.)).text_color(palette.muted).child(locale.pick("Recordings, notes and slides stay on this computer. Let participants know before you record.","Les enregistrements, notes et présentations restent sur cet ordinateur. Prévenez les participants avant d’enregistrer.")))
                .child(div().text_sm().text_color(palette.muted).child(locale.pick("Includes live captions, final transcripts, summaries and search.","Comprend les sous-titres en direct, les transcriptions finales, les résumés et la recherche.")))
                .when_some(draft.estimated_bytes, |intro, bytes| intro.child(crate::workspace::primary("welcome-local-setup",draft.setup_label(bytes,locale),Reader::confirm_onboarding_setup,cx)))
                .when(draft.estimated_bytes.is_none(), |intro| intro.child(div().id("welcome-checking").role(Role::Status).text_sm().text_color(palette.muted).child(locale.pick("Checking this computer…", "Vérification de cet ordinateur…"))))
                .child(secondary_button("welcome-audio-now",locale.pick("Record audio now","Enregistrer l’audio maintenant").into(),Reader::onboarding_audio_now,cx))
                .child(super::button("welcome-advanced-toggle",locale.pick("Customize setup","Personnaliser la configuration").into(),|r,c|{if let Some(d)=&mut r.onboarding{d.advanced=true;}c.notify();},cx))
                .when(compact, |s| s.child(super::button("welcome-sample", locale.pick("Try a sample notebook", "Essayer un carnet exemple").into(), Reader::open_onboarding_sample, cx)))
                .when_some(self.render_chrome_setup(cx), |intro, chrome| intro.child(chrome));
            return div()
                .id("onboarding")
                .flex_1()
                .min_h_0()
                .overflow_y_scroll()
                .flex()
                .flex_col()
                .gap_5()
                .p_3()
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(crate::workspace::mark(37.))
                        .child(
                            div()
                                .font_family(crate::workspace::DISPLAY)
                                .text_size(gpui::px(33.))
                                .child("Sonafolio"),
                        ),
                )
                .child(
                    div()
                        .w_full()
                        .flex_1()
                        .flex()
                        .when(compact, |s| s.flex_col())
                        .gap_5()
                        .items_center()
                        .when(compact, |s| s.items_stretch())
                        .child(intro)
                        .when(!compact, |s| s.child(self.welcome_sample(cx))),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .flex_wrap()
                        .justify_between()
                        .gap_2()
                        .border_t_1()
                        .border_color(palette.border)
                        .pt_3()
                        .child(
                            div()
                                .flex()
                                .gap_2()
                                .items_center()
                                .text_color(palette.muted)
                                .text_sm()
                                .child(crate::workspace::glyph(
                                    crate::workspace::icon!("lock"),
                                    16.,
                                    palette.muted,
                                ))
                                .child(locale.pick(
                                    "Local storage · No account required",
                                    "Stockage local · Aucun compte requis",
                                )),
                        )
                        .child(div().flex().gap_1().child(secondary_button(
                            "welcome-continue",
                            locale.pick("Set up later", "Configurer plus tard").into(),
                            Reader::finish_onboarding,
                            cx,
                        ))),
                );
        }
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
                        draft.estimated_bytes = None;
                        draft.estimated_models.clear();
                        draft.estimated_resources.clear();
                        draft.estimated_device = None;
                        if draft.setup_requested {
                            reader.recording.model_guide.set_initial_preferences(
                                draft.language,
                                draft.priority,
                                draft.npu_recommended,
                            );
                            reader.scan_models(cx);
                            reader.refresh_local_setup(cx);
                        }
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
                        draft.estimated_bytes = None;
                        draft.estimated_models.clear();
                        draft.estimated_resources.clear();
                        draft.estimated_device = None;
                        if draft.setup_requested {
                            reader.recording.model_guide.set_initial_preferences(
                                draft.language,
                                draft.priority,
                                draft.npu_recommended,
                            );
                            reader.scan_models(cx);
                            reader.refresh_local_setup(cx);
                        }
                        cx.notify();
                    }
                },
                cx,
            ));
        }
        let mut panel = div()
            .id("onboarding")
            .flex()
            .flex_col()
            .min_h_0()
            .overflow_y_scroll()
            .gap_4()
            .child(
                div()
                    .id("onboarding-heading")
                    .role(Role::Heading)
                    .aria_level(2)
                    .aria_label(heading)
                    .text_2xl()
                    .child(heading),
            )
            .child(locale.pick(
                "Record meetings and take notes on this computer. Sonafolio can choose and download the speech and assistant models that fit it.",
                "Enregistrez vos réunions et prenez des notes sur cet ordinateur. Sonafolio peut choisir et télécharger les modèles de transcription et d’assistance adaptés.",
            ))
            .child(div().rounded_md().border_1().border_color(palette.border).bg(palette.surface).p_3().text_sm().child(locale.pick(
                "Your recordings and notes stay here until you share them. Disk protection follows your system settings. Let participants know before you record.",
                "Vos enregistrements et vos notes restent ici jusqu’à ce que vous les partagiez. La protection du disque dépend des réglages de votre système. Prévenez les participants avant d’enregistrer.",
            )))
            .child(div().flex().child(secondary_button(
                "welcome-advanced-toggle",
                locale
                    .pick(
                        if draft.advanced { "Hide advanced preferences" } else { "Advanced preferences" },
                        if draft.advanced { "Masquer les préférences avancées" } else { "Préférences avancées" },
                    )
                    .into(),
                |reader, cx| {
                    if let Some(draft) = &mut reader.onboarding {
                        draft.advanced = !draft.advanced;
                        cx.notify();
                    }
                },
                cx,
            )));
        if draft.advanced {
            panel = panel
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_2()
                        .child(locale.pick("Languages you record", "Langues des enregistrements"))
                        .child(languages),
                )
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_2()
                        .child(
                            locale.pick("Transcription preference", "Préférence de transcription"),
                        )
                        .child(priorities),
                )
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
                ));
        }
        if let Some(bytes) = draft.estimated_bytes {
            let display_size = |bytes| {
                if draft.advanced {
                    quoted_size(bytes, locale)
                } else {
                    size_label(bytes, locale)
                }
            };
            let mut quote = div()
                .id("welcome-setup-quote")
                .flex()
                .flex_col()
                .gap_2()
                .child(locale.pick(
                    format!(
                        "Recommended setup for {}",
                        draft.estimated_device.as_deref().unwrap_or("this computer")
                    ),
                    format!(
                        "Configuration recommandée pour {}",
                        draft.estimated_device.as_deref().unwrap_or("cet ordinateur")
                    ),
                ))
                .child(locale.pick(
                    format!("Verified download total · {}", display_size(bytes)),
                    format!(
                        "Total des téléchargements vérifiés · {}",
                        display_size(bytes)
                    ),
                ));
            if draft.estimated_npu_runtime.is_some() {
                quote = quote.child(locale.pick(
                    "Ryzen AI 300 series · AMD NPU driver .280+ · runtime publisher: Lemonade on GitHub",
                    "Ryzen AI série 300 · pilote AMD NPU .280+ · moteur publié par Lemonade sur GitHub",
                ));
            }
            if draft.estimated_fastflowlm_runtime.is_some() {
                quote = quote.child(locale.pick(
                    "Experimental AMD XDNA2 NPU path · FastFlowLM · verified local Whisper model",
                    "Parcours NPU AMD XDNA2 expérimental · FastFlowLM · modèle Whisper local vérifié",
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
                    locale.pick("During the meeting", "Pendant la réunion")
                } else {
                    locale.pick("Final transcript", "Transcription finale")
                };
                let detail = if let Some(download) = draft
                    .estimated_models
                    .iter()
                    .find(|file| file.path == model.path)
                {
                    display_size(crate::model_guide::speech_model_download_bytes(
                        download,
                        draft.npu_recommended.then_some(SpeechAccelerator::VitisAi),
                    ))
                } else {
                    locale.pick("installed", "installé").into()
                };
                let family = family_label(model.family, locale);
                quote = quote.child(if draft.advanced {
                    format!("{label} · {family} · {name} · {detail}")
                } else {
                    format!("{label} · {family} · {detail}")
                });
            }
            for resource in &draft.estimated_resources {
                let label = resource.label(locale);
                let size = display_size(resource.bytes());
                quote = quote
                    .child(locale.pick(format!("{label} · {size}"), format!("{label} · {size}")));
            }
            panel = panel.child(quote);
        }
        panel.child(
            div()
                .flex()
                .flex_wrap()
                .gap_2()
                .child(crate::workspace::primary(
                    "welcome-local-setup",
                    draft.estimated_bytes.map_or_else(
                        || {
                            locale
                                .pick(
                                    "Review recommended setup",
                                    "Voir la configuration recommandée",
                                )
                                .into()
                        },
                        |bytes| draft.setup_label(bytes, locale),
                    ),
                    if draft.estimated_bytes.is_some() {
                        Reader::confirm_onboarding_setup
                    } else {
                        Reader::start_onboarding_setup
                    },
                    cx,
                ))
                .child(secondary_button(
                    "welcome-sample",
                    locale
                        .pick("Try a bilingual sample", "Essayer un exemple bilingue")
                        .into(),
                    Reader::open_onboarding_sample,
                    cx,
                ))
                .child(secondary_button(
                    "welcome-continue",
                    locale.pick("Set up later", "Configurer plus tard").into(),
                    Reader::finish_onboarding,
                    cx,
                ))
                .child(secondary_button(
                    "welcome-decline",
                    locale.pick("Quit", "Quitter").into(),
                    |_, cx| cx.quit(),
                    cx,
                )),
        )
    }

    fn accept_onboarding(&mut self, cx: &mut Context<Self>) -> Option<Onboarding> {
        let draft = self.onboarding.take()?;
        self.recording.model_guide.set_initial_preferences(
            draft.language,
            draft.priority,
            draft.setup_requested && draft.npu_recommended,
        );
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
            self.show_recording_setup(cx);
            if !draft.return_to_workspace {
                self.open_at_startup(draft.requested, cx);
            }
        }
    }

    pub(super) fn start_onboarding_setup(&mut self, cx: &mut Context<Self>) {
        self.recording.engines.refresh(cx);
        let npu_recommended = self.recording.engines.supports_ryzen_ai_300_series();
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
        draft.npu_recommended = npu_recommended;
        draft.fastflowlm_recommended = fastflowlm_recommended;
        draft.openvino_recommended = openvino_recommended;
        self.recording.model_guide.set_initial_preferences(
            draft.language,
            draft.priority,
            draft.npu_recommended,
        );
        self.recording
            .set_default_meeting_audio(draft.meeting_audio);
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
        let ryzen_ai_300_series = self
            .onboarding
            .as_ref()
            .is_some_and(|draft| draft.npu_recommended);
        let openvino_hardware = self
            .onboarding
            .as_ref()
            .is_some_and(|draft| draft.openvino_recommended);
        let npu_accelerator = onboarding_speech_accelerator(ryzen_ai_300_series, openvino_hardware);
        let accelerator_models_recommended = npu_accelerator.is_some();
        let models = self
            .recording
            .model_guide
            .onboarding_download_models(&stages, npu_accelerator);
        let npu_asset = self
            .onboarding
            .as_ref()
            .filter(|draft| draft.npu_recommended)
            .and_then(|_| self.recording.engines.onboarding_npu_asset());
        let fastflowlm_asset = self
            .onboarding
            .as_ref()
            .filter(|draft| draft.fastflowlm_recommended)
            .and_then(|_| self.recording.engines.onboarding_fastflowlm_asset());
        let speech_assets = npu_asset
            .or(fastflowlm_asset)
            .into_iter()
            .chain(self.recording.engines.onboarding_cuda_asset());
        let resources = self
            .local_setup
            .onboarding_download_resources(speech_assets);
        let device = self
            .recording
            .model_guide
            .onboarding_device_label()
            .unwrap_or("this computer")
            .to_owned();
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
        draft.estimated_device = Some(device);
        draft.estimated_npu_runtime = npu_asset;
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
        if draft.estimated_npu_runtime.is_none() && draft.estimated_fastflowlm_runtime.is_none() {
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
    fn ryzen_ai_400_setup_uses_its_own_model_without_300_series_rai_sidecars() {
        assert_eq!(onboarding_vitis_ai_model_accelerator(false), None);
        assert_eq!(
            onboarding_vitis_ai_model_accelerator(true),
            Some(SpeechAccelerator::VitisAi)
        );
        let flm = &localscribe_speech::managed_runtime::fastflowlm::ASSET;
        assert_eq!(Resource::WhisperRuntime(flm).bytes(), flm.bytes);
        assert_eq!(flm.bytes, 694_716_521);
        assert_eq!(
            onboarding_speech_accelerator(false, true),
            Some(SpeechAccelerator::OpenVino)
        );
        assert_eq!(onboarding_speech_accelerator(false, false), None);
    }
}
