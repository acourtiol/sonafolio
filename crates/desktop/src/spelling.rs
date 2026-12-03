use crate::{
    Reader,
    appearance::{colors, language},
    button,
    text_entry::TextEntry,
};
use gpui::{Context, Entity, ListAlignment, ListState, Role, Subscription, div, prelude::*, px};
use localscribe_assistant::SummaryStore;
use localscribe_notebook::{
    Notebook, TranscriptRow, lock_session,
    matters::{self, MatterVocabulary},
    vocabulary::{
        self,
        learning::{self, LearningRequest, SpellingCandidate},
        store::VocabularyStore,
    },
};
use std::{
    io,
    path::{Path, PathBuf},
};

pub(super) struct SpellingReview {
    version: String,
    saved_line: TranscriptRow,
    scopes: Vec<SpellingScope>,
    scope_index: usize,
    entries: Vec<SpellingEntry>,
}

struct SpellingScope {
    collection: Option<String>,
    label: String,
    vocabulary: MatterVocabulary,
}

struct SpellingEntry {
    heard: Entity<TextEntry>,
    correct: Entity<TextEntry>,
    prompt_only: bool,
    replace: Option<Replacement>,
    _observe: [Subscription; 2],
}

#[derive(Clone, PartialEq, Eq)]
struct Replacement {
    heard: String,
    correct: String,
    previous: String,
}

impl SpellingEntry {
    fn new(candidate: SpellingCandidate, cx: &mut Context<Reader>) -> Self {
        let locale = language(cx);
        let heard = cx.new(|cx| {
            TextEntry::with_value(
                cx.focus_handle(),
                locale.pick("As transcribed", "Tel que transcrit"),
                candidate.heard,
            )
        });
        let correct = cx.new(|cx| {
            TextEntry::with_value(
                cx.focus_handle(),
                locale.pick("Preferred spelling", "Orthographe préférée"),
                candidate.correct,
            )
        });
        let observe = [
            cx.observe(&heard, |_, _, cx| cx.notify()),
            cx.observe(&correct, |_, _, cx| cx.notify()),
        ];
        Self {
            heard,
            correct,
            prompt_only: candidate.prompt_only,
            replace: None,
            _observe: observe,
        }
    }

    fn replacement(
        &self,
        vocabulary: &MatterVocabulary,
        cx: &Context<Reader>,
    ) -> Option<Replacement> {
        if self.prompt_only {
            return None;
        }
        let heard = self.heard.read(cx).value().trim();
        let correct = self.correct.read(cx).value().trim();
        let previous = learning::correction_for(vocabulary, heard)?;
        (previous != correct).then(|| Replacement {
            heard: heard.to_owned(),
            correct: correct.to_owned(),
            previous: previous.to_owned(),
        })
    }

    fn request(
        &self,
        vocabulary: &MatterVocabulary,
        cx: &Context<Reader>,
    ) -> (LearningRequest, Option<Replacement>) {
        let replace = self
            .replacement(vocabulary, cx)
            .filter(|replacement| self.replace.as_ref() == Some(replacement));
        (
            LearningRequest {
                heard: self.heard.read(cx).value().trim().to_owned(),
                correct: self.correct.read(cx).value().trim().to_owned(),
                prompt_only: self.prompt_only,
                replace_existing: replace.is_some(),
            },
            replace,
        )
    }
}

