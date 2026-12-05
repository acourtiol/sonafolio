use super::*;
use crate::timestamp;
use sonafolio_assistant::SummaryStore;
use sonafolio_notebook::NotebookMoment;
use std::{
    io,
    path::{Path, PathBuf},
};

pub(crate) struct OverviewPreview {
    pub(crate) path: PathBuf,
    pub(crate) version: String,
    summary: String,
    automatic_draft: String,
    pub(crate) moments: Vec<NotebookMoment>,
    pub(crate) loaded: bool,
    pub(crate) load_error: bool,
    pub(super) more_open: bool,
    timeline_limit: usize,
    _load: gpui::Task<()>,
}

pub(crate) fn current_summary(path: &Path, version: &str) -> io::Result<String> {
    Ok(SummaryStore::load(path)
        .map_err(io::Error::other)?
        .into_iter()
        .rev()
        .find(|s| !s.stale && s.source_transcript_version == version)
        .map(|s| s.content_markdown)
        .unwrap_or_default())
}

const TIMELINE_PAGE: usize = 25;

#[derive(Clone, Copy)]
enum TimelineSource {
    Moment(usize),
    Slide(usize),
    Speech(usize),
}

fn meeting_timeline(book: &Notebook, moments: &[NotebookMoment]) -> Vec<(u64, TimelineSource)> {
    let mut events = Vec::new();
    events.extend(
        moments
            .iter()
            .enumerate()
            .map(|(index, moment)| (moment.elapsed_ms, TimelineSource::Moment(index))),
    );
    events.extend(
        book.slides
            .iter()
            .enumerate()
            .map(|(index, slide)| (slide.elapsed_ms, TimelineSource::Slide(index))),
    );
    let mut previous_speaker = None;
    for (index, row) in book.transcript.iter().enumerate() {
        if row.marker || row.timing_unavailable || row.text.trim().is_empty() {
            continue;
        }
        let speaker = row.label.as_str();
        if previous_speaker != Some(speaker) {
            events.push((row.start_ms, TimelineSource::Speech(index)));
        }
        previous_speaker = Some(speaker);
    }
    events.sort_by_key(|(time, _)| *time);
    events
}

impl Reader {
    pub(crate) fn sync_overview(&mut self, cx: &mut Context<Self>) {
        if self.notebook_tab != NotebookTab::Notes
            || self.notebook.is_none()
            || self.tools.is_some()
            || self.notebook_extras.is_some()
            || self.assistant.visible()
            || self.editing_notebook()
        {
            self.overview_preview = None;
            return;
        }
        let Some(path) = self
            .local_path
            .clone()
            .or_else(|| self.snapshot.as_ref().map(|t| t.path().join("notebook")))
        else {
            return;
        };
        let version = self.notebook.as_ref().unwrap().active_version.clone();
        if self
            .overview_preview
            .as_ref()
            .is_some_and(|p| p.path == path && p.version == version)
        {
            return;
        }
        let book_path = path.clone();
        let transcript = version.clone();
        let expected_path = path.clone();
        let expected_version = version.clone();
        let load = cx.spawn(async move |reader, cx| {
            let (summary, annotations, load_error) = cx
                .background_spawn(async move {
                    let summary = current_summary(&book_path, &transcript);
                    let annotations = Notebook::read_annotations(&book_path).map(|annotations| {
                        let draft = annotations
                            .drafts
                            .iter()
                            .rev()
                            .find(|draft| {
                                draft.version_id == transcript
                                    && draft
                                        .extra
                                        .get("sonafolioAutomaticVersion")
                                        .and_then(|v| v.as_str())
                                        == Some(transcript.as_str())
                            })
                            .map(|draft| draft.text.clone())
                            .unwrap_or_default();
                        let mut moments = annotations.entries;
                        moments.sort_by_key(|moment| moment.elapsed_ms);
                        (moments, draft)
                    });
                    let load_error = summary.is_err() || annotations.is_err();
                    (
                        summary.unwrap_or_default(),
                        annotations.unwrap_or_default(),
                        load_error,
                    )
                })
                .await;
            let _ = reader.update(cx, |r, c| {
                if let Some(preview) = &mut r.overview_preview
                    && preview.path == expected_path
                    && preview.version == expected_version
                {
                    preview.summary = summary;
                    preview.moments = annotations.0;
                    preview.automatic_draft = annotations.1;
                    preview.loaded = true;
                    preview.load_error = load_error;
                    c.notify();
                }
            });
        });
        self.overview_preview = Some(OverviewPreview {
            path,
            version,
            summary: String::new(),
            automatic_draft: String::new(),
            moments: Vec::new(),
            loaded: false,
            load_error: false,
            more_open: false,
            timeline_limit: 0,
            _load: load,
        });
    }

