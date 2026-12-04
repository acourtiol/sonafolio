mod split_editor;
mod transcript_batch;

use super::{
    Activate, Reader, button,
    export_dialog::timestamp_input,
    settings::option,
    text_entry::{TextEntry, multiline::MultilineTextInput},
    timestamp,
};
use crate::appearance::{Language, colors, language};
use gpui::{Context, Div, Entity, Focusable, Window, div, prelude::*};
use localscribe_assistant::SummaryStore;
use localscribe_notebook::{
    NoteBlockStyle, NoteInlineStyle, Notebook, SpeakerTarget, TextChange, TranscriptRow,
    apply_transcript_edits,
    exports::parse_elapsed,
    verify_integrity,
    vocabulary::learning::{self, SpellingCandidate},
};
use split_editor::SplitEditor;
use std::{
    collections::BTreeMap,
    fs::File,
    io::{self, Read},
    path::{Path, PathBuf},
};
use tempfile::TempDir;
use transcript_batch::PendingEdit;
pub(super) use transcript_batch::TranscriptBatch;

pub(super) struct NotesEditor {
    input: Entity<MultilineTextInput>,
    original: String,
    original_formatting: Option<localscribe_notebook::RichNotes>,
}

pub(super) struct TextDraft {
    _dir: TempDir,
    pub file: PathBuf,
    pub original: String,
}

impl TextDraft {
    pub fn new(name: &str, original: &str, initial: Option<&str>) -> io::Result<Self> {
        let dir = tempfile::tempdir()?;
        let file = dir.path().join(name);
        std::fs::write(&file, initial.unwrap_or(original))?;
        Ok(Self {
            _dir: dir,
            file,
            original: original.to_owned(),
        })
    }

    pub fn read(&self, max_bytes: usize) -> io::Result<String> {
        let mut bytes = Vec::new();
        File::open(&self.file)?
            .take(max_bytes as u64 + 1)
            .read_to_end(&mut bytes)?;
        if bytes.len() > max_bytes {
            return Err(io::Error::from(io::ErrorKind::FileTooLarge));
        }
        let data = String::from_utf8(bytes)
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
        Ok(data.strip_prefix('\u{feff}').unwrap_or(&data).to_owned())
    }
}

pub(super) struct CorrectionEditor {
    input: Entity<TextEntry>,
    target: EditTarget,
    version: String,
    needs_focus: bool,
}

enum EditTarget {
    Text(TranscriptRow),
    SplitParts(SplitEditor),
    Insertion {
        row: Option<TranscriptRow>,
        time: Entity<TextEntry>,
        participant: Option<String>,
        confirming_removal: bool,
    },
    Speaker {
        row: TranscriptRow,
        turn: Vec<TranscriptRow>,
        matching: Vec<TranscriptRow>,
        scope: SpeakerScope,
        collection_names: Vec<String>,
    },
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SpeakerScope {
    Line,
    Turn,
    AllMatching,
}

impl SpeakerScope {
    fn rows<'a>(
        self,
        line: &'a TranscriptRow,
        turn: &'a [TranscriptRow],
        matching: &'a [TranscriptRow],
    ) -> &'a [TranscriptRow] {
        match self {
            Self::Line => std::slice::from_ref(line),
            Self::Turn => turn,
            Self::AllMatching => matching,
        }
    }
}

#[derive(Clone)]
enum SpeakerChoice {
    Participant(String),
    Cluster(String),
    Name(String),
    Restore,
}

impl SpeakerChoice {
    fn target(&self) -> SpeakerTarget<'_> {
        match self {
            Self::Participant(id) => SpeakerTarget::Participant(id),
            Self::Cluster(key) => SpeakerTarget::Cluster(key),
            Self::Name(name) => SpeakerTarget::Name(name),
            Self::Restore => SpeakerTarget::Restore,
        }
    }
}

