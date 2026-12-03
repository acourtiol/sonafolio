use crate::{
    SummaryError, SummaryRuntime,
    chat_store::{
        AnswerLine, ChatLog, ChatStore, ChatThread, ChatTurn, RecapUpdate, TranscriptCoverage,
    },
    check,
    evidence::{build_context, resolve_evidence, sanitize_marker_text},
    extract_cli_response,
    inference::{self, PreviewMarkers, Prompt},
    sha256_file,
};
use localscribe_notebook::Notebook;
use std::{path::Path, sync::atomic::AtomicBool, time::Instant};
use time::{OffsetDateTime, format_description::well_known::Rfc3339};
use uuid::Uuid;

const PROMPT_VERSION: &str = "rust-qa-3";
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
    let retrieval = retrieval_query(question, thread, request.notebooks);
    // Most supported tokenizers produce fewer tokens than UTF-8 bytes. Leave room
    // for the chat template, special tokens, and the complete generated answer.
    let prompt_budget = context.saturating_sub(output_tokens + 128 + crate::writing::SYSTEM.len());
    let history_budget = thread.map_or(0, |_| (prompt_budget / 4).min(3000));
    let (history, recap) = history_for(thread, history_budget);
    let framing = [false, true].map(|retry| answer_prompt(question, &history, "", retry).len());
    let evidence_budget = prompt_budget.saturating_sub(framing[0].max(framing[1]));
    let evidence = build_context(&retrieval, request.notebooks, evidence_budget);
    if evidence.included_line_count == 0 {
        let message = if evidence.total_lines == 0 {
            "There is no transcript text available for this question."
        } else {
            "The question and transcript do not fit the assistant's context. Try a shorter question or a larger context."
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
    let mut job = inference::Job::new(runtime);
    for attempt in 0..if runtime.is_remote() { 1 } else { 2 } {
        progress(QuestionProgress::Phase(if attempt == 0 {
            QuestionPhase::Answering
        } else {
            QuestionPhase::Retrying
        }));
        let prompt = answer_prompt(question, &history, &evidence.body, attempt == 1);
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
        if let Some(text) = finished_text(text) {
            progress(QuestionProgress::Phase(QuestionPhase::CheckingQuotes));
            let (answer, lines, warnings) = if let Some(message) = text
                .strip_prefix(NO_EVIDENCE)
                .map(str::trim)
                .filter(|s| !s.is_empty() && !s.contains('\n'))
            {
                let message = question_language(question).map_or(message, |(_, missing)| missing);
                (
                    message.to_owned(),
                    vec![AnswerLine {
                        text: message.to_owned(),
                        ..Default::default()
                    }],
                    0,
                )
            } else {
                let (lines, warnings) = evidence.validate(text);
                (text.to_owned(), lines, warnings)
            };
            if completed
                .as_ref()
                .is_none_or(|(_, _, best, _)| warnings <= *best)
            {
                completed = Some((answer, lines, warnings, result));
            }
            if warnings == 0 {
                break;
            }
        }
    }
    let Some((text, lines, unverifiable, result)) = completed else {
        let message = if runtime.is_remote() {
            "The remote model could not finish the answer. The conversation was kept as it was."
        } else {
            "The local model could not finish the answer. The conversation was kept as it was."
        };
        return Err(SummaryError::Generation(message.into()));
    };
    let excerpt_mode = evidence.included_line_count < evidence.total_lines
        || !request.unavailable_session_ids.is_empty();
    let mut omitted = evidence.omitted_session_ids;
    for id in request.unavailable_session_ids {
        if !omitted.contains(id) && !evidence.included_session_ids.contains(id) {
            omitted.push(id.clone());
        }
    }
    let disclosure = excerpt_mode.then(|| {
        let accessible = format!(
            "Reviewed {} of {} available transcript lines from {} meeting(s).",
            evidence.included_line_count,
            evidence.total_lines,
            evidence.included_session_ids.len()
        );
        if request.unavailable_session_ids.is_empty() {
            accessible
        } else {
            format!(
                "{accessible} {} linked meeting(s) could not be opened.",
                request.unavailable_session_ids.len()
            )
        }
    });
    let turn = ChatTurn {
        id: Uuid::new_v4().simple().to_string(),
        asked_at_utc: asked_at,
        question: question.to_owned(),
        answer_markdown: text,
        lines,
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
        included_session_ids: evidence.included_session_ids,
        omitted_session_ids: omitted,
        unverifiable_claims: u32::try_from(unverifiable).unwrap_or(u32::MAX),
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
        "which" | "what" | "who" | "when" | "where" | "why" | "how" | "does" | "did" => Some((
            "Use English unless the question requests another language.",
            "The meeting evidence I reviewed doesn’t answer that question.",
        )),
        "quel" | "quelle" | "quels" | "quelles" | "qui" | "quand" | "où" | "pourquoi" => Some((
            "Répondez en français sauf demande explicite d’une autre langue.",
            "Les passages de réunion consultés ne répondent pas à cette question.",
        )),
        _ => None,
    }
}

fn answer_prompt(question: &str, history: &str, evidence: &str, short: bool) -> String {
    let length = if short {
        "Check each line: put the answer, exact quote and ID together. Give at most two bullets."
    } else {
        "One bullet usually suffices."
    };
    let language = question_language(question).map_or("", |(cue, _)| cue);
    let question = sanitize_marker_text(question);
    let history = sanitize_marker_text(history);
    format!(
        "{writing} \
Use only current transcript evidence for facts. Prior questions clarify references. \
For a supported answer use only bullets in this format: - Answer in your own words. \"Exact words from the source\" [E7] \
Replace the example with the relevant answer, quote and actual ID on the same line. {length} \
If nothing answers the question, output only {NO_EVIDENCE} and one sentence in the question's language.\n\
Use {BEGIN} on its own first line and {END} on its own final line.\n\n\
Prior user questions\n{history}\n\n\
Transcript evidence\n{evidence}\n\
Current question\n{question}\n{language}",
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
fn retrieval_query(question: &str, thread: Option<&ChatThread>, notebooks: &[Notebook]) -> String {
    let mut query = question.to_owned();
    if question.split_whitespace().count() > 9 {
        return query;
    }
    let Some(thread) = thread else {
        return query;
    };
    for turn in thread.turns.iter().rev().take(2) {
        query.push(' ');
        query.push_str(truncate(&turn.question, 240));
        for reference in turn
            .lines
            .iter()
            .filter(|line| !line.unverifiable)
            .flat_map(|line| &line.chips)
            .filter(|chip| chip.verified)
            .filter_map(|chip| chip.evidence.as_ref())
            .take(2)
        {
            let mut matching = notebooks.iter().filter(|book| {
                book.id == reference.session_id && book.active_version == reference.version_id
            });
            if let Some(book) = matching.next()
                && matching.next().is_none()
                && let Some(index) = resolve_evidence(book, reference)
            {
                query.push(' ');
                query.push_str(truncate(&book.transcript[index].text, 300));
            }
        }
    }
    query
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
            answer_prompt("Et la suite ?", &history, "source", false)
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
