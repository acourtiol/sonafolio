//! Prepare a meeting using the invitation and bounded evidence from the active library.
use crate::{
    COMPLETE, GenerationContext, SummaryError, SummaryRuntime, check, inference,
    run_complete_checked, sha256_file, spread_indices, timestamp_now, writing,
};
use serde::{Deserialize, Serialize};
use sonafolio_notebook::{Notebook, NotebookListing};
use std::{
    collections::BTreeSet,
    path::Path,
    sync::{Arc, atomic::AtomicBool},
    time::Instant,
};

pub const MAX_SOURCES: usize = 8;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Source {
    pub id: String,
    pub title: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Brief {
    pub text: String,
    pub sources: Vec<Source>,
    pub created_at: String,
    pub model: String,
}

/// Orders the choices in the UI. An unrelated recent notebook can still be selected manually.
pub fn relevance(invite: &str, title: &str) -> usize {
    let a = tokens(invite);
    let b = tokens(title);
    let shared = a.intersection(&b).count();
    if shared == 0 {
        0
    } else if a == b {
        100 + shared
    } else {
        shared
    }
}
pub(crate) fn tokens(s: &str) -> BTreeSet<String> {
    s.to_lowercase()
        .split(|c: char| !c.is_alphanumeric())
        .filter(|s| {
            s.len() > 2
                && !matches!(
                    *s,
                    "the"
                        | "and"
                        | "with"
                        | "les"
                        | "des"
                        | "pour"
                        | "avec"
                        | "meeting"
                        | "réunion"
                        | "weekly"
                        | "hebdo"
                        | "sync"
                )
        })
        .map(str::to_owned)
        .collect::<BTreeSet<_>>()
}

fn excerpt(value: &str, bytes: usize) -> String {
    let mut result = String::new();
    let mut encoded = 0;
    for ch in value
        .split(COMPLETE)
        .flat_map(str::chars)
        .filter(|c| !c.is_control() || matches!(c, '\n' | '\t'))
    {
        // The invitation and notebooks go into JSON strings in the model's context.
        encoded += if matches!(ch, '"' | '\\' | '\n' | '\t') {
            2
        } else {
            ch.len_utf8()
        };
        if encoded > bytes {
            break;
        }
        result.push(ch);
    }
    result
}

// Prefer matching evidence over evenly spaced excerpts. Break ties in favor
// of recent updates and restore chronology before passing them to the model.
pub(crate) fn focus<'a>(
    texts: impl Iterator<Item = &'a str>,
    query: &BTreeSet<String>,
    limit: usize,
) -> Vec<usize> {
    let mut ranked = Vec::new();
    let mut count = 0;
    for (index, text) in texts.enumerate() {
        count += 1;
        if !query.is_empty() {
            let score = tokens(text).intersection(query).count();
            if score > 0 {
                ranked.push((score, index));
                ranked.sort_unstable_by(|a, b| b.cmp(a));
                ranked.truncate(limit);
            }
        }
    }
    if ranked.is_empty() {
        return spread_indices(count, limit).collect();
    }
    let mut indices: Vec<_> = ranked.into_iter().map(|(_, i)| i).collect();
    indices.sort_unstable();
    indices
}

