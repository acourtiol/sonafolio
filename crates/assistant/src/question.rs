use crate::{
    SummaryError, SummaryRuntime,
    chat_store::{
        AnswerLine, ChatLog, ChatStore, ChatThread, ChatTurn, EvidenceReference, RecapUpdate,
        TranscriptCoverage,
    },
    check,
    evidence::{
        EvidenceContext, EvidenceSource, build_question_contexts, resolve_evidence,
        sanitize_marker_text,
    },
    extract_cli_response,
    inference::{self, PreviewMarkers, Prompt},
    sha256_file,
};
use localscribe_library_index::RankedPassage;
use localscribe_notebook::Notebook;
use std::{path::Path, sync::atomic::AtomicBool, time::Instant};
use time::{OffsetDateTime, format_description::well_known::Rfc3339};
use uuid::Uuid;

mod parts;

const PROMPT_VERSION: &str = "rust-qa-5";
const BEGIN: &str = "<!-- LOCALSCRIBE_ANSWER_START -->";
const END: &str = "<!-- LOCALSCRIBE_ANSWER_COMPLETE -->";
const NO_EVIDENCE: &str = "[NO_EVIDENCE]";
const MAX_ANSWER: usize = 1024;

pub struct QuestionRequest<'a> {
    pub scope_dir: &'a Path,
    pub notebooks: &'a [Notebook],
    pub unavailable_session_ids: &'a [String],
    pub thread_id: Option<&'a str>,
    pub question: &'a str,
    pub model_path: &'a Path,
    pub model_sha256: Option<&'a str>,
    pub model_context: u32,
}

pub enum QuestionProgress<'a> {
    Phase(QuestionPhase),
    Preview(&'a str),
}

#[derive(Clone, Copy, Default)]
pub struct RetrievalCoverage<'a> {
    pub omitted_session_ids: &'a [String],
    pub searched_session_ids: &'a [String],
    /// Local display label when a library question explicitly named one collection.
    pub searched_collection: Option<&'a str>,
    /// Pre-shortlist query after prior typed citations were revalidated in the authorized scope.
    pub prepared_query: Option<&'a str>,
}

#[derive(Clone, Debug, Default)]
pub struct FollowUpHints {
    pub query: String,
    pub references: Vec<EvidenceReference>,
}

