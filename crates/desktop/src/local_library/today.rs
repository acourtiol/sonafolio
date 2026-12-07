use super::*;
use crate::workspace::{self, DISPLAY, action, glyph, icon};
use chrono::{Datelike, NaiveDate};
use gpui::{FontWeight, rgb};

pub(super) fn day_label(day: Option<NaiveDate>, today: NaiveDate, l: Language) -> String {
    match day {
        Some(d) if d == today => l.text("today").into(),
        Some(d) if Some(d) == today.pred_opt() => l.text("yesterday").into(),
        Some(d) => display_date(d, l),
        None => l.text("earlier-meetings").into(),
    }
}

fn display_date(day: NaiveDate, l: Language) -> String {
    let weekday = [
        "date-monday",
        "date-tuesday",
        "date-wednesday",
        "date-thursday",
        "date-friday",
        "date-saturday",
        "date-sunday",
    ][day.weekday().num_days_from_monday() as usize];
    let month = [
        "date-january",
        "date-february",
        "date-march",
        "date-april",
        "date-may",
        "date-june",
        "date-july",
        "date-august",
        "date-september",
        "date-october",
        "date-november",
        "date-december",
    ][day.month0() as usize];
    l.message(
        "library-day-heading",
        &[
            ("weekday", l.text(weekday).into()),
            ("month", l.text(month).into()),
            ("day", day.day().to_string()),
        ],
    )
}

