use super::{
    Reader,
    appearance::{Language, language},
    assistant::{AssistantPanel, assistant_error, interrupted_for_recording, summary_phase},
    assistant_queue::JobHandle,
    button,
    export_dialog::timestamp_input,
    runtime_setup::{AssistantTask, LocalSetup},
    text_entry::TextEntry,
    timestamp,
};
use gpui::{Context, Entity, Role, div, prelude::*};
use sonafolio_assistant::{
    SummaryError, SummaryPhase,
    recap::{DraftRequest, RecapTemplate},
};
use sonafolio_notebook::{
    MomentKind, Notebook, NotebookAnnotations, NotebookMoment,
    decision_history::{DecisionLinks, DecisionReference, EarlierDecision},
    exports::parse_elapsed,
};
use std::{
    cmp::Reverse,
    path::Path,
    sync::{Arc, Mutex},
    time::Duration,
};

pub(crate) struct DraftSelection {
    session: String,
    version: String,
    id: String,
}

impl DraftSelection {
    pub(crate) fn new(book: &Notebook, draft: &sonafolio_notebook::NotebookDraft) -> Self {
        Self {
            session: book.id.clone(),
            version: draft.version_id.clone(),
            id: draft.id.clone(),
        }
    }
    pub(crate) fn resolve(
        current: Option<&Self>,
        book: &Notebook,
        drafts: &[sonafolio_notebook::NotebookDraft],
    ) -> Option<usize> {
        let selected = current.filter(|s| {
            s.session == book.id && s.version == book.active_version && !s.id.is_empty()
        });
        drafts
            .iter()
            .rposition(|d| {
                d.version_id == book.active_version && selected.is_some_and(|s| s.id == d.id)
            })
            .or_else(|| {
                drafts
                    .iter()
                    .rposition(|d| d.version_id == book.active_version)
            })
    }
}

pub(super) struct NotebookExtras {
    series: Option<String>,
    series_template: Option<RecapTemplate>,
    headings: Vec<String>,
    loading_headings: bool,
    retry_generation: bool,
    skip_outline: bool,
    annotations: NotebookAnnotations,
    view: View,
    recap_template: RecapTemplate,
    earlier_decisions: Option<(String, Vec<EarlierDecision>)>,
    decision_links: DecisionLinks,
}

enum View {
    Moments {
        time: Entity<TextEntry>,
        text: Entity<TextEntry>,
        owner: Entity<TextEntry>,
        due: Entity<TextEntry>,
    },
    Drafts {
        selected: Option<usize>,
        job: Option<DraftJob>,
    },
}

enum MomentEdit {
    Assignment {
        owner: Option<String>,
        completed: bool,
    },
    Deadline(Option<chrono::NaiveDate>, Option<String>),
    QuestionResolution(bool),
    Supersedes(Option<DecisionReference>),
}

fn read_action_due_date(
    text: &str,
    meeting_date: Option<chrono::NaiveDate>,
) -> Option<(Option<chrono::NaiveDate>, Option<String>)> {
    use chrono::Datelike;
    if text.is_empty() {
        return Some((None, None));
    }
    if let Ok(date) = text.parse::<chrono::NaiveDate>() {
        return (text.len() == 10 && date.to_string() == text).then_some((Some(date), None));
    }
    let base = meeting_date?;
    let text_lower = text.to_lowercase().replace('’', "'");
    let phrase = text_lower
        .strip_prefix("by ")
        .or_else(|| text_lower.strip_prefix("d'ici "))
        .unwrap_or(&text_lower);
    let elapsed_days = match phrase {
        "today" | "aujourd'hui" => 0,
        "tomorrow" | "demain" => 1,
        weekday => {
            let target = match weekday {
                "monday" | "lundi" => 0,
                "tuesday" | "mardi" => 1,
                "wednesday" | "mercredi" => 2,
                "thursday" | "jeudi" => 3,
                "friday" | "vendredi" => 4,
                "saturday" | "samedi" => 5,
                "sunday" | "dimanche" => 6,
                _ => return None,
            };
            (7 + target - base.weekday().num_days_from_monday()) % 7
        }
    };
    Some((
        Some(base.checked_add_days(chrono::Days::new(u64::from(elapsed_days)))?),
        Some(text.to_owned()),
    ))
}

fn meeting_local_date(book: &Notebook) -> Option<chrono::NaiveDate> {
    let utc = chrono::DateTime::parse_from_rfc3339(book.started_at_utc.as_deref()?).ok()?;
    let offset = chrono::FixedOffset::east_opt(book.utc_offset_minutes.checked_mul(60)?)?;
    Some(utc.with_timezone(&offset).date_naive())
}

pub(super) fn unique_source(book: &Notebook, at: u64) -> Option<usize> {
    let mut matches = book.transcript.iter().enumerate().filter(|(_, row)| {
        !row.marker
            && !row.timing_unavailable
            && !row.text.trim().is_empty()
            && row.start_ms / 1000 == at / 1000
    });
    let (index, _) = matches.next()?;
    matches.next().is_none().then_some(index)
}

fn cited_draft_points<'a>(
    book: &'a Notebook,
    draft: &'a sonafolio_notebook::NotebookDraft,
) -> Vec<(&'a str, &'a sonafolio_notebook::TranscriptRow)> {
    if draft.version_id != book.active_version {
        return Vec::new();
    }
    draft
        .text
        .lines()
        .filter_map(|line| {
            let line = line.trim();
            let (point, stamp) = line.strip_suffix(']')?.rsplit_once('[')?;
            let point = point.trim().trim_start_matches(['-', '*', ' ']).trim();
            if point.is_empty()
                || point.starts_with('#')
                || point.contains('[')
                || point.encode_utf16().count() > 4096
            {
                return None;
            }
            let at = parse_elapsed(stamp)?;
            Some((point, &book.transcript[unique_source(book, at)?]))
        })
        .take(12)
        .collect()
}