/// Bound follow-up expansion to recent user questions and verified typed anchors only.
pub fn follow_up_hints(question: &str, thread: Option<&ChatThread>) -> FollowUpHints {
    let mut hints = FollowUpHints {
        query: question.to_owned(),
        references: Vec::new(),
    };
    if question.split_whitespace().count() > 9 {
        return hints;
    }
    let Some(thread) = thread else {
        return hints;
    };
    let mut remaining = 1200usize.saturating_sub(hints.query.len());
    for turn in thread.turns.iter().rev().take(2) {
        if remaining <= 1 {
            break;
        }
        let prior_question = truncate(&turn.question, remaining.min(300));
        if !prior_question.is_empty() {
            hints.query.push(' ');
            hints.query.push_str(prior_question);
            remaining = remaining.saturating_sub(prior_question.len() + 1);
        }
        for reference in turn
            .lines
            .iter()
            .filter(|line| !line.unverifiable)
            .flat_map(|line| &line.chips)
            .filter(|chip| chip.verified)
            .filter_map(|chip| chip.evidence.as_ref())
        {
            if hints.references.len() == 4 {
                break;
            }
            if !hints.references.iter().any(|existing| {
                existing.session_id == reference.session_id
                    && existing.version_id == reference.version_id
                    && existing.source_kind == reference.source_kind
                    && existing.source_id == reference.source_id
                    && existing.seq == reference.seq
                    && existing.part_index == reference.part_index
                    && existing.insertion_id == reference.insertion_id
            }) {
                hints.references.push(reference.clone());
            }
        }
    }
    hints
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum QuestionPhase {
    FindingEvidence,
    CheckingModel,
    Answering,
    SwitchingEngine,
    Retrying,
    CheckingQuotes,
}

/// Answer a question from the currently projected transcript and commit only a completed answer.
pub fn answer(
    request: QuestionRequest<'_>,
    runtime: &SummaryRuntime,
    cancelled: &AtomicBool,
    progress: impl FnMut(QuestionProgress<'_>),
) -> Result<(ChatLog, String), SummaryError> {
    answer_with_retrieval(request, &[], &[], runtime, cancelled, progress)
}

/// Answer from the current transcript and notebook annotation passages. Search results guide
/// selection only after their anchors match the supplied current-source projections.
pub fn answer_with_retrieval(
    request: QuestionRequest<'_>,
    sources: &[EvidenceSource],
    ranked: &[RankedPassage],
    runtime: &SummaryRuntime,
    cancelled: &AtomicBool,
    progress: impl FnMut(QuestionProgress<'_>),
) -> Result<(ChatLog, String), SummaryError> {
    answer_with_retrieval_coverage(
        request,
        sources,
        ranked,
        RetrievalCoverage::default(),
        runtime,
        cancelled,
        progress,
    )
}

/// Answer with scoped retrieval metadata for honest searched/supplied coverage reporting.
pub fn answer_with_retrieval_coverage(
    request: QuestionRequest<'_>,
    sources: &[EvidenceSource],
    ranked: &[RankedPassage],
    coverage: RetrievalCoverage<'_>,
    runtime: &SummaryRuntime,
    cancelled: &AtomicBool,
    mut progress: impl FnMut(QuestionProgress<'_>),
) -> Result<(ChatLog, String), SummaryError> {
    let started = Instant::now();
    check(cancelled, started, runtime.job_timeout)?;
    let question = request.question.trim();
    let context = request.model_context.clamp(2048, 65536) as usize;
    let output_tokens = MAX_ANSWER.min(context / 6);
    if question.is_empty() || question.len() > context / 3 {
        return Err(SummaryError::Invalid(
            "Enter a question that fits the assistant's context.".into(),
        ));
    }
    if !runtime.is_remote() && (!runtime.has_local_executable() || !request.model_path.is_file()) {
        return Err(SummaryError::Invalid(
            "Choose a local assistant engine and model first.".into(),
        ));
    }

    progress(QuestionProgress::Phase(QuestionPhase::FindingEvidence));
    let log = ChatStore::load(request.scope_dir)?;
    let thread = if let Some(id) = request.thread_id {
        let thread = log
            .chats
            .iter()
            .find(|thread| thread.id == id)
            .ok_or_else(|| {
                SummaryError::Invalid("This conversation has been moved or removed.".into())
            })?;
        if thread.archived {
            return Err(SummaryError::Invalid(
                "Restore this conversation before asking a question.".into(),
            ));
        }
        Some(thread)
    } else {
        log.chats.iter().find(|thread| !thread.archived)
    };
    let expected_last = thread
        .and_then(|thread| thread.turns.last())
        .map(|turn| turn.id.as_str());
    let retrieval = retrieval_query_with_sources(
        question,
        thread,
        request.notebooks,
        sources,
        coverage.prepared_query,
        !runtime.is_remote(),
    );
    // Most supported tokenizers produce fewer tokens than UTF-8 bytes. Leave room
    // for the chat template, special tokens, and the complete generated answer.
    let prompt_budget = context.saturating_sub(output_tokens + 128 + crate::writing::SYSTEM.len());
    let history_budget = thread.map_or(0, |_| (prompt_budget / 4).min(3000));
    let (history, recap) = history_for(thread, history_budget);
    let parts = parts::requested(question);
    let draft_question = parts::prompt_question(question, &parts, None);
    let framing = [false, true].map(|retry| {
        answer_prompt(
            question,
            !parts.is_empty(),
            sources.is_empty(),
            &draft_question,
            &history,
            "",
            retry,
        )
        .len()
    });
    let focus_parts = if runtime.is_remote() {
        Vec::new()
    } else {
        parts
            .iter()
            .map(|&part| (part, parts::requested_source(part)))
            .collect()
    };
    let citation_reminder = if !focus_parts.is_empty()
        && question_language(question).is_some_and(|(cue, _)| cue.starts_with("Répondez"))
    {
        "\nPour chaque partie, donnez la réponse en français puis une citation exacte entre guillemets, suivie de sa référence."
    } else {
        "\nFor each part, write the answer, then the exact words in quotation marks, then the source ID."
    };
    let reminder_bytes = if focus_parts.iter().any(|(_, kind)| kind.is_some()) {
        citation_reminder.len()
    } else {
        0
    };
    let evidence_budget = prompt_budget.saturating_sub(
        framing[0].max(framing[1]) + parts::hint_budget(question, &parts) + reminder_bytes,
    );
    let (broad, focused) = build_question_contexts(
        &retrieval,
        request.notebooks,
        sources,
        ranked,
        evidence_budget,
        &focus_parts,
    );
    if broad.included_line_count == 0 {
        let message = if broad.total_lines == 0 {
            "There is no source text available for this question."
        } else {
            "The question and available sources do not fit the assistant's context. Try a shorter question or a larger context."
        };
        return Err(SummaryError::Invalid(message.into()));
    }
    if !runtime.is_remote()
        && let Some(expected) = request.model_sha256
    {
        progress(QuestionProgress::Phase(QuestionPhase::CheckingModel));
        let actual = sha256_file(request.model_path, cancelled, started, runtime.job_timeout)?;
        if !actual.eq_ignore_ascii_case(expected) {
            return Err(SummaryError::Invalid(
                "The selected assistant model does not match the catalog download.".into(),
            ));
        }
    }
    check(cancelled, started, runtime.job_timeout)?;
    let asked_at = OffsetDateTime::now_utc()
        .format(&Rfc3339)
        .map_err(|error| SummaryError::Invalid(error.to_string()))?;
    let mut completed = None;
    let mut retry_hint: Option<String> = None;
    let mut job = inference::Job::new(runtime);
    for attempt in 0..if runtime.is_remote() { 1 } else { 2 } {
        let focus = focused.as_ref().filter(|_| attempt == 0);
        let evidence = focus.unwrap_or(&broad);
        let prompt_question = parts::prompt_question(question, &parts, Some(evidence));
        let prompt_for = |retry| {
            answer_prompt(
                question,
                !parts.is_empty(),
                sources.is_empty(),
                &prompt_question,
                &history,
                &evidence.body,
                retry,
            )
        };
        progress(QuestionProgress::Phase(if attempt == 0 {
            QuestionPhase::Answering
        } else {
            QuestionPhase::Retrying
        }));
        let mut prompt = prompt_for(attempt == 1 && retry_hint.is_none());
        if focused.is_some() {
            prompt.push_str(citation_reminder);
        }
        if let Some(hint) = retry_hint.take() {
            if prompt.len() + hint.len() <= prompt_budget {
                prompt.push_str(&hint);
            } else {
                prompt = prompt_for(true);
            }
        }
        let result = job.run(
            Prompt {
                model: request.model_path,
                text: &prompt,
                context,
                output_tokens,
                temperature: Some(0.0),
                preview: Some(PreviewMarkers {
                    start: Some(BEGIN),
                    end: END,
                }),
            },
            cancelled,
            started,
            |event| match event {
                inference::Progress::Preview(partial) => {
                    progress(QuestionProgress::Preview(partial))
                }
                inference::Progress::SwitchingEngine => {
                    progress(QuestionProgress::Phase(QuestionPhase::SwitchingEngine));
                }
            },
        )?;
        let text = extract_cli_response(&result.transcript);
        progress(QuestionProgress::Phase(QuestionPhase::CheckingQuotes));
        if let Some(checked) = checked_response(
            evidence,
            coverage.searched_session_ids,
            question,
            &parts,
            text,
            result.local_natural_stop,
        ) {
            let complete = checked.warnings == 0 && checked.missing == 0;
            if attempt == 0
                && !runtime.is_remote()
                && parts.is_empty()
                && sources.is_empty()
                && let Some(citation) =
                    evidence.retry_citation(&checked.lines, coverage.searched_session_ids)
            {
                retry_hint = Some(format!(
                    "\nThe previous draft used the wrong source ID. This quotation matches exactly: {citation}\nAnswer the current question in your own words, followed by that quotation and its ID if they support your answer."
                ));
            }
            // A retry can recover a missing part or abstain from an unsupported
            // claim. It cannot replace a supported partial answer with an abstention.
            let quality = (
                checked.supported_parts,
                std::cmp::Reverse(checked.warnings + checked.missing),
            );
            if completed
                .as_ref()
                .is_none_or(|(best, _, _, _)| quality >= *best)
            {
                completed = Some((quality, checked, result, evidence));
            }
            if complete && (focus.is_none() || quality.0 == parts.len()) {
                break;
            }
        }
    }
    let Some((_, answer, result, evidence)) = completed else {
        let message = if runtime.is_remote() {
            "The remote model could not finish the answer. The conversation was kept as it was."
        } else {
            "The local model could not finish the answer. The conversation was kept as it was."
        };
        return Err(SummaryError::Generation(message.into()));
    };
    let excerpt_mode = evidence.included_line_count < evidence.total_lines
        || !request.unavailable_session_ids.is_empty()
        || !coverage.omitted_session_ids.is_empty();
    let mut omitted = evidence.omitted_session_ids.clone();
    for id in coverage.omitted_session_ids {
        if !omitted.contains(id) && !evidence.included_session_ids.contains(id) {
            omitted.push(id.clone());
        }
    }
    for id in request.unavailable_session_ids {
        if !omitted.contains(id) && !evidence.included_session_ids.contains(id) {
            omitted.push(id.clone());
        }
    }
    let searched_session_ids = if coverage.searched_session_ids.is_empty() {
        request
            .notebooks
            .iter()
            .map(|book| book.id.clone())
            .collect()
    } else {
        coverage.searched_session_ids.to_vec()
    };
    let disclosure = excerpt_mode.then(|| {
        let mut detail = format!(
            "Searched {} meeting(s). Supplied {} of {} source passages in the opened notebooks. {} meeting(s) contributed evidence.",
            searched_session_ids.len(),
            evidence.included_line_count,
            evidence.total_lines,
            evidence.included_session_ids.len()
        );
        if !omitted.is_empty() {
            detail.push_str(&format!(" {} meeting(s) supplied no passages.", omitted.len()));
        }
        if !request.unavailable_session_ids.is_empty() {
            detail.push_str(&format!(" Some sources were unavailable in {} meeting(s).", request.unavailable_session_ids.len()));
        }
        detail
    });
    let turn = ChatTurn {
        id: Uuid::new_v4().simple().to_string(),
        asked_at_utc: asked_at,
        question: question.to_owned(),
        answer_markdown: answer.text,
        lines: answer.lines,
        model: result.model_file(request.model_path),
        backend: result.backend.into(),
        prompt_version: PROMPT_VERSION.into(),
        excerpt_mode,
        disclosure,
        transcript_coverage: excerpt_mode.then_some(TranscriptCoverage {
            reviewed_lines: evidence.included_line_count,
            available_lines: evidence.total_lines,
            unavailable_recordings: request.unavailable_session_ids.len(),
        }),
        included_session_ids: evidence.included_session_ids.clone(),
        omitted_session_ids: omitted,
        searched_session_ids,
        searched_collection: coverage.searched_collection.map(str::to_owned),
        unverifiable_claims: u32::try_from(answer.warnings).unwrap_or(u32::MAX),
        ..Default::default()
    };
    check(cancelled, started, runtime.job_timeout)?;
    ChatStore::append_turn(
        request.scope_dir,
        thread.map(|thread| thread.id.as_str()),
        expected_last,
        turn,
        recap,
        cancelled,
    )
    .map_err(|error| {
        if error.kind() == std::io::ErrorKind::Interrupted {
            SummaryError::Cancelled
        } else {
            error.into()
        }
    })
}

fn question_language(question: &str) -> Option<(&'static str, &'static str)> {
    // A previous turn can be in a different language. Give unambiguous question
    // openings a positive cue. Let the model handle explicit translation requests.
    let lower = question.to_lowercase();
    if [
        "answer in ",
        "respond in ",
        "reply in ",
        "réponds en ",
        "répondez en ",
        "réponse en ",
        "translate",
        "tradui",
    ]
    .iter()
    .any(|phrase| lower.contains(phrase))
    {
        return None;
    }
    let opening = question
        .split(|c: char| !c.is_alphabetic())
        .find(|s| !s.is_empty())
        .unwrap_or_default()
        .to_lowercase();
    match opening.as_str() {
        "which" | "what" | "who" | "when" | "where" | "why" | "how" | "does" | "did" | "and" => {
            Some((
                "Use English unless the question requests another language.",
                "The meeting evidence I reviewed doesn’t answer that question.",
            ))
        }
        "quel" | "quelle" | "quels" | "quelles" | "qui" | "quand" | "où" | "pourquoi"
        | "comment" | "et" => Some((
            "Répondez en français sauf demande explicite d’une autre langue.",
            "Les passages de réunion consultés ne répondent pas à cette question.",
        )),
        _ => None,
    }
}

fn answer_prompt(
    question: &str,
    multipart: bool,
    transcript_only: bool,
    prompt_question: &str,
    history: &str,
    evidence: &str,
    retry: bool,
) -> String {
    let language = question_language(question).map_or("", |(cue, _)| cue);
    let task = if !multipart && transcript_only {
        let length = if retry {
            "Check each line: put the answer, exact quote and ID together. Give at most two bullets."
        } else {
            "One bullet usually suffices."
        };
        format!(
            "Use only current source evidence for facts. Prior questions clarify references. \
For a supported answer use only bullets in this format: - Answer in your own words. \"Exact words from the source\" [E7] \
Replace the example with the relevant answer, quote and actual ID on the same line. {length}"
        )
    } else {
        let (number, instructions) = if multipart {
            (
                "1. ",
                "Use the question part number immediately after each bullet. Give a separate cited answer for each supported part. Omit a part you cannot support.",
            )
        } else {
            (
                "",
                "Cover each requested fact. If a part lacks support, say which part is missing.",
            )
        };
        let correction = if retry {
            " Recheck every requested part. Match the project, identifiers and exact quoted words to the source ID on that bullet."
        } else {
            ""
        };
        format!(
            "Use current evidence from the project asked about. Prior questions clarify references. \
For a supported fact use the format - {number}Answer in your own words. \"Exact words from the source\" [E7] \
Replace the example with the relevant answer, quote and actual ID on the same line. Copy identifiers exactly. {instructions}{correction}"
        )
    };
    let heading = if transcript_only {
        "Transcript evidence"
    } else {
        "Meeting evidence"
    };
    let history = sanitize_marker_text(history);
    format!(
        "{writing} {task} \
If nothing answers the question, output only {NO_EVIDENCE} and one sentence in the question's language.\n\
Use {BEGIN} on its own first line and {END} on its own final line.\n\n\
Prior user questions\n{history}\n\n\
{heading}\n{evidence}\n\
Current question\n{prompt_question}\n{language}",
        writing = crate::writing::QUESTION,
    )
}

fn finished_text(text: &str) -> Option<&str> {
    let text = if let Some((_, started)) = text.split_once(BEGIN) {
        started.split_once(END)?.0
    } else {
        text.strip_suffix(END)?
    }
    .trim();
    (!text.is_empty()).then_some(text)
}

fn checked_response(
    evidence: &EvidenceContext<'_>,
    sessions: &[String],
    question: &str,
    parts: &[&str],
    raw: &str,
    natural_stop: bool,
) -> Option<parts::Checked> {
    let framed = finished_text(raw);
    let text = framed.unwrap_or(raw).trim();
    if (framed.is_some() || natural_stop)
        && let Some(rest) = text.strip_prefix(NO_EVIDENCE)
        && (rest.is_empty() || rest.starts_with(char::is_whitespace))
        && !rest.trim().contains('\n')
        && (framed.is_some() || !rest.contains('\n'))
    {
        let message = question_language(question).map_or_else(
            || {
                if framed.is_some() && !rest.trim().is_empty() {
                    rest.trim()
                } else {
                    "The meeting evidence I reviewed doesn’t answer that question."
                }
            },
            |(_, missing)| missing,
        );
        return Some(parts::Checked {
            text: message.to_owned(),
            lines: vec![AnswerLine {
                text: message.to_owned(),
                ..Default::default()
            }],
            warnings: 0,
            missing: 0,
            supported_parts: 0,
        });
    }
    if framed.is_none()
        && !(natural_stop
            && !raw.is_empty()
            && raw
                .lines()
                .all(|l| l.starts_with("- ") && l.trim_end().ends_with(']')))
    {
        return None;
    }
    let checked = parts::check(evidence, sessions, question, parts, text);
    // A natural server stop can recover a missing wrapper only if every original
    // bullet is complete and verified. A truncated stream never reaches this path.
    (framed.is_some()
        || (checked.warnings == 0
            && checked.missing == 0
            && checked.lines.len() == text.lines().count()
            && checked
                .lines
                .iter()
                .all(|line| line.is_claim && !line.chips.is_empty())))
    .then_some(checked)
}

#[cfg(test)]
#[test]
fn completed_answer_discards_text_outside_explicit_boundaries() {
    let response = format!("Preamble.\n{BEGIN}\n- Fact \"evidence\" [E1]\n{END}\nFooter.");
    assert_eq!(finished_text(&response), Some("- Fact \"evidence\" [E1]"));
    assert_eq!(finished_text(&format!("{BEGIN}\nIncomplete.")), None);
}

/// Carry conversational questions forward without trusting old generated answers as facts.
fn history_for(thread: Option<&ChatThread>, budget: usize) -> (String, Option<RecapUpdate>) {
    let Some(thread) = thread else {
        return (String::new(), None);
    };
    let mut selected = Vec::new();
    let mut remaining = budget;
    for (index, turn) in thread.turns.iter().enumerate().rev() {
        let prefix = "Question: ";
        if remaining <= prefix.len() + 1 {
            break;
        }
        let question = truncate(&turn.question, (remaining - prefix.len() - 1).min(400));
        if question.is_empty() {
            continue;
        }
        let entry = format!("{prefix}{question}\n");
        remaining -= entry.len();
        selected.push((index, entry));
    }
    selected.reverse();
    // Existing stored recaps may contain answers from a different notebook version.
    // Reconstruct from the actual thread and persist a bounded question-only recap.
    let recap = selected.first().and_then(|(first, _)| {
        let last = thread.turns.get(first.checked_sub(1)?)?;
        let earlier = thread.turns[..*first]
            .iter()
            .rev()
            .take(4)
            .map(|turn| format!("- Asked {}", truncate(&turn.question, 120)))
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect::<Vec<_>>()
            .join("\n");
        (!earlier.is_empty()).then_some(RecapUpdate {
            recap: earlier,
            through_turn_id: last.id.clone(),
        })
    });
    (
        selected.into_iter().map(|(_, entry)| entry).collect(),
        recap,
    )
}

/// Expand a short follow-up using its own thread and current, still-resolvable sources.
/// Previous model output is never a retrieval source.
#[cfg(test)]
fn retrieval_query(question: &str, thread: Option<&ChatThread>, notebooks: &[Notebook]) -> String {
    retrieval_query_with_sources(question, thread, notebooks, &[], None, true)
}

fn retrieval_query_with_sources(
    question: &str,
    thread: Option<&ChatThread>,
    notebooks: &[Notebook],
    sources: &[EvidenceSource],
    prepared_query: Option<&str>,
    allow_private_sources: bool,
) -> String {
    let hints = follow_up_hints(question, thread);
    let mut query = prepared_query.unwrap_or(&hints.query).to_owned();
    for reference in hints.references {
        if reference.source_kind.is_empty() {
            let mut matching = notebooks.iter().filter(|book| {
                book.id == reference.session_id && book.active_version == reference.version_id
            });
            if let Some(book) = matching.next()
                && matching.next().is_none()
                && let Some(index) = resolve_evidence(book, &reference)
            {
                append_retrieval_hint(&mut query, &book.transcript[index].text);
            }
        } else if allow_private_sources {
            let mut matching = sources.iter().filter(|source| {
                source.session_id == reference.session_id
                    && source.version_id == reference.version_id
                    && source.source_kind == reference.source_kind
                    && source.source_id == reference.source_id
                    && source.fingerprint == reference.text_fingerprint
                    && source.snapshot_fingerprint == reference.source_fingerprint
                    && source.source_offset == reference.source_offset
                    && source.source_length == reference.source_length
            });
            if let Some(source) = matching.next()
                && matching.next().is_none()
            {
                append_retrieval_hint(&mut query, &source.text);
            }
        }
    }
    query
}

fn append_retrieval_hint(query: &mut String, text: &str) {
    if query.len() < 2400 {
        query.push(' ');
        query.push_str(truncate(text, (2400 - query.len()).min(300)));
    }
}

fn truncate(text: &str, bytes: usize) -> &str {
    if text.len() <= bytes {
        return text;
    }
    let mut point = bytes;
    while !text.is_char_boundary(point) {
        point -= 1;
    }
    text[..point].trim_end()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::evidence::{build_context, build_context_with_sources};
    use std::{fs, time::Duration};

    const FIXTURE_ID: &str = "synthetic-question";
    const EVIDENCE: &str = "Le budget adopté est de 5000 euros.";

    fn notebook(dir: &Path) -> Notebook {
        fs::write(
            dir.join("session.json"),
            format!(r#"{{"schemaVersion":4,"id":"{FIXTURE_ID}","endedAtUtc":"2026-10-10T09:00:20Z","durationMs":20000,"activeVersion":"v1"}}"#),
        ).unwrap();
        fs::write(
            dir.join("transcript.jsonl"),
            format!(r#"{{"seq":0,"kind":"segment","source":"Local","startMs":3000,"endMs":5500,"text":"{EVIDENCE}"}}"#),
        ).unwrap();
        Notebook::open(dir).unwrap()
    }

    #[cfg(unix)]
    fn script(dir: &Path, stdout: &str) -> SummaryRuntime {
        use std::os::unix::fs::PermissionsExt;
        let path = dir.join("fake-llama");
        fs::write(&path, format!(
            "#!/bin/sh\nwhile test \"$1\" != -o; do shift; done\nshift\ncat > \"$1\" <<'CAPTURE'\n{stdout}\nCAPTURE\n"
        )).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).unwrap();
        SummaryRuntime {
            gpu_layers: Some(0),
            attempt_timeout: Duration::from_secs(3),
            job_timeout: Duration::from_secs(8),
            ..SummaryRuntime::new(path)
        }
    }

    #[test]
    fn multipart_answers_require_the_requested_source_for_each_part() {
        let scope = tempfile::tempdir().unwrap();
        let mut book = notebook(scope.path());
        book.transcript[0].text = "The handover is in room R-210.".into();
        let slide_text = "Loading bay Z-70";
        let slide = EvidenceSource {
            session_id: book.id.clone(),
            version_id: book.active_version.clone(),
            source_kind: "slide".into(),
            source_id: "atlas-slide".into(),
            fingerprint: crate::evidence::local_text_fingerprint(slide_text),
            snapshot_fingerprint: "snapshot".into(),
            text: slide_text.into(),
            label: "Slide text".into(),
            start_ms: Some(8_000),
            source_offset: None,
            source_length: None,
        };
        let question = "Où aura lieu la remise de Atlas, et quel quai montre le support projeté ?";
        let parts = parts::requested(question);
        let books = [book];
        let evidence = build_context_with_sources(question, &books, &[slide], &[], 8192);
        let slide_id = evidence.labels_for_kind("slide").next().unwrap();
        let transcript = evidence.labels_for_kind("").next().unwrap();
        assert!(parts::prompt_question(question, &parts, Some(&evidence)).contains(slide_id));
        let first = format!("- 1. Salle R-210. \"The handover is in room R-210.\" [{transcript}]");
        let check = |response: &str| {
            checked_response(
                &evidence,
                &[],
                question,
                &parts,
                &format!("{BEGIN}\n{response}\n{END}"),
                false,
            )
            .unwrap()
        };
        let partial = check(&first);
        assert_eq!((partial.supported_parts, partial.missing), (1, 1));
        assert!(partial.lines[0].chips[0].verified);
        assert!(partial.lines[1].chips.is_empty() && partial.lines[1].text.contains("quel quai"));
        let wrong = check(&format!(
            "{first}\n- 2. Quai R-210. \"room R-210\" [{transcript}]"
        ));
        assert_eq!(wrong.missing, 1);
        let borrowed_code = check(&format!(
            "{first}\n- 2. Quai R-210. \"Loading bay\" [{slide_id}] \"room R-210\" [{transcript}]"
        ));
        assert_eq!(borrowed_code.missing, 1);
        let correct = check(&format!(
            "- 2. Quai Z-70. \"Loading bay Z-70\" [{slide_id}]\n{first}"
        ));
        assert_eq!(
            (correct.supported_parts, correct.missing, correct.warnings),
            (2, 0, 0)
        );
        assert!(correct.lines[0].text.contains("R-210") && correct.lines[1].text.contains("Z-70"));
        assert!(!correct.text.contains("- 1."));
    }

    #[test]
    #[cfg(unix)]
    fn focused_library_abstention_retries_across_the_original_meetings() {
        let scope = tempfile::tempdir().unwrap();
        let model = scope.path().join("model.gguf");
        fs::write(&model, "synthetic").unwrap();
        let mut books = ["Atlas review", "Boreal review", "Cirrus review"].map(|title| {
            let dir = tempfile::tempdir().unwrap();
            let mut book = notebook(dir.path());
            book.id = title.split_whitespace().next().unwrap().to_lowercase();
            book.title = title.into();
            book.transcript[0].text = format!("{} delivery room R-210", book.title);
            book
        });
        books[1].transcript[0].text =
            "Cross-team record confirms the Atlas delivery is in room R-210".into();
        let slide = EvidenceSource {
            session_id: "atlas".into(),
            version_id: "v1".into(),
            source_kind: "slide".into(),
            source_id: "slide-a".into(),
            text: "Atlas loading bay Z-70".into(),
            label: "Slide text".into(),
            fingerprint: crate::evidence::local_text_fingerprint("Atlas loading bay Z-70"),
            snapshot_fingerprint: "slide-snapshot".into(),
            start_ms: Some(5_000),
            source_offset: None,
            source_length: None,
        };
        let runtime = script(scope.path(), "");
        fs::write(&runtime.executable, format!(r#"#!/bin/sh
while test "$#" -gt 0; do
  case "$1" in
    -f) prompt="$2"; shift ;;
    -o) output="$2"; shift ;;
  esac
  shift
done
if ! grep -q 'Cross-team record' "$prompt"; then
  printf '%s\n' '{BEGIN}' '{NO_EVIDENCE} Insufficient evidence.' '{END}' > "$output"
else
  spoken=$(sed -n 's/^\(\[E[0-9]*\]\).*Cross-team record.*/\1/p' "$prompt")
  slide=$(sed -n 's/^\(\[E[0-9]*\]\).*Atlas loading bay Z-70.*/\1/p' "$prompt")
  printf '%s\n' '{BEGIN}' "- 1. Room R-210. \"Atlas delivery is in room R-210\" $spoken" "- 2. Bay Z-70. \"Atlas loading bay Z-70\" $slide" '{END}' > "$output"
fi
"#)).unwrap();
        let progress = std::cell::Cell::new(0);
        let (log, _) = answer_with_retrieval(
            QuestionRequest {
                scope_dir: scope.path(),
                notebooks: &books,
                unavailable_session_ids: &[],
                thread_id: None,
                question: "Where is the delivery for Atlas, and which bay appears on the slide?",
                model_path: &model,
                model_sha256: None,
                model_context: 8192,
            },
            &[slide],
            &[],
            &runtime,
            &AtomicBool::new(false),
            |event| {
                if matches!(event, QuestionProgress::Phase(QuestionPhase::Retrying)) {
                    progress.set(progress.get() + 1);
                }
            },
        )
        .unwrap();
        assert_eq!(progress.get(), 1);
        let answer = &log.chats[0].turns[0];
        assert_eq!(answer.included_session_ids.len(), 3);
        assert!(
            answer.lines[0]
                .chips
                .iter()
                .any(|c| c.verified && c.session_id.as_deref() == Some("boreal"))
        );
        assert!(
            answer.lines[1]
                .chips
                .iter()
                .any(|c| c.verified && c.session_id.as_deref() == Some("atlas"))
        );
    }

    #[test]
    fn markerless_server_answer_requires_natural_stop_and_grounded_bullets() {
        let dir = tempfile::tempdir().unwrap();
        let notebooks = [notebook(dir.path())];
        let evidence = build_context("budget", &notebooks, 4000);
        let cited = format!("- Budget convenu. \"{EVIDENCE}\" [E1]");
        let verified = |text: &str, natural_stop| {
            checked_response(&evidence, &[], "Which budget?", &[], text, natural_stop).is_some()
        };
        assert!(verified(&cited, true));
        assert!(!verified(&cited, false));
        assert!(!verified(&format!("{cited}\n- Incomplete"), true));
        assert!(!verified(&cited.replace("[E1]", "[E9]"), true));
        assert!(!verified(&cited.replace("5000", "9000"), true));
        let absent =
            checked_response(&evidence, &[], "Which bank?", &[], NO_EVIDENCE, true).unwrap();
        assert_eq!(
            absent.text,
            "The meeting evidence I reviewed doesn’t answer that question."
        );
        assert!(
            absent
                .lines
                .iter()
                .all(|line| !line.is_claim && line.chips.is_empty())
        );
        assert!(!verified(NO_EVIDENCE, false));
        assert!(!verified(
            "[NO_EVIDENCE]\n- The loan is approved [E1]",
            true
        ));
    }

    #[test]
    #[cfg(unix)]
    fn local_answer_persists_a_fingerprinted_quote_and_omits_incomplete_attempts() {
        let scope = tempfile::tempdir().unwrap();
        let model = scope.path().join("model.gguf");
        fs::write(&model, "synthetic").unwrap();
        let notebooks = [notebook(scope.path())];
        let request = || QuestionRequest {
            scope_dir: scope.path(),
            notebooks: &notebooks,
            unavailable_session_ids: &[],
            thread_id: None,
            question: "Quel budget a été adopté ?",
            model_path: &model,
            model_sha256: None,
            model_context: 8192,
        };
        let runtime = script(scope.path(), "Unfinished.");
        let cancelled = AtomicBool::new(false);
        assert!(answer(request(), &runtime, &cancelled, |_| {}).is_err());
        assert!(!scope.path().join("assistant/chats.json").exists());
        let reply = format!(
            "User:\nPrompt\n\nAssistant:\n{BEGIN}\n- Le budget est de 5000 euros — \"{EVIDENCE}\" [E1]\n{END}"
        );
        let runtime = script(scope.path(), &reply);
        let (log, _) = answer(request(), &runtime, &cancelled, |_| {}).unwrap();
        let turn = &log.chats[0].turns[0];
        let anchor = turn.lines[0].chips[0].evidence.as_ref().unwrap();
        assert_eq!(turn.backend, "cpu");
        assert_eq!(turn.searched_session_ids, [notebooks[0].id.clone()]);
        assert_eq!(turn.unverifiable_claims, 0);
        assert_eq!(
            crate::evidence::resolve_evidence(&notebooks[0], anchor),
            Some(0)
        );
        assert_eq!(ChatStore::load(scope.path()).unwrap(), log);
    }

    #[test]
    fn official_llama_cli_gemma_e4b_can_quote_transcript_evidence() {
        run_real_question("LOCALSCRIBE_GEMMA_E4B");
    }

    #[test]
    fn official_llama_cli_gemma_12b_can_quote_transcript_evidence() {
        run_real_question("LOCALSCRIBE_GEMMA_12B");
    }

    fn run_real_question(model_env: &str) {
        let (Some(cli), Some(model)) = (
            std::env::var_os("LOCALSCRIBE_LLAMA_CLI"),
            std::env::var_os(model_env),
        ) else {
            eprintln!("Skipping real llama.cpp qualification; {model_env} was not supplied.");
            return;
        };
        let scratch = tempfile::tempdir().unwrap();
        let scope = std::env::var_os("LOCALSCRIBE_CHAT_OUTPUT_DIR")
            .map(|dir| Path::new(&dir).join(model_env))
            .unwrap_or_else(|| scratch.path().join(model_env));
        fs::create_dir_all(&scope).unwrap();
        let notebooks = [notebook(&scope)];
        let (_, thread_id) = ChatStore::create_thread(&scope, "Budget qualification").unwrap();
        let mut runtime = SummaryRuntime::new(cli);
        runtime.gpu_layers = std::env::var("LOCALSCRIBE_GPU_LAYERS")
            .ok()
            .and_then(|value| value.parse().ok())
            .or(Some(0));
        runtime.attempt_timeout = Duration::from_secs(600);
        runtime.job_timeout = Duration::from_secs(900);
        let (log, _) = answer(
            QuestionRequest {
                scope_dir: &scope,
                notebooks: &notebooks,
                unavailable_session_ids: &[],
                thread_id: Some(&thread_id),
                question: "Quel budget a été adopté ?",
                model_path: Path::new(&model),
                model_sha256: None,
                model_context: 8192,
            },
            &runtime,
            &AtomicBool::new(false),
            |update| {
                if let QuestionProgress::Phase(phase) = update {
                    eprintln!("Question phase: {phase:?}");
                }
            },
        )
        .unwrap();
        let thread = log
            .chats
            .iter()
            .find(|thread| thread.id == thread_id)
            .unwrap();
        let turn = thread.turns.first().unwrap();
        assert!(
            turn.answer_markdown.contains("5000"),
            "{}",
            turn.answer_markdown
        );
        let has_checked_quote = turn.lines.iter().flat_map(|line| &line.chips).any(|chip| {
            chip.verified
                && chip.evidence.as_ref().is_some_and(|anchor| {
                    crate::evidence::resolve_evidence(&notebooks[0], anchor) == Some(0)
                })
        });
        assert!(has_checked_quote, "{}", turn.answer_markdown);
        assert_eq!(ChatStore::load(&scope).unwrap(), log);
    }

    #[test]
    #[cfg(unix)]
    fn follow_up_prompt_does_not_reintroduce_an_old_version_or_generated_answer() {
        use std::os::unix::fs::PermissionsExt;
        let scope = tempfile::tempdir().unwrap();
        let model = scope.path().join("model.gguf");
        fs::write(&model, "synthetic").unwrap();
        let original = notebook(scope.path());
        let reply = format!("{BEGIN}\n- Ancien montant \"{EVIDENCE}\" [E1]\n{END}");
        let runtime = script(scope.path(), &reply);
        let (log, thread_id) = answer(
            QuestionRequest {
                scope_dir: scope.path(),
                notebooks: std::slice::from_ref(&original),
                unavailable_session_ids: &[],
                thread_id: None,
                question: "Quel budget a été adopté ?",
                model_path: &model,
                model_sha256: None,
                model_context: 8192,
            },
            &runtime,
            &AtomicBool::new(false),
            |_| {},
        )
        .unwrap();
        assert_eq!(log.chats[0].turns[0].unverifiable_claims, 0);

        let updated_text = "Le budget adopté est de 7000 euros.";
        fs::write(scope.path().join("transcript.jsonl"), format!(
            r#"{{"seq":0,"kind":"segment","source":"Local","startMs":3000,"endMs":5500,"text":"{updated_text}"}}"#,
        )).unwrap();
        let updated = Notebook::open(scope.path()).unwrap();
        let path = scope.path().join("fake-follow-up");
        let captured = scope.path().join("follow-up-prompt");
        fs::write(&path, format!(
            "#!/bin/sh\nwhile test \"$#\" -gt 0; do case \"$1\" in -f) cp \"$2\" '{}'; shift 2;; -o) out=\"$2\"; shift 2;; *) shift;; esac; done\ncat > \"$out\" <<'CAPTURE'\n{BEGIN}\n- Budget \"{updated_text}\" [E1]\n{END}\nCAPTURE\n",
            captured.display()
        )).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).unwrap();
        let runtime = SummaryRuntime {
            gpu_layers: Some(0),
            attempt_timeout: Duration::from_secs(3),
            job_timeout: Duration::from_secs(8),
            ..SummaryRuntime::new(path)
        };
        let (log, _) = answer(
            QuestionRequest {
                scope_dir: scope.path(),
                notebooks: std::slice::from_ref(&updated),
                unavailable_session_ids: &[],
                thread_id: Some(&thread_id),
                question: "Et combien ?",
                model_path: &model,
                model_sha256: None,
                model_context: 8192,
            },
            &runtime,
            &AtomicBool::new(false),
            |_| {},
        )
        .unwrap();
        let prompt = fs::read_to_string(captured).unwrap();
        assert!(prompt.contains(updated_text));
        assert!(prompt.contains("Quel budget a été adopté ?"));
        assert!(!prompt.contains(EVIDENCE));
        assert!(!prompt.contains("Ancien montant"));
        assert_eq!(log.chats[0].turns.len(), 2);
        assert!(log.chats[0].turns[1].lines[0].chips[0].verified);
    }

    #[test]
    #[cfg(unix)]
    fn small_context_can_answer_a_short_question_with_a_real_source() {
        let scope = tempfile::tempdir().unwrap();
        let model = scope.path().join("model.gguf");
        fs::write(&model, "synthetic").unwrap();
        let notebooks = [notebook(scope.path())];
        let reply = format!("{BEGIN}\n- Budget \"{EVIDENCE}\" [E1]\n{END}");
        let runtime = script(scope.path(), &reply);
        let (log, _) = answer(
            QuestionRequest {
                scope_dir: scope.path(),
                notebooks: &notebooks,
                unavailable_session_ids: &[],
                thread_id: None,
                question: "Quel budget ?",
                model_path: &model,
                model_sha256: None,
                model_context: 2048,
            },
            &runtime,
            &AtomicBool::new(false),
            |_| {},
        )
        .unwrap();
        assert_eq!(log.chats[0].turns[0].unverifiable_claims, 0);
        assert!(log.chats[0].turns[0].lines[0].chips[0].verified);
    }

    #[test]
    fn follow_up_retrieval_uses_only_current_unique_verified_anchors() {
        let scope = tempfile::tempdir().unwrap();
        let original = notebook(scope.path());
        let context = build_context("budget", std::slice::from_ref(&original), 4096);
        let (lines, unresolved) = context.validate(&format!("Budget \"{EVIDENCE}\" [E1]"));
        assert_eq!(unresolved, 0);
        let mut thread = ChatThread::default();
        thread.turns.push(ChatTurn {
            question: "Was the proposal approved?".into(),
            answer_markdown: "Invented prior claim from unrelated records".into(),
            lines,
            ..Default::default()
        });
        let query = retrieval_query(
            "How much was it?",
            Some(&thread),
            std::slice::from_ref(&original),
        );
        assert!(query.contains(EVIDENCE));
        assert!(!query.contains("Invented prior claim"));
        let mut revised = original.clone();
        revised.active_version = "v2".into();
        assert!(!retrieval_query("How much was it?", Some(&thread), &[revised]).contains(EVIDENCE));
        let mut changed = original.clone();
        changed.transcript[0].text = "Changed evidence.".into();
        assert!(!retrieval_query("How much was it?", Some(&thread), &[changed]).contains(EVIDENCE));
        assert!(
            !retrieval_query(
                "How much was it?",
                Some(&thread),
                &[original.clone(), original]
            )
            .contains(EVIDENCE)
        );
        assert!(!retrieval_query("How much was it?", Some(&thread), &[]).contains(EVIDENCE));
    }

    #[test]
    fn history_keeps_user_corrections_without_cached_model_text_or_legacy_recap() {
        let thread = ChatThread {
            recap: Some("Secret from a removed meeting".into()),
            recap_through_turn_id: Some("1".into()),
            turns: vec![
                ChatTurn {
                    id: "1".into(),
                    question: "Who owns the project?".into(),
                    answer_markdown: "Fabricated answer from an old transcript".into(),
                    ..Default::default()
                },
                ChatTurn {
                    id: "2".into(),
                    question: "I meant Chloé, not Claire.".into(),
                    answer_markdown: "Another generated claim".into(),
                    ..Default::default()
                },
            ],
            ..Default::default()
        };
        let (history, _) = history_for(Some(&thread), 500);
        assert!(history.contains("I meant Chloé, not Claire."));
        assert!(!history.contains("Secret"));
        assert!(!history.contains("Fabricated"));
        assert!(!history.contains("Another generated"));
        assert!(
            answer_prompt(
                "Et la suite ?",
                false,
                true,
                "Et la suite ?",
                &history,
                "source",
                false
            )
            .contains("in the question's language")
        );
    }

    #[test]
    fn bounded_history_handles_unicode_and_legacy_empty_turns() {
        let thread = ChatThread {
            turns: vec![
                ChatTurn {
                    id: "empty".into(),
                    ..Default::default()
                },
                ChatTurn {
                    id: "older".into(),
                    question: "Ancienne question ".repeat(20),
                    ..Default::default()
                },
                ChatTurn {
                    id: "newest".into(),
                    question: "Élodie a-t-elle répondu ?".into(),
                    ..Default::default()
                },
            ],
            ..Default::default()
        };
        for budget in 0..400 {
            let (history, recap) = history_for(Some(&thread), budget);
            assert!(history.len() <= budget);
            if let Some(recap) = recap {
                assert!(
                    thread
                        .turns
                        .iter()
                        .any(|turn| turn.id == recap.through_turn_id)
                );
            }
        }
    }

    #[test]
    fn long_questions_do_not_inherit_unrelated_prior_topics() {
        let thread = ChatThread {
            turns: vec![ChatTurn {
                question: "Unrelated rare secret".into(),
                ..Default::default()
            }],
            ..Default::default()
        };
        let question = "Could you explain exactly who approved this proposal and when they gave that approval?";
        assert_eq!(retrieval_query(question, Some(&thread), &[]), question);
    }

    #[test]
    fn history_condenses_old_turns_and_preserves_a_recent_follow_up() {
        let turns = (0..20)
            .map(|index| ChatTurn {
                id: index.to_string(),
                question: format!("Question {index} {}", "more text ".repeat(20)),
                answer_markdown: "An answer with details".repeat(12),
                ..Default::default()
            })
            .collect();
        let thread = ChatThread {
            turns,
            ..Default::default()
        };
        let (history, recap) = history_for(Some(&thread), 1800);
        assert!(history.contains("Question 19"));
        let recap = recap.unwrap();
        assert_ne!(recap.through_turn_id, "19");
        assert!(history.len() <= 1800);
    }
}
