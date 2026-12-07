use super::*;
use crate::{appearance::colors, button, text_entry::TextEntry, timestamp};
use gpui::{
    AnyElement, App, Bounds, Entity, IntoElement, Render, TitlebarOptions, WeakEntity, Window,
    WindowBounds, WindowOptions, div, point, prelude::*, px, size,
};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Tab {
    Notes,
    Prep,
    Transcript,
    Summary,
    Ask,
}

impl Tab {
    fn label(self) -> &'static str {
        match self {
            Self::Notes => "companion-notes",
            Self::Prep => "companion-prep",
            Self::Transcript => "companion-transcript",
            Self::Summary => "companion-summary",
            Self::Ask => "companion-ask",
        }
    }
}

pub(super) struct CompanionWindow {
    reader: WeakEntity<Reader>,
    tab: Tab,
    capture_options: bool,
    hidden: bool,
    rows: usize,
    scroll: gpui::ScrollHandle,
    follow: bool,
    scroll_to_citation: bool,
    timestamp: Option<u64>,
    #[cfg(any(windows, target_os = "macos"))]
    pinned: bool,
    question: Entity<TextEntry>,
}

impl Reader {
    pub(crate) fn apply_companion_capture_privacy(
        &self,
        exclude: bool,
        cx: &mut Context<Self>,
    ) -> std::io::Result<()> {
        let exclude = exclude || self.recording_indicator.exclude_from_capture;
        self.companion.window.map_or(Ok(()), |window| {
            window
                .update(cx, |_, window, _| {
                    crate::window_privacy::apply(window, exclude)
                })
                .map_err(std::io::Error::other)?
        })
    }

    pub(crate) fn companion_button(&self, cx: &mut Context<Self>) -> gpui_base::Button {
        button(
            "open-meeting-companion",
            language(cx).text("companion-title").into(),
            Self::open_companion,
            cx,
        )
        .disabled(self.chrome_owns_recording())
    }

    pub(crate) fn render_companion_approval(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let now = Instant::now();
        let trust = self
            .companion
            .trust_request
            .as_ref()
            .is_some_and(|(_, until)| *until > now);
        let attach = self
            .companion
            .attach_request
            .as_ref()
            .is_some_and(|(_, until)| *until > now);
        if !trust && !attach {
            return None;
        }
        let locale = language(cx);
        let prompt = if trust {
            "companion-trust-prompt"
        } else {
            "companion-attach-prompt"
        };
        let url = (!trust)
            .then(|| {
                self.companion
                    .attach_request
                    .as_ref()
                    .and_then(|(conn, _)| {
                        sonafolio_browser_bridge::meeting_identity(&conn.url)
                            .map(|id| format!("{} · {}", id, conn.mode))
                    })
            })
            .flatten();
        Some(
            div()
                .flex()
                .flex_col()
                .gap_2()
                .p_3()
                .bg(colors(cx).surface)
                .child(locale.text(prompt))
                .children(url)
                .child(
                    div()
                        .flex()
                        .gap_2()
                        .child(button(
                            "allow-chrome-companion",
                            locale
                                .text(if trust {
                                    "companion-allow-profile"
                                } else {
                                    "allow-this-tab"
                                })
                                .into(),
                            move |r, cx| {
                                if trust {
                                    if let Some((key, until)) = r
                                        .companion
                                        .trust_request
                                        .take()
                                        .filter(|(_, until)| *until > Instant::now())
                                    {
                                        let _ = until;
                                        if !r.companion.trusted.contains(&key)
                                            && r.companion.trusted.len() < 16
                                        {
                                            r.companion.trusted.push(key);
                                            r.save_preferences();
                                        }
                                    }
                                } else if let Some((connection, _)) = r
                                    .companion
                                    .attach_request
                                    .take()
                                    .filter(|(connection, until)| {
                                        *until > Instant::now()
                                            && r.companion.connection.is_none()
                                            && r.recording.active.as_ref().is_some_and(|active| {
                                                connection.session.as_deref()
                                                    == Some(active.session_id())
                                            })
                                    })
                                {
                                    r.companion.connection = Some(connection);
                                }
                                cx.notify();
                            },
                            cx,
                        ))
                        .child(button(
                            "deny-chrome-companion",
                            locale.text("decline").into(),
                            move |r, cx| {
                                if trust {
                                    r.companion.trust_request = None;
                                } else {
                                    r.companion.attach_request = None;
                                }
                                cx.notify();
                            },
                            cx,
                        )),
                )
                .into_any_element(),
        )
    }

