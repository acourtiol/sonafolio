use super::{
    COMPLETE, GenerationContext, MAX_CONTEXT, SummaryError, SummaryPhase, SummaryProgress,
    SummaryRuntime, check, evidence::format_stamp, inference, input_budget, language_instruction,
    run_complete_checked, sha256_file, timestamp_now, writing,
};
use sha2::{Digest, Sha256};
use sonafolio_notebook::{Notebook, NotebookAnnotations, NotebookDraft};
use std::{
    path::Path,
    sync::{Arc, atomic::AtomicBool},
    time::Instant,
};

pub struct DraftRequest<'a> {
    pub session_dir: &'a Path,
    pub notebook: &'a Notebook,
    pub requested_language: Option<&'a str>,
    pub model_path: &'a Path,
    pub model_sha256: Option<&'a str>,
    pub model_context: u32,
    pub template: RecapTemplate,
    /// Section headings from the most recent recap in the same recurring series.
    pub previous_structure: &'a [String],
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum RecapTemplate {
    #[default]
    Default,
    OneToOne,
    ProjectSync,
    Interview,
}

impl RecapTemplate {
    pub fn key(self) -> &'static str {
        match self {
            Self::Default => "default",
            Self::OneToOne => "one-to-one",
            Self::ProjectSync => "project-sync",
            Self::Interview => "interview",
        }
    }

    pub fn from_key(key: &str) -> Option<Self> {
        match key {
            "default" => Some(Self::Default),
            "one-to-one" => Some(Self::OneToOne),
            "project-sync" => Some(Self::ProjectSync),
            "interview" => Some(Self::Interview),
            _ => None,
        }
    }

    fn instruction(self) -> &'static str {
        match self {
            Self::Default => "",
            Self::OneToOne => {
                " Structure this as a one-to-one recap. Cover progress, challenges, feedback, and agreed follow-ups. Attribute statements only when the transcript supports the speaker."
            }
            Self::ProjectSync => {
                " Structure this as a project sync. Cover status, decisions, risks or blockers, dependencies, owners, and next milestones. Separate confirmed commitments from suggestions."
            }
            Self::Interview => {
                " Structure this as an interview recap. Summarize the topics, questions, evidence in the answers, and agreed next steps. Do not infer a rating or recommendation."
            }
        }
    }
}

pub fn generate_and_append(
    request: DraftRequest<'_>,
    runtime: &SummaryRuntime,
    cancel: Arc<AtomicBool>,
    mut progress: impl FnMut(SummaryPhase),
) -> Result<NotebookDraft, SummaryError> {
    generate_and_append_inner(request, runtime, cancel, &mut progress, false)
}

/// Generate a recap that can be recognized and deduplicated after an app restart.
pub fn generate_automatic_and_append(
    request: DraftRequest<'_>,
    runtime: &SummaryRuntime,
    cancel: Arc<AtomicBool>,
    mut progress: impl FnMut(SummaryPhase),
) -> Result<NotebookDraft, SummaryError> {
    generate_and_append_inner(request, runtime, cancel, &mut progress, true)
}

pub fn has_automatic_draft(session_dir: &Path, version_id: &str) -> Result<bool, SummaryError> {
    let annotations = Notebook::read_annotations(session_dir)?;
    Ok(annotations.drafts.iter().any(|draft| {
        draft
            .extra
            .get("sonafolioAutomaticVersion")
            .and_then(|value| value.as_str())
            == Some(version_id)
    }))
}