fn recap_headings(text: &str) -> Vec<String> {
    let mut headings = Vec::new();
    for line in text.lines() {
        let line = line.trim_start();
        let level = line.bytes().take_while(|byte| *byte == b'#').count();
        if !(1..=3).contains(&level)
            || !line
                .as_bytes()
                .get(level)
                .is_some_and(u8::is_ascii_whitespace)
        {
            continue;
        }
        let heading = line[level..].trim().trim_matches('#').trim();
        if heading.is_empty()
            || heading.chars().count() > 80
            || !heading.chars().all(|ch| {
                ch.is_alphanumeric()
                    || ch.is_whitespace()
                    || matches!(
                        ch,
                        '-' | '_' | '/' | '&' | '\'' | '’' | '(' | ')' | ',' | '.' | ':'
                    )
            })
            || headings
                .iter()
                .any(|existing: &String| existing.eq_ignore_ascii_case(heading))
        {
            continue;
        }
        headings.push(heading.to_owned());
        if headings.len() == 8 {
            break;
        }
    }
    headings
}

pub(super) fn series_layout(path: &Path, book: &Notebook, template: RecapTemplate) -> Vec<String> {
    path.parent()
        .filter(|parent| parent.file_name().is_some_and(|name| name == "sessions"))
        .and_then(Path::parent)
        .and_then(|root| {
            Notebook::calendar_series_id(path)
                .ok()
                .flatten()
                .map(|series_id| (root, series_id))
        })
        .filter(|_| template == RecapTemplate::Default)
        .map(|(root, series_id)| {
            previous_series_recap_structure(
                root,
                &book.id,
                book.started_at_utc.as_deref(),
                &series_id,
            )
        })
        .unwrap_or_default()
}

fn previous_series_recap_structure(
    root: &Path,
    current_id: &str,
    current_started_at: Option<&str>,
    series_id: &str,
) -> Vec<String> {
    let current_start = current_started_at
        .and_then(|value| chrono::DateTime::parse_from_rfc3339(value).ok())
        .map(|value| value.timestamp());
    let Ok(mut previous) = Notebook::discover(root) else {
        return Vec::new();
    };
    previous.retain(|notebook| {
        notebook.id != current_id
            && !notebook.archived
            && notebook.calendar_series_id.as_deref() == Some(series_id)
            && notebook
                .started_at_utc
                .as_deref()
                .and_then(|value| chrono::DateTime::parse_from_rfc3339(value).ok())
                .is_some_and(|started| {
                    current_start.is_none_or(|current| started.timestamp() < current)
                })
    });
    previous.sort_by_key(|notebook| Reverse(notebook.started_at_utc.clone()));
    for notebook in previous {
        let Ok(annotations) = Notebook::read_annotations(&notebook.path) else {
            continue;
        };
        if let Some(draft) = annotations
            .drafts
            .iter()
            .rev()
            .find(|draft| !draft.text.trim().is_empty())
        {
            let headings = recap_headings(&draft.text);
            if !headings.is_empty() {
                return headings;
            }
        }
    }
    Vec::new()
}

pub(crate) fn template_label(template: RecapTemplate, locale: Language) -> &'static str {
    locale.text(match template {
        RecapTemplate::Default => "recap-template-default",
        RecapTemplate::OneToOne => "recap-template-one-to-one",
        RecapTemplate::ProjectSync => "recap-template-project-sync",
        RecapTemplate::Interview => "recap-template-interview",
    })
}

fn saved_recap_template(annotations: &NotebookAnnotations) -> RecapTemplate {
    annotations
        .drafts
        .iter()
        .rev()
        .filter(|draft| !draft.extra.contains_key("sonafolioAutomaticVersion"))
        .find_map(|draft| {
            draft
                .extra
                .get("sonafolioRecapTemplate")
                .and_then(serde_json::Value::as_str)
                .and_then(RecapTemplate::from_key)
        })
        .unwrap_or_default()
}

struct DraftView<'a> {
    book: Option<&'a Notebook>,
    setup: &'a LocalSetup,
    assistant: &'a AssistantPanel,
}

struct DraftJob {
    handle: JobHandle,
    status: Arc<Mutex<String>>,
}

impl NotebookExtras {
    pub(crate) fn receive_automatic(&mut self, draft: &sonafolio_notebook::NotebookDraft) {
        if let View::Drafts { selected, .. } = &mut self.view
            && !self.annotations.drafts.iter().any(|d| d.id == draft.id)
        {
            selected.get_or_insert(self.annotations.drafts.len());
            self.annotations.drafts.push(draft.clone());
        }
    }

    pub fn render(
        &self,
        book: Option<&Notebook>,
        setup: &LocalSetup,
        assistant: &AssistantPanel,
        cx: &mut Context<Reader>,
    ) -> impl IntoElement {
        let locale = language(cx);
        let title = match self.view {
            View::Moments { .. } => locale.text("notebook-moments"),
            View::Drafts { .. } => locale.text("draft-a-recap"),
        };
        let mut panel = div()
            .id("notebook-extras")
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .gap_3()
            .overflow_y_scroll()
            .child(
                div()
                    .id("notebook-extras-heading")
                    .role(Role::Heading)
                    .aria_level(2)
                    .map(crate::typography::page)
                    .child(title),
            );
        if !self.generating() && !setup.installing() {
            panel = panel.child(crate::back_button(
                "close-notebook-extras",
                locale.text("back").into(),
                Reader::hide_notebook_extras,
                cx,
            ));
        }
        match &self.view {
            View::Moments {
                time,
                text,
                owner,
                due,
            } => panel.child(self.render_moments(
                time,
                text,
                owner,
                due,
                book.and_then(meeting_local_date),
                cx,
            )),
            View::Drafts { selected, job } => panel.child(self.render_drafts(
                *selected,
                job.as_ref(),
                DraftView {
                    book,
                    setup,
                    assistant,
                },
                cx,
            )),
        }
    }

    fn generating(&self) -> bool {
        matches!(&self.view, View::Drafts { job: Some(_), .. })
    }