    pub(super) fn overview_highlights(&self, cx: &mut Context<Self>) -> Option<gpui::AnyElement> {
        let preview = self.overview_preview.as_ref()?;
        let p = colors(cx);
        let l = language(cx);
        let mut panel = div()
            .w_full()
            .p_4()
            .flex()
            .flex_col()
            .items_start()
            .gap_2()
            .rounded_lg()
            .bg(p.surface)
            .border_1()
            .border_color(p.border);
        let highlights = preview
            .moments
            .iter()
            .filter(|moment| matches!(moment.kind.as_str(), "Decision" | "Action"));
        if highlights.clone().next().is_some() {
            panel = panel.child(
                div()
                    .font_family(DISPLAY)
                    .text_size(px(25.))
                    .child(l.text("actions-decisions")),
            );
            for (index, moment) in highlights.enumerate() {
                let kind = if moment.kind == "Decision" {
                    l.text("decision")
                } else if moment.completed() {
                    l.text("action-done")
                } else {
                    l.text("action-open")
                };
                let at = moment.elapsed_ms;
                let title = self
                    .notebook
                    .as_ref()
                    .map(|book| book.title.clone())
                    .unwrap_or_default();
                let copy_text = decision_copy(&title, moment, l);
                panel = panel.child(
                    div()
                        .flex()
                        .flex_wrap()
                        .gap_2()
                        .items_start()
                        .child(super::super::button(
                            ("overview-source", index),
                            format!("{} · {kind}", timestamp(at)),
                            move |reader, cx| {
                                if !reader.loading {
                                    reader.open_moment_transcript(at, cx);
                                    if reader.playback.is_some() {
                                        reader.seek_playback(
                                            std::time::Duration::from_millis(at),
                                            cx,
                                        );
                                    }
                                }
                            },
                            cx,
                        ))
                        .child(div().flex_1().min_w(px(140.)).child(moment.text.clone()))
                        .when_some(moment.owner(), |row, owner| {
                            row.child(div().text_sm().text_color(p.muted).child(owner.to_owned()))
                        })
                        .when(moment.kind == "Decision", |row| {
                            row.child(super::super::button(
                                ("copy-decision", index),
                                l.text("copy-decision").into(),
                                move |reader, cx| {
                                    cx.write_to_clipboard(gpui::ClipboardItem::new_string(
                                        copy_text.clone(),
                                    ));
                                    reader.status = language(cx).text("decision-copied").into();
                                    cx.notify();
                                },
                                cx,
                            ))
                        }),
                );
            }
        }
        if let Some(timeline) = self.render_meeting_timeline(preview, cx) {
            panel = panel.child(timeline);
        }
        if self.local_path.is_some()
            && self
                .recording
                .automatic_recaps
                .contains(&(preview.path.clone(), preview.version.clone()))
        {
            panel = panel.child(
                div()
                    .id("auto-recap-waiting")
                    .role(Role::Status)
                    .text_sm()
                    .text_color(p.muted)
                    .child(l.text("preparing-private-recap")),
            );
        }
        if self.local_path.is_some() && !preview.automatic_draft.is_empty() {
            panel = panel
                .child(
                    div()
                        .id("auto-recap-heading")
                        .role(Role::Heading)
                        .aria_level(2)
                        .font_family(DISPLAY)
                        .text_size(px(25.))
                        .child(l.text("private-recap-draft")),
                )
                .child(crate::assistant::render_markdown(&preview.automatic_draft))
                .child(super::super::button(
                    "review-auto-recap",
                    l.text("review-recap-drafts").into(),
                    Reader::show_notebook_drafts,
                    cx,
                ));
            if preview.summary.trim().is_empty() {
                return Some(panel.into_any_element());
            }
        }
        panel = panel.child(
            div()
                .id("overview-summary-heading")
                .role(Role::Heading)
                .aria_level(2)
                .font_family(DISPLAY)
                .text_size(px(25.))
                .child(l.text("meeting-summary")),
        );
        if !preview.loaded {
            panel = panel.child(l.text("loading-meeting-summary"));
        } else if preview.load_error {
            panel = panel.child(
                div()
                    .text_color(p.warning)
                    .child(l.text("could-not-load-the-meeting-summary-or")),
            );
        } else if !preview.summary.trim().is_empty() {
            panel = panel.child(crate::assistant::render_markdown(&preview.summary));
        } else {
            let has_transcript = self.notebook.as_ref().is_some_and(|book| {
                book.transcript
                    .iter()
                    .any(|row| !row.marker && !row.text.trim().is_empty())
            });
            panel = panel
                .child(
                    div()
                        .text_sm()
                        .text_color(p.muted)
                        .child(if has_transcript {
                            l.text("no-summary-yet-generate-one-from-this")
                        } else {
                            l.text("a-transcript-is-needed-to-create-a")
                        }),
                )
                .when(has_transcript, |panel| {
                    panel.child(super::super::button(
                        "summary-open",
                        l.text("create-summary").into(),
                        Reader::show_summary,
                        cx,
                    ))
                });
        }
        Some(panel.into_any_element())
    }
    fn render_meeting_timeline(
        &self,
        preview: &OverviewPreview,
        cx: &mut Context<Self>,
    ) -> Option<gpui::AnyElement> {
        let book = self.notebook.as_ref()?;
        if !preview.loaded
            || (book.transcript.is_empty() && book.slides.is_empty() && preview.moments.is_empty())
        {
            return None;
        }
        let l = language(cx);
        let expanded = preview.timeline_limit > 0;
        let mut section = div()
            .w_full()
            .flex()
            .flex_col()
            .items_start()
            .gap_2()
            .child(
                super::super::button(
                    "meeting-timeline-toggle",
                    l.text("meeting-timeline").into(),
                    move |r, cx| {
                        if let Some(preview) = &mut r.overview_preview {
                            preview.timeline_limit = if expanded { 0 } else { TIMELINE_PAGE };
                            cx.notify();
                        }
                    },
                    cx,
                )
                .aria_expanded(expanded),
            );
        if !expanded {
            return Some(section.into_any_element());
        }
        let events = meeting_timeline(book, &preview.moments);
        for (index, &(at, source)) in events.iter().take(preview.timeline_limit).enumerate() {
            let (category, text) = match source {
                TimelineSource::Moment(index) => {
                    let moment = &preview.moments[index];
                    let label = match moment.kind.as_str() {
                        "Decision" => l.text("decision"),
                        "Action" => l.text("timeline-action"),
                        "Question" => l.text("question"),
                        "Bookmark" => l.text("bookmark"),
                        other => other,
                    };
                    (label.to_owned(), moment.text.as_str())
                }
                TimelineSource::Slide(index) => {
                    let slide = &book.slides[index];
                    (
                        l.text("presented-material").to_owned(),
                        slide
                            .ocr_text
                            .as_deref()
                            .and_then(|text| text.lines().find(|line| !line.trim().is_empty()))
                            .unwrap_or(""),
                    )
                }
                TimelineSource::Speech(index) => {
                    let row = &book.transcript[index];
                    (row.label.clone(), row.text.as_str())
                }
            };
            let text: String = text.chars().take(180).collect();
            section = section.child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_2()
                    .child(super::super::button(
                        ("meeting-timeline-source", index),
                        format!("{} · {category}", timestamp(at)),
                        move |r, cx| match source {
                            TimelineSource::Moment(_) => r.open_moment_transcript(at, cx),
                            TimelineSource::Speech(row) => r.focus_transcript_row(row, cx),
                            TimelineSource::Slide(index) => {
                                r.notebook_tab = NotebookTab::Presentations;
                                r.slide_index = Some(index);
                                cx.notify();
                            }
                        },
                        cx,
                    ))
                    .child(div().flex_1().min_w(px(140.)).child(text)),
            );
        }
        if events.len() > preview.timeline_limit {
            section = section.child(super::super::button(
                "meeting-timeline-more",
                l.text("show-more-timeline").into(),
                |r, cx| {
                    if let Some(preview) = &mut r.overview_preview {
                        preview.timeline_limit += TIMELINE_PAGE;
                        cx.notify();
                    }
                },
                cx,
            ));
        }
        Some(section.into_any_element())
    }
}

