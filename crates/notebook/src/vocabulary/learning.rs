//! Bounded spelling-learning suggestions and conflict-aware vocabulary merges.
use crate::matters::MatterVocabulary;
use regex::Regex;
use std::{collections::BTreeMap, io, sync::OnceLock};
use unicode_normalization::{UnicodeNormalization, char::is_combining_mark};

const MAX_LCS_CELLS: usize = 65_536;
const MAX_INPUT_BYTES: usize = 1_048_576;

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SpellingCandidate {
    pub heard: String,
    pub correct: String,
    pub prompt_only: bool,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct LearningRequest {
    pub heard: String,
    pub correct: String,
    pub prompt_only: bool,
    pub replace_existing: bool,
}

/// Look up a heard spelling using the same trimmed NFC and case-insensitive key matching
/// used by learning merges.
pub fn correction_for<'a>(vocabulary: &'a MatterVocabulary, heard: &str) -> Option<&'a str> {
    correction_entry(&vocabulary.corrections, &normalize(heard))
        .map(|(_, correct)| correct.as_str())
}

#[derive(Clone, Copy)]
struct Token<'a> {
    start: usize,
    end: usize,
    text: &'a str,
}

/// Extract concise spelling-like changes from an explicit before/after edit.
/// Sentence rewrites, insertions, deletions, and oversized comparisons yield no candidates.
pub fn extract(before: &str, after: &str) -> Vec<SpellingCandidate> {
    if before.len().saturating_add(after.len()) > MAX_INPUT_BYTES {
        return Vec::new();
    }
    let before: String = before.nfc().collect();
    let after: String = after.nfc().collect();
    let old = tokens(&before);
    let new = tokens(&after);
    if old.is_empty() || new.is_empty() || old.len().saturating_mul(new.len()) > MAX_LCS_CELLS {
        return Vec::new();
    }
    let columns = new.len() + 1;
    let mut lcs = vec![0usize; (old.len() + 1) * columns];
    for i in (0..old.len()).rev() {
        for j in (0..new.len()).rev() {
            lcs[i * columns + j] = if old[i].text == new[j].text {
                lcs[(i + 1) * columns + j + 1] + 1
            } else {
                lcs[(i + 1) * columns + j].max(lcs[i * columns + j + 1])
            };
        }
    }

    let mut candidates = Vec::new();
    let (mut old_index, mut new_index) = (0usize, 0usize);
    while old_index < old.len() || new_index < new.len() {
        if old_index < old.len()
            && new_index < new.len()
            && old[old_index].text == new[new_index].text
        {
            old_index += 1;
            new_index += 1;
            continue;
        }
        let (old_start, new_start) = (old_index, new_index);
        while old_index < old.len() || new_index < new.len() {
            if old_index < old.len()
                && new_index < new.len()
                && old[old_index].text == new[new_index].text
            {
                break;
            }
            if old_index < old.len()
                && (new_index == new.len()
                    || lcs[(old_index + 1) * columns + new_index]
                        >= lcs[old_index * columns + new_index + 1])
            {
                old_index += 1;
            } else {
                new_index += 1;
            }
        }
        let old_count = old_index - old_start;
        let new_count = new_index - new_start;
        if old_count == 0 || new_count == 0 || old_count > 4 || new_count > 4 {
            continue;
        }
        let heard = before[old[old_start].start..old[old_index - 1].end].to_owned();
        let correct = after[new[new_start].start..new[new_index - 1].end].to_owned();
        let normalized_heard = letters(&heard);
        let normalized_correct = letters(&correct);
        if heard.encode_utf16().count() > 80
            || correct.encode_utf16().count() > 80
            || normalized_heard.is_empty()
            || normalized_correct.is_empty()
            || (normalized_heard == normalized_correct && heard == correct)
        {
            continue;
        }
        let heard_units: Vec<u16> = normalized_heard.encode_utf16().collect();
        let correct_units: Vec<u16> = normalized_correct.encode_utf16().collect();
        let max_length = heard_units.len().max(correct_units.len());
        let similarity = 1.0 - levenshtein(&heard_units, &correct_units) as f64 / max_length as f64;
        if similarity < 0.45 {
            continue;
        }
        let prompt_only = prefer_hint(&heard, &correct);
        let candidate = SpellingCandidate {
            heard,
            correct,
            prompt_only,
        };
        if !candidates.contains(&candidate) {
            candidates.push(candidate);
        }
    }
    candidates
}

