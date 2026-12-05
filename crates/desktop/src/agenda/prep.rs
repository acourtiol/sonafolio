use super::{
    Agenda, Cache, Meeting, Reader, event_instant, event_time, language,
    store::{SavedBrief, changed, invitation_hash, library_key},
};
use crate::{appearance::Language, runtime_setup::AssistantTask};
use chrono::{DateTime, Utc};
use gpui::{AppContext, ClipboardItem, Context};
use sonafolio_assistant::{
    SummaryError,
    meeting_prep::{self, MAX_SOURCES},
};
use sonafolio_notebook::{Notebook, NotebookListing};
use std::cmp::Reverse;

pub(super) fn invitation(event: &Meeting, l: Language) -> String {
    let french = l == Language::French;
    let mut parts = vec![event.title.clone(), event_time(event, french)];
    if !event.attendees.is_empty() {
        parts.push(format!(
            "{} · {}",
            l.pick("Guests", "Invités"),
            event.attendees.join(", ")
        ));
    }
    if !event.description.trim().is_empty() {
        parts.push(event.description.clone());
    }
    parts.join("\n\n")
}

impl Agenda {
    fn prep_sources_for(&self, event: &Meeting) -> Vec<NotebookListing> {
        select_prep_sources(
            event,
            &self.source_list,
            &self.selected_sources,
            Utc::now().timestamp(),
        )
    }
    pub(super) fn included_series_count(&self, event: &Meeting) -> usize {
        let Some(series_id) = &event.series_id else {
            return 0;
        };
        self.prep_sources_for(event)
            .iter()
            .filter(|notebook| notebook.calendar_series_id.as_ref() == Some(series_id))
            .count()
    }
    pub(super) fn sources_for(&self, event: &Meeting) -> Vec<&NotebookListing> {
        let before = event_instant(event, false)
            .unwrap_or(i64::MAX)
            .min(Utc::now().timestamp());
        let mut candidates: Vec<_> = self
            .source_list
            .iter()
            .filter(|n| {
                !n.archived
                    && n.started_at_utc
                        .as_deref()
                        .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
                        .is_none_or(|t| t.timestamp() < before)
            })
            .collect();
        candidates.sort_by_cached_key(|n| {
            (
                Reverse(meeting_prep::relevance(&event.title, &n.title)),
                Reverse(n.started_at_utc.as_deref()),
            )
        });
        candidates
    }
    pub(super) fn brief_for(&self, event: &Meeting) -> Option<&SavedBrief> {
        let root = self.source_root.as_deref()?;
        self.cache
            .briefs
            .get(&event.id)
            .filter(|b| b.library == library_key(root))
    }
}

fn select_prep_sources(
    event: &Meeting,
    source_list: &[NotebookListing],
    selected_sources: &[String],
    now: i64,
) -> Vec<NotebookListing> {
    let before = event_instant(event, false).unwrap_or(now).min(now);
    let mut selected: Vec<_> = source_list
        .iter()
        .filter(|notebook| {
            selected_sources.contains(&notebook.id)
                && !notebook.archived
                && notebook
                    .started_at_utc
                    .as_deref()
                    .and_then(|value| DateTime::parse_from_rfc3339(value).ok())
                    .is_none_or(|started| started.timestamp() < before)
        })
        .collect();
    selected.sort_by_cached_key(|notebook| {
        (
            Reverse(meeting_prep::relevance(&event.title, &notebook.title)),
            Reverse(notebook.started_at_utc.as_deref()),
        )
    });
    let mut sources: Vec<_> = selected.into_iter().take(MAX_SOURCES).cloned().collect();
    if sources.len() < MAX_SOURCES
        && let Some(series_id) = &event.series_id
    {
        let mut same_series: Vec<_> = source_list
            .iter()
            .filter(|notebook| {
                !notebook.archived
                    && notebook.calendar_series_id.as_ref() == Some(series_id)
                    && !sources.iter().any(|source| source.id == notebook.id)
            })
            .filter_map(|notebook| {
                let started =
                    DateTime::parse_from_rfc3339(notebook.started_at_utc.as_deref()?).ok()?;
                (started.timestamp() < before).then_some((Reverse(started), notebook))
            })
            .collect();
        same_series.sort_by_key(|(started, _)| *started);
        let remaining = MAX_SOURCES - sources.len();
        sources.extend(
            same_series
                .into_iter()
                .take(remaining)
                .map(|(_, notebook)| notebook.clone()),
        );
    }
    sources
}

