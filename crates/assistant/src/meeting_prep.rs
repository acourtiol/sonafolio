//! Prepare an upcoming meeting from an invitation and explicitly selected local notebooks.
use crate::{
    COMPLETE, GenerationContext, SummaryError, SummaryRuntime, check, inference,
    run_complete_checked, sha256_file, spread_indices, timestamp_now, writing,
};
use localscribe_notebook::{Notebook, NotebookListing};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeSet,
    path::Path,
    sync::{Arc, atomic::AtomicBool},
    time::Instant,
};

pub const MAX_SOURCES: usize = 3;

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
    let tokens = |s: &str| {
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
    };
    let a = tokens(invite);
    let b = tokens(title);
    let shared = a.intersection(&b).count();
    if shared == 0 {
        return 0;
    }
    if a == b { 100 + shared } else { shared }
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

fn notebook_excerpt(listing: &NotebookListing) -> Result<Option<String>, SummaryError> {
    let annotations = Notebook::read_annotations(&listing.path)?;
    let mut marked = Vec::new();
    for entry in annotations
        .entries
        .iter()
        .rev()
        .filter(|e| {
            matches!(e.kind.as_str(), "Decision" | "Question")
                || (e.kind == "Action" && !e.completed())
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
    match Notebook::open_transcript(&listing.path) {
        Ok(book) => {
            let rows: Vec<_> = book
                .transcript
                .iter()
                .filter(|r| !r.marker && !r.text.trim().is_empty())
                .collect();
            if !rows.is_empty() {
                let per_row = (1400 / (blocks.len() + 1)) / rows.len().min(5);
                let samples = spread_indices(rows.len(), 5)
                    .map(|i| {
                        let r = rows[i];
                        let label = excerpt(&r.label, per_row / 3);
                        format!(
                            "{label}: {}",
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
    let limit = 1400 / blocks.len();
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
    pub sources: &'a [NotebookListing],
    pub french: bool,
    pub model: &'a Path,
    pub expected_sha256: Option<&'a str>,
}

pub fn generate(
    request: Request<'_>,
    runtime: &SummaryRuntime,
    cancel: Arc<AtomicBool>,
) -> Result<Brief, SummaryError> {
    if runtime.is_remote() {
        return Err(SummaryError::Invalid(
            "Meeting preparation requires an on-device model.".into(),
        ));
    }
    if !runtime.has_local_executable() || !request.model.is_file() {
        return Err(SummaryError::Invalid(
            "Set up the local assistant first.".into(),
        ));
    }
    if request.invitation.trim().is_empty() || request.sources.len() > MAX_SOURCES {
        return Err(SummaryError::Invalid(
            "Choose an invitation and up to three related notebooks.".into(),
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
    for listing in request.sources {
        check(&cancel, started, runtime.job_timeout)?;
        if let Some(content) = notebook_excerpt(listing)? {
            sources.push(Source {
                id: listing.id.clone(),
                title: listing.title.clone(),
            });
            records.push(serde_json::json!({"source": format!("M{}",sources.len()), "title": excerpt(&listing.title, 100), "meeting_date": listing.started_at_utc.as_deref().map(|v| excerpt(v, 32)), "content": content}));
        }
    }
    let language = if request.french {
        format!("Write the brief in French. {}", writing::FRENCH)
    } else {
        "Write the brief in English.".into()
    };
    let prompt = format!(
        "{}\n{}\n{language} Cite each factual point with a supplied source label in square brackets, such as [Invite]. Use [M1] only if M1 is present. Write section headings in the requested language. Finish with the literal marker {COMPLETE} on its own line.\n\n{}",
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
        |text| valid_sources(text, sources.len()),
    )?;
    check(&cancel, started, runtime.job_timeout)?;
    Ok(Brief {
        model: output.model_file(request.model),
        text: output.transcript,
        sources,
        created_at: timestamp_now(),
    })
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