/// Merge explicit spelling requests, rejecting ambiguous/conflicting correction mappings.
pub fn merge(
    current: &MatterVocabulary,
    requests: &[LearningRequest],
) -> io::Result<MatterVocabulary> {
    let mut requested = BTreeMap::<String, Vec<String>>::new();
    for request in requests.iter().filter(|request| !request.prompt_only) {
        let heard = normalize(&request.heard);
        let correct = normalize(&request.correct);
        requested
            .entry(lowercase(&heard))
            .or_default()
            .push(correct);
    }
    if requested.values().any(|corrections| {
        corrections
            .iter()
            .any(|first| corrections.iter().any(|second| first != second))
    }) {
        return Err(invalid(
            "The same heard spelling has different corrections. Use separate matter scopes or prompt only.",
        ));
    }

    let mut terms = current.terms.clone();
    let mut preferred_terms = current.preferred_terms.clone();
    let mut corrections = current.corrections.clone();
    for request in requests {
        let heard = normalize(&request.heard);
        let correct = normalize(&request.correct);
        if !valid_phrase(&heard) || !valid_phrase(&correct) {
            return Err(invalid(
                "Learn a short word or phrase of up to four words and 80 characters.",
            ));
        }
        if !request.prompt_only
            && let Some((_, existing)) = correction_entry(&corrections, &heard)
            && existing != &correct
            && !request.replace_existing
        {
            return Err(invalid(&format!(
                "\"{heard}\" already maps to \"{existing}\". Choose Replace existing mapping or prompt only."
            )));
        }
        remove_term(&mut terms, &correct);
        terms.insert(0, correct.clone());
        remove_term(&mut preferred_terms, &correct);
        preferred_terms.insert(0, correct.clone());
        if !request.prompt_only {
            set_correction(&mut corrections, &heard, &correct);
        }
    }
    Ok(MatterVocabulary {
        terms,
        preferred_terms,
        corrections,
    })
}

/// Apply only an editor's explicit delta to fresh state, retaining corrections learned in
/// another window and rejecting edits that would silently overwrite a concurrent correction.
pub fn apply_editor_changes(
    current: &MatterVocabulary,
    baseline: &MatterVocabulary,
    edited: &MatterVocabulary,
) -> io::Result<MatterVocabulary> {
    let mut terms = current
        .terms
        .iter()
        .filter(|term| !contains_term(&baseline.terms, term) || contains_term(&edited.terms, term))
        .cloned()
        .collect::<Vec<_>>();
    for term in &edited.terms {
        if !contains_term(&terms, term) {
            terms.push(term.clone());
        }
    }

    let mut corrections = current.corrections.clone();
    for (heard, before) in &baseline.corrections {
        let current_entry = if correction_entry(&edited.corrections, heard).is_none() {
            correction_entry(&corrections, heard)
        } else {
            None
        };
        if current_entry.is_some_and(|(_, now)| now != before) {
            return Err(conflict(heard, "removing"));
        }
        if let Some((current_key, _)) = current_entry {
            let current_key = current_key.clone();
            corrections.remove(&current_key);
        }
    }
    for (heard, correct) in &edited.corrections {
        let before = correction_entry(&baseline.corrections, heard).map(|(_, value)| value);
        if before == Some(correct) {
            continue;
        }
        if let Some((_, now)) = correction_entry(&corrections, heard)
            && Some(now) != before
            && now != correct
        {
            return Err(conflict(heard, "editing"));
        }
        set_correction(&mut corrections, heard, correct);
    }
    let mut preferred_terms = current
        .preferred_terms
        .iter()
        .filter(|term| {
            contains_term(&terms, term)
                && (!contains_term(&baseline.preferred_terms, term)
                    || contains_term(&edited.preferred_terms, term))
        })
        .cloned()
        .collect::<Vec<_>>();
    for term in &edited.preferred_terms {
        if !contains_term(&baseline.preferred_terms, term)
            && contains_term(&terms, term)
            && !contains_term(&preferred_terms, term)
        {
            preferred_terms.push(term.clone());
        }
    }
    Ok(MatterVocabulary {
        terms,
        corrections,
        preferred_terms,
    })
}

