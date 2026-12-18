pub mod learning;
pub mod store;

use crate::matters::{self, Matter, MatterVocabulary};
use regex::{Regex, RegexBuilder};
use std::{borrow::Cow, collections::BTreeMap, path::Path};
use unicode_normalization::{UnicodeNormalization, char::is_combining_mark};

/// A user-confirmed spelling alternative. It never rewrites raw speech.
#[derive(Clone, Debug)]
pub struct SpellingHint {
    pub heard: String,
    pub preferred: String,
    pattern: Regex,
}

impl SpellingHint {
    fn new(heard: &str, preferred: &str) -> Option<Self> {
        if [heard, preferred]
            .iter()
            .any(|s| s.trim().is_empty() || s.len() > 96 || s.chars().any(char::is_control))
        {
            return None;
        }
        let pattern = RegexBuilder::new(&expression(heard))
            .case_insensitive(true)
            .build()
            .ok()?;
        Some(Self {
            heard: heard.into(),
            preferred: preferred.into(),
            pattern,
        })
    }

    /// A cue can propose a name. Capitalization alone cannot establish one.
    pub fn supported_by(&self, line: &str) -> bool {
        self.suggestion(line).is_some()
    }

    pub fn suggestion(&self, line: &str) -> Option<std::ops::Range<usize>> {
        self.pattern
            .find_iter(line)
            .find(|m| {
                let before = &line[..m.start()];
                let after = &line[m.end()..];
                if before.chars().next_back().is_some_and(word_character)
                    || after.chars().next().is_some_and(word_character)
                {
                    return false;
                }
                let cue = before
                    .trim_end_matches(|c: char| c.is_whitespace() || matches!(c, '«' | '"' | '“'))
                    .rsplit(|c: char| !c.is_alphabetic())
                    .next()
                    .unwrap_or("")
                    .to_lowercase();
                cue == "chez"
                    || (m.as_str().starts_with(char::is_uppercase)
                        && matches!(
                            cue.as_str(),
                            "entreprise"
                                | "société"
                                | "groupe"
                                | "équipe"
                                | "projet"
                                | "nommé"
                                | "nommée"
                                | "appelé"
                                | "appelée"
                                | "project"
                                | "company"
                                | "team"
                                | "called"
                                | "named"
                        ))
                    || after
                        .trim_start()
                        .split(|c: char| !word_character(c))
                        .next()
                        .is_some_and(|s| {
                            matches!(
                                s.to_lowercase().as_str(),
                                "inc" | "ltd" | "sas" | "sarl" | "gmbh" | "llc"
                            )
                        })
            })
            .map(|m| m.range())
    }
}

/// Resolve the library containing the session. A standalone copied notebook can
/// still be opened when its collections are unavailable.
pub fn session_library(session: &Path) -> Option<&Path> {
    let sessions = session.parent()?;
    if sessions.file_name()? != "sessions" {
        return None;
    }
    sessions.parent()
}

pub fn collections(library: &Path, ids: &[String]) -> Vec<Matter> {
    ids.iter()
        .filter_map(|id| matters::open(library, id).ok().flatten())
        .collect()
}

/// An unavailable preferences file does not prevent recording or opening a notebook.
/// The vocabulary editor reports errors when the user explicitly opens it.
pub fn local_vocabulary() -> MatterVocabulary {
    store::VocabularyStore::local()
        .and_then(|store| store.load())
        .unwrap_or_default()
}

#[derive(Default)]
pub struct Corrections(Vec<(Regex, String)>);

impl Corrections {
    /// One literal whole-word edit. A meeting edit can preserve capitalization
    /// distinctions even though device-wide vocabulary rules ignore case.
    pub fn spelling(heard: &str, correct: &str, match_case: bool) -> std::io::Result<Self> {
        let request = learning::LearningRequest {
            heard: heard.trim().to_owned(),
            correct: correct.trim().to_owned(),
            prompt_only: false,
            replace_existing: false,
        };
        learning::merge(&MatterVocabulary::default(), std::slice::from_ref(&request))?;
        let regex = RegexBuilder::new(&expression(&request.heard.nfc().collect::<String>()))
            .case_insensitive(!match_case)
            .build()
            .map_err(std::io::Error::other)?;
        Ok(Self(vec![(regex, request.correct)]))
    }

    pub fn for_session(session: &Path, ids: &[String]) -> Self {
        let global = local_vocabulary();
        let collections = session_library(session)
            .map(|library| collections(library, ids))
            .unwrap_or_default();
        Self::with_global(Some(&global), &collections)
    }

    pub fn new(collections: &[Matter]) -> Self {
        Self::with_global(None, collections)
    }

