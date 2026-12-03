use super::{Reader, SpeakerChoice, button, language, timestamp, transcript_line_actions};
use gpui::{Context, Div, ListOffset, Role, div, prelude::*};
use localscribe_notebook::{
    Notebook, SpeakerEdit, TranscriptEdit, TranscriptPartEdit, TranscriptRow,
    apply_transcript_edits,
};
use std::collections::HashSet;

#[derive(Clone)]
pub(super) enum PendingEdit {
    Text {
        row: TranscriptRow,
        text: Option<String>,
    },
    RestoreSplit(TranscriptRow),
    ReviseSplit {
        rows: Vec<TranscriptRow>,
        parts: Vec<TranscriptPartEdit>,
    },
    Insertion {
        row: Option<TranscriptRow>,
        text: String,
        start_ms: u64,
        participant: Option<String>,
    },
    RemoveInsertion(TranscriptRow),
    Speaker {
        rows: Vec<TranscriptRow>,
        choice: SpeakerChoice,
    },
}

impl PendingEdit {
    pub(super) fn as_edit(&self) -> Option<TranscriptEdit<'_>> {
        Some(match self {
            Self::Text { row, text } => TranscriptEdit::SetText {
                expected: row,
                text: text.as_deref(),
            },
            Self::RestoreSplit(row) => TranscriptEdit::RestoreSplit { expected: row },
            Self::ReviseSplit { rows, parts } => TranscriptEdit::ReviseSplit {
                expected: rows,
                parts,
            },
            Self::Insertion {
                row: Some(row),
                text,
                start_ms,
                participant,
            } => TranscriptEdit::UpdateInsertion {
                expected: row,
                text,
                start_ms: *start_ms,
                participant_id: participant.as_deref(),
            },
            Self::Insertion {
                row: None,
                text,
                start_ms,
                participant,
            } => TranscriptEdit::Insert {
                text,
                start_ms: *start_ms,
                participant_id: participant.as_deref(),
            },
            Self::RemoveInsertion(row) => TranscriptEdit::RemoveInsertion { expected: row },
            Self::Speaker { .. } => return None,
        })
    }

    pub(super) fn as_speaker_edit(&self) -> Option<SpeakerEdit<'_>> {
        match self {
            Self::Speaker { rows, choice } => Some(SpeakerEdit {
                rows,
                target: choice.target(),
            }),
            _ => None,
        }
    }

    fn row(&self) -> Option<&TranscriptRow> {
        match self {
            Self::Text { row, .. } | Self::RestoreSplit(row) | Self::RemoveInsertion(row) => {
                Some(row)
            }
            Self::Insertion { row, .. } => row.as_ref(),
            Self::ReviseSplit { rows, .. } => rows.first(),
            Self::Speaker { .. } => None,
        }
    }

    fn overlaps(&self, other: &Self) -> bool {
        let (Some(row), Some(other_row)) = (self.row(), other.row()) else {
            return false;
        };
        if row.insertion_id.is_some() || other_row.insertion_id.is_some() {
            return row.insertion_id == other_row.insertion_id;
        }
        if row.seq != other_row.seq {
            return false;
        }
        row.part_index == other_row.part_index
            || matches!(self, Self::RestoreSplit(_) | Self::ReviseSplit { .. })
            || matches!(other, Self::RestoreSplit(_) | Self::ReviseSplit { .. })
    }

    fn summary(&self, locale: super::Language) -> (String, Option<&str>) {
        let (at, action, preview) = match self {
            Self::Text { row, text } => (
                row.start_ms,
                if text.is_some() {
                    locale.pick("Correct text", "Corriger le texte")
                } else {
                    locale.pick("Restore original text", "Rétablir le texte d’origine")
                },
                text.as_deref(),
            ),
            Self::RestoreSplit(row) => (
                row.start_ms,
                locale.pick("Restore unsplit line", "Rétablir la ligne non scindée"),
                None,
            ),
            Self::ReviseSplit { rows, parts } => (
                rows.first().map_or(0, |row| row.start_ms),
                if rows.first().is_some_and(|row| row.split) {
                    locale.pick("Revise split parts", "Modifier les parties scindées")
                } else {
                    locale.pick("Split line", "Scinder la ligne")
                },
                parts.first().map(|part| part.text.as_str()),
            ),
            Self::Insertion {
                row,
                text,
                start_ms,
                ..
            } => (
                *start_ms,
                if row.is_some() {
                    locale.pick("Edit added line", "Modifier la ligne ajoutée")
                } else {
                    locale.pick("Add line", "Ajouter une ligne")
                },
                Some(text.as_str()),
            ),
            Self::RemoveInsertion(row) => (
                row.start_ms,
                locale.pick("Remove added line", "Supprimer la ligne ajoutée"),
                None,
            ),
            Self::Speaker { rows, choice } => (
                rows.first().map_or(0, |row| row.start_ms),
                if matches!(choice, SpeakerChoice::Restore) {
                    locale.pick("Restore speaker", "Rétablir l’intervenant")
                } else {
                    locale.pick("Change speaker", "Changer l’intervenant")
                },
                match choice {
                    SpeakerChoice::Name(name) => Some(name.as_str()),
                    _ => None,
                },
            ),
        };
        (format!("{} · {action}", timestamp(at)), preview)
    }
}

