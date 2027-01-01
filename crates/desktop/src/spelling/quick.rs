use super::*;
use crate::{appearance::Language, workspace};

/// One explicit correction shared by the summary and minutes views.
pub(crate) struct QuickCorrection {
    from: Entity<TextEntry>,
    to: Entity<TextEntry>,
}

impl QuickCorrection {
    pub(crate) fn new(cx: &mut Context<Reader>) -> Self {
        Self {
            from: cx.new(|c| TextEntry::localized(c.focus_handle(), "as-transcribed")),
            to: cx.new(|c| TextEntry::localized(c.focus_handle(), "replace-with")),
        }
    }

    pub(crate) fn render(
        &self,
        apply: fn(&mut Reader, &mut Context<Reader>),
        cancel: fn(&mut Reader, &mut Context<Reader>),
        cx: &mut Context<Reader>,
    ) -> impl IntoElement {
        let l = language(cx);
        div()
            .flex()
            .flex_col()
            .gap_2()
            .bg(colors(cx).surface)
            .p_3()
            .rounded_md()
            .child(div().text_sm().child(l.text("quick-explain")))
            .child(self.fields(apply, cx))
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap_2()
                    .child(workspace::primary(
                        "quick-apply",
                        l.text("quick-apply").into(),
                        apply,
                        cx,
                    ))
                    .child(button("quick-cancel", l.text("cancel").into(), cancel, cx)),
            )
    }

    fn fields(
        &self,
        apply: fn(&mut Reader, &mut Context<Reader>),
        cx: &mut Context<Reader>,
    ) -> impl IntoElement {
        div()
            .id("correct-spelling-inputs")
            .flex()
            .gap_2()
            .items_center()
            .on_key_down(cx.listener(move |r, e: &gpui::KeyDownEvent, _, c| {
                if e.keystroke.key == "enter" {
                    apply(r, c);
                    c.stop_propagation();
                }
            }))
            .child(div().flex_1().min_w_0().child(self.from.clone()))
            .child(language(cx).text("correction-link"))
            .child(div().flex_1().min_w_0().child(self.to.clone()))
    }

    pub(crate) fn rule(
        &self,
        cx: &gpui::App,
    ) -> Result<(LearningRequest, vocabulary::Corrections), String> {
        let heard = self.from.read(cx).value().trim().to_owned();
        let correct = self.to.read(cx).value().trim().to_owned();
        if heard == correct {
            return Err(language(cx).text("vocab-correction-required").into());
        }
        let prompt_only = learning::prefer_hint(&heard, &correct);
        let rule =
            vocabulary::Corrections::spelling(&heard, &correct, prompt_only).map_err(|_| {
                language(cx)
                    .text("enter-a-spelling-and-its-correction-of")
                    .to_owned()
            })?;
        Ok((
            LearningRequest {
                heard,
                correct,
                prompt_only,
                replace_existing: false,
            },
            rule,
        ))
    }
}

pub(crate) fn save_and_remember(
    id: &'static str,
    action: fn(&mut Reader, &mut Context<Reader>),
    cx: &mut Context<Reader>,
) -> impl IntoElement {
    let l = language(cx);
    button(id, l.text("quick-save").into(), action, cx).tooltip(move |_, c| {
        c.new(|_| workspace::Tooltip(l.text("quick-save-help").into()))
            .into()
    })
}

pub(crate) fn remember_request(request: &LearningRequest, l: Language) -> io::Result<String> {
    VocabularyStore::local()?.remember(request)?;
    Ok(l.message(
        if request.prompt_only {
            "quick-priority"
        } else {
            "quick-remembered"
        },
        &[
            ("heard", request.heard.clone()),
            ("correct", request.correct.clone()),
        ],
    ))
}