pub(super) fn generate_and_append_inner(
    request: DraftRequest<'_>,
    runtime: &SummaryRuntime,
    cancel: Arc<AtomicBool>,
    progress: &mut impl FnMut(SummaryPhase),
    automatic: bool,
) -> Result<NotebookDraft, SummaryError> {
    let started = Instant::now();
    check(&cancel, started, runtime.job_timeout)?;
    if !request.model_path.is_file() || !runtime.has_local_executable() {
        return Err(SummaryError::Invalid(
            "Choose a local assistant engine and model first.".into(),
        ));
    }
    let book = request.notebook;
    let source_language = (!book.language.trim().is_empty()).then_some(book.language.as_str());
    let language = language_instruction(request.requested_language, source_language)?;
    let context = (request.model_context as usize).clamp(4096, MAX_CONTEXT);
    let output_tokens = (context / 4).min(1600);
    progress(SummaryPhase::ReadingTranscript);
    let annotations = Notebook::read_annotations(request.session_dir)?;
    let spelling = super::terminology::guidance(
        sonafolio_notebook::vocabulary::session_library(request.session_dir),
        &book.matter_ids,
        book.transcript
            .iter()
            .filter(|r| !r.marker)
            .map(|r| r.text.as_str())
            .chain([annotations.notes.as_str()])
            .chain(annotations.entries.iter().map(|e| e.text.as_str()))
            .chain(
                annotations
                    .slides
                    .iter()
                    .filter_map(|s| s.ocr_text.as_deref()),
            ),
    );
    let language = format!("{language}{spelling}");
    let evidence = prepare(
        book,
        &annotations,
        &language,
        context,
        output_tokens,
        request.template,
        request.previous_structure,
    )?;
    if let Some(expected) = request.model_sha256 {
        let actual = sha256_file(request.model_path, &cancel, started, runtime.job_timeout)?;
        if !actual.eq_ignore_ascii_case(expected) {
            return Err(SummaryError::Invalid(
                "The selected assistant model does not match the catalog download.".into(),
            ));
        }
    }

    progress(SummaryPhase::Generating);
    let mut generation_progress = |event: SummaryProgress<'_>| {
        if let SummaryProgress::Phase(phase) = event {
            progress(phase);
        }
    };
    let mut generation = GenerationContext {
        job: inference::Job::new(runtime),
        model: request.model_path,
        cancel: &cancel,
        started,
        progress: &mut generation_progress,
        incomplete_message: "The model could not finish a recap with valid source times. No revision was saved.",
    };
    let result = run_complete_checked(
        &mut generation,
        &evidence.prompt,
        context,
        output_tokens,
        false,
        |text| evidence.has_valid_times(text),
    )?;
    check(&cancel, started, runtime.job_timeout)?;
    let mut extra: std::collections::BTreeMap<String, serde_json::Value> = Default::default();
    extra.insert(
        "sonafolioRecapTemplate".to_owned(),
        serde_json::Value::String(request.template.key().to_owned()),
    );
    if request.template == RecapTemplate::Default && !request.previous_structure.is_empty() {
        extra.insert(
            "sonafolioSeriesOutline".to_owned(),
            serde_json::Value::Bool(true),
        );
    }
    if automatic {
        extra.insert(
            "sonafolioAutomaticVersion".to_owned(),
            serde_json::Value::String(book.active_version.clone()),
        );
    }
    let draft = NotebookDraft {
        id: uuid::Uuid::new_v4().to_string(),
        created_utc: timestamp_now(),
        version_id: book.active_version.clone(),
        input_hash: hex::encode_upper(
            Sha256::new()
                .chain_update(writing::SYSTEM)
                .chain_update([0])
                .chain_update(evidence.prompt)
                .finalize(),
        ),
        model: inference::model_file(request.model_path),
        backend: result.backend.into(),
        text: result.transcript,
        included: evidence.included,
        total: evidence.total,
        excerpted: evidence.excerpted,
        requested_language: request.requested_language.map(str::to_owned),
        source_language: source_language.map(str::to_owned),
        extra,
    };
    if automatic {
        Notebook::append_automatic_draft_if_absent(
            request.session_dir,
            &draft,
            &book.active_version,
        )?;
    } else {
        Notebook::append_draft(request.session_dir, &draft)?;
    }
    Ok(draft)
}

struct Evidence {
    prompt: String,
    included: usize,
    total: usize,
    excerpted: bool,
    times: Vec<String>,
    require_time: bool,
}