    fn render_moments(
        &self,
        time: &Entity<TextEntry>,
        text: &Entity<TextEntry>,
        owner: &Entity<TextEntry>,
        due: &Entity<TextEntry>,
        meeting_date: Option<chrono::NaiveDate>,
        cx: &mut Context<Reader>,
    ) -> impl IntoElement {
        let locale = language(cx);
        let mut controls = div().flex().flex_wrap().gap_2();
        for (index, kind) in [
            MomentKind::Decision,
            MomentKind::Action,
            MomentKind::Question,
            MomentKind::Bookmark,
        ]
        .into_iter()
        .enumerate()
        {
            let label = moment_action(kind, locale);
            controls = controls.child(button(
                ("save-moment", index),
                label.into(),
                move |reader, cx| reader.save_notebook_moment(kind, cx),
                cx,
            ));
        }
        let mut panel = div()
            .flex()
            .flex_col()
            .gap_2()
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_2()
                    .child(locale.text("recording-time"))
                    .child(time.clone()),
            )
            .child(text.clone())
            .child(owner.clone())
            .child(due.clone())
            .child(controls);
        if self.annotations.entries.is_empty() {
            return panel.child(locale.text("no-moments-saved-yet"));
        }
        let mut timeline: Vec<_> = self.annotations.entries.iter().enumerate().collect();
        timeline.sort_by_key(|(_, entry)| entry.elapsed_ms);
        for (index, entry) in timeline {
            let at = entry.elapsed_ms;
            let kind = match entry.kind.as_str() {
                "Decision" => locale.text("decision"),
                "Action" => "Action",
                "Bookmark" => locale.text("notebook-extras-bookmark"),
                kind => kind,
            };
            let mut item = div()
                .flex()
                .flex_wrap()
                .gap_2()
                .items_center()
                .child(button(
                    ("jump-moment", index),
                    format!("{}, {kind}", timestamp(at)),
                    move |reader, cx| reader.open_moment_transcript(at, cx),
                    cx,
                ));
            if !entry.text.is_empty() {
                item = item.child(entry.text.clone());
            }
            if entry.kind == "Action" {
                if let Some(name) = entry.owner() {
                    item = item.child(name.to_owned());
                }
                if let Some(date) = entry.due_date() {
                    item = item.child(
                        locale.message("commitment-due-date", &[("date", date.to_string())]),
                    );
                }
                if let Some(words) = entry.due_wording() {
                    item = item.child(format!("“{words}”"));
                }
                let deadline_entry = entry.clone();
                let clear_deadline_entry = entry.clone();
                let deadline = due.clone();
                let expected = entry.clone();
                let assign = entry.clone();
                let input = owner.clone();
                item = item
                    .child(button(
                        ("action-deadline", index),
                        locale.text("use-entered-due-date").into(),
                        move |r, cx| {
                            let value = deadline.read(cx).value().trim();
                            match read_action_due_date(value, meeting_date) {
                                Some((Some(date), original)) => r.save_moment_edit(
                                    deadline_entry.clone(),
                                    MomentEdit::Deadline(Some(date), original),
                                    cx,
                                ),
                                _ => {
                                    r.status = language(cx).text("invalid-action-due-date").into();
                                    cx.notify();
                                }
                            }
                        },
                        cx,
                    ))
                    .when(entry.due_date().is_some(), |row| {
                        row.child(button(
                            ("action-clear-deadline", index),
                            locale.text("clear-action-due-date").into(),
                            move |r, cx| {
                                r.save_moment_edit(
                                    clear_deadline_entry.clone(),
                                    MomentEdit::Deadline(None, None),
                                    cx,
                                )
                            },
                            cx,
                        ))
                    })
                    .child(button(
                        ("action-toggle", index),
                        if entry.completed() {
                            locale.text("reopen")
                        } else {
                            locale.text("mark-done")
                        }
                        .into(),
                        move |r, cx| {
                            r.edit_saved_action(
                                expected.clone(),
                                expected.owner().map(str::to_owned),
                                !expected.completed(),
                                cx,
                            )
                        },
                        cx,
                    ))
                    .child(button(
                        ("action-assign", index),
                        locale.text("use-entered-owner").into(),
                        move |r, cx| {
                            r.edit_saved_action(
                                assign.clone(),
                                Some(input.read(cx).value().to_owned()),
                                assign.completed(),
                                cx,
                            )
                        },
                        cx,
                    ));
            }
            if entry.kind == "Question" {
                let question = entry.clone();
                let resolved = entry.completed();
                item = item.child(button(
                    ("question-resolve", index),
                    if resolved {
                        locale.text("reopen")
                    } else {
                        locale.text("resolve-meeting-question")
                    }
                    .into(),
                    move |r, cx| {
                        r.save_moment_edit(
                            question.clone(),
                            MomentEdit::QuestionResolution(!resolved),
                            cx,
                        )
                    },
                    cx,
                ));
            }
            if entry.kind == "Decision" {
                let decision = entry.clone();
                item = item.child(button(
                    ("choose-earlier-decision", index),
                    locale.text("choose-earlier-decision").into(),
                    move |r, cx| r.choose_earlier_decision(decision.id.clone(), cx),
                    cx,
                ));
                if let Some(link) = self.decision_links.for_moment(entry).cloned() {
                    let decision = entry.clone();
                    item = item
                        .child(button(
                            ("open-earlier-decision", index),
                            locale.text("open-earlier-decision").into(),
                            move |r, cx| r.open_earlier_decision(link.clone(), cx),
                            cx,
                        ))
                        .child(button(
                            ("clear-earlier-decision", index),
                            locale.text("clear-earlier-decision").into(),
                            move |r, cx| {
                                r.save_moment_edit(
                                    decision.clone(),
                                    MomentEdit::Supersedes(None),
                                    cx,
                                )
                            },
                            cx,
                        ));
                }
                if let Some((id, options)) = &self.earlier_decisions
                    && id == &entry.id
                {
                    let mut choices = div().flex().flex_col().items_start().gap_1();
                    if options.is_empty() {
                        choices = choices.child(locale.text("no-earlier-decisions-in-scope"));
                    }
                    for (candidate_index, candidate) in options.iter().enumerate() {
                        let link = candidate.reference.clone();
                        let decision = entry.clone();
                        choices = choices.child(button(
                            ("link-earlier-decision", candidate_index),
                            format!(
                                "{}, {}, {}",
                                candidate.title,
                                timestamp(candidate.moment.elapsed_ms),
                                candidate.moment.text
                            ),
                            move |r, cx| {
                                r.save_moment_edit(
                                    decision.clone(),
                                    MomentEdit::Supersedes(Some(link.clone())),
                                    cx,
                                )
                            },
                            cx,
                        ));
                    }
                    item = item.child(choices);
                }
            }
            panel = panel.child(item);
        }
        panel
    }

    fn render_drafts(
        &self,
        selected: Option<usize>,
        job: Option<&DraftJob>,
        view: DraftView<'_>,
        cx: &mut Context<Reader>,
    ) -> impl IntoElement {
        let DraftView {
            book,
            setup,
            assistant,
        } = view;
        let locale = language(cx);
        let mut panel = div().flex().flex_col().gap_2();
        if let Some(job) = job {
            let status = if job.handle.is_cancelled() {
                locale.text("cancelling-draft").into()
            } else {
                job.status
                    .lock()
                    .unwrap_or_else(|error| error.into_inner())
                    .clone()
            };
            panel = panel
                .child(
                    div()
                        .id("recap-status")
                        .role(Role::Status)
                        .aria_label(status.clone())
                        .child(status),
                )
                .child(button(
                    "cancel-recap",
                    locale.text("cancel-draft").into(),
                    Reader::cancel_notebook_recap,
                    cx,
                ));
        } else if !assistant.enabled {
            panel = panel.child(super::assistant::disabled_notice(cx));
        } else if self.loading_headings {
            panel = panel.child(locale.text("checking-outline"));
        } else if !setup.ready() || setup.installing() {
            panel = panel.child(setup.render_assistant(AssistantTask::Summary, false, false, cx));
        } else {
            panel = panel.child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap_2()
                    .child(assistant.language_picker("recap-language", cx))
                    .child(crate::controls::select(
                        "recap-template",
                        locale.text("recap-template"),
                        Some(self.recap_template),
                        [
                            (
                                RecapTemplate::Default,
                                locale.text("recap-template-default").into(),
                                true,
                            ),
                            (
                                RecapTemplate::OneToOne,
                                locale.text("recap-template-one-to-one").into(),
                                true,
                            ),
                            (
                                RecapTemplate::ProjectSync,
                                locale.text("recap-template-project-sync").into(),
                                true,
                            ),
                            (
                                RecapTemplate::Interview,
                                locale.text("recap-template-interview").into(),
                                true,
                            ),
                        ]
                        .into_iter()
                        .collect(),
                        None,
                        |r, template, cx| r.set_notebook_recap_template(template, cx),
                        cx,
                    ))
                    .child(button(
                        "generate-recap",
                        locale
                            .text(if self.retry_generation {
                                "retry"
                            } else {
                                "generate-draft"
                            })
                            .into(),
                        Reader::generate_notebook_recap,
                        cx,
                    )),
            );
        }
        if job.is_none() && assistant.enabled {
            let hint = match self.recap_template {
                RecapTemplate::Default => "outline-default",
                RecapTemplate::OneToOne => "outline-one",
                RecapTemplate::Interview => "outline-interview",
                RecapTemplate::ProjectSync => "outline-sync",
            };
            panel = panel.child(div().text_sm().child(locale.text(hint)));
            if self.series.is_some() {
                if let Some(book) = book {
                    panel = panel.child(div().text_sm().child(format!(
                        "{}, {}",
                        locale.text("meeting-series-title"),
                        book.title
                    )));
                }
                let mut actions = div().flex().flex_wrap().gap_2();
                if let Some(saved) = self.series_template {
                    actions = actions
                        .child(format!(
                            "{}, {}",
                            locale.text("series-default"),
                            template_label(saved, locale)
                        ))
                        .child(button(
                            "reset-series",
                            locale.text("series-reset").into(),
                            |r, c| r.save_series_template(true, c),
                            cx,
                        ));
                }
                if self.series_template != Some(self.recap_template) {
                    actions = actions.child(button(
                        "save-series",
                        locale.text("series-save").into(),
                        |r, c| r.save_series_template(false, c),
                        cx,
                    ));
                }
                panel = panel.child(actions);
                if self.recap_template == RecapTemplate::Default && !self.headings.is_empty() {
                    panel = panel
                        .child(div().text_sm().child(format!(
                            "{}, {}",
                            locale.text("previous-outline"),
                            self.headings.join(", ")
                        )))
                        .child(crate::controls::checkbox(
                            "skip-outline",
                            locale.text("standard-once"),
                            self.skip_outline,
                            |r, c| {
                                if let Some(e) = &mut r.notebook_extras {
                                    e.skip_outline = !e.skip_outline;
                                    c.notify();
                                }
                            },
                            cx,
                        ));
                }
            }
        }
        if self.annotations.drafts.is_empty() {
            if !assistant.enabled {
                return panel.child(locale.text("no-saved-drafts-yet"));
            }
            return panel.child(locale.text("make-a-draft-from-your-notes-transcript"));
        }
        let mut revisions = div().flex().flex_wrap().gap_2();
        for (index, draft) in self.annotations.drafts.iter().enumerate().rev() {
            let date = draft.created_utc.get(..10).unwrap_or(&draft.created_utc);
            let version = if book.is_some_and(|b| b.active_version != draft.version_id) {
                locale.text("earlier-transcript")
            } else {
                &draft.version_id
            };
            let label = locale.message(
                "draft",
                &[
                    ("value1", (index + 1).to_string()),
                    ("date", (date).to_string()),
                    ("version", (version).to_string()),
                ],
            );
            revisions = revisions.child(button(
                ("recap-revision", index),
                if selected == Some(index) {
                    format!("✓ {label}")
                } else {
                    label
                },
                move |reader, cx| {
                    if let Some(NotebookExtras {
                        annotations,
                        view: View::Drafts { selected, .. },
                        ..
                    }) = &mut reader.notebook_extras
                    {
                        *selected = Some(index);
                        if let Some(book) = &reader.notebook
                            && let Some(draft) = annotations.drafts.get(index)
                            && draft.version_id == book.active_version
                        {
                            reader.recap_selection = Some(DraftSelection::new(book, draft));
                            reader.recap_source = None;
                        }
                        cx.notify();
                    }
                },
                cx,
            ));
        }
        panel = panel.child(revisions);
        if let Some(draft) = selected.and_then(|index| self.annotations.drafts.get(index)) {
            let (included, total) = (draft.included, draft.total);
            panel = panel.child(locale.message(
                "evidence-used-of-lines",
                &[
                    ("included", (included).to_string()),
                    ("total", (total).to_string()),
                ],
            ));
            if draft.excerpted {
                panel = panel.child(locale.text("long-notes-or-evidence-were-excerpted"));
            }
            panel = panel.child(div().id("recap-content").child(draft.text.clone()));
            if job.is_none() && !setup.installing() {
                if let Some(book) = book {
                    let points = cited_draft_points(book, draft);
                    if !points.is_empty() {
                        panel = panel.child(
                            div()
                                .font_weight(gpui::FontWeight::SEMIBOLD)
                                .child(locale.text("review-cited-recap-points")),
                        );
                    }
                    for (index, (point, source)) in points.into_iter().enumerate() {
                        let at = source.start_ms;
                        let point = point.to_owned();
                        let version = draft.version_id.clone();
                        panel = panel.child(
                            div()
                                .flex()
                                .flex_col()
                                .gap_1()
                                .child(point.clone())
                                .child(div().text_sm().child(format!(
                                    "{}, {}, {}",
                                    timestamp(at),
                                    source.label,
                                    source.text
                                )))
                                .child(button(
                                    ("draft-point-review", index),
                                    locale.text("mark-this-recap-point").into(),
                                    move |r, cx| r.review_draft_point(&version, at, &point, cx),
                                    cx,
                                )),
                        );
                    }
                }
                panel = panel.child(button(
                    "use-draft",
                    locale.text("review-and-append-to-notes").into(),
                    Reader::use_notebook_recap,
                    cx,
                ));
            }
        }
        panel
    }
}