impl CorrectionEditor {
    fn render(&self, book: &Notebook, staging: bool, cx: &mut Context<Reader>) -> impl IntoElement {
        let locale = language(cx);
        let mut panel = div()
            .flex()
            .flex_col()
            .gap_2()
            .p_3()
            .rounded_md()
            .bg(colors(cx).surface);
        match &self.target {
            EditTarget::Text(row) => {
                panel = panel
                    .child(format!("{} · {}", timestamp(row.start_ms), row.label))
                    .when_some(row.original_text.clone(), |panel, original| {
                        panel.child(div().text_sm().child(format!(
                            "{} · {original}",
                            locale.pick("Original", "Original")
                        )))
                    })
                    .child(self.input.clone());
            }
            EditTarget::SplitParts(editor) => {
                panel = panel.child(editor.render(book, cx));
            }
            EditTarget::Insertion {
                row,
                time,
                participant,
                confirming_removal,
            } => {
                if *confirming_removal {
                    return panel
                        .child(locale.pick(
                            "Remove this manually added line?",
                            "Supprimer cette ligne ajoutée manuellement ?",
                        ))
                        .child(self.input.read(cx).value().to_owned())
                        .child(
                            div()
                                .flex()
                                .flex_wrap()
                                .gap_2()
                                .child(button(
                                    "confirm-remove-line",
                                    locale.pick("Remove line", "Supprimer la ligne").into(),
                                    Reader::remove_inserted_line,
                                    cx,
                                ))
                                .child(button(
                                    "back-remove-line",
                                    locale.pick("Keep line", "Garder la ligne").into(),
                                    Reader::toggle_inserted_line_removal,
                                    cx,
                                )),
                        );
                }

                panel = panel
                    .child(if row.is_some() {
                        locale.pick("Edit added line", "Modifier la ligne ajoutée")
                    } else {
                        locale.pick(
                            "Add transcript line",
                            "Ajouter une ligne à la transcription",
                        )
                    })
                    .child(self.input.clone())
                    .child(
                        div()
                            .flex()
                            .gap_2()
                            .items_center()
                            .child(locale.pick("Start time", "Heure de début"))
                            .child(time.clone()),
                    );

                let mut speakers = div()
                    .flex()
                    .flex_wrap()
                    .gap_2()
                    .items_center()
                    .child(locale.pick("Speaker", "Intervenant"));
                if participant.is_none() {
                    speakers = speakers.child(selected_participant(
                        locale.pick("Unattributed", "Non attribué").into(),
                        cx,
                    ));
                } else {
                    speakers = speakers.child(button(
                        "insertion-unattributed",
                        locale.pick("Unattributed", "Non attribué").into(),
                        |reader, cx| reader.choose_insertion_participant(None, cx),
                        cx,
                    ));
                }
                for (index, person) in book
                    .participants
                    .iter()
                    .filter(|person| !person.name.is_empty())
                    .enumerate()
                {
                    let person_id = person.id.clone();
                    speakers = if participant.as_ref() == Some(&person_id) {
                        speakers.child(selected_participant(person.name.clone(), cx))
                    } else {
                        speakers.child(button(
                            ("insertion-participant", index),
                            person.name.clone(),
                            move |reader, cx| {
                                reader.choose_insertion_participant(Some(person_id.clone()), cx)
                            },
                            cx,
                        ))
                    };
                }
                panel = panel.child(speakers);
            }
            EditTarget::Speaker {
                row,
                turn,
                matching,
                scope,
                collection_names,
            } => {
                let targets = scope.rows(row, turn, matching);
                panel = panel.child(format!(
                    "{} · {} · {}",
                    locale.pick("Change speaker", "Changer l’intervenant"),
                    row.label,
                    timestamp(row.start_ms)
                ));
                if turn.len() > 1 || matching.len() > 1 {
                    let mut choices = div().flex().flex_wrap().gap_2();
                    let this_line = locale.pick("This line", "Cette ligne").to_owned();
                    let this_turn = locale.pick(
                        format!("This turn · {}", turn.len()),
                        format!("Ce tour · {}", turn.len()),
                    );
                    let all = if row.machine_cluster_key.is_some() {
                        locale.pick(
                            format!("All lines for this speaker · {}", matching.len()),
                            format!("Toutes les lignes de cet intervenant · {}", matching.len()),
                        )
                    } else {
                        locale.pick(
                            format!("All unassigned lines with this label · {}", matching.len()),
                            format!(
                                "Toutes les lignes non attribuées portant ce libellé · {}",
                                matching.len()
                            ),
                        )
                    };
                    for (index, (choice, label, show)) in [
                        (SpeakerScope::Line, this_line, true),
                        (SpeakerScope::Turn, this_turn, turn.len() > 1),
                        (SpeakerScope::AllMatching, all, matching.len() > 1),
                    ]
                    .into_iter()
                    .enumerate()
                    {
                        if show {
                            choices = choices.child(option(
                                ("speaker-scope", index),
                                &label,
                                *scope == choice,
                                move |reader, cx| reader.set_speaker_scope(choice, cx),
                                cx,
                            ));
                        }
                    }
                    panel = panel.child(choices);
                }
                let mut people = div().flex().flex_wrap().gap_2().items_center();
                for (index, person) in book
                    .participants
                    .iter()
                    .filter(|person| person.side == row.source && !person.name.is_empty())
                    .enumerate()
                {
                    let id = person.id.clone();
                    people = people.child(button(
                        ("speaker-participant", index),
                        person.name.clone(),
                        move |reader, cx| {
                            reader.save_speaker_choice(SpeakerChoice::Participant(id.clone()), cx)
                        },
                        cx,
                    ));
                }
                let clusters: BTreeMap<_, _> = book
                    .transcript
                    .iter()
                    .filter(|candidate| candidate.source == row.source && !candidate.split)
                    .filter_map(|candidate| {
                        let key = candidate.cluster_key.as_ref()?;
                        Some((key.clone(), candidate.label.clone()))
                    })
                    .collect();
                for (index, (id, label)) in clusters.into_iter().enumerate() {
                    if book
                        .participants
                        .iter()
                        .any(|person| person.side == row.source && person.name == label)
                    {
                        continue;
                    }
                    people = people.child(button(
                        ("speaker-cluster", index),
                        label,
                        move |reader, cx| {
                            reader.save_speaker_choice(SpeakerChoice::Cluster(id.clone()), cx)
                        },
                        cx,
                    ));
                }
                for (index, name) in collection_names.iter().enumerate() {
                    if book.participants.iter().any(|person| {
                        person.side == row.source && person.name.eq_ignore_ascii_case(name)
                    }) {
                        continue;
                    }
                    let name = name.clone();
                    people = people.child(button(
                        ("speaker-collection-person", index),
                        name.clone(),
                        move |reader, cx| {
                            reader.save_speaker_choice(SpeakerChoice::Name(name.clone()), cx)
                        },
                        cx,
                    ));
                }
                panel = panel.child(people).child(self.input.clone()).when(
                    targets.iter().any(|target| target.pinned),
                    |panel| {
                        panel.child(button(
                            "speaker-restore",
                            locale
                                .pick(
                                    "Remove manual assignment",
                                    "Supprimer l’attribution manuelle",
                                )
                                .into(),
                            |reader, cx| reader.save_speaker_choice(SpeakerChoice::Restore, cx),
                            cx,
                        ))
                    },
                );
            }
        }
        let (save_label, removable) = match &self.target {
            EditTarget::Text(_) => (
                locale.pick("Save correction", "Enregistrer la correction"),
                false,
            ),
            EditTarget::SplitParts(_) => (
                locale.pick("Save split", "Enregistrer la séparation"),
                false,
            ),
            EditTarget::Insertion { row: Some(_), .. } => {
                (locale.pick("Save line", "Enregistrer la ligne"), true)
            }
            EditTarget::Insertion { row: None, .. } => {
                (locale.pick("Add line", "Ajouter la ligne"), false)
            }
            EditTarget::Speaker { .. } => (locale.pick("Assign name", "Attribuer un nom"), false),
        };
        let save_label = if staging {
            locale.pick("Stage edit", "Mettre la modification en attente")
        } else {
            save_label
        };
        panel.child(
            div()
                .flex()
                .flex_wrap()
                .gap_2()
                .child(button(
                    "transcript-text-save",
                    save_label.into(),
                    Reader::save_correction,
                    cx,
                ))
                .when(
                    !staging && matches!(&self.target, EditTarget::Text(row) if row.insertion_id.is_none()),
                    |row| {
                        row.child(button(
                            "transcript-save-review-spelling",
                            locale
                                .pick(
                                    "Save and review spelling",
                                    "Enregistrer et vérifier l’orthographe",
                                )
                                .into(),
                            Reader::save_and_review_spelling,
                            cx,
                        ))
                    },
                )
                .child(button(
                    "transcript-text-cancel",
                    locale.pick("Cancel", "Annuler").into(),
                    Reader::cancel_correction,
                    cx,
                ))
                .when(removable, |row| {
                    row.child(button(
                        "transcript-remove-line",
                        locale
                            .pick("Remove added line", "Supprimer la ligne ajoutée")
                            .into(),
                        Reader::toggle_inserted_line_removal,
                        cx,
                    ))
                }),
        )
    }
}