fn notebook_excerpt(
    listing: &NotebookListing,
    query: &BTreeSet<String>,
    budget: usize,
) -> Result<Option<String>, SummaryError> {
    let annotations = Notebook::read_annotations(&listing.path)?;
    let mut marked = Vec::new();
    for entry in annotations
        .entries
        .iter()
        .rev()
        .filter(|e| {
            e.kind == "Decision"
                || (matches!(e.kind.as_str(), "Question" | "Action") && !e.completed())
        })
        .take(6)
    {
        marked.push(format!(
            "{} {}: {}",
            entry.kind,
            excerpt(entry.owner().unwrap_or_default(), 70),
            excerpt(&entry.text, 150)
        ));
    }
    marked.reverse();
    let mut blocks = Vec::new();
    if !marked.is_empty() {
        blocks.push(("Marked", marked.join("\n")));
    }
    if !annotations.notes.trim().is_empty() {
        blocks.push(("Notes", excerpt(&annotations.notes, 1400)));
    }
    let slides: Vec<_> = annotations
        .slides
        .iter()
        .filter_map(|s| {
            let text = s.ocr_text.as_deref()?.trim();
            (!text.is_empty()).then_some((s.elapsed_ms / 1000, text))
        })
        .collect();
    if !slides.is_empty() {
        let selected = focus(slides.iter().map(|(_, text)| *text), query, 3);
        let excerpts = selected
            .into_iter()
            .map(|i| format!("@{}s {}", slides[i].0, excerpt(slides[i].1, 240)))
            .collect::<Vec<_>>();
        blocks.push(("Slides", excerpts.join("\n")));
    }
    match Notebook::open_transcript(&listing.path) {
        Ok(book) => {
            let rows: Vec<_> = book
                .transcript
                .iter()
                .filter(|r| !r.marker && !r.text.trim().is_empty())
                .collect();
            if !rows.is_empty() {
                let allowance = budget / (blocks.len() + 1);
                let selected = focus(
                    rows.iter().map(|r| r.text.as_str()),
                    query,
                    (allowance / 120).clamp(1, 5),
                );
                let per_row = allowance / selected.len();
                let samples = selected
                    .into_iter()
                    .map(|i| {
                        let r = rows[i];
                        let label = excerpt(&r.label, per_row / 3);
                        format!(
                            "@{}s {label}: {}",
                            r.start_ms / 1000,
                            excerpt(&r.text, per_row.saturating_sub(label.len() + 3))
                        )
                    })
                    .collect::<Vec<_>>();
                blocks.push(("Speech", samples.join("\n")));
            }
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound && !blocks.is_empty() => {}
        Err(e) => return Err(e.into()),
    }
    if blocks.is_empty() {
        return Ok(None);
    }
    let limit = budget / blocks.len();
    Ok(Some(
        blocks
            .into_iter()
            .map(|(label, text)| format!("{label}: {}", excerpt(&text, limit - label.len() - 3)))
            .collect::<Vec<_>>()
            .join("\n"),
    ))
}

pub struct Request<'a> {
    /// Event details as plain text, in the order displayed in the agenda.
    pub invitation: &'a str,
    /// Separate agenda text keeps participant names and dates out of fallback retrieval.
    pub agenda: &'a str,
    pub sources: &'a [NotebookListing],
    pub output_language: &'a str,
    pub model: &'a Path,
    pub expected_sha256: Option<&'a str>,
}

pub fn generate(
    request: Request<'_>,
    runtime: &SummaryRuntime,
    cancel: Arc<AtomicBool>,
) -> Result<Brief, SummaryError> {
    generate_with_library(request, runtime, cancel, None)
}

/// Only the desktop supplies the explicitly active private library.
pub fn generate_with_library(
    request: Request<'_>,
    runtime: &SummaryRuntime,
    cancel: Arc<AtomicBool>,
    library: Option<&Path>,
) -> Result<Brief, SummaryError> {
    generate_with_documents(request, runtime, cancel, library, &[], &Default::default())
}

