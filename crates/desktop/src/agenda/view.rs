use super::{Meeting, Reader, Scope, event_instant, event_time, language, store::invitation_hash};
use crate::{
    appearance::{Language, colors},
    button,
    workspace::{self, DISPLAY, glyph, icon},
};
use chrono::{DateTime, Local, Utc};
use gpui::{Context, Div, FontWeight, Role, div, prelude::*, px};

const PAGE: usize = 12;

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
                l.pick("Google Calendar", "Google Agenda"),
                l.pick(
                    "Agenda reads the next 14 days of your primary calendar, including titles, times, descriptions, guests, and recurring events. Sonafolio can use those details to prepare a brief on this device.",
                    "Agenda lit les événements des 14 prochains jours de votre agenda principal, avec leurs titres, horaires, descriptions, invités et récurrences. Sonafolio peut utiliser ces détails pour préparer une fiche sur cet appareil.",
                ),
                "calendar-connection",
                &self.agenda.calendar_op,
                &self.agenda.calendar_message,
            )
        } else {
            (
                "Google Drive",
                l.pick(
                    "Back up and restore notebooks in Sonafolio’s private Drive storage.",
                    "Sauvegardez et restaurez vos carnets dans l’espace Drive privé de Sonafolio.",
                ),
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
        let mut actions = div().flex().flex_wrap().items_center().gap_2();
        if let Some(op) = operation {
            actions = actions
                .child(
                    div()
                        .id((id, 0usize))
                        .role(Role::Status)
                        .text_sm()
                        .child(op.label.clone()),
                )
                .child(button(
                    (id, 1usize),
                    l.pick("Cancel", "Annuler").into(),
                    move |r, c| r.cancel_google(scope, c),
                    cx,
                ));
        } else {
            if can_sign_in && (!onboarding || !oauth) {
                let label = if oauth {
                    l.pick("Reconnect", "Reconnecter")
                } else if calendar {
                    l.pick("Connect Google Calendar", "Connecter Google Agenda")
                } else {
                    l.pick("Connect Google Drive", "Connecter Google Drive")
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
            if grant.is_some() && !onboarding {
                actions = actions.child(button(
                    (id, 4usize),
                    l.pick("Disconnect", "Déconnecter").into(),
                    move |r, c| r.disconnect_google(scope, c),
                    cx,
                ));
            }
        }
        if grant.is_some() && !onboarding {
            actions = actions.child(button(
                (id, 3usize),
                if calendar {
                    l.pick("Open agenda", "Ouvrir l’agenda")
                } else {
                    l.pick("Open backups", "Ouvrir les sauvegardes")
                }
                .into(),
                move |r, c| {
                    if calendar {
                        r.show_agenda(c)
                    } else {
                        r.open_drive_backups(c)
                    }
                },
                cx,
            ));
        }
        let mut card = div()
            .w_full()
            .min_w_0()
            .flex()
            .flex_col()
            .gap_3()
            .p_4()
            .rounded_lg()
            .border_1()
            .border_color(p.border)
            .bg(p.surface)
            .child(div().font_weight(FontWeight::SEMIBOLD).child(title))
            .child(div().text_sm().text_color(p.muted).child(description));
        if grant.is_some() {
            card = card.child(div().text_sm().child(
                if calendar && oauth && !self.agenda.cache.calendar_scope_current {
                    l.pick(
                        "Reconnect to update Calendar permissions.",
                        "Reconnectez Google Agenda pour actualiser les autorisations.",
                    )
                } else if oauth {
                    l.pick("Connected on this device", "Connecté sur cet appareil")
                } else {
                    l.pick(
                        "Connected via calendar link",
                        "Connecté via un lien d’agenda",
                    )
                },
            ));
        }
        if !can_sign_in {
            card = card.child(div().text_sm().text_color(p.muted).child(l.pick(
                "Google sign-in requires a configured Sonafolio build.",
                "La connexion Google nécessite une version configurée de Sonafolio.",
            )));
        }
        if calendar {
            card = card.child(button(
                (id, 6usize),
                l.pick("Privacy policy", "Politique de confidentialité")
                    .into(),
                |_, _| {
                    let _ = open::that_detached(super::PRIVACY);
                },
                cx,
            ));
            if !onboarding {
                card = card.child(button(
                    (id, 7usize),
                    l.pick("Google Account connections", "Connexions au compte Google")
                        .into(),
                    |_, _| {
                        let _ = open::that_detached("https://myaccount.google.com/connections");
                    },
                    cx,
                ));
            }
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
                card = card.child(div().text_sm().text_color(p.muted).child(l.pick(
                    "Save briefs you want to keep to a notebook before replacing or disconnecting this calendar.",
                    "Enregistrez les fiches à conserver dans un carnet avant de remplacer ou déconnecter cet agenda.",
                )));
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
                l.pick("Automatic backups", "Sauvegardes automatiques"),
                enabled,
                |r, checked, c| r.onboarding_enable_drive_backups(checked, c),
                cx,
            ));
        }
        if let Some(root) = self.onboarding_drive_backup_library() {
            let disclosure = if enabled && !library_approved {
                l.pick(
                    "Confirm this folder to resume automatic backups.",
                    "Confirmez ce dossier pour reprendre les sauvegardes automatiques.",
                )
                .to_owned()
            } else {
                l.pick(
                    format!("Includes completed notebooks in {} and future changes. Backups contain transcripts, private notes, slides and retained audio.", root.display()),
                    format!("Inclut les carnets terminés dans {} et les modifications ultérieures. Les sauvegardes contiennent les transcriptions, notes privées, diapositives et l’audio conservé.", root.display()),
                )
            };
            content = content.child(div().text_sm().text_color(p.muted).child(disclosure));
            if enabled && !library_approved {
                let label = l.pick(
                    format!("Resume backups for {}", root.display()),
                    format!("Reprendre les sauvegardes pour {}", root.display()),
                );
                content = content
                    .child(div().text_sm().text_color(p.muted).child(l.pick(
                        "Includes transcripts, private notes, slides and retained audio.",
                        "Inclut les transcriptions, notes privées, diapositives et l’audio conservé.",
                    )))
                    .child(button("drive-include-existing", label, Reader::approve_legacy_drive_backup_library, cx));
            }
        } else if !enabled {
            content = content.child(div().text_sm().child(l.pick(
                "Choose a local recording folder to enable automatic backups.",
                "Choisissez un dossier d’enregistrement local pour activer les sauvegardes automatiques.",
            )));
        }
        if enabled && library_approved && self.agenda.drive_op.is_none() {
            content = content.child(button(
                "drive-retry-backups",
                l.pick(
                    "Check for notebook changes",
                    "Vérifier les modifications des carnets",
                )
                .into(),
                Reader::refresh_drive_backup_jobs,
                cx,
            ));
        }
        content
    }

    pub(crate) fn google_connections(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let l = language(cx);
        let mut group = div()
            .flex()
            .flex_col()
            .gap_3()
            .child(self.google_connection_card(Scope::Calendar, false, cx))
            .when(super::DIRECT_DRIVE_AVAILABLE, |group| {
                group.child(self.google_connection_card(Scope::Drive, false, cx))
            })
            .child(button(
                "drive-folder-guide",
                l.pick(
                    "Use a Google Drive folder",
                    "Utiliser un dossier Google Drive",
                )
                .into(),
                |_, _| {
                    let _ = open::that_detached(format!("{}#drive", super::SITE));
                },
                cx,
            ));
        let can_import = self.agenda.drive_op.is_none()
            && self.agenda.calendar_op.is_none()
            && self
                .agenda
                .cache
                .calendar
                .is_none_or(|grant| grant.method == super::Method::Feed);
        if can_import {
            group = group.child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap_2()
                    .child(
                        button(
                            "advanced-google",
                            l.pick("Advanced Google settings", "Paramètres Google avancés")
                                .into(),
                            |r, c| {
                                r.agenda.advanced_google = !r.agenda.advanced_google;
                                c.notify();
                            },
                            cx,
                        )
                        .aria_expanded(self.agenda.advanced_google),
                    )
                    .when(self.agenda.advanced_google, |row| {
                        row.child(button(
                            "google-change-client",
                            l.pick(
                                "Import desktop OAuth client JSON…",
                                "Importer un client OAuth de bureau JSON…",
                            )
                            .into(),
                            |r, c| r.choose_google_client(Scope::Calendar, c),
                            cx,
                        ))
                    }),
            );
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
                        l.pick("Cancel", "Annuler").into(),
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
            return panel.child(
                div().flex().child(button(
                    "agenda-feed",
                    l.pick("Use a calendar link", "Utiliser un lien d’agenda")
                        .into(),
                    |r, c| {
                        r.agenda.feed_form = true;
                        c.notify();
                    },
                    cx,
                )),
            );
        }
        panel
            .child(div().text_sm().text_color(p.muted).child(l.pick(
                "In Google Calendar settings, select your calendar, open Integrate calendar, and copy Secret address in iCal format.",
                "Dans les paramètres Google Agenda, choisissez votre agenda, ouvrez Intégrer l’agenda et copiez l’adresse secrète au format iCal.",
            )))
            .child(div().w_full().min_w_0().child(self.agenda.input.clone()))
            .child(div().flex().flex_wrap().gap_2()
                .child(workspace::primary("agenda-subscribe", l.pick("Connect calendar link", "Connecter le lien d’agenda").into(), Reader::subscribe_calendar, cx))
                .child(button("agenda-hide-feed", l.pick("Cancel", "Annuler").into(), |r, c| {
                    r.agenda.feed_form = false;
                    r.agenda.input.update(c, |f, c| f.set_value("", c));
                    c.notify();
                }, cx)))
    }

    pub(crate) fn today_agenda(&self, cx: &mut Context<Self>) -> Option<gpui::AnyElement> {
        self.agenda.cache.calendar.as_ref()?;
        let now = Utc::now().timestamp();
        let event = self
            .agenda
            .meetings()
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
            .meetings()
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
        let previous_series_count = self.agenda.included_series_count(event);
        if previous_series_count > 0 {
            panel = panel.child(div().text_sm().text_color(p.muted).child(l.pick(
                format!(
                    "{} previous meeting{} in this series will inform preparation.",
                    previous_series_count,
                    if previous_series_count == 1 { "" } else { "s" }
                ),
                format!(
                    "{} réunion{} précédente{} de cette série peuvent aider à préparer.",
                    previous_series_count,
                    if previous_series_count == 1 { "" } else { "s" },
                    if previous_series_count == 1 { "" } else { "s" }
                ),
            )));
        }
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
            && self.local_setup.ready()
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
            panel = panel.child(div().text_sm().child(l.pick(
                "Using this event in a recording saves invitation details and any prepared brief in the notebook.",
                "Si vous utilisez cet événement dans un enregistrement, les détails de l’invitation et sa fiche seront enregistrés dans le carnet.",
            )));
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