fn tokens(text: &str) -> Vec<Token<'_>> {
    word_regex()
        .find_iter(text)
        .map(|matched| Token {
            start: matched.start(),
            end: matched.end(),
            text: matched.as_str(),
        })
        .collect()
}

fn word_regex() -> &'static Regex {
    static WORDS: OnceLock<Regex> = OnceLock::new();
    WORDS.get_or_init(|| {
        Regex::new(r"[\p{L}\p{M}\p{N}]+(?:['’\-‐‑][\p{L}\p{M}\p{N}]+)*")
            .expect("spelling token regex is valid")
    })
}

/// An acronym can sound like an ordinary word. Avoid promoting such a
/// correction to a case-insensitive replacement across unrelated meetings.
pub fn prefer_hint(heard: &str, correct: &str) -> bool {
    let len = heard.encode_utf16().count();
    ambiguous_words().contains(&heard.to_lowercase().as_str())
        || len <= 2
        || (correct.chars().any(char::is_uppercase)
            && !correct.chars().any(char::is_lowercase)
            && heard.chars().any(char::is_lowercase))
        || (len <= 5
            && !heard.chars().any(char::is_uppercase)
            && !correct.chars().any(char::is_uppercase))
}

fn ambiguous_words() -> &'static [&'static str] {
    &[
        "a", "à", "on", "in", "to", "for", "the", "and", "or", "is", "was", "can", "may", "will",
        "mark", "bill", "rose", "le", "la", "de", "du", "des", "un", "une", "je", "il", "elle",
        "et", "ou",
    ]
}

fn normalize(text: &str) -> String {
    text.trim().nfc().collect()
}

fn letters(text: &str) -> String {
    text.nfd()
        .filter(|character| character.is_alphanumeric() && !is_combining_mark(*character))
        .flat_map(char::to_lowercase)
        .collect()
}

fn lowercase(text: &str) -> String {
    text.chars()
        .flat_map(char::to_lowercase)
        .collect::<String>()
        .nfc()
        .collect()
}

fn valid_phrase(phrase: &str) -> bool {
    phrase.encode_utf16().count() <= 80
        && !phrase.chars().any(char::is_control)
        && phrase.chars().any(char::is_alphanumeric)
        && (1..=4).contains(&tokens(phrase).len())
}

fn contains_term(terms: &[String], wanted: &str) -> bool {
    terms
        .iter()
        .any(|term| lowercase(term) == lowercase(wanted))
}

fn remove_term(terms: &mut Vec<String>, wanted: &str) {
    let wanted = lowercase(wanted);
    terms.retain(|term| lowercase(term) != wanted);
}

fn correction_entry<'a>(
    corrections: &'a BTreeMap<String, String>,
    wanted: &str,
) -> Option<(&'a String, &'a String)> {
    let wanted = lowercase(wanted);
    corrections
        .iter()
        .find(|(heard, _)| lowercase(heard) == wanted)
}

fn set_correction(corrections: &mut BTreeMap<String, String>, heard: &str, correct: &str) {
    if let Some((key, _)) = correction_entry(corrections, heard) {
        corrections.insert(key.clone(), correct.to_owned());
    } else {
        corrections.insert(heard.to_owned(), correct.to_owned());
    }
}

