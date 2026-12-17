mod policy;

use super::{
    Reader,
    appearance::{colors, language, observe_style},
    button, recording_indicator_native,
    text_entry::TextEntry,
};
use gpui::{
    AnyElement, AnyWindowHandle, App, Bounds, Context, Entity, Role, Subscription, WeakEntity,
    Window, WindowBounds, WindowHandle, WindowKind, WindowOptions, div, point, prelude::*, px,
    size,
};
pub(super) use policy::Settings;
use policy::{Advisory, Policy};
use sonafolio_recorder::{
    MicrophoneActivity, ProcessChoice, microphone_activity, supports_microphone_activity,
};
use std::{
    io,
    time::{Duration, Instant},
};

const POLL_INTERVAL: Duration = Duration::from_millis(1500);
const NOTICE_LIFETIME: Duration = Duration::from_secs(15);

pub(super) struct MeetingAdvisories {
    pub settings: Settings,
    policy: Policy,
    revision: u64,
    next_id: u64,
    main_window: AnyWindowHandle,
    add_app: Entity<TextEntry>,
    notice: Option<Notice>,
    popup: Option<WindowHandle<CallPopup>>,
}

impl MeetingAdvisories {
    pub fn apply_capture_exclusion(&self, exclude: bool, cx: &mut App) -> io::Result<()> {
        self.popup.map_or(Ok(()), |handle| {
            handle
                .update(cx, |_, window, _| {
                    crate::window_privacy::apply(window, exclude)
                })
                .unwrap_or(Ok(()))
        })
    }

    pub fn new(settings: Settings, main_window: AnyWindowHandle, cx: &mut Context<Reader>) -> Self {
        Self {
            settings,
            policy: Policy::default(),
            revision: 0,
            next_id: 0,
            main_window,
            add_app: cx.new(|cx| {
                TextEntry::localized(cx.focus_handle(), "process-name-or-macos-bundle-id")
            }),
            notice: None,
            popup: None,
        }
    }

    fn notice_is_current(&self, now: Instant) -> bool {
        self.notice.as_ref().is_some_and(|notice| {
            now < notice.expires && self.policy.still_relevant(&notice.advisory, now)
        })
    }
}

#[derive(Clone)]
struct Notice {
    id: u64,
    expires: Instant,
    advisory: Advisory,
}

impl Reader {
    pub(super) fn monitor_meeting_apps(&mut self, cx: &mut Context<Self>) {
        if !supports_microphone_activity() {
            return;
        }
        cx.spawn(async move |reader, cx| {
            loop {
                cx.background_executor().timer(POLL_INTERVAL).await;
                let Ok(revision) = reader.update(cx, |reader, cx| {
                    if reader.meeting_advisories.notice.is_some()
                        && !reader.meeting_advisories.notice_is_current(Instant::now())
                    {
                        reader.clear_meeting_notice(cx);
                    }
                    reader
                        .meeting_advisories
                        .settings
                        .enabled
                        .then_some(reader.meeting_advisories.revision)
                }) else {
                    break;
                };
                let Some(revision) = revision else {
                    continue;
                };
                let result = cx.background_spawn(async { microphone_activity() }).await;
                if reader
                    .update(cx, |reader, cx| {
                        reader.meeting_activity(revision, result, cx)
                    })
                    .is_err()
                {
                    break;
                }
            }
        })
        .detach();
    }

    fn meeting_activity(
        &mut self,
        revision: u64,
        result: io::Result<Vec<MicrophoneActivity>>,
        cx: &mut Context<Self>,
    ) {
        if revision != self.meeting_advisories.revision {
            return;
        }
        let Ok(activity) = result else {
            self.meeting_advisories.policy.gap();
            return;
        };
        let can_offer = self.may_review_meeting() && self.meeting_advisories.notice.is_none();
        let now = Instant::now();
        let state = &mut self.meeting_advisories;
        let advisory = state.policy.observe(
            &activity,
            &state.settings,
            std::process::id(),
            can_offer,
            now,
        );
        if state.notice.is_some() && !state.notice_is_current(now) {
            self.clear_meeting_notice(cx);
        }
        if let Some(advisory) = advisory
            && (matches!(advisory, Advisory::Review(_)) || self.recording.has_recording_controls())
        {
            self.show_meeting_notice(advisory, now, cx);
        }
    }