    pub(crate) fn open_companion(&mut self, cx: &mut Context<Self>) {
        self.defer_companion_open(false, cx);
    }

    pub(crate) fn open_recording_companion(&mut self, cx: &mut Context<Self>) {
        self.defer_companion_open(true, cx);
    }

    pub(crate) fn close_companion(&mut self, cx: &mut Context<Self>) {
        let handle = self.companion.window.take();
        self.companion.edits_notes = false;
        self.companion.desktop_summary = false;
        if let Some(handle) = handle {
            cx.defer(move |app| {
                let _ = handle.update(app, |_, window, _| window.remove_window());
            });
        }
        cx.notify();
    }

    fn defer_companion_open(&mut self, recording_started: bool, cx: &mut Context<Self>) {
        let reader = cx.weak_entity();
        cx.defer(move |app| {
            if let Some(entity) = reader.upgrade() {
                Self::open_companion_window(entity, recording_started, app);
            }
        });
    }

    fn open_companion_window(entity: Entity<Self>, recording_started: bool, cx: &mut App) {
        let app_state = entity.read(cx);
        if app_state.chrome_owns_recording()
            || (recording_started && !app_state.recording.has_recording_controls())
        {
            return;
        }
        let existing = app_state.companion.window;
        let initial_tab = if recording_started {
            Tab::Notes
        } else {
            app_state
                .companion
                .desktop_tab
                .unwrap_or(if app_state.recording.active.is_some() {
                    Tab::Notes
                } else {
                    Tab::Prep
                })
        };
        let exclude = (app_state.exclude_app_windows_from_capture
            || app_state.recording_indicator.exclude_from_capture)
            && crate::window_privacy::available();
        let saved_position = app_state
            .recording_indicator
            .position
            .and_then(|position| position.origin());
        if let Some(handle) = existing
            && handle
                .update(cx, |view, window, cx| {
                    if recording_started {
                        view.select(initial_tab, cx);
                    } else {
                        window.activate_window();
                    }
                })
                .is_ok()
        {
            return;
        }
        let reader = entity.downgrade();
        let preferred = size(px(420.), px(570.));
        let bounds = saved_position
            .and_then(|origin| {
                cx.displays()
                    .into_iter()
                    .find(|display| display.visible_bounds().contains(&origin))
            })
            .or_else(|| cx.primary_display())
            .map(|display| {
                let area = display.visible_bounds();
                let size = size(
                    preferred.width.min(area.size.width),
                    preferred.height.min(area.size.height),
                );
                Bounds::new(
                    saved_position
                        .filter(|origin| area.contains(origin))
                        .map_or_else(
                            || {
                                point(
                                    area.origin.x + area.size.width - size.width,
                                    area.origin.y + (area.size.height - size.height) / 2.,
                                )
                            },
                            |origin| {
                                point(
                                    origin.x.clamp(
                                        area.origin.x,
                                        area.origin.x + area.size.width - size.width,
                                    ),
                                    origin.y.clamp(
                                        area.origin.y,
                                        area.origin.y + area.size.height - size.height,
                                    ),
                                )
                            },
                        ),
                    size,
                )
            })
            .unwrap_or_else(|| Bounds::centered(None, preferred, cx));
        let title = language(cx).text("companion-title");
        let opened = cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                focus: !recording_started,
                titlebar: Some(TitlebarOptions {
                    title: Some(title.into()),
                    ..Default::default()
                }),
                ..Default::default()
            },
            |window, cx| {
                if let Err(error) = crate::window_privacy::apply(window, exclude) {
                    tracing_unavailable(&reader, cx, error);
                }
                window.on_window_should_close(cx, {
                    let reader = reader.clone();
                    move |window, cx| {
                        let id = window.window_handle().window_id();
                        let position = crate::recording_indicator::IndicatorPosition::from_origin(
                            window.window_bounds().get_bounds().origin,
                        );
                        let reader = reader.clone();
                        cx.defer(move |app| {
                            let _ = reader.update(app, |r, cx| {
                                if r.companion.window.is_some_and(|handle| {
                                    gpui::AnyWindowHandle::from(handle).window_id() == id
                                }) {
                                    r.companion.window = None;
                                    r.companion.edits_notes = false;
                                    r.companion.desktop_summary = false;
                                    r.recording_indicator.position = Some(position);
                                    r.save_preferences();
                                    cx.notify();
                                }
                            });
                        });
                        true
                    }
                });
                cx.new(|cx| {
                    if let Some(entity) = reader.upgrade() {
                        cx.observe(&entity, |_, _, cx| cx.notify()).detach();
                    }
                    Self::new_companion_window(reader, initial_tab, cx)
                })
            },
        );
        entity.update(cx, |reader, cx| {
            match opened {
                Ok(handle) => {
                    reader.companion.window = Some(handle);
                    reader.companion.edits_notes = initial_tab == Tab::Notes;
                    reader.companion.desktop_summary = initial_tab == Tab::Summary;
                }
                Err(error) => {
                    reader.companion.window = None;
                    reader.companion.edits_notes = false;
                    reader.companion.desktop_summary = false;
                    reader.status = language(cx).message(
                        "could-not-open-the-floating-recording-controls",
                        &[("error", error.to_string())],
                    );
                }
            }
            cx.notify();
        });
    }

    fn new_companion_window(
        reader: WeakEntity<Self>,
        tab: Tab,
        cx: &mut Context<CompanionWindow>,
    ) -> CompanionWindow {
        let question =
            cx.new(|c| TextEntry::localized(c.focus_handle(), "companion-question-placeholder"));
        CompanionWindow {
            reader,
            tab,
            capture_options: false,
            hidden: false,
            rows: 80,
            scroll: gpui::ScrollHandle::new(),
            follow: true,
            scroll_to_citation: false,
            timestamp: None,
            #[cfg(any(windows, target_os = "macos"))]
            pinned: false,
            question,
        }
    }
}

