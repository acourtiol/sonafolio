use super::{Meeting, Reader, Scope, event_instant, event_time, language, store::invitation_hash};
use crate::{
    appearance::{Language, colors},
    button,
    runtime_setup::AssistantTask,
    workspace::{self, DISPLAY, glyph, icon},
};
use chrono::{DateTime, Local, Utc};
use gpui::{Context, Div, FontWeight, Role, div, prelude::*, px};

const PAGE: usize = 12;

impl Reader {
    pub(super) fn google_signin_button(
        &self,
        scope: Scope,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let l = language(cx);
        let label = if self.agenda.has_client() {
            match scope {
                Scope::Calendar => l.pick("Connect Google Calendar", "Connecter Google Agenda"),
                Scope::Drive => l.pick("Connect Google Drive", "Connecter Google Drive"),
                Scope::Profile => l.pick("Connect Google", "Connecter Google"),
            }
        } else {
            l.pick(
                "Choose Google desktop client…",
                "Choisir un client Google de bureau…",
            )
        };
        button(
            match scope {
                Scope::Calendar => "connect-google-calendar",
                Scope::Drive => "connect-google-drive",
                Scope::Profile => "connect-google-profile",
            },
            label.into(),
            move |r, c| r.connect_google(scope, c),
            cx,
        )
    }