    pub fn with_global(global: Option<&MatterVocabulary>, collections: &[Matter]) -> Self {
        let mut replacements = BTreeMap::new();
        let layers = global
            .into_iter()
            .chain(collections.iter().map(|matter| &matter.vocabulary));
        for layer in layers {
            for (heard, replacement) in &layer.corrections {
                let normalized: String = heard.nfc().collect();
                if !normalized.trim().is_empty() {
                    replacements
                        .insert(normalized.to_lowercase(), (normalized, replacement.clone()));
                }
            }
        }
        let mut replacements: Vec<_> = replacements.into_values().collect();
        replacements
            .sort_by_cached_key(|(heard, _)| std::cmp::Reverse(heard.encode_utf16().count()));
        Self(
            replacements
                .into_iter()
                .filter_map(|(heard, replacement)| {
                    let pattern = expression(&heard);
                    let rule = RegexBuilder::new(&pattern)
                        .case_insensitive(true)
                        .build()
                        .ok()?;
                    Some((rule, replacement))
                })
                .collect(),
        )
    }

    pub fn first_match(&self, line: &str) -> Option<std::ops::Range<usize>> {
        let (pattern, _) = self.0.first()?;
        pattern
            .find_iter(line)
            .find(|m| {
                !line[..m.start()]
                    .chars()
                    .next_back()
                    .is_some_and(word_character)
                    && !line[m.end()..].chars().next().is_some_and(word_character)
            })
            .map(|m| m.range())
    }

    pub fn apply<'a>(&self, raw: &'a str) -> Cow<'a, str> {
        if self.0.is_empty() {
            return Cow::Borrowed(raw);
        }
        let mut text: String = raw.nfc().collect();
        for (rule, replacement) in &self.0 {
            let mut cursor = 0;
            let mut output = String::new();
            for matched in rule.find_iter(&text) {
                let left = text[..matched.start()].chars().next_back();
                let right = text[matched.end()..].chars().next();
                if left.is_some_and(word_character) || right.is_some_and(word_character) {
                    continue;
                }
                output.push_str(&text[cursor..matched.start()]);
                output.push_str(replacement);
                cursor = matched.end();
            }
            if cursor > 0 {
                output.push_str(&text[cursor..]);
                text = output;
            }
        }
        Cow::Owned(text)
    }
}

fn expression(heard: &str) -> String {
    let normalized = heard.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut buffer = [0; 4];
    let mut result = String::new();
    for character in normalized.chars() {
        match character {
            ' ' => result.push_str(r"\s+"),
            '\'' | '’' => result.push_str("['’]"),
            '-' | '‐' | '‑' => result.push_str("[-‐‑]"),
            other => result.push_str(&regex::escape(other.encode_utf8(&mut buffer))),
        }
    }
    result
}

fn word_character(character: char) -> bool {
    character.is_alphanumeric()
        || is_combining_mark(character)
        || matches!(character, '_' | '\'' | '’' | '-' | '‐' | '‑')
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rules_match_accented_whole_terms_and_later_collections_take_precedence() {
        let sample = |corrections: &[(&str, &str)]| Matter {
            vocabulary: matters::MatterVocabulary {
                corrections: corrections
                    .iter()
                    .map(|(heard, replacement)| (heard.to_string(), replacement.to_string()))
                    .collect(),
                ..Default::default()
            },
            ..Default::default()
        };
        let rules = Corrections::new(&[
            sample(&[
                ("Boréalys", "Boréalise"),
                ("l'appel-oral", "la rencontre"),
                (".net", "$NET"),
            ]),
            sample(&[("BORÉALYS", "Boréalys SAS")]),
        ]);
        assert_eq!(
            rules.apply("bore\u{301}alys à L’APPEL‑ORAL avec .NET."),
            "Boréalys SAS à la rencontre avec $NET."
        );
        assert_eq!(
            rules.apply("SuperBoréalys et Boréalys-world"),
            "SuperBoréalys et Boréalys-world"
        );
    }

    #[test]
    fn global_rules_apply_without_collections_and_tagged_rules_can_override_them() {
        let global = MatterVocabulary {
            corrections: BTreeMap::from([
                ("boréalis".into(), "Boréalis International".into()),
                ("quebec".into(), "Québec".into()),
            ]),
            ..Default::default()
        };
        let collection = Matter {
            vocabulary: MatterVocabulary {
                corrections: BTreeMap::from([("BORÉALIS".into(), "Boréalis SAS".into())]),
                ..Default::default()
            },
            ..Default::default()
        };
        let alone = Corrections::with_global(Some(&global), &[]);
        assert_eq!(
            alone.apply("Boréalis, quebec"),
            "Boréalis International, Québec"
        );
        let tagged = Corrections::with_global(Some(&global), &[collection]);
        assert_eq!(tagged.apply("Boréalis, quebec"), "Boréalis SAS, Québec");
    }
}