fn tracing_unavailable(reader: &WeakEntity<Reader>, cx: &mut App, error: std::io::Error) {
    let reader = reader.clone();
    cx.defer(move |cx| {
        let _ = reader.update(cx, |r, cx| {
            r.status = error.to_string();
            cx.notify();
        });
    });
}

impl CompanionWindow {
    fn select(&mut self, tab: Tab, cx: &mut Context<Self>) {
        self.tab = tab;
        self.hidden = false;
        let _ = self.reader.update(cx, |r, cx| {
            if tab == Tab::Notes && r.companion_note_input().is_none() {
                r.prepare_companion_notes(cx);
            }
            r.companion.desktop_tab = Some(tab);
            r.companion.desktop_summary = tab == Tab::Summary;
            r.companion.edits_notes = tab == Tab::Notes;
            cx.notify();
        });
        cx.notify();
    }

    fn action(
        id: impl Into<gpui::ElementId>,
        text: impl Into<gpui::SharedString>,
        cx: &mut Context<Self>,
        callback: impl Fn(&mut Self, &mut Window, &mut Context<Self>) + 'static,
    ) -> gpui_base::Button {
        let p = colors(cx);
        let text = text.into();
        gpui_base::Button::new(id)
            .accessibility_label(text.clone())
            .on_click(cx.listener(move |view, _, window, cx| callback(view, window, cx)))
            .px_2()
            .py_1()
            .rounded_md()
            .border_1()
            .border_color(p.border)
            .hover(|style| style.bg(p.selected))
            .focus_visible(|style| style.border_color(p.accent))
            .child(text)
    }

