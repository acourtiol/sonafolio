use super::*;
use crate::{
    notebook_extras::{DraftSelection, template_label},
    timestamp,
};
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
    pub(crate) draft: Option<sonafolio_notebook::NotebookDraft>,
    position: (usize, usize),
    pub(super) source_focus: Vec<gpui::FocusHandle>,
    pub(crate) moments: Vec<NotebookMoment>,
    pub(crate) loaded: bool,
    pub(crate) load_error: bool,
    pub(super) more_open: bool,
    timeline_limit: usize,
    _load: gpui::Task<()>,
}

impl OverviewPreview {
    pub(crate) fn keep_visible_revision(
        &mut self,
        draft: &sonafolio_notebook::NotebookDraft,
    ) -> bool {
        if let Some(visible) = &self.draft {
            if visible.id != draft.id {
                self.position.1 += 1;
            }
            return true;
        }
        false
    }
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
        // Preserve source focus and scroll geometry while verifying a claim in the transcript.
        if self.notebook_tab == NotebookTab::Transcript
            && self.recap_source.is_some()
            && self.overview_preview.as_ref().is_some_and(|p| {
                self.local_path.as_ref() == Some(&p.path)
                    && self
                        .notebook
                        .as_ref()
                        .is_some_and(|b| b.active_version == p.version)
            })
        {
            return;
        }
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
                        let drafts = annotations.drafts;
                        let mut moments = annotations.entries;
                        moments.sort_by_key(|moment| moment.elapsed_ms);
                        (moments, drafts)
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
                    if let Some(book) = &r.notebook
                        && let Some(index) = DraftSelection::resolve(
                            r.recap_selection.as_ref(),
                            book,
                            &annotations.1,
                        )
                    {
                        let draft = &annotations.1[index];
                        r.recap_selection = Some(DraftSelection::new(book, draft));
                        preview.position = (index + 1, annotations.1.len());
                        preview.source_focus =
                            draft.text.lines().map(|_| c.focus_handle()).collect();
                        preview.draft = Some(draft.clone());
                    }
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
            draft: None,
            position: (0, 0),
            source_focus: vec![],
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
            .pr_1()
            .flex_shrink_0()
            .flex()
            .flex_col()
            .items_start()
            .gap_2()
            .line_height(px(24.))
            .text_size(px(15.));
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
                    .child(
                        l.text(if self.awaiting_speakers(&preview.path, &preview.version) {
                            "recap-awaiting-speakers"
                        } else if self.slide_recognition.awaiting_text(&preview.path) {
                            "recap-awaiting-slides"
                        } else {
                            "preparing-private-recap"
                        }),
                    ),
            );
        }
        if self.local_path.is_some()
            && let Some(draft) = &preview.draft
        {
            let template = draft
                .extra
                .get("sonafolioRecapTemplate")
                .and_then(|v| v.as_str())
                .and_then(sonafolio_assistant::recap::RecapTemplate::from_key)
                .unwrap_or_default();
            panel = panel
                .child(
                    div()
                        .id("auto-recap-heading")
                        .role(Role::Heading)
                        .aria_level(2)
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_size(px(15.))
                        .child(format!(
                            "{} {}/{} · {}",
                            l.text("private-recap-draft"),
                            preview.position.0,
                            preview.position.1,
                            template_label(template, l)
                        )),
                )
                .when(
                    draft
                        .extra
                        .get("sonafolioSeriesOutline")
                        .and_then(|v| v.as_bool())
                        == Some(true),
                    |panel| panel.child(div().text_sm().child(l.text("previous-outline"))),
                )
                .child(div().text_sm().text_color(p.muted).child(l.message(
                    "evidence-used-of-lines",
                    &[
                        ("included", draft.included.to_string()),
                        ("total", draft.total.to_string()),
                    ],
                )))
                .when(draft.excerpted, |panel| {
                    panel.child(
                        div()
                            .text_sm()
                            .text_color(p.warning)
                            .child(l.text("long-notes-or-evidence-were-excerpted")),
                    )
                })
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .gap_2()
                        .child(crate::button(
                            "recap-correct-spelling",
                            l.text("quick-correct").into(),
                            Reader::open_meeting_spelling,
                            cx,
                        ))
                        .child(crate::button(
                            "prepare-from-recap",
                            l.text("share-minutes").into(),
                            Reader::share_minutes,
                            cx,
                        ))
                        .child(crate::button(
                            "draft-history",
                            l.text("review-recap-drafts").into(),
                            Reader::show_notebook_drafts,
                            cx,
                        )),
                )
                .child(self.cited_recap(&draft.text, preview, cx));
            panel = panel.child(div().w_full().my_2().border_t_1().border_color(p.border));
        }
        let highlights = preview
            .moments
            .iter()
            .filter(|moment| matches!(moment.kind.as_str(), "Decision" | "Action"));
        if highlights.clone().next().is_some() {
            panel = panel.child(
                div()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_size(px(15.))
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
                        .flex_col()
                        .w_full()
                        .flex_shrink_0()
                        .gap_1()
                        .pb_2()
                        .border_b_1()
                        .border_color(p.border)
                        .items_start()
                        .child(
                            super::action(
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
                            )
                            .text_sm()
                            .text_color(p.accent)
                            .hover(|s| s.underline())
                            .focus_visible(|s| s.underline())
                            .child(format!("{} · {kind}", timestamp(at))),
                        )
                        .child(div().w_full().child(moment.text.clone()))
                        .when_some(moment.owner(), |row, owner| {
                            row.child(div().text_sm().text_color(p.muted).child(owner.to_owned()))
                        })
                        .when(moment.kind == "Decision", |row| {
                            row.child(super::super::secondary_button(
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
        if preview.draft.is_some()
            && self.local_path.is_some()
            && preview.summary.trim().is_empty()
            && !preview.load_error
        {
            return Some(panel.into_any_element());
        }
        if preview.loaded && preview.draft.is_none() && self.local_path.is_some() {
            panel = panel.child(crate::button(
                "overview-create-recap",
                l.text("draft-a-recap").into(),
                Reader::show_notebook_drafts,
                cx,
            ));
        }
        panel = panel.child(
            div()
                .id("overview-summary-heading")
                .role(Role::Heading)
                .aria_level(2)
                .font_weight(FontWeight::SEMIBOLD)
                .text_size(px(15.))
                .child(l.text("transcript-summary")),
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
                .when(
                    !has_transcript && self.notebook.as_ref().is_some_and(|b| !b.audio.is_empty()),
                    |panel| {
                        panel
                            .child(super::primary(
                                "recover-transcript",
                                l.text("re-transcribe-retained-audio").into(),
                                Reader::show_retranscription_setup,
                                cx,
                            ))
                            .child(super::super::button(
                                "recover-setup",
                                l.text("set-up-transcription").into(),
                                Reader::review_device_setup,
                                cx,
                            ))
                    },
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
    fn cited_recap(
        &self,
        text: &str,
        preview: &OverviewPreview,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let p = colors(cx);
        let mut content = div()
            .flex()
            .flex_col()
            .gap_1()
            .border_l_2()
            .border_color(p.accent)
            .pl_3();
        for (i, line) in text.lines().enumerate() {
            let Some((point, index, at)) = line
                .trim_end()
                .strip_suffix(']')
                .and_then(|l| l.rsplit_once('['))
                .and_then(|(point, stamp)| {
                    let at = sonafolio_notebook::exports::parse_elapsed(stamp)?;
                    if stamp != timestamp(at) {
                        return None;
                    }
                    let index = crate::notebook_extras::unique_source(self.notebook.as_ref()?, at);
                    Some((point, index, at))
                })
            else {
                content = content.child(crate::assistant::render_markdown(line));
                continue;
            };
            let l = language(cx);
            let Some(index) = index else {
                content = content
                    .child(crate::assistant::render_markdown(line))
                    .child(
                        crate::button(
                            ("verify-source", i),
                            l.text("check-transcript").into(),
                            move |r, c| {
                                r.recap_source = Some(i);
                                r.select_notebook_tab(NotebookTab::Transcript, c);
                                r.open_transcript_find(c);
                            },
                            cx,
                        )
                        .track_focus(&preview.source_focus[i]),
                    );
                continue;
            };
            let book = self.notebook.as_ref().unwrap();
            let source = &book.transcript[index];
            let label = format!("{} · {}", timestamp(at), l.text("preview-source"));
            let expanded = self.recap_source == Some(i);
            let focus = preview.source_focus[i].clone();
            let prompt = format!("{} “{}”", l.text("verify-question"), point.trim());
            let mut section = div()
                .flex()
                .flex_col()
                .items_start()
                .gap_1()
                .w_full()
                .child(crate::assistant::render_markdown(point.trim_end()))
                .child(
                    super::action(
                        ("recap-source", i),
                        label.clone(),
                        move |r, c| {
                            r.recap_source = (!expanded).then_some(i);
                            c.notify();
                        },
                        cx,
                    )
                    .track_focus(&focus)
                    .aria_expanded(expanded)
                    .text_sm()
                    .text_color(p.accent)
                    .hover(|s| s.underline())
                    .focus_visible(|s| s.underline())
                    .child(label),
                );
            if expanded {
                let mut excerpt = div().flex().flex_col().gap_2().py_2().text_sm().w_full();
                for (j, row) in book
                    .transcript
                    .iter()
                    .enumerate()
                    .skip(index.saturating_sub(1))
                    .take(if index == 0 { 2 } else { 3 })
                {
                    if row.marker || row.text.trim().is_empty() {
                        continue;
                    }
                    excerpt = excerpt.child(
                        div()
                            .text_color(if j == index { p.text } else { p.muted })
                            .child(format!("{} · {}", row.label, row.text)),
                    );
                }
                let at = source.start_ms;
                section = section
                    .on_key_down(cx.listener(move |r, e: &gpui::KeyDownEvent, w, c| {
                        if e.keystroke.key == "escape" {
                            r.recap_source = None;
                            w.focus(&focus, c);
                            c.stop_propagation();
                            c.notify();
                        }
                    }))
                    .child(excerpt)
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .gap_2()
                            .child(crate::button(
                                ("jump-source", i),
                                l.text("check-transcript").into(),
                                move |r, c| r.focus_transcript_row(index, c),
                                cx,
                            ))
                            .when(!book.audio.is_empty(), |s| {
                                s.child(crate::button(
                                    ("play-source", i),
                                    l.text("play-source").into(),
                                    move |r, c| {
                                        r.seek_playback(std::time::Duration::from_millis(at), c);
                                        if r.playback.as_ref().is_some_and(|p| !p.is_playing())
                                            && r.status.is_empty()
                                        {
                                            r.toggle_playback(c);
                                        }
                                    },
                                    cx,
                                ))
                            })
                            .child(crate::button(
                                ("ask-source", i),
                                l.text("ask-source").into(),
                                move |r, c| r.open_meeting_question(Some(prompt.clone()), c),
                                cx,
                            )),
                    );
            }
            content = content.child(section);
        }
        content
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
        let mut book = Notebook::open(path).unwrap();
        assert_eq!(crate::notebook_extras::unique_source(&book, 0), None);
        assert_eq!(crate::notebook_extras::unique_source(&book, 1000), None);
        book.transcript[1].timing_unavailable = true;
        book.transcript[2].marker = true;
        assert_eq!(crate::notebook_extras::unique_source(&book, 0), Some(0));
        book.transcript[1].timing_unavailable = false;
        book.transcript[2].marker = false;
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