    pub(crate) fn google_connections(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let l = language(cx);
        let p = colors(cx);
        let mut group = div().flex().flex_col().items_start().gap_3().child(
            div()
                .text_lg()
                .font_weight(FontWeight::SEMIBOLD)
                .child(l.pick("Google accounts", "Comptes Google")),
        );
        for (i, scope) in [Scope::Calendar, Scope::Drive].into_iter().enumerate() {
            let name = match scope {
                Scope::Calendar => l.pick("Google Calendar", "Google Agenda"),
                Scope::Drive => "Google Drive",
                Scope::Profile => "Google",
            };
            let connected = self.agenda.connection(scope).is_some();
            let mut row = div()
                .w_full()
                .flex()
                .flex_wrap()
                .items_center()
                .gap_2()
                .child(div().flex_1().min_w(px(130.)).child(name).child(
                    div().text_sm().text_color(p.muted).child(if connected {
                        l.pick("Connected on this device", "Connecté sur cet appareil")
                    } else {
                        l.pick("Disconnected", "Déconnecté")
                    }),
                ));
            row = row.child(button(
                ("google-settings-open", i),
                match scope {
                    Scope::Calendar => l.pick("Open agenda", "Ouvrir l’agenda"),
                    Scope::Drive => l.pick("Open backups", "Ouvrir les sauvegardes"),
                    Scope::Profile => l.pick("Open settings", "Ouvrir les paramètres"),
                }
                .into(),
                move |r, c| match scope {
                    Scope::Calendar => r.show_agenda(c),
                    Scope::Drive => r.open_drive_backups(c),
                    Scope::Profile => r.show_settings(c),
                },
                cx,
            ));
            let busy = match scope {
                Scope::Calendar => self.agenda.calendar_op.is_some(),
                Scope::Drive => self.agenda.drive_op.is_some(),
                Scope::Profile => false,
            };
            if connected && !busy {
                if self
                    .agenda
                    .connection(scope)
                    .is_some_and(|grant| grant.method == super::Method::OAuth)
                {
                    row = row.child(button(
                        ("google-reauthorize", i),
                        l.pick("Sign in again", "Se reconnecter").into(),
                        move |r, c| r.connect_google(scope, c),
                        cx,
                    ));
                }
                row = row.child(button(
                    ("google-disconnect", i),
                    l.pick("Disconnect on this device", "Déconnecter cet appareil")
                        .into(),
                    move |r, c| r.disconnect_google(scope, c),
                    cx,
                ));
            }
            group = group.child(row);
            if scope == Scope::Drive && connected {
                let automatic = self.agenda.cache.automatic_drive_backups;
                group = group.child(
                    div()
                        .w_full()
                        .flex()
                        .flex_col()
                        .gap_2()
                        .pl_3()
                        .border_l_2()
                        .border_color(p.border)
                        .child(button(
                            "google-drive-automatic-backups",
                            if automatic {
                                l.pick("Automatic backups · On", "Sauvegardes automatiques · Activées")
                            } else {
                                l.pick("Automatic backups · Off", "Sauvegardes automatiques · Désactivées")
                            }.into(),
                            move |reader, cx| reader.onboarding_enable_drive_backups(!automatic, cx),
                            cx,
                        ))
                        .child(
                            div()
                                .text_sm()
                                .text_color(p.muted)
                                .child(l.pick(
                                    "Backs up new or edited notebooks, including private notes and retained audio. Keeps the latest two versions. Older notebooks stay on this device until edited.",
                                    "Sauvegarde les carnets créés ou modifiés, y compris les notes privées et l’audio conservé. Conserve les deux versions les plus récentes. Les anciens carnets restent sur cet appareil jusqu’à leur modification.",
                                )),
                        ),
                );
                if !self.agenda.drive_message.is_empty() {
                    group = group.child(
                        div()
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .gap_2()
                            .child(
                                div()
                                    .id("google-drive-backup-status")
                                    .role(Role::Status)
                                    .text_sm()
                                    .child(self.agenda.drive_message.clone()),
                            )
                            .when(automatic, |row| {
                                row.child(button(
                                    "google-drive-backup-retry",
                                    l.pick("Check for changes", "Vérifier les modifications")
                                        .into(),
                                    Reader::refresh_drive_backup_jobs,
                                    cx,
                                ))
                            }),
                    );
                }
            }
            if scope == Scope::Calendar && !self.agenda.cache.briefs.is_empty() {
                group=group.child(div().text_sm().text_color(p.muted).child(l.pick(
                    "Disconnecting or replacing this calendar clears its preparation briefs. Save any brief you want to keep to a notebook first.",
                    "Déconnecter ou remplacer cet agenda efface ses fiches de préparation. Conservez d’abord les fiches souhaitées dans un carnet.",
                )));
            }
        }
        if self.agenda.cache.client.is_some()
            && self.agenda.cache.drive.is_none()
            && self
                .agenda
                .cache
                .calendar
                .is_none_or(|c| c.method == super::Method::Feed)
        {
            group = group.child(button(
                "google-change-client",
                l.pick(
                    "Choose another desktop client…",
                    "Choisir un autre client de bureau…",
                )
                .into(),
                |r, c| r.choose_google_client(Scope::Calendar, c),
                cx,
            ));
        }
        group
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
            .child(workspace::heading(
                "agenda-title",
                l.pick("Agenda", "Agenda"),
            ));
        if self.agenda.cache.calendar.is_some() && self.agenda.calendar_op.is_none() {
            title = title.child(button(
                "agenda-refresh",
                l.pick("Refresh calendar", "Actualiser l’agenda").into(),
                Reader::refresh_calendar,
                cx,
            ));
        }
        let mut content = div().w_full().flex().flex_col().gap_4().child(title);
        if let Some(op) = &self.agenda.calendar_op {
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
                        l.pick("Cancel", "Annuler").into(),
                        |r, c| r.cancel_google(Scope::Calendar, c),
                        cx,
                    )),
            );
        }
        if !self.agenda.calendar_message.is_empty() {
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
            content=content.child(div().id("agenda-skipped").role(Role::Status).text_sm().child(l.pick(
                format!("This calendar link contains {skipped} entries with unsupported dates or recurrence. Open Google Calendar to check them."),
                format!("Ce lien contient {skipped} événements aux dates ou récurrences non prises en charge. Consultez-les dans Google Agenda."))));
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
                    content = content.child(div().text_sm().text_color(p.muted).child(l.pick(
                        format!("Next 14 days · Last synced {when}"),
                        format!("14 prochains jours · Dernière synchronisation le {when}"),
                    )));
                }
                content.child(self.agenda_list(cx))
            }
        };
        div()
            .id("agenda-scroll")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .child(content)
    }

    fn agenda_connect(&self, cx: &mut Context<Self>) -> Div {
        let l = language(cx);
        let p = colors(cx);
        let card=div().w_full().p_5().flex().flex_col().items_start().gap_4().rounded_lg().bg(p.surface).border_1().border_color(p.border)
            .child(glyph(icon!("calendar"),28.,p.accent))
            .child(div().font_family(DISPLAY).text_size(px(30.)).child(l.pick("Prepare for your next meeting","Préparer votre prochaine réunion")))
            .child(l.pick("Bring your upcoming events here. Sonafolio’s local AI can draft a brief from the invitation and past meetings you choose.",
                "Retrouvez vos événements ici. L’IA locale de Sonafolio peut préparer une fiche à partir de l’invitation et des réunions passées de votre choix."));
        if self.agenda.calendar_op.is_some() {
            return card;
        }
        if self.agenda.feed_form {
            return card
            .child(l.pick("In Google Calendar settings, select your calendar, open Integrate calendar, and copy Secret address in iCal format. This link is saved in your device’s credential vault.",
                "Dans les paramètres Google Agenda, choisissez votre agenda, ouvrez Intégrer l’agenda et copiez l’adresse secrète au format iCal. Le lien est conservé dans le trousseau de cet appareil."))
            .child(self.agenda.input.clone())
            .child(div().flex().gap_2().child(workspace::primary("agenda-subscribe",l.pick("Connect calendar","Connecter l’agenda").into(),Reader::subscribe_calendar,cx))
                .child(button("agenda-hide-feed",l.pick("Back","Retour").into(),|r,c|{r.agenda.feed_form=false;r.agenda.input.update(c,|f,c|f.set_value("",c));c.notify();},cx)));
        }
        let feed_label = l.pick(
            "Connect with a calendar link",
            "Connecter avec un lien d’agenda",
        );
        let show_feed = |r: &mut Reader, c: &mut Context<Reader>| {
            r.agenda.feed_form = true;
            c.notify();
        };
        let mut buttons = div().flex().flex_wrap().gap_2();
        if self.agenda.has_client() {
            buttons = buttons
                .child(workspace::primary(
                    "agenda-google",
                    l.pick("Connect Google Calendar", "Connecter Google Agenda")
                        .into(),
                    |r, c| r.connect_google(Scope::Calendar, c),
                    cx,
                ))
                .child(button("agenda-feed", feed_label.into(), show_feed, cx));
        } else {
            buttons = buttons
                .child(workspace::primary(
                    "agenda-feed",
                    feed_label.into(),
                    show_feed,
                    cx,
                ))
                .child(self.google_signin_button(Scope::Calendar, cx));
        }
        card.child(buttons)
            .child(div().text_sm().text_color(p.muted).child(l.pick(
                "Read-only calendar access · Meeting preparation stays on this device",
                "Agenda en lecture seule · Préparation sur cet appareil",
            )))
    }

    pub(crate) fn today_agenda(&self, cx: &mut Context<Self>) -> Option<gpui::AnyElement> {
        self.agenda.cache.calendar.as_ref()?;
        let now = Utc::now().timestamp();
        let event = self
            .agenda
            .cache
            .meetings
            .iter()
            .filter(|m| event_instant(m, true).is_some_and(|t| t >= now))
            .min_by_key(|m| event_instant(m, false))?;
        let l = language(cx);
        let p = colors(cx);
        let title = display_title(event, l);
        let when = event_time(event, l == Language::French);
        let key = event.id.clone();
        let section = if event_instant(event, false).is_some_and(|t| t <= now) {
            l.pick("Happening now", "En cours")
        } else {
            l.pick("Up next", "À venir")
        };
        Some(
            workspace::action(
                "today-agenda",
                format!("{section} · {title}, {when}"),
                move |r, c| {
                    r.show_agenda(c);
                    r.select_agenda_event(key.clone(), c);
                },
                cx,
            )
            .flex_shrink_0()
            .flex()
            .gap_3()
            .items_center()
            .p_3()
            .border_1()
            .border_color(p.border)
            .bg(p.surface)
            .rounded_lg()
            .hover(|s| s.bg(p.selected))
            .focus_visible(|s| s.border_color(p.accent))
            .child(glyph(icon!("calendar"), 23., p.accent))
            .child(
                div()
                    .min_w_0()
                    .flex_1()
                    .child(div().text_xs().text_color(p.muted).child(section))
                    .child(
                        div()
                            .truncate()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(title),
                    ),
            )
            .child(div().text_sm().text_color(p.muted).child(when))
            .child(glyph(icon!("arrow"), 16., p.muted))
            .into_any_element(),
        )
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

    fn agenda_list(&self, cx: &mut Context<Self>) -> Div {
        let l = language(cx);
        let p = colors(cx);
        let french = l == Language::French;
        let now = Utc::now().timestamp();
        let events: Vec<_> = self
            .agenda
            .cache
            .meetings
            .iter()
            .filter(|e| event_instant(e, true).is_some_and(|t| t >= now))
            .collect();
        let mut list = div().flex().flex_col().gap_2();
        if events.is_empty() {
            return list.child(div().p_4().rounded_lg().bg(p.surface).child(l.pick(
                "No upcoming meetings in the next 14 days.",
                "Aucune réunion prévue dans les 14 prochains jours.",
            )));
        }
        let pages = events.len().div_ceil(PAGE);
        let page = self.agenda.page.min(pages - 1);
        for (index, event) in events.iter().enumerate().skip(page * PAGE).take(PAGE) {
            let key = event.id.clone();
            let when = event_time(event, french);
            let title = display_title(event, l);
            let record_key = key.clone();
            let open = workspace::action(
                ("upcoming-meeting", index),
                l.pick(
                    format!("Prepare {title}, {when}"),
                    format!("Préparer {title}, {when}"),
                ),
                move |r, c| r.select_agenda_event(key.clone(), c),
                cx,
            )
            .flex()
            .items_center()
            .gap_4()
            .p_3()
            .flex_1()
            .min_w_0()
            .rounded_md()
            .hover(|s| s.bg(p.selected))
            .focus_visible(|s| s.border_color(p.accent))
            .child(glyph(icon!("calendar"), 19., p.accent))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .child(div().font_weight(FontWeight::SEMIBOLD).child(title))
                    .child(div().text_sm().text_color(p.muted).child(when)),
            )
            .child(
                div()
                    .text_sm()
                    .text_color(p.muted)
                    .child(l.pick("Prepare", "Préparer")),
            )
            .child(glyph(icon!("arrow"), 16., p.muted));
            list = list.child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_1()
                    .pr_2()
                    .rounded_md()
                    .bg(p.surface)
                    .border_b_1()
                    .border_color(p.border)
                    .child(open)
                    .when(!self.recording.busy_with_audio(), |row| {
                        row.child(crate::secondary_button(
                            ("agenda-record", index),
                            l.pick("Record", "Enregistrer").into(),
                            move |r, c| {
                                r.select_agenda_event(record_key.clone(), c);
                                r.record_event(c);
                            },
                            cx,
                        ))
                    }),
            );
        }
        if pages > 1 {
            let controls = div()
                .flex()
                .gap_2()
                .items_center()
                .when(page > 0, |s| {
                    s.child(button(
                        "agenda-prev",
                        l.pick("Previous", "Précédent").into(),
                        move |r, c| {
                            r.agenda.page = page - 1;
                            c.notify();
                        },
                        cx,
                    ))
                })
                .child(format!("{} / {}", page + 1, pages))
                .when(page + 1 < pages, |s| {
                    s.child(button(
                        "agenda-next",
                        l.pick("Next", "Suivant").into(),
                        move |r, c| {
                            r.agenda.page = page + 1;
                            c.notify();
                        },
                        cx,
                    ))
                });
            list = list.child(controls);
        }
        list
    }

    fn agenda_detail(&self, event: &Meeting, cx: &mut Context<Self>) -> Div {
        let l = language(cx);
        let p = colors(cx);
        let french = l == Language::French;
        let mut panel = div()
            .flex()
            .flex_col()
            .gap_3()
            .items_start()
            .child(button(
                "agenda-back",
                l.pick("All upcoming meetings", "Toutes les réunions à venir")
                    .into(),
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
                    .child(event_time(event, french)),
            );
        if !event.attendees.is_empty() {
            panel = panel.child(div().text_sm().child(event.attendees.join(" · ")));
        }
        if !event.description.trim().is_empty() {
            panel = panel.child(div().child(event.description.clone()));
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
                        .child(l.pick("Preparation brief", "Fiche de préparation")),
                );
            if saved.invitation_hash != invitation_hash(event) {
                card = card.child(div().text_sm().text_color(p.warning).child(l.pick(
                    "The invitation has changed since this brief was prepared.",
                    "L’invitation a changé depuis la préparation de cette fiche.",
                )));
            }
            card = card.child(saved.brief.text.clone());
            for (i, source) in saved.brief.sources.iter().enumerate() {
                if let Some(entry) = self.agenda.source_list.iter().find(|e| e.id == source.id) {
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
        let candidates = self.agenda.sources_for(event);
        if self.agenda.prep_job.is_none() && !candidates.is_empty() {
            panel = panel.child(button(
                "agenda-choose-sources",
                l.pick(
                    format!(
                        "Choose past meetings ({})",
                        self.agenda.selected_sources.len()
                    ),
                    format!(
                        "Choisir des réunions passées ({})",
                        self.agenda.selected_sources.len()
                    ),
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
                    panel =
                        panel.child(div().text_sm().text_color(p.muted).child(
                            l.pick("No matching meetings.", "Aucune réunion correspondante."),
                        ));
                }
                for (i, source) in matches.into_iter().enumerate() {
                    let id = source.id.clone();
                    let checked = self.agenda.selected_sources.contains(&id);
                    let label = format!(
                        "{} · {}",
                        if checked {
                            l.pick("Included", "Incluse")
                        } else {
                            l.pick("Include", "Inclure")
                        },
                        source.title
                    );
                    if checked
                        || self.agenda.selected_sources.len()
                            < localscribe_assistant::meeting_prep::MAX_SOURCES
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
        let mut actions = div().flex().flex_wrap().items_center().gap_2();
        if self.agenda.prep_job.is_some() {
            actions =
                actions
                    .child(div().id("prep-progress").role(Role::Status).child(
                        l.pick("Preparing on this device…", "Préparation sur cet appareil…"),
                    ))
                    .child(button(
                        "prep-cancel",
                        l.pick("Stop preparation", "Arrêter la préparation").into(),
                        |r, c| {
                            if let Some(job) = &r.agenda.prep_job {
                                job.cancel();
                            }
                            c.notify();
                        },
                        cx,
                    ));
        } else if self.assistant.enabled
            && self.local_setup.ready(AssistantTask::Summary)
            && self.agenda.source_root.is_some()
        {
            let label = if brief.is_some() {
                l.pick("Regenerate brief", "Régénérer la fiche")
            } else {
                l.pick("Prepare on this device", "Préparer sur cet appareil")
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
                l.pick("Set up the local assistant", "Configurer l’assistant local")
                    .into(),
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
                l.pick("Copy brief", "Copier la fiche").into(),
                Reader::copy_event_brief,
                cx,
            ));
        }
        if !self.recording.busy_with_audio() {
            actions = actions.child(button(
                "agenda-new-recording",
                l.pick("Use in new recording", "Utiliser dans un enregistrement")
                    .into(),
                Reader::record_event,
                cx,
            ));
        }
        panel.child(actions)
    }
}

fn display_title(event: &Meeting, l: Language) -> String {
    if event.title.trim().is_empty() {
        l.pick("Calendar event", "Événement").into()
    } else {
        event.title.clone()
    }
}