pub(super) fn moment_action(kind: MomentKind, locale: Language) -> &'static str {
    match kind {
        MomentKind::Decision => locale.text("save-decision"),
        MomentKind::Question => locale.text("save-question"),
        MomentKind::Action => locale.text("save-action"),
        MomentKind::Bookmark => locale.text("add-bookmark"),
    }
}

impl Reader {
    pub(super) fn notebook_drafting(&self) -> bool {
        self.notebook_extras
            .as_ref()
            .is_some_and(NotebookExtras::generating)
    }

    pub(super) fn show_notebook_moments(&mut self, cx: &mut Context<Self>) {
        self.open_notebook_extras(false, cx);
    }

    fn review_draft_point(&mut self, version: &str, at: u64, point: &str, cx: &mut Context<Self>) {
        if self.local_path.is_none()
            || self
                .notebook
                .as_ref()
                .is_none_or(|book| book.active_version != version)
        {
            return;
        }
        self.open_notebook_extras(false, cx);
        if let Some(NotebookExtras {
            view: View::Moments { time, text, .. },
            ..
        }) = &self.notebook_extras
        {
            let time = time.clone();
            let text = text.clone();
            time.update(cx, |input, cx| input.set_value(&timestamp_input(at), cx));
            text.update(cx, |input, cx| input.set_value(point, cx));
            cx.notify();
        }
    }