impl SpellingReview {
    pub fn render(&self, cx: &mut Context<Reader>) -> impl IntoElement {
        let locale = language(cx);
        let palette = colors(cx);
        let mut scope_buttons = div().flex().flex_wrap().gap_2();
        if self.scopes.len() > 1 {
            for (index, scope) in self.scopes.iter().enumerate() {
                let label = if self.scope_index == index {
                    format!("✓ {}", scope.label)
                } else {
                    scope.label.clone()
                };
                scope_buttons = scope_buttons.child(button(
                    ("spelling-scope", index),
                    label,
                    move |reader, cx| {
                        if let Some(review) = &mut reader.spelling_review {
                            review.scope_index = index;
                            for item in &mut review.entries {
                                item.replace = None;
                            }
                            cx.notify();
                        }
                    },
                    cx,
                ));
            }
        } else {
            scope_buttons = scope_buttons.child(self.scopes[0].label.clone());
        }
        let selected = &self.scopes[self.scope_index].vocabulary;
        let mut entries = div()
            .id("spelling-review-entries")
            .max_h(px(258.))
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .gap_2();
        for (index, entry) in self.entries.iter().enumerate() {
            let conflict = entry.replacement(selected, cx);
            let row = div()
                .flex()
                .flex_col()
                .gap_2()
                .rounded_md()
                .border_1()
                .border_color(palette.border)
                .p_2()
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .gap_2()
                        .child(entry.heard.clone())
                        .child(entry.correct.clone()),
                )
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .gap_2()
                        .child(button(
                            ("spelling-mode", index),
                            if entry.prompt_only {
                                locale.pick(
                                    "Guide transcription only",
                                    "Guider la transcription uniquement",
                                )
                            } else {
                                locale.pick(
                                    "Correct matching text",
                                    "Corriger le texte correspondant",
                                )
                            }
                            .into(),
                            move |reader, cx| {
                                if let Some(entry) = reader
                                    .spelling_review
                                    .as_mut()
                                    .and_then(|review| review.entries.get_mut(index))
                                {
                                    entry.prompt_only = !entry.prompt_only;
                                    entry.replace = None;
                                    cx.notify();
                                }
                            },
                            cx,
                        ))
                        .child(button(
                            ("spelling-remove", index),
                            locale.pick("Remove", "Retirer").into(),
                            move |reader, cx| {
                                if let Some(review) = &mut reader.spelling_review
                                    && index < review.entries.len()
                                {
                                    review.entries.remove(index);
                                    cx.notify();
                                }
                            },
                            cx,
                        )),
                )
                .when_some(conflict, |item, conflict| {
                    let caption = locale.pick(
                        format!("Current correction · {}", conflict.previous),
                        format!("Correction actuelle · {}", conflict.previous),
                    );
                    let label = if entry.replace.as_ref() == Some(&conflict) {
                        locale.pick(
                            "✓ Replace existing correction",
                            "✓ Remplacer la correction existante",
                        )
                    } else {
                        locale.pick(
                            "Replace existing correction",
                            "Remplacer la correction existante",
                        )
                    };
                    item.child(
                        div()
                            .flex()
                            .flex_wrap()
                            .gap_2()
                            .items_center()
                            .child(div().text_sm().child(caption))
                            .child(button(
                                ("spelling-replace", index),
                                label.into(),
                                move |reader, cx| {
                                    if let Some(entry) = reader
                                        .spelling_review
                                        .as_mut()
                                        .and_then(|review| review.entries.get_mut(index))
                                    {
                                        entry.replace = (entry.replace.as_ref() != Some(&conflict))
                                            .then(|| conflict.clone());
                                        cx.notify();
                                    }
                                },
                                cx,
                            )),
                    )
                });
            entries = entries.child(row);
        }
        div()
            .flex()
            .flex_col()
            .gap_2()
            .p_3()
            .rounded_md()
            .bg(palette.surface)
            .child(
                div()
                    .id("spelling-review-title")
                    .role(Role::Heading)
                    .aria_level(2)
                    .aria_label(locale.pick("Remember a spelling", "Mémoriser une orthographe"))
                    .child(locale.pick("Remember a spelling", "Mémoriser une orthographe")),
            )
            .child(scope_buttons)
            .when(self.entries.is_empty(), |panel| {
                panel.child(locale.pick(
                    "Add a short word or phrase to remember.",
                    "Ajoutez un mot ou une courte expression à mémoriser.",
                ))
            })
            .child(entries)
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap_2()
                    .child(button(
                        "spelling-add",
                        locale
                            .pick("Add a spelling", "Ajouter une orthographe")
                            .into(),
                        Reader::add_spelling_entry,
                        cx,
                    ))
                    .when(!self.entries.is_empty(), |row| {
                        row.child(button(
                            "spelling-apply",
                            locale
                                .pick("Save spellings", "Enregistrer les orthographes")
                                .into(),
                            Reader::save_spelling_learning,
                            cx,
                        ))
                    })
                    .child(button(
                        "spelling-done",
                        locale
                            .pick("Keep correction only", "Garder la correction seule")
                            .into(),
                        |reader, cx| {
                            if !reader.loading {
                                reader.spelling_review = None;
                                reader.status.clear();
                                cx.notify();
                            }
                        },
                        cx,
                    )),
            )
    }
}