/// Trim unchanged surrounding lines before running the bounded word diff.
fn single_edit(before: &str, after: &str) -> Option<LearningRequest> {
    let mut old = before.lines();
    let mut new = after.lines();
    let mut change = None;
    loop {
        match (old.next(), new.next()) {
            (None, None) => return change,
            (Some(a), Some(b)) if a == b => continue,
            (Some(a), Some(b)) if change.is_none() => {
                let candidates = learning::extract(a, b);
                let [candidate] = candidates.as_slice() else {
                    return None;
                };
                // Joined or split words may differ in spacing, but a multi-word
                // rewrite needs the explicit review flow.
                let compact =
                    |text: &str| text.split_whitespace().collect::<String>().to_lowercase();
                if (candidate.heard.contains(char::is_whitespace)
                    || candidate.correct.contains(char::is_whitespace))
                    && compact(&candidate.heard) != compact(&candidate.correct)
                {
                    return None;
                }
                if !a.match_indices(&candidate.heard).any(|(start, _)| {
                    let (left, rest) = a.split_at(start);
                    b.strip_prefix(left)
                        .and_then(|tail| tail.strip_prefix(&candidate.correct))
                        == Some(&rest[candidate.heard.len()..])
                }) {
                    return None;
                }
                change = Some(LearningRequest {
                    heard: candidate.heard.clone(),
                    correct: candidate.correct.clone(),
                    prompt_only: candidate.prompt_only,
                    replace_existing: false,
                });
            }
            _ => return None,
        }
    }
}

pub(crate) fn remember_edit(before: &str, after: &str, l: Language) -> String {
    let Some(request) = single_edit(before, after) else {
        return l.text("quick-no-change").into();
    };
    remember_request(&request, l)
        .unwrap_or_else(|error| l.message("quick-error", &[("error", error.to_string())]))
}

pub(crate) struct MeetingSpelling {
    fields: QuickCorrection,
    draft: Option<String>,
    match_case: bool,
    remember: bool,
    needs_focus: bool,
    _watch: Subscription,
    preview: Vec<String>,
    match_count: usize,
}

impl MeetingSpelling {
    pub(crate) fn render(&self, cx: &mut Context<Reader>) -> impl IntoElement {
        let l = language(cx);
        div()
            .flex()
            .flex_col()
            .gap_3()
            .items_start()
            .child(
                div()
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .child(l.text("quick-correct")),
            )
            .child(div().text_sm().child(l.text("meeting-spelling-scope")))
            .child(
                div()
                    .w_full()
                    .child(self.fields.fields(Reader::apply_meeting_spelling, cx)),
            )
            .child(crate::controls::checkbox(
                "spelling-case",
                l.text("meeting-spelling-case"),
                self.match_case,
                |r, c| {
                    if let Some(form) = &mut r.meeting_spelling {
                        form.match_case = !form.match_case;
                        r.preview_spelling(c);
                        c.notify();
                    }
                },
                cx,
            ))
            .when(
                !self.fields.from.read(cx).value().trim().is_empty(),
                |panel| {
                    panel.child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .text_sm()
                            .text_color(colors(cx).muted)
                            .child(l.message(
                                "meeting-spelling-lines",
                                &[("count", self.match_count.to_string())],
                            ))
                            .children(self.preview.iter().cloned().map(|text| div().child(text))),
                    )
                },
            )
            .child(crate::controls::checkbox(
                "spelling-remember",
                l.text("meeting-spelling-remember"),
                self.remember,
                |r, c| {
                    if let Some(form) = &mut r.meeting_spelling {
                        form.remember = !form.remember;
                        c.notify();
                    }
                },
                cx,
            ))
            .child(
                div()
                    .flex()
                    .gap_2()
                    .child(workspace::primary(
                        "meeting-spelling-apply",
                        l.text(if self.remember { "quick-apply" } else { "save" })
                            .into(),
                        Reader::apply_meeting_spelling,
                        cx,
                    ))
                    .child(button(
                        "meeting-spelling-cancel",
                        l.text("cancel").into(),
                        |r, c| {
                            if !r.loading {
                                r.meeting_spelling = None;
                                r.status.clear();
                                c.notify();
                            }
                        },
                        cx,
                    )),
            )
    }
}

