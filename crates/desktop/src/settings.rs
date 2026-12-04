use super::{
    Reader,
    appearance::{UiLanguage, UiTheme, colors, language},
    button,
    runtime_setup::AssistantTask,
};
use gpui::{AnyElement, Context, Role, div, prelude::*};
use sonafolio_notebook::exports::TimestampStyle;
use sonafolio_recorder::AudioRetention;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Section {
    General,
    Capture,
    Models,
    Library,
    Connections,
}

impl Section {
    const ALL: [Self; 5] = [
        Self::General,
        Self::Capture,
        Self::Models,
        Self::Library,
        Self::Connections,
    ];

    fn label(self, locale: super::appearance::Language) -> &'static str {
        match self {
            Self::General => locale.pick("General", "Général"),
            Self::Capture => locale.pick("Recording & presentations", "Capture et présentations"),
            Self::Models => locale.pick("Models & hardware", "Modèles et matériel"),
            Self::Library => locale.pick("Library & privacy", "Bibliothèque et confidentialité"),
            Self::Connections => locale.pick("Connections", "Connexions"),
        }
    }
}

impl Reader {
    pub(super) fn show_settings(&mut self, cx: &mut Context<Self>) {
        if !self.loading
            && !self.editing_notebook()
            && !self.editing_collection()
            && (!self.recording.visible || self.recording.is_configuring())
        {
            self.recording_links.cancel_automatic_start();
            self.playback = None;
            self.stop_related_search(cx);
            self.recording.engines.refresh(cx);
            self.scan_models(cx);
            self.refresh_microphones(cx);
            self.refresh_local_setup(cx);
            self.clear_meeting_notice(cx);
            self.settings_open = true;
            self.refresh_login_item();
            self.load_mcp_settings(cx);
            self.status.clear();
            cx.notify();
        }
    }

    pub(super) fn close_settings(&mut self, cx: &mut Context<Self>) {
        if self.app_updates.applying() || self.loading {
            return;
        }
        if self
            .global_vocabulary_editor
            .as_ref()
            .is_some_and(|editor| editor.is_dirty())
        {
            self.global_vocabulary_message = language(cx)
                .pick(
                    "Save or cancel the vocabulary edits before leaving Settings.",
                    "Enregistrez ou annulez les modifications du vocabulaire avant de quitter les paramètres.",
                )
                .into();
            cx.notify();
            return;
        }
        self.global_vocabulary_editor = None;
        self.global_vocabulary_message.clear();
        self.app_updates.close_editor();
        self.stop_microphone_test(cx);
        self.export_filename_editor = None;
        self.local_identity_editor = None;
        self.remote_editor = None;
        self.cancel_speech_calibration(cx);
        self.cancel_assistant_calibration(cx);
        self.settings_open = false;
        cx.notify();
    }

    fn render_global_vocabulary(&self, cx: &mut Context<Reader>) -> impl IntoElement {
        let locale = language(cx);
        let mut section = div()
            .id("global-vocabulary-settings")
            .flex()
            .flex_col()
            .gap_2()
            .child(
                div()
                    .id("global-vocabulary-heading")
                    .role(Role::Heading)
                    .aria_level(3)
                    .child(locale.pick("Vocabulary", "Vocabulaire")),
            );
        if let Some(editor) = &self.global_vocabulary_editor {
            section = section.child(editor.render(cx));
            if !self.global_vocabulary_message.is_empty() {
                section = section.child(
                    div()
                        .id("global-vocabulary-message")
                        .role(Role::Status)
                        .aria_label(self.global_vocabulary_message.clone())
                        .text_sm()
                        .child(self.global_vocabulary_message.clone()),
                );
                section = section.when(!self.loading, |panel| panel.child(button(
                    "reload-global-vocabulary",
                    locale
                        .pick(
                            "Reload latest and discard unsaved edits",
                            "Recharger la dernière version et annuler les modifications non enregistrées",
                        )
                        .into(),
                    Reader::reload_global_vocabulary,
                    cx,
                )));
            }
        } else {
            section = section
                .child(
                    div()
                        .text_sm()
                        .child(locale.pick(
                            "Names, expressions, and spelling corrections here apply to all recordings on this computer.",
                            "Les noms, expressions et corrections orthographiques définis ici s’appliquent à tous les enregistrements sur cet ordinateur.",
                        )),
                )
                .child(button(
                    "edit-global-vocabulary",
                    locale.pick("Edit vocabulary", "Modifier le vocabulaire").into(),
                    Reader::edit_global_vocabulary,
                    cx,
                ));
            if !self.global_vocabulary_message.is_empty() {
                section = section
                    .child(
                        div()
                            .id("global-vocabulary-message")
                            .role(Role::Status)
                            .aria_label(self.global_vocabulary_message.clone())
                            .text_sm()
                            .child(self.global_vocabulary_message.clone()),
                    )
                    .child(button(
                        "retry-global-vocabulary-load",
                        locale.pick("Try again", "Réessayer").into(),
                        Reader::retry_global_vocabulary_load,
                        cx,
                    ));
            }
        }
        section
    }

