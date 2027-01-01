use super::{
    COMPLETE, GenerationContext, MAX_CONTEXT, SummaryError, SummaryPhase, SummaryProgress,
    SummaryRuntime, check, coverage_marker, coverage_markers, evidence::format_stamp, inference,
    input_budget, language_instruction, run_complete_checked, sha256_file, timestamp_now, writing,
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
    let mut evidence = prepare(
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
        incomplete_message: "The local model could not finish a recap with complete source coverage and valid timestamps. No revision was saved.",
    };
    let (result, resolved) = if evidence.excerpted && evidence.total > 0 {
        (generation.progress)(SummaryProgress::Phase(SummaryPhase::ReadingTranscript));
        // Reserve time for a labelled excerpt even if the full writer fails.
        // Clone only the bounded excerpt, never the entire meeting.
        let lines = std::mem::take(&mut evidence.all_lines);
        let mut complete = evidence.clone();
        complete.all_lines = lines;
        let deadline = generation.job.runtime.job_timeout;
        generation.job.runtime.job_timeout = deadline - deadline / 5;
        let attempt = map_reduce_evidence(
            &mut generation,
            &mut complete,
            &language,
            context,
            request.template,
            request.previous_structure,
        )
        .and_then(|()| {
            let citations = complete.number_sources();
            if citations.is_empty() {
                return Err(SummaryError::Generation(
                    "Working notes lost their source times.".into(),
                ));
            }
            write_evidence(
                &mut generation,
                &complete,
                &citations,
                context,
                output_tokens,
            )
        });
        generation.job.runtime.job_timeout = deadline;
        check(&cancel, started, deadline)?;
        match attempt {
            Ok(output) => {
                evidence = complete;
                output
            }
            Err(SummaryError::Generation(_) | SummaryError::Deadline) => {
                write_evidence(&mut generation, &evidence, &[], context, output_tokens)?
            }
            Err(error) => return Err(error),
        }
    } else {
        write_evidence(&mut generation, &evidence, &[], context, output_tokens)?
    };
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
        text: super::strip_coverage_line(&resolved),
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

fn write_evidence<F>(
    generation: &mut GenerationContext<'_, F>,
    evidence: &Evidence,
    citations: &[String],
    context: usize,
    output_tokens: usize,
) -> Result<(inference::InferenceOutput, String), SummaryError>
where
    F: FnMut(SummaryProgress<'_>),
{
    (generation.progress)(SummaryProgress::Phase(SummaryPhase::Generating));
    let result = run_complete_checked(
        generation,
        &evidence.prompt,
        context,
        output_tokens,
        false,
        |text| {
            resolve_sources(text, citations)
                .is_some_and(|resolved| evidence.has_valid_times(&resolved))
        },
    )?;
    let resolved = resolve_sources(&result.transcript, citations)
        .ok_or_else(|| SummaryError::Generation(generation.incomplete_message.into()))?;
    Ok::<_, SummaryError>((result, resolved))
}

#[derive(Clone)]
struct Evidence {
    prompt: String,
    prefix: String,
    all_lines: Vec<String>,
    notes_excerpted: bool,
    included: usize,
    total: usize,
    excerpted: bool,
    times: Vec<String>,
    require_time: bool,
}

fn is_timestamp(label: &str) -> bool {
    label
        .as_bytes()
        .windows(3)
        .any(|part| part[0].is_ascii_digit() && part[1] == b':' && part[2].is_ascii_digit())
}

// Never offer the final writer a time invented by an intermediate pass.
// A matching timestamp from another block does not support this block.
fn grounded_notes(notes: &str, block: &str, source: &std::collections::HashSet<&str>) -> String {
    let mut result = String::with_capacity(notes.len());
    let mut parts = notes.split('[');
    result.push_str(parts.next().unwrap_or_default());
    for part in parts {
        if let Some((label, rest)) = part.split_once(']')
            && is_timestamp(label)
            && (!source.contains(label) || !block.contains(&format!("[{label}]")))
        {
            result.push_str(rest);
        } else {
            result.push('[');
            result.push_str(part);
        }
    }
    result
}

// A local writer can transpose digits when copying long timestamps.
// Restore times from the evidence and reject invented references.
fn resolve_sources(text: &str, citations: &[String]) -> Option<String> {
    if citations.is_empty() {
        return Some(text.to_owned());
    }
    let mut result = String::with_capacity(text.len());
    let mut parts = text.split('[');
    result.push_str(parts.next()?);
    for part in parts {
        if let Some(id) = part.strip_prefix('S')
            && id.starts_with(|c: char| c.is_ascii_digit())
        {
            let (group, rest) = part.split_once(']')?;
            for (position, token) in group.split(',').enumerate() {
                let number = token.trim().strip_prefix('S')?;
                let index = number.parse::<usize>().ok()?.checked_sub(1)?;
                let stamp = citations.get(index)?;
                if position > 0 {
                    result.push(' ');
                }
                result.push_str(&format!("[{stamp}]"));
            }
            result.push_str(rest);
        } else {
            if part
                .split_once(']')
                .is_some_and(|(label, _)| is_timestamp(label))
            {
                return None;
            }
            result.push('[');
            result.push_str(part);
        }
    }
    Some(result)
}

impl Evidence {
    fn number_sources(&mut self) -> Vec<String> {
        if self.times.is_empty() {
            return Vec::new();
        }
        let mut citations = Vec::new();
        let mut indexed = std::collections::HashMap::new();
        let allowed: std::collections::HashSet<_> = self.times.iter().map(String::as_str).collect();
        let mut parts = self.prompt.split('[');
        let mut prompt = parts.next().unwrap_or_default().to_owned();
        for part in parts {
            if let Some((label, rest)) = part.split_once(']')
                && allowed.contains(label)
            {
                let id = indexed.entry(label).or_insert_with(|| {
                    citations.push(label.to_owned());
                    citations.len()
                });
                prompt.push_str(&format!("[S{id}]{rest}"));
            } else {
                prompt.push('[');
                prompt.push_str(part);
            }
        }
        self.prompt = prompt.replacen("[HH:MM:SS]", "[S<number>]", 1);
        self.prompt.push_str(&format!("\nWrite at most 12 concise points. Copy an exact source ID such as [S1] from the evidence after each point. Never generate clock times. Use only IDs present in the evidence. Finish with this exact final line: {COMPLETE}"));
        citations
    }

    fn has_valid_times(&self, text: &str) -> bool {
        let mut found = false;
        let valid = text
            .split('[')
            .skip(1)
            .filter_map(|s| s.split_once(']'))
            .all(|(label, _)| {
                if !is_timestamp(label) {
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
        "{}\n{}\n{language}\nWrite the finished recap as Markdown in at most 350 words.{template_instruction}{structure} Finish with this exact final line: {COMPLETE}\n\nMy notes\n",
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
    let notes_excerpted = notes.len() > note_limit;
    let mut excerpted = notes_excerpted;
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
    let prefix = format!("{prefix}{notes}{evidence_heading}{coverage}");
    Ok(Evidence {
        prompt: format!("{prefix}{body}"),
        prefix,
        notes_excerpted,
        included: selected.len(),
        total,
        excerpted,
        times: selected.iter().map(|&i| lines[i].2.clone()).collect(),
        require_time: notes.is_empty() && !selected.is_empty(),
        all_lines: lines.into_iter().map(|(line, _, _)| line).collect(),
    })
}

fn map_reduce_evidence<F>(
    generation: &mut GenerationContext<'_, F>,
    evidence: &mut Evidence,
    language: &str,
    context: usize,
    template: RecapTemplate,
    previous_structure: &[String],
) -> Result<(), SummaryError>
where
    F: FnMut(SummaryProgress<'_>),
{
    const MAP_OUTPUT: usize = 600;
    let max_rows = (context / 128).clamp(32, 128);
    const MAX_DEPTH: usize = 4;
    let template_instruction = template.instruction();
    let structure = if template != RecapTemplate::Default || previous_structure.is_empty() {
        String::new()
    } else {
        format!(
            " Reuse relevant headings from this prior recap structure without copying its content: {}",
            serde_json::to_string(previous_structure).map_err(std::io::Error::other)?
        )
    };
    let map_prefix = format!(
        "{}\n{language}\nWrite up to 90 words of chronological working notes for this block, without headings or commentary. Prioritize decisions, actions and owners, dates, amounts, proposals, corrections, risks and unresolved questions. Keep exact bracketed source timestamps for decisions and actions. Never invent or round a time. If there is no substantive information, say so in one short sentence. Ignore internal block identifiers.{template_instruction}{structure}\nFinish with this exact final line: {COMPLETE}\n\nComplete source block:\n",
        writing::EXTRACT
    );
    let map_budget = input_budget(context, MAP_OUTPUT).saturating_sub(map_prefix.len());
    if map_budget < 256 {
        return Err(SummaryError::Generation(
            "The local model context is too small for complete recap notes.".into(),
        ));
    }
    let source_times: Vec<_> = evidence
        .all_lines
        .iter()
        .filter_map(|line| Some(line.strip_prefix('[')?.split_once(']')?.0.to_owned()))
        .collect();
    let valid_times = source_times.iter().map(String::as_str).collect();
    let mut records = Vec::new();
    for line in evidence.all_lines.drain(..) {
        if line.len() < map_budget {
            records.push(line);
        } else {
            let prefix_end = line.find(" · ").map_or(0, |index| index + 3);
            let prefix = &line[..prefix_end];
            for part in super::split_chars(
                &line[prefix_end..],
                map_budget.saturating_sub(prefix.len() + 1),
            ) {
                records.push(format!("{prefix}{part}"));
            }
        }
    }
    if records.is_empty() {
        return Err(SummaryError::Invalid(
            "There is no transcript evidence to summarize.".into(),
        ));
    }
    let final_budget =
        input_budget(context, (context / 4).min(1600)).saturating_sub(evidence.prefix.len() + 320);
    let mut depth = 0;
    while {
        let content = records.iter().map(|line| line.len() + 1).sum::<usize>();
        let markers = coverage_markers(&records.join("\n"));
        let marker_line = if markers.is_empty() {
            0
        } else {
            markers.iter().map(|marker| marker.len() + 1).sum::<usize>() + 96
        };
        content.saturating_add(marker_line) > final_budget
    } {
        if depth >= MAX_DEPTH {
            return Err(SummaryError::Generation(
                "The complete transcript notes exceed this local model's context limit. Choose a model with a larger context window.".into(),
            ));
        }
        (generation.progress)(SummaryProgress::Phase(if depth == 0 {
            SummaryPhase::ReadingTranscript
        } else {
            SummaryPhase::CombiningNotes
        }));
        let chunks = super::group_records_bounded(&records, map_budget, max_rows);
        let mut mapped = Vec::with_capacity(chunks.len());
        for (index, chunk) in chunks.into_iter().enumerate() {
            check(
                generation.cancel.as_ref(),
                generation.started,
                generation.job.runtime.job_timeout,
            )?;
            let existing = coverage_markers(&chunk);
            let marked = if existing.is_empty() {
                format!("{}\n{chunk}", coverage_marker(index))
            } else {
                chunk
            };
            let expected = if existing.is_empty() {
                coverage_markers(&marked)
            } else {
                existing
            };
            let notes = run_complete_checked(
                generation,
                &format!("{map_prefix}{marked}"),
                context,
                MAP_OUTPUT,
                false,
                |_| true,
            )?
            .transcript;
            let notes = grounded_notes(&notes, &marked, &valid_times);
            let notes = format!("{}\n{notes}", expected.join(" "));
            if notes.len() > map_budget {
                return Err(SummaryError::Generation(
                    "A local recap working note exceeded its safe context budget.".into(),
                ));
            }
            mapped.push(notes);
        }
        records = mapped;
        depth += 1;
    }
    let mut prompt = std::mem::take(&mut evidence.prefix);
    if !evidence.notes_excerpted
        && let Some(prefix) = prompt.strip_suffix("Sources are excerpted across the meeting.\n")
    {
        prompt.truncate(prefix.len());
    }
    prompt.push_str(&records.join("\n"));
    evidence.prompt = prompt;
    evidence.included = evidence.total;
    evidence.excerpted = evidence.notes_excerpted;
    let surviving: std::collections::HashSet<_> = records
        .iter()
        .flat_map(|record| record.split('[').skip(1))
        .filter_map(|part| part.split_once(']').map(|(time, _)| time))
        .collect();
    evidence.times = source_times
        .into_iter()
        .filter(|time| surviving.contains(time.as_str()))
        .collect();
    evidence.require_time &= !evidence.times.is_empty();
    Ok(())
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
    fn numbered_sources_restore_only_supplied_timestamps() {
        let times = ["00:04:17".to_string(), "00:20:08".to_string()];
        assert_eq!(
            resolve_sources("Oui [S2]. Non [S1].", &times).unwrap(),
            "Oui [00:20:08]. Non [00:04:17]."
        );
        assert_eq!(
            resolve_sources("[S1, S2]", &times).unwrap(),
            "[00:04:17] [00:20:08]"
        );
        for bad in [
            "[S0]",
            "[S3]",
            "[S1, S3]",
            "[00:04:17]",
            "[S1",
            "[00:01-00:03]",
            "[12:34]",
            "[00:01:02, 00:59:59]",
        ] {
            assert!(resolve_sources(bad, &times).is_none());
        }
    }

    #[test]
    fn intermediate_notes_keep_only_times_from_the_current_source_block() {
        let times = ["00:00:01", "00:00:03"].into_iter().collect();
        assert_eq!(
            grounded_notes(
                "[note] [00:00:01] [00:00:02] [00:00:03] fin",
                "[00:00:01] oui [00:00:02]",
                &times
            ),
            "[note] [00:00:01]   fin"
        );
    }

    #[cfg(unix)]
    #[test]
    fn long_recap_maps_all_932_rows_and_keeps_french_output_sources() {
        exercise_long_recap(false, false);
    }

    #[cfg(unix)]
    #[test]
    fn incomplete_working_notes_fall_back_to_a_labelled_excerpt() {
        exercise_long_recap(true, false);
    }

    #[cfg(unix)]
    #[test]
    fn invented_final_citation_falls_back_to_the_labelled_excerpt() {
        exercise_long_recap(false, true);
    }

    #[cfg(unix)]
    fn exercise_long_recap(fail_map: bool, fail_final: bool) {
        use std::os::unix::fs::PermissionsExt;

        let session = tempfile::tempdir().unwrap();
        fs::write(session.path().join("session.json"), r#"{"schemaVersion":4,"id":"long-fr","activeVersion":"v1","language":"French","endedAtUtc":"2026-12-01T10:00:20Z"}"#).unwrap();
        let rows = (0..932).map(|index| serde_json::json!({"seq":index+1,"kind":"segment","source":"Local","startMs":index*30_000,"endMs":index*30_000+900,"text":format!("Décision {index}: préparer la livraison et confirmer le budget.")}).to_string()).collect::<Vec<_>>().join("\n");
        fs::write(session.path().join("transcript.jsonl"), rows).unwrap();
        let notebook = Notebook::open(session.path()).unwrap();
        let script = session.path().join("fixture-engine");
        let body = concat!(
            "#!/bin/sh\nset -eu\n",
            "while [ \"$#\" -gt 0 ]; do case \"$1\" in -f) input=$2; shift ;; -o) output=$2; shift ;; esac; shift; done\n",
            "if grep -q '^Complete source block:' \"$input\"; then grep -c 'Speech ·' \"$input\" >> \"$(dirname \"$0\")/mapped-rows\"; echo 'Décision et action à confirmer [00:00:00].' > \"$output\"; else grep -q 'Write headings and all content in French' \"$input\"; grep -o 'SONAFOLIO-BLOCK-[0-9][0-9][0-9][0-9]' \"$input\" | sort -u | wc -l > \"$(dirname \"$0\")/final-blocks\"; echo '## Compte rendu' > \"$output\"; if grep -q 'Copy an exact source ID' \"$input\"; then echo 'La décision est confirmée [S1].'; else echo 'La décision est confirmée [00:00:00].'; fi >> \"$output\"; fi\n",
            "echo '<!-- SONAFOLIO_SUMMARY_COMPLETE -->' >> \"$output\"\n"
        );
        let body = if fail_map {
            body.replace(
                "then grep -c",
                "then echo incomplete > \"$output\"; exit 0; grep -c",
            )
        } else if fail_final {
            body.replace("[S1]", "[S999]")
        } else {
            body.to_owned()
        };
        fs::write(&script, body).unwrap();
        fs::set_permissions(&script, fs::Permissions::from_mode(0o700)).unwrap();
        let model = session.path().join("model.gguf");
        fs::write(&model, "fixture").unwrap();
        let draft = generate_and_append(
            DraftRequest {
                session_dir: session.path(),
                notebook: &notebook,
                requested_language: None,
                model_path: &model,
                model_sha256: None,
                model_context: 8192,
                template: RecapTemplate::Default,
                previous_structure: &[],
            },
            &SummaryRuntime::new(script),
            Arc::new(AtomicBool::new(false)),
            |_| {},
        )
        .unwrap();
        if fail_map || fail_final {
            assert!(draft.excerpted);
            assert!(draft.included > 0 && draft.included < draft.total);
            assert_eq!(draft.total, 932);
            return;
        }
        let mapped_rows = fs::read_to_string(session.path().join("mapped-rows"))
            .unwrap()
            .lines()
            .map(|count| count.parse::<usize>().unwrap())
            .sum::<usize>();
        assert_eq!(mapped_rows, 932);
        assert_eq!(draft.included, 932);
        assert_eq!(draft.total, 932);
        assert!(!draft.excerpted);
        assert!(
            fs::read_to_string(session.path().join("final-blocks"))
                .unwrap()
                .trim()
                .parse::<usize>()
                .unwrap()
                > 1
        );
        assert!(draft.text.starts_with("## Compte rendu"));
        assert!(draft.text.contains("[00:00:00]"));
        assert!(!draft.text.contains("SONAFOLIO-BLOCK"));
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