impl Reader {
    pub(crate) fn open_meeting_spelling(&mut self, cx: &mut Context<Self>) {
        if self.loading || self.editing_notebook() || self.local_path.is_none() {
            return;
        }
        let fields = QuickCorrection::new(cx);
        if self.notebook_tab == workspace::NotebookTab::Transcript {
            let term = self.transcript_tools.search_term();
            if !term.is_empty() {
                fields.from.update(cx, |field, c| field.set_value(term, c));
            }
        }
        let draft = self
            .overview_preview
            .as_ref()
            .filter(|preview| {
                Some(&preview.path) == self.local_path.as_ref()
                    && self
                        .notebook
                        .as_ref()
                        .is_some_and(|book| book.active_version == preview.version)
            })
            .and_then(|preview| preview.draft.as_ref())
            .map(|draft| draft.id.clone());
        let watch = cx.observe(&fields.from, |r, _, cx| r.preview_spelling(cx));
        self.meeting_spelling = Some(MeetingSpelling {
            _watch: watch,
            preview: vec![],
            match_count: 0,
            fields,
            draft,
            match_case: true,
            remember: true,
            needs_focus: true,
        });
        self.status.clear();
        self.preview_spelling(cx);
        cx.notify();
    }

    fn preview_spelling(&mut self, cx: &mut Context<Self>) {
        let (Some(book), Some(form)) = (&self.notebook, &mut self.meeting_spelling) else {
            return;
        };
        let heard = form.fields.from.read(cx).value().trim();
        form.preview.clear();
        form.match_count = 0;
        if let Ok(rule) = vocabulary::Corrections::spelling(heard, heard, form.match_case) {
            for row in book.transcript.iter().filter(|r| !r.marker) {
                let Some(range) = rule.first_match(&row.text) else {
                    continue;
                };
                form.match_count += 1;
                if form.preview.len() < 3 {
                    let before = row.text[..range.start]
                        .chars()
                        .rev()
                        .take(40)
                        .collect::<Vec<_>>()
                        .into_iter()
                        .rev()
                        .collect::<String>();
                    let after = row.text[range.start..].chars().take(78).collect::<String>();
                    form.preview.push(format!(
                        "{}   {before}{after}",
                        crate::timestamp(row.start_ms)
                    ));
                }
            }
        }
        cx.notify();
    }

    pub(crate) fn focus_meeting_spelling(
        &mut self,
        window: &mut gpui::Window,
        cx: &mut Context<Self>,
    ) {
        use gpui::Focusable;
        if let Some(form) = &mut self.meeting_spelling
            && std::mem::take(&mut form.needs_focus)
        {
            let field = if form.fields.from.read(cx).value().is_empty() {
                &form.fields.from
            } else {
                &form.fields.to
            };
            window.focus(&field.focus_handle(cx), cx);
        }
    }

