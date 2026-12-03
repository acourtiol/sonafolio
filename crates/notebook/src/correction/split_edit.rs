use super::{TranscriptSelection, checked_row, machine_line, validate_text};
use crate::{Notebook, TranscriptRow, invalid};
use serde_json::{Value, json};
use std::{io, path::Path};

#[derive(Clone, Debug, Default)]
pub enum PartSpeakerEdit {
    #[default]
    Keep,
    Inherit,
    Participant(String),
    Cluster(String),
}

#[derive(Clone, Debug)]
pub struct TranscriptPartEdit {
    pub original_part_index: usize,
    pub text: String,
    pub start_ms: u64,
    pub speaker: PartSpeakerEdit,
}

pub(super) fn revise_split(
    session: &Path,
    version: &str,
    notebook: &Notebook,
    edits: &mut Value,
    expected: &[TranscriptRow],
    parts: &[TranscriptPartEdit],
    edited_at: &str,
) -> io::Result<TranscriptSelection> {
    let first = expected
        .first()
        .ok_or_else(|| invalid("Select a transcript line."))?;
    let revising = first.split;
    if parts.len() < 2
        || parts.len() < expected.len()
        || (revising && expected.len() < 2)
        || (!revising && expected.len() != 1)
    {
        return Err(invalid(
            "Keep the existing split parts or restore the original line.",
        ));
    }
    for (index, row) in expected.iter().enumerate() {
        if row.split != revising
            || row.seq != first.seq
            || row.part_index as usize != index
            || row.insertion_id.is_some()
        {
            return Err(invalid("Select all current parts of one split line."));
        }
        let current = checked_row(notebook, row)?;
        if current.cluster_key != row.cluster_key
            || current.machine_cluster_key != row.machine_cluster_key
            || current.pinned != row.pinned
        {
            return Err(split_changed());
        }
    }
    let seq = first.seq.to_string();
    let machine = machine_line(session, version, first.seq)?;
    if machine
        .kind
        .as_deref()
        .is_some_and(|kind| kind.eq_ignore_ascii_case("marker"))
        || machine.source != first.source
        || parts[0].start_ms != machine.start_ms
        || parts[0].original_part_index != 0
    {
        return Err(invalid("The first part must keep the original start time."));
    }

    if edits["splits"].is_null() {
        edits["splits"] = json!({});
    }
    let splits = edits["splits"]
        .as_object_mut()
        .ok_or_else(|| invalid("Invalid transcript splits."))?;
    if !revising && !splits.contains_key(&seq) {
        splits.insert(seq.clone(), json!({"source":machine.source, "parts":[{}]}));
    }
    let entry = splits
        .get_mut(&seq)
        .and_then(Value::as_object_mut)
        .ok_or_else(split_changed)?;
    let original = entry
        .get("parts")
        .and_then(Value::as_array)
        .filter(|old| old.len() == expected.len())
        .ok_or_else(split_changed)?;
    let mut previous = &parts[0];
    let mut next = Vec::with_capacity(parts.len());
    for (index, part) in parts.iter().enumerate() {
        if index != 0
            && (part.start_ms <= previous.start_ms
                || part.start_ms > machine.end_ms
                || part.original_part_index < previous.original_part_index
                || part.original_part_index > previous.original_part_index + 1)
        {
            return Err(invalid(
                "Split parts must stay in order and within the original time range.",
            ));
        }
        let mut item = original
            .get(part.original_part_index)
            .and_then(Value::as_object)
            .cloned()
            .ok_or_else(split_changed)?;
        item.insert("text".into(), json!(validate_text(&part.text)?));
        item.insert("startMs".into(), json!(part.start_ms));
        item.insert("derivedStart".into(), json!(index != 0));
        if !matches!(part.speaker, PartSpeakerEdit::Keep) {
            let (participant, cluster) = part_speaker(notebook, &first.source, &part.speaker)?;
            item.insert("speakerParticipantId".into(), json!(participant));
            item.insert("speakerClusterKey".into(), json!(cluster));
        }
        next.push(Value::Object(item));
        previous = part;
    }
    if previous.original_part_index + 1 != expected.len() {
        return Err(invalid("Keep all existing parts of this split line."));
    }
    if next != *original {
        entry.insert("parts".into(), Value::Array(next));
        entry.insert("editedAtUtc".into(), json!(edited_at));
    }
    if !revising
        && let Some(corrections) = edits.get_mut("corrections").and_then(Value::as_object_mut)
    {
        corrections.remove(&seq);
    }
    Ok(TranscriptSelection {
        seq: first.seq,
        part_index: 0,
        insertion_id: None,
    })
}

fn split_changed() -> io::Error {
    io::Error::new(
        io::ErrorKind::WouldBlock,
        "This split has changed. Reopen the notebook and try again.",
    )
}

fn part_speaker<'a>(
    notebook: &Notebook,
    side: &str,
    speaker: &'a PartSpeakerEdit,
) -> io::Result<(Option<&'a str>, Option<&'a str>)> {
    match speaker {
        PartSpeakerEdit::Keep | PartSpeakerEdit::Inherit => Ok((None, None)),
        PartSpeakerEdit::Participant(id)
            if notebook
                .participants
                .iter()
                .any(|person| person.id == *id && person.side == side) =>
        {
            Ok((Some(id), None))
        }
        PartSpeakerEdit::Cluster(id)
            if notebook
                .transcript
                .iter()
                .any(|row| row.source == side && row.cluster_key.as_ref() == Some(id)) =>
        {
            Ok((None, Some(id)))
        }
        _ => Err(invalid("Choose a current speaker from this audio source.")),
    }
}
