use crate::{
    Reader,
    appearance::{colors, language, observe_style},
    button, recording_indicator_native,
};
use chrono::{Local, NaiveDate, Utc};
use gpui::{
    AnyElement, Bounds, Context, Role, Subscription, Window, WindowBounds, WindowHandle,
    WindowKind, WindowOptions, div, point, prelude::*, px, size,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::time::{Duration, Instant};

const CHECK_EVERY: Duration = Duration::from_secs(30);
const POPUP_FOR: Duration = Duration::from_secs(15);
const SHOW_FOR: Duration = Duration::from_secs(10 * 60);

#[derive(Clone, Default, Deserialize, Serialize)]
#[serde(default, rename_all = "camelCase")]
pub(super) struct Settings {
    calendar: bool,
    deadlines: bool,
    last_deadlines: Option<NaiveDate>,
}

impl Settings {
    fn mark_deadlines(&mut self, today: NaiveDate, pending: bool) -> bool {
        if !self.deadlines || !pending || self.last_deadlines.is_some_and(|last| last >= today) {
            return false;
        }
        self.last_deadlines = Some(today);
        true
    }
}

// Calendar API event data is scoped to the current app session.
#[derive(Default)]
struct SeenMeetings(Vec<(i64, [u8; 32])>);

impl SeenMeetings {
    fn mark(&mut self, now: i64, events: impl IntoIterator<Item = (i64, [u8; 32])>) -> bool {
        self.0.retain(|(start, _)| *start > now);
        let Some(event) = events.into_iter().find(|event| !self.0.contains(event)) else {
            return false;
        };
        if self.0.len() >= 128 {
            return false;
        }
        self.0.push(event);
        true
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Calendar,
    Deadline,
}

impl Kind {
    fn preference(self) -> &'static str {
        match self {
            Self::Calendar => "remind-me-before-meetings",
            Self::Deadline => "remind-me-about-due-commitments",
        }
    }

    fn notice(self) -> &'static str {
        match self {
            Self::Calendar => "reminder-meeting-starts-soon",
            Self::Deadline => "reminder-commitments-are-due",
        }
    }
}

#[derive(Default)]
pub(super) struct Reminders {
    pub settings: Settings,
    seen_meetings: SeenMeetings,
    notice: Option<(Kind, Instant)>,
    popup: Option<WindowHandle<ReminderPopup>>,
}

impl Reminders {
    pub fn new(settings: Settings) -> Self {
        Self {
            settings,
            ..Self::default()
        }
    }
}

impl Reader {
    pub fn monitor_reminders(&mut self, cx: &mut Context<Self>) {
        cx.spawn(async move |reader, cx| {
            loop {
                cx.background_executor().timer(CHECK_EVERY).await;
                if reader.update(cx, Reader::check_reminders).is_err() {
                    break;
                }
            }
        })
        .detach();
    }

    fn check_reminders(&mut self, cx: &mut Context<Self>) {
        if self
            .reminders
            .notice
            .is_some_and(|(_, shown)| shown.elapsed() >= SHOW_FOR)
        {
            self.dismiss_reminder(cx);
        }
        if self.onboarding.is_some() {
            return;
        }

        let now = Utc::now().timestamp();
        let today = Local::now().date_naive();
        let kind = if self.reminders.settings.calendar
            && self.reminders.seen_meetings.mark(
                now,
                self.agenda
                    .imminent_meetings(now)
                    .map(|(start, id)| (start, Sha256::digest(id.as_bytes()).into())),
            ) {
            Kind::Calendar
        } else if self.reminders.notice.is_none()
            && self.reminders.settings.deadlines
            && self
                .reminders
                .settings
                .mark_deadlines(today, self.has_due_commitments(today))
        {
            Kind::Deadline
        } else {
            return;
        };
        self.dismiss_reminder(cx);
        if kind == Kind::Deadline {
            self.save_preferences();
        }
        let shown = Instant::now();
        self.reminders.notice = Some((kind, shown));
        let active = self.main_window.update(cx, |_, window, _| {
            recording_indicator_native::is_foreground(window)
        });
        if !active.unwrap_or(false) {
            self.reminders.popup = open_popup(kind, self.exclude_app_windows_from_capture, cx);
            if self.reminders.popup.is_some() {
                cx.spawn(async move |reader, cx| {
                    cx.background_executor().timer(POPUP_FOR).await;
                    _ = reader.update(cx, |reader, cx| {
                        if reader.reminders.notice == Some((kind, shown)) {
                            reader.close_reminder_popup(cx);
                        }
                    });
                })
                .detach();
            }
        }
        cx.notify();
    }

