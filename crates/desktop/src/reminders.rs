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
        let mut added = false;
        for event in events {
            if self.0.len() >= 128 {
                break;
            }
            if !self.0.contains(&event) {
                self.0.push(event);
                added = true;
            }
        }
        added
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Calendar,
    Deadline,
}

impl Kind {
    const ALL: [Self; 2] = [Self::Calendar, Self::Deadline];

    fn index(self) -> usize {
        match self {
            Self::Calendar => 0,
            Self::Deadline => 1,
        }
    }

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
    notices: [Option<Instant>; 2],
    popup: Option<(Kind, Instant, WindowHandle<ReminderPopup>)>,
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
        if self.onboarding.is_some() {
            return;
        }

        let now = Utc::now().timestamp();
        let today = Local::now().date_naive();
        let calendar_notice = &mut self.reminders.notices[Kind::Calendar.index()];
        if calendar_notice.is_some_and(|shown| shown.elapsed() >= SHOW_FOR) {
            self.dismiss_reminder(Kind::Calendar, cx);
        }
        if self.reminders.notices[Kind::Deadline.index()].is_some()
            && self.reminders.settings.last_deadlines != Some(today)
        {
            self.dismiss_reminder(Kind::Deadline, cx);
        }

        let deadlines = self.reminders.settings.deadlines
            && self
                .reminders
                .settings
                .mark_deadlines(today, self.has_due_commitments(today));
        let calendar = self.reminders.settings.calendar
            && self.reminders.seen_meetings.mark(
                now,
                self.agenda
                    .imminent_meetings(now)
                    .map(|(start, id)| (start, Sha256::digest(id.as_bytes()).into())),
            );
        if !calendar && !deadlines {
            return;
        }
        let shown = Instant::now();
        if deadlines {
            self.reminders.notices[Kind::Deadline.index()] = Some(shown);
            self.save_preferences();
        }
        if calendar {
            self.reminders.notices[Kind::Calendar.index()] = Some(shown);
        }
        let active = self.main_window.update(cx, |_, window, _| {
            recording_indicator_native::is_foreground(window)
        });
        if !active.unwrap_or(false) {
            let kind = if calendar {
                Kind::Calendar
            } else {
                Kind::Deadline
            };
            self.close_reminder_popup(cx);
            if let Some(window) = open_popup(kind, self.exclude_app_windows_from_capture, cx) {
                cx.spawn(async move |reader, cx| {
                    let Some((window, configured)) = window.await else {
                        return;
                    };
                    if !configured
                        || !reader
                            .update(cx, |r, _| {
                                if r.reminders.notices[kind.index()] != Some(shown)
                                    || r.reminders.popup.is_some()
                                {
                                    return false;
                                }
                                r.reminders.popup = Some((kind, shown, window));
                                true
                            })
                            .unwrap_or(false)
                    {
                        _ = window.update(cx, |_, w, _| w.remove_window());
                        return;
                    }
                    cx.background_executor().timer(POPUP_FOR).await;
                    if reader
                        .update(cx, |reader, cx| {
                            if reader
                                .reminders
                                .popup
                                .is_some_and(|(_, opened, _)| opened == shown)
                            {
                                reader.close_reminder_popup(cx);
                            }
                        })
                        .is_err()
                    {
                        _ = window.update(cx, |_, window, _| window.remove_window());
                    }
                })
                .detach();
            }
        }
        cx.notify();
    }

    fn close_reminder_popup(&mut self, cx: &mut Context<Self>) {
        if let Some((_, _, window)) = self.reminders.popup.take() {
            cx.defer(move |cx| {
                _ = window.update(cx, |_, window, _| window.remove_window());
            });
        }
    }

    fn dismiss_reminder(&mut self, kind: Kind, cx: &mut Context<Self>) {
        if self
            .reminders
            .popup
            .is_some_and(|(active, _, _)| active == kind)
        {
            self.close_reminder_popup(cx);
        }
        if self.reminders.notices[kind.index()].take().is_some() {
            cx.notify();
        }
    }

    pub fn render_reminder(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if self.reminders.notices.iter().all(Option::is_none) {
            return None;
        }
        let locale = language(cx);
        let palette = colors(cx);
        let mut stack = div().flex().flex_col().gap_1();
        for kind in Kind::ALL {
            if self.reminders.notices[kind.index()].is_none() {
                continue;
            }
            stack = stack.child(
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
                            .id(("today-reminder", kind.index()))
                            .role(Role::Status)
                            .text_sm()
                            .child(locale.text(kind.notice())),
                    )
                    .child(button(
                        ("dismiss-today-reminder", kind.index()),
                        locale.text("dismiss").to_owned(),
                        move |reader, cx| reader.dismiss_reminder(kind, cx),
                        cx,
                    )),
            );
        }
        Some(stack.into_any_element())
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
                    if !enabled {
                        reader.dismiss_reminder(kind, cx);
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
            .child(
                div()
                    .map(crate::typography::section)
                    .child(locale.text("reminders-while-open")),
            )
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
            .map(crate::typography::body)
            .role(Role::Status)
            .size_full()
            .flex()
            .items_center()
            .bg(palette.surface)
            .border_1()
            .border_color(palette.accent)
            .text_color(palette.text)
            .px_4()
            .child(language(cx).text(self.kind.notice()))
    }
}

fn open_popup(
    kind: Kind,
    exclude: bool,
    cx: &mut Context<Reader>,
) -> Option<impl Future<Output = Option<(WindowHandle<ReminderPopup>, bool)>> + use<>> {
    if exclude && !crate::window_privacy::available() {
        return None;
    }
    let display = cx.primary_display()?;
    let area = display.visible_bounds();
    let dimensions = size(px(400.).min(area.size.width), px(92.).min(area.size.height));
    let offset = point(
        (area.size.width - dimensions.width - px(18.)).max(px(0.)),
        (area.size.height - dimensions.height - px(18.)).max(px(0.)),
    );
    let configured = std::rc::Rc::new(std::cell::Cell::new(false));
    let ready = configured.clone();
    let popup = cx.open_window(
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
        move |window, cx| {
            ready.set(recording_indicator_native::configure(window, exclude).is_ok());
            cx.new(|cx| ReminderPopup {
                kind,
                _style: observe_style(cx),
            })
        },
    );
    Some(async move {
        let popup = popup.await.ok()?;
        Some((popup, configured.get()))
    })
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
        assert!(seen.mark(100, [event, rescheduled]));
        assert!(!seen.mark(110, [event, rescheduled]));
        assert!(!seen.mark(150, []));
        assert_eq!(seen.0, [rescheduled]);
        assert!(SeenMeetings::default().mark(110, [event]));
    }
}