    fn render_audio_retention(&self, cx: &mut Context<Reader>) -> impl IntoElement {
        let locale = language(cx);
        let selected = self.recording.audio_retention();
        let heading = locale.pick("Audio retention", "Conservation audio");
        let explanation = locale.pick(
            "Applies to new recordings and imports. Transcript only saves the transcript without a playback track.",
            "S’applique aux nouveaux enregistrements et imports. Le mode transcription uniquement enregistre le texte sans piste audio de lecture.",
        );
        let mut choices = gpui_base::RadioGroup::new("audio-retention-options")
            .aria_label(heading)
            .axis(gpui::Axis::Horizontal)
            .flex()
            .flex_wrap()
            .gap_2();
        for (index, (retention, label)) in [
            (
                AudioRetention::Flac,
                locale.pick(
                    "FLAC · lossless, smaller",
                    "FLAC · sans perte, moins volumineux",
                ),
            ),
            (
                AudioRetention::Wav,
                locale.pick(
                    "WAV · lossless, larger",
                    "WAV · sans perte, plus volumineux",
                ),
            ),
            (
                AudioRetention::TranscriptOnly,
                locale.pick("Transcript only", "Transcription uniquement"),
            ),
        ]
        .into_iter()
        .enumerate()
        {
            choices = choices.child(crate::controls::radio(
                ("audio-retention", index),
                label,
                selected == retention,
                move |reader, cx| reader.set_audio_retention(retention, cx),
                cx,
            ));
        }
        div()
            .id("audio-retention-settings")
            .flex()
            .flex_col()
            .gap_2()
            .child(
                div()
                    .id("audio-retention-heading")
                    .role(Role::Heading)
                    .aria_level(3)
                    .aria_label(heading)
                    .child(heading),
            )
            .child(div().text_sm().child(explanation))
            .child(choices)
            .when(selected == AudioRetention::TranscriptOnly, |section| {
                section.child(div().text_sm().child(locale.pick(
                    "Imports always keep the original file unchanged, even in Transcript only mode.",
                    "Les imports conservent toujours le fichier original sans modification, même en mode transcription uniquement.",
                )))
            })
    }

