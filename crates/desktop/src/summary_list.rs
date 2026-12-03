use crate::{
    Reader, appearance::language, assistant::SummaryOrigin, button, library_tools::LibraryTools,
};
use gpui::{AnyElement, Context, Task, div, prelude::*};
use localscribe_assistant::SummaryStore;
use localscribe_notebook::{Notebook, NotebookListing};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SummaryStatus {
    Missing,
    Ready,
    Stale,
}

impl SummaryStatus {
    fn read(path: &Path) -> Option<Self> {
        let summaries = SummaryStore::load(path).ok()?;
        Some(match summaries.last() {
            None => Self::Missing,
            Some(summary) if summary.stale => Self::Stale,
            Some(summary) => {
                let active = Notebook::read_default_version(path).ok()?;
                if summary.source_transcript_version == active {
                    Self::Ready
                } else {
                    Self::Stale
                }
            }
        })
    }
}

#[derive(Default)]
pub(super) struct ListingSummaries {
    states: BTreeMap<PathBuf, SummaryStatus>,
    scan: Option<Task<()>>,
}

impl Reader {
    pub(super) fn refresh_listing_summaries(&mut self, cx: &mut Context<Self>) {
        let paths = match self.tools.as_ref() {
            Some(LibraryTools::Collections(tool)) => tool.summary_paths(),
            _ => self
                .local_library
                .as_ref()
                .map_or_else(Vec::new, |library| library.summary_paths()),
        };
        self.listing_summaries.scan = None;
        if paths.is_empty() {
            return;
        }
        self.listing_summaries.scan = Some(cx.spawn(async move |reader, cx| {
            for group in paths.chunks(24) {
                let group = group.to_vec();
                let statuses = cx
                    .background_spawn(async move {
                        group
                            .into_iter()
                            .map(|path| {
                                let state = SummaryStatus::read(&path);
                                (path, state)
                            })
                            .collect::<Vec<_>>()
                    })
                    .await;
                let updated = reader.update(cx, |reader, cx| {
                    let states = &mut reader.listing_summaries.states;
                    for (path, state) in statuses {
                        if let Some(state) = state {
                            states.insert(path, state);
                        } else {
                            states.remove(&path);
                        }
                    }
                    cx.notify();
                });
                if updated.is_err() {
                    return;
                }
            }
        }));
    }

    pub(super) fn listing_summary_action(
        &self,
        listing: &NotebookListing,
        index: usize,
        origin: SummaryOrigin,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let locale = language(cx);
        let status = self.listing_summaries.states.get(&listing.path)?;
        let (label, generate) = match status {
            SummaryStatus::Ready => (locale.pick("View summary", "Voir le résumé").into(), false),
            SummaryStatus::Stale => (
                locale
                    .pick("Summary out of date", "Résumé à actualiser")
                    .into(),
                false,
            ),
            SummaryStatus::Missing if !self.assistant.enabled => {
                return Some(
                    div()
                        .text_sm()
                        .child(locale.pick("No summary yet", "Aucun résumé pour le moment"))
                        .into_any_element(),
                );
            }
            SummaryStatus::Missing if self.remote_inference.assistant.enabled => {
                match self.remote_inference.assistant.endpoint() {
                    Ok(endpoint) => (
                        locale.pick(
                            format!("Generate summary via {}", endpoint.origin()),
                            format!("Générer le résumé via {}", endpoint.origin()),
                        ),
                        true,
                    ),
                    Err(_) => (
                        locale.pick("Set up summary", "Configurer le résumé").into(),
                        false,
                    ),
                }
            }
            SummaryStatus::Missing => (
                locale.pick("Generate summary", "Générer le résumé").into(),
                true,
            ),
        };
        let accessible = format!("{label} · {}", listing.title);
        let path = listing.path.clone();
        Some(
            button(
                ("listed-summary", index),
                label,
                move |reader, cx| reader.open_listing_summary(path.clone(), origin, generate, cx),
                cx,
            )
            .aria_label(accessible)
            .into_any_element(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn recording_rows_follow_the_latest_summary_and_leave_unreadable_history_unknown() {
        let recording = tempfile::tempdir().unwrap();
        let path = recording.path();
        assert_eq!(SummaryStatus::read(path), Some(SummaryStatus::Missing));
        fs::write(
            path.join("session.json"),
            r#"{"schemaVersion":4,"id":"meeting","endedAtUtc":"2026-03-16T12:05:00Z","activeVersion":"v1"}"#,
        ).unwrap();
        let file = path.join("assistant/summaries.json");
        fs::create_dir(file.parent().unwrap()).unwrap();
        let old = serde_json::json!({
            "id": "s1",
            "createdAt": "2026-03-16T12:05:00Z",
            "sourceTranscriptVersion": "v1",
            "model": {"file":"legacy.gguf", "sha256":"", "backend":"cpu"},
            "promptVersion": 4,
            "contentMarkdown": "A completed summary.",
            "stale": false,
        });
        fs::write(
            &file,
            serde_json::json!({"schemaVersion": 1, "versions": [old]}).to_string(),
        )
        .unwrap();
        assert_eq!(SummaryStatus::read(path), Some(SummaryStatus::Ready));
        SummaryStore::mark_transcript_stale(path, "v1").unwrap();
        assert_eq!(SummaryStatus::read(path), Some(SummaryStatus::Stale));
        let mut latest = SummaryStore::load(path).unwrap().pop().unwrap();
        latest.id = "s2".into();
        latest.stale = false;
        SummaryStore::append(path, latest).unwrap();
        assert_eq!(SummaryStatus::read(path), Some(SummaryStatus::Ready));
        fs::write(
            path.join("session.json"),
            r#"{"schemaVersion":4,"id":"meeting","endedAtUtc":"2026-03-16T12:05:00Z","activeVersion":"v2"}"#,
        ).unwrap();
        assert_eq!(SummaryStatus::read(path), Some(SummaryStatus::Stale));
        fs::write(file, b"not a summaries file").unwrap();
        assert_eq!(SummaryStatus::read(path), None);
    }
}
