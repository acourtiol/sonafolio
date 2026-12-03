use super::{
    EditTarget, Reader, TextEntry, button, colors, language, new_input, parse_elapsed, timestamp,
    timestamp_input,
};
use gpui::{Context, Div, Entity, Role, div, prelude::*};
use localscribe_notebook::{Notebook, PartSpeakerEdit, TranscriptPartEdit, TranscriptRow};
use std::collections::BTreeMap;

pub(super) struct SplitEditor {
    pub(super) expected: Vec<TranscriptRow>,
    parts: Vec<PartEditor>,
    speaker_menu: Option<usize>,
}

struct PartEditor {
    text: Entity<TextEntry>,
    elapsed: Option<Entity<TextEntry>>,
    original_part_index: usize,
    speaker: PartSpeakerEdit,
}

impl PartEditor {
    fn new(index: usize, draft: &TranscriptPartEdit, cx: &mut Context<Reader>) -> Self {
        let (text_label, time_label) = part_fields(index, language(cx));
        let text = new_input(cx, text_label, draft.text.clone());
        let elapsed =
            (index != 0).then(|| new_input(cx, time_label, timestamp_input(draft.start_ms)));
        Self {
            text,
            elapsed,
            original_part_index: draft.original_part_index,
            speaker: draft.speaker.clone(),
        }
    }

    fn start(&self, first_start: u64, cx: &Context<Reader>) -> Option<u64> {
        self.elapsed.as_ref().map_or(Some(first_start), |entry| {
            parse_elapsed(entry.read(cx).value())
        })
    }

    fn update_labels(&self, index: usize, cx: &mut Context<Reader>) {
        let (text_label, time_label) = part_fields(index, language(cx));
        self.text
            .update(cx, |input, cx| input.set_field_name(text_label, cx));
        if let Some(elapsed) = &self.elapsed {
            elapsed.update(cx, |input, cx| input.set_field_name(time_label, cx));
        }
    }
}

fn part_fields(index: usize, locale: super::Language) -> (String, String) {
    let number = index + 1;
    (
        locale.pick(
            format!("Text for part {number}"),
            format!("Texte de la partie {number}"),
        ),
        locale.pick(
            format!("Estimated start for part {number}"),
            format!("Début estimé de la partie {number}"),
        ),
    )
}

impl SplitEditor {
    pub(super) fn collect(&self, cx: &Context<Reader>) -> Option<Vec<TranscriptPartEdit>> {
        self.parts
            .iter()
            .map(|part| {
                Some(TranscriptPartEdit {
                    original_part_index: part.original_part_index,
                    text: part.text.read(cx).value().to_owned(),
                    start_ms: part.start(self.expected[0].start_ms, cx)?,
                    speaker: part.speaker.clone(),
                })
            })
            .collect()
    }

    pub(super) fn render(&self, book: &Notebook, cx: &mut Context<Reader>) -> Div {
        let locale = language(cx);
        let mut group = div().flex().flex_col().gap_3();
        for (index, part) in self.parts.iter().enumerate() {
            let original = &self.expected[part.original_part_index];
            let title = match &part.speaker {
                PartSpeakerEdit::Keep => original.label.clone(),
                PartSpeakerEdit::Inherit => locale
                    .pick("Original line speaker", "Intervenant de la ligne d’origine")
                    .into(),
                PartSpeakerEdit::Participant(id) => book
                    .participants
                    .iter()
                    .find(|person| person.id == *id)
                    .map_or_else(|| original.label.clone(), |person| person.name.clone()),
                PartSpeakerEdit::Cluster(id) => book
                    .transcript
                    .iter()
                    .find(|row| row.cluster_key.as_ref() == Some(id))
                    .map_or_else(|| original.label.clone(), |row| row.label.clone()),
            };
            let mut timing = div().flex().items_center().gap_2();
            if let Some(elapsed) = &part.elapsed {
                timing = timing
                    .child(locale.pick("Estimated start", "Début estimé"))
                    .child(elapsed.clone());
            } else {
                let stamp = timestamp(original.start_ms);
                let text = locale.pick(
                    format!("Original start · {stamp}"),
                    format!("Début d’origine · {stamp}"),
                );
                timing = timing.child(
                    div()
                        .id("split-original-start")
                        .role(Role::Label)
                        .aria_value(text.clone())
                        .child(text),
                );
            }
            let mut line = div()
                .flex()
                .flex_col()
                .gap_2()
                .p_2()
                .border_b_1()
                .border_color(colors(cx).border)
                .child(timing)
                .child(part.text.clone())
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .gap_2()
                        .child(button(
                            ("split-part-again", index),
                            locale
                                .pick("Split this part", "Scinder cette partie")
                                .into(),
                            move |reader, cx| reader.divide_split_part(index, cx),
                            cx,
                        ))
                        .child(button(
                            ("split-part-speaker", index),
                            locale.pick(
                                format!("Speaker · {title}"),
                                format!("Intervenant · {title}"),
                            ),
                            move |reader, cx| reader.toggle_split_part_speaker(index, cx),
                            cx,
                        )),
                );
            if self.speaker_menu == Some(index) {
                line = line.child(speaker_choices(book, &original.source, index, cx));
            }
            group = group.child(line);
        }
        group
    }
}