impl Reader {
    pub(super) fn begin_spelling_review(
        &mut self,
        candidates: Vec<SpellingCandidate>,
        cx: &mut Context<Self>,
    ) {
        let (Some(book), Some(session)) = (&self.notebook, &self.local_path) else {
            return;
        };
        let Some(saved_line) = book.transcript.get(self.selected).cloned() else {
            return;
        };
        let locale = language(cx);
        let mut scopes = vec![SpellingScope {
            collection: None,
            label: locale
                .pick(
                    "All recordings on this computer",
                    "Tous les enregistrements sur cet ordinateur",
                )
                .into(),
            vocabulary: vocabulary::local_vocabulary(),
        }];
        if let Some(library) = vocabulary::session_library(session) {
            scopes.extend(
                vocabulary::collections(library, &book.matter_ids)
                    .into_iter()
                    .filter(|matter| !matter.archived)
                    .map(|matter| SpellingScope {
                        label: matter.name,
                        collection: Some(matter.id),
                        vocabulary: matter.vocabulary,
                    }),
            );
        }
        let version = book.active_version.clone();
        let entries = candidates
            .into_iter()
            .map(|candidate| SpellingEntry::new(candidate, cx))
            .collect();
        self.spelling_review = Some(SpellingReview {
            version,
            saved_line,
            scopes,
            scope_index: 0,
            entries,
        });
    }

    fn add_spelling_entry(&mut self, cx: &mut Context<Self>) {
        if !self.loading
            && let Some(review) = &mut self.spelling_review
        {
            review.entries.push(SpellingEntry::new(
                SpellingCandidate {
                    heard: String::new(),
                    correct: String::new(),
                    prompt_only: false,
                },
                cx,
            ));
            cx.notify();
        }
    }

    fn save_spelling_learning(&mut self, cx: &mut Context<Self>) {
        if self.loading {
            return;
        }
        let (Some(review), Some(path)) = (&self.spelling_review, self.local_path.clone()) else {
            return;
        };
        let scope_index = review.scope_index;
        let scope = &review.scopes[scope_index];
        let (requests, confirmations): (Vec<_>, Vec<_>) = review
            .entries
            .iter()
            .map(|entry| entry.request(&scope.vocabulary, cx))
            .unzip();
        let locale = language(cx);
        if requests.is_empty() || learning::merge(&MatterVocabulary::default(), &requests).is_err()
        {
            self.status = locale.pick(
                "Enter a spelling and its correction of up to four words and 80 characters. Each heard spelling needs one correction.",
                "Saisissez une orthographe et sa correction, de quatre mots et 80 caractères au maximum. Chaque orthographe doit avoir une seule correction.",
            ).into();
            cx.notify();
            return;
        }
        let version = review.version.clone();
        let row = review.saved_line.clone();
        let collection = scope.collection.clone();
        let label = scope.label.clone();
        self.loading = true;
        self.status = locale
            .pick("Saving spellings…", "Enregistrement des orthographes…")
            .into();
        cx.notify();
        cx.spawn(async move |reader, cx| {
            let result = cx.background_spawn(async move {
                let result = publish_spellings(&path, &version, &row, collection.as_deref(), &requests, &confirmations);
                let updated = if result.is_err() { scope_vocabulary(&path, collection.as_deref()).ok() } else { None };
                (result, updated)
            }).await;
            _ = reader.update(cx, |reader, cx| {
                reader.loading = false;
                let locale = language(cx);
                match result {
                    (Ok(()), _) => {
                        reader.spelling_review = None;
                        reader.status = locale.pick(format!("Spellings saved · {label}"), format!("Orthographes enregistrées · {label}"));
                        reader.refresh_vocabulary_projection(cx);
                    }
                    (Err(error), updated) => {
                        if let Some(updated) = updated
                            && let Some(review) = &mut reader.spelling_review
                        {
                            review.scopes[scope_index].vocabulary = updated;
                        }
                        reader.status = locale.pick(
                            format!("The transcript correction was saved. Could not remember the spelling. {error}"),
                            format!("La correction de la transcription est enregistrée. Impossible de mémoriser l’orthographe. {error}"),
                        );
                    }
                }
                cx.notify();
            });
        }).detach();
    }