fn transcript_line_actions(book: &Notebook, selected: usize, cx: &mut Context<Reader>) -> Div {
    let locale = language(cx);
    let mut actions = div()
        .flex()
        .flex_wrap()
        .gap_2()
        .items_center()
        .child(button(
            "transcript-add",
            locale
                .pick(
                    "Add transcript line",
                    "Ajouter une ligne à la transcription",
                )
                .into(),
            Reader::add_transcript_line,
            cx,
        ));

    if let Some(line) = book.transcript.get(selected).filter(|line| !line.marker) {
        actions = actions
            .child(button(
                "transcript-edit",
                if line.split {
                    locale.pick("Edit split parts", "Modifier les parties scindées")
                } else {
                    locale.pick("Edit selected line", "Modifier la ligne sélectionnée")
                }
                .into(),
                Reader::edit_correction,
                cx,
            ))
            .when(line.split || line.original_text.is_some(), |row| {
                row.child(button(
                    "transcript-restore",
                    if line.split {
                        locale.pick("Restore unsplit line", "Rétablir la ligne non scindée")
                    } else {
                        locale.pick("Restore original text", "Rétablir le texte d’origine")
                    }
                    .into(),
                    Reader::restore_original_text,
                    cx,
                ))
            })
            .when(
                !line.split && line.insertion_id.is_none() && line.end_ms > line.start_ms,
                |row| {
                    row.child(button(
                        "transcript-split",
                        locale
                            .pick("Split selected line", "Scinder la ligne sélectionnée")
                            .into(),
                        Reader::split_transcript_line,
                        cx,
                    ))
                },
            )
            .when(can_assign_speaker(line), |row| {
                row.child(button(
                    "transcript-speaker",
                    locale
                        .pick("Change speaker", "Changer l’intervenant")
                        .into(),
                    Reader::open_speaker_editor,
                    cx,
                ))
            });
    }
    actions
}

fn selected_participant(name: String, cx: &Context<Reader>) -> impl IntoElement {
    div()
        .px_3()
        .py_2()
        .rounded_md()
        .bg(colors(cx).selected)
        .child(name)
}

pub(super) fn version_label(version: &str, locale: Language) -> String {
    if version == "v1" {
        return locale
            .pick("Original transcript", "Transcription d’origine")
            .into();
    }
    let number = version
        .strip_prefix('v')
        .and_then(|value| value.split('-').next())
        .and_then(|number| number.parse::<u32>().ok());
    number.map_or_else(
        || version.to_owned(),
        |number| {
            format!(
                "{} {number}",
                locale.pick("Transcript version", "Version de la transcription")
            )
        },
    )
}

impl Reader {
    pub(super) fn focus_correction(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(editor) = &mut self.correction_editor
            && editor.needs_focus
        {
            editor.needs_focus = false;
            window.focus(&editor.input.focus_handle(cx), cx);
        }
    }