fn levenshtein(left: &[u16], right: &[u16]) -> usize {
    let mut previous = (0..=right.len()).collect::<Vec<_>>();
    let mut current = vec![0; right.len() + 1];
    for (i, &left_unit) in left.iter().enumerate() {
        current[0] = i + 1;
        for (j, &right_unit) in right.iter().enumerate() {
            current[j + 1] = (previous[j] + usize::from(left_unit != right_unit))
                .min(previous[j + 1] + 1)
                .min(current[j] + 1);
        }
        std::mem::swap(&mut previous, &mut current);
    }
    previous[right.len()]
}

fn conflict(heard: &str, action: &str) -> io::Error {
    invalid(&format!(
        "The spelling for \"{heard}\" changed in another window. Reload vocabulary before {action} it."
    ))
}

fn invalid(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;
    use std::fs;

    fn vocab(terms: &[&str], preferred: &[&str], corrections: &[(&str, &str)]) -> MatterVocabulary {
        MatterVocabulary {
            terms: terms.iter().map(|value| (*value).to_owned()).collect(),
            preferred_terms: preferred.iter().map(|value| (*value).to_owned()).collect(),
            corrections: corrections
                .iter()
                .map(|(heard, correct)| ((*heard).to_owned(), (*correct).to_owned()))
                .collect(),
        }
    }

    #[test]
    fn extracts_unicode_spelling_changes_and_marks_ambiguous_short_words_prompt_only() {
        let candidates = extract(
            "Please ask Borealys for the figure.",
            "Please ask Boréalys for the figure.",
        );
        assert_eq!(
            candidates,
            [SpellingCandidate {
                heard: "Borealys".into(),
                correct: "Boréalys".into(),
                prompt_only: false,
            }]
        );
        assert!(prefer_hint("Solide", "SOLEAD"));
        let ambiguous = extract("A legal meeting", "À legal meeting");
        assert_eq!(ambiguous.len(), 1);
        assert!(ambiguous[0].prompt_only);
        assert!(extract("we signed today", "we signed this today").is_empty());
        assert!(extract("we spoke today", "we spoke").is_empty());
        assert!(extract("a b c d e f g", "one two three four five six seven").is_empty());
        assert!(extract(&"old ".repeat(150_000), &"new ".repeat(150_000)).is_empty());
    }

    #[test]
    fn merge_supports_prompt_only_replacement_conflicts_and_idempotence() {
        let current = vocab(&["Old", "Acme"], &["Acme"], &[("acme", "Acme")]);
        let request = LearningRequest {
            heard: " ACME ".into(),
            correct: "Acme Corporation".into(),
            prompt_only: false,
            replace_existing: false,
        };
        assert!(merge(&current, std::slice::from_ref(&request)).is_err());
        let replacement = LearningRequest {
            replace_existing: true,
            ..request.clone()
        };
        let changed = merge(&current, std::slice::from_ref(&replacement)).unwrap();
        assert_eq!(
            changed.corrections.get("acme").map(String::as_str),
            Some("Acme Corporation")
        );
        assert_eq!(changed.terms[0], "Acme Corporation");
        assert_eq!(
            merge(&changed, std::slice::from_ref(&replacement)).unwrap(),
            changed
        );
        assert_eq!(
            correction_for(&changed, "  ACME "),
            Some("Acme Corporation")
        );
        let accented = vocab(&[], &[], &[("Boréalys", "Borealys Ltd.")]);
        assert_eq!(
            correction_for(&accented, " BORE\u{301}ALYS "),
            Some("Borealys Ltd.")
        );

        let prompt_only = LearningRequest {
            heard: "borealys".into(),
            correct: "Boréalys".into(),
            prompt_only: true,
            replace_existing: false,
        };
        let prompted = merge(&current, &[prompt_only]).unwrap();
        assert!(prompted.terms.iter().any(|term| term == "Boréalys"));
        assert!(!prompted.corrections.contains_key("borealys"));

        let conflict = [
            LearningRequest {
                heard: "xword".into(),
                correct: "first".into(),
                prompt_only: false,
                replace_existing: true,
            },
            LearningRequest {
                heard: " XWORD ".into(),
                correct: "second".into(),
                prompt_only: false,
                replace_existing: true,
            },
        ];
        assert!(merge(&MatterVocabulary::default(), &conflict).is_err());
        assert!(
            merge(
                &MatterVocabulary::default(),
                &[LearningRequest {
                    heard: "one two three four five".into(),
                    correct: "replacement".into(),
                    prompt_only: false,
                    replace_existing: false,
                }]
            )
            .is_err()
        );
    }

    #[test]
    fn editor_delta_preserves_concurrent_learning_and_merges_preferred_toggles() {
        let baseline = vocab(&["Existing", "Remove"], &["Existing"], &[("heard", "old")]);
        let current = vocab(
            &["Existing", "Remove", "Learned"],
            &["Existing", "Remove", "Learned"],
            &[("heard", "old"), ("new heard", "new correct")],
        );
        let edited = vocab(&["Existing", "Learned"], &["Learned"], &[("heard", "old")]);
        let merged = apply_editor_changes(&current, &baseline, &edited).unwrap();
        assert_eq!(merged.terms, ["Existing", "Learned"]);
        assert_eq!(merged.preferred_terms, ["Learned"]);
        assert_eq!(
            merged.corrections.get("new heard").map(String::as_str),
            Some("new correct")
        );

        let concurrent_conflict = vocab(
            &["Existing"],
            &["Existing"],
            &[("heard", "changed elsewhere")],
        );
        assert!(
            apply_editor_changes(
                &concurrent_conflict,
                &baseline,
                &vocab(&["Existing"], &["Existing"], &[])
            )
            .is_err()
        );
        let edited_correction = vocab(&["Existing"], &["Existing"], &[("heard", "my edit")]);
        assert!(apply_editor_changes(&concurrent_conflict, &baseline, &edited_correction).is_err());

        let preferred_baseline = vocab(&["Old"], &[], &[]);
        let preferred_current = vocab(&["Old", "Concurrent"], &["Concurrent"], &[]);
        let preferred_edited = vocab(&["Old", "Concurrent"], &["Old"], &[]);
        let preferred_result =
            apply_editor_changes(&preferred_current, &preferred_baseline, &preferred_edited)
                .unwrap();
        assert_eq!(preferred_result.preferred_terms, ["Concurrent", "Old"]);
    }

    #[test]
    fn matter_edit_changes_only_vocabulary_and_is_idempotent() {
        let temp = tempfile::tempdir().unwrap();
        let matter_dir = temp.path().join("matters/m-1");
        fs::create_dir_all(&matter_dir).unwrap();
        let matter_path = matter_dir.join("matter.json");
        fs::write(&matter_path, r#"{"schemaVersion":2,"id":"m-1","name":"Review","unknownMatter":{"keep":true},"vocabulary":{"terms":[],"corrections":{},"preferredTerms":[],"unknownVocab":"preserve"},"roster":[{"id":"p1","name":"Alex","unknownMember":9}]}"#).unwrap();
        let edited = crate::matters::edit_vocabulary(temp.path(), "m-1", |current| {
            merge(
                current,
                &[LearningRequest {
                    heard: "borealys".into(),
                    correct: "Boréalys".into(),
                    prompt_only: false,
                    replace_existing: false,
                }],
            )
        })
        .unwrap();
        assert!(
            edited
                .vocabulary
                .terms
                .iter()
                .any(|term| term == "Boréalys")
        );
        let raw: Value = serde_json::from_slice(&fs::read(&matter_path).unwrap()).unwrap();
        assert_eq!(raw["unknownMatter"]["keep"], true);
        assert_eq!(raw["vocabulary"]["unknownVocab"], "preserve");
        assert_eq!(raw["roster"][0]["unknownMember"], 9);
        let before = fs::read(&matter_path).unwrap();
        crate::matters::edit_vocabulary(temp.path(), "m-1", |current| Ok(current.clone())).unwrap();
        assert_eq!(fs::read(&matter_path).unwrap(), before);
    }
}