fn speaker_choices(book: &Notebook, source: &str, index: usize, cx: &mut Context<Reader>) -> Div {
    let locale = language(cx);
    let mut list = div().flex().flex_wrap().gap_2();
    let mut choices = vec![
        (
            locale
                .pick(
                    "Keep this part’s speaker",
                    "Conserver l’intervenant de cette partie",
                )
                .to_owned(),
            PartSpeakerEdit::Keep,
        ),
        (
            locale
                .pick(
                    "Use original line speaker",
                    "Utiliser l’intervenant de la ligne d’origine",
                )
                .to_owned(),
            PartSpeakerEdit::Inherit,
        ),
    ];
    for person in book
        .participants
        .iter()
        .filter(|person| person.side == source && !person.name.trim().is_empty())
    {
        choices.push((
            person.name.clone(),
            PartSpeakerEdit::Participant(person.id.clone()),
        ));
    }
    let known: BTreeMap<_, _> = book
        .transcript
        .iter()
        .filter(|row| row.source == source)
        .filter_map(|row| row.cluster_key.as_ref().map(|id| (id, &row.label)))
        .collect();
    for (id, name) in known {
        if !choices.iter().any(|(label, _)| label == name) {
            choices.push((name.clone(), PartSpeakerEdit::Cluster(id.clone())));
        }
    }
    for (ordinal, (label, choice)) in choices.into_iter().enumerate() {
        list = list.child(button(
            ("split-speaker-choice", ordinal),
            label,
            move |reader, cx| reader.select_split_part_speaker(index, choice.clone(), cx),
            cx,
        ));
    }
    list
}

impl Reader {
    pub(super) fn open_split_editor(
        &mut self,
        version: String,
        row: &TranscriptRow,
        create_new: bool,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(book) = &self.notebook else {
            return false;
        };
        let pending = self
            .transcript_batch
            .as_ref()
            .and_then(|batch| batch.parts_for(row.seq));
        if row.insertion_id.is_some() || (!row.split && pending.is_none() && !create_new) {
            return false;
        }
        let expected = if row.split {
            let mut rows = book
                .transcript
                .iter()
                .filter(|part| part.split && part.seq == row.seq && part.insertion_id.is_none())
                .cloned()
                .collect::<Vec<_>>();
            rows.sort_by_key(|part| part.part_index);
            if rows.len() < 2 {
                return false;
            }
            rows
        } else {
            vec![row.clone()]
        };
        let drafts = match pending {
            Some(pending) => pending.to_vec(),
            None if row.split => expected
                .iter()
                .map(|part| TranscriptPartEdit {
                    original_part_index: part.part_index as usize,
                    text: part.text.clone(),
                    start_ms: part.start_ms,
                    speaker: PartSpeakerEdit::Keep,
                })
                .collect(),
            None => {
                let (left, right, boundary) =
                    divide_part(&row.text, row.text.len(), row.start_ms, row.end_ms)
                        .unwrap_or_else(|| {
                            (
                                row.text.clone(),
                                String::new(),
                                row.start_ms + (row.end_ms - row.start_ms).div_ceil(2),
                            )
                        });
                [(row.start_ms, left), (boundary, right)]
                    .into_iter()
                    .map(|(start_ms, text)| TranscriptPartEdit {
                        original_part_index: 0,
                        text,
                        start_ms,
                        speaker: PartSpeakerEdit::Keep,
                    })
                    .collect()
            }
        };
        let focus = drafts
            .iter()
            .position(|part| part.original_part_index == row.part_index as usize)
            .unwrap_or(0);
        let parts = drafts
            .iter()
            .enumerate()
            .map(|(index, part)| PartEditor::new(index, part, cx))
            .collect::<Vec<_>>();
        let input = parts[focus].text.clone();
        self.show_line_editor(
            version,
            input,
            EditTarget::SplitParts(SplitEditor {
                expected,
                parts,
                speaker_menu: None,
            }),
            cx,
        );
        true
    }

