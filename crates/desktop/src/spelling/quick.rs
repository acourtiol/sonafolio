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
            .child(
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
                    .child("→")
                    .child(div().flex_1().min_w_0().child(self.to.clone())),
            )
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

    pub(crate) fn rule(
        &self,
        cx: &gpui::App,
    ) -> Result<(LearningRequest, vocabulary::Corrections), String> {
        let request = LearningRequest {
            heard: self.from.read(cx).value().trim().to_owned(),
            correct: self.to.read(cx).value().trim().to_owned(),
            prompt_only: false,
            replace_existing: false,
        };
        let vocab = learning::merge(&MatterVocabulary::default(), std::slice::from_ref(&request))
            .map_err(|_| {
            language(cx)
                .text("enter-a-spelling-and-its-correction-of")
                .to_owned()
        })?;
        if request.heard == request.correct {
            return Err(language(cx).text("vocab-correction-required").into());
        }
        Ok((
            request,
            vocabulary::Corrections::with_global(Some(&vocab), &[]),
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
    VocabularyStore::local()?
        .update(|current| learning::merge(current, std::slice::from_ref(request)))?;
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