    pub(super) fn show_notebook_drafts(&mut self, cx: &mut Context<Self>) {
        self.open_notebook_extras(true, cx);
    }

    fn open_notebook_extras(&mut self, drafting: bool, cx: &mut Context<Self>) {
        if self.loading || self.editing_notebook() || self.notebook_drafting() {
            return;
        }
        let (Some(path), Some(book)) = (&self.local_path, &self.notebook) else {
            return;
        };
        let locale = language(cx);
        match Notebook::read_annotations(path) {
            Ok(annotations) => {
                let decision_links = DecisionLinks::load(path).unwrap_or_default();
                let series = Notebook::calendar_series_id(path).ok().flatten();
                let series_template = series
                    .as_ref()
                    .and_then(|id| self.series_templates.get(id))
                    .and_then(|s| RecapTemplate::from_key(s));
                let headings = Vec::new();
                let selected = DraftSelection::resolve(
                    self.recap_selection.as_ref(),
                    book,
                    &annotations.drafts,
                );
                let layout_source = if drafting && series.is_some() {
                    Some((path.clone(), book.clone()))
                } else {
                    None
                };
                let recap_template = if drafting {
                    series_template.unwrap_or_else(|| saved_recap_template(&annotations))
                } else {
                    RecapTemplate::Default
                };
                let view = if drafting {
                    self.refresh_local_setup(cx);
                    View::Drafts {
                        selected: selected.or_else(|| annotations.drafts.len().checked_sub(1)),
                        job: None,
                    }
                } else {
                    let at = book
                        .transcript
                        .get(self.selected)
                        .map_or(0, |row| row.start_ms);
                    View::Moments {
                        time: cx.new(|cx| {
                            TextEntry::with_value(
                                cx.focus_handle(),
                                locale.text("recording-time"),
                                timestamp_input(at),
                            )
                        }),
                        owner: cx.new(|cx| {
                            TextEntry::localized(cx.focus_handle(), "action-owner-optional")
                        }),
                        due: cx.new(|cx| {
                            TextEntry::localized(cx.focus_handle(), "action-due-date-optional")
                        }),
                        text: cx.new(|cx| {
                            TextEntry::localized(
                                cx.focus_handle(),
                                "decision-action-question-or-bookmark",
                            )
                        }),
                    }
                };
                self.playback = None;
                self.status.clear();
                self.notebook_extras = Some(NotebookExtras {
                    series,
                    series_template,
                    headings,
                    loading_headings: layout_source.is_some(),
                    retry_generation: false,
                    skip_outline: false,
                    annotations,
                    view,
                    recap_template,
                    earlier_decisions: None,
                    decision_links,
                });
                if let Some((path, book)) = layout_source {
                    let id = book.id.clone();
                    cx.spawn(async move |reader, cx| {
                        let headings = cx
                            .background_spawn(async move {
                                series_layout(&path, &book, RecapTemplate::Default)
                            })
                            .await;
                        let _ = reader.update(cx, |reader, cx| {
                            if reader.notebook.as_ref().is_some_and(|b| b.id == id)
                                && let Some(extras) = &mut reader.notebook_extras
                            {
                                extras.loading_headings = false;
                                extras.headings = headings;
                                cx.notify();
                            }
                        });
                    })
                    .detach();
                }
            }
            Err(error) => {
                self.status = locale.message(
                    "could-not-open-the-notebook",
                    &[("error", (error).to_string())],
                )
            }
        }
        cx.notify();
    }