    pub(super) fn notebook_actions(
        &self,
        book: &Notebook,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let locale = language(cx);
        let mut row = div().flex().flex_wrap().gap_2().items_center();
        if let Some(batch) = &self.transcript_batch {
            return row.child(batch.render(self, book, cx));
        }
        if let Some(editor) = &self.correction_editor {
            return row.child(div().w_full().child(editor.render(book, false, cx)));
        }
        if let Some(review) = &self.spelling_review {
            return row.child(div().w_full().child(review.render(cx)));
        }
        if let Some(editor) = &self.notes_editor {
            return row
                .child(note_formatting_toolbar(editor.input.clone(), cx))
                .child(div().w_full().child(editor.input.clone()))
                .child(button(
                    "notes-save",
                    locale.pick("Save notes", "Enregistrer les notes").into(),
                    Reader::save_edited_notes,
                    cx,
                ))
                .child(button(
                    "notes-cancel",
                    locale
                        .pick("Cancel note edit", "Annuler la modification des notes")
                        .into(),
                    Reader::cancel_note_edit,
                    cx,
                ));
        }
        if self.notebook_tab == crate::workspace::NotebookTab::Details {
            row = row.child(button(
                "verify-integrity",
                locale
                    .pick("Verify integrity", "Vérifier l’intégrité")
                    .into(),
                Reader::verify_notebook_integrity,
                cx,
            ));
            if self.local_path.is_some() {
                row = row
                    .child(button(
                        "edit-session-details",
                        locale
                            .pick("Session details", "Détails de la session")
                            .into(),
                        Reader::open_details_editor,
                        cx,
                    ))
                    .child(button(
                        "archive-session",
                        if book.archived {
                            locale.pick("Restore to library", "Restaurer dans la bibliothèque")
                        } else {
                            locale.pick("Archive session", "Archiver la session")
                        }
                        .into(),
                        Reader::toggle_session_archive,
                        cx,
                    ))
                    .child(button(
                        "show-notebook-in-folder",
                        locale
                            .pick(
                                "Show recording folder",
                                "Afficher le dossier de l’enregistrement",
                            )
                            .into(),
                        Reader::reveal_notebook_folder,
                        cx,
                    ))
                    .when(
                        crate::system_trash::available() && self.notebook_library_path().is_some(),
                        |row| {
                            row.child(button(
                                "show-trash-recording",
                                locale
                                    .pick(
                                        "Move recording to Trash…",
                                        "Mettre l’enregistrement à la corbeille…",
                                    )
                                    .into(),
                                Reader::confirm_trash_recording,
                                cx,
                            ))
                        },
                    );
            }
            return row;
        }
        if book.versions.len() > 1 && self.notes_editor.is_none() {
            for (index, version) in book.versions.iter().enumerate() {
                if version == &book.active_version {
                    continue;
                }
                let selected = version.clone();
                row = row.child(button(
                    ("transcript-version", index),
                    version_label(version, locale),
                    move |reader, cx| reader.switch_version(selected.clone(), cx),
                    cx,
                ));
            }
            if self.local_path.is_some() && book.active_version != book.default_version {
                row = row.child(button(
                    "transcript-set-default",
                    locale
                        .pick(
                            "Make this transcript the default",
                            "Définir cette transcription par défaut",
                        )
                        .into(),
                    Reader::make_default_transcript,
                    cx,
                ));
            }
        }
        if self.local_path.is_some() {
            row = row
                .child(button(
                    "transcript-batch-open",
                    locale
                        .pick("Edit several lines", "Modifier plusieurs lignes")
                        .into(),
                    Reader::begin_transcript_batch,
                    cx,
                ))
                .child(transcript_line_actions(book, self.selected, cx))
                .when(!book.audio.is_empty(), |r| {
                    r.child(button(
                        "transcript-new-version",
                        locale.pick("Re-transcribe", "Retranscrire").into(),
                        Reader::show_retranscription_setup,
                        cx,
                    ))
                });
        }
        row
    }

    fn make_default_transcript(&mut self, cx: &mut Context<Self>) {
        if self.loading || self.editing_notebook() {
            return;
        }
        let (Some(book), Some(path)) = (&self.notebook, self.local_path.clone()) else {
            return;
        };
        let version = book.active_version.clone();
        let previous = book.default_version.clone();
        let locale = language(cx);
        self.loading = true;
        cx.notify();
        cx.spawn(async move |reader, cx| {
            let selected = version.clone();
            let result = cx
                .background_spawn(async move {
                    Notebook::set_default_version(&path, &previous, &selected)
                })
                .await;
            _ = reader.update(cx, |reader, cx| {
                reader.loading = false;
                reader.status = match result {
                    Ok(warning) => {
                        if let Some(book) = &mut reader.notebook {
                            book.default_version = version;
                        }
                        warning.map_or_else(
                            || {
                                locale
                                    .pick(
                                        "Default transcript updated.",
                                        "Transcription par défaut mise à jour.",
                                    )
                                    .into()
                            },
                            |warning| {
                                format!(
                                    "{} {warning}",
                                    locale.pick(
                                        "Default transcript updated.",
                                        "Transcription par défaut mise à jour."
                                    )
                                )
                            },
                        )
                    }
                    Err(error) => format!(
                        "{} {error}",
                        locale.pick(
                            "Could not set the default transcript.",
                            "Impossible de définir la transcription par défaut."
                        )
                    ),
                };
                cx.notify();
            });
        })
        .detach();
    }

    fn edit_correction(&mut self, cx: &mut Context<Self>) {
        let Some((version, row)) = self.editable_row() else {
            return;
        };
        if self.open_split_editor(version.clone(), &row, false, cx) {
            return;
        }
        if row.insertion_id.is_some() {
            self.edit_inserted_line(version, row.start_ms, Some(row), cx);
        } else {
            let current = self
                .transcript_batch
                .as_ref()
                .and_then(|batch| batch.text_for(&row));
            let input = new_input(
                cx,
                language(cx)
                    .pick("Transcript text", "Texte de la transcription")
                    .into(),
                current.unwrap_or(&row.text).to_owned(),
            );
            self.show_line_editor(version, input, EditTarget::Text(row), cx);
        }
    }

    fn split_transcript_line(&mut self, cx: &mut Context<Self>) {
        let Some((version, row)) = self.editable_row() else {
            return;
        };
        if row.split || row.insertion_id.is_some() || row.end_ms <= row.start_ms {
            return;
        }
        self.open_split_editor(version, &row, true, cx);
    }

    fn add_transcript_line(&mut self, cx: &mut Context<Self>) {
        if self.loading || self.local_path.is_none() || self.editing_notebook_dialog() {
            return;
        }
        let Some(book) = &self.notebook else { return };
        let start = book
            .transcript
            .get(self.selected)
            .map_or(0, |row| row.start_ms);
        self.edit_inserted_line(book.active_version.clone(), start, None, cx);
    }

    fn edit_inserted_line(
        &mut self,
        version: String,
        start: u64,
        row: Option<TranscriptRow>,
        cx: &mut Context<Self>,
    ) {
        let input = new_input(
            cx,
            language(cx)
                .pick("Transcript text", "Texte de la transcription")
                .into(),
            row.as_ref()
                .map_or_else(String::new, |row| row.text.clone()),
        );
        let time = new_input(
            cx,
            language(cx).pick("Elapsed time", "Temps écoulé").into(),
            timestamp_input(start),
        );
        let participant = row
            .as_ref()
            .and_then(|row| row.speaker_participant_id.clone());
        self.show_line_editor(
            version,
            input,
            EditTarget::Insertion {
                row,
                time,
                participant,
                confirming_removal: false,
            },
            cx,
        );
    }