    fn items(&self, items: &[live::Item], cx: &mut Context<Self>) -> Vec<AnyElement> {
        items
            .iter()
            .enumerate()
            .map(|(index, item)| {
                let mut row = div().text_sm().child(item.text.clone());
                if let Some(at) = item.at_ms {
                    row = row.child(Self::action(
                        format!("companion-citation-{index}"),
                        timestamp(at),
                        cx,
                        move |v, _, c| {
                            v.timestamp = Some(at);
                            v.follow = false;
                            v.scroll_to_citation = true;
                            v.select(Tab::Transcript, c);
                        },
                    ));
                }
                row.into_any_element()
            })
            .collect()
    }
}

impl Render for CompanionWindow {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let l = language(cx);
        let p = colors(cx);
        let mut panel = div()
            .size_full()
            .flex()
            .flex_col()
            .gap_2()
            .p_3()
            .bg(p.background)
            .text_color(p.text);
        let Some(reader) = self.reader.upgrade() else {
            return panel;
        };
        let reader = reader.read(cx);
        let progress = reader
            .recording
            .active
            .as_ref()
            .map(|active| active.progress());
        let recap = reader.companion.live.recap.clone();
        let through = reader.companion.live.through;
        let answer = reader.companion.live.answer.clone();
        let answered = reader.companion.live.answer_ready;
        let status = reader.companion.live.status;
        let captions = reader.companion_caption_status();
        let notes = reader.companion_note_input();
        let prep = reader.agenda.companion_prep(None, l);
        let transcript = reader.companion.live.paragraphs.clone();
        let phase = progress.as_ref().map(|p| p.phase);
        let saved = reader.can_open_saved_recording();
        let saving = reader.recording_is_saving();
        let live = matches!(phase, Some(Phase::Recording | Phase::Paused)) && !saving;
        let label = match phase {
            Some(Phase::Transcribing) => "transcribing",
            _ if saving => "saving",
            Some(Phase::Paused) => "paused",
            Some(Phase::Recording) => "recording-recording",
            Some(_) => "saving",
            None => "companion-idle",
        };
        let mut header = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap_2()
            .child(div().text_sm().text_color(p.muted).child(l.text(label)));
        if reader.recording_indicator.show_session_name
            && let Some(recording) = reader.recording.active.as_ref()
        {
            panel = panel.child(div().text_lg().child(recording.title().to_owned()));
        }
        if let Some(progress) = &progress {
            header = header
                .child(timestamp(progress.elapsed.as_millis() as u64))
                .child(crate::recording::companion_source_label(progress, l));
            if live {
                let [microphone, mut meeting] = super::companion_audio_state(progress);
                if matches!(
                    progress.remote.target,
                    sonafolio_recorder::RemoteTarget::None
                ) {
                    meeting = "unavailable";
                }
                let label = |state| {
                    l.text(match state {
                        "paused" => "paused",
                        "mute" => "companion-audio-muted",
                        "stalled" => "companion-audio-stalled",
                        "quiet" => "companion-audio-quiet",
                        "listening" => "companion-audio-listening",
                        "unavailable" => "companion-audio-unavailable",
                        _ => "companion-audio-waiting",
                    })
                };
                let microphone_label = l.message(
                    "companion-mic-status",
                    &[("state", label(microphone).to_owned())],
                );
                let meeting_label = l.message(
                    "companion-meeting-status",
                    &[("state", label(meeting).to_owned())],
                );
                let mut meters = div().w_full().flex().flex_col().gap_1();
                if reader.recording_indicator.show_level_meter {
                    use crate::recording_indicator::indicator_meter;
                    let level = |state, measured| {
                        if matches!(state, "paused" | "mute" | "stalled" | "unavailable") {
                            0
                        } else {
                            measured
                        }
                    };
                    meters = meters.child(indicator_meter(
                        "companion-mic-meter",
                        &microphone_label,
                        level(microphone, progress.levels.microphone),
                        cx,
                    ));
                    if let Some(measured) = progress.levels.meeting {
                        meters = meters.child(indicator_meter(
                            "companion-meeting-meter",
                            &meeting_label,
                            level(meeting, measured),
                            cx,
                        ));
                    } else {
                        meters =
                            meters.child(div().text_xs().text_color(p.muted).child(meeting_label));
                    }
                } else {
                    meters = meters
                        .child(div().text_xs().text_color(p.muted).child(microphone_label))
                        .child(div().text_xs().text_color(p.muted).child(meeting_label));
                }
                header = header.child(meters);
            }
        }
        if let Some(progress) = &progress {
            if live
                && !progress.microphone_mute_pending
                && !progress.microphone_device_muted
                && phase == Some(Phase::Recording)
                && let Some(message) = reader.meeting_mute.message(progress.microphone_muted, l)
            {
                header = header.child(div().text_sm().text_color(p.warning).child(message));
            }
        }
        if live {
            if let Some(progress) = &progress {
                header = header.child(
                    Self::action(
                        "companion-mute",
                        crate::recording_indicator::microphone_button(progress.microphone_muted, l),
                        cx,
                        |v, _, c| {
                            let _ = v.reader.update(c, Reader::toggle_recording_microphone);
                        },
                    )
                    .disabled(progress.microphone_mute_pending),
                );
            }
            header = header
                .child(Self::action(
                    "companion-pause",
                    l.text(if phase == Some(Phase::Paused) {
                        "resume"
                    } else {
                        "pause"
                    }),
                    cx,
                    |v, _, c| {
                        let _ = v.reader.update(c, Reader::pause_or_resume);
                    },
                ))
                .child(Self::action(
                    "companion-stop",
                    l.text("stop-and-save"),
                    cx,
                    |v, _, c| {
                        let _ = v.reader.update(c, Reader::stop_from_companion);
                    },
                ));
        } else if saved {
            header = header.child(Self::action(
                "companion-open-saved",
                l.text("open-notebook"),
                cx,
                |v, _, c| {
                    let _ = v.reader.update(c, |r, c| {
                        r.open_saved_recording(c);
                        r.show_companion_setup(c);
                    });
                },
            ));
        } else if phase.is_none() && !saving {
            header = header.child(Self::action(
                "companion-start",
                l.text("open-recording"),
                cx,
                |v, _, c| {
                    let _ = v.reader.update(c, |r, c| {
                        r.show_recording_setup(c);
                        r.show_companion_setup(c);
                    });
                },
            ));
        }
        header = header.child(Self::action(
            "companion-hide-content",
            l.text(if self.hidden {
                "companion-show"
            } else {
                "companion-hide"
            }),
            cx,
            |v, _, c| {
                if v.hidden {
                    v.select(v.tab, c);
                } else {
                    v.hidden = true;
                    let _ = v.reader.update(c, |r, c| {
                        r.companion.desktop_summary = false;
                        r.companion.edits_notes = false;
                        c.notify();
                    });
                    c.notify();
                }
            },
        ));
        #[cfg(any(windows, target_os = "macos"))]
        {
            header = header.child(Self::action(
                "companion-pin",
                l.text(if self.pinned {
                    "companion-unpin"
                } else {
                    "companion-pin"
                }),
                cx,
                |v, w, c| {
                    if pin(w, !v.pinned) {
                        v.pinned = !v.pinned;
                        c.notify();
                    }
                },
            ));
        }
        if live && !self.hidden {
            header = header.child(
                Self::action(
                    "companion-capture-options",
                    l.text("companion-capture-options"),
                    cx,
                    |view, _, cx| {
                        view.capture_options = !view.capture_options;
                        cx.notify();
                    },
                )
                .aria_expanded(self.capture_options),
            );
            if self.capture_options {
                header = header.child(Self::action(
                    "companion-open-capture-details",
                    l.text("advanced-recording-settings"),
                    cx,
                    |view, _, cx| {
                        let _ = view.reader.update(cx, Reader::show_recording_details);
                    },
                ));
            }
        }
        if let Some(progress) = &progress {
            if progress.low_disk_space {
                header = header.child(
                    div()
                        .text_sm()
                        .text_color(p.warning)
                        .child(l.text("low-disk-space-the-rest-of-this")),
                );
            }
            if let Some(notice) = &progress.notice {
                header = header.child(div().text_sm().child(notice.clone()));
            }
        }
        panel = panel.child(header.p_2().rounded_md().bg(p.surface));
        if self.hidden {
            return panel;
        }