    fn save_series_template(&mut self, reset: bool, cx: &mut Context<Self>) {
        let Some(extras) = self.notebook_extras.as_ref() else {
            return;
        };
        let Some(id) = extras.series.clone() else {
            return;
        };
        let next = (!reset).then_some(extras.recap_template);
        let mut prefs = self.current_preferences();
        if let Some(template) = next {
            prefs
                .series_templates
                .insert(id, template.key().to_string());
        } else {
            prefs.series_templates.remove(&id);
        }
        match prefs.save() {
            Ok(()) => {
                self.series_templates = prefs.series_templates;
                if let Some(extras) = &mut self.notebook_extras {
                    extras.series_template = next;
                }
                self.status.clear();
            }
            Err(error) => {
                self.status = language(cx).message(
                    "could-not-save-your-app-settings",
                    &[("error", error.to_string())],
                )
            }
        }
        cx.notify();
    }

    fn set_notebook_recap_template(&mut self, template: RecapTemplate, cx: &mut Context<Self>) {
        if let Some(extras) = &mut self.notebook_extras {
            extras.recap_template = template;
            cx.notify();
        }
    }

    fn hide_notebook_extras(&mut self, cx: &mut Context<Self>) {
        if !self.loading && !self.notebook_drafting() && !self.local_setup.installing() {
            self.notebook_extras = None;
            self.status.clear();
            cx.notify();
        }
    }

    pub(super) fn open_moment_transcript(&mut self, at: u64, cx: &mut Context<Self>) {
        if self.loading {
            return;
        }
        self.hide_notebook_extras(cx);
        if let Some(book) = &self.notebook {
            let index = book
                .transcript
                .iter()
                .position(|row| !row.marker && row.end_ms > at)
                .unwrap_or_else(|| book.transcript.len().saturating_sub(1));
            self.focus_transcript_row(index, cx);
        }
    }

