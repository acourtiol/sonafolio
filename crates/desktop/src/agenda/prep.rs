use super::{
    Agenda, Cache, Meeting, Reader, event_instant, event_time, language,
    store::{SavedBrief, changed, invitation_hash, library_key},
};
use crate::{appearance::Language, runtime_setup::AssistantTask};
use chrono::{DateTime, Utc};
use gpui::{AppContext, ClipboardItem, Context};
use localscribe_assistant::{
    SummaryError,
    meeting_prep::{self, MAX_SOURCES},
};
use localscribe_notebook::{Notebook, NotebookListing};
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
        let sources: Vec<_> = self
            .agenda
            .sources_for(&event)
            .into_iter()
            .filter(|n| self.agenda.selected_sources.contains(&n.id))
            .take(MAX_SOURCES)
            .cloned()
            .collect();
        let french = match self.assistant.requested_language() {
            Some("French") => true,
            Some("English") => false,
            _ => l == Language::French,
        };
        let text = invitation(&event, l);
        let fingerprint = invitation_hash(&event);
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
                        let cache = Cache::update(&path, |cache| {
                            if cancel.load(std::sync::atomic::Ordering::Acquire)
                                || cache.calendar != Some(grant)
                                || !cache
                                    .meetings
                                    .iter()
                                    .any(|m| m.id == event.id && invitation_hash(m) == fingerprint)
                            {
                                return Err(changed());
                            }
                            cache.briefs.insert(
                                event.id,
                                SavedBrief {
                                    invitation_hash: fingerprint,
                                    library: library_key(&root),
                                    brief,
                                },
                            );
                            Ok(())
                        })?;
                        Ok(cache)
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
                    Ok(cache) => r.agenda.reconcile(cache),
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
        let Some(event) = self
            .agenda
            .cache
            .meetings
            .iter()
            .find(|event| event.id == id)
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
                l.pick("Preparation brief", "Fiche de préparation"),
                brief.brief.text
            ));
            for (i, s) in brief.brief.sources.iter().enumerate() {
                notes.push_str(&format!("\n[M{}] {}", i + 1, s.title));
            }
        }
        let title = event.title.clone();
        if self.open_calendar_recording(&title, &notes, cx) && quick {
            self.start_prepared_quick_recording(cx);
        }
    }
}