    fn may_review_meeting(&self) -> bool {
        self.onboarding.is_none()
            && self.trash_target.is_none()
            && !self.loading
            && !self.settings_open
            && !self.recording.visible
            && !self.recording.busy_with_audio()
            && !self.local_setup.installing()
            && !self.editing_notebook()
            && !self.editing_collection()
            && !self.assistant.visible()
            && !self.chat_visible()
            && self.export_dialog.is_none()
            && !self.collection_export_running()
            && self.notebook_extras.is_none()
    }

    pub(super) fn begin_meeting_watch(
        &mut self,
        target: Option<&ProcessChoice>,
        cx: &mut Context<Self>,
    ) {
        self.clear_meeting_notice(cx);
        let state = &mut self.meeting_advisories;
        state.policy.arm(target, &state.settings, Instant::now());
    }

    pub(super) fn end_meeting_watch(&mut self, cx: &mut Context<Self>) {
        self.meeting_advisories.policy.disarm();
        self.clear_meeting_notice(cx);
    }

    fn show_meeting_notice(&mut self, advisory: Advisory, now: Instant, cx: &mut Context<Self>) {
        self.clear_meeting_notice(cx);
        let state = &mut self.meeting_advisories;
        state.next_id = state.next_id.wrapping_add(1);
        let notice = Notice {
            id: state.next_id,
            advisory,
            expires: now + NOTICE_LIFETIME,
        };
        let main_is_active = state
            .main_window
            .update(cx, |_, window, _| {
                recording_indicator_native::is_foreground(window)
            })
            .unwrap_or(false);
        if !main_is_active {
            let _ = open_call_popup(
                notice.clone(),
                crate::window_privacy::available() && self.exclude_app_windows_from_capture,
                cx,
            );
        }
        state.notice = Some(notice);
        cx.notify();
    }

    pub(super) fn clear_meeting_notice(&mut self, cx: &mut Context<Self>) {
        if let Some(window) = self.meeting_advisories.popup.take() {
            // The button may be handling an input event in this window.
            cx.defer(move |cx| {
                _ = window.update(cx, |_, window, _| window.remove_window());
            });
        }
        if self.meeting_advisories.notice.take().is_some() {
            cx.notify();
        }
    }

    fn respond_to_meeting_notice(&mut self, id: u64, accept: bool, cx: &mut Context<Self>) {
        let state = &self.meeting_advisories;
        let Some(notice) = state.notice.as_ref().filter(|notice| notice.id == id) else {
            return;
        };
        let action =
            (accept && state.notice_is_current(Instant::now())).then(|| notice.advisory.clone());
        self.clear_meeting_notice(cx);
        match action {
            Some(Advisory::Review(app)) if self.may_review_meeting() => {
                if self
                    .meeting_advisories
                    .policy
                    .current_process(&app)
                    .is_none()
                {
                    return;
                }
                self.show_recording_setup(cx);
                let main = self.meeting_advisories.main_window;
                cx.defer(move |cx| {
                    _ = main.update(cx, |_, window, _| window.activate_window());
                });
            }
            Some(Advisory::End) if self.recording.has_recording_controls() => {
                self.stop_recording(cx)
            }
            _ => {}
        }
    }

    pub(super) fn render_meeting_notice(&self, cx: &Context<Self>) -> Option<AnyElement> {
        let notice = self.meeting_advisories.notice.as_ref()?;
        Some(notice.render(&cx.weak_entity(), cx).into_any_element())
    }