        let mut tabs = div()
            .flex()
            .flex_wrap()
            .gap_1()
            .border_b_1()
            .border_color(p.border)
            .pb_2();
        for tab in [
            Tab::Notes,
            Tab::Prep,
            Tab::Transcript,
            Tab::Summary,
            Tab::Ask,
        ] {
            tabs = tabs.child(
                Self::action(tab.label(), l.text(tab.label()), cx, move |v, _, c| {
                    v.select(tab, c)
                })
                .when(tab == self.tab, |button| button.bg(p.selected)),
            );
        }
        let mut body = div()
            .id("companion-content")
            .min_h_0()
            .flex_1()
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .gap_2();
        match self.tab {
            Tab::Notes => {
                if let Some(notes) = notes {
                    body = body.child(notes);
                } else {
                    body = body.child(l.text("companion-notes-empty"));
                }
            }
            Tab::Prep => {
                body = body.child(prep.unwrap_or_else(|| l.text("companion-no-prep").into()));
                body = body.child(Self::action(
                    "companion-open-agenda",
                    l.text("agenda"),
                    cx,
                    |v, _, c| {
                        let _ = v.reader.update(c, |r, c| {
                            r.show_agenda(c);
                            r.show_companion_setup(c);
                        });
                    },
                ));
            }
            Tab::Transcript => {
                let offset = self.scroll.offset().y;
                let maximum = self.scroll.max_offset().y;
                if self.follow && maximum + offset > px(48.) {
                    self.follow = false;
                }
                let limit = self
                    .timestamp
                    .and_then(|time| transcript.iter().position(|row| row.starts.contains(&time)))
                    .map_or(transcript.len(), |index| (index + 15).min(transcript.len()));
                let start = limit.saturating_sub(self.rows);
                let mut controls = div()
                    .flex()
                    .flex_wrap()
                    .gap_1()
                    .items_center()
                    .child(div().text_sm().child(l.text(captions)))
                    .child(Self::action(
                        "companion-live",
                        l.text("companion-live"),
                        cx,
                        |v, _, c| {
                            v.timestamp = None;
                            v.rows = 80;
                            v.follow = true;
                            v.scroll.scroll_to_bottom();
                            c.notify();
                        },
                    ));
                if start > 0 {
                    controls = controls.child(Self::action(
                        "companion-earlier",
                        l.text("companion-earlier"),
                        cx,
                        |v, _, c| {
                            v.follow = false;
                            v.rows += 80;
                            c.notify();
                        },
                    ));
                }
                if captions == "captions-unavailable" {
                    controls = controls.child(Self::action(
                        "companion-caption-setup",
                        l.text("settings"),
                        cx,
                        |v, _, c| {
                            let _ = v.reader.update(c, |r, c| {
                                r.show_settings(c);
                                r.settings_section = crate::settings::Section::Models;
                                r.show_companion_setup(c);
                            });
                        },
                    ));
                }
                if progress.as_ref().is_some_and(|p| {
                    p.live_speakers_enabled
                        && p.remembered_voices
                            == Some(sonafolio_recorder::RememberedVoiceStatus::Unavailable)
                }) {
                    controls =
                        controls.child(div().text_sm().child(l.text("live-speakers-unavailable")));
                }
                let mut list = div()
                    .id("companion-caption-list")
                    .track_scroll(&self.scroll)
                    .overflow_y_scroll()
                    .min_h_0()
                    .flex_1()
                    .flex()
                    .flex_col()
                    .gap_2();
                for (index, row) in transcript[start..limit].iter().enumerate() {
                    let cited = self
                        .timestamp
                        .is_some_and(|time| row.starts.contains(&time));
                    if cited && self.scroll_to_citation {
                        self.scroll.scroll_to_item(index);
                        self.scroll_to_citation = false;
                    }
                    let speaker = match &row.speaker {
                        Some(sonafolio_recorder::LiveSpeaker::Person(number)) => {
                            l.message("live-speaker-person", &[("number", number.to_string())])
                        }
                        Some(sonafolio_recorder::LiveSpeaker::Known(name)) if name.is_empty() => {
                            l.text("live-speaker-you").to_owned()
                        }
                        Some(sonafolio_recorder::LiveSpeaker::Known(name)) => name.clone(),
                        None => l
                            .text(match row.source {
                                CaptionSource::Microphone => "companion-mic-label",
                                CaptionSource::Meeting => "meeting-audio",
                            })
                            .to_owned(),
                    };
                    list = list.child(
                        div()
                            .text_sm()
                            .when(cited, |row| row.bg(p.selected))
                            .child(format!("{} · {speaker}", timestamp(row.starts[0])))
                            .child(div().child(row.text.clone())),
                    );
                }
                if self.follow {
                    self.scroll.scroll_to_bottom();
                }
                body = body.child(controls).child(list);
            }
            Tab::Summary => {
                body = body.child(l.text(captions));
                if recap.is_empty() {
                    body = body.child(l.text(status.unwrap_or("companion-waiting")));
                } else {
                    body = body
                        .child(format!(
                            "{} {}",
                            l.text("companion-through"),
                            timestamp(through)
                        ))
                        .children(self.items(&recap, cx));
                }
            }
            Tab::Ask => {
                body = body.child(self.question.clone()).child(Self::action(
                    "companion-submit",
                    l.text("companion-ask"),
                    cx,
                    |v, _, c| {
                        let question = v.question.read(c).value().trim().to_owned();
                        if v.reader
                            .update(c, |r, c| r.ask_live(question, c))
                            .unwrap_or(false)
                        {
                            v.question.update(c, |input, c| input.set_value("", c));
                        }
                    },
                ));
                if answered && answer.is_empty() {
                    body = body.child(l.text("companion-no-evidence"));
                } else {
                    body = body.children(self.items(&answer, cx));
                }
                if let Some(status) = status {
                    body = body.child(l.text(status));
                }
            }
        }
        if status == Some("companion-model-unavailable") {
            body = body.child(Self::action(
                "companion-local-setup",
                l.text("settings"),
                cx,
                |v, _, c| {
                    let _ = v.reader.update(c, |r, c| {
                        r.show_settings(c);
                        r.settings_section = crate::settings::Section::Models;
                        r.show_companion_setup(c);
                    });
                },
            ));
        }
        panel.child(tabs).child(body)
    }
}