impl Evidence {
    fn has_valid_times(&self, text: &str) -> bool {
        let mut found = false;
        let valid = text
            .split('[')
            .skip(1)
            .filter_map(|s| s.split_once(']'))
            .all(|(label, _)| {
                let parts: Vec<_> = label.split(':').collect();
                if parts.len() != 3
                    || !parts
                        .iter()
                        .all(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
                {
                    return true;
                }
                found = true;
                self.times.iter().any(|time| time == label)
            });
        valid && (found || !self.require_time)
    }
}

fn prepare(
    book: &Notebook,
    annotations: &NotebookAnnotations,
    language: &str,
    context: usize,
    output_tokens: usize,
    template: RecapTemplate,
    previous_structure: &[String],
) -> Result<Evidence, SummaryError> {
    let structure = if template != RecapTemplate::Default || previous_structure.is_empty() {
        String::new()
    } else {
        format!(
            " For this recurring meeting, treat the previous section headings as a layout reference and reuse relevant headings in their prior order where appropriate. Translate them to the requested language as needed. Do not copy previous meeting content. Previous recap headings (JSON data): {}\n",
            serde_json::to_string(previous_structure).map_err(std::io::Error::other)?
        )
    };
    let template_instruction = template.instruction();
    let prefix = format!(
        "{}\n{}\n{language}\nWrite the finished recap as Markdown.{template_instruction}{structure} Finish with this exact final line: {COMPLETE}\n\nMy notes\n",
        writing::RECAP,
        writing::STYLE
    );
    let evidence_heading = "\n\nMeeting evidence\n";
    let mut lines: Vec<_> = book
        .transcript
        .iter()
        .filter(|row| !row.marker && !row.text.trim().is_empty())
        .map(|row| {
            (
                row.start_ms,
                false,
                format!("Speech · {} · {}", row.label, row.text),
            )
        })
        .chain(annotations.entries.iter().map(|entry| {
            let label = if entry.kind == "Action" {
                let status = if entry.completed() {
                    "completed"
                } else {
                    "open"
                };
                format!(
                    "Action ({status}, owner: {})",
                    entry.owner().unwrap_or("unassigned")
                )
            } else {
                entry.kind.clone()
            };
            (entry.elapsed_ms, true, format!("{label} · {}", entry.text))
        }))
        .chain(annotations.slides.iter().filter_map(|slide| {
            let text = slide
                .ocr_text
                .as_deref()
                .filter(|text| !text.trim().is_empty())?;
            Some((slide.elapsed_ms, true, format!("Slide text · {text}")))
        }))
        .collect();
    let notes = annotations.notes.trim().replace(COMPLETE, "");
    let total = lines.len();
    if total == 0 && notes.is_empty() {
        return Err(SummaryError::Invalid(
            "Add notes or record speech before drafting a recap.".into(),
        ));
    }
    lines.sort_by_key(|(at_ms, _, _)| *at_ms);
    let coverage = "Sources are excerpted across the meeting.\n";
    let budget = input_budget(context, output_tokens)
        .saturating_sub(prefix.len() + evidence_heading.len() + coverage.len());
    let note_limit = if lines.is_empty() { budget } else { budget / 2 };
    let mut excerpted = notes.len() > note_limit;
    let notes = if excerpted {
        let half = note_limit.saturating_sub(7) / 2;
        format!("{}\n[…]\n{}", truncate(&notes, half), suffix(&notes, half))
    } else {
        notes
    };
    let evidence_budget = budget.saturating_sub(notes.len());
    let lines: Vec<_> = lines
        .into_iter()
        .map(|(at_ms, marked, line)| {
            let time = format_stamp(at_ms);
            let text = line.replace(COMPLETE, "");
            (format!("[{time}] {text}"), marked, time)
        })
        .collect();
    let fits = lines
        .iter()
        .map(|(line, _, _)| line.len().saturating_add(1))
        .sum::<usize>()
        <= evidence_budget;
    let selected: Vec<usize> = if fits {
        (0..lines.len()).collect()
    } else {
        excerpted = true;
        // Estimate a useful excerpt length without letting one large slide crowd out speech.
        let typical = lines
            .iter()
            .map(|(line, _, _)| (line.len() + 1).min(256))
            .sum::<usize>()
            .div_ceil(lines.len());
        let count = lines.len().min((evidence_budget / typical).max(2));
        // Keep marked moments and slide evidence even when many short speech rows surround them.
        let mut chosen = std::collections::BTreeSet::from([0, lines.len() - 1]);
        let marked: Vec<_> = (1..lines.len().saturating_sub(1))
            .filter(|&i| lines[i].1)
            .collect();
        for i in super::spread_indices(marked.len(), count.saturating_sub(2) / 2) {
            chosen.insert(marked[i]);
        }
        let remaining: Vec<_> = (0..lines.len()).filter(|i| !chosen.contains(i)).collect();
        for i in super::spread_indices(remaining.len(), count.saturating_sub(chosen.len())) {
            chosen.insert(remaining[i]);
        }
        chosen.into_iter().collect()
    };
    let limit = if fits {
        usize::MAX
    } else {
        // Redistribute space left by short rows among the longer excerpts.
        let mut lengths: Vec<_> = selected.iter().map(|&i| lines[i].0.len()).collect();
        lengths.sort_unstable();
        let mut available = evidence_budget.saturating_sub(lengths.len());
        let mut limit = usize::MAX;
        for (index, &len) in lengths.iter().enumerate() {
            let share = available / (lengths.len() - index);
            if len > share {
                limit = share;
                break;
            }
            available -= len;
        }
        limit
    };
    let body = selected
        .iter()
        .map(|&i| truncate(&lines[i].0, limit))
        .collect::<Vec<_>>()
        .join("\n");
    let coverage = if excerpted { coverage } else { "" };
    Ok(Evidence {
        prompt: format!("{prefix}{notes}{evidence_heading}{coverage}{body}"),
        included: selected.len(),
        total,
        excerpted,
        times: selected.iter().map(|&i| lines[i].2.clone()).collect(),
        require_time: notes.is_empty() && !selected.is_empty(),
    })
}

fn truncate(text: &str, bytes: usize) -> &str {
    &text[..text.floor_char_boundary(bytes)]
}

fn suffix(text: &str, bytes: usize) -> &str {
    &text[text.ceil_char_boundary(text.len().saturating_sub(bytes))..]
}

#[cfg(test)]
mod tests {
    use super::*;
    use sonafolio_notebook::{NotebookMoment, NotebookSlide};
    use std::fs;