    pub(super) fn refresh_vocabulary_projection(&mut self, cx: &mut Context<Self>) {
        let Some(book) = &self.notebook else {
            return;
        };
        let Some(path) = self.vocabulary_notebook_path() else {
            return;
        };
        let (id, version) = (book.id.clone(), book.active_version.clone());
        let worker_path = path.clone();
        cx.spawn(async move |reader, cx| {
            let result = cx
                .background_spawn(async move { Notebook::open_version(&worker_path, &version) })
                .await;
            _ = reader.update(cx, |reader, cx| {
                if reader.editing_notebook()
                    || reader.vocabulary_notebook_path().as_ref() != Some(&path)
                {
                    return;
                }
                let Ok(next) = result else {
                    return;
                };
                let Some(current) = &reader.notebook else {
                    return;
                };
                if current.id != id
                    || next.id != id
                    || current.active_version != next.active_version
                {
                    return;
                }
                let changed = current
                    .transcript
                    .iter()
                    .map(|row| row.text.as_str())
                    .ne(next.transcript.iter().map(|row| row.text.as_str()));
                if changed && reader.local_path.is_some() {
                    let version = next.active_version.clone();
                    cx.background_spawn(async move {
                        let _ = SummaryStore::mark_transcript_stale(&path, &version);
                    })
                    .detach();
                }
                let current_row = current.transcript.get(reader.selected);
                let selection = current_row
                    .and_then(|selected| {
                        next.transcript
                            .iter()
                            .position(|row| same_line(row, selected))
                    })
                    .unwrap_or_else(|| {
                        reader.selected.min(next.transcript.len().saturating_sub(1))
                    });
                if current.transcript.len() != next.transcript.len() {
                    reader.list =
                        ListState::new(next.transcript.len(), ListAlignment::Top, px(240.));
                }
                reader.notebook = Some(next);
                reader.select(selection, cx);
                cx.notify();
            });
        })
        .detach();
    }

    fn vocabulary_notebook_path(&self) -> Option<PathBuf> {
        self.local_path.clone().or_else(|| {
            self.snapshot
                .as_ref()
                .map(|directory| directory.path().join("notebook"))
        })
    }
}

fn publish_spellings(
    path: &Path,
    version: &str,
    row: &TranscriptRow,
    collection: Option<&str>,
    requests: &[LearningRequest],
    confirmations: &[Option<Replacement>],
) -> io::Result<()> {
    let update = |current: &MatterVocabulary| {
        // Collection writers acquire the library lock first. Match that ordering when
        // rechecking the chosen session and its collection membership.
        let _session_guard = lock_session(path)?;
        let book = Notebook::open_version(path, version)?;
        if collection.is_some_and(|id| !book.matter_ids.iter().any(|tag| tag == id))
            || !book
                .transcript
                .iter()
                .any(|active| same_line(active, row) && active.text == row.text && !active.marker)
        {
            return Err(io::Error::new(
                io::ErrorKind::WouldBlock,
                "The saved line or its collection changed. Reopen spelling review.",
            ));
        }
        for replacement in confirmations.iter().flatten() {
            if let Some(previous) = learning::correction_for(current, &replacement.heard)
                && previous != replacement.previous
                && previous != replacement.correct
            {
                return Err(io::Error::new(
                    io::ErrorKind::WouldBlock,
                    "A correction changed in another window. Review its current spelling and try again.",
                ));
            }
        }
        learning::merge(current, requests)
    };
    if let Some(collection) = collection {
        let library = collection_library(path)?;
        matters::edit_vocabulary(library, collection, update)?;
    } else {
        VocabularyStore::local()?.update(update)?;
    }
    Ok(())
}