#[cfg(windows)]
fn pin(window: &Window, pinned: bool) -> bool {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use windows::Win32::{
        Foundation::HWND,
        UI::WindowsAndMessaging::{
            HWND_NOTOPMOST, HWND_TOPMOST, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SetWindowPos,
        },
    };
    let Ok(handle) = HasWindowHandle::window_handle(window) else {
        return false;
    };
    let RawWindowHandle::Win32(raw) = handle.as_raw() else {
        return false;
    };
    unsafe {
        SetWindowPos(
            HWND(raw.hwnd.get() as _),
            Some(if pinned { HWND_TOPMOST } else { HWND_NOTOPMOST }),
            0,
            0,
            0,
            0,
            SWP_NOACTIVATE | SWP_NOMOVE | SWP_NOSIZE,
        )
        .is_ok()
    }
}

#[cfg(target_os = "macos")]
fn pin(window: &Window, pinned: bool) -> bool {
    use objc2_app_kit::{NSFloatingWindowLevel, NSNormalWindowLevel, NSView};
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    let Ok(handle) = HasWindowHandle::window_handle(window) else {
        return false;
    };
    let RawWindowHandle::AppKit(raw) = handle.as_raw() else {
        return false;
    };
    let view = unsafe { &*raw.ns_view.as_ptr().cast::<NSView>() };
    let Some(window) = view.window() else {
        return false;
    };
    window.setLevel(if pinned {
        NSFloatingWindowLevel
    } else {
        NSNormalWindowLevel
    });
    true
}
