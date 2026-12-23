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
use sonafolio_notebook::{Notebook, NotebookListing, NotebookMoment};
use std::{cmp::Reverse, collections::BTreeMap};

pub(super) struct SeriesFollowUp {
    pub(super) session_id: String,
    pub(super) started_at: i64,
    pub(super) ended_at: i64,
    pub(super) entries: Vec<NotebookMoment>,
}

fn load_series_follow_up(sources: &[NotebookListing]) -> Vec<SeriesFollowUp> {
    let mut follow_up = Vec::new();
    for source in sources
        .iter()
        .filter(|source| !source.archived && source.calendar_series_id.is_some())
    {
        let Some(started_at) = source
            .started_at_utc
            .as_deref()
            .and_then(|date| DateTime::parse_from_rfc3339(date).ok())
            .map(|date| date.timestamp())
        else {
            continue;
        };
        let Ok(notes) = Notebook::read_annotations(&source.path) else {
            continue;
        };
        let mut ids = BTreeMap::new();
        for entry in &notes.entries {
            *ids.entry(entry.id.as_str()).or_insert(0_u32) += 1;
        }
        let mut entries = notes
            .entries
            .iter()
            .filter(|entry| {
                !entry.text.trim().is_empty()
                    && !entry.id.trim().is_empty()
                    && ids.get(entry.id.as_str()) == Some(&1)
                    && match entry.kind.as_str() {
                        "Question" | "Action" => !entry.completed(),
                        _ => false,
                    }
            })
            .cloned()
            .collect::<Vec<_>>();
        entries.sort_by_key(|entry| (entry.kind != "Action", entry.elapsed_ms));
        if !entries.is_empty() {
            follow_up.push(SeriesFollowUp {
                session_id: source.id.clone(),
                started_at,
                ended_at: started_at.saturating_add(
                    i64::try_from(source.duration_ms.div_ceil(1000)).unwrap_or(i64::MAX),
                ),
                entries,
            });
        }
    }
    follow_up.sort_by_key(|meeting| Reverse(meeting.started_at));
    follow_up
}

pub(super) fn invitation(event: &Meeting, l: Language) -> String {
    let mut parts = vec![event.title.clone(), event_time(event, l)];
    if !event.attendees.is_empty() {
        parts.push(format!(
            "{}, {}",
            l.text("guests"),
            event.attendees.join(", ")
        ));
    }
    if !event.description.trim().is_empty() {
        parts.push(event.description.clone());
    }
    parts.join("\n\n")
}

impl Agenda {
    pub(crate) fn companion_prep(&self, url: Option<&str>, locale: Language) -> Option<String> {
        let event = if let Some(url) = url {
            let identity = sonafolio_browser_bridge::meeting_identity(url)?;
            let now = Utc::now().timestamp();
            let mut candidates = self.meetings().iter().filter(|event| {
                self.hidden_key(event).is_none()
                    && !event.all_day
                    && event_instant(event, false).is_some_and(|start| start <= now + 1800)
                    && event_instant(event, true).is_some_and(|end| end >= now - 900)
                    && super::links(event).any(|link| {
                        sonafolio_browser_bridge::meeting_identity(&link).as_ref()
                            == Some(&identity)
                    })
            });
            let first = candidates.next()?;
            if candidates.next().is_some() {
                return None;
            }
            first
        } else {
            self.event()?
        };
        let mut text = invitation(event, locale);
        if let Some(brief) = self
            .brief_for(event)
            .filter(|brief| brief.invitation_hash == invitation_hash(event))
        {
            text.push_str("\n\n");
            text.push_str(&brief.brief.text);
        }
        let limit = text.floor_char_boundary(text.len().min(24_000));
        text.truncate(limit);
        Some(text)
    }

