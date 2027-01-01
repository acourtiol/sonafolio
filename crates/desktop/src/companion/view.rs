use super::*;
use crate::{appearance::colors, button, text_entry::TextEntry, timestamp};
use crate::{
    localization::Language,
    workspace::{MediaIcon, glyph},
};
use gpui::{
    AnyElement, App, Bounds, Entity, IntoElement, Render, TitlebarOptions, WeakEntity, Window,
    WindowBounds, WindowKind, WindowOptions, div, point, prelude::*, px, size,
};

#[derive(Clone, Copy, PartialEq, Eq)]
enum CompanionMode {
    Expanded,
    RecordingStart,
}

#[derive(Clone, Copy, PartialEq, Eq, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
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
    tab_focus: [gpui::FocusHandle; 5],
    focus: gpui::FocusHandle,
    hidden: bool,
    expanded_size: Option<gpui::Size<gpui::Pixels>>,
    #[cfg(target_os = "macos")]
    compact_material: bool,
    rows: usize,
    scroll: gpui::ScrollHandle,
    follow: bool,
    scroll_to_citation: bool,
    timestamp: Option<u64>,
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
            language(cx).text("open-meeting-companion").into(),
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
                            .map(|id| format!("{}, {}", id, conn.mode))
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
        self.defer_companion_open(CompanionMode::Expanded, cx);
    }

    pub(crate) fn open_recording_companion(&mut self, cx: &mut Context<Self>) {
        self.defer_companion_open(CompanionMode::RecordingStart, cx);
    }

    pub(crate) fn close_companion(&mut self, cx: &mut Context<Self>) {
        self.companion.window_request = self.companion.window_request.wrapping_add(1);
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

    fn defer_companion_open(&mut self, mode: CompanionMode, cx: &mut Context<Self>) {
        self.companion.window_request = self.companion.window_request.wrapping_add(1);
        let request = self.companion.window_request;
        let reader = cx.weak_entity();
        cx.defer(move |app| {
            if let Some(entity) = reader.upgrade()
                && entity.read(app).companion.window_request == request
            {
                Self::open_companion_window(entity, mode, app);
            }
        });
    }

    fn open_companion_window(entity: Entity<Self>, mode: CompanionMode, cx: &mut App) {
        let app_state = entity.read(cx);
        let request = app_state.companion.window_request;
        let recording_started = mode == CompanionMode::RecordingStart;
        let recording_controls = app_state.recording.has_recording_controls();
        if app_state.chrome_owns_recording() || (recording_started && !recording_controls) {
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
                } else if app_state
                    .agenda
                    .companion_prep(None, language(cx))
                    .is_some()
                {
                    Tab::Prep
                } else {
                    Tab::Notes
                })
        };
        let exclude = (app_state.exclude_app_windows_from_capture
            || app_state.recording_indicator.exclude_from_capture)
            && crate::window_privacy::available();
        let position = app_state.recording_indicator.position;
        if let Some(handle) = existing
            && handle
                .update(cx, |view, window, cx| {
                    if recording_started {
                        if view.hidden {
                            view.tab = initial_tab;
                        } else {
                            view.select(initial_tab, cx);
                        }
                    } else {
                        view.set_hidden(false, window, cx);
                    }
                    raise_companion(window, !recording_started);
                    cx.notify();
                })
                .is_ok()
        {
            return;
        }
        let reader = entity.downgrade();
        let preferred = size(px(420.), px(570.));
        let saved_origin = position.and_then(|position| position.origin());
        let display = (cfg!(target_os = "macos") && !recording_started)
            .then(|| cx.active_display())
            .flatten()
            .or_else(|| {
                position
                    .and_then(|position| position.display())
                    .and_then(|id| cx.displays().into_iter().find(|display| display.id() == id))
                    .or_else(|| {
                        saved_origin.and_then(|origin| {
                            cx.displays()
                                .into_iter()
                                .find(|display| display.visible_bounds().contains(&origin))
                        })
                    })
                    .or_else(|| cx.primary_display())
            });
        let bounds = display
            .as_ref()
            .map(|display| {
                let area = display.visible_bounds();
                let size = size(
                    preferred.width.min(area.size.width),
                    preferred.height.min(area.size.height),
                );
                Bounds::new(
                    saved_origin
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
                display_id: display.map(|display| display.id()),
                focus: !cfg!(target_os = "macos") && mode == CompanionMode::Expanded,
                kind: if cfg!(target_os = "macos") {
                    WindowKind::PopUp
                } else {
                    WindowKind::Floating
                },
                titlebar: Some(TitlebarOptions {
                    title: Some(title.into()),
                    ..Default::default()
                }),
                ..Default::default()
            },
            move |window, cx| {
                if let Err(error) = crate::window_privacy::apply(window, exclude) {
                    tracing_unavailable(&reader, cx, error);
                }
                raise_companion(window, !recording_started);
                window.on_window_should_close(cx, {
                    let reader = reader.clone();
                    move |window, cx| {
                        let id = window.window_handle().window_id();
                        let position =
                            crate::recording_indicator::IndicatorPosition::from_window(window, cx);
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
                    let view = Self::new_companion_window(reader, initial_tab, cx);
                    window.focus(&view.focus, cx);
                    view
                })
            },
        );
        cx.spawn(async move |cx| {
            let opened = opened.await;
            cx.update(|cx| {
                entity.update(cx, |reader, cx| {
                    if reader.companion.window_request != request
                        || reader.chrome_owns_recording()
                        || (recording_started && !reader.recording.has_recording_controls())
                    {
                        if let Ok(handle) = opened {
                            cx.defer(move |app| {
                                let _ = handle.update(app, |_, window, _| window.remove_window());
                            });
                        }
                        return;
                    }
                    match opened {
                        Ok(handle) => {
                            reader.companion.window = Some(handle);
                            if initial_tab == Tab::Notes && reader.companion_note_input().is_none()
                            {
                                reader.prepare_companion_notes(cx);
                            }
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
            });
        })
        .detach();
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
            tab_focus: std::array::from_fn(|_| cx.focus_handle()),
            focus: cx.focus_handle(),
            hidden: false,
            expanded_size: None,
            #[cfg(target_os = "macos")]
            compact_material: false,
            rows: 80,
            scroll: gpui::ScrollHandle::new(),
            follow: true,
            scroll_to_citation: false,
            timestamp: None,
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
    fn set_hidden(&mut self, hidden: bool, window: &mut Window, cx: &mut Context<Self>) {
        if hidden == self.hidden {
            return;
        }
        window.focus(&self.focus, cx);
        if hidden {
            self.hidden = true;
            self.collapse(window);
            let _ = self.reader.update(cx, |reader, cx| {
                reader.companion.desktop_summary = false;
                reader.companion.edits_notes = false;
                cx.notify();
            });
        } else {
            self.restore_expanded_size(window);
            self.select(self.tab, cx);
        }
        cx.notify();
    }

    fn restore_expanded_size(&mut self, window: &mut Window) {
        if let Some(size) = self.expanded_size.take() {
            window.resize(size);
        }
        #[cfg(target_os = "macos")]
        if self.compact_material {
            super::material::expand(window);
            self.compact_material = false;
        }
    }

    fn collapse(&mut self, window: &mut Window) {
        if window.is_maximized() || window.is_fullscreen() {
            return;
        }
        let expanded = window.viewport_size();
        self.expanded_size = Some(expanded);
        window.resize(size(px(420.), px(190.)));
        #[cfg(target_os = "macos")]
        {
            self.compact_material = super::material::compact(window);
        }
    }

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
        let text = text.into();
        Self::action_button(id, &text, cx, callback)
            .w(crate::workspace::action_width(&text, false))
            .min_w_0()
            .flex_shrink_0()
            .justify_center()
            .text_sm()
            .font_weight(gpui::FontWeight::MEDIUM)
            .child(crate::controls::action_label(text))
    }

    fn action_button(
        id: impl Into<gpui::ElementId>,
        text: &str,
        cx: &mut Context<Self>,
        callback: impl Fn(&mut Self, &mut Window, &mut Context<Self>) + 'static,
    ) -> gpui_base::Button {
        let p = colors(cx);
        gpui_base::Button::new(id)
            .accessibility_label(text.to_owned())
            .on_click(cx.listener(move |view, _, window, cx| callback(view, window, cx)))
            .px_2()
            .py_1()
            .min_h(px(36.))
            .max_w_full()
            .flex()
            .gap_1()
            .items_center()
            .rounded_md()
            .border_1()
            .border_color(p.border)
            .hover(|style| style.bg(p.selected))
            .focus_visible(|style| style.border_2().border_color(p.text))
    }

    fn microphone_control(
        progress: &sonafolio_recorder::Progress,
        locale: Language,
        cx: &mut Context<Self>,
    ) -> gpui_base::Button {
        let label =
            crate::recording_indicator::microphone_button(progress.microphone_muted, locale);
        MediaIcon::microphone(progress.microphone_muted)
            .render(
                Self::action_button("companion-mute", label, cx, |view, _, cx| {
                    let _ = view.reader.update(cx, Reader::toggle_recording_microphone);
                }),
                crate::menus::shortcut_label(label, "Shift+M"),
                cx,
            )
            .disabled(progress.microphone_mute_pending)
    }

    fn items(&self, items: &[live::Item], cx: &mut Context<Self>) -> Vec<AnyElement> {
        items
            .iter()
            .enumerate()
            .map(|(index, item)| {
                let mut row = div()
                    .w_full()
                    .flex_shrink_0()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .items_start()
                    .border_b_1()
                    .border_color(colors(cx).border)
                    .pb_2()
                    .child(
                        div()
                            .w_full()
                            .text_size(px(15.))
                            .line_height(px(23.))
                            .child(item.text.clone()),
                    );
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
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let l = language(cx);
        let p = colors(cx);
        #[cfg(target_os = "macos")]
        let transparent = self.hidden && self.compact_material;
        #[cfg(not(target_os = "macos"))]
        let transparent = false;
        let mut panel = div()
            .map(crate::typography::body)
            .size_full()
            .flex()
            .flex_col()
            .gap_2()
            .p_3()
            .track_focus(&self.focus)
            .key_context("MeetingCompanion")
            .on_action(
                cx.listener(|v, _: &crate::ToggleRecordingMicrophone, _, c| {
                    let _ = v.reader.update(c, Reader::toggle_recording_microphone);
                }),
            )
            .on_action(cx.listener(|v, _: &crate::PauseCapture, _, c| {
                let _ = v.reader.update(c, Reader::pause_or_resume);
            }))
            .on_action(cx.listener(|v, cmd: &crate::menus::Command, w, c| {
                if *cmd == crate::menus::Command::Stop {
                    let _ = v.reader.update(c, |reader, c| {
                        if reader.recording.has_recording_controls() {
                            reader.stop_from_companion(c);
                        }
                    });
                } else if matches!(
                    cmd,
                    crate::menus::Command::Guide
                        | crate::menus::Command::Minimize
                        | crate::menus::Command::Fullscreen
                ) {
                    let _ = v
                        .reader
                        .update(c, |reader, c| reader.menu_command(cmd, w, c));
                } else {
                    c.propagate();
                }
            }))
            .on_action(cx.listener(|v, action: &super::SelectTab, w, c| {
                if !v.hidden
                    && let Some(tab) = ui::definition().tabs.get(action.0)
                {
                    v.select(tab.id, c);
                    w.focus(&v.tab_focus[action.0], c);
                }
            }))
            .when(!transparent, |panel| panel.bg(p.background))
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
        let speaker_status = progress
            .as_ref()
            .and_then(|progress| reader.recording.speaker_cues.live_label_status(progress));
        let recap = reader.companion.live.recap.clone();
        let through = reader.companion.live.through;
        let answer = reader.companion.live.answer.clone();
        let answered = reader.companion.live.answer_ready;
        let status = reader.companion.live.status;
        let (mut captions, fell_behind) = reader.companion_caption_status();
        if fell_behind {
            captions = "live-captions-fell-behind";
        }
        let notes = reader.companion_note_input();
        let expanded = reader.companion.live.expanded.clone();
        let has_rows = !reader.companion.live.rows.is_empty();
        let can_expand = reader.companion.live.pending_notes.is_none()
            && !reader
                .companion
                .live
                .job
                .as_ref()
                .is_some_and(|(ask, _)| *ask);
        let prep = reader.agenda.companion_prep(None, l);
        let transcript = reader.companion.live.paragraphs.clone();
        let phase = progress.as_ref().map(|p| p.phase);
        let chrome_controls = reader.chrome_owns_recording();
        let saved = reader.can_open_saved_recording();
        let saving = reader.recording_is_saving();
        let can_start = phase.is_none() && !reader.recording.busy_with_audio();
        let live = matches!(phase, Some(Phase::Recording | Phase::Paused)) && !saving;
        let label = match phase {
            Some(Phase::Transcribing) => "transcribing",
            _ if saving => "saving",
            Some(Phase::Paused) => "paused",
            Some(Phase::Recording) => "recording-recording",
            Some(_) => "saving",
            None if saved => "recording-saved",
            None => "companion-idle",
        };
        let mut recording_status = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap_2()
            .child(glyph(
                ui::icon(if saved && !live {
                    "check"
                } else if phase == Some(Phase::Paused) {
                    "pause"
                } else {
                    "record"
                }),
                16.,
                if live { p.accent } else { p.muted },
            ))
            .child(
                div()
                    .id("companion-phase")
                    .role(gpui::Role::Status)
                    .text_sm()
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .child(l.text(label)),
            );
        if let Some(progress) = &progress {
            recording_status = recording_status
                .when(reader.recording.deferred, |status| {
                    status.child(
                        div()
                            .id("capture-deferred")
                            .role(gpui::Role::Alert)
                            .text_color(p.warning)
                            .child(l.text("capture-deferred")),
                    )
                })
                .child(
                    div()
                        .map(crate::typography::group)
                        .child(timestamp(progress.elapsed.as_millis() as u64)),
                )
                .when(!self.hidden, |status| {
                    status.child(
                        div()
                            .text_sm()
                            .text_color(p.muted)
                            .child(crate::recording::companion_source_label(progress, l)),
                    )
                });
        }
        let title = reader
            .recording
            .active
            .as_ref()
            .filter(|_| reader.recording_indicator.show_session_name && !self.hidden)
            .map(|recording| recording.title().to_owned())
            .unwrap_or_else(|| l.text("companion-title").to_owned());
        let header = div()
            .flex()
            .flex_col()
            .flex_shrink_0()
            .gap_2()
            .when(!self.hidden, |header| {
                header.child(
                    div()
                        .map(crate::typography::section)
                        .truncate()
                        .child(title),
                )
            })
            .child(recording_status);
        let mut meters = None;
        if let Some(progress) = &progress
            && live
        {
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
            let mut audio = div().w_full().flex().flex_col().gap_1();
            if reader.recording_indicator.show_level_meter && !self.hidden {
                use crate::recording_indicator::indicator_meter;
                let level = |state, measured| {
                    if matches!(state, "paused" | "mute" | "stalled" | "unavailable") {
                        0
                    } else {
                        measured
                    }
                };
                audio = audio.child(indicator_meter(
                    "companion-mic-meter",
                    &microphone_label,
                    level(microphone, progress.levels.microphone),
                    cx,
                ));
                if let Some(measured) = progress.levels.meeting {
                    audio = audio.child(indicator_meter(
                        "companion-meeting-meter",
                        &meeting_label,
                        level(meeting, measured),
                        cx,
                    ));
                } else {
                    audio = audio.child(div().text_xs().text_color(p.muted).child(meeting_label));
                }
            } else {
                audio = audio
                    .child(div().text_xs().text_color(p.muted).child(microphone_label))
                    .child(div().text_xs().text_color(p.muted).child(meeting_label));
            }
            meters = Some(audio);
        }
        let mut alerts = Vec::new();
        if let Some(progress) = &progress
            && live
            && !progress.microphone_mute_pending
            && !progress.microphone_device_muted
            && phase == Some(Phase::Recording)
            && let Some(message) = reader.meeting_mute.message(progress.microphone_muted, l)
        {
            alerts.push(
                div()
                    .w_full()
                    .min_w_0()
                    .text_sm()
                    .text_color(p.warning)
                    .child(message),
            );
        }
        let mut controls = div().flex().flex_wrap().items_center().gap_2();
        if live {
            if let Some(progress) = &progress {
                controls = controls.child(Self::microphone_control(progress, l, cx));
            }
            let paused = phase == Some(Phase::Paused);
            let pause_label = l.text(if paused { "resume" } else { "pause" });
            let stop_label = l.text("stop-and-save");
            controls = controls
                .child(MediaIcon::playback(!paused).render(
                    Self::action_button("companion-pause", pause_label, cx, |v, _, c| {
                        let _ = v.reader.update(c, Reader::pause_or_resume);
                    }),
                    crate::menus::shortcut_label(pause_label, "Shift+P"),
                    cx,
                ))
                .child(MediaIcon::Stop.render(
                    Self::action_button("companion-stop", stop_label, cx, |v, _, c| {
                        let _ = v.reader.update(c, Reader::stop_from_companion);
                    }),
                    crate::menus::shortcut_label(stop_label, "Shift+R"),
                    cx,
                ));
        } else if saved {
            controls = controls.child(Self::action(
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
        }
        if can_start {
            controls = controls.child(Self::action(
                "companion-start",
                l.text("main-new-recording"),
                cx,
                |v, _, c| {
                    let _ = v.reader.update(c, |r, c| {
                        r.show_recording_setup(c);
                        r.show_companion_setup(c);
                    });
                },
            ));
        }
        let privacy_label = l.text(if self.hidden {
            "companion-show"
        } else {
            "companion-hide"
        });
        if !chrome_controls {
            controls = controls.child(
                Self::action_button("companion-hide-content", privacy_label, cx, |v, w, c| {
                    v.set_hidden(!v.hidden, w, c);
                })
                .child(glyph(
                    ui::icon(if self.hidden { "show" } else { "hide" }),
                    16.,
                    p.text,
                ))
                .child(privacy_label),
            );
        }
        if live && !self.hidden {
            let label = l.text("advanced-recording-settings");
            controls = controls.child(
                Self::action_button(
                    "companion-open-capture-details",
                    label,
                    cx,
                    |view, _, cx| {
                        let _ = view.reader.update(cx, Reader::show_recording_details);
                    },
                )
                .size(px(36.))
                .justify_center()
                .child(glyph(crate::workspace::icon!("settings"), 17., p.text))
                .tooltip(move |_, c| c.new(|_| crate::workspace::Tooltip(label.into())).into()),
            );
        }
        if let Some(progress) = &progress {
            if progress.low_disk_space {
                alerts.push(
                    div()
                        .w_full()
                        .min_w_0()
                        .text_sm()
                        .text_color(p.warning)
                        .child(l.text("low-disk-space-the-rest-of-this")),
                );
            }
            if !self.hidden
                && let Some(notice) = &progress.notice
            {
                alerts.push(div().w_full().min_w_0().text_sm().child(notice.clone()));
            }
        }
        let mut header_surface = p.surface;
        if transparent {
            header_surface.a = 0.84;
        }
        let alerts = (!alerts.is_empty()).then(|| {
            div()
                .id("companion-alerts")
                .role(gpui::Role::Status)
                .max_h(px(76.))
                .overflow_y_scroll()
                .flex()
                .flex_col()
                .gap_1()
                .children(alerts)
        });
        panel = panel.child(
            header
                .child(controls)
                .children(alerts)
                .children(meters)
                .p_3()
                .rounded_lg()
                .bg(header_surface),
        );
        if self.hidden {
            return div()
                .size_full()
                .child(panel.id("companion-compact").overflow_y_scroll());
        }

        let mut tabs = div()
            .id("companion-tabs")
            .role(gpui::Role::TabList)
            .aria_label(l.text("meeting-views"))
            .flex()
            .flex_shrink_0()
            .items_center()
            .gap_1()
            .border_b_1()
            .border_color(p.border)
            .pb_2();
        for (i, definition) in ui::definition().tabs.iter().enumerate() {
            let tab = definition.id;
            let label = match l {
                Language::ENGLISH => definition.label.en.as_str(),
                Language::FRENCH => definition.label.fr.as_str(),
                _ => l.text(tab.label()),
            };
            let tooltip = crate::menus::shortcut_label(label, &(i + 1).to_string());
            let width = window.viewport_size().width;
            let show_label = width >= px(if l == Language::ENGLISH { 410. } else { 516. })
                || (tab == self.tab && width >= px(310.));
            tabs = tabs.child(
                Self::action_button(tab.label(), label, cx, move |v, _, c| v.select(tab, c))
                    .role(gpui::Role::Tab)
                    .aria_selected(tab == self.tab)
                    .tab_stop(tab == self.tab)
                    .track_focus(&self.tab_focus[i])
                    .on_key_down(cx.listener(move |v, e: &gpui::KeyDownEvent, w, c| {
                        let tabs = &ui::definition().tabs;
                        let n = tabs.len();
                        let next = match e.keystroke.key.as_str() {
                            "left" => (i + n - 1) % n,
                            "right" => (i + 1) % n,
                            "home" => 0,
                            "end" => n - 1,
                            _ => return,
                        };
                        v.select(tabs[next].id, c);
                        w.focus(&v.tab_focus[next], c);
                        c.stop_propagation();
                    }))
                    .px_1()
                    .min_w_0()
                    .flex_grow(1.)
                    .justify_center()
                    .text_xs()
                    .tooltip(move |_, c| {
                        c.new(|_| crate::workspace::Tooltip(tooltip.clone())).into()
                    })
                    .child(glyph(
                        ui::icon(&definition.icon),
                        16.,
                        if tab == self.tab { p.accent } else { p.muted },
                    ))
                    .when(show_label, |b| {
                        b.child(div().min_w_0().truncate().child(label.to_owned()))
                    })
                    .font_weight(if tab == self.tab {
                        gpui::FontWeight::SEMIBOLD
                    } else {
                        gpui::FontWeight::MEDIUM
                    })
                    .text_color(if tab == self.tab { p.accent } else { p.text })
                    .border_color(if tab == self.tab {
                        p.accent
                    } else {
                        gpui::rgba(0)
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
                    body = body
                        .child(
                            div()
                                .map(crate::typography::group)
                                .child(l.text("companion-private-notes")),
                        )
                        .child(crate::notebook_actions::note_formatting_toolbar(
                            notes.clone(),
                            cx,
                        ))
                        .child(notes.clone());
                    let value = notes.read(cx).selected_text_or_line().trim().to_owned();
                    if !value.is_empty() && has_rows && phase == Some(Phase::Recording) {
                        if value.len() > 900 {
                            body = body.child(
                                div()
                                    .text_sm()
                                    .text_color(p.muted)
                                    .child(l.text("companion-short-notes")),
                            );
                        } else if can_expand {
                            body = body.child(Self::action(
                                "expand-notes",
                                l.text("companion-expand-notes"),
                                cx,
                                |v, _, c| {
                                    let _ = v.reader.update(c, |r, c| {
                                        if let Some(input) = r.companion_note_input() {
                                            let text = input
                                                .read(c)
                                                .selected_text_or_line()
                                                .trim()
                                                .to_owned();
                                            if !text.is_empty() && text.len() <= 900 {
                                                r.companion.live.pending_notes = Some(text);
                                                r.companion.live.expanded = None;
                                                c.notify();
                                            }
                                        }
                                    });
                                },
                            ));
                        }
                        if let Some((source, items)) = &expanded
                            && source == &value
                        {
                            if items.is_empty() {
                                body = body.child(l.text("companion-no-evidence"));
                            } else {
                                body = body
                                    .child(
                                        div()
                                            .font_weight(gpui::FontWeight::SEMIBOLD)
                                            .child(l.text("companion-notes-draft")),
                                    )
                                    .children(self.items(items, cx));
                                let draft = items
                                    .iter()
                                    .map(|item| {
                                        format!(
                                            "{} [{}]",
                                            item.text,
                                            timestamp(item.at_ms.unwrap_or_default())
                                        )
                                    })
                                    .collect::<Vec<_>>()
                                    .join("\n");
                                let editor = notes.clone();
                                let text = draft.clone();
                                body = body.child(
                                    div()
                                        .flex()
                                        .flex_wrap()
                                        .gap_1()
                                        .child(Self::action(
                                            "append-note-draft",
                                            l.text("companion-append-draft"),
                                            cx,
                                            move |v, _, cx| {
                                                if editor.update(cx, |input, c| {
                                                    input.append_paragraph(&text, c)
                                                }) {
                                                    let _ = v.reader.update(cx, |r, c| {
                                                        r.companion.live.expanded = None;
                                                        c.notify();
                                                    });
                                                }
                                            },
                                        ))
                                        .child(Self::action(
                                            "copy-note-draft",
                                            l.text("companion-copy-draft"),
                                            cx,
                                            move |_, _, cx| {
                                                cx.write_to_clipboard(
                                                    gpui::ClipboardItem::new_string(draft.clone()),
                                                );
                                            },
                                        )),
                                );
                            }
                        } else if let Some(message) = status {
                            body = body.child(l.text(message));
                        }
                    }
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
                    .w_full()
                    .min_w_0()
                    .flex_shrink_0()
                    .child(
                        div()
                            .w_full()
                            .text_sm()
                            .text_color(p.muted)
                            .child(l.text(captions)),
                    );
                if !self.follow || self.timestamp.is_some() {
                    controls = controls.child(Self::action(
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
                }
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
                if let Some(status) = speaker_status {
                    controls = controls.child(
                        div()
                            .w_full()
                            .text_sm()
                            .text_color(p.muted)
                            .child(l.text(status)),
                    );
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
                    list = list.child(row.render_line(l, cited, cx));
                }
                if self.follow {
                    self.scroll.scroll_to_bottom();
                }
                body = body.child(controls).child(list);
            }
            Tab::Summary => {
                body = body.child(
                    div()
                        .w_full()
                        .text_sm()
                        .text_color(p.muted)
                        .child(l.text(captions)),
                );
                if recap.is_empty() {
                    body = body.child(l.text(status.unwrap_or("companion-waiting")));
                } else {
                    body = body
                        .child(
                            div()
                                .text_sm()
                                .font_weight(gpui::FontWeight::SEMIBOLD)
                                .child(format!(
                                    "{} {}",
                                    l.text("companion-through"),
                                    timestamp(through)
                                )),
                        )
                        .children(self.items(&recap, cx));
                }
            }
            Tab::Ask => {
                let mut shortcuts = div().flex().flex_wrap().gap_1().w_full();
                for (id, prompt, duration_ms) in [
                    ("companion-catch-up", "companion-catch-up-prompt", 300_000),
                    ("companion-explain", "companion-explain-prompt", 60_000),
                ] {
                    let question = l.text(prompt).to_string();
                    shortcuts =
                        shortcuts.child(Self::action(id, l.text(id), cx, move |v, _, c| {
                            let _ = v.reader.update(c, |reader, c| {
                                if reader.ask_live(question.clone(), c) {
                                    let live = &mut reader.companion.live;
                                    live.question_window = recent_window(&live.rows, duration_ms);
                                }
                            });
                        }));
                }
                body = body.child(shortcuts);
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

fn raise_companion(window: &Window, explicit: bool) {
    #[cfg(target_os = "macos")]
    if explicit {
        crate::tray_integration::restore_macos_window(window, true);
    }
    #[cfg(windows)]
    pin(window);
    #[cfg(target_os = "macos")]
    pin(window, explicit);
    #[cfg(target_os = "linux")]
    if let Err(error) = request_x11_above(window) {
        eprintln!("Could not keep the companion above other windows: {error}");
    }
    if explicit && !cfg!(target_os = "macos") {
        window.activate_window();
    }
}

#[cfg(windows)]
fn pin(window: &Window) {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use windows::Win32::{
        Foundation::HWND,
        UI::WindowsAndMessaging::{
            HWND_TOPMOST, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SetWindowPos,
        },
    };
    let Ok(handle) = HasWindowHandle::window_handle(window) else {
        return;
    };
    let RawWindowHandle::Win32(raw) = handle.as_raw() else {
        return;
    };
    unsafe {
        let _ = SetWindowPos(
            HWND(raw.hwnd.get() as _),
            Some(HWND_TOPMOST),
            0,
            0,
            0,
            0,
            SWP_NOACTIVATE | SWP_NOMOVE | SWP_NOSIZE,
        );
    }
}

#[cfg(target_os = "macos")]
fn pin(window: &Window, explicit: bool) {
    use objc2_app_kit::{NSPopUpMenuWindowLevel, NSView, NSWindowCollectionBehavior as Behavior};
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    let Ok(handle) = HasWindowHandle::window_handle(window) else {
        return;
    };
    let RawWindowHandle::AppKit(raw) = handle.as_raw() else {
        return;
    };
    let view = unsafe { &*raw.ns_view.as_ptr().cast::<NSView>() };
    let Some(window) = view.window() else {
        return;
    };
    let behavior = window.collectionBehavior();
    let overlay = Behavior::CanJoinAllSpaces
        | Behavior::CanJoinAllApplications
        | Behavior::FullScreenAuxiliary;
    // Stage Manager, Spaces and full-screen behavior each have mutually exclusive flags.
    let incompatible = Behavior::Primary
        | Behavior::Auxiliary
        | Behavior::MoveToActiveSpace
        | Behavior::FullScreenPrimary
        | Behavior::FullScreenNone;
    window.setCollectionBehavior((behavior - incompatible) | overlay);
    window.setLevel(NSPopUpMenuWindowLevel);
    window.setHidesOnDeactivate(false);
    // Menu bar commands belong to the display where the user clicked.
    if explicit && let Some(mtm) = objc2::MainThreadMarker::new() {
        let mouse = objc2_app_kit::NSEvent::mouseLocation();
        for screen in objc2_app_kit::NSScreen::screens(mtm).iter() {
            let bounds = screen.frame();
            if mouse.x >= bounds.origin.x
                && mouse.y >= bounds.origin.y
                && mouse.x < bounds.origin.x + bounds.size.width
                && mouse.y < bounds.origin.y + bounds.size.height
            {
                if window
                    .screen()
                    .is_none_or(|current| current.frame() != bounds)
                {
                    let area = screen.visibleFrame();
                    let size = window.frame().size;
                    window.setFrameOrigin(objc2_foundation::NSPoint::new(
                        area.origin.x + (area.size.width - size.width - 16.).max(0.),
                        area.origin.y + ((area.size.height - size.height) / 2.).max(0.),
                    ));
                }
                break;
            }
        }
    }
    window.orderFrontRegardless();
}

#[cfg(target_os = "linux")]
fn request_x11_above(window: &Window) -> Result<(), Box<dyn std::error::Error>> {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use x11rb::protocol::xproto::{ClientMessageEvent, ConnectionExt, EventMask};

    let handle = HasWindowHandle::window_handle(window).map_err(|error| error.to_string())?;
    let RawWindowHandle::Xcb(handle) = handle.as_raw() else {
        // Wayland compositors control stacking for ordinary floating windows.
        return Ok(());
    };
    let id = handle.window.get();
    let (connection, _) = x11rb::connect(None)?;
    let root = connection.query_tree(id)?.reply()?.root;
    let state = connection
        .intern_atom(false, b"_NET_WM_STATE")?
        .reply()?
        .atom;
    let above = connection
        .intern_atom(false, b"_NET_WM_STATE_ABOVE")?
        .reply()?
        .atom;
    // EWMH: add the ABOVE state as an application request, retaining other window states.
    let event = ClientMessageEvent::new(32, id, state, [1, above, 0, 1, 0]);
    connection
        .send_event(
            false,
            root,
            EventMask::SUBSTRUCTURE_REDIRECT | EventMask::SUBSTRUCTURE_NOTIFY,
            event,
        )?
        .check()?;
    Ok(())
}