fn same_line(a: &TranscriptRow, b: &TranscriptRow) -> bool {
    a.seq == b.seq
        && a.part_index == b.part_index
        && a.insertion_id == b.insertion_id
        && a.source == b.source
        && a.start_ms == b.start_ms
        && a.end_ms == b.end_ms
}

fn scope_vocabulary(path: &Path, collection: Option<&str>) -> io::Result<MatterVocabulary> {
    if let Some(collection) = collection {
        matters::open(collection_library(path)?, collection)?
            .map(|matter| matter.vocabulary)
            .ok_or_else(|| {
                io::Error::new(io::ErrorKind::NotFound, "The collection is unavailable.")
            })
    } else {
        VocabularyStore::local()?.load()
    }
}

fn collection_library(path: &Path) -> io::Result<&Path> {
    let library = vocabulary::session_library(path).ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::NotFound,
            "The source library is unavailable.",
        )
    })?;
    let sessions = library.join("sessions").canonicalize()?;
    if path.canonicalize()?.parent() != Some(&sessions) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "The source notebook is outside this library.",
        ));
    }
    Ok(library)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::fs;

    #[test]
    fn a_stale_replacement_keeps_the_saved_line_and_current_collection_rule() {
        let temp = tempfile::tempdir().unwrap();
        let library = temp.path();
        let session = library.join("sessions/meeting");
        let collection = library.join("matters/research");
        fs::create_dir_all(&session).unwrap();
        fs::create_dir_all(&collection).unwrap();
        fs::write(
            session.join("session.json"),
            br#"{"schemaVersion":4,"id":"meeting","endedAtUtc":"2026-01-01T10:00:00Z"}"#,
        )
        .unwrap();
        fs::write(
            session.join("meta.json"),
            br#"{"schemaVersion":2,"matterIds":["research"]}"#,
        )
        .unwrap();
        fs::write(
            session.join("transcript.jsonl"),
            br#"{"seq":1,"kind":"segment","source":"Local","startMs":5,"endMs":20,"text":"The Vebra group."}"#,
        ).unwrap();
        let manual =
            r#"{"schemaVersion":1,"corrections":{"1":{"text":"The Vebrá group."}}}"#.as_bytes();
        fs::write(session.join("edits.json"), manual).unwrap();
        let doc = json!({
            "schemaVersion": 2, "id": "research", "name": "Research",
            "vocabulary": { "corrections": { "Vebra": "Vebra Lab" } }
        });
        fs::write(
            collection.join("matter.json"),
            serde_json::to_vec(&doc).unwrap(),
        )
        .unwrap();

        let book = Notebook::open(&session).unwrap();
        let requests = [LearningRequest {
            heard: "Vebra".into(),
            correct: "Vebrá".into(),
            prompt_only: false,
            replace_existing: true,
        }];
        let approved = |previous: &str| {
            [Some(Replacement {
                heard: "Vebra".into(),
                correct: "Vebrá".into(),
                previous: previous.into(),
            })]
        };
        let stale = publish_spellings(
            &session,
            "v1",
            &book.transcript[0],
            Some("research"),
            &requests,
            &approved("Vebra Co"),
        );
        assert_eq!(stale.unwrap_err().kind(), io::ErrorKind::WouldBlock);
        assert_eq!(fs::read(session.join("edits.json")).unwrap(), manual);
        let current = scope_vocabulary(&session, Some("research")).unwrap();
        assert_eq!(
            learning::correction_for(&current, "Vebra"),
            Some("Vebra Lab")
        );

        publish_spellings(
            &session,
            "v1",
            &book.transcript[0],
            Some("research"),
            &requests,
            &approved("Vebra Lab"),
        )
        .unwrap();
        let learned = scope_vocabulary(&session, Some("research")).unwrap();
        assert_eq!(learning::correction_for(&learned, "Vebra"), Some("Vebrá"));
        assert_eq!(fs::read(session.join("edits.json")).unwrap(), manual);
    }
}