pub fn generate_with_documents(
    request: Request<'_>,
    runtime: &SummaryRuntime,
    cancel: Arc<AtomicBool>,
    library: Option<&Path>,
    documents: &[(String, String, String)],
    matched: &std::collections::BTreeMap<String, String>,
) -> Result<Brief, SummaryError> {
    if !runtime.has_local_executable() || !request.model.is_file() {
        return Err(SummaryError::Invalid(
            "Set up the local assistant first.".into(),
        ));
    }
    if request.invitation.trim().is_empty() || request.sources.len() > MAX_SOURCES {
        return Err(SummaryError::Invalid(
            "Choose an invitation and up to eight related notebooks.".into(),
        ));
    }
    let started = Instant::now();
    check(&cancel, started, runtime.job_timeout)?;
    if let Some(expected) = request.expected_sha256
        && !sha256_file(request.model, &cancel, started, runtime.job_timeout)?
            .eq_ignore_ascii_case(expected)
    {
        return Err(SummaryError::Invalid(
            "The local assistant model failed verification.".into(),
        ));
    }
    let mut sources = Vec::new();
    let mut records =
        vec![serde_json::json!({"source": "Invite", "content": excerpt(request.invitation, 2000)})];
    let mut pages = Vec::new();
    let title = request.invitation.lines().next().unwrap_or_default();
    let mut query = tokens(title);
    {
        let agenda = request
            .agenda
            .split_whitespace()
            .filter(|w| !w.contains("://") && !w.contains('@'))
            .take(64)
            .collect::<Vec<_>>()
            .join(" ");
        query.extend(tokens(&excerpt(&agenda, 500)));
    }
    if let Some(root) = library {
        let mut terms: Vec<_> = query
            .clone()
            .into_iter()
            .filter(|t| t.len() <= 80)
            .collect();
        terms.sort_by_key(|t| std::cmp::Reverse(t.len()));
        // Limit searches and recheck cancellation between local document scans.
        for term in terms.into_iter().take(2) {
            check(&cancel, started, runtime.job_timeout)?;
            pages.extend(sonafolio_notebook::document_import::search_documents(
                root, &term, None,
            )?);
        }
        // The same page may be returned with two different snippets. Keep
        // only its best match, even if another document ranks between them.
        pages.sort_by_cached_key(|p| {
            (
                std::cmp::Reverse(
                    query.intersection(&tokens(&p.title)).count()
                        + query.intersection(&tokens(&p.text)).count(),
                ),
                p.document_id.clone(),
                p.page_number,
            )
        });
        let mut seen = BTreeSet::new();
        pages.retain(|p| seen.insert((p.document_id.clone(), p.page_number)));
        pages.truncate(3);
    }
    let budget =
        (4200 / (request.sources.len() + pages.len() + documents.len().min(3)).max(1)).min(1400);
    let mut ids = BTreeSet::new();
    for listing in request.sources {
        check(&cancel, started, runtime.job_timeout)?;
        // Automatically retrieved cross-series evidence is scoped to the matching
        // passage. Do not fetch that notebook's unrelated notes.
        let content = match matched.get(&listing.id) {
            Some(text) => Some(text.clone()),
            None => notebook_excerpt(listing, &query, budget)?,
        };
        if let Some(content) = content {
            ids.extend(listing.matter_ids.iter().cloned());
            sources.push(Source {
                id: listing.id.clone(),
                title: listing.title.clone(),
            });
            records.push(serde_json::json!({"source": format!("M{}",sources.len()), "title": excerpt(&listing.title, 100), "meeting_date": listing.started_at_utc.as_deref().map(|v| excerpt(v, 32)), "content": excerpt(&content,budget)}));
        }
    }
    for (id, name, text) in documents.iter().take(3) {
        let lines: Vec<_> = text
            .lines()
            .filter(|line| !line.trim().is_empty())
            .take(5000)
            .collect();
        let content = focus(lines.iter().copied(), &query, 5)
            .into_iter()
            .map(|n| lines[n])
            .collect::<Vec<_>>()
            .join("\n");
        sources.push(Source {
            id: format!("drive:{id}"),
            title: name.clone(),
        });
        records.push(serde_json::json!({"source":format!("M{}",sources.len()),"title":excerpt(name,100),"content":excerpt(&content,budget)}));
    }
    for page in pages {
        let title = format!("{} · p. {}", excerpt(&page.title, 100), page.page_number);
        sources.push(Source {
            id: format!("document:{}:{}", page.document_id, page.page_number),
            title: title.clone(),
        });
        records.push(serde_json::json!({"source":format!("M{}",sources.len()),"title":title,"content":excerpt(&page.text,budget)}));
    }
    let language = crate::language_instruction(Some(request.output_language), None)?;
    let spelling = super::terminology::guidance(
        library,
        &ids.into_iter().collect::<Vec<_>>(),
        records.iter().filter_map(|r| r["content"].as_str()),
    );
    let figures: Vec<_> = records
        .iter()
        .map(|record| {
            let mut values = large_numbers(record["content"].as_str().unwrap_or_default());
            values.extend(large_numbers(record["title"].as_str().unwrap_or_default()));
            values.extend(large_numbers(
                record["meeting_date"].as_str().unwrap_or_default(),
            ));
            values
        })
        .collect();
    let mut anchors = String::new();
    for (record, values) in records.iter().zip(&figures) {
        for value in values.iter().filter(|v| v.len() <= 16).take(4) {
            anchors.push_str(&format!(
                " {value} [{}]",
                record["source"].as_str().unwrap_or_default()
            ));
        }
    }
    let prompt = format!(
        "{}\n{}\n{language}{spelling} Cite each factual point with a supplied source label in square brackets, such as [Invite]. Keep each number with its evidence label. Number and citation pairs (grouping separators removed) are{anchors}. Use [M1] only if M1 is present. Write section headings in the requested language. Finish with the literal marker {COMPLETE} on its own line.\n\n{}",
        writing::PREP,
        writing::STYLE,
        serde_json::Value::Array(records)
    );
    let mut progress = |_: crate::SummaryProgress<'_>| {};
    let mut generation = GenerationContext {
        job: inference::Job::new(runtime),
        model: request.model,
        cancel: &cancel,
        started,
        progress: &mut progress,
        incomplete_message: "The model could not finish a meeting brief with valid source labels.",
    };
    let output = run_complete_checked(
        &mut generation,
        &prompt,
        crate::calibration::CONTEXT as usize,
        650,
        false,
        |text| valid_sources(text, sources.len()) && supported_figures(text, &figures),
    )?;
    check(&cancel, started, runtime.job_timeout)?;
    Ok(Brief {
        model: inference::model_file(request.model),
        text: output.transcript,
        sources,
        created_at: timestamp_now(),
    })
}