    fn close_reminder_popup(&mut self, cx: &mut Context<Self>) {
        if let Some(window) = self.reminders.popup.take() {
            cx.defer(move |cx| {
                _ = window.update(cx, |_, window, _| window.remove_window());
            });
        }
    }

    fn dismiss_reminder(&mut self, cx: &mut Context<Self>) {
        self.close_reminder_popup(cx);
        if self.reminders.notice.take().is_some() {
            cx.notify();
        }
    }

    pub fn render_reminder(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let (kind, _) = self.reminders.notice?;
        let locale = language(cx);
        let palette = colors(cx);
        Some(
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .justify_between()
                .gap_2()
                .rounded_md()
                .bg(palette.surface)
                .border_1()
                .border_color(palette.accent)
                .p_2()
                .child(
                    div()
                        .id("today-reminder")
                        .role(Role::Status)
                        .text_sm()
                        .child(locale.text(kind.notice())),
                )
                .child(button(
                    "dismiss-today-reminder",
                    locale.text("dismiss").to_owned(),
                    Reader::dismiss_reminder,
                    cx,
                ))
                .into_any_element(),
        )
    }

    pub fn render_reminder_settings(&self, cx: &mut Context<Self>) -> AnyElement {
        let locale = language(cx);
        let mut row = div().flex().flex_wrap().gap_2();
        for (kind, selected) in [
            (Kind::Calendar, self.reminders.settings.calendar),
            (Kind::Deadline, self.reminders.settings.deadlines),
        ] {
            row = row.child(crate::controls::switch(
                kind.preference(),
                locale.text(kind.preference()),
                selected,
                move |reader, enabled, cx| {
                    match kind {
                        Kind::Calendar => reader.reminders.settings.calendar = enabled,
                        Kind::Deadline => reader.reminders.settings.deadlines = enabled,
                    }
                    if !enabled
                        && reader
                            .reminders
                            .notice
                            .is_some_and(|(active, _)| active == kind)
                    {
                        reader.dismiss_reminder(cx);
                    }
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
            .child(div().text_sm().child(locale.text("reminders-while-open")))
            .child(row)
            .into_any_element()
    }
}

struct ReminderPopup {
    kind: Kind,
    _style: Subscription,
}

impl Render for ReminderPopup {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = colors(cx);
        div()
            .id("reminder-popup")
            .role(Role::Status)
            .size_full()
            .flex()
            .items_center()
            .bg(palette.surface)
            .text_color(palette.text)
            .px_4()
            .child(language(cx).text(self.kind.notice()))
    }
}

fn open_popup(
    kind: Kind,
    exclude: bool,
    cx: &mut Context<Reader>,
) -> Option<WindowHandle<ReminderPopup>> {
    let display = cx.primary_display()?;
    let area = display.visible_bounds();
    let dimensions = size(px(400.).min(area.size.width), px(76.).min(area.size.height));
    let offset = point(
        (area.size.width - dimensions.width - px(18.)).max(px(0.)),
        (area.size.height - dimensions.height - px(18.)).max(px(0.)),
    );
    let mut configured = false;
    let popup = cx
        .open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(Bounds::new(
                    area.origin + offset,
                    dimensions,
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
            |window, cx| {
                configured = recording_indicator_native::configure(
                    window,
                    crate::window_privacy::available() && exclude,
                )
                .is_ok();
                cx.new(|cx| ReminderPopup {
                    kind,
                    _style: observe_style(cx),
                })
            },
        )
        .ok()?;
    if !configured {
        _ = popup.update(cx, |_, window, _| window.remove_window());
        return None;
    }
    Some(popup)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deadlines_require_consent_and_do_not_repeat_after_reload() {
        let day = NaiveDate::from_ymd_opt(2026, 12, 5).unwrap();
        let mut settings = Settings::default();
        assert!(!settings.mark_deadlines(day, true));
        settings.deadlines = true;
        assert!(!settings.mark_deadlines(day, false));
        assert!(settings.mark_deadlines(day, true));
        let mut restored: Settings =
            serde_json::from_slice(&serde_json::to_vec(&settings).unwrap()).unwrap();
        assert!(!restored.mark_deadlines(day, true));
        assert!(restored.mark_deadlines(day.succ_opt().unwrap(), true));
    }

    #[test]
    fn calendar_deduplicates_an_occurrence_only_in_the_current_app_session() {
        let event = (150, [1; 32]);
        let rescheduled = (151, [1; 32]);
        let mut seen = SeenMeetings::default();
        assert!(seen.mark(100, [event]));
        assert!(!seen.mark(110, [event]));
        assert!(seen.mark(110, [event, rescheduled]));
        assert!(!seen.mark(150, []));
        assert_eq!(seen.0, [rescheduled]);
        assert!(SeenMeetings::default().mark(110, [event]));
    }
}
