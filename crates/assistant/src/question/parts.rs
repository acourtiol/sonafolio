use crate::{chat_store::AnswerLine, evidence::EvidenceContext};

/// Split independent questions, keeping a conjunction inside a name or list intact.
pub(super) fn requested(question: &str) -> Vec<&str> {
    let mut parts = Vec::new();
    let mut start = 0;
    let mut quote_end = None;
    for (i, c) in question.char_indices() {
        if let Some(end) = quote_end {
            if c == end {
                quote_end = None;
            }
            continue;
        }
        if matches!(c, '"' | '«' | '“') {
            quote_end = Some(match c {
                '«' => '»',
                '“' => '”',
                _ => '"',
            });
            continue;
        }
        if i <= start {
            continue;
        }
        let rest = &question[i..];
        let after = if c == '?' {
            rest[1..].trim_start()
        } else if question[..i].ends_with(|p: char| p.is_whitespace() || p == ',') {
            let word = rest.split_whitespace().next().unwrap_or_default();
            if !word.eq_ignore_ascii_case("and") && !word.eq_ignore_ascii_case("et") {
                continue;
            }
            rest[word.len()..].trim_start()
        } else {
            continue;
        };
        let opening = after
            .split(|ch: char| !ch.is_alphabetic())
            .next()
            .unwrap_or_default();
        // “Who sends the quote and when?” asks about one event. Leave an elliptical
        // conjunction with its subject unless the user started a new question.
        if c != '?'
            && !question[..i].trim_end().ends_with('?')
            && after[opening.len()..]
                .trim_start()
                .chars()
                .next()
                .is_none_or(|next| matches!(next, '?' | '.' | '!'))
        {
            continue;
        }
        if matches!(
            opening.to_lowercase().as_str(),
            "what"
                | "which"
                | "who"
                | "where"
                | "when"
                | "why"
                | "how"
                | "quel"
                | "quelle"
                | "quels"
                | "quelles"
                | "qui"
                | "où"
                | "quand"
                | "pourquoi"
                | "comment"
        ) {
            parts.push(question[start..i].trim_end_matches([',', ' ', '?']));
            start = question.len() - after.len();
        }
    }
    if !parts.is_empty() {
        parts.push(question[start..].trim());
    }
    parts
}

pub(super) fn requested_source(part: &str) -> Option<&'static str> {
    let text = part.to_lowercase();
    if text.contains(" or ") || text.contains(" ou ") {
        return None;
    }
    if [
        "on the slide",
        "from the slide",
        "the slide show",
        "the slides show",
        "sur la diapositive",
        "sur le tableau de recette",
        "montre le support projeté",
    ]
    .iter()
    .any(|phrase| text.contains(phrase))
        || (text.contains("appears on") && text.contains("slide"))
    {
        Some("slide")
    } else if [
        "in the notes",
        "according to the notes",
        "dans les notes",
        "selon les notes",
    ]
    .iter()
    .any(|phrase| text.contains(phrase))
    {
        Some("note")
    } else if [
        "in the transcript",
        "according to the transcript",
        "dans la transcription",
        "selon la transcription",
    ]
    .iter()
    .any(|phrase| text.contains(phrase))
    {
        Some("")
    } else {
        None
    }
}

/// Include a short list of actual prompt references when the question asks what
/// a particular source shows. Reserve the same bounded space before fitting evidence.
const HINT_BYTES: usize = 64;

pub(super) fn hint_budget(question: &str, parts: &[&str]) -> usize {
    let single = [question];
    let tasks = if parts.is_empty() { &single } else { parts };
    tasks
        .iter()
        .filter(|part| requested_source(part).is_some())
        .count()
        * HINT_BYTES
}

pub(super) fn prompt_question(
    question: &str,
    parts: &[&str],
    evidence: Option<&EvidenceContext<'_>>,
) -> String {
    let single = [question];
    let tasks = if parts.is_empty() { &single } else { parts };
    tasks
        .iter()
        .enumerate()
        .map(|(index, part)| {
            let mut line = super::sanitize_marker_text(part);
            if !parts.is_empty() {
                line = format!("{}. {line}", index + 1);
            }
            if let Some((source, evidence)) = requested_source(part).zip(evidence) {
                let labels = evidence.labels_for_kind(source).take(5).collect::<Vec<_>>();
                if (1..=4).contains(&labels.len()) {
                    let label = if source.is_empty() {
                        "transcript"
                    } else {
                        source
                    };
                    let hint = format!(" ({label} evidence: {})", labels.join(", "));
                    if hint.len() <= HINT_BYTES {
                        line.push_str(&hint);
                    }
                }
            }
            line
        })
        .collect::<Vec<_>>()
        .join("\n")
}