    fn apply_meeting_spelling(&mut self, cx: &mut Context<Self>) {
        if self.loading {
            return;
        }
        let (Some(form), Some(path), Some(book)) = (
            &self.meeting_spelling,
            self.local_path.clone(),
            &self.notebook,
        ) else {
            return;
        };
        let locale = language(cx);
        let (mut request, _) = match form.fields.rule(cx) {
            Ok(pair) => pair,
            Err(e) => {
                self.status = e;
                cx.notify();
                return;
            }
        };
        request.prompt_only = true;
        let version = book.active_version.clone();
        let draft = form.draft.clone();
        let match_case = form.match_case;
        let remember = form.remember;
        self.loading = true;
        cx.notify();
        cx.spawn(async move |reader, cx| {
            let result = cx
                .background_spawn(async move {
                    let rule = vocabulary::Corrections::spelling(
                        &request.heard,
                        &request.correct,
                        match_case,
                    )?;
                    let mut change = sonafolio_notebook::correct_meeting_spelling(
                        &path,
                        &version,
                        draft.as_deref(),
                        &rule,
                    )?;
                    if !change.changed {
                        return Ok::<_, io::Error>(None);
                    }
                    if change.selection.is_some()
                        && let Err(error) = SummaryStore::mark_transcript_stale(&path, &version)
                    {
                        change.warning = Some(error.to_string());
                    }
                    let message = if remember {
                        remember_request(&request, locale).unwrap_or_else(|e| {
                            locale.message("quick-error", &[("error", e.to_string())])
                        })
                    } else {
                        String::new()
                    };
                    Ok(Some((path, change, message)))
                })
                .await;
            _ = reader.update(cx, |r, c| {
                r.loading = false;
                match result {
                    Ok(None) => r.status = locale.text("meeting-spelling-missing").into(),
                    Err(error) => r.status = error.to_string(),
                    Ok(Some((path, change, message))) => {
                        if r.local_path.as_ref() == Some(&path)
                            && r.notebook.as_ref().is_some_and(|b| {
                                b.active_version == change.notebook.active_version
                                    && b.id == change.notebook.id
                            })
                        {
                            r.meeting_spelling = None;
                            r.recap_selection = None;
                            r.overview_preview = None;
                            r.refresh_minutes_projection(&change.notebook);
                            r.notebook = Some(change.notebook);
                            r.refresh_transcript_selection(c);
                            r.load_spelling_hints(c);
                            r.status = format!(
                                "{} {message} {}",
                                locale.text("meeting-spelling-saved"),
                                change.warning.unwrap_or_default()
                            );
                        }
                    }
                }
                c.notify();
            });
        })
        .detach();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn a_reviewed_spelling_survives_reopening_and_applies_to_the_next_meeting() {
        use sonafolio_assistant::{ModelRef, SummaryVersion};
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path();
        let original = "Present Polariss on Thursday.";
        let edited = "Present Polaris on Thursday.";
        SummaryStore::append(
            path,
            SummaryVersion {
                id: "s1".into(),
                created_at: "2026-01-01T10:00:00Z".into(),
                source_transcript_version: "v1".into(),
                model: ModelRef {
                    file: "qa".into(),
                    sha256: "0".repeat(64),
                    backend: "cpu".into(),
                },
                prompt_version: 1,
                content_markdown: original.into(),
                stale: false,
                cuda_fell_to_cpu: false,
                requested_language: None,
                source_language: None,
                revised_from: None,
            },
        )
        .unwrap();
        let saved = SummaryStore::save_review(path, "s1", original, edited).unwrap();
        let request = single_edit(&saved[0].content_markdown, &saved[1].content_markdown).unwrap();
        let file = path.join("vocabulary.json");
        VocabularyStore::new(file.clone())
            .update(|v| learning::merge(v, &[request]))
            .unwrap();
        let vocabulary = VocabularyStore::new(file).load().unwrap();
        let rules = vocabulary::Corrections::with_global(Some(&vocabulary), &[]);
        assert_eq!(rules.apply("Polariss demo"), "Polaris demo");
        assert_eq!(rules.apply("Polarissimo"), "Polarissimo");
        assert_eq!(vocabulary.preferred_terms, ["Polaris"]);
        assert_eq!(
            SummaryStore::load(path).unwrap()[0].content_markdown,
            original
        );
    }

    #[test]
    fn only_a_single_spelling_change_is_learned() {
        let prefix = "Existing paragraph\n".repeat(900);
        let change = single_edit(
            &format!("{prefix}Discuss Sona folio."),
            &format!("{prefix}Discuss Sonafolio."),
        )
        .unwrap();
        assert_eq!(change.correct, "Sonafolio");
        assert!(!change.prompt_only);
        assert!(single_edit("Sona folio", "Sonafolio is ready").is_none());
        assert!(single_edit("Original", "Original\nNew paragraph").is_none());
        assert!(single_edit("Colour\nColour", "Color\nColor").is_none());
        assert!(single_edit("bill", "Bill").unwrap().prompt_only);
    }
}