    pub(super) fn render_meeting_advisory_settings(
        &self,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if !supports_microphone_activity() {
            return None;
        }

        let locale = language(cx);
        let palette = colors(cx);
        let heading = locale.text("meeting-detection");
        let mut section = div()
            .id("meeting-advisory-settings")
            .role(Role::Group)
            .aria_label(heading)
            .flex()
            .flex_col()
            .gap_3()
            .child(
                div()
                    .id("meeting-advisory-heading")
                    .role(Role::Heading)
                    .aria_level(3)
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .child(heading),
            )
            .child(
                div()
                    .text_sm()
                    .child(language(cx).text("get-a-reminder-when-a-listed-app")),
            );
        let enabled = self.meeting_advisories.settings.enabled;
        let toggle = crate::controls::switch(
            "meeting-detection",
            heading,
            enabled,
            |reader, value, cx| {
                reader.meeting_advisories.settings.enabled = value;
                reader.update_meeting_settings(cx);
            },
            cx,
        )
        .into_any_element();
        let watched_apps = &self.meeting_advisories.settings.apps;
        let mut apps = div()
            .id("meeting-watched-apps")
            .role(Role::Table)
            .aria_label(locale.text("meeting-watched-apps"))
            .flex()
            .flex_col()
            .border_1()
            .border_color(palette.border)
            .rounded_md()
            .overflow_hidden()
            .child(
                div()
                    .id("meeting-watched-apps-heading")
                    .role(Role::Row)
                    .flex()
                    .items_center()
                    .gap_2()
                    .px_3()
                    .py_2()
                    .text_xs()
                    .text_color(palette.muted)
                    .bg(palette.surface)
                    .child(
                        div()
                            .id("meeting-watched-app-column")
                            .role(Role::ColumnHeader)
                            .aria_label(locale.text("meeting-watched-app-column"))
                            .flex_1()
                            .min_w_0()
                            .child(locale.text("meeting-watched-app-column")),
                    )
                    .child(
                        div()
                            .id("meeting-watched-action-column")
                            .role(Role::ColumnHeader)
                            .aria_label(locale.text("meeting-watched-action-column"))
                            .w(px(100.))
                            .flex_shrink_0()
                            .text_right()
                            .child(locale.text("meeting-watched-action-column")),
                    ),
            );
        for (index, name) in watched_apps.iter().enumerate() {
            let remove =
                locale.message("meeting-advisories-remove", &[("name", (name).to_string())]);
            let name = name.clone();
            apps = apps.child(
                div()
                    .id(("meeting-watched-app", index))
                    .role(Role::Row)
                    .aria_label(name.clone())
                    .flex()
                    .gap_2()
                    .items_center()
                    .px_3()
                    .py_2()
                    .border_t_1()
                    .border_color(palette.border)
                    .child(
                        div()
                            .id("meeting-watched-app-name")
                            .role(Role::Cell)
                            .aria_label(name.clone())
                            .flex_1()
                            .min_w_0()
                            .child(name.clone()),
                    )
                    .child(
                        div()
                            .id("meeting-watched-app-action")
                            .role(Role::Cell)
                            .w(px(100.))
                            .flex_shrink_0()
                            .flex()
                            .justify_end()
                            .child(
                                button(
                                    ("remove-meeting-app", index),
                                    locale.text("remove").into(),
                                    move |reader, cx| {
                                        reader
                                            .meeting_advisories
                                            .settings
                                            .apps
                                            .retain(|app| app != &name);
                                        reader.update_meeting_settings(cx);
                                    },
                                    cx,
                                )
                                .accessibility_label(remove),
                            ),
                    ),
            );
        }
        let empty = watched_apps.is_empty();
        let app_input = self.meeting_advisories.add_app.clone();
        let add = locale.text("add-app").to_owned();
        let reset = locale.text("restore-default-apps").to_owned();
        let none = locale.text("no-apps-selected");
        section = section
            .child(toggle)
            .when(empty, |section| section.child(div().text_sm().child(none)))
            .when(!empty, |section| section.child(apps))
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_2()
                    .child(div().flex_1().min_w(px(210.)).child(app_input))
                    .child(button("add-meeting-app", add, Reader::add_meeting_app, cx))
                    .child(button(
                        "reset-meeting-apps",
                        reset,
                        |reader, cx| {
                            reader.meeting_advisories.settings.apps = Settings::default().apps;
                            reader.update_meeting_settings(cx);
                        },
                        cx,
                    )),
            );
        Some(section.into_any_element())
    }

    fn add_meeting_app(&mut self, cx: &mut Context<Self>) {
        let input = self.meeting_advisories.add_app.read(cx).value().to_owned();
        if self.meeting_advisories.settings.add(&input) {
            self.meeting_advisories.add_app.update(cx, TextEntry::clear);
            self.update_meeting_settings(cx);
        } else if !input.trim().is_empty() {
            self.status = language(cx)
                .text("enter-a-new-process-name-or-macos")
                .into();
            cx.notify();
        }
    }

    fn update_meeting_settings(&mut self, cx: &mut Context<Self>) {
        self.meeting_advisories.revision = self.meeting_advisories.revision.wrapping_add(1);
        self.meeting_advisories.policy.reset();
        self.clear_meeting_notice(cx);
        self.status.clear();
        self.save_preferences();
        cx.notify();
    }
}

