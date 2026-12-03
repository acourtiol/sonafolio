use super::{
    Reader,
    appearance::{UiLanguage, UiTheme, colors, language},
    button,
    runtime_setup::AssistantTask,
};
use gpui::{AnyElement, Context, Role, div, prelude::*};
use localscribe_notebook::exports::TimestampStyle;
use localscribe_recorder::AudioRetention;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Section {
    General,
    Capture,
    Models,
    Library,
    Connections,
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
        let mut choices = div().flex().flex_wrap().gap_2();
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
            choices = choices.child(option(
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
        let mut languages = div().flex().flex_wrap().gap_2();
        for (index, (choice, label)) in [
            (UiLanguage::System, system),
            (UiLanguage::English, "English"),
            (UiLanguage::French, "Français"),
        ]
        .into_iter()
        .enumerate()
        {
            languages = languages.child(option(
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
        let mut themes = div().flex().flex_wrap().gap_2();
        for (index, (choice, label)) in [
            (UiTheme::System, system),
            (UiTheme::Light, light),
            (UiTheme::Dark, dark),
        ]
        .into_iter()
        .enumerate()
        {
            themes = themes.child(option(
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
        let mut sections = div().flex().flex_wrap().gap_1();
        for (i, (section, label)) in [
            (Section::General, t("General", "Général")),
            (
                Section::Capture,
                t("Recording & presentations", "Capture et présentations"),
            ),
            (
                Section::Models,
                t("Models & hardware", "Modèles et matériel"),
            ),
            (
                Section::Library,
                t("Library & privacy", "Bibliothèque et confidentialité"),
            ),
            (Section::Connections, t("Connections", "Connexions")),
        ]
        .into_iter()
        .enumerate()
        {
            if !advanced && matches!(section, Section::Models | Section::Library) {
                continue;
            }
            sections = sections.child(option(
                ("settings-section", i),
                label,
                self.settings_section == section,
                move |r, c| {
                    r.settings_section = section;
                    c.notify();
                },
                cx,
            ));
        }
        sections = sections.child(button(
            "settings-advanced",
            if advanced {
                t("Hide advanced", "Masquer les réglages avancés")
            } else {
                t("Advanced…", "Réglages avancés…")
            }
            .into(),
            move |r, c| {
                r.settings_advanced = !advanced;
                if advanced_tab {
                    r.settings_section = Section::General;
                }
                c.notify();
            },
            cx,
        ));
        let panel = div()
            .id("settings-panel")
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .gap_4()
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(crate::workspace::heading("settings-heading", title))
                    .child(button("close-settings", back, Reader::close_settings, cx)),
            )
            .child(sections);
        match self.settings_section {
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
                            div()
                                .flex()
                                .flex_wrap()
                                .gap_2()
                                .child(option(
                                    ("motion", 0),
                                    t("Follow system", "Suivre le système"),
                                    self.appearance.reduce_motion.is_none(),
                                    |reader, cx| {
                                        reader.appearance.reduce_motion = None;
                                        reader.save_appearance(cx);
                                    },
                                    cx,
                                ))
                                .child(option(
                                    ("motion", 1),
                                    t("Animated", "Animées"),
                                    self.appearance.reduce_motion == Some(false),
                                    |reader, cx| {
                                        reader.appearance.reduce_motion = Some(false);
                                        reader.save_appearance(cx);
                                    },
                                    cx,
                                ))
                                .child(option(
                                    ("motion", 2),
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
                    t(
                        "Set up local features…",
                        "Configurer les fonctions locales…",
                    )
                    .into(),
                    Reader::review_device_setup,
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
                        .child(
                            div().flex().child(button(
                                "toggle-automatic-speakers",
                                if self.speakers.automatic {
                                    t(
                                        "Automatic speaker detection · On",
                                        "Détection automatique des intervenants · Activée",
                                    )
                                } else {
                                    t(
                                        "Automatic speaker detection · Off",
                                        "Détection automatique des intervenants · Désactivée",
                                    )
                                }
                                .into(),
                                Reader::toggle_automatic_speakers,
                                cx,
                            )),
                        ),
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
            Section::Models => panel
                .when_some(self.render_runtime_updates(cx), |panel, updates| {
                    panel.child(updates)
                })
                .child(button(
                    "settings-recommended-setup",
                    t(
                        "Review recommended setup",
                        "Voir la configuration recommandée",
                    )
                    .into(),
                    Reader::review_device_setup,
                    cx,
                ))
                .child(div().flex().child(button(
                    "open-model-library",
                    t("Open model library…", "Ouvrir la bibliothèque de modèles…").into(),
                    Reader::open_model_library,
                    cx,
                )))
                .child(
                    self.recording
                        .engines
                        .render_settings(self.recording.custom_whisper(), cx),
                )
                .child(self.recording.model_guide.render_calibration(cx))
                .child(
                    div().flex().child(button(
                        "toggle-assistant",
                        if self.assistant.enabled {
                            t("Assistant · On", "Assistant · Activé")
                        } else {
                            t("Assistant · Off", "Assistant · Désactivé")
                        }
                        .into(),
                        Reader::toggle_assistant,
                        cx,
                    )),
                )
                .when(self.local_setup.installing(), |panel| {
                    panel.child(self.local_setup.render_transfer(cx))
                })
                .when(!self.local_setup.installing(), |panel| {
                    panel
                        .child(self.local_setup.render_assistant(
                            AssistantTask::Question,
                            true,
                            self.assistant.generating()
                                || self.chat_working()
                                || self.notebook_drafting()
                                || self.assistant_testing(),
                            cx,
                        ))
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .gap_2()
                                .child(
                                    div()
                                        .id("media-settings-heading")
                                        .role(Role::Heading)
                                        .aria_level(3)
                                        .child(
                                            language(cx)
                                                .pick("Media imports", "Imports multimédias"),
                                        ),
                                )
                                .child(self.local_setup.render_media(cx)),
                        )
                })
                .child(self.render_assistant_calibration(cx))
                .child(self.local_setup.render_semantic_search(cx)),
            Section::Library => panel
                .child(self.render_transcript_timestamps(cx))
                .child(self.render_global_vocabulary(cx))
                .child(self.render_export_filename_settings(cx))
                .child(self.render_projection_maintenance(cx))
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
        }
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
        let mut choices = div().flex().flex_wrap().gap_2();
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
            choices = choices.child(option(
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
            let label = if self.exclude_app_windows_from_capture {
                locale.pick(
                    "Hide app windows during screen sharing · On",
                    "Masquer les fenêtres pendant le partage d’écran · Activé",
                )
            } else {
                locale.pick(
                    "Hide app windows during screen sharing · Off",
                    "Masquer les fenêtres pendant le partage d’écran · Désactivé",
                )
            };
            section = section.child(button(
                "toggle-capture-privacy",
                label.into(),
                Reader::toggle_capture_privacy,
                cx,
            ));
        } else {
            section = section
                .child(div().text_sm().child(locale.pick(
                    "Sharing your entire screen can show your notebook. Hide Sonafolio before sharing. You can still control recording from the menu bar.",
                    "Le partage de tout l’écran peut afficher votre carnet. Masquez Sonafolio avant de partager. L’enregistrement reste accessible depuis la barre des menus.",
                )))
                .child(button(
                    "hide-localscribe",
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