    fn prep_sources_for(&self, event: &Meeting) -> Vec<NotebookListing> {
        let mut sources = select_prep_sources(
            event,
            &self.source_list,
            &self.selected_sources,
            Utc::now().timestamp(),
        );
        if self.manual_context {
            sources.retain(|n| self.selected_sources.contains(&n.id));
        }
        sources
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
    let mut related = source_list
        .iter()
        .filter(|n| !n.archived && !sources.iter().any(|s| s.id == n.id))
        .filter_map(|n| {
            let date = DateTime::parse_from_rfc3339(n.started_at_utc.as_deref()?).ok()?;
            let score = meeting_prep::relevance(&event.title, &n.title);
            (score > 0 && date.timestamp() < before).then_some((Reverse(score), Reverse(date), n))
        })
        .collect::<Vec<_>>();
    related.sort_by_key(|(score, date, _)| (*score, *date));
    sources.extend(
        related
            .into_iter()
            .take(MAX_SOURCES - sources.len())
            .map(|(_, _, n)| n.clone()),
    );
    sources
}

impl Reader {
    pub(super) fn link_open_notebook_to_series(&mut self, cx: &mut Context<Self>) {
        if self.loading || self.agenda.cache.calendar.is_none() {
            return;
        }
        let Some(series) = self
            .agenda
            .event()
            .and_then(|event| event.series_id.clone())
        else {
            return;
        };
        let Some(path) = self.local_path.clone().filter(|path| {
            self.agenda.source_list.iter().any(|source| {
                &source.path == path && !source.archived && source.calendar_series_id.is_none()
            })
        }) else {
            return;
        };
        self.loading = true;
        cx.notify();
        cx.spawn(async move |reader, cx| {
            let result = cx
                .background_spawn(async move { Notebook::set_calendar_series_id(&path, &series) })
                .await;
            let _ = reader.update(cx, |r, cx| {
                r.loading = false;
                let locale = language(cx);
                r.agenda.calendar_message = match result {
                    Ok(_) => locale.text("notebook-linked-to-series").into(),
                    Err(error) => locale.message(
                        "could-not-link-notebook-to-series",
                        &[("error", error.to_string())],
                    ),
                };
                r.load_agenda_sources(cx);
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn load_agenda_sources(&mut self, cx: &mut Context<Self>) {
        let root = self.local_recordings_path();
        if self.agenda.source_root != root {
            self.agenda.source_list.clear();
            self.agenda.selected_sources.clear();
        }
        self.agenda.series_follow_up.clear();
        self.agenda.source_root = root.clone();
        let Some(root) = root else {
            return;
        };
        cx.spawn(async move |reader, cx| {
            let source = root.clone();
            let result = cx
                .background_spawn(async move {
                    let notebooks = Notebook::discover(&source)?;
                    let follow_up = load_series_follow_up(&notebooks);
                    Ok::<_, std::io::Error>((notebooks, follow_up))
                })
                .await;
            _ = reader.update(cx, |r, c| {
                if r.agenda.source_root.as_ref() == Some(&root) {
                    match result {
                        Ok((items, follow_up)) => {
                            r.agenda.source_list = items;
                            r.agenda.series_follow_up = follow_up;
                        }
                        Err(_) => {
                            r.agenda.calendar_message = language(c)
                                .text("previous-notebooks-could-not-be-read")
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
        let Some(engine) = self.local_setup.full_assistant(AssistantTask::Summary) else {
            self.agenda.calendar_message = l.text("set-up-the-local-assistant-to-prepare").into();
            cx.notify();
            return;
        };
        let mut sources = self.agenda.prep_sources_for(&event);
        let documents = self
            .drive
            .links
            .get(&crate::drive::key(&root, "event", &event.id))
            .into_iter()
            .flatten()
            .filter(|d| !d.text.is_empty())
            .map(|d| (d.id.clone(), d.name.clone(), d.text.clone()))
            .collect::<Vec<_>>();
        let all = self.agenda.source_list.clone();
        let pinned = self.agenda.selected_sources.clone();
        let semantic = self.local_setup.semantic_configuration();
        let use_library = !self.agenda.manual_context;
        let output_language =
            self.assistant
                .requested_language()
                .unwrap_or_else(|| match l.tag() {
                    "zh-Hans" => "Simplified Chinese",
                    "zh-Hant" => "Traditional Chinese",
                    tag => sonafolio_languages::Language::from_code_or_name(
                        tag.split('-').next().unwrap_or(tag),
                    )
                    .map_or("English", |language| language.name),
                });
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
                        let mut matched = BTreeMap::new();
                        if use_library {
                            let now = Utc::now().timestamp();
                            let hits = crate::knowledge::Search {
                                root: &root,
                                before: event_instant(&event, false).unwrap_or(now).min(now),
                                exclude: "",
                                semantic: semantic.as_ref(),
                                cancel: &cancel,
                            }
                            .find(
                                all,
                                &event.title,
                                &event.description,
                                &[],
                            );
                            let mut at = sources
                                .iter()
                                .take_while(|s| pinned.contains(&s.id))
                                .count();
                            for hit in hits.into_iter().take(3) {
                                if !sources.iter().any(|s| s.id == hit.listing.id)
                                    && at < MAX_SOURCES
                                {
                                    matched.insert(hit.listing.id.clone(), hit.text);
                                    sources.insert(at, hit.listing);
                                    sources.truncate(MAX_SOURCES);
                                    at += 1;
                                }
                            }
                        }
                        let brief = meeting_prep::generate_with_documents(
                            meeting_prep::Request {
                                agenda: &event.description,
                                invitation: &text,
                                sources: &sources,
                                output_language,
                                model: &engine.model,
                                expected_sha256: engine.sha256,
                            },
                            &engine.runtime,
                            cancel.clone(),
                            use_library.then_some(root.as_path()),
                            &documents,
                            &matched,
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
                        r.agenda.calendar_message = l.text("preparation-stopped").into()
                    }
                    Err(e) => {
                        r.agenda.calendar_message =
                            l.message("could-not-prepare-this-meeting", &[("e", (e).to_string())])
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
            .meetings()
            .iter()
            .any(|event| event.id == id && self.agenda.eligible(event, Utc::now().timestamp()))
        {
            self.status = language(cx).text("this-event-is-no-longer-the-next").into();
            cx.notify();
            return;
        }
        self.record_calendar_event(id, true, cx);
    }

    fn record_calendar_event(&mut self, id: &str, quick: bool, cx: &mut Context<Self>) {
        let Some(event) = self
            .agenda
            .meetings()
            .iter()
            .find(|event| event.id == id && self.agenda.hidden_key(event).is_none())
        else {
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
                l.text("preparation-brief"),
                brief.brief.text
            ));
            for (i, s) in brief.brief.sources.iter().enumerate() {
                notes.push_str(&format!("\n[M{}] {}", i + 1, s.title));
            }
        }
        let title = event.title.clone();
        let series_id = event.series_id.clone();
        if self.open_calendar_recording(&title, &notes, series_id.as_deref(), cx) {
            self.recording.pending_event = Some(id.to_owned());
            if quick {
                self.start_prepared_quick_recording(cx);
            }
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
    fn default_context_excludes_archived_future_and_unrelated_meetings() {
        let event = Meeting {
            title: "Atlas weekly sync".into(),
            start: "2026-12-10T10:00:00Z".into(),
            ..Default::default()
        };
        let mut library = vec![
            notebook("Atlas plan", None, "2026-12-02T10:00:00Z"),
            notebook("weekly sync", None, "2026-12-03T10:00:00Z"),
            notebook("Atlas later", None, "2026-12-11T10:00:00Z"),
            notebook("Atlas archived", None, "2026-12-03T10:00:00Z"),
        ];
        library.last_mut().unwrap().archived = true;
        let sources =
            select_prep_sources(&event, &library, &[], event_instant(&event, false).unwrap());
        assert_eq!(sources.len(), 1);
        assert_eq!(sources[0].id, "Atlas plan");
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