pub(super) struct Checked {
    pub text: String,
    pub lines: Vec<AnswerLine>,
    pub warnings: usize,
    pub missing: usize,
    pub supported_parts: usize,
}

fn numbered_bullet(line: &str) -> Option<(usize, &str)> {
    let line = line.trim().trim_start_matches(['-', '*', ' ']);
    let digits = line.find(|c: char| !c.is_ascii_digit())?;
    let number = line[..digits].parse::<usize>().ok()?.checked_sub(1)?;
    let text = line[digits..].strip_prefix(['.', ')', ':'])?.trim();
    Some((number, text))
}

pub(super) fn check(
    evidence: &EvidenceContext<'_>,
    sessions: &[String],
    question: &str,
    parts: &[&str],
    text: &str,
) -> Checked {
    if parts.is_empty() {
        let (lines, warnings) =
            evidence.validate_for_sources(text, sessions, requested_source(question));
        return Checked {
            text: text.to_owned(),
            warnings,
            supported_parts: usize::from(lines.iter().any(|l| l.is_claim && !l.unverifiable)),
            lines,
            missing: 0,
        };
    }
    // A cited bullet belongs only to the part identified by the model. A correct
    // answer for one part cannot silently mark a second part as answered.
    let mut answers: Vec<Vec<(&str, AnswerLine)>> = (0..parts.len()).map(|_| Vec::new()).collect();
    for (index, claim) in text.lines().filter_map(numbered_bullet) {
        let Some(part) = parts.get(index) else {
            continue;
        };
        let (lines, _) = evidence.validate_for_sources(claim, sessions, requested_source(part));
        if let Some(line) = lines
            .into_iter()
            .find(|line| line.is_claim && !line.unverifiable && !line.chips.is_empty())
        {
            answers[index].push((claim, line));
        }
    }
    let mut checked = Checked {
        text: String::new(),
        lines: Vec::new(),
        warnings: 0,
        missing: 0,
        supported_parts: 0,
    };
    let french = super::question_language(question)
        .is_some_and(|(cue, _)| cue.starts_with("Répondez"))
        || parts.iter().any(|part| {
            matches!(
                part.split_whitespace()
                    .next()
                    .unwrap_or_default()
                    .to_lowercase()
                    .as_str(),
                "qui" | "quel" | "quels" | "quelle" | "quelles" | "où" | "quand" | "comment"
            )
        });
    let mut markdown = Vec::new();
    for (part, answers) in parts.iter().zip(answers) {
        if answers.is_empty() {
            let part = part.trim_end_matches(['?', ' ', '.']);
            let message = if french {
                format!("Réponse non vérifiée pour « {part} ».")
            } else {
                format!("Couldn’t verify an answer for “{part}”.")
            };
            markdown.push(message.clone());
            checked.lines.push(AnswerLine {
                text: message,
                ..Default::default()
            });
            checked.missing += 1;
        } else {
            checked.supported_parts += 1;
            for (claim, line) in answers {
                markdown.push(format!("- {claim}"));
                checked.lines.push(line);
            }
        }
    }
    checked.text = markdown.join("\n");
    checked
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_only_independent_questions() {
        assert_eq!(
            requested(
                "Où aura lieu la remise de Boréalys, et quel quai montre le support projeté ?"
            ),
            [
                "Où aura lieu la remise de Boréalys",
                "quel quai montre le support projeté ?"
            ]
        );
        assert_eq!(
            requested("Which venue? Who signed? And when?"),
            ["Which venue", "Who signed", "when?"]
        );
        assert!(requested("Who agreed to the site and room?").is_empty());
        assert!(requested("Et pour le devis, qui s’en charge et quand ?").is_empty());
        assert!(requested("Who said “where and when?” yesterday?").is_empty());
        assert_eq!(requested_source("Who prepared the slide?"), None);
        assert_eq!(
            requested_source("Which loading bay appears on the Atlas slide?"),
            Some("slide")
        );
    }
}