// Canonicalize whole numbers with four or more digits, including grouped
// thousands. Short numbers such as times and day numbers are too ambiguous.
fn large_numbers(text: &str) -> BTreeSet<String> {
    let mut result = BTreeSet::new();
    let mut rest = text;
    while let Some(at) = rest.find(|c: char| c.is_ascii_digit()) {
        rest = &rest[at..];
        let n = rest.bytes().take_while(u8::is_ascii_digit).count();
        let mut digits = rest[..n].to_owned();
        rest = &rest[n..];
        if n <= 3 {
            while let Some(next) = rest.strip_prefix([' ', '\u{a0}', '\u{202f}', ',', '.']) {
                if next.bytes().take_while(u8::is_ascii_digit).count() != 3 {
                    break;
                }
                digits.push_str(&next[..3]);
                rest = &next[3..];
            }
        }
        if digits.len() >= 4 {
            result.insert(digits);
        }
    }
    result
}

// A syntactically valid reference can still point at the wrong record.
// Require a trailing source for each large figure and allow adjacent labels.
fn supported_figures(text: &str, sources: &[BTreeSet<String>]) -> bool {
    let mut pending = BTreeSet::new();
    let mut rest = text;
    while let Some((claim, tail)) = rest.split_once('[') {
        if !claim.trim_matches([' ', ',', '\t']).is_empty() && !pending.is_empty() {
            return false;
        }
        pending.extend(large_numbers(claim));
        let Some((label, next)) = tail.split_once(']') else {
            return false;
        };
        let index = if label == "Invite" {
            Some(0)
        } else {
            label
                .strip_prefix('M')
                .and_then(|n| n.parse::<usize>().ok())
        };
        let Some(values) = index.and_then(|i| sources.get(i)) else {
            return false;
        };
        pending.retain(|number| !values.contains(number));
        rest = next;
    }
    pending.is_empty() && large_numbers(rest).is_empty()
}

fn valid_sources(brief: &str, notebooks: usize) -> bool {
    let mut cited = false;
    for (label, _) in brief.split('[').skip(1).filter_map(|s| s.split_once(']')) {
        if label != "Invite" && !(1..=notebooks).any(|n| label == format!("M{n}")) {
            return false;
        }
        cited = true;
    }
    cited
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn budget_must_be_grounded_in_the_cited_record() {
        let records = [
            large_numbers("7 décembre 2026"),
            large_numbers("budget 18\u{202f}000 euros"),
        ];
        assert!(supported_figures(
            "2026 [Invite]. 18,000 euros [M1]",
            &records
        ));
        assert!(supported_figures("2026 and 18000 [Invite] [M1]", &records));
        assert!(!supported_figures(
            "18 000 euros [Invite]. Other [M1]",
            &records
        ));
        assert!(!supported_figures("Proposal [M1]. 17 000 euros", &records));
        assert!(!supported_figures("118000 euros [M1]", &records));
    }

    #[test]
    fn prep_selects_relevant_late_slides_and_preserves_chronology() {
        let texts = [
            "intro",
            "Atlas",
            "unrelated",
            "Atlas budgets",
            "more",
            "Atlas follow-up",
        ];
        assert_eq!(
            focus(texts.into_iter(), &tokens("Weekly Atlas budgets"), 2),
            vec![3, 5]
        );
        assert_eq!(focus(texts.into_iter(), &tokens("Other"), 2), vec![0, 5]);
    }

    #[test]
    fn project_terms_rank_above_meeting_boilerplate() {
        assert!(
            relevance("Atlas weekly sync", "Atlas") > relevance("Atlas plan", "Atlas follow-up")
        );
        assert_eq!(relevance("Weekly meeting", "Weekly delivery"), 0);
        assert_eq!(relevance("Réunion Boréalys", "Boréalys"), 101);
    }

    #[test]
    fn boundaries_apply_to_untrusted_unicode_and_the_completion_marker() {
        assert_eq!(excerpt(&format!("été{COMPLETE}\u{0}\n世界"), 10), "été\n世");
        let text = excerpt(&"\n\\\"été".repeat(200), 100);
        assert!(serde_json::to_string(&text).unwrap().len() <= 102);
    }

    #[test]
    fn a_brief_must_cite_only_the_invite_and_supplied_notebooks() {
        assert!(valid_sources("Agenda [Invite]. Devis [M2].", 2));
        assert!(!valid_sources("Budget [Invite]. Approuvé [M2].", 1));
        assert!(!valid_sources("Agenda [Invite]. Approval [Finance].", 1));
        assert!(!valid_sources("A claim without a source", 0));
    }
}