pub(crate) struct TranscriptBatch {
    version: String,
    edits: Vec<PendingEdit>,
    confirm_discard: bool,
}

impl TranscriptBatch {
    pub(super) fn stage(&mut self, edit: PendingEdit) {
        if let PendingEdit::Speaker { rows, .. } = &edit {
            let assigned = rows.iter().map(|row| row.seq).collect::<HashSet<_>>();
            self.edits.retain_mut(|other| {
                if let PendingEdit::Speaker { rows, .. } = other {
                    rows.retain(|row| !assigned.contains(&row.seq));
                    !rows.is_empty()
                } else {
                    true
                }
            });
            self.edits.push(edit);
            return;
        }
        let index = self
            .edits
            .iter()
            .position(|old| old.overlaps(&edit))
            .unwrap_or(self.edits.len());
        self.edits.retain(|old| !old.overlaps(&edit));
        if !matches!(&edit, PendingEdit::Text { row, text: Some(text) } if row.text == text.trim())
        {
            self.edits.insert(index.min(self.edits.len()), edit);
        }
    }

    pub(super) fn text_for(&self, row: &TranscriptRow) -> Option<&str> {
        self.edits.iter().find_map(|edit| match edit {
            PendingEdit::Text {
                row: original,
                text,
            } if original.seq == row.seq && original.part_index == row.part_index => {
                text.as_deref().or(original.original_text.as_deref())
            }
            _ => None,
        })
    }

    pub(super) fn parts_for(&self, seq: u64) -> Option<&[TranscriptPartEdit]> {
        self.edits.iter().find_map(|edit| match edit {
            PendingEdit::ReviseSplit { rows, parts }
                if rows.first().is_some_and(|row| row.seq == seq) =>
            {
                Some(parts.as_slice())
            }
            _ => None,
        })
    }

    pub(super) fn render(&self, reader: &Reader, book: &Notebook, cx: &mut Context<Reader>) -> Div {
        let locale = language(cx);
        let title = locale.pick("Edit transcript", "Modifier la transcription");
        let panel = div().w_full().flex().flex_col().gap_2().child(
            div()
                .id("batch-edit-heading")
                .role(Role::Heading)
                .aria_level(3)
                .aria_label(title)
                .child(title),
        );
        if self.confirm_discard {
            let question = locale.pick(
                "Discard your pending edits?",
                "Abandonner les modifications en attente ?",
            );
            return panel
                .child(
                    div()
                        .id("batch-discard-prompt")
                        .role(Role::Alert)
                        .aria_label(question)
                        .child(question),
                )
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .gap_2()
                        .child(button(
                            "batch-confirm-discard",
                            locale
                                .pick("Discard edits", "Abandonner les modifications")
                                .into(),
                            Reader::discard_transcript_batch,
                            cx,
                        ))
                        .child(button(
                            "batch-keep-editing",
                            locale.pick("Keep editing", "Continuer à modifier").into(),
                            |reader, cx| {
                                if let Some(batch) = &mut reader.transcript_batch {
                                    batch.confirm_discard = false;
                                    cx.notify();
                                }
                            },
                            cx,
                        )),
                );
        }
        if let Some(editor) = &reader.correction_editor {
            return panel.child(editor.render(book, true, cx));
        }
        let mut controls = div().flex().flex_wrap().gap_2();
        if !self.edits.is_empty() {
            controls = controls.child(button(
                "batch-save-transcript",
                locale
                    .pick("Save transcript edits", "Enregistrer les modifications")
                    .into(),
                Reader::save_transcript_batch,
                cx,
            ));
        }
        controls = controls.child(button(
            "batch-cancel-transcript",
            locale
                .pick("Cancel editing", "Annuler la modification")
                .into(),
            Reader::cancel_transcript_batch,
            cx,
        ));
        let mut pending = div()
            .flex()
            .flex_col()
            .gap_1()
            .id("batch-pending-edits")
            .role(Role::List);
        for (index, edit) in self.edits.iter().enumerate() {
            let (label, preview) = edit.summary(locale);
            let accessibility = match preview {
                Some(preview) => format!("{label} · {}", short_preview(preview)),
                None => label,
            };
            pending = pending.child(
                div()
                    .id(("batch-pending-edit", index))
                    .role(Role::ListItem)
                    .aria_label(accessibility.clone())
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_2()
                    .child(accessibility)
                    .child(button(
                        ("batch-remove-edit", index),
                        locale
                            .pick("Undo pending edit", "Annuler cette modification")
                            .into(),
                        move |reader, cx| reader.remove_transcript_batch_edit(index, cx),
                        cx,
                    )),
            );
        }
        panel
            .child(transcript_line_actions(book, reader.selected, cx))
            .child(controls)
            .child(pending)
    }
}