    #[test]
    fn recap_keeps_evidence_from_the_start_and_end_of_a_long_meeting() {
        let session = tempfile::tempdir().unwrap();
        fs::write(session.path().join("session.json"), r#"{"schemaVersion":4,"id":"recap","activeVersion":"v1","endedAtUtc":"2026-12-01T10:00:20Z"}"#).unwrap();
        fs::write(session.path().join("transcript.jsonl"), "").unwrap();
        let notebook = Notebook::open(session.path()).unwrap();
        let annotations = NotebookAnnotations {
            notes: format!("Ouverture {} clôture", "échéance ".repeat(2000)),
            entries: (1..=90)
                .map(|index| NotebookMoment {
                    elapsed_ms: index * 1000,
                    kind: "Decision".into(),
                    text: format!("Décision {index} {}", "à confirmer ".repeat(13)),
                    ..Default::default()
                })
                .collect(),
            slides: vec![NotebookSlide {
                elapsed_ms: 99_000,
                ocr_text: Some("Livraison confirmée".into()),
                ..Default::default()
            }],
            ..Default::default()
        };
        let evidence = prepare(
            &notebook,
            &annotations,
            "Write in French.",
            4096,
            1024,
            RecapTemplate::Default,
            &[],
        )
        .unwrap();
        assert!(evidence.excerpted);
        assert_eq!(evidence.total, 91);
        assert!((2..evidence.total).contains(&evidence.included));
        assert!(evidence.prompt.contains("Ouverture"));
        assert!(evidence.prompt.contains("clôture"));
        assert!(evidence.prompt.contains("[00:00:01] Decision · Décision 1"));
        assert!(
            evidence
                .prompt
                .contains("[00:01:39] Slide text · Livraison confirmée")
        );
        assert!(evidence.prompt.len() <= (4096 * 4 / 5 - 1024) * 2);
    }

    #[test]
    fn recurring_recap_reuses_prior_headings_without_passing_prior_meeting_content() {
        let session = tempfile::tempdir().unwrap();
        fs::write(
            session.path().join("session.json"),
            r#"{"schemaVersion":4,"id":"recap-next","activeVersion":"v1","endedAtUtc":"2026-12-01T10:00:20Z"}"#,
        )
        .unwrap();
        fs::write(session.path().join("transcript.jsonl"), "").unwrap();
        let notebook = Notebook::open(session.path()).unwrap();
        let annotations = NotebookAnnotations {
            notes: "Current meeting notes.".into(),
            ..Default::default()
        };
        let structure = vec!["Decisions".to_owned(), "Actions".to_owned()];
        let evidence = prepare(
            &notebook,
            &annotations,
            "English",
            4096,
            1024,
            RecapTemplate::Default,
            &structure,
        )
        .unwrap();
        assert!(
            evidence
                .prompt
                .contains("section headings as a layout reference")
        );
        assert!(evidence.prompt.contains("[\"Decisions\",\"Actions\"]"));
        assert!(!evidence.prompt.contains("Prior meeting private details"));
    }

    #[test]
    fn recap_templates_have_stable_keys_and_specific_guidance() {
        for (template, key, guidance) in [
            (RecapTemplate::Default, "default", None),
            (
                RecapTemplate::OneToOne,
                "one-to-one",
                Some("one-to-one recap"),
            ),
            (
                RecapTemplate::ProjectSync,
                "project-sync",
                Some("project sync"),
            ),
            (
                RecapTemplate::Interview,
                "interview",
                Some("Do not infer a rating or recommendation."),
            ),
        ] {
            assert_eq!(RecapTemplate::from_key(key), Some(template));
            assert_eq!(template.key(), key);
            if let Some(guidance) = guidance {
                assert!(template.instruction().contains(guidance));
            }
        }
        assert_eq!(RecapTemplate::from_key("other"), None);
    }

    #[test]
    fn selected_template_replaces_recurring_default_structure() {
        let session = tempfile::tempdir().unwrap();
        fs::write(
            session.path().join("session.json"),
            r#"{"schemaVersion":4,"id":"recap-template","activeVersion":"v1","endedAtUtc":"2026-12-01T10:00:20Z"}"#,
        )
        .unwrap();
        fs::write(session.path().join("transcript.jsonl"), "").unwrap();
        let notebook = Notebook::open(session.path()).unwrap();
        let annotations = NotebookAnnotations {
            notes: "Current interview.".into(),
            ..NotebookAnnotations::default()
        };
        let previous = vec!["Old heading".to_owned()];
        let evidence = prepare(
            &notebook,
            &annotations,
            "English",
            4096,
            1024,
            RecapTemplate::Interview,
            &previous,
        )
        .unwrap();
        assert!(
            evidence
                .prompt
                .contains("Structure this as an interview recap.")
        );
        assert!(!evidence.prompt.contains("Old heading"));
    }

    #[test]
    fn a_marked_action_in_the_middle_retains_its_owner_status_and_source() {
        let session = tempfile::tempdir().unwrap();
        fs::write(
            session.path().join("session.json"),
            r#"{"schemaVersion":4,"id":"atlas","activeVersion":"v1","endedAtUtc":"2026-06-08T10:01:00Z"}"#,
        )
        .unwrap();
        let rows = (0..1000).map(|i| serde_json::json!({
            "seq": i, "kind": "segment", "source":"Local", "startMs": i * 1000, "endMs": i * 1000 + 500,
            "text":"A transcript row with repeated background information. ".repeat(4)
        }).to_string()).collect::<Vec<_>>().join("\n");
        fs::write(session.path().join("transcript.jsonl"), rows).unwrap();
        let book = Notebook::open(session.path()).unwrap();
        let annotations = NotebookAnnotations {
            entries: vec![serde_json::from_value(serde_json::json!({
                "kind":"Action", "elapsedMs": 37300, "text":"Send quote", "owner":"Nora", "completed":true
            })).unwrap()], ..Default::default()
        };
        let evidence = prepare(
            &book,
            &annotations,
            "English",
            4096,
            1024,
            RecapTemplate::Default,
            &[],
        )
        .unwrap();
        assert!(evidence.excerpted && evidence.included < evidence.total);
        assert!(
            evidence
                .prompt
                .contains("[00:00:37] Action (completed, owner: Nora) · Send quote")
        );
        assert!(evidence.has_valid_times("Nora sent it [00:00:37]."));
        assert!(!evidence.has_valid_times("Nora sent it [11:11:11]."));
        assert!(!evidence.has_valid_times("Nora sent it."));
        assert!(evidence.prompt.len() <= input_budget(4096, 1024));
        let with_context = |context| {
            prepare(
                &book,
                &annotations,
                "English",
                context,
                1024,
                RecapTemplate::Default,
                &[],
            )
            .unwrap()
        };
        let short = with_context(8192);
        let long = with_context(32768);
        assert!(long.excerpted && long.included > 150 && long.included > short.included * 3);
        assert!(long.prompt.len() <= input_budget(32768, 1024));
        for expected in ["[00:00:00]", "Send quote", "[00:16:39]"] {
            assert!(long.prompt.contains(expected));
        }
    }
}