impl Reader {
    pub(super) fn load_agenda_sources(&mut self, cx: &mut Context<Self>) {
        let root = self.local_recordings_path();
        if self.agenda.source_root != root {
            self.agenda.source_list.clear();
            self.agenda.selected_sources.clear();
        }
        self.agenda.source_root = root.clone();
        let Some(root) = root else {
            return;
        };
        cx.spawn(async move |reader, cx| {
            let source = root.clone();
            let result = cx
                .background_spawn(async move { Notebook::discover(&source) })
                .await;
            _ = reader.update(cx, |r, c| {
                if r.agenda.source_root.as_ref() == Some(&root) {
                    match result {
                        Ok(items) => r.agenda.source_list = items,
                        Err(_) => {
                            r.agenda.calendar_message = language(c)
                                .pick(
                                    "Previous notebooks could not be read.",
                                    "Impossible de lire les carnets précédents.",
                                )
                                .into()
                        }
                    }
                    c.notify();
                }
            });
        })
        .detach();
    }

    pub(super) fn prepare_event(&mut self, cx: &mut Context<Self>) {
        let Some(event) = self.agenda.event().cloned() else {
            return;
        };
        let Some(grant) = self.agenda.cache.calendar else {
            return;
        };
        let Some(root) = self.agenda.source_root.clone() else {
            return;
        };
        if self.local_recordings_path().as_ref() != Some(&root) {
            return;
        }
        let Ok(path) = self.agenda.path() else {
            return;
        };
        let l = language(cx);
        if self.agenda.prep_job.is_some() || !self.assistant.enabled {
            return;
        }
        let Some(engine) = self.local_setup.assistant(AssistantTask::Summary) else {
            self.agenda.calendar_message = l
                .pick(
                    "Set up the local assistant to prepare a brief.",
                    "Configurez l’assistant local pour préparer la réunion.",
                )
                .into();
            cx.notify();
            return;
        };
        let sources = self.agenda.prep_sources_for(&event);
        let french = match self.assistant.requested_language() {
            Some("French") => true,
            Some("English") => false,
            _ => l == Language::French,
        };
        let text = invitation(&event, l);
        let fingerprint = invitation_hash(&event);
        let event_id = event.id.clone();
        let session_only = grant.method == super::Method::OAuth;
        let (handle, ticket) = self.assistant_queue.request();
        let job_flag = handle.flag();
        self.agenda.prep_job = Some(handle);
        self.agenda.calendar_message.clear();
        cx.notify();
        cx.spawn(async move |reader, cx| {
            let result = ticket
                .run(
                    &reader,
                    cx,
                    |_| {},
                    move |cancel| {
                        let brief = meeting_prep::generate(
                            meeting_prep::Request {
                                invitation: &text,
                                sources: &sources,
                                french,
                                model: &engine.model,
                                expected_sha256: engine.sha256,
                            },
                            &engine.runtime,
                            cancel.clone(),
                        )?;
                        let saved = SavedBrief {
                            invitation_hash: fingerprint,
                            library: library_key(&root),
                            brief,
                        };
                        if session_only {
                            if cancel.load(std::sync::atomic::Ordering::Acquire)
                                || Cache::load(&path)?.calendar != Some(grant)
                            {
                                return Err(changed().into());
                            }
                            return Ok((None, Some(saved)));
                        }
                        let cache = Cache::update(&path, |cache| {
                            if cancel.load(std::sync::atomic::Ordering::Acquire)
                                || cache.calendar != Some(grant)
                                || !cache.meetings.iter().any(|m| {
                                    m.id == event.id && invitation_hash(m) == saved.invitation_hash
                                })
                            {
                                return Err(changed());
                            }
                            cache.briefs.insert(event.id, saved);
                            Ok(())
                        })?;
                        Ok((Some(cache), None))
                    },
                )
                .await;
            _ = reader.update(cx, |r, c| {
                if !r
                    .agenda
                    .prep_job
                    .as_ref()
                    .is_some_and(|j| j.matches(&job_flag))
                {
                    return;
                }
                r.agenda.prep_job = None;
                match result {
                    Ok((cache, brief)) => {
                        if let Some(cache) = cache {
                            r.agenda.reconcile(cache);
                        }
                        if let Some(brief) = brief
                            && r.agenda.cache.calendar == Some(grant)
                            && r.agenda.meetings().iter().any(|event| {
                                event.id == event_id
                                    && invitation_hash(event) == brief.invitation_hash
                            })
                        {
                            r.agenda.cache.briefs.insert(event_id, brief);
                        }
                    }
                    Err(SummaryError::Cancelled) => {
                        r.agenda.calendar_message = l
                            .pick("Preparation stopped.", "Préparation interrompue.")
                            .into()
                    }
                    Err(e) => {
                        r.agenda.calendar_message = l.pick(
                            format!("Could not prepare this meeting. {e}"),
                            format!("Préparation impossible. {e}"),
                        )
                    }
                }
                c.notify();
            });
        })
        .detach();
    }