    pub(super) fn render_settings(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let locale = language(cx);
        let t = |english, french| locale.pick(english, french);
        let title = t("Settings", "Paramètres");
        let system = t("Follow system", "Suivre le système");
        let back = t("Back", "Retour").to_owned();
        let language_title = t("Language", "Langue");
        let appearance_title = t("Appearance", "Apparence");
        let light = t("Light", "Clair");
        let dark = t("Dark", "Sombre");
        let mut languages = gpui_base::RadioGroup::new("language-options")
            .aria_label(language_title)
            .axis(gpui::Axis::Horizontal)
            .flex()
            .flex_wrap()
            .gap_2();
        for (index, (choice, label)) in [
            (UiLanguage::System, system),
            (UiLanguage::English, "English"),
            (UiLanguage::French, "Français"),
        ]
        .into_iter()
        .enumerate()
        {
            languages = languages.child(crate::controls::radio(
                ("ui-language", index),
                label,
                self.appearance.language == choice,
                move |reader, cx| {
                    reader.appearance.language = choice;
                    reader.save_appearance(cx);
                },
                cx,
            ));
        }
        let mut themes = gpui_base::RadioGroup::new("appearance-options")
            .aria_label(appearance_title)
            .axis(gpui::Axis::Horizontal)
            .flex()
            .flex_wrap()
            .gap_2();
        for (index, (choice, label)) in [
            (UiTheme::System, system),
            (UiTheme::Light, light),
            (UiTheme::Dark, dark),
        ]
        .into_iter()
        .enumerate()
        {
            themes = themes.child(crate::controls::radio(
                ("ui-theme", index),
                label,
                self.appearance.theme == choice,
                move |_, cx| {
                    let reader = cx.weak_entity();
                    cx.defer(move |cx| {
                        cx.set_window_appearance(choice.native_override());
                        _ = reader.update(cx, |reader, cx| {
                            reader.appearance.theme = choice;
                            reader.save_appearance(cx);
                        });
                    });
                },
                cx,
            ));
        }
        let advanced_tab = matches!(self.settings_section, Section::Models | Section::Library);
        let advanced = self.settings_advanced || advanced_tab;
        let palette = colors(cx);
        let mut sections = div()
            .id("settings-tabs")
            .role(Role::TabList)
            .aria_label(title)
            .flex()
            .min_w_0()
            .flex_shrink_0()
            .overflow_x_scroll()
            .track_scroll(&self.settings_tab_scroll)
            .border_b_1()
            .border_color(palette.border);
        for (i, section) in Section::ALL.into_iter().enumerate() {
            let label = section.label(locale);
            let selected = section == self.settings_section;
            sections = sections.child(
                crate::workspace::action(
                    ("settings-section", i),
                    label.into(),
                    move |r, c| {
                        r.settings_section = section;
                        r.settings_tab_scroll.scroll_to_item(i);
                        c.notify();
                    },
                    cx,
                )
                .role(Role::Tab)
                .aria_selected(selected)
                .track_focus(&self.settings_tab_focus[i])
                .tab_stop(selected)
                .on_key_down(cx.listener(move |r, e: &gpui::KeyDownEvent, window, c| {
                    let count = Section::ALL.len();
                    let next = match e.keystroke.key.as_str() {
                        "left" => (i + count - 1) % count,
                        "right" => (i + 1) % count,
                        "home" => 0,
                        "end" => count - 1,
                        _ => return,
                    };
                    r.settings_section = Section::ALL[next];
                    r.settings_tab_scroll.scroll_to_item(next);
                    window.focus(&r.settings_tab_focus[next], c);
                    c.stop_propagation();
                    c.notify();
                }))
                .flex_shrink_0()
                .px_3()
                .py_2()
                .text_sm()
                .whitespace_nowrap()
                .font_weight(if selected {
                    gpui::FontWeight::SEMIBOLD
                } else {
                    gpui::FontWeight::NORMAL
                })
                .text_color(if selected {
                    palette.text
                } else {
                    palette.muted
                })
                .border_b_2()
                .border_color(if selected {
                    palette.accent
                } else {
                    palette.background
                })
                .hover(|s| s.bg(palette.surface))
                .focus_visible(|s| s.border_color(palette.text))
                .child(label),
            );
        }
        let page = div()
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .gap_3()
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(crate::workspace::heading("settings-heading", title))
                    .child(button("close-settings", back, Reader::close_settings, cx)),
            )
            .child(sections);
        let panel = div()
            .id(("settings-panel", self.settings_section as usize))
            .role(Role::TabPanel)
            .aria_label(self.settings_section.label(locale))
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .gap_4()
            .pt_2();
        let content = match self.settings_section {
            Section::General => panel
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_2()
                        .child(
                            div()
                                .id("language-heading")
                                .role(Role::Heading)
                                .aria_level(3)
                                .aria_label(language_title)
                                .child(language_title),
                        )
                        .child(languages),
                )
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_2()
                        .child(
                            div()
                                .id("appearance-heading")
                                .role(Role::Heading)
                                .aria_level(3)
                                .aria_label(appearance_title)
                                .child(appearance_title),
                        )
                        .child(themes),
                )
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_2()
                        .child(t("Motion", "Animations"))
                        .child(
                            gpui_base::RadioGroup::new("motion-options")
                                .aria_label(t("Motion", "Animations"))
                                .axis(gpui::Axis::Horizontal)
                                .flex()
                                .flex_wrap()
                                .gap_2()
                                .child(crate::controls::radio(
                                    ("motion", 0usize),
                                    t("Follow system", "Suivre le système"),
                                    self.appearance.reduce_motion.is_none(),
                                    |reader, cx| {
                                        reader.appearance.reduce_motion = None;
                                        reader.save_appearance(cx);
                                    },
                                    cx,
                                ))
                                .child(crate::controls::radio(
                                    ("motion", 1usize),
                                    t("Animated", "Animées"),
                                    self.appearance.reduce_motion == Some(false),
                                    |reader, cx| {
                                        reader.appearance.reduce_motion = Some(false);
                                        reader.save_appearance(cx);
                                    },
                                    cx,
                                ))
                                .child(crate::controls::radio(
                                    ("motion", 2usize),
                                    t("Reduced motion", "Animations réduites"),
                                    self.appearance.reduce_motion == Some(true),
                                    |reader, cx| {
                                        reader.appearance.reduce_motion = Some(true);
                                        reader.save_appearance(cx);
                                    },
                                    cx,
                                )),
                        ),
                )
                .child(button(
                    "general-device-setup",
                    t("Reopen onboarding…", "Revoir la configuration initiale…").into(),
                    Reader::reopen_onboarding,
                    cx,
                ))
                .child(self.render_local_identity(cx))
                .when_some(self.render_login_item(cx), |panel, login| {
                    panel.child(login)
                })
                .when_some(self.render_app_updates(cx), |panel, updates| {
                    panel.child(updates)
                }),
            Section::Capture => panel
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_2()
                        .child(
                            div()
                                .id("recording-settings-heading")
                                .role(Role::Heading)
                                .aria_level(3)
                                .child(language(cx).pick("Recording", "Enregistrement")),
                        )
                        .child(self.recording.render_microphone(cx))
                        .child(self.render_microphone_test(cx))
                        .child(crate::recording::render_audio_preference(
                            "default-meeting-audio",
                            self.recording.default_meeting_audio(),
                            |reader, choice, cx| {
                                reader.recording.set_default_meeting_audio(choice);
                                reader.save_preferences();
                                cx.notify();
                            },
                            cx,
                        ))
                        .child(self.recording.live_caption_option(cx))
                        .child(crate::controls::switch(
                            "toggle-automatic-speakers",
                            t(
                                "Automatic speaker detection",
                                "Détection automatique des intervenants",
                            ),
                            self.speakers.automatic,
                            |reader, _, cx| reader.toggle_automatic_speakers(cx),
                            cx,
                        )),
                )
                .child(self.render_audio_retention(cx))
                .when_some(self.render_capture_privacy(cx), |panel, privacy| {
                    panel.child(privacy)
                })
                .child(self.render_indicator_settings(cx))
                .when_some(
                    self.render_meeting_advisory_settings(cx),
                    |panel, settings| panel.child(settings),
                )
                .when_some(self.render_meeting_mute_settings(cx), |panel, settings| {
                    panel.child(settings)
                })
                .when(advanced, |s| {
                    s.child(self.render_slide_text_settings(cx))
                        .child(self.render_voice_settings(cx))
                }),
            Section::Models => panel.child(self.render_models_settings(cx)),
            Section::Library => panel
                .child(self.render_transcript_timestamps(cx))
                .child(self.render_global_vocabulary(cx))
                .child(self.render_export_filename_settings(cx))
                .child(self.render_projection_maintenance(cx))
                .child(self.render_library_catalog(cx))
                .child(self.render_diagnostics(cx)),
            Section::Connections => panel
                .child(self.google_connections(cx))
                .when_some(self.render_chrome_setup(cx), |panel, chrome| {
                    panel.child(chrome)
                })
                .when(advanced, |s| {
                    s.when_some(self.render_recording_link_settings(cx), |panel, links| {
                        panel.child(links)
                    })
                    .child(self.render_remote_settings(cx))
                    .child(self.render_mcp_settings(cx))
                    .child(self.render_shared_folder_settings(cx))
                }),
        };
        page.child(content.when(!advanced_tab, |s| {
            s.child(
                div().flex().child(super::secondary_button(
                    "settings-advanced",
                    if advanced {
                        t("Fewer settings", "Moins de réglages")
                    } else {
                        t("More settings", "Plus de réglages")
                    }
                    .into(),
                    |r, c| {
                        r.settings_advanced = !r.settings_advanced;
                        c.notify();
                    },
                    cx,
                )),
            )
        }))
    }

    fn render_models_settings(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let l = language(cx);
        let p = colors(cx);
        let divider = || {
            div()
                .flex()
                .flex_col()
                .gap_3()
                .pt_4()
                .border_t_1()
                .border_color(p.border)
        };
        let recording = &self.recording;
        let setup = &self.local_setup;
        let assistant_busy = self.assistant.generating()
            || self.chat_working()
            || self.notebook_drafting()
            || self.assistant_testing();
        let testing = recording.model_guide.testing_models() || self.assistant_testing();
        let tools_open = self.models_tools_open || testing;
        let mut page = div().flex().flex_col().gap_4().child(
            div()
                .flex()
                .flex_wrap()
                .gap_2()
                .child(crate::workspace::primary(
                    "settings-recommended-setup",
                    l.pick(
                        "Review recommended setup",
                        "Voir la configuration recommandée",
                    )
                    .into(),
                    Reader::review_device_setup,
                    cx,
                ))
                .child(button(
                    "open-model-library",
                    l.pick("Open model library…", "Ouvrir la bibliothèque de modèles…")
                        .into(),
                    Reader::open_model_library,
                    cx,
                )),
        );
        page = page.child(
            divider()
                .child(
                    recording
                        .engines
                        .render_settings(recording.custom_whisper(), cx),
                )
                .child(crate::controls::field(
                    l.pick("Transcription model", "Modèle de transcription"),
                    recording.model_guide.render_model_picker(false, false, cx),
                )),
        );
        let mut assistant = divider().child(crate::controls::switch(
            "toggle-assistant",
            l.pick("Enable local assistant", "Activer l’assistant local"),
            self.assistant.enabled,
            |reader, _, cx| reader.toggle_assistant(cx),
            cx,
        ));
        if setup.installing() {
            assistant = assistant.child(setup.render_transfer(cx));
        } else if self.assistant.enabled {
            assistant = assistant.child(setup.render_assistant(
                AssistantTask::Question,
                true,
                assistant_busy,
                cx,
            ));
        }
        page = page.child(assistant);
        if let Some(updates) = self.render_runtime_updates(cx) {
            page = page.child(divider().child(updates));
        }
        if !testing {
            page = page.child(
                button(
                    "models-advanced-tools",
                    if tools_open {
                        l.pick(
                            "Hide model tests and tools",
                            "Masquer les tests et outils des modèles",
                        )
                    } else {
                        l.pick("Model tests and tools…", "Tests et outils des modèles…")
                    }
                    .into(),
                    |reader, cx| {
                        reader.models_tools_open = !reader.models_tools_open;
                        cx.notify();
                    },
                    cx,
                )
                .aria_expanded(tools_open),
            );
        }
        if tools_open {
            page = page
                .child(divider().child(recording.model_guide.render_calibration(cx)))
                .child(self.render_assistant_calibration(cx))
                .child(divider().child(setup.render_semantic_search(cx)))
                .when(
                    self.assistant.enabled && !assistant_busy && !setup.installing(),
                    |page| {
                        page.child(
                            divider()
                                .child(l.pick(
                                    "Custom assistant files",
                                    "Fichiers personnalisés de l’assistant",
                                ))
                                .child(setup.render_custom_assistant_files(cx)),
                        )
                    },
                )
                .when(!setup.installing(), |page| {
                    page.child(
                        divider()
                            .child(
                                div()
                                    .id("media-settings-heading")
                                    .role(Role::Heading)
                                    .aria_level(3)
                                    .child(l.pick("Media imports", "Imports multimédias")),
                            )
                            .child(setup.render_media(cx)),
                    )
                });
        }
        page
    }

    fn save_appearance(&mut self, cx: &mut Context<Self>) {
        self.appearance.apply(cx.window_appearance(), cx);
        self.status.clear();
        self.save_preferences();
        cx.notify();
    }

    fn render_transcript_timestamps(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let locale = language(cx);
        let title = locale.pick("Transcript timestamps", "Horodatage des transcriptions");
        let mut choices = gpui_base::RadioGroup::new("timestamp-options")
            .aria_label(title)
            .axis(gpui::Axis::Horizontal)
            .flex()
            .flex_wrap()
            .gap_2();
        for (index, (style, label)) in [
            (
                TimestampStyle::Elapsed,
                locale.pick("Elapsed time", "Temps écoulé"),
            ),
            (
                TimestampStyle::Clock,
                locale.pick("Time of day", "Heure de la journée"),
            ),
            (TimestampStyle::Hidden, locale.pick("Hidden", "Masqués")),
        ]
        .into_iter()
        .enumerate()
        {
            choices = choices.child(crate::controls::radio(
                ("reader-timestamp-style", index),
                label,
                style == self.transcript_timestamps,
                move |reader, cx| {
                    reader.transcript_timestamps = style;
                    reader.save_preferences();
                    cx.notify();
                },
                cx,
            ));
        }
        div()
            .flex()
            .flex_col()
            .gap_2()
            .child(
                div()
                    .id("reader-timestamp-heading")
                    .role(Role::Heading)
                    .aria_level(3)
                    .aria_label(title)
                    .child(title),
            )
            .child(choices)
    }

    fn render_capture_privacy(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if !cfg!(any(windows, target_os = "macos")) {
            return None;
        }
        let locale = language(cx);
        let heading = locale.pick("Screen sharing", "Partage d’écran");
        let mut section = div().flex().flex_col().gap_2().child(
            div()
                .id("capture-privacy-heading")
                .role(Role::Heading)
                .aria_level(3)
                .aria_label(heading)
                .child(heading),
        );
        if crate::window_privacy::available() {
            section = section.child(crate::controls::switch(
                "toggle-capture-privacy",
                locale.pick(
                    "Hide app windows during screen sharing",
                    "Masquer les fenêtres pendant le partage d’écran",
                ),
                self.exclude_app_windows_from_capture,
                |reader, _, cx| reader.toggle_capture_privacy(cx),
                cx,
            ));
        } else {
            section = section
                .child(div().text_sm().child(locale.pick(
                    "Sharing your entire screen can show your notebook. Hide Sonafolio before sharing. You can still control recording from the menu bar.",
                    "Le partage de tout l’écran peut afficher votre carnet. Masquez Sonafolio avant de partager. L’enregistrement reste accessible depuis la barre des menus.",
                )))
                .child(button(
                    "hide-sonafolio",
                    locale.pick("Hide Sonafolio (⌘H)", "Masquer Sonafolio (⌘H)").into(),
                    |_, cx| cx.defer(|cx| cx.hide()),
                    cx,
                ));
        }
        if !self.capture_privacy_message.is_empty() {
            section = section.child(
                div()
                    .id("capture-privacy-message")
                    .role(Role::Status)
                    .aria_label(self.capture_privacy_message.clone())
                    .text_sm()
                    .child(self.capture_privacy_message.clone()),
            );
        }
        Some(section.into_any_element())
    }

    fn toggle_capture_privacy(&mut self, cx: &mut Context<Self>) {
        if !crate::window_privacy::available() {
            return;
        }
        let reader = cx.weak_entity();
        cx.defer(move |cx| {
            _ = reader.update(cx, |reader, cx| reader.apply_capture_privacy(cx));
        });
    }

    fn apply_capture_privacy(&mut self, cx: &mut Context<Self>) {
        let previous = self.exclude_app_windows_from_capture;
        let result = self.set_app_capture_privacy(!previous, cx).and_then(|()| {
            self.exclude_app_windows_from_capture = !previous;
            self.try_save_preferences()
        });
        if result.is_err() {
            self.exclude_app_windows_from_capture = previous;
            _ = self.set_app_capture_privacy(previous, cx);
        }
        self.capture_privacy_message = result
            .err()
            .map(|error| {
                language(cx).pick(
                    format!("Could not change screen sharing protection. {error}"),
                    format!("Impossible de modifier la protection du partage d’écran. {error}"),
                )
            })
            .unwrap_or_default();
        cx.notify();
    }

    fn set_app_capture_privacy(
        &self,
        exclude: bool,
        cx: &mut Context<Self>,
    ) -> std::io::Result<()> {
        self.main_window
            .update(cx, |_, window, _| {
                crate::window_privacy::apply(window, exclude)
            })
            .map_err(std::io::Error::other)??;
        self.recording_indicator
            .apply_app_capture_exclusion(exclude, cx)?;
        self.meeting_advisories.apply_capture_exclusion(exclude, cx)
    }
}

pub(super) fn option(
    id: (&'static str, usize),
    label: &str,
    selected: bool,
    activate: impl Fn(&mut Reader, &mut Context<Reader>) + Clone + 'static,
    cx: &mut Context<Reader>,
) -> AnyElement {
    if selected {
        div()
            .id(id)
            .role(Role::Status)
            .aria_label(language(cx).pick(
                format!("{label}, selected"),
                format!("{label}, option sélectionnée"),
            ))
            .bg(colors(cx).selected)
            .rounded_md()
            .px_3()
            .py_2()
            .child(label.to_owned())
            .into_any_element()
    } else {
        button(id, label.to_owned(), activate, cx).into_any_element()
    }
}