impl Reader {
    pub(crate) fn render_today(
        &mut self,
        narrow: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        self.maybe_auto_open_weekly_review(cx);
        let l = language(cx);
        let p = colors(cx);
        let day = Local::now().date_naive();
        let ink = rgb(0x202d45);
        let cream = rgb(0xfff7e9);
        let peach = rgb(0xffb594);
        let live = self.recording.live_recording();
        let busy = self.recording.busy_with_audio();
        let due = (!busy)
            .then(|| self.agenda.due_event(chrono::Utc::now().timestamp()))
            .flatten();
        let event_id = due.map(|event| event.id.clone());
        let record = if live {
            l.text("return-to-recording").to_owned()
        } else if due.is_some() {
            l.text("record-meeting").to_owned()
        } else {
            l.text("record-a-meeting").to_owned()
        };
        let mut controls = div().flex().flex_wrap().items_center().gap_3();
        if !busy || live {
            controls = controls.child(
                action(
                    "today-record",
                    record.clone(),
                    move |r, c| {
                        if r.recording.live_recording() {
                            r.show_recording_controls(c);
                        } else if let Some(id) = &event_id {
                            r.quick_record_event(id, c);
                        } else {
                            r.quick_record(c);
                        }
                    },
                    cx,
                )
                .px_4()
                .py_2()
                .rounded_md()
                .flex()
                .gap_2()
                .items_center()
                .bg(peach)
                .text_color(ink)
                .font_weight(FontWeight::SEMIBOLD)
                .hover(|s| s.bg(rgb(0xffccb4)))
                .focus_visible(|s| s.border_2().border_color(cream))
                .child(glyph(icon!("record"), 17., ink))
                .child(
                    div()
                        .max_w(px(if narrow { 210. } else { 360. }))
                        .truncate()
                        .child(record),
                ),
            );
            if due.is_some() {
                controls = controls.child(
                    action(
                        "today-record-adhoc",
                        l.text("record-another-meeting").into(),
                        |r, c| r.quick_record(c),
                        cx,
                    )
                    .px_2()
                    .py_2()
                    .rounded_md()
                    .text_sm()
                    .text_color(cream)
                    .hover(|s| s.bg(rgb(0x35435b)))
                    .focus_visible(|s| s.border_1().border_color(cream))
                    .child(l.text("record-another-meeting")),
                );
            }
        }
        if !busy {
            controls = controls.child(
                crate::recording::render_audio_choices(
                    "today-source",
                    Some(self.recording.next_audio_choice()),
                    |reader, choice, cx| {
                        reader.recording.set_today_audio(choice);
                        reader.save_preferences();
                        cx.notify();
                    },
                    cx,
                )
                .leading_icon(glyph(icon!("mic"), 15., p.accent)),
            );
        }
        if !busy && !self.chrome_owns_recording() {
            controls = controls.child(self.companion_button(cx));
        }
        let hero =
            div()
                .w_full()
                .flex_shrink_0()
                .rounded_lg()
                .bg(ink)
                .text_color(cream)
                .flex()
                .items_center()
                .gap_3()
                .p(px(if narrow { 16. } else { 24. }))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .items_start()
                        .gap_3()
                        .child(
                            div()
                                .font_family(DISPLAY)
                                .text_size(px(if narrow { 28. } else { 36. }))
                                .line_height(px(if narrow { 33. } else { 41. }))
                                .child(if live {
                                    l.text("meeting-in-progress").to_owned()
                                } else {
                                    due.map(|event| event.title.clone())
                                        .filter(|title| !title.trim().is_empty())
                                        .unwrap_or_else(|| l.text("new-meeting").to_owned())
                                }),
                        )
                        .child(controls)
                        .when(due.is_some(), |hero| {
                            hero.child(div().text_sm().text_color(cream).child(
                                l.text("recording-this-meeting-saves-invitation-details-and"),
                            ))
                        })
                        .when(!busy, |s| {
                            s.when_some(self.today_playback_notice(cx), |s, status| {
                                s.child(div().text_sm().text_color(cream).child(status))
                            })
                        }),
                );
        let mut page = div()
            .id("today-scroll")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_4()
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .gap_2()
                            .items_end()
                            .justify_between()
                            .child(workspace::heading("today-title", l.text("today")))
                            .child(
                                div()
                                    .pb_1()
                                    .text_sm()
                                    .text_color(p.muted)
                                    .child(display_date(day, l)),
                            ),
                    )
                    .child(hero)
                    .children(self.render_setup_progress(cx))
                    .children(self.today_agenda(cx))
                    .child(
                        div()
                            .mt_2()
                            .flex()
                            .items_center()
                            .gap_2()
                            .justify_between()
                            .child(
                                div()
                                    .font_family(DISPLAY)
                                    .text_size(px(27.))
                                    .child(l.text("recent-meetings")),
                            )
                            .child(button(
                                "today-meetings",
                                l.text("all-meetings").into(),
                                Self::open_meetings,
                                cx,
                            )),
                    ),
            );
        let mut rows = div().flex().flex_col().gap_1();
        let mut previous_day = None;
        let mut count = 0;
        for (index, item) in self
            .local_library
            .iter()
            .flat_map(|lib| lib.sessions.iter().enumerate())
            .filter(|(_, s)| !s.archived)
            .take(6)
        {
            let when = listing_time(item);
            let date = when.map(|d| d.date_naive());
            if count == 0 || previous_day != date {
                rows = rows.child(
                    div()
                        .pt_3()
                        .pb_1()
                        .text_sm()
                        .text_color(p.muted)
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(day_label(date, day, l)),
                );
                previous_day = date;
            }
            count += 1;
            let mut details = Vec::new();
            if let Some(time) = when {
                details.push(time.format("%H:%M").to_string());
            }
            if item.duration_ms > 0 {
                details.push(crate::timestamp(item.duration_ms));
            }
            rows = rows.child(
                action(
                    ("today-meeting", index),
                    item.title.clone(),
                    move |r, c| r.open_local_session(index, false, c),
                    cx,
                )
                .w_full()
                .px_3()
                .py_2()
                .flex()
                .items_center()
                .gap_3()
                .rounded_md()
                .border_1()
                .border_color(p.border)
                .bg(p.surface)
                .hover(|s| s.bg(p.selected))
                .focus_visible(|s| s.border_color(p.accent))
                .child(glyph(icon!("notes"), 18., p.accent))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .font_weight(FontWeight::MEDIUM)
                        .child(item.title.clone()),
                )
                .child(
                    div()
                        .flex_shrink_0()
                        .text_sm()
                        .text_color(p.muted)
                        .child(details.join("  ·  ")),
                )
                .child(glyph(icon!("arrow"), 15., p.muted)),
            );
        }
        if count == 0 && !self.loading {
            rows = rows.child(
                div()
                    .mt_2()
                    .flex()
                    .flex_col()
                    .items_start()
                    .gap_3()
                    .p_4()
                    .rounded_lg()
                    .border_1()
                    .border_color(p.border)
                    .bg(p.surface)
                    .child(
                        div()
                            .text_color(p.muted)
                            .child(l.text("your-saved-meetings-will-appear-here")),
                    )
                    .child(self.sample_notebook_button(cx)),
            );
        }
        page = page.child(rows).child(
            div()
                .pt_3()
                .flex()
                .flex_col()
                .gap_3()
                .children(self.render_today_commitments(cx))
                .children(self.render_today_weekly_review(cx))
                .child(self.render_reminder_settings(cx)),
        );
        page
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn relative_days_follow_the_local_calendar_across_years() {
        let today = NaiveDate::from_ymd_opt(2026, 1, 1).unwrap();
        assert_eq!(day_label(today.pred_opt(), today, Language::FRENCH), "Hier");
        assert_eq!(day_label(Some(today), today, Language::ENGLISH), "Today");
        assert_eq!(display_date(today, Language::FRENCH), "Jeudi 1 janvier");
    }
}