    pub(super) fn copy_event_brief(&mut self, cx: &mut Context<Self>) {
        if let Some(brief) = self.agenda.event().and_then(|m| self.agenda.brief_for(m)) {
            let mut text = brief.brief.text.clone();
            for (index, source) in brief.brief.sources.iter().enumerate() {
                text.push_str(&format!("\n[M{}] {}", index + 1, source.title));
            }
            cx.write_to_clipboard(ClipboardItem::new_string(text));
        }
    }

    pub(super) fn record_event(&mut self, cx: &mut Context<Self>) {
        let Some(event) = self.agenda.event() else {
            return;
        };
        let id = event.id.clone();
        self.record_calendar_event(&id, false, cx);
    }

    pub(crate) fn quick_record_event(&mut self, id: &str, cx: &mut Context<Self>) {
        if !self
            .agenda
            .due_event(Utc::now().timestamp())
            .is_some_and(|event| event.id == id)
        {
            self.status = language(cx)
                .pick(
                    "This event is no longer the next meeting. Choose it in Agenda.",
                    "Cet événement n’est plus la prochaine réunion. Choisissez-le dans Agenda.",
                )
                .into();
            cx.notify();
            return;
        }
        self.record_calendar_event(id, true, cx);
    }

    fn record_calendar_event(&mut self, id: &str, quick: bool, cx: &mut Context<Self>) {
        let Some(event) = self.agenda.meetings().iter().find(|event| event.id == id) else {
            return;
        };
        let l = language(cx);
        let mut notes = invitation(event, l);
        if let Some(brief) = self
            .agenda
            .brief_for(event)
            .filter(|b| b.invitation_hash == invitation_hash(event))
        {
            notes.push_str(&format!(
                "\n\n{}\n{}",
                l.pick("Preparation brief", "Fiche de préparation"),
                brief.brief.text
            ));
            for (i, s) in brief.brief.sources.iter().enumerate() {
                notes.push_str(&format!("\n[M{}] {}", i + 1, s.title));
            }
        }
        let title = event.title.clone();
        let series_id = event.series_id.clone();
        if self.open_calendar_recording(&title, &notes, series_id.as_deref(), cx) && quick {
            self.start_prepared_quick_recording(cx);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn notebook(id: &str, series: Option<&str>, started: &str) -> NotebookListing {
        NotebookListing {
            id: id.into(),
            calendar_series_id: series.map(str::to_owned),
            path: id.into(),
            title: id.into(),
            started_at_utc: Some(started.into()),
            utc_offset_minutes: None,
            duration_ms: 60_000,
            app: "test".into(),
            imported_format: None,
            system_audio: false,
            matter_ids: Vec::new(),
            tags: Vec::new(),
            unassigned_speakers: 0,
            archived: false,
            recovered: false,
            edited: false,
            diarised: false,
        }
    }

    #[test]
    fn next_series_event_uses_the_previous_occurrence_from_the_same_library() {
        let series = "ab".repeat(32);
        let current = Meeting {
            id: "event-two".into(),
            title: "Project follow-up".into(),
            start: "2026-12-10T10:00:00Z".into(),
            series_id: Some(series.clone()),
            ..Default::default()
        };
        let library = vec![
            notebook("event-one-notebook", Some(&series), "2026-12-03T10:00:00Z"),
            notebook(
                "other-series-notebook",
                Some(&"cd".repeat(32)),
                "2026-12-04T10:00:00Z",
            ),
            notebook("future-notebook", Some(&series), "2026-12-11T10:00:00Z"),
        ];

        let now = event_instant(&current, false).unwrap();
        let sources = select_prep_sources(&current, &library, &[], now);
        assert_eq!(
            sources
                .iter()
                .map(|source| source.id.as_str())
                .collect::<Vec<_>>(),
            ["event-one-notebook"]
        );
    }

    #[test]
    fn explicitly_selected_sources_precede_automatic_series_context() {
        let series = "ab".repeat(32);
        let event = Meeting {
            id: "event-two".into(),
            title: "Project follow-up".into(),
            start: "2026-12-10T10:00:00Z".into(),
            series_id: Some(series.clone()),
            ..Default::default()
        };
        let library = vec![
            notebook("manual", None, "2026-12-01T10:00:00Z"),
            notebook("previous-series", Some(&series), "2026-12-03T10:00:00Z"),
        ];
        let now = event_instant(&event, false).unwrap();
        let sources = select_prep_sources(&event, &library, &["manual".into()], now);
        assert_eq!(sources[0].id, "manual");
        assert_eq!(sources[1].id, "previous-series");
    }
}
