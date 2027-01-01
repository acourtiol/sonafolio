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
    Downloads,
}

#[derive(Clone, Copy)]
pub(super) enum MeetingSetting {
    Identity,
    Vocabulary,
    Voices,
}
impl MeetingSetting {
    fn title(self) -> &'static str {
        match self {
            Self::Identity => "your-identity",
            Self::Vocabulary => "vocabulary",
            Self::Voices => "saved-voices",
        }
    }
}

impl Section {
    const ALL: [Self; 6] = [
        Self::General,
        Self::Capture,
        Self::Models,
        Self::Library,
        Self::Connections,
        Self::Downloads,
    ];

    fn label(self, locale: super::appearance::Language) -> &'static str {
        match self {
            Self::General => locale.text("general"),
            Self::Capture => locale.text("recording-presentations"),
            Self::Models => locale.text("models-hardware"),
            Self::Library => locale.text("library-privacy"),
            Self::Connections => locale.text("connections"),
            Self::Downloads => locale.text("downloads"),
        }
    }
}

fn expanded_settings(border: gpui::Rgba) -> gpui::Div {
    div()
        .ml_3()
        .pl_4()
        .py_4()
        .border_l_1()
        .border_color(border)
        .flex()
        .flex_col()
        .gap_5()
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

    pub(super) fn select_settings_section(&mut self, section: Section, cx: &mut Context<Self>) {
        self.settings_section = section;
        if section == Section::Downloads {
            self.review_selected_runtimes(cx);
        }
        cx.notify();
    }

    pub(super) fn close_settings(&mut self, cx: &mut Context<Self>) {
        if self.loading {
            return;
        }
        if self
            .global_vocabulary_editor
            .as_ref()
            .is_some_and(|editor| editor.is_dirty())
        {
            self.global_vocabulary_message = language(cx)
                .text("save-or-cancel-the-vocabulary-edits-before")
                .into();
            cx.notify();
            return;
        }
        self.global_vocabulary_editor = None;
        self.global_vocabulary_message.clear();
        self.stop_microphone_test(cx);
        self.export_filename_editor = None;
        self.local_identity_editor = None;
        self.cancel_speech_calibration(cx);
        self.cancel_assistant_calibration(cx);
        self.meeting_setting = None;
        self.settings_open = false;
        cx.notify();
    }

    fn render_global_vocabulary(&self, cx: &mut Context<Reader>) -> impl IntoElement {
        let locale = language(cx);
        let mut section = div()
            .id("global-vocabulary-settings")
            .flex()
            .flex_col()
            .gap_2();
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
                section = section.when(!self.loading, |panel| {
                    panel.child(button(
                        "reload-global-vocabulary",
                        locale
                            .text("reload-latest-and-discard-unsaved-edits")
                            .into(),
                        Reader::reload_global_vocabulary,
                        cx,
                    ))
                });
            }
        } else {
            section =
                section
                    .child(div().max_w(gpui::px(720.)).text_sm().child(
                        locale.text("names-expressions-and-spelling-corrections-here-apply"),
                    ))
                    .child(button(
                        "edit-global-vocabulary",
                        locale.text("edit-vocabulary").into(),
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
                        locale.text("try-again").into(),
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
        let heading = locale.text("audio-retention");
        let explanation = locale.text("applies-to-new-recordings-and-imports-transcript");
        let mut choices = gpui_base::RadioGroup::new("audio-retention-options")
            .aria_label(heading)
            .axis(gpui::Axis::Horizontal)
            .flex()
            .flex_wrap()
            .gap_2();
        for (index, (retention, label)) in [
            (AudioRetention::Flac, locale.text("flac-lossless-smaller")),
            (AudioRetention::Wav, locale.text("wav-lossless-larger")),
            (
                AudioRetention::TranscriptOnly,
                locale.text("transcript-only"),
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
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .id("audio-retention-heading")
                            .role(Role::Heading)
                            .aria_level(3)
                            .map(crate::typography::group)
                            .aria_label(heading)
                            .child(heading),
                    )
                    .child(crate::controls::help("retention-help", explanation, cx)),
            )
            .child(choices)
            .when(selected == AudioRetention::TranscriptOnly, |section| {
                section.child(
                    div()
                        .max_w(gpui::px(720.))
                        .text_sm()
                        .child(locale.text("imports-always-keep-the-original-file-unchanged")),
                )
            })
    }

    pub(super) fn render_settings(
        &self,
        sidebar: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let locale = language(cx);

        if let Some(setting) = self.meeting_setting {
            let detail = match setting {
                MeetingSetting::Identity => self.render_local_identity(cx).into_any_element(),
                MeetingSetting::Vocabulary => self.render_global_vocabulary(cx).into_any_element(),
                MeetingSetting::Voices => self.render_voice_settings(cx).into_any_element(),
            };
            return div()
                .id("meeting-preference")
                .flex()
                .flex_col()
                .gap_5()
                .flex_1()
                .min_h_0()
                .overflow_y_scroll()
                .child(
                    crate::back_button(
                        "settings-return",
                        locale.text("back").into(),
                        |r, c| {
                            if r.loading {
                                return;
                            }
                            if r.global_vocabulary_editor
                                .as_ref()
                                .is_some_and(|e| e.is_dirty())
                            {
                                r.global_vocabulary_message = language(c)
                                    .text("save-or-cancel-the-vocabulary-edits-before")
                                    .into();
                            } else {
                                r.global_vocabulary_editor = None;
                                r.local_identity_editor = None;
                                r.meeting_setting = None;
                                r.focus_setting = true;
                            }
                            c.notify();
                        },
                        cx,
                    )
                    .track_focus(&self.setting_focus),
                )
                .child(crate::workspace::heading(
                    "meeting-setting-title",
                    locale.text(setting.title()),
                ))
                .child(detail)
                .into_any_element();
        }
        let title = locale.text("settings");
        let system = locale.text("follow-system");
        let back = locale.text("back").to_owned();
        let language_title = locale.text("language");
        let appearance_title = locale.text("appearance");
        let light = locale.text("light");
        let dark = locale.text("dark");
        let language_options = std::iter::once((UiLanguage::System, system.into(), true))
            .chain(super::appearance::Language::published().map(|language| {
                (
                    UiLanguage::Explicit(language),
                    language.text("locale-name").into(),
                    true,
                )
            }))
            .collect();
        let languages = crate::controls::select(
            "language-options",
            language_title,
            Some(self.appearance.language),
            language_options,
            None,
            |reader, choice, cx| {
                reader.appearance.language = choice;
                reader.save_appearance(cx);
            },
            cx,
        );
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
        let palette = colors(cx);
        let mut sections = div()
            .id("settings-tabs")
            .role(Role::TabList)
            .aria_label(title)
            .flex()
            .min_w_0()
            .flex_shrink_0()
            .gap_1()
            .when(sidebar, |s| {
                s.flex_col().w(gpui::px(216.)).border_r_1().pr_4().pt_1()
            })
            .when(!sidebar, |s| s.flex_wrap().border_b_1().pb_3())
            .border_color(palette.border);
        for (i, section) in Section::ALL.into_iter().enumerate() {
            let label = match section {
                Section::Capture if !sidebar => locale.text("tab-recording"),
                Section::Models if !sidebar => locale.text("tab-models"),
                Section::Library if !sidebar => locale.text("tab-library"),
                _ => section.label(locale),
            };
            let selected = section == self.settings_section;
            sections = sections.child(
                crate::workspace::action(
                    ("settings-section", i),
                    label.into(),
                    move |r, c| r.select_settings_section(section, c),
                    cx,
                )
                .role(Role::Tab)
                .aria_selected(selected)
                .track_focus(&self.settings_tab_focus[i])
                .tab_stop(selected)
                .on_key_down(cx.listener(move |r, e: &gpui::KeyDownEvent, window, c| {
                    let count = Section::ALL.len();
                    let next = match e.keystroke.key.as_str() {
                        "left" if !sidebar => (i + count - 1) % count,
                        "right" if !sidebar => (i + 1) % count,
                        "up" if sidebar => (i + count - 1) % count,
                        "down" if sidebar => (i + 1) % count,
                        "home" => 0,
                        "end" => count - 1,
                        _ => return,
                    };
                    r.select_settings_section(Section::ALL[next], c);
                    window.focus(&r.settings_tab_focus[next], c);
                    c.stop_propagation();
                    c.notify();
                }))
                .flex_shrink_0()
                .flex()
                .items_center()
                .justify_start()
                .gap_2()
                .px_3()
                .py_2()
                .min_h(gpui::px(36.))
                .text_sm()
                .rounded_md()
                .bg(if selected {
                    palette.selected
                } else {
                    palette.background
                })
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
                .border_1()
                .border_color(if selected {
                    palette.border
                } else {
                    gpui::rgba(0)
                })
                .hover(|s| s.bg(palette.surface))
                .focus_visible(|s| s.border_color(palette.text))
                .child(label)
                .when(
                    section == Section::Downloads && self.downloads_need_attention(),
                    |tab| {
                        tab.child(
                            div()
                                .size(gpui::px(6.))
                                .flex_shrink_0()
                                .rounded_full()
                                .bg(palette.accent),
                        )
                    },
                ),
            );
        }
        let page = div()
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .gap_5()
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .flex_wrap()
                    .gap_2()
                    .child(crate::workspace::heading("settings-heading", title))
                    .child(crate::back_button(
                        "close-settings",
                        back,
                        Reader::close_settings,
                        cx,
                    )),
            );
        let current = self.settings_section as usize;
        let panel = div()
            .id(("settings-panel", current))
            .role(Role::TabPanel)
            .aria_label(self.settings_section.label(locale))
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .track_scroll(&self.settings_scroll[current])
            .overflow_y_scroll()
            .px_1();
        let body = div()
            .w_full()
            .px_4()
            .flex()
            .flex_col()
            .gap_5()
            .pb_10()
            .child(
                div()
                    .id("settings-section-heading")
                    .role(Role::Heading)
                    .aria_level(2)
                    .map(crate::typography::section)
                    .child(self.settings_section.label(locale)),
            );
        let group = || {
            div()
                .flex()
                .flex_col()
                .min_w_0()
                .gap_4()
                .pt_5()
                .border_t_1()
                .border_color(palette.border)
        };
        let content = match self.settings_section {
            Section::General => body
                .child({
                    let mut index = div().flex().flex_col().gap_2().child(
                        div()
                            .id("settings-inventory")
                            .role(Role::Heading)
                            .aria_level(3)
                            .map(crate::typography::group)
                            .child(locale.text("meeting-settings-index")),
                    );
                    for (i, (setting, hint)) in [
                        (MeetingSetting::Identity, "identity-scope"),
                        (MeetingSetting::Vocabulary, "vocabulary-scope"),
                        (MeetingSetting::Voices, "voice-scope"),
                    ]
                    .into_iter()
                    .enumerate()
                    {
                        let label = locale.text(setting.title());
                        let value = match setting {
                            MeetingSetting::Identity
                                if !self.local_identity.name.trim().is_empty() =>
                            {
                                self.local_identity.name.clone()
                            }
                            MeetingSetting::Vocabulary => locale.text("edit-vocabulary").into(),
                            MeetingSetting::Voices => locale.text("manage-saved-voices").into(),
                            _ => locale.text("preference-unset").into(),
                        };
                        index = index.child(
                            crate::workspace::action(
                                ("meeting-setting", i),
                                format!("{}, {}, {}", label, value, locale.text(hint)),
                                move |r, c| {
                                    r.last_setting = i;
                                    r.meeting_setting = Some(setting);
                                    match setting {
                                        MeetingSetting::Voices => r.open_voice_settings(c),
                                        MeetingSetting::Vocabulary => r.edit_global_vocabulary(c),
                                        _ => {}
                                    }
                                    r.focus_setting = true;
                                    c.notify();
                                },
                                cx,
                            )
                            .when(i == self.last_setting, |s| {
                                s.track_focus(&self.setting_focus)
                            })
                            .w_full()
                            .flex()
                            .items_center()
                            .gap_3()
                            .px_3()
                            .py_2()
                            .min_h(gpui::px(44.))
                            .border_b_1()
                            .border_color(palette.border)
                            .hover(|s| s.bg(palette.selected))
                            .focus_visible(|s| s.border_1().border_color(palette.accent))
                            .tooltip(move |_, c| {
                                c.new(|_| crate::workspace::Tooltip(locale.text(hint).into()))
                                    .into()
                            })
                            .child(
                                div()
                                    .flex_1()
                                    .font_weight(gpui::FontWeight::MEDIUM)
                                    .child(label),
                            )
                            .child(
                                div()
                                    .min_w_0()
                                    .text_sm()
                                    .text_color(palette.muted)
                                    .child(value),
                            ),
                        );
                    }
                    index
                })
                .child(
                    group()
                        .child(crate::controls::field(language_title, languages))
                        .child(crate::controls::field(appearance_title, themes))
                        .child(crate::controls::field(
                            locale.text("motion"),
                            gpui_base::RadioGroup::new("motion-options")
                                .aria_label(locale.text("motion"))
                                .axis(gpui::Axis::Horizontal)
                                .flex()
                                .flex_wrap()
                                .gap_2()
                                .child(crate::controls::radio(
                                    ("motion", 0usize),
                                    locale.text("follow-system"),
                                    self.appearance.reduce_motion.is_none(),
                                    |reader, cx| {
                                        reader.appearance.reduce_motion = None;
                                        reader.save_appearance(cx);
                                    },
                                    cx,
                                ))
                                .child(crate::controls::radio(
                                    ("motion", 1usize),
                                    locale.text("animated"),
                                    self.appearance.reduce_motion == Some(false),
                                    |reader, cx| {
                                        reader.appearance.reduce_motion = Some(false);
                                        reader.save_appearance(cx);
                                    },
                                    cx,
                                ))
                                .child(crate::controls::radio(
                                    ("motion", 2usize),
                                    locale.text("reduced-motion"),
                                    self.appearance.reduce_motion == Some(true),
                                    |reader, cx| {
                                        reader.appearance.reduce_motion = Some(true);
                                        reader.save_appearance(cx);
                                    },
                                    cx,
                                )),
                        )),
                )
                .when_some(self.render_login_item(cx), |panel, login| {
                    panel.child(group().child(login))
                })
                .child(group().items_start().child(button(
                    "general-device-setup",
                    locale.text("reopen-onboarding").into(),
                    Reader::reopen_onboarding,
                    cx,
                ))),
            Section::Capture => body
                .when(cfg!(target_os = "macos"), |body| {
                    body.child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_2()
                            .child(crate::controls::disclosure(
                                "capture-permissions",
                                locale.text("mac-access-title"),
                                self.capture_permissions,
                                |r, c| {
                                    r.capture_permissions = !r.capture_permissions;
                                    c.notify();
                                },
                                cx,
                            ))
                            .when(self.capture_permissions, |s| {
                                s.children(crate::permissions::panel(cx, false))
                            }),
                    )
                })
                .child(
                    group()
                        .child(
                            div()
                                .id("recording-settings-heading")
                                .role(Role::Heading)
                                .aria_level(3)
                                .map(crate::typography::group)
                                .child(locale.text("recording-recording")),
                        )
                        .child(self.recording.render_microphone(self, cx))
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
                            locale.text("automatic-speaker-detection"),
                            self.speakers.automatic,
                            |reader, _, cx| reader.toggle_automatic_speakers(cx),
                            cx,
                        )),
                )
                .child(group().child(self.render_audio_retention(cx)))
                .child(
                    group()
                        .flex_row()
                        .flex_wrap()
                        .items_center()
                        .child(crate::controls::switch(
                            "refine-after-recording",
                            locale.text("refine-after-recording"),
                            self.recording.refine_after_recording,
                            Reader::set_refine_after_recording,
                            cx,
                        ))
                        .child(crate::controls::help(
                            "refine-help",
                            locale.text("refine-after-recording-help"),
                            cx,
                        )),
                )
                .when_some(self.render_capture_privacy(cx), |panel, privacy| {
                    panel.child(group().child(privacy))
                })
                .child(
                    group()
                        .child(self.render_indicator_settings(cx))
                        .child(self.render_live_speaker_settings(cx)),
                )
                .when_some(
                    self.render_meeting_advisory_settings(cx),
                    |panel, settings| panel.child(group().child(settings)),
                )
                .when_some(self.render_meeting_mute_settings(cx), |panel, settings| {
                    panel.child(group().child(settings))
                })
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .child(crate::controls::disclosure(
                            "capture-advanced",
                            locale.text("advanced-recording-settings"),
                            self.capture_advanced,
                            |reader, cx| {
                                reader.capture_advanced = !reader.capture_advanced;
                                cx.notify();
                            },
                            cx,
                        ))
                        .when(self.capture_advanced, |s| {
                            s.child(
                                expanded_settings(palette.border)
                                    .child(self.render_slide_text_settings(cx)),
                            )
                        }),
                ),
            Section::Models => body.child(self.render_models_settings(cx)),
            Section::Library => body
                .child(group().child(self.render_transcript_timestamps(cx)))
                .child(group().child(self.render_export_filename_settings(cx)))
                .child(group().child(self.render_projection_maintenance(cx)))
                .child(group().child(self.render_library_catalog(cx)))
                .child(group().child(self.render_diagnostics(cx))),
            Section::Connections => body
                .child(self.google_connections(cx))
                .child(group().child(self.render_mcp_settings(cx)))
                .when_some(self.render_chrome_setup(cx), |panel, chrome| {
                    panel.child(group().child(chrome))
                })
                .child(group().child(self.render_shared_folder_settings(cx)))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .child(crate::controls::disclosure(
                            "connections-advanced",
                            locale.text("advanced-connection-settings"),
                            self.connections_advanced,
                            |reader, cx| {
                                reader.connections_advanced = !reader.connections_advanced;
                                cx.notify();
                            },
                            cx,
                        ))
                        .when(self.connections_advanced, |s| {
                            s.child(expanded_settings(palette.border).when_some(
                                self.render_recording_link_settings(cx),
                                |panel, links| panel.child(links),
                            ))
                        }),
                ),
            Section::Downloads => body
                .when_some(self.render_app_updates(cx), |panel, updates| {
                    panel.child(group().child(updates))
                })
                .child(self.render_downloads(cx)),
        };
        page.child(
            div()
                .flex()
                .flex_1()
                .min_h_0()
                .min_w_0()
                .gap_5()
                .when(!sidebar, |layout| layout.flex_col())
                .child(sections)
                .child(panel.child(content)),
        )
        .into_any_element()
    }

    fn render_models_settings(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let l = language(cx);
        let p = colors(cx);
        let divider = || {
            div()
                .flex()
                .flex_col()
                .gap_4()
                .pt_5()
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
        let device = recording
            .model_guide
            .onboarding_device_label(l, recording.engines.gpu_names())
            .unwrap_or_else(|| l.text("checking-this-device").to_owned());
        let mut page = div()
            .flex()
            .flex_col()
            .gap_5()
            .child(
                div()
                    .w_full()
                    .min_w_0()
                    .max_w(gpui::px(720.))
                    .whitespace_normal()
                    .text_sm()
                    .text_color(p.muted)
                    .child(device),
            )
            .child(
                crate::controls::action_row()
                    .child(crate::workspace::primary(
                        "settings-recommended-setup",
                        l.text("review-recommended-setup").into(),
                        Reader::review_device_setup,
                        cx,
                    ))
                    .child(button(
                        "open-model-library",
                        l.text("open-model-library").into(),
                        Reader::open_model_library,
                        cx,
                    )),
            );
        let expanded = self.models_choices_open;
        page = page.child(crate::controls::disclosure(
            "model-choices",
            l.text("model-choices"),
            expanded,
            |r, c| {
                r.models_choices_open = !r.models_choices_open;
                c.notify()
            },
            cx,
        ));
        page = page.when(expanded, |v| {
            v.child(
                divider()
                    .children(recording.model_guide.render_hardware_warning(
                        "settings-hardware-warning",
                        true,
                        cx,
                    ))
                    .child(
                        recording
                            .engines
                            .render_settings(recording.custom_whisper(), cx),
                    )
                    .child(crate::controls::field(
                        l.text("live-model-choice"),
                        recording.model_guide.render_model_picker(false, true, cx),
                    ))
                    .child(crate::controls::field(
                        l.text("final-model-choice"),
                        recording.model_guide.render_model_picker(false, false, cx),
                    )),
            )
        });
        if let Some(id) = recording.engines.pending_publisher() {
            page = page.child(self.render_component_download(&id, cx));
        }
        let mut assistant = divider().child(crate::controls::switch(
            "toggle-assistant",
            l.text("enable-local-assistant"),
            self.assistant.enabled,
            |reader, _, cx| reader.toggle_assistant(cx),
            cx,
        ));
        if self.assistant.enabled && expanded {
            assistant = assistant.child(setup.render_assistant(
                AssistantTask::Question,
                true,
                assistant_busy,
                cx,
            ));
        }
        if self.assistant.enabled
            && let Some(id) = setup.pending_publisher()
        {
            assistant = assistant.child(self.render_component_download(&id, cx));
        }
        page.child(assistant).child(
            div()
                .flex()
                .flex_col()
                .child(crate::controls::disclosure(
                    "models-advanced-tools",
                    l.text("model-tests-and-tools"),
                    tools_open,
                    |reader, cx| {
                        reader.models_tools_open = !reader.models_tools_open;
                        cx.notify();
                    },
                    cx,
                ))
                .when(tools_open, |section| {
                    section.child(
                        expanded_settings(p.border)
                            .child(recording.model_guide.render_calibration(cx))
                            .child(self.render_assistant_calibration(cx))
                            .child(divider().child(setup.render_semantic_search(cx))),
                    )
                }),
        )
    }

    fn save_appearance(&mut self, cx: &mut Context<Self>) {
        self.appearance.apply(cx.window_appearance(), cx);
        self.status.clear();
        self.save_preferences();
        cx.notify();
    }

    fn render_transcript_timestamps(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let locale = language(cx);
        let title = locale.text("transcript-timestamps");
        let mut choices = gpui_base::RadioGroup::new("timestamp-options")
            .aria_label(title)
            .axis(gpui::Axis::Horizontal)
            .flex()
            .flex_wrap()
            .gap_2();
        for (index, (style, label)) in [
            (TimestampStyle::Elapsed, locale.text("elapsed-time")),
            (TimestampStyle::Clock, locale.text("time-of-day")),
            (TimestampStyle::Hidden, locale.text("hidden")),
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
                    .map(crate::typography::group)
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
        let heading = locale.text("screen-sharing");
        let mut section = div().flex().flex_col().gap_2().child(
            div()
                .id("capture-privacy-heading")
                .role(Role::Heading)
                .aria_level(3)
                .map(crate::typography::group)
                .aria_label(heading)
                .child(heading),
        );
        if crate::window_privacy::available() {
            section = section.child(crate::controls::switch(
                "toggle-capture-privacy",
                locale.text("hide-app-windows-during-screen-sharing"),
                self.exclude_app_windows_from_capture,
                |reader, _, cx| reader.toggle_capture_privacy(cx),
                cx,
            ));
        } else {
            section = section
                .child(
                    div()
                        .max_w(gpui::px(720.))
                        .text_sm()
                        .child(locale.text("sharing-your-entire-screen-can-show-your")),
                )
                .child(button(
                    "hide-sonafolio",
                    locale.text("hide-sonafolio-h").into(),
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
                language(cx).message(
                    "could-not-change-screen-sharing-protection",
                    &[("error", (error).to_string())],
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
        self.apply_companion_capture_privacy(exclude, cx)?;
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
    crate::controls::radio(id, label.to_owned(), selected, activate, cx).into_any_element()
}