fn short_preview(text: &str) -> String {
    let text = text.trim().replace('\n', " ");
    if let Some((at, _)) = text.char_indices().nth(88) {
        format!("{}…", &text[..at])
    } else {
        text
    }
}

impl Reader {
    pub(super) fn install_batch_transcript(&mut self, notebook: Notebook, cx: &mut Context<Self>) {
        let previous_scroll = self.list.logical_scroll_top();
        let row_count = notebook.transcript.len();
        let restore_index = |index: usize| {
            self.notebook
                .as_ref()
                .and_then(|current| current.transcript.get(index))
                .and_then(|row| corresponding_row(row, &notebook.transcript))
                .unwrap_or_else(|| index.min(row_count.saturating_sub(1)))
        };
        let selected = restore_index(self.selected);
        let top = restore_index(previous_scroll.item_ix);
        self.list.reset(row_count);
        self.list.scroll_to(ListOffset {
            item_ix: top,
            ..previous_scroll
        });
        self.selected = selected;
        self.notebook = Some(notebook);
        self.transcript_batch = None;
        self.correction_editor = None;
        self.refresh_transcript_selection(cx);
    }

    pub(super) fn begin_transcript_batch(&mut self, cx: &mut Context<Self>) {
        if self.loading || self.local_path.is_none() || self.editing_notebook() {
            return;
        }
        if let Some(book) = &self.notebook {
            self.transcript_batch = Some(TranscriptBatch {
                version: book.active_version.clone(),
                edits: Vec::new(),
                confirm_discard: false,
            });
            self.status.clear();
            cx.notify();
        }
    }

    fn remove_transcript_batch_edit(&mut self, index: usize, cx: &mut Context<Self>) {
        if !self.loading
            && let Some(batch) = &mut self.transcript_batch
            && index < batch.edits.len()
        {
            batch.edits.remove(index);
            cx.notify();
        }
    }

    fn cancel_transcript_batch(&mut self, cx: &mut Context<Self>) {
        if !self.loading
            && let Some(batch) = &mut self.transcript_batch
        {
            if batch.edits.is_empty() {
                self.discard_transcript_batch(cx);
            } else {
                batch.confirm_discard = true;
                cx.notify();
            }
        }
    }

    fn discard_transcript_batch(&mut self, cx: &mut Context<Self>) {
        if !self.loading {
            self.transcript_batch = None;
            self.correction_editor = None;
            self.status.clear();
            cx.notify();
        }
    }

    fn save_transcript_batch(&mut self, cx: &mut Context<Self>) {
        let Some(batch) = &self.transcript_batch else {
            return;
        };
        if self.loading || batch.edits.is_empty() || batch.confirm_discard {
            return;
        }
        let version = batch.version.clone();
        let pending = batch.edits.clone();
        self.run_transcript_edit(
            version,
            language(cx).pick(
                "Transcript edits saved.",
                "Modifications de la transcription enregistrées.",
            ),
            move |path, version| {
                apply_transcript_edits(
                    path,
                    version,
                    pending.iter().filter_map(PendingEdit::as_edit),
                    pending.iter().filter_map(PendingEdit::as_speaker_edit),
                )
            },
            None,
            cx,
        );
    }
}

fn corresponding_row(wanted: &TranscriptRow, rows: &[TranscriptRow]) -> Option<usize> {
    if let Some(id) = &wanted.insertion_id {
        return rows
            .iter()
            .position(|row| row.insertion_id.as_ref() == Some(id));
    }
    let matching_line = |row: &TranscriptRow| row.insertion_id.is_none() && row.seq == wanted.seq;
    rows.iter()
        .position(|row| matching_line(row) && row.part_index == wanted.part_index)
        .or_else(|| rows.iter().position(matching_line))
}
