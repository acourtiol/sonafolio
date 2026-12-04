use super::*;
use crate::workspace::{self, DISPLAY, action, glyph, icon};
use chrono::{Datelike, NaiveDate, Weekday};
use gpui::{FontWeight, rgb};

pub(super) fn day_label(day: Option<NaiveDate>, today: NaiveDate, l: Language) -> String {
    match day {
        Some(d) if d == today => l.pick("Today", "Aujourd’hui").into(),
        Some(d) if Some(d) == today.pred_opt() => l.pick("Yesterday", "Hier").into(),
        Some(d) => display_date(d, l),
        None => l.pick("Earlier meetings", "Réunions précédentes").into(),
    }
}

fn display_date(day: NaiveDate, l: Language) -> String {
    if l == Language::English {
        return day.format("%A, %B %-d").to_string();
    }
    let weekday = match day.weekday() {
        Weekday::Mon => "Lundi",
        Weekday::Tue => "Mardi",
        Weekday::Wed => "Mercredi",
        Weekday::Thu => "Jeudi",
        Weekday::Fri => "Vendredi",
        Weekday::Sat => "Samedi",
        Weekday::Sun => "Dimanche",
    };
    let months = [
        "janvier",
        "février",
        "mars",
        "avril",
        "mai",
        "juin",
        "juillet",
        "août",
        "septembre",
        "octobre",
        "novembre",
        "décembre",
    ];
    format!("{weekday} {} {}", day.day(), months[day.month0() as usize])
}

impl Reader {
    pub(crate) fn render_today(&self, narrow: bool, cx: &mut Context<Self>) -> impl IntoElement {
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
            l.pick("Return to recording", "Revenir à l’enregistrement")
                .to_owned()
        } else if due.is_some() {
            l.pick(
                "Record meeting".to_owned(),
                "Enregistrer la réunion".to_owned(),
            )
        } else {
            l.pick("Record a meeting", "Enregistrer une réunion")
                .to_owned()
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
                        l.pick("Record another meeting", "Enregistrer une autre réunion")
                            .into(),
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
                    .child(l.pick("Record another meeting", "Enregistrer une autre réunion")),
                );
            }
        }
        if !busy {
            let source = self.recording.next_audio_choice().label(l);
            controls = controls.child(
                action(
                    "today-source",
                    format!("{} · {source}", l.pick("Recording source", "Source audio")),
                    |r, c| {
                        r.today_source_open = !r.today_source_open;
                        c.notify();
                    },
                    cx,
                )
                .aria_expanded(self.today_source_open)
                .px_2()
                .py_2()
                .rounded_md()
                .flex()
                .gap_2()
                .items_center()
                .text_sm()
                .text_color(cream)
                .hover(|s| s.bg(rgb(0x35435b)))
                .focus_visible(|s| s.border_1().border_color(cream))
                .child(glyph(icon!("mic"), 15., peach))
                .child(source)
                .when(
                    self.recording.next_audio_choice()
                        == crate::recording::AudioPreference::Automatic,
                    |s| s.child(l.pick("· System audio + mic", "· Son système + micro")),
                )
                .child("⌄"),
            );
        }
        let chrome_setup = if self.today_source_open
            && !busy
            && self.recording.next_audio_choice() == crate::recording::AudioPreference::Browser
        {
            self.render_chrome_setup(cx)
        } else {
            None
        };
        let hero = div()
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
                                l.pick("Meeting in progress", "Réunion en cours").to_owned()
                            } else {
                                due.map(|event| event.title.clone())
                                    .filter(|title| !title.trim().is_empty())
                                    .unwrap_or_else(|| {
                                        l.pick("New meeting", "Nouvelle réunion").to_owned()
                                    })
                            }),
                    )
                    .child(controls)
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
                            .child(workspace::heading(
                                "today-title",
                                l.pick("Today", "Aujourd’hui"),
                            ))
                            .child(
                                div()
                                    .pb_1()
                                    .text_sm()
                                    .text_color(p.muted)
                                    .child(display_date(day, l)),
                            ),
                    )
                    .child(hero)
                    .when(self.today_source_open && !busy, |page| {
                        page.child(
                            div()
                                .flex()
                                .flex_col()
                                .items_start()
                                .gap_3()
                                .p_3()
                                .rounded_lg()
                                .border_1()
                                .border_color(p.border)
                                .bg(p.surface)
                                .on_key_down(cx.listener(|r, e: &gpui::KeyDownEvent, _, c| {
                                    if e.keystroke.key == "escape" {
                                        r.today_source_open = false;
                                        c.notify();
                                    }
                                }))
                                .child(crate::recording::render_audio_preference(
                                    "today-sources",
                                    self.recording.next_audio_choice(),
                                    |r, choice, c| {
                                        r.recording.set_today_audio(choice);
                                        r.today_source_open = false;
                                        r.save_preferences();
                                        c.notify();
                                    },
                                    cx,
                                ))
                                .children(chrome_setup)
                                .child(button(
                                    "today-recording-options",
                                    l.pick("Recording options…", "Options d’enregistrement…")
                                        .into(),
                                    |r, c| {
                                        r.today_source_open = false;
                                        r.show_recording_setup(c);
                                    },
                                    cx,
                                )),
                        )
                    })
                    .children(self.render_setup_progress(cx))
                    .children(self.today_agenda(cx))
                    .children(self.render_today_commitments(cx))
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
                                    .child(l.pick("Recent meetings", "Réunions récentes")),
                            )
                            .child(button(
                                "today-meetings",
                                l.pick("All meetings", "Toutes les réunions").into(),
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
                    .child(div().text_color(p.muted).child(l.pick(
                        "Your saved meetings will appear here.",
                        "Vos réunions enregistrées apparaîtront ici.",
                    )))
                    .child(self.sample_notebook_button(cx)),
            );
        }
        page = page.child(rows);
        page
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn relative_days_follow_the_local_calendar_across_years() {
        let today = NaiveDate::from_ymd_opt(2026, 1, 1).unwrap();
        assert_eq!(day_label(today.pred_opt(), today, Language::French), "Hier");
        assert_eq!(day_label(Some(today), today, Language::English), "Today");
        assert_eq!(display_date(today, Language::French), "Jeudi 1 janvier");
    }
}