impl Notice {
    fn render(&self, reader: &WeakEntity<Reader>, cx: &App) -> impl IntoElement {
        let locale = language(cx);
        let palette = colors(cx);
        let (heading, instruction, confirm, dismiss, id) = match &self.advisory {
            Advisory::Review(app) => (
                locale.message(
                    "call-detected-in",
                    &[("value1", (app.process.name).to_string())],
                ),
                locale.text("review-your-recording-settings-for-this-call"),
                locale.text("review-recording"),
                locale.text("dismiss"),
                "call-detected",
            ),
            Advisory::End => (
                locale.text("the-call-may-have-ended").to_owned(),
                locale.text("your-recording-is-still-running"),
                locale.text("stop-and-save"),
                locale.text("keep-recording"),
                "call-may-have-ended",
            ),
        };
        let respond = {
            let reader = reader.clone();
            let id = self.id;
            move |accept, cx: &mut App| {
                _ = reader.update(cx, |reader, cx| {
                    reader.respond_to_meeting_notice(id, accept, cx)
                });
            }
        };
        let decline = respond.clone();
        div()
            .flex()
            .flex_col()
            .gap_2()
            .px_3()
            .py_2()
            .border_1()
            .border_color(palette.border)
            .bg(palette.background)
            .text_color(palette.text)
            .child(
                div()
                    .id(id)
                    .role(Role::Status)
                    .aria_label(heading.clone())
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .truncate()
                    .child(heading),
            )
            .child(div().text_sm().child(instruction))
            .child(
                div()
                    .flex()
                    .gap_2()
                    .child(advisory_button(
                        "confirm-meeting-notice",
                        confirm,
                        move |cx| respond(true, cx),
                        cx,
                    ))
                    .child(advisory_button(
                        "dismiss-meeting-notice",
                        dismiss,
                        move |cx| decline(false, cx),
                        cx,
                    )),
            )
    }
}

fn advisory_button(
    id: &'static str,
    label: &'static str,
    action: impl Fn(&mut App) + Clone + 'static,
    cx: &App,
) -> impl IntoElement {
    let palette = colors(cx);
    gpui_base::Button::new(id)
        .accessibility_label(label)
        .cursor_pointer()
        .rounded_md()
        .px_2()
        .py_1()
        .text_sm()
        .bg(palette.accent)
        .text_color(palette.on_accent)
        .hover(|style| style.bg(palette.accent_hover))
        .focus_visible(|style| style.border_1().border_color(palette.text))
        .on_click(move |_, _, cx| action(cx))
        .child(label)
}

struct CallPopup {
    reader: WeakEntity<Reader>,
    notice: Notice,
    _observe_style: Subscription,
}

impl Render for CallPopup {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .size_full()
            .bg(colors(cx).background)
            .child(self.notice.render(&self.reader, cx))
    }
}

fn open_call_popup(
    notice: Notice,
    exclude_from_capture: bool,
    cx: &mut Context<Reader>,
) -> Option<()> {
    let display = cx.primary_display()?;
    let area = display.visible_bounds();
    let popup_size = size(
        px(416.).min(area.size.width),
        px(124.).min(area.size.height),
    );
    let offset = point(
        (area.size.width - popup_size.width - px(18.)).max(px(0.)),
        (area.size.height - popup_size.height - px(18.)).max(px(0.)),
    );
    let reader = cx.weak_entity();
    let title = language(cx).text("sonafolio-meeting-reminder");
    let configured = std::rc::Rc::new(std::cell::Cell::new(false));
    let ready = configured.clone();
    let id = notice.id;
    let popup = cx.open_window(
        WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(Bounds::new(
                area.origin + offset,
                popup_size,
            ))),
            kind: WindowKind::PopUp,
            titlebar: None,
            focus: false,
            show: true,
            is_resizable: false,
            is_minimizable: false,
            display_id: Some(display.id()),
            ..WindowOptions::default()
        },
        move |window, cx| {
            ready.set(recording_indicator_native::configure(window, exclude_from_capture).is_ok());
            if ready.get() {
                window.set_window_title(title);
            }
            cx.new(|cx| CallPopup {
                reader,
                notice,
                _observe_style: observe_style(cx),
            })
        },
    );
    cx.spawn(async move |reader, cx| {
        let Ok(window) = popup.await else { return };
        if !configured.get()
            || !reader
                .update(cx, |r, _| {
                    if r.meeting_advisories.notice.as_ref().map(|n| n.id) != Some(id) {
                        return false;
                    }
                    r.meeting_advisories.popup = Some(window);
                    true
                })
                .unwrap_or(false)
        {
            _ = window.update(cx, |_, w, _| w.remove_window());
        }
    })
    .detach();
    Some(())
}