    fn show_line_editor(
        &mut self,
        version: String,
        input: Entity<TextEntry>,
        target: EditTarget,
        cx: &mut Context<Self>,
    ) {
        self.correction_editor = Some(CorrectionEditor {
            input,
            target,
            version,
            needs_focus: true,
        });
        if self.transcript_batch.is_none() {
            self.playback = None;
        }
        self.status.clear();
        cx.notify();
    }

    fn choose_insertion_participant(&mut self, choice: Option<String>, cx: &mut Context<Self>) {
        if let Some(editor) = &mut self.correction_editor
            && let EditTarget::Insertion { participant, .. } = &mut editor.target
        {
            *participant = choice;
            cx.notify();
        }
    }

    fn toggle_inserted_line_removal(&mut self, cx: &mut Context<Self>) {
        if self.loading {
            return;
        }
        if let Some(editor) = &mut self.correction_editor
            && let EditTarget::Insertion {
                confirming_removal,
                row: Some(_),
                ..
            } = &mut editor.target
        {
            *confirming_removal = !*confirming_removal;
            cx.notify();
        }
    }

    fn remove_inserted_line(&mut self, cx: &mut Context<Self>) {
        let Some(editor) = &self.correction_editor else {
            return;
        };
        let EditTarget::Insertion {
            row: Some(row),
            confirming_removal: true,
            ..
        } = &editor.target
        else {
            return;
        };
        let row = row.clone();
        let version = editor.version.clone();
        self.accept_transcript_edit(
            version,
            language(cx).pick("Added line removed.", "Ligne ajoutée supprimée."),
            PendingEdit::RemoveInsertion(row),
            None,
            cx,
        );
    }

    fn editable_row(&self) -> Option<(String, TranscriptRow)> {
        if self.loading || self.local_path.is_none() || self.editing_notebook_dialog() {
            return None;
        }
        let book = self.notebook.as_ref()?;
        let row = book
            .transcript
            .get(self.selected)
            .filter(|row| !row.marker)?;
        Some((book.active_version.clone(), row.clone()))
    }

    fn open_speaker_editor(&mut self, cx: &mut Context<Self>) {
        let Some((version, row)) = self.editable_row() else {
            return;
        };
        if !can_assign_speaker(&row) {
            return;
        }
        let book = self
            .notebook
            .as_ref()
            .expect("an editable row belongs to a notebook");
        let rows = &book.transcript;
        let connects = |left: &TranscriptRow, right: &TranscriptRow| {
            can_assign_speaker(left)
                && can_assign_speaker(right)
                && left.source == right.source
                && left.cluster_key == right.cluster_key
                && left.label == right.label
                && right.start_ms.saturating_sub(left.end_ms) < 5000
        };
        let mut start = self.selected;
        while start > 0 && connects(&rows[start - 1], &rows[start]) {
            start -= 1;
        }
        let mut end = self.selected + 1;
        while end < rows.len() && connects(&rows[end - 1], &rows[end]) {
            end += 1;
        }
        let turn = rows[start..end].to_vec();
        let matching = rows
            .iter()
            .filter(|candidate| same_machine_speaker(candidate, &row))
            .cloned()
            .collect();
        let mut collection_names = BTreeMap::new();
        if let Some(library) = self
            .local_path
            .as_deref()
            .and_then(localscribe_notebook::vocabulary::session_library)
        {
            for collection in
                localscribe_notebook::vocabulary::collections(library, &book.matter_ids)
            {
                for member in collection
                    .roster
                    .into_iter()
                    .filter(|member| !member.name.trim().is_empty())
                {
                    collection_names
                        .entry(member.name.to_lowercase())
                        .or_insert(member.name);
                }
            }
        }
        let name = new_input(
            cx,
            language(cx)
                .pick(
                    "Or enter a speaker name",
                    "Ou saisir le nom d’un intervenant",
                )
                .into(),
            String::new(),
        );
        self.show_line_editor(
            version,
            name,
            EditTarget::Speaker {
                row,
                turn,
                matching,
                scope: SpeakerScope::Line,
                collection_names: collection_names.into_values().collect(),
            },
            cx,
        );
    }

    fn set_speaker_scope(&mut self, selected: SpeakerScope, cx: &mut Context<Self>) {
        if let Some(editor) = &mut self.correction_editor
            && let EditTarget::Speaker { scope, .. } = &mut editor.target
        {
            *scope = selected;
            cx.notify();
        }
    }

    fn save_speaker_choice(&mut self, choice: SpeakerChoice, cx: &mut Context<Self>) {
        let Some(editor) = &self.correction_editor else {
            return;
        };
        let EditTarget::Speaker {
            row,
            turn,
            matching,
            scope,
            ..
        } = &editor.target
        else {
            return;
        };
        let rows = scope.rows(row, turn, matching).to_vec();
        let version = editor.version.clone();
        self.accept_transcript_edit(
            version,
            language(cx).pick(
                "Speaker assignment updated.",
                "Attribution de l’intervenant mise à jour.",
            ),
            PendingEdit::Speaker { rows, choice },
            None,
            cx,
        );
    }

    fn cancel_correction(&mut self, cx: &mut Context<Self>) {
        if !self.loading {
            self.correction_editor = None;
            self.status.clear();
            cx.notify();
        }
    }

    pub(super) fn save_correction(&mut self, cx: &mut Context<Self>) {
        self.save_correction_with_review(false, cx);
    }

    fn save_and_review_spelling(&mut self, cx: &mut Context<Self>) {
        self.save_correction_with_review(true, cx);
    }

