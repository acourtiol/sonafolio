use super::{Meeting, Reader, Scope, event_instant, event_time, language, store::invitation_hash};
use crate::{
    appearance::{Language, colors},
    button,
    workspace::{self, DISPLAY, glyph, icon},
};
use chrono::{DateTime, Local, Utc};
use gpui::{Context, Div, FontWeight, Role, div, prelude::*, px};

use super::Filter;

impl Reader {
    pub(crate) fn google_connection_card(
        &self,
        scope: Scope,
        onboarding: bool,
        cx: &mut Context<Self>,
    ) -> Div {
        let l = language(cx);
        let p = colors(cx);
        let calendar = scope == Scope::Calendar;
        let (title, description, id, operation, status) = if calendar {
            (
                l.text("google-calendar"),
                l.text("agenda-reads-the-next-14-days-of"),
                "calendar-connection",
                &self.agenda.calendar_op,
                &self.agenda.calendar_message,
            )
        } else {
            (
                "Google Drive",
                l.text("back-up-and-restore-notebooks-in-sonafolio"),
                "drive-connection",
                &self.agenda.drive_op,
                &self.agenda.drive_message,
            )
        };
        let grant = self.agenda.connection(scope);
        let oauth = grant.is_some_and(|grant| grant.method == super::Method::OAuth);
        let can_sign_in = grant
            .filter(|grant| grant.method == super::Method::OAuth)
            .map_or_else(
                || self.agenda.has_client(),
                |grant| {
                    grant.client.is_some()
                        || sonafolio_google::GoogleClient::has_build_credentials()
                },
            );
        let mut actions = crate::controls::action_row();
        if calendar && !onboarding && self.settings_open {
            actions = actions.child(button(
                "drive-folder-guide",
                l.text("use-a-google-drive-folder").into(),
                |_, _| {
                    let _ = open::that_detached(format!("{}#drive", super::SITE));
                },
                cx,
            ));
        }
        if let Some(op) = operation {
            actions = actions
                .child(
                    div()
                        .id((id, 0usize))
                        .role(Role::Status)
                        .text_sm()
                        .child(op.label.clone()),
                )
                .when(!op.disconnecting, |row| {
                    row.child(button(
                        (id, 1usize),
                        l.text("cancel").into(),
                        move |r, c| r.cancel_google(scope, c),
                        cx,
                    ))
                });
        } else {
            if can_sign_in && (!onboarding || !oauth) && (calendar || super::DIRECT_DRIVE_AVAILABLE)
            {
                let label = if oauth {
                    l.text("reconnect")
                } else if calendar {
                    l.text("connect-google-calendar")
                } else {
                    l.text("connect-google-drive")
                };
                if oauth {
                    actions = actions.child(button(
                        (id, 2usize),
                        label.into(),
                        move |r, c| r.connect_google(scope, c),
                        cx,
                    ));
                } else {
                    actions = actions.child(workspace::primary(
                        (id, 2usize),
                        label.into(),
                        move |r, c| {
                            r.connect_google(scope, c);
                        },
                        cx,
                    ));
                }
            }
        }
        if grant.is_some() && !onboarding && !operation.as_ref().is_some_and(|op| op.disconnecting)
        {
            actions = actions.child(button(
                (id, 4usize),
                l.text("disconnect-local-google-action").into(),
                move |r, c| r.disconnect_google(scope, c),
                cx,
            ));
        }
        if !calendar && grant.is_some() && !onboarding && super::DIRECT_DRIVE_AVAILABLE {
            actions = actions.child(button(
                (id, 3usize),
                l.text("open-backups").into(),
                Reader::open_drive_backups,
                cx,
            ));
        }
        let mut card = div()
            .w_full()
            .min_w_0()
            .flex()
            .flex_col()
            .gap_3()
            .max_w(gpui::px(720.))
            .py_4()
            .border_t_1()
            .border_color(p.border)
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(div().font_weight(FontWeight::SEMIBOLD).child(title))
                    .when(!onboarding, |row| {
                        row.child(crate::controls::help(
                            if calendar {
                                "calendar-help"
                            } else {
                                "drive-help"
                            },
                            description,
                            cx,
                        ))
                    }),
            )
            .when(onboarding, |card| {
                card.child(div().text_sm().text_color(p.muted).child(description))
            });
        if grant.is_some() {
            card = card.child(div().text_sm().child(
                if calendar && oauth && !self.agenda.cache.calendar_scope_current {
                    l.text("reconnect-to-update-calendar-permissions")
                } else if oauth {
                    l.text("connected-on-this-device")
                } else {
                    l.text("connected-via-calendar-link")
                },
            ));
        }
        if !can_sign_in {
            card = card.child(
                div()
                    .text_sm()
                    .text_color(p.muted)
                    .child(l.text("google-sign-in-requires-a-configured-sonafolio")),
            );
        }
        card = card.child(actions);
        if !status.is_empty() {
            card = card.child(
                div()
                    .id((id, 5usize))
                    .role(Role::Status)
                    .text_sm()
                    .child(status.clone()),
            );
        }
        if calendar && !onboarding {
            if grant.is_none() && operation.is_none() {
                card = card.child(self.calendar_link_control(cx));
            }
            if !self.agenda.cache.briefs.is_empty() {
                card = card.child(
                    div()
                        .text_sm()
                        .text_color(p.muted)
                        .child(l.text("save-briefs-you-want-to-keep-to")),
                );
            }
        }
        if !calendar && oauth {
            card = card.child(self.drive_backup_controls(cx));
        }
        card
    }

    fn drive_backup_controls(&self, cx: &mut Context<Self>) -> Div {
        let l = language(cx);
        let p = colors(cx);
        let enabled = self.onboarding_drive_backups_enabled();
        let library_approved = self.drive_backup_library_approved();
        let mut content = div()
            .flex()
            .flex_col()
            .items_start()
            .gap_2()
            .pt_2()
            .border_t_1()
            .border_color(p.border);
        if enabled || self.onboarding_drive_backup_library().is_some() {
            content = content.child(crate::controls::switch(
                "automatic-drive-backups",
                l.text("automatic-backups"),
                enabled,
                |r, checked, c| r.onboarding_enable_drive_backups(checked, c),
                cx,
            ));
        }
        if let Some(root) = self.onboarding_drive_backup_library() {
            let disclosure = if enabled && !library_approved {
                l.text("confirm-this-folder-to-resume-automatic-backups")
                    .to_owned()
            } else {
                l.message(
                    "includes-completed-notebooks-in-and-future-changes",
                    &[("value1", (root.display()).to_string())],
                )
            };
            content = content.child(div().text_sm().text_color(p.muted).child(disclosure));
            if enabled && !library_approved {
                let label = l.message(
                    "resume-backups-for",
                    &[("value1", (root.display()).to_string())],
                );
                content =
                    content
                        .child(div().text_sm().text_color(p.muted).child(
                            l.text("includes-transcripts-private-notes-slides-and-retained"),
                        ))
                        .child(button(
                            "drive-include-existing",
                            label,
                            Reader::approve_legacy_drive_backup_library,
                            cx,
                        ));
            }
        } else if !enabled {
            content = content.child(
                div()
                    .text_sm()
                    .child(l.text("choose-a-local-recording-folder-to-enable")),
            );
        }
        if enabled && library_approved && self.agenda.drive_op.is_none() {
            content = content.child(button(
                "drive-retry-backups",
                l.text("check-for-notebook-changes").into(),
                Reader::refresh_drive_backup_jobs,
                cx,
            ));
        }
        content
    }

    pub(crate) fn google_connections(&self, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .flex()
            .flex_col()
            .gap_3()
            .child(self.google_connection_card(Scope::Calendar, false, cx))
            .when(
                super::DIRECT_DRIVE_AVAILABLE || self.agenda.cache.drive.is_some(),
                |group| group.child(self.google_connection_card(Scope::Drive, false, cx)),
            )
    }

    pub(crate) fn render_agenda(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let l = language(cx);
        let p = colors(cx);
        let mut title = div()
            .flex()
            .flex_wrap()
            .items_center()
            .justify_between()
            .gap_2()
            .child(workspace::heading("agenda-title", l.text("agenda")))
            .child(self.companion_button(cx));
        if self.agenda.cache.calendar.is_some() && self.agenda.calendar_op.is_none() {
            title = title.child(button(
                "agenda-refresh",
                l.text("refresh-calendar").into(),
                Reader::refresh_calendar,
                cx,
            ));
        }
        if self.agenda.event().is_some() && self.can_use_companion_prep() {
            title = title.child(button(
                "agenda-use-companion-prep",
                l.text("companion-use-prep").into(),
                Reader::use_selected_companion_prep,
                cx,
            ));
        }
        let mut content = div().w_full().flex().flex_col().gap_4().child(title);
        if let Some(op) = self
            .agenda
            .calendar_op
            .as_ref()
            .filter(|_| self.agenda.cache.calendar.is_some())
        {
            content = content.child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap_3()
                    .items_center()
                    .child(
                        div()
                            .id("agenda-busy")
                            .role(Role::Status)
                            .child(op.label.clone()),
                    )
                    .child(button(
                        "agenda-cancel",
                        l.text("cancel").into(),
                        |r, c| r.cancel_google(Scope::Calendar, c),
                        cx,
                    )),
            );
        }
        if self.agenda.cache.calendar.is_some() && !self.agenda.calendar_message.is_empty() {
            content = content.child(
                div()
                    .id("agenda-notice")
                    .role(Role::Status)
                    .text_sm()
                    .child(self.agenda.calendar_message.clone()),
            );
        }
        let skipped = self.agenda.cache.skipped;
        if skipped > 0 {
            content = content.child(
                div()
                    .id("agenda-skipped")
                    .role(Role::Status)
                    .text_sm()
                    .child(l.message(
                        "this-calendar-link-contains-entries-with-unsupported",
                        &[("skipped", (skipped).to_string())],
                    )),
            );
        }
        content = match (self.agenda.cache.calendar, self.agenda.event()) {
            (None, _) => content.child(self.agenda_connect(cx)),
            (Some(_), Some(event)) => content.child(self.agenda_detail(event, cx)),
            (Some(_), None) => {
                if let Some(stamp) = self
                    .agenda
                    .cache
                    .refreshed
                    .and_then(DateTime::from_timestamp_millis)
                {
                    let when = stamp.with_timezone(&Local).format("%Y-%m-%d %H:%M");
                    content = content.child(div().text_sm().text_color(p.muted).child(
                        l.message("next-14-days-last-synced", &[("when", (when).to_string())]),
                    ));
                }
                content.child(self.schedule(false, cx))
            }
        };
        div()
            .id("agenda-scroll")
            .when(self.agenda.event().is_none(), |v| {
                v.track_scroll(&self.agenda.scroll)
            })
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .child(content)
    }

    fn agenda_connect(&self, cx: &mut Context<Self>) -> Div {
        self.google_connection_card(Scope::Calendar, false, cx)
    }

    fn calendar_link_control(&self, cx: &mut Context<Self>) -> Div {
        let l = language(cx);
        let p = colors(cx);
        let panel = div()
            .w_full()
            .max_w(px(560.))
            .min_w_0()
            .flex()
            .flex_col()
            .gap_2();
        if !self.agenda.feed_form {
            return panel.child(div().flex().child(button(
                "agenda-feed",
                l.text("use-a-calendar-link").into(),
                |r, c| {
                    r.agenda.feed_form = true;
                    c.notify();
                },
                cx,
            )));
        }
        panel
            .child(
                div()
                    .text_sm()
                    .text_color(p.muted)
                    .child(l.text("in-google-calendar-settings-select-your-calendar")),
            )
            .child(div().w_full().min_w_0().child(self.agenda.input.clone()))
            .child(
                crate::controls::action_row()
                    .child(workspace::primary(
                        "agenda-subscribe",
                        l.text("connect-calendar-link").into(),
                        Reader::subscribe_calendar,
                        cx,
                    ))
                    .child(button(
                        "agenda-hide-feed",
                        l.text("cancel").into(),
                        |r, c| {
                            r.agenda.feed_form = false;
                            r.agenda.input.update(c, |f, c| f.set_value("", c));
                            c.notify();
                        },
                        cx,
                    )),
            )
    }

    pub(crate) fn today_agenda(&self, cx: &mut Context<Self>) -> Option<gpui::AnyElement> {
        self.agenda.cache.calendar.as_ref()?;
        Some(self.schedule(true, cx).into_any_element())
    }

    fn set_hidden_event(&mut self, key: String, hide: bool, cx: &mut Context<Self>) {
        let owner = self.agenda.cache.calendar;
        let result = self.agenda.path().and_then(|path| {
            super::store::Cache::update(&path, |cache| {
                if cache.calendar != owner || owner.is_none() {
                    return Err(super::store::changed());
                }
                if hide {
                    cache.hidden.insert(key.clone());
                } else {
                    cache.hidden.remove(&key);
                }
                Ok(())
            })
        });
        match result {
            Ok(cache) => {
                self.agenda.reconcile(cache);
                self.agenda.undo = hide.then_some(key);
            }
            Err(e) => self.status = e.to_string(),
        }
        cx.notify();
    }

    fn select_agenda_event(&mut self, key: String, cx: &mut Context<Self>) {
        self.agenda.selected = Some(key);
        self.agenda.selected_sources.clear();
        self.agenda
            .source_filter
            .update(cx, |input, c| input.set_value("", c));
        self.agenda.choosing_sources = false;
        cx.notify();
    }

    fn schedule(&self, today: bool, cx: &mut Context<Self>) -> Div {
        let l = language(cx);
        let p = colors(cx);
        let filter = self.agenda.filter;
        let now = Utc::now().timestamp();
        let day = Local::now().date_naive();
        let date = |t| {
            DateTime::from_timestamp(t, 0)
                .unwrap()
                .with_timezone(&Local)
        };
        let events: Vec<_> = self
            .agenda
            .meetings()
            .iter()
            .filter_map(|m| {
                let start = event_instant(m, false)?;
                let end = event_instant(m, true)?;
                let hidden = self.agenda.hidden_key(m);
                if end <= now || end <= start || (filter == Filter::Hidden) != hidden.is_some() {
                    return None;
                }
                let provider = self.agenda.providers.get(&m.id).copied();
                if filter == Filter::Calls && provider.is_none() {
                    return None;
                }
                Some((start, end, m, provider, hidden))
            })
            .collect();
        let mut header = div()
            .flex()
            .flex_wrap()
            .gap_2()
            .items_center()
            .when(today, |v| {
                v.child(
                    div()
                        .flex_1()
                        .text_size(px(19.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(l.text("agenda")),
                )
            })
            .child(crate::controls::select(
                "schedule-filter",
                l.text("agenda"),
                Some(filter),
                [
                    (Filter::Calls, "schedule-calls"),
                    (Filter::All, "schedule-all"),
                    (Filter::Hidden, "schedule-hidden"),
                ]
                .into_iter()
                .map(|(f, k)| (f, l.text(k).into(), true))
                .collect(),
                None,
                |r, f, c| {
                    r.agenda.visible_count = 40;
                    r.agenda.filter = f;
                    r.agenda.scroll = Default::default();
                    c.notify()
                },
                cx,
            ));
        if let Some(key) = self.agenda.undo.clone() {
            header = header.child(button(
                "schedule-undo",
                l.text("schedule-undo").into(),
                move |r, c| r.set_hidden_event(key.clone(), false, c),
                cx,
            ));
        }
        let mut list = div().flex().flex_col().gap_2().child(header);
        if events.is_empty() {
            return list.child(div().text_sm().text_color(p.muted).child(l.text(
                if filter == Filter::Calls {
                    "schedule-empty"
                } else {
                    "schedule-none"
                },
            )));
        }
        let limit_day = date(events[0].0).date_naive().max(day);
        let next = events.iter().find(|e| e.0 > now).map(|e| e.0);
        let mut group = String::new();
        let mut until = 0;
        for (i, (start, end, m, provider, hidden)) in events.iter().enumerate() {
            let at = date(*start);
            if today && at.date_naive() > limit_day {
                break;
            }
            // Only break at the end of an overlap group.
            if i >= self.agenda.visible_count && *start >= until {
                list = list.child(button(
                    "more-meetings",
                    l.text("more").into(),
                    move |r, c| {
                        r.agenda.visible_count = i + 40;
                        c.notify()
                    },
                    cx,
                ));
                break;
            }
            let section = if *start <= now {
                l.text("happening-now").to_owned()
            } else if !today || at.date_naive() != day {
                at.format("%d/%m/%Y").to_string()
            } else if Some(*start) == next {
                l.text("up-next").into()
            } else {
                l.text("schedule-later").into()
            };
            if group != section {
                group = section;
                list = list.child(
                    div()
                        .pt_2()
                        .text_sm()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(p.muted)
                        .child(group.clone()),
                );
            }
            let overlap = *start < until || events.get(i + 1).is_some_and(|e| e.0 < *end);
            until = until.max(*end);
            let time = format!(
                "{} – {}",
                at.format("%H:%M"),
                date(*end).format(if date(*end).date_naive() == at.date_naive() {
                    "%H:%M"
                } else {
                    "%d/%m %H:%M"
                })
            );
            let mut details = vec![time];
            if let Some(name) = provider {
                details.push(name.to_string());
            }
            let mut meta = details.join(", ");
            if overlap {
                meta.push_str(&format!(", {}", l.text("schedule-overlap")));
            }
            let title = display_title(m, l);
            let id = m.id.clone();
            let text = div()
                .flex()
                .flex_col()
                .min_w_0()
                .gap_1()
                .child(
                    div()
                        .text_size(px(15.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(title.clone()),
                )
                .child(
                    crate::controls::action_row()
                        .child(crate::controls::metadata(details, cx))
                        .when(overlap, |line| {
                            line.child(
                                div()
                                    .text_size(px(13.))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(p.warning)
                                    .child(l.text("schedule-overlap")),
                            )
                        }),
                );
            let mut row = div()
                .flex()
                .items_center()
                .flex_wrap()
                .gap_2()
                .p_2()
                .rounded_md()
                .bg(p.surface)
                .border_b_1()
                .border_color(p.border);
            if let Some(key) = hidden.clone() {
                let label = if self.agenda.key(m, true).as_ref() == Some(&key) {
                    "schedule-restore-series"
                } else {
                    "schedule-restore"
                };
                list = list.child(row.child(div().flex_1().child(text)).child(button(
                    ("restore", i),
                    l.text(label).into(),
                    move |r, c| r.set_hidden_event(key.clone(), false, c),
                    cx,
                )));
                continue;
            }
            row = row.child(
                workspace::action(
                    ("schedule-open", i),
                    format!("{title}, {meta}"),
                    move |r, c| {
                        if today {
                            r.show_agenda(c);
                        }
                        r.select_agenda_event(id.clone(), c)
                    },
                    cx,
                )
                .min_w(px(155.))
                .flex_1()
                .flex()
                .items_center()
                .justify_between()
                .gap_2()
                .p_2()
                .rounded_md()
                .hover(|s| s.bg(p.selected))
                .focus_visible(|s| s.bg(p.selected))
                .child(text)
                .child(glyph(icon!("arrow"), 15., p.muted)),
            );
            if !self.recording.busy_with_audio() {
                let key = m.id.clone();
                let quick = today && self.agenda.eligible(m, now);
                row = row.child(button(
                    ("schedule-record", i),
                    l.text("record").into(),
                    move |r, c| {
                        if quick {
                            r.quick_record_event(&key, c)
                        } else {
                            r.select_agenda_event(key.clone(), c);
                            r.record_event(c)
                        }
                    },
                    cx,
                ));
            }
            let items = [false, true]
                .into_iter()
                .filter_map(|series| {
                    Some((
                        self.agenda.key(m, series)?,
                        l.text(if series {
                            "schedule-series"
                        } else {
                            "schedule-hide"
                        }),
                    ))
                })
                .collect::<Vec<_>>();
            let reader = cx.weak_entity();
            row = row.child(
                gpui_base::Popover::new(("event-more", i))
                    .trigger_with(move |_, _, _| {
                        gpui_base::Button::new(("more-trigger", i))
                            .accessibility_label(l.text("more"))
                            .size(px(34.))
                            .flex()
                            .items_center()
                            .justify_center()
                            .rounded_md()
                            .hover(|s| s.bg(p.selected))
                            .focus_visible(|s| s.bg(p.selected))
                            .child("•••")
                            .into_any_element()
                    })
                    .content(move |_, _, c| {
                        let mut menu = div()
                            .flex()
                            .flex_col()
                            .p_1()
                            .rounded_md()
                            .bg(p.surface)
                            .border_1()
                            .border_color(p.border)
                            .shadow_md();
                        for (j, (key, label)) in items.into_iter().enumerate() {
                            let reader = reader.clone();
                            menu = menu.child(
                                gpui_base::Button::new(("hide-item", j))
                                    .accessibility_label(label)
                                    .p_2()
                                    .text_sm()
                                    .hover(|s| s.bg(p.selected))
                                    .focus_visible(|s| s.bg(p.selected))
                                    .child(label)
                                    .on_click(c.listener(move |state, _, w, c| {
                                        state.dismiss(w, c);
                                        let _ = reader.update(c, |r, c| {
                                            r.set_hidden_event(key.clone(), true, c)
                                        });
                                    })),
                            );
                        }
                        menu
                    }),
            );
            list = list.child(row);
        }
        list
    }

    fn agenda_detail(&self, event: &Meeting, cx: &mut Context<Self>) -> Div {
        let l = language(cx);
        let p = colors(cx);

        let mut panel = div()
            .flex()
            .flex_col()
            .gap_3()
            .items_start()
            .child(crate::back_button(
                "agenda-back",
                l.text("all-upcoming-meetings").into(),
                |r, c| {
                    r.agenda.selected = None;
                    c.notify();
                },
                cx,
            ))
            .child(
                div()
                    .font_family(DISPLAY)
                    .text_size(px(32.))
                    .child(display_title(event, l)),
            )
            .child(
                div()
                    .text_sm()
                    .text_color(p.muted)
                    .child(event_time(event, l)),
            );
        if !event.attendees.is_empty() {
            panel = panel.child(div().text_sm().child(event.attendees.join(", ")));
        }
        if !event.description.trim().is_empty() {
            panel = panel.child(div().child(event.description.clone()));
        }
        if event.series_id.is_some()
            && let Some(path) = &self.local_path
            && let Some(source) = self.agenda.source_list.iter().find(|source| {
                &source.path == path && !source.archived && source.calendar_series_id.is_none()
            })
        {
            panel = panel.child(button(
                "link-current-notebook-to-series",
                l.message(
                    "link-open-notebook-to-series",
                    &[("title", source.title.clone())],
                ),
                Reader::link_open_notebook_to_series,
                cx,
            ));
        }
        let brief = self.agenda.brief_for(event);
        if let Some(saved) = brief {
            let mut card = div()
                .w_full()
                .p_4()
                .flex()
                .flex_col()
                .gap_2()
                .bg(p.surface)
                .rounded_lg()
                .border_1()
                .border_color(p.border)
                .child(
                    div()
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(l.text("preparation-brief")),
                );
            if saved.invitation_hash != invitation_hash(event) {
                card = card.child(
                    div()
                        .text_sm()
                        .text_color(p.warning)
                        .child(l.text("the-invitation-has-changed-since-this-brief")),
                );
            }
            card = card.child(saved.brief.text.clone());
            for (i, source) in saved.brief.sources.iter().enumerate() {
                if let Some((id, page)) = source
                    .id
                    .strip_prefix("document:")
                    .and_then(|v| v.split_once(':'))
                    && let Ok(page) = page.parse::<u32>()
                {
                    let id = id.to_owned();
                    let title = source.title.clone();
                    let library = self.agenda.source_root.clone();
                    card = card.child(button(
                        ("prep-page", i),
                        format!("[M{}] {}", i + 1, title),
                        move |r, c| {
                            if library.is_some() && r.local_recordings_path() == library {
                                r.show_search(c);
                                r.open_search_document_page(id.clone(), page, title.clone(), c);
                            }
                        },
                        cx,
                    ));
                } else if let Some(id) = source.id.strip_prefix("drive:")
                    && let Some(root) = self.agenda.source_root.as_deref()
                    && let Some(url) = self
                        .drive
                        .links
                        .get(&crate::drive::key(root, "event", &event.id))
                        .and_then(|docs| docs.iter().find(|d| d.id == id))
                        .and_then(|d| d.url())
                {
                    card = card.child(button(
                        ("prep-drive", i),
                        format!("[M{}] {}", i + 1, source.title),
                        move |_, c| c.open_url(&url),
                        cx,
                    ));
                } else if let Some(entry) =
                    self.agenda.source_list.iter().find(|e| e.id == source.id)
                {
                    let path = entry.path.clone();
                    card = card.child(button(
                        ("prep-source", i),
                        format!("[M{}] {}", i + 1, source.title),
                        move |r, c| r.load_open_folder(Some(path.clone()), c),
                        cx,
                    ));
                } else {
                    card = card.child(div().text_sm().child(format!(
                        "[M{}] {}",
                        i + 1,
                        source.title
                    )));
                }
            }
            panel = panel.child(card);
        }
        if let Some(series) = event.series_id.as_deref()
            && let Some(start) = event_instant(event, false)
        {
            let previous = self.agenda.series_follow_up.iter().filter(|meeting| {
                meeting.started_at < start
                    && meeting.ended_at <= start.min(chrono::Utc::now().timestamp())
            });
            let items = previous
                .filter_map(|meeting| {
                    let source = self.agenda.source_list.iter().find(|source| {
                        source.id == meeting.session_id
                            && source.calendar_series_id.as_deref() == Some(series)
                    })?;
                    Some(meeting.entries.iter().map(move |moment| (source, moment)))
                })
                .flatten();
            let mut rows = div().flex().flex_col().items_start().gap_2();
            let mut count = 0;
            for (index, (source, moment)) in items.take(10).enumerate() {
                let path = source.path.clone();
                let at = moment.elapsed_ms;
                let origin = format!("{}, {}", source.title, crate::timestamp(at));
                let kind = if moment.kind == "Action" {
                    l.text("timeline-action")
                } else {
                    l.text("agenda-follow-up-question")
                };
                let metadata = moment
                    .owner()
                    .map(str::to_owned)
                    .into_iter()
                    .chain(moment.due_date().map(|date| {
                        l.message("commitment-due-date", &[("date", date.to_string())])
                    }))
                    .collect::<Vec<_>>()
                    .join(", ");
                rows = rows.child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_1()
                        .child(format!("{kind}, {}", moment.text))
                        .when(!metadata.is_empty(), |row| {
                            row.child(div().text_sm().text_color(p.muted).child(metadata))
                        })
                        .child(button(
                            ("series-follow-up", index),
                            origin,
                            move |r, c| {
                                r.open_tool_session_at(path.clone(), None, Some(at), c);
                            },
                            cx,
                        )),
                );
                count += 1;
            }
            if count > 0 {
                panel = panel.child(
                    div()
                        .w_full()
                        .p_4()
                        .rounded_lg()
                        .border_1()
                        .border_color(p.border)
                        .flex()
                        .flex_col()
                        .gap_2()
                        .bg(p.surface)
                        .child(
                            div()
                                .font_weight(FontWeight::SEMIBOLD)
                                .child(l.text("agenda-open-from-last-time")),
                        )
                        .child(rows),
                );
            }
        }
        if let Some(root) = &self.agenda.source_root {
            panel = panel.child(self.drive.panel(
                crate::drive::key(root, "event", &event.id),
                false,
                false,
                cx,
            ));
        }
        let candidates = self.agenda.sources_for(event);
        let previous_series_count = self.agenda.included_series_count(event);
        if previous_series_count > 0 {
            panel = panel.child(div().text_sm().text_color(p.muted).child(l.message(
                "previous-meeting-in-this-series-will-inform",
                &[
                    ("previous-series-count", (previous_series_count).to_string()),
                    (
                        "value2",
                        (if previous_series_count == 1 { "" } else { "s" }).to_string(),
                    ),
                ],
            )));
        }
        if self.agenda.prep_job.is_none() {
            panel = panel.child(button(
                "agenda-context-mode",
                l.text(if self.agenda.manual_context {
                    "prep-manual"
                } else {
                    "prep-library"
                })
                .into(),
                |r, c| {
                    r.agenda.manual_context = !r.agenda.manual_context;
                    c.notify();
                },
                cx,
            ));
        }
        if self.agenda.prep_job.is_none() && !candidates.is_empty() {
            panel = panel.child(button(
                "agenda-choose-sources",
                l.message(
                    "choose-past-meetings",
                    &[("value1", (self.agenda.selected_sources.len()).to_string())],
                ),
                |r, c| {
                    r.agenda.choosing_sources = !r.agenda.choosing_sources;
                    c.notify();
                },
                cx,
            ));
            if self.agenda.choosing_sources {
                let query = self
                    .agenda
                    .source_filter
                    .read(cx)
                    .value()
                    .trim()
                    .to_lowercase();
                if candidates.len() > 10 || !query.is_empty() {
                    panel = panel.child(self.agenda.source_filter.clone());
                }
                let mut matches: Vec<_> = candidates
                    .into_iter()
                    .filter(|n| {
                        self.agenda.selected_sources.contains(&n.id)
                            || query.is_empty()
                            || n.title.to_lowercase().contains(&query)
                    })
                    .collect();
                matches.sort_by_key(|n| !self.agenda.selected_sources.contains(&n.id));
                matches.truncate(10);
                if matches.is_empty() {
                    panel = panel.child(
                        div()
                            .text_sm()
                            .text_color(p.muted)
                            .child(l.text("no-matching-meetings")),
                    );
                }
                for (i, source) in matches.into_iter().enumerate() {
                    let id = source.id.clone();
                    let checked = self.agenda.selected_sources.contains(&id);
                    let label = format!(
                        "{}, {}",
                        if checked {
                            l.text("included")
                        } else {
                            l.text("include-2")
                        },
                        source.title
                    );
                    if checked
                        || self.agenda.selected_sources.len()
                            < sonafolio_assistant::meeting_prep::MAX_SOURCES
                    {
                        panel = panel.child(button(
                            ("agenda-source", i),
                            label,
                            move |r, c| {
                                if r.agenda.selected_sources.contains(&id) {
                                    r.agenda.selected_sources.retain(|i| i != &id);
                                } else {
                                    r.agenda.selected_sources.push(id.clone());
                                }
                                c.notify();
                            },
                            cx,
                        ));
                    }
                }
            }
        }
        let mut actions = crate::controls::action_row();
        if self.agenda.prep_job.is_some() {
            actions = actions
                .child(
                    div()
                        .id("prep-progress")
                        .role(Role::Status)
                        .child(l.text("preparing-on-this-device")),
                )
                .child(button(
                    "prep-cancel",
                    l.text("stop-preparation").into(),
                    |r, c| {
                        if let Some(job) = &r.agenda.prep_job {
                            job.cancel();
                        }
                        c.notify();
                    },
                    cx,
                ));
        } else if self.assistant.enabled
            && self.local_setup.ready()
            && self.agenda.source_root.is_some()
        {
            let label = if brief.is_some() {
                l.text("regenerate-brief")
            } else {
                l.text("prepare-on-this-device")
            };
            actions = actions.child(workspace::primary(
                "prep-generate",
                label.into(),
                Reader::prepare_event,
                cx,
            ));
        } else {
            actions = actions.child(button(
                "prep-setup",
                l.text("set-up-the-local-assistant").into(),
                |r, c| {
                    r.show_settings(c);
                    r.settings_section = crate::settings::Section::Models;
                    c.notify();
                },
                cx,
            ));
        }
        if brief.is_some() {
            actions = actions.child(button(
                "prep-copy",
                l.text("copy-brief").into(),
                Reader::copy_event_brief,
                cx,
            ));
        }
        if !self.recording.busy_with_audio() {
            panel = panel.child(
                div()
                    .text_sm()
                    .child(l.text("using-this-event-in-a-recording-saves")),
            );
            actions = actions.child(button(
                "agenda-new-recording",
                l.text("use-in-new-recording").into(),
                Reader::record_event,
                cx,
            ));
        }
        panel.child(actions)
    }
}

fn display_title(event: &Meeting, l: Language) -> String {
    if event.title.trim().is_empty() {
        l.text("calendar-event").into()
    } else {
        event.title.clone()
    }
}