    fn toggle_split_part_speaker(&mut self, index: usize, cx: &mut Context<Self>) {
        if let Some(editor) = &mut self.correction_editor
            && let EditTarget::SplitParts(split) = &mut editor.target
            && index < split.parts.len()
        {
            split.speaker_menu = (split.speaker_menu != Some(index)).then_some(index);
            cx.notify();
        }
    }

    fn select_split_part_speaker(
        &mut self,
        index: usize,
        choice: PartSpeakerEdit,
        cx: &mut Context<Self>,
    ) {
        if let Some(editor) = &mut self.correction_editor
            && let EditTarget::SplitParts(split) = &mut editor.target
            && let Some(part) = split.parts.get_mut(index)
        {
            part.speaker = choice;
            split.speaker_menu = None;
            cx.notify();
        }
    }

    fn divide_split_part(&mut self, index: usize, cx: &mut Context<Self>) {
        let Some(editor) = &mut self.correction_editor else {
            return;
        };
        let EditTarget::SplitParts(split) = &mut editor.target else {
            return;
        };
        let Some(part) = split.parts.get(index) else {
            return;
        };
        let locale = language(cx);
        let fallback_start = split.expected[0].start_ms;
        let end = split.parts.get(index + 1).map_or_else(
            || split.expected.last().map(|last| last.end_ms),
            |next| next.start(fallback_start, cx),
        );
        let input = part.text.read(cx);
        let text = input.value();
        let cursor = input.cursor();
        let result = part
            .start(fallback_start, cx)
            .zip(end)
            .and_then(|(start, end)| divide_part(text, cursor, start, end));
        let Some((before, after, estimated)) = result else {
            self.status = locale.pick("This part needs text on both sides and room for another start time.", "Cette partie doit contenir du texte des deux côtés et laisser de la place pour un autre début.").into();
            cx.notify();
            return;
        };
        let division = TranscriptPartEdit {
            original_part_index: part.original_part_index,
            text: after,
            start_ms: estimated,
            speaker: part.speaker.clone(),
        };
        let updated_part = part.text.clone();
        updated_part.update(cx, |input, cx| input.set_value(&before, cx));
        let new_index = index + 1;
        let new = PartEditor::new(new_index, &division, cx);
        editor.input = new.text.clone();
        editor.needs_focus = true;
        split.speaker_menu = None;
        split.parts.insert(new_index, new);
        for (index, part) in split.parts.iter().enumerate().skip(new_index + 1) {
            part.update_labels(index, cx);
        }
        self.status.clear();
        cx.notify();
    }
}

fn divide_part(text: &str, cursor: usize, start: u64, end: u64) -> Option<(String, String, u64)> {
    if end <= start.saturating_add(1) {
        return None;
    }
    let at = if (1..text.len()).contains(&cursor) && text.is_char_boundary(cursor) {
        cursor
    } else {
        text.char_indices()
            .filter(|(index, _)| *index != 0)
            .min_by_key(|(index, character)| {
                (!character.is_whitespace(), index.abs_diff(text.len() / 2))
            })?
            .0
    };
    let (left, right) = text.split_at(at);
    let (left, right) = (left.trim(), right.trim());
    if left.is_empty() || right.is_empty() {
        return None;
    }
    let relative = (end - start).saturating_mul(text[..at].chars().count() as u64)
        / text.chars().count() as u64;
    let estimate = start.saturating_add(relative).saturating_add(5) / 10 * 10;
    Some((
        left.to_owned(),
        right.to_owned(),
        estimate.clamp(start + 1, end - 1),
    ))
}