fn decision_copy(title: &str, moment: &NotebookMoment, l: Language) -> String {
    format!(
        "{}\n{} · {}\n{}",
        title.trim(),
        l.text("decision"),
        timestamp(moment.elapsed_ms),
        moment.text.trim()
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use sonafolio_assistant::{ModelRef, SummaryVersion};
    use sonafolio_notebook::MomentKind;

    #[test]
    fn timeline_interleaves_marked_moments_and_speaker_changes() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path();
        std::fs::write(
            path.join("session.json"),
            r#"{"schemaVersion":4,"id":"meeting","endedAtUtc":"2026-12-01T10:00:00Z"}"#,
        )
        .unwrap();
        std::fs::write(path.join("transcript.jsonl"), concat!(
            r#"{"seq":1,"kind":"Segment","source":"Local","startMs":100,"endMs":180,"text":"First"}"#, "
",
            r#"{"seq":2,"kind":"Segment","source":"Local","startMs":210,"endMs":270,"text":"Second"}"#, "
",
            r#"{"seq":3,"kind":"Segment","source":"Remote","startMs":300,"endMs":500,"text":"Third"}"#, "
"
        )).unwrap();
        let book = Notebook::open(path).unwrap();
        let moments = [NotebookMoment::new(200, MomentKind::Decision, "Ship").unwrap()];
        let timeline = meeting_timeline(&book, &moments);
        assert!(matches!(
            timeline.as_slice(),
            [
                (100, TimelineSource::Speech(0)),
                (200, TimelineSource::Moment(0)),
                (300, TimelineSource::Speech(2)),
            ]
        ));
    }

    #[test]
    fn decision_copy_contains_only_meeting_context_and_decision() {
        let moment = NotebookMoment::new(4_434, MomentKind::Decision, "Ship Thursday").unwrap();
        assert_eq!(
            decision_copy(" Planning ", &moment, Language::ENGLISH),
            "Planning\nDecision · 00:00:04\nShip Thursday"
        );
        assert_eq!(
            decision_copy("Planning", &moment, Language::FRENCH),
            "Planning\nDécision · 00:00:04\nShip Thursday"
        );
    }

    fn summary(
        id: &str,
        version: &str,
        text: &str,
        stale: bool,
        revised: Option<&str>,
    ) -> SummaryVersion {
        SummaryVersion {
            id: id.into(),
            created_at: "2026-01-01T00:00:00Z".into(),
            source_transcript_version: version.into(),
            model: ModelRef {
                file: "local.gguf".into(),
                sha256: "abc".into(),
                backend: "cpu".into(),
            },
            prompt_version: 1,
            content_markdown: text.into(),
            stale,
            cuda_fell_to_cpu: false,
            requested_language: None,
            source_language: None,
            revised_from: revised.map(str::to_owned),
        }
    }

    #[test]
    fn summary_uses_latest_current_revision_and_ignores_stale_versions() {
        let directory = tempfile::tempdir().unwrap();
        assert_eq!(current_summary(directory.path(), "v1").unwrap(), "");
        for item in [
            summary("s1", "v1", "original", false, None),
            summary("s2", "v1", "edited", false, Some("s1")),
            summary("s3", "v2", "other version", false, None),
            summary("s4", "v1", "stale", true, None),
        ] {
            SummaryStore::append(directory.path(), item).unwrap();
        }
        assert_eq!(current_summary(directory.path(), "v1").unwrap(), "edited");
        assert_eq!(
            current_summary(directory.path(), "v2").unwrap(),
            "other version"
        );
        assert_eq!(current_summary(directory.path(), "legacy").unwrap(), "");
    }
}