    fn save_correction_with_review(&mut self, review: bool, cx: &mut Context<Self>) {
        let Some(editor) = &self.correction_editor else {
            return;
        };
        let text = editor.input.read(cx).value().to_owned();
        let version = editor.version.clone();
        match &editor.target {
            EditTarget::Text(row) => {
                let row = row.clone();
                if review && row.text == text.trim() {
                    self.status = language(cx)
                        .pick(
                            "Edit the transcript line before reviewing its spelling.",
                            "Modifiez la ligne de transcription avant de vérifier son orthographe.",
                        )
                        .into();
                    cx.notify();
                    return;
                }
                let review = review.then(|| learning::extract(&row.text, text.trim()));
                self.accept_transcript_edit(
                    version,
                    language(cx).pick(
                        "Transcript text saved.",
                        "Texte de la transcription enregistré.",
                    ),
                    PendingEdit::Text {
                        row,
                        text: Some(text),
                    },
                    review,
                    cx,
                );
            }
            EditTarget::SplitParts(split) => {
                let Some(parts) = split.collect(cx) else {
                    self.status = language(cx)
                        .pick(
                            "Enter an elapsed start time for each estimated boundary.",
                            "Saisissez un temps écoulé pour chaque début estimé.",
                        )
                        .into();
                    cx.notify();
                    return;
                };
                self.accept_transcript_edit(
                    version,
                    language(cx).pick("Split parts saved.", "Parties scindées enregistrées."),
                    PendingEdit::ReviseSplit {
                        rows: split.expected.clone(),
                        parts,
                    },
                    None,
                    cx,
                );
            }
            EditTarget::Insertion {
                row,
                time,
                participant,
                confirming_removal: false,
            } => {
                let row = row.clone();
                let participant = participant.clone();
                let Some(start_ms) = parse_elapsed(time.read(cx).value()) else {
                    self.status = language(cx)
                        .pick(
                            "Enter an elapsed start time, such as 00:01:30.",
                            "Saisissez un temps écoulé, par exemple 00:01:30.",
                        )
                        .into();
                    cx.notify();
                    return;
                };
                self.accept_transcript_edit(
                    version,
                    language(cx).pick(
                        "Transcript line saved.",
                        "Ligne de transcription enregistrée.",
                    ),
                    PendingEdit::Insertion {
                        row,
                        text,
                        start_ms,
                        participant,
                    },
                    None,
                    cx,
                );
            }
            EditTarget::Insertion {
                confirming_removal: true,
                ..
            } => {}
            EditTarget::Speaker { .. } => self.save_speaker_choice(SpeakerChoice::Name(text), cx),
        }
    }

    fn restore_original_text(&mut self, cx: &mut Context<Self>) {
        let Some((version, row)) = self.editable_row() else {
            return;
        };
        let edit = if row.split {
            PendingEdit::RestoreSplit(row)
        } else {
            PendingEdit::Text { row, text: None }
        };
        self.accept_transcript_edit(
            version,
            language(cx).pick("Original line restored.", "Ligne d’origine rétablie."),
            edit,
            None,
            cx,
        );
    }

    fn accept_transcript_edit(
        &mut self,
        version: String,
        success: &'static str,
        edit: PendingEdit,
        review: Option<Vec<SpellingCandidate>>,
        cx: &mut Context<Self>,
    ) {
        if self.loading {
            return;
        }
        if let Some(batch) = &mut self.transcript_batch {
            batch.stage(edit);
            self.correction_editor = None;
            self.status.clear();
            cx.notify();
        } else {
            self.run_transcript_edit(
                version,
                success,
                move |path, version| {
                    apply_transcript_edits(path, version, edit.as_edit(), edit.as_speaker_edit())
                },
                review,
                cx,
            );
        }
    }

