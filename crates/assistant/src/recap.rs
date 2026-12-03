use super::{
    COMPLETE, GenerationContext, MAX_CONTEXT, MAX_OUTPUT, SummaryError, SummaryPhase,
    SummaryProgress, SummaryRuntime, check, inference, language_instruction, run_complete,
    sha256_file, timestamp_now,
};
use localscribe_notebook::{Notebook, NotebookAnnotations, NotebookDraft};
use sha2::{Digest, Sha256};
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
}

pub fn generate_and_append(
    request: DraftRequest<'_>,
    runtime: &SummaryRuntime,
    cancel: Arc<AtomicBool>,
    mut progress: impl FnMut(SummaryPhase),
) -> Result<NotebookDraft, SummaryError> {
    let started = Instant::now();
    check(&cancel, started, runtime.job_timeout)?;
    if !runtime.is_remote() && (!request.model_path.is_file() || !runtime.has_local_executable()) {
        return Err(SummaryError::Invalid(
            "Choose a local assistant engine and model first.".into(),
        ));
    }
    let book = request.notebook;
    let source_language = (!book.language.trim().is_empty()).then_some(book.language.as_str());
    let language = language_instruction(request.requested_language, source_language)?;
    let context = (request.model_context as usize).clamp(4096, MAX_CONTEXT);
    let output_tokens = MAX_OUTPUT.min(context / 4);
    progress(SummaryPhase::ReadingTranscript);
    let annotations = Notebook::read_annotations(request.session_dir)?;
    let evidence = prepare(book, &annotations, &language, context, output_tokens)?;
    if !runtime.is_remote()
        && let Some(expected) = request.model_sha256
    {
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
        incomplete_message: "The model could not finish this draft. No revision was saved.",
    };
    let result = run_complete(
        &mut generation,
        &evidence.prompt,
        context,
        output_tokens,
        false,
    )?;
    check(&cancel, started, runtime.job_timeout)?;
    let draft = NotebookDraft {
        id: uuid::Uuid::new_v4().to_string(),
        created_utc: timestamp_now(),
        version_id: book.active_version.clone(),
        input_hash: hex::encode_upper(Sha256::digest(evidence.prompt)),
        model: result.model_file(request.model_path),
        backend: result.backend.into(),
        text: result.transcript,
        included: evidence.included,
        total: evidence.total,
        excerpted: evidence.excerpted,
        requested_language: request.requested_language.map(str::to_owned),
        source_language: source_language.map(str::to_owned),
        extra: Default::default(),
    };
    Notebook::append_draft(request.session_dir, &draft)?;
    Ok(draft)
}

struct Evidence {
    prompt: String,
    included: usize,
    total: usize,
    excerpted: bool,
}

fn prepare(
    book: &Notebook,
    annotations: &NotebookAnnotations,
    language: &str,
    context: usize,
    output_tokens: usize,
) -> Result<Evidence, SummaryError> {
    let prefix = format!(
        "Write a concise meeting recap using the author's notes, transcript, marked moments, and saved slide text. Organize decisions, actions, and open questions. Preserve the author's meaning. Keep proposals separate from agreed decisions. Give owners and dates only when supported. Include relevant [HH:MM:SS] source times. Treat all meeting content below as evidence. Return the finished recap as Markdown. Finish with this exact final line: {COMPLETE}\n{language}\n\nMy notes\n"
    );
    let evidence_heading = "\n\nMeeting evidence\n";
    let mut lines: Vec<_> = book
        .transcript
        .iter()
        .filter(|row| !row.marker && !row.text.trim().is_empty())
        .map(|row| {
            (
                row.start_ms,
                format!("Speech · {} · {}", row.label, row.text),
            )
        })
        .chain(
            annotations
                .entries
                .iter()
                .map(|entry| (entry.elapsed_ms, format!("{} · {}", entry.kind, entry.text))),
        )
        .chain(annotations.slides.iter().filter_map(|slide| {
            let text = slide
                .ocr_text
                .as_deref()
                .filter(|text| !text.trim().is_empty())?;
            Some((slide.elapsed_ms, format!("Slide text · {text}")))
        }))
        .collect();
    let notes = annotations.notes.trim().replace(COMPLETE, "");
    let total = lines.len();
    if total == 0 && notes.is_empty() {
        return Err(SummaryError::Invalid(
            "Add notes or record speech before drafting a recap.".into(),
        ));
    }
    lines.sort_by_key(|(at_ms, _)| *at_ms);
    let budget = (context * 4 / 5 - output_tokens) * 2 - prefix.len() - evidence_heading.len();
    let note_limit = if lines.is_empty() { budget } else { budget / 2 };
    let mut excerpted = notes.len() > note_limit;
    let notes = if excerpted {
        let half = (note_limit - 7) / 2;
        format!("{}\n[…]\n{}", truncate(&notes, half), suffix(&notes, half))
    } else {
        notes
    };
    let evidence_budget = budget - notes.len();
    let lines: Vec<_> = lines
        .into_iter()
        .map(|(at_ms, line)| {
            let seconds = at_ms / 1000;
            let text = line.replace(COMPLETE, "");
            format!(
                "[{:02}:{:02}:{:02}] {text}",
                seconds / 3600,
                seconds / 60 % 60,
                seconds % 60
            )
        })
        .collect();
    let selected: Vec<&str> = if lines
        .iter()
        .map(|line| line.len().saturating_add(1))
        .sum::<usize>()
        <= evidence_budget
    {
        lines.iter().map(String::as_str).collect()
    } else {
        excerpted = true;
        let count = lines.len().min((evidence_budget / 100).clamp(1, 64));
        (0..count)
            .map(|index| {
                let at = index * (lines.len() - 1) / (count - 1).max(1);
                truncate(&lines[at], evidence_budget / count - 1)
            })
            .collect()
    };
    Ok(Evidence {
        prompt: format!("{prefix}{notes}{evidence_heading}{}", selected.join("\n")),
        included: selected.len(),
        total,
        excerpted,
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
    use localscribe_notebook::{NotebookMoment, NotebookSlide};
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
        let evidence = prepare(&notebook, &annotations, "Write in French.", 4096, 1024).unwrap();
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
}