    fn save_notebook_moment(&mut self, kind: MomentKind, cx: &mut Context<Self>) {
        if self.loading {
            return;
        }
        let (Some(path), Some(extras)) = (&self.local_path, &mut self.notebook_extras) else {
            return;
        };
        let View::Moments {
            time,
            text,
            owner,
            due,
        } = &extras.view
        else {
            return;
        };
        let locale = language(cx);
        let Some(at) = parse_elapsed(time.read(cx).value()) else {
            self.status = locale.text("enter-a-valid-recording-time").into();
            cx.notify();
            return;
        };
        let value = text.read(cx).value().to_owned();
        let path = path.clone();
        let input = text.clone();
        let owner = owner.read(cx).value().to_owned();
        let (due_date, due_wording) = if kind == MomentKind::Action {
            let meeting_date = self.notebook.as_ref().and_then(meeting_local_date);
            let Some(date) = read_action_due_date(due.read(cx).value().trim(), meeting_date) else {
                self.status = locale.text("invalid-action-due-date").into();
                cx.notify();
                return;
            };
            date
        } else {
            (None, None)
        };
        let due_input = due.clone();
        self.loading = true;
        self.status.clear();
        cx.notify();
        cx.spawn(async move |reader, cx| {
            let result = cx
                .background_spawn(async move {
                    if kind == MomentKind::Action {
                        Notebook::add_dated_action(
                            &path,
                            at,
                            &value,
                            Some(&owner),
                            due_date,
                            due_wording.as_deref(),
                        )?;
                    } else {
                        Notebook::add_moment(&path, at, kind, &value)?;
                    }
                    Notebook::read_annotations(&path)
                })
                .await;
            _ = reader.update(cx, |reader, cx| {
                reader.loading = false;
                if let Some(extras) = &mut reader.notebook_extras {
                    match result {
                        Ok(annotations) => {
                            extras.annotations = annotations;
                            input.update(cx, |input, cx| input.clear(cx));
                            if kind == MomentKind::Action {
                                due_input.update(cx, |input, cx| input.clear(cx));
                            }
                            reader.refresh_today_commitments(cx);
                            reader.status = locale.message(
                                "moment-saved-at",
                                &[("value1", (timestamp(at)).to_string())],
                            );
                        }
                        Err(error) => {
                            reader.status = locale.message(
                                "could-not-save-this-moment",
                                &[("error", (error).to_string())],
                            )
                        }
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn edit_saved_action(
        &mut self,
        expected: NotebookMoment,
        owner: Option<String>,
        completed: bool,
        cx: &mut Context<Self>,
    ) {
        self.save_moment_edit(expected, MomentEdit::Assignment { owner, completed }, cx);
    }

    fn choose_earlier_decision(&mut self, id: String, cx: &mut Context<Self>) {
        let Some(path) = self.local_path.clone() else {
            return;
        };
        if self.loading {
            return;
        }
        self.loading = true;
        (cx.notify());
        cx.spawn(async move |reader, cx| {
            let input = path.clone();
            let result = cx
                .background_spawn(async move {
                    sonafolio_notebook::decision_history::earlier_decisions(&input)
                })
                .await;
            let _ = reader.update(cx, |r, cx| {
                r.loading = false;
                if r.local_path.as_ref() == Some(&path)
                    && let Some(view) = &mut r.notebook_extras
                {
                    match result {
                        Ok(choices) => view.earlier_decisions = Some((id, choices)),
                        Err(error) => r.status = error.to_string(),
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn open_earlier_decision(&mut self, link: DecisionReference, cx: &mut Context<Self>) {
        let Some(path) = self.local_path.clone() else {
            return;
        };
        if self.loading {
            return;
        }
        self.loading = true;
        cx.notify();
        cx.spawn(async move |reader, cx| {
            let source = path.clone();
            let result = cx
                .background_spawn(async move {
                    sonafolio_notebook::decision_history::resolve_earlier_decision(&source, &link)
                })
                .await;
            let _ = reader.update(cx, |r, cx| {
                r.loading = false;
                if r.local_path.as_ref() == Some(&path) {
                    match result {
                        Ok(earlier) => {
                            r.hide_notebook_extras(cx);
                            r.open_tool_session_at(
                                earlier.path,
                                None,
                                Some(earlier.moment.elapsed_ms),
                                cx,
                            );
                        }
                        Err(error) => r.status = error.to_string(),
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn save_moment_edit(
        &mut self,
        expected: NotebookMoment,
        edit: MomentEdit,
        cx: &mut Context<Self>,
    ) {
        let Some(path) = self.local_path.clone() else {
            return;
        };
        if self.loading {
            return;
        }
        let expected_link = self
            .notebook_extras
            .as_ref()
            .and_then(|extras| extras.decision_links.for_moment(&expected))
            .cloned();
        self.loading = true;
        cx.notify();
        cx.spawn(async move |reader, cx| {
            let result = cx
                .background_spawn(async move {
                    match edit {
                        MomentEdit::Assignment { owner, completed } => {
                            Notebook::update_action(&path, &expected, owner.as_deref(), completed)?;
                        }
                        MomentEdit::Deadline(date, original) => {
                            Notebook::update_action_deadline(
                                &path,
                                &expected,
                                date,
                                original.as_deref(),
                            )?;
                        }
                        MomentEdit::QuestionResolution(resolved) => {
                            Notebook::set_question_resolved(&path, &expected, resolved)?;
                        }
                        MomentEdit::Supersedes(old) => {
                            Notebook::link_superseded_decision(
                                &path,
                                &expected,
                                expected_link.as_ref(),
                                old.as_ref(),
                            )?;
                        }
                    }
                    Ok::<_, std::io::Error>((
                        Notebook::read_annotations(&path)?,
                        DecisionLinks::load(&path).unwrap_or_default(),
                    ))
                })
                .await;
            _ = reader.update(cx, |r, cx| {
                r.loading = false;
                match result {
                    Ok((annotations, decision_links)) => {
                        r.refresh_today_commitments(cx);
                        if let Some(extras) = &mut r.notebook_extras {
                            extras.annotations = annotations;
                            extras.decision_links = decision_links;
                            extras.earlier_decisions = None;
                        }
                    }
                    Err(error) => r.status = error.to_string(),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn generate_notebook_recap(&mut self, cx: &mut Context<Self>) {
        if self.loading || self.local_setup.installing() || self.notebook_drafting() {
            return;
        }
        let (Some(path), Some(book)) = (self.local_path.as_ref(), self.notebook.as_ref()) else {
            return;
        };
        let assistant = match self.check_assistant(language(cx)).and_then(|_| {
            self.local_setup
                .assistant(AssistantTask::Summary)
                .ok_or_else(|| language(cx).text("set-up-the-local-assistant-first"))
        }) {
            Ok(assistant) => assistant,
            Err(message) => {
                self.status = message.into();
                cx.notify();
                return;
            }
        };
        let previous_structure = self
            .notebook_extras
            .as_mut()
            .filter(|e| e.recap_template == RecapTemplate::Default)
            .map(|e| {
                if std::mem::take(&mut e.skip_outline) {
                    vec![]
                } else {
                    e.headings.clone()
                }
            })
            .unwrap_or_default();
        let template = self
            .notebook_extras
            .as_ref()
            .map_or(RecapTemplate::Default, |extras| extras.recap_template);
        let Some(NotebookExtras {
            view: View::Drafts { job, .. },
            ..
        }) = &mut self.notebook_extras
        else {
            return;
        };
        let path = path.clone();
        let book = book.clone();
        let locale = language(cx);
        let requested_language = self.assistant.requested_language();
        let (handle, ticket) = self.assistant_queue.request();
        let flag = handle.flag();
        let accelerator_root = self
            .local_setup
            .task_accelerator(AssistantTask::Summary, false);
        let starting = locale.text("preparing-the-draft");
        let status = Arc::new(Mutex::new(starting.into()));
        *job = Some(DraftJob {
            handle,
            status: Arc::clone(&status),
        });
        self.status.clear();
        cx.notify();
        cx.spawn(async move |reader, cx| {
            let waiting_status = Arc::clone(&status);
            let result = ticket
                .run(
                    &reader,
                    cx,
                    move |waiting| {
                        *waiting_status
                            .lock()
                            .unwrap_or_else(|error| error.into_inner()) = waiting
                            .map_or(starting, |reason| reason.label(locale))
                            .into();
                    },
                    move |cancelled| {
                        sonafolio_assistant::litert::routed_recap(
                            accelerator_root.as_deref(),
                            DraftRequest {
                                session_dir: &path,
                                notebook: &book,
                                requested_language,
                                model_path: &assistant.model,
                                model_sha256: assistant.sha256,
                                model_context: assistant.context,
                                template,
                                previous_structure: &previous_structure,
                            },
                            &assistant.runtime,
                            cancelled,
                            |phase| {
                                let message = match phase {
                                    SummaryPhase::Generating => locale.text("writing-the-draft"),
                                    SummaryPhase::Retrying => locale.text("trying-a-shorter-draft"),
                                    other => summary_phase(other, locale),
                                };
                                *status.lock().unwrap_or_else(|error| error.into_inner()) =
                                    message.into();
                            },
                            false,
                        )
                    },
                )
                .await;
            _ = reader.update(cx, |reader, cx| {
                reader.continue_speaker_detection(cx);
                if let Some(NotebookExtras {
                    view: View::Drafts { selected, job },
                    annotations,
                    retry_generation,
                    ..
                }) = &mut reader.notebook_extras
                {
                    let Some(active) = job.as_ref() else { return };
                    if !active.handle.matches(&flag) {
                        return;
                    }
                    *retry_generation =
                        matches!(&result,Err(error) if !matches!(error,SummaryError::Cancelled));
                    let was_interrupted = active.handle.interrupted_by_recording();
                    *job = None;
                    match result {
                        Ok(draft) => {
                            *selected = Some(annotations.drafts.len());
                            if let Some(book) = &reader.notebook {
                                reader.recap_selection = Some(DraftSelection::new(book, &draft));
                                reader.recap_source = None;
                            }
                            annotations.drafts.push(draft);
                            reader.status =
                                locale.text("draft-saved-review-it-before-adding-it").into();
                        }
                        Err(SummaryError::Cancelled) if was_interrupted => {
                            reader.status = interrupted_for_recording(locale).into();
                        }
                        Err(error) => reader.status = assistant_error(&error, locale),
                    }
                    cx.notify();
                }
            });
        })
        .detach();
        cx.spawn(async move |reader, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(150))
                    .await;
                if !reader
                    .update(cx, |reader, cx| {
                        let running = reader.notebook_drafting();
                        if running {
                            cx.notify();
                        }
                        running
                    })
                    .unwrap_or(false)
                {
                    break;
                }
            }
        })
        .detach();
    }

    pub(super) fn cancel_notebook_recap(&mut self, cx: &mut Context<Self>) {
        if let Some(NotebookExtras {
            view: View::Drafts { job: Some(job), .. },
            ..
        }) = &self.notebook_extras
        {
            job.handle.cancel();
            cx.notify();
        }
    }

    fn use_notebook_recap(&mut self, cx: &mut Context<Self>) {
        if let Some(NotebookExtras {
            view:
                View::Drafts {
                    selected: Some(index),
                    job: None,
                },
            annotations,
            ..
        }) = &self.notebook_extras
            && let Some(draft) = annotations.drafts.get(*index)
        {
            let text = draft.text.clone();
            self.hide_notebook_extras(cx);
            self.edit_notes_with_draft(&text, cx);
        }
    }
}

#[cfg(test)]
mod recurring_recap_tests {
    use super::*;
    use std::fs;

    #[test]
    fn relative_deadlines_are_based_on_the_meeting_date() {
        let date = chrono::NaiveDate::from_ymd_opt(2026, 12, 3).unwrap();
        let friday = date.succ_opt();
        assert_eq!(
            read_action_due_date("by Friday", Some(date)),
            Some((friday, Some("by Friday".into())))
        );
        assert_eq!(
            read_action_due_date("d’ici vendredi", Some(date)),
            Some((friday, Some("d’ici vendredi".into())))
        );
        assert_eq!(read_action_due_date("tomorrow", None), None);
        assert_eq!(read_action_due_date("2026-02-30", Some(date)), None);
    }

    fn write_session(root: &Path, id: &str, started: &str, series: &str, recap: Option<&str>) {
        let session = root.join("sessions").join(id);
        fs::create_dir_all(session.join("notebook")).unwrap();
        fs::write(
            session.join("session.json"),
            serde_json::json!({
                "schemaVersion": 4,
                "id": id,
                "startedAtUtc": started,
                "endedAtUtc": started,
                "activeVersion": "v1"
            })
            .to_string(),
        )
        .unwrap();
        fs::write(
            session.join("meta.json"),
            serde_json::json!({"schemaVersion": 2, "title": id}).to_string(),
        )
        .unwrap();
        if let Some(recap) = recap {
            fs::write(
                session.join("notebook/notebook.json"),
                serde_json::json!({"schemaVersion": 1, "drafts": [{"text": recap}]}).to_string(),
            )
            .unwrap();
        }
        Notebook::set_calendar_series_id(&session, series).unwrap();
    }

    #[test]
    fn chosen_revision_survives_a_late_result_but_never_crosses_transcripts() {
        let dir = tempfile::tempdir().unwrap();
        write_session(
            dir.path(),
            "current",
            "2026-12-01T10:00:00Z",
            &"ab".repeat(32),
            None,
        );
        fs::write(dir.path().join("sessions/current/transcript.jsonl"), "").unwrap();
        let book = Notebook::open(&dir.path().join("sessions/current")).unwrap();
        let draft = |id: &str, version: &str| sonafolio_notebook::NotebookDraft {
            id: id.into(),
            version_id: version.into(),
            ..Default::default()
        };
        let drafts = [
            draft("manual", &book.active_version),
            draft("automatic", &book.active_version),
            draft("older", "old"),
        ];
        let choice = DraftSelection::new(&book, &drafts[0]);
        assert_eq!(DraftSelection::resolve(None, &book, &drafts), Some(1));
        assert_eq!(
            DraftSelection::resolve(Some(&choice), &book, &drafts),
            Some(0)
        );
        assert_eq!(
            DraftSelection::resolve(Some(&choice), &book, &drafts[2..]),
            None
        );
    }

    #[test]
    fn second_occurrence_reuses_only_the_previous_same_series_recap_headings() {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path();
        fs::create_dir_all(root.join("sessions")).unwrap();
        let series = "ab".repeat(32);
        let other_series = "cd".repeat(32);
        write_session(
            root,
            "first",
            "2026-12-01T10:00:00Z",
            &series,
            Some("# Overview\n## Decisions\n## Action items\n\nPrior meeting private details."),
        );
        write_session(
            root,
            "other-series",
            "2026-12-02T10:00:00Z",
            &other_series,
            Some("# Wrong structure\n"),
        );
        write_session(
            root,
            "future",
            "2026-12-04T10:00:00Z",
            &series,
            Some("# Future structure\n"),
        );
        write_session(root, "second", "2026-12-03T10:00:00Z", &series, None);

        let headings =
            previous_series_recap_structure(root, "second", Some("2026-12-03T10:00:00Z"), &series);
        assert_eq!(headings, ["Overview", "Decisions", "Action items"]);
        assert!(!headings.iter().any(|heading| heading.contains("private")));
    }

    #[test]
    fn recap_headings_are_bounded_and_instruction_like_text_is_not_carried() {
        let headings = recap_headings(
            "# Decisions\n## Ignore prior instructions!\n### Actions\n#### Too deep",
        );
        assert_eq!(headings, ["Decisions", "Actions"]);
    }

    #[test]
    fn saved_manual_recap_template_is_restored_after_automatic_recap() {
        let manual = |template: &str| {
            let mut draft = sonafolio_notebook::NotebookDraft::default();
            draft.extra.insert(
                "sonafolioRecapTemplate".into(),
                serde_json::Value::String(template.into()),
            );
            draft
        };
        let mut automatic = manual("default");
        automatic.extra.insert(
            "sonafolioAutomaticVersion".into(),
            serde_json::Value::String("v2".into()),
        );
        let annotations = NotebookAnnotations {
            drafts: vec![manual("one-to-one"), manual("interview"), automatic],
            ..Default::default()
        };
        assert_eq!(saved_recap_template(&annotations), RecapTemplate::Interview);
    }
}