    fn run_transcript_edit(
        &mut self,
        version: String,
        success: &'static str,
        edit: impl FnOnce(&Path, &str) -> io::Result<TextChange> + Send + 'static,
        review: Option<Vec<SpellingCandidate>>,
        cx: &mut Context<Self>,
    ) {
        if self.loading {
            return;
        }
        let Some(path) = self.local_path.clone() else {
            return;
        };
        let previous_selection = self.selected;
        let staged = self.transcript_batch.is_some();
        let locale = language(cx);
        self.status = locale
            .pick("Saving transcript…", "Enregistrement de la transcription…")
            .into();
        self.loading = true;
        cx.notify();
        cx.spawn(async move |reader, cx| {
            let result = cx
                .background_spawn(async move {
                    let mut change = edit(&path, &version)?;
                    if change.changed
                        && let Err(error) = SummaryStore::mark_transcript_stale(&path, &version)
                    {
                        change.warning.get_or_insert_with(|| {
                            format!(
                                "{} {error}",
                                locale.pick(
                                    "Could not refresh summaries.",
                                    "Impossible d’actualiser les résumés."
                                )
                            )
                        });
                    }
                    Ok::<_, io::Error>(change)
                })
                .await;
            _ = reader.update(cx, |reader, cx| {
                reader.loading = false;
                match result {
                    Ok(change) => {
                        if staged {
                            reader.install_batch_transcript(change.notebook, cx);
                        } else {
                            let rows = &change.notebook.transcript;
                            let index = change
                                .selection
                                .as_ref()
                                .and_then(|target| {
                                    rows.iter().position(|line| {
                                        line.seq == target.seq
                                            && line.part_index == target.part_index
                                            && line.insertion_id == target.insertion_id
                                    })
                                })
                                .unwrap_or_else(|| {
                                    previous_selection.min(rows.len().saturating_sub(1))
                                });
                            reader.show_notebook(change.notebook);
                            reader.select(index, cx);
                        }
                        reader.status = if change.changed {
                            success
                        } else {
                            locale.pick(
                                "No transcript changes were needed.",
                                "Aucune modification de la transcription n’était nécessaire.",
                            )
                        }
                        .to_owned();
                        if let Some(warning) = change.warning {
                            reader.status.push(' ');
                            reader.status.push_str(&warning);
                        }
                        if let Some(candidates) = review
                            && change.changed
                        {
                            reader.begin_spelling_review(candidates, cx);
                        }
                    }
                    Err(error) => {
                        reader.status = format!(
                            "{} {error}",
                            locale.pick(
                                "Could not save the transcript.",
                                "Impossible d’enregistrer la transcription."
                            )
                        )
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn verify_notebook_integrity(&mut self, cx: &mut Context<Self>) {
        if self.loading {
            return;
        }
        let Some(book) = &self.notebook else { return };
        let path = self.local_path.clone().or_else(|| {
            self.snapshot
                .as_ref()
                .map(|directory| directory.path().join("notebook"))
        });
        let Some(path) = path else { return };
        let (id, version) = (book.id.clone(), book.active_version.clone());
        self.loading = true;
        let locale = language(cx);
        self.status = locale
            .pick(
                "Verifying the notebook files…",
                "Vérification des fichiers du carnet…",
            )
            .into();
        cx.notify();
        cx.spawn(async move |reader, cx| {
            let result = cx
                .background_spawn(async move { verify_integrity(&path, &id, &version) })
                .await;
            _ = reader.update(cx, |reader, cx| {
                reader.loading = false;
                reader.status = match result {
                    Ok(None) => locale
                        .pick(
                            "This transcript version has no integrity seal.",
                            "Cette version de la transcription n’a pas de sceau d’intégrité.",
                        )
                        .into(),
                    Ok(Some(report)) if report.changed.is_empty() && report.missing.is_empty() => {
                        format!(
                            "{} {} {}",
                            locale.pick("Integrity verified for", "Intégrité vérifiée pour"),
                            report.checked,
                            locale.pick("files.", "fichiers.")
                        )
                    }
                    Ok(Some(report)) => {
                        let issues = report
                            .changed
                            .into_iter()
                            .map(|file| format!("{} · {file}", locale.pick("Changed", "Modifié")))
                            .chain(report.missing.into_iter().map(|file| {
                                format!("{} · {file}", locale.pick("Missing", "Manquant"))
                            }))
                            .collect::<Vec<_>>()
                            .join("\n");
                        format!(
                            "{}\n{issues}",
                            locale.pick(
                                "Some sealed files did not verify.",
                                "Certains fichiers scellés n’ont pas pu être vérifiés."
                            )
                        )
                    }
                    Err(error) => format!(
                        "{} {error}",
                        locale.pick(
                            "Could not verify the integrity seal.",
                            "Impossible de vérifier le sceau d’intégrité."
                        )
                    ),
                };
                cx.notify();
            });
        })
        .detach();
    }

    fn switch_version(&mut self, version: String, cx: &mut Context<Self>) {
        if self.loading || self.editing_notebook() {
            return;
        }
        let path = self.local_path.clone().or_else(|| {
            self.snapshot
                .as_ref()
                .map(|dir| dir.path().join("notebook"))
        });
        let Some(path) = path else {
            return;
        };
        let locale = language(cx);
        self.loading = true;
        cx.notify();
        cx.spawn(async move |reader, cx| {
            let result = cx
                .background_spawn(async move { Notebook::open_version(&path, &version) })
                .await;
            _ = reader.update(cx, |reader, cx| {
                reader.loading = false;
                match result {
                    Ok(book) => reader.show_notebook(book),
                    Err(error) => {
                        reader.status = format!(
                            "{} {error}",
                            locale.pick(
                                "Could not open that transcript version.",
                                "Impossible d’ouvrir cette version de la transcription."
                            )
                        )
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn open_notes_editor(&mut self, cx: &mut Context<Self>) {
        self.prepare_notes_editor(None, cx);
    }

    pub(super) fn edit_notes_with_draft(&mut self, draft: &str, cx: &mut Context<Self>) {
        self.prepare_notes_editor(Some(draft), cx);
    }

    fn prepare_notes_editor(&mut self, draft: Option<&str>, cx: &mut Context<Self>) {
        if self.loading || self.local_path.is_none() || self.editing_notebook() {
            return;
        }
        let Some(book) = &self.notebook else {
            return;
        };
        let notes = draft.map(|draft| {
            let separator = if book.notes.is_empty() || book.notes.ends_with("\n\n") {
                ""
            } else if book.notes.ends_with('\n') {
                "\n"
            } else {
                "\n\n"
            };
            format!("{}{separator}{}\n", book.notes, draft.trim())
        });
        let value = notes.as_deref().unwrap_or(&book.notes);
        let notes_rich = book.notes_rich.clone();
        let mut editor_formatting = notes_rich.clone().unwrap_or_default();
        if value.len() > book.notes.len() && value.starts_with(&book.notes) {
            editor_formatting.replace_range(
                book.notes.len(),
                book.notes.len(),
                &value[book.notes.len()..],
            );
        }
        self.notes_editor = Some(NotesEditor {
            input: cx.new(|cx| {
                MultilineTextInput::with_rich_value(
                    cx.focus_handle(),
                    language(cx).pick("Meeting notes", "Notes de réunion"),
                    value,
                    editor_formatting,
                )
                .with_limit(100_000)
            }),
            original: book.notes.clone(),
            original_formatting: notes_rich,
        });
        self.status.clear();
        cx.notify();
    }

    fn save_edited_notes(&mut self, cx: &mut Context<Self>) {
        if self.loading {
            return;
        }
        let (Some(editor), Some(path)) = (&self.notes_editor, &self.local_path) else {
            return;
        };
        let edited = editor.input.read(cx).value().to_owned();
        let formatting = editor.input.read(cx).formatting().clone();
        let result = Notebook::save_rich_notes(
            path,
            &editor.original,
            editor.original_formatting.as_ref(),
            &edited,
            Some(&formatting),
        )
        .map(|()| (edited, formatting));
        match result {
            Ok((notes, formatting)) => {
                if let Some(book) = &mut self.notebook {
                    book.notes = notes;
                    book.notes_rich = Some(formatting);
                }
                self.notes_editor = None;
                self.status = language(cx)
                    .pick("Notes saved.", "Notes enregistrées.")
                    .into();
            }
            Err(error) => {
                self.status = format!(
                    "{} {error}",
                    if error.kind() == io::ErrorKind::WouldBlock {
                        language(cx).pick("Notes changed on disk. Your draft is still here; copy or revise it before reopening.", "Les notes ont changé sur le disque. Votre brouillon est toujours là ; copiez-le ou modifiez-le avant de rouvrir.")
                    } else {
                        language(cx).pick(
                            "Could not save your notes.",
                            "Impossible d’enregistrer les notes.",
                        )
                    }
                )
            }
        }
        cx.notify();
    }

    fn cancel_note_edit(&mut self, cx: &mut Context<Self>) {
        self.notes_editor = None;
        self.status.clear();
        cx.notify();
    }
}

pub(super) fn note_formatting_toolbar(
    input: Entity<MultilineTextInput>,
    cx: &mut Context<Reader>,
) -> impl IntoElement {
    let locale = language(cx);
    let mut toolbar = div().flex().flex_wrap().gap_1().items_center().child(
        div()
            .text_xs()
            .text_color(colors(cx).muted)
            .child(locale.pick("Format", "Format")),
    );
    let controls = [
        (
            "note-bold",
            locale.pick("Bold", "Gras"),
            "B",
            NoteToolbarAction::Inline(NoteInlineStyle::Bold),
        ),
        (
            "note-italic",
            locale.pick("Italic", "Italique"),
            "I",
            NoteToolbarAction::Inline(NoteInlineStyle::Italic),
        ),
        (
            "note-underline",
            locale.pick("Underline", "Souligné"),
            "U̲",
            NoteToolbarAction::Inline(NoteInlineStyle::Underline),
        ),
        (
            "note-title",
            locale.pick("Title", "Titre"),
            "T",
            NoteToolbarAction::Block(NoteBlockStyle::Title),
        ),
        (
            "note-heading",
            locale.pick("Heading", "En-tête"),
            "H1",
            NoteToolbarAction::Block(NoteBlockStyle::Heading),
        ),
        (
            "note-subheading",
            locale.pick("Subheading", "Sous-titre"),
            "H2",
            NoteToolbarAction::Block(NoteBlockStyle::Subheading),
        ),
        (
            "note-bullets",
            locale.pick("Bulleted list", "Liste à puces"),
            "•",
            NoteToolbarAction::Block(NoteBlockStyle::Bulleted),
        ),
        (
            "note-numbered",
            locale.pick("Numbered list", "Liste numérotée"),
            "1.",
            NoteToolbarAction::Block(NoteBlockStyle::Numbered { number: 1 }),
        ),
        (
            "note-checklist",
            locale.pick("Checklist", "Liste de tâches"),
            "☐",
            NoteToolbarAction::Block(NoteBlockStyle::Checklist { checked: false }),
        ),
        (
            "note-check-state",
            locale.pick("Toggle checked", "Cocher / décocher"),
            "☑",
            NoteToolbarAction::ToggleChecklist,
        ),
    ];
    for (id, label, glyph, action) in controls {
        toolbar = toolbar.child(note_toolbar_control(
            id,
            label.into(),
            glyph,
            input.clone(),
            action,
            cx,
        ));
    }
    toolbar
}

#[derive(Clone, Copy)]
enum NoteToolbarAction {
    Inline(NoteInlineStyle),
    Block(NoteBlockStyle),
    ToggleChecklist,
}

fn note_toolbar_control(
    id: &'static str,
    accessible_label: String,
    glyph: &'static str,
    input: Entity<MultilineTextInput>,
    action: NoteToolbarAction,
    cx: &mut Context<Reader>,
) -> gpui::Stateful<Div> {
    let focus = input.focus_handle(cx);
    let mouse_focus = focus.clone();
    let click_focus = focus.clone();
    let keyboard_focus = focus;
    let click_input = input.clone();
    let keyboard_input = input.clone();
    let a11y_input = input;
    let palette = colors(cx);
    div()
        .id(id)
        .role(gpui::Role::Button)
        .aria_label(accessible_label)
        .focusable()
        .tab_stop(true)
        .cursor_pointer()
        .px_2()
        .py_1()
        .rounded_md()
        .text_sm()
        .hover(move |style| style.bg(palette.selected))
        .focus(move |style| style.bg(palette.selected))
        .on_mouse_down(gpui::MouseButton::Left, move |_, window, cx| {
            window.focus(&mouse_focus, cx);
        })
        .on_click(cx.listener(move |_, _, window, cx| {
            click_input.update(cx, |input, cx| apply_note_toolbar_action(input, cx, action));
            window.focus(&click_focus, cx);
        }))
        .on_action(cx.listener(move |_, _: &Activate, window, cx| {
            keyboard_input.update(cx, |input, cx| apply_note_toolbar_action(input, cx, action));
            window.focus(&keyboard_focus, cx);
        }))
        .on_a11y_action(gpui::AccessibleAction::Click, move |_, _, cx| {
            a11y_input.update(cx, |input, cx| apply_note_toolbar_action(input, cx, action));
        })
        .child(glyph)
}

fn apply_note_toolbar_action(
    input: &mut MultilineTextInput,
    cx: &mut Context<MultilineTextInput>,
    action: NoteToolbarAction,
) {
    match action {
        NoteToolbarAction::Inline(style) => input.format_inline(style, cx),
        NoteToolbarAction::Block(style) => input.toggle_block(style, cx),
        NoteToolbarAction::ToggleChecklist => input.toggle_checklist_state(cx),
    }
}

fn new_input(cx: &mut Context<Reader>, label: String, text: String) -> Entity<TextEntry> {
    cx.new(|cx| TextEntry::with_value(cx.focus_handle(), label, text))
}

fn can_assign_speaker(row: &TranscriptRow) -> bool {
    !row.marker
        && row.part_index == 0
        && row.insertion_id.is_none()
        && matches!(row.source.as_str(), "Local" | "Remote")
}

fn same_machine_speaker(candidate: &TranscriptRow, selected: &TranscriptRow) -> bool {
    can_assign_speaker(candidate)
        && candidate.source == selected.source
        && candidate.machine_cluster_key == selected.machine_cluster_key
        && (selected.machine_cluster_key.is_some() || candidate.label == selected.label)
}
