mod split_edit;

use crate::{
    Notebook, SpeakerEdit, TranscriptRow, invalid, lock_session, portable_component,
    projections::{read_if_present, stage_transcript_projections, version_content_dir},
    speaker_edit::{apply_speaker_pin, edit_documents},
};
use serde::Deserialize;
use serde_json::{Value, json};
pub use split_edit::{PartSpeakerEdit, TranscriptPartEdit};
use std::{
    collections::{HashMap, HashSet},
    fs,
    io::{self, Write},
    path::{Path, PathBuf},
};
use time::{OffsetDateTime, format_description::well_known::Rfc3339};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TranscriptSelection {
    pub seq: u64,
    pub part_index: u32,
    pub insertion_id: Option<String>,
}

pub struct TextChange {
    pub notebook: Notebook,
    pub changed: bool,
    pub warning: Option<String>,
    pub selection: Option<TranscriptSelection>,
}

pub enum TranscriptEdit<'a> {
    SetText {
        expected: &'a TranscriptRow,
        text: Option<&'a str>,
    },
    Split {
        expected: &'a TranscriptRow,
        first: &'a str,
        second: &'a str,
        boundary_ms: u64,
    },
    RestoreSplit {
        expected: &'a TranscriptRow,
    },
    ReviseSplit {
        expected: &'a [TranscriptRow],
        parts: &'a [TranscriptPartEdit],
    },
    Insert {
        text: &'a str,
        start_ms: u64,
        participant_id: Option<&'a str>,
    },
    UpdateInsertion {
        expected: &'a TranscriptRow,
        text: &'a str,
        start_ms: u64,
        participant_id: Option<&'a str>,
    },
    RemoveInsertion {
        expected: &'a TranscriptRow,
    },
}

/// Save the text overlay for a projected row, or restore a machine row's original text.
pub fn change_transcript_text(
    session: &Path,
    version: &str,
    expected: &TranscriptRow,
    text: Option<&str>,
) -> io::Result<TextChange> {
    apply_transcript_edit(session, version, TranscriptEdit::SetText { expected, text })
}

fn set_text(
    notebook: &Notebook,
    edits: &mut Value,
    expected: &TranscriptRow,
    text: Option<&str>,
    edited_at: &str,
) -> io::Result<Option<TranscriptSelection>> {
    let row = checked_row(notebook, expected)?;
    let text = if let Some(text) = text {
        validate_text(text)?
    } else {
        if expected.split {
            return Err(invalid("Restore a split from its first line."));
        }
        row.original_text
            .as_deref()
            .ok_or_else(|| invalid("This line has no text correction to restore."))?
    };
    if row.text == text {
        return Ok(None);
    }
    let key = row.seq.to_string();
    if let Some(id) = &row.insertion_id {
        let entry = edits["insertions"][id]
            .as_object_mut()
            .ok_or_else(|| invalid("Invalid inserted transcript line."))?;
        entry.insert("text".into(), json!(text));
    } else if row.split {
        let part = edits
            .get_mut("splits")
            .and_then(|splits| splits.get_mut(&key))
            .and_then(|split| split.get_mut("parts"))
            .and_then(Value::as_array_mut)
            .and_then(|parts| parts.get_mut(row.part_index as usize))
            .and_then(Value::as_object_mut)
            .ok_or_else(|| invalid("Invalid split transcript line."))?;
        part.insert("text".into(), json!(text));
    } else {
        if edits["corrections"].is_null() {
            edits["corrections"] = json!({});
        }
        let corrections = edits["corrections"]
            .as_object_mut()
            .ok_or_else(|| invalid("Invalid transcript corrections."))?;
        // A verbatim edit is still an explicit override when a vocabulary
        // replacement would otherwise change this line.
        let entry = corrections.entry(&key).or_insert_with(|| json!({}));
        entry["text"] = json!(text);
        entry["editedAtUtc"] = json!(edited_at);
    }
    Ok(Some(TranscriptSelection {
        seq: row.seq,
        part_index: row.part_index,
        insertion_id: row.insertion_id.clone(),
    }))
}

/// Apply a version-pinned correction, split, insertion, or insertion removal.
pub fn apply_transcript_edit(
    session: &Path,
    version: &str,
    edit: TranscriptEdit<'_>,
) -> io::Result<TextChange> {
    apply_transcript_edits(session, version, [edit], [])
}

#[derive(Default)]
struct EditTargets<'a> {
    whole_lines: HashSet<u64>,
    parts: HashMap<u64, HashSet<u32>>,
    insertions: HashSet<&'a str>,
}

impl<'a> EditTargets<'a> {
    fn record(&mut self, edit: &TranscriptEdit<'a>) -> io::Result<()> {
        let (row, only_one_part) = match edit {
            TranscriptEdit::SetText { expected, .. } => (*expected, expected.split),
            TranscriptEdit::Split { expected, .. }
            | TranscriptEdit::RestoreSplit { expected }
            | TranscriptEdit::UpdateInsertion { expected, .. }
            | TranscriptEdit::RemoveInsertion { expected } => (*expected, false),
            TranscriptEdit::ReviseSplit { expected, .. } => (
                expected
                    .first()
                    .ok_or_else(|| invalid("Select a split transcript line."))?,
                false,
            ),
            TranscriptEdit::Insert { .. } => return Ok(()),
        };
        let overlaps = if let Some(id) = row.insertion_id.as_deref() {
            !self.insertions.insert(id)
        } else if only_one_part {
            self.whole_lines.contains(&row.seq)
                || !self
                    .parts
                    .entry(row.seq)
                    .or_default()
                    .insert(row.part_index)
        } else {
            self.parts.contains_key(&row.seq) || !self.whole_lines.insert(row.seq)
        };
        if overlaps {
            Err(invalid(
                "Two pending edits affect the same transcript line.",
            ))
        } else {
            Ok(())
        }
    }
}

fn apply_edit(
    session: &Path,
    version: &str,
    notebook: &Notebook,
    edits: &mut Value,
    edit: TranscriptEdit<'_>,
    edited_at: &str,
) -> io::Result<Option<TranscriptSelection>> {
    let selection = match edit {
        TranscriptEdit::SetText { expected, text } => {
            return set_text(notebook, edits, expected, text, edited_at);
        }
        TranscriptEdit::ReviseSplit { expected, parts } => Some(split_edit::revise_split(
            session, version, notebook, edits, expected, parts, edited_at,
        )?),
        TranscriptEdit::Split {
            expected,
            first,
            second,
            boundary_ms,
        } => {
            let row = checked_row(notebook, expected)?;
            if row.marker || row.insertion_id.is_some() {
                return Err(invalid("Only a machine transcript line can be split."));
            }
            let first = validate_text(first)?;
            let second = validate_text(second)?;
            let machine = machine_line(session, version, row.seq)?;
            if machine
                .kind
                .as_deref()
                .is_some_and(|kind| kind.eq_ignore_ascii_case("marker"))
                || machine.source != row.source
                || machine.start_ms != row.start_ms
                || (!row.split && machine.end_ms != row.end_ms)
                || boundary_ms <= machine.start_ms
                || boundary_ms > machine.end_ms
            {
                return Err(invalid(
                    "The split point must fall inside this machine transcript line.",
                ));
            }
            if row.split && row.part_index != 0 {
                return Err(invalid("Split the first line to edit its existing split."));
            }
            let key = row.seq.to_string();
            if edits["splits"].is_null() {
                edits["splits"] = json!({});
            }
            let splits = edits["splits"]
                .as_object_mut()
                .ok_or_else(|| invalid("Invalid transcript splits."))?;
            splits.insert(
                key.clone(),
                json!({
                    "source":machine.source,
                    "editedAtUtc":edited_at,
                    "parts":[
                        {"text":first,"startMs":machine.start_ms,"derivedStart":false,
                         "speakerParticipantId":null,"speakerClusterKey":null},
                        {"text":second,"startMs":boundary_ms,"derivedStart":true,
                         "speakerParticipantId":null,"speakerClusterKey":null}
                    ]
                }),
            );
            if let Some(corrections) = edits.get_mut("corrections").and_then(Value::as_object_mut) {
                corrections.remove(&key);
            }
            Some(TranscriptSelection {
                seq: row.seq,
                part_index: 0,
                insertion_id: None,
            })
        }
        TranscriptEdit::RestoreSplit { expected } => {
            let row = checked_row(notebook, expected)?;
            if !row.split || row.insertion_id.is_some() {
                return Err(invalid("Select a split transcript line to restore."));
            }
            let key = row.seq.to_string();
            let removed = edits
                .get_mut("splits")
                .and_then(|splits| splits.as_object_mut())
                .and_then(|splits| splits.remove(&key));
            if removed.is_none() {
                return Err(io::Error::new(
                    io::ErrorKind::WouldBlock,
                    "This split has changed. Reopen the notebook and try again.",
                ));
            }
            Some(TranscriptSelection {
                seq: row.seq,
                part_index: 0,
                insertion_id: None,
            })
        }
        TranscriptEdit::Insert {
            text,
            start_ms,
            participant_id,
        } => {
            let text = validate_text(text)?;
            validate_time(notebook, start_ms)?;
            let participant_id = checked_participant(notebook, participant_id)?;
            if edits["insertions"].is_null() {
                edits["insertions"] = json!({});
            }
            let highest = edits["highestInsertionOrdinal"]
                .as_i64()
                .unwrap_or(0)
                .clamp(0, i64::from(i32::MAX)) as i32;
            let insertions = edits["insertions"]
                .as_object_mut()
                .ok_or_else(|| invalid("Invalid inserted transcript lines."))?;
            let id = mint_id(insertions.keys().map(String::as_str), highest)?;
            insertions.insert(
                id.clone(),
                json!({
                    "text":text,"startMs":start_ms,"speakerParticipantId":participant_id,
                    "addedAtUtc":edited_at
                }),
            );
            let ordinal = insertion_ordinal(&id).expect("new id has a numeric ordinal");
            edits["highestInsertionOrdinal"] = json!(ordinal);
            Some(TranscriptSelection {
                seq: 0,
                part_index: 0,
                insertion_id: Some(id),
            })
        }
        TranscriptEdit::UpdateInsertion {
            expected,
            text,
            start_ms,
            participant_id,
        } => {
            let row = checked_row(notebook, expected)?;
            let id = row
                .insertion_id
                .as_deref()
                .ok_or_else(|| invalid("Select an inserted line to update it."))?;
            validate_time(notebook, start_ms)?;
            let text = validate_text(text)?;
            let participant_id = checked_participant(notebook, participant_id)?;
            let entry = edits
                .get_mut("insertions")
                .and_then(Value::as_object_mut)
                .and_then(|insertions| insertions.get_mut(id))
                .and_then(Value::as_object_mut)
                .ok_or_else(|| {
                    io::Error::new(
                        io::ErrorKind::WouldBlock,
                        "This inserted line has already been removed.",
                    )
                })?;
            entry.insert("text".into(), json!(text));
            entry.insert("startMs".into(), json!(start_ms));
            entry.insert("speakerParticipantId".into(), json!(participant_id));
            Some(TranscriptSelection {
                seq: row.seq,
                part_index: row.part_index,
                insertion_id: Some(id.to_owned()),
            })
        }
        TranscriptEdit::RemoveInsertion { expected } => {
            let row = checked_row(notebook, expected)?;
            let id = row
                .insertion_id
                .as_deref()
                .ok_or_else(|| invalid("Select an inserted line to remove it."))?;
            let insertions = edits
                .get_mut("insertions")
                .and_then(Value::as_object_mut)
                .ok_or_else(|| invalid("Invalid inserted transcript lines."))?;
            let entry = insertions.get(id).ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::WouldBlock,
                    "This inserted line has already been removed.",
                )
            })?;
            if entry.get("text").and_then(Value::as_str) != Some(row.text.as_str())
                || entry.get("startMs").and_then(Value::as_u64) != Some(row.start_ms)
            {
                return Err(io::Error::new(
                    io::ErrorKind::WouldBlock,
                    "This inserted line changed. Reopen the notebook and try again.",
                ));
            }
            insertions.remove(id);
            None
        }
    };
    Ok(selection)
}

/// Validate pending text and speaker edits against one version before replacing any overlay.
pub fn apply_transcript_edits<'a>(
    session: &Path,
    version: &str,
    batch: impl IntoIterator<Item = TranscriptEdit<'a>>,
    pins: impl IntoIterator<Item = SpeakerEdit<'a>>,
) -> io::Result<TextChange> {
    let _lock = lock_session(session)?;
    apply_locked(session, version, batch, pins, None)
}

/// Correct the active transcript projection and append a revision of the
/// selected recap (or the latest for this transcript). Keep source evidence.
pub fn correct_meeting_spelling(
    session: &Path,
    version: &str,
    draft_id: Option<&str>,
    rule: &crate::vocabulary::Corrections,
) -> io::Result<TextChange> {
    let _lock = lock_session(session)?;
    crate::recover_seal_updates(session)?;
    let book = Notebook::open_version(session, version)?;
    let replacements: Vec<_> = book
        .transcript
        .iter()
        .filter(|row| !row.marker)
        .filter_map(|row| {
            let text = rule.apply(&row.text);
            (text != row.text).then(|| (row, text.into_owned()))
        })
        .collect();
    let edits = replacements.iter().map(|(row, text)| {
        if row.insertion_id.is_some() {
            TranscriptEdit::UpdateInsertion {
                expected: row,
                text,
                start_ms: row.start_ms,
                participant_id: row.speaker_participant_id.as_deref(),
            }
        } else {
            TranscriptEdit::SetText {
                expected: row,
                text: Some(text),
            }
        }
    });
    let relative = PathBuf::from("notebook/notebook.json");
    let previous = read_if_present(&session.join(&relative))?;
    let mut notes = Notebook::read_annotations(session)?;
    let source = notes
        .drafts
        .iter()
        .rev()
        .find(|d| d.version_id == version && draft_id.is_none_or(|id| id == d.id));
    if draft_id.is_some() && source.is_none() {
        return Err(io::Error::new(
            io::ErrorKind::WouldBlock,
            "The selected recap changed. Reopen this meeting.",
        ));
    }
    let mut revision = None;
    if let Some(source) = source {
        let text = rule.apply(&source.text);
        if text != source.text {
            let mut draft = source.clone();
            draft.id = uuid::Uuid::new_v4().to_string();
            draft.created_utc = now_utc()?;
            draft.text = text.into_owned();
            draft
                .extra
                .insert("sonafolioRevisedFrom".into(), json!(source.id));
            crate::annotations::validate_draft(&draft)?;
            notes.drafts.push(draft);
            revision = Some(EditFile::stage(
                session,
                relative,
                serde_json::to_vec_pretty(&notes).map_err(io::Error::other)?,
                previous.as_deref(),
            )?);
        }
    }
    if replacements.is_empty() {
        let changed = revision.is_some();
        if let Some(mut file) = revision {
            file.commit()?;
        }
        return Ok(TextChange {
            notebook: book,
            changed,
            warning: None,
            selection: None,
        });
    }
    apply_locked(session, version, edits, [], revision)
}

fn apply_locked<'a>(
    session: &Path,
    version: &str,
    batch: impl IntoIterator<Item = TranscriptEdit<'a>>,
    pins: impl IntoIterator<Item = SpeakerEdit<'a>>,
    recap: Option<EditFile<'_>>,
) -> io::Result<TextChange> {
    crate::recover_seal_updates(session)?;
    if !portable_component(version) {
        return Err(invalid("Invalid transcript version."));
    }
    let content = version_content_dir(version);
    if !session
        .join(&content)
        .canonicalize()?
        .starts_with(session.canonicalize()?)
    {
        return Err(invalid(
            "Transcript version folder points outside this notebook.",
        ));
    }
    let session_path = session.join("session.json");
    let initial_session = fs::read(&session_path)?;
    let edits_name = content.join("edits.json");
    let edits_path = session.join(&edits_name);
    let previous_edits = read_if_present(&edits_path)?;
    let speakers_name = content.join("speakers.json");
    let speakers_path = session.join(&speakers_name);
    let previous_speakers = read_if_present(&speakers_path)?;
    let meta_path = session.join("meta.json");
    let previous_meta = read_if_present(&meta_path)?;
    let mut edits = load_object(previous_edits.as_deref(), 2)?;
    let original_edits = edits.clone();
    let notebook = Notebook::open_version(session, version)?;
    let edited_at = now_utc()?;
    let mut selection = None;
    let mut targets = EditTargets::default();
    for edit in batch {
        targets.record(&edit)?;
        if let Some(changed) =
            apply_edit(session, version, &notebook, &mut edits, edit, &edited_at)?
        {
            selection = Some(changed);
        }
    }
    let mut pins = pins.into_iter().peekable();
    let mut speakers = None;
    let mut metadata = None;
    if pins.peek().is_some() {
        let (mut current, mut meta) =
            edit_documents(previous_speakers.as_deref(), previous_meta.as_deref())?;
        let mut assigned = HashSet::new();
        let mut changed = false;
        for edit in pins {
            if edit.rows.iter().any(|row| !assigned.insert(row.seq)) {
                return Err(invalid(
                    "Two pending speaker edits affect the same transcript line.",
                ));
            }
            if let Some(selected) =
                apply_speaker_pin(&notebook, &mut current, &mut meta, edit.rows, edit.target)?
            {
                changed = true;
                selection = Some(selected);
            }
        }
        if changed {
            speakers = Some(current);
            metadata = Some(meta);
        }
    }
    let changed_edits = edits != original_edits;
    if !changed_edits && speakers.is_none() {
        return Ok(TextChange {
            notebook,
            changed: false,
            warning: None,
            selection: None,
        });
    }
    let edits = changed_edits.then(|| {
        let has_insertions = edits["insertions"]
            .as_object()
            .is_some_and(|lines| !lines.is_empty());
        edits["schemaVersion"] = json!(if has_insertions { 2 } else { 1 });
        edits
    });
    if metadata.is_none()
        && let Some(bytes) = &previous_meta
    {
        metadata = Some(load_object(Some(bytes), 2)?);
    }
    if let Some(metadata) = &mut metadata {
        metadata["schemaVersion"] = json!(2);
        metadata["edited"] = json!(true);
        metadata["lastEditedAtUtc"] = json!(edited_at);
    }
    let edits_bytes = overlay_bytes(edits.as_ref())?;
    let speaker_bytes = overlay_bytes(speakers.as_ref())?;
    let meta_bytes = overlay_bytes(metadata.as_ref())?;
    let notebook = Notebook::project_version_with_draft(
        session,
        version,
        edits_bytes.as_deref(),
        speaker_bytes.as_deref(),
        meta_bytes.as_deref(),
    )?;
    let projections = stage_transcript_projections(session, version, &notebook)?;
    let mut sidecars = [
        (edits_name, edits_bytes, previous_edits.as_deref()),
        (speakers_name, speaker_bytes, previous_speakers.as_deref()),
        (
            PathBuf::from("meta.json"),
            meta_bytes,
            previous_meta.as_deref(),
        ),
    ]
    .into_iter()
    .filter_map(|(name, bytes, original)| {
        bytes.map(|bytes| EditFile::stage(session, name, bytes, original))
    })
    .collect::<io::Result<Vec<_>>>()?;

    if read_if_present(&edits_path)? != previous_edits
        || read_if_present(&speakers_path)? != previous_speakers
        || read_if_present(&meta_path)? != previous_meta
        || fs::read(&session_path)? != initial_session
    {
        return Err(io::Error::new(
            io::ErrorKind::WouldBlock,
            "Notebook edits changed while saving.",
        ));
    }
    let edited_version = [version.to_owned()];
    let updates: Vec<_> = sidecars
        .iter()
        .map(|file| {
            let versions = if file.name == Path::new("meta.json") {
                &notebook.versions[..]
            } else {
                &edited_version[..]
            };
            crate::SealUpdate::new(versions, &file.name, file.original, &file.proposed)
                .with_replay(&file.proposed)
        })
        .collect::<io::Result<_>>()?;
    // Annotations are private, unsealed data. Publish them in the same
    // rollback group without adding them to the transcript manifest.
    if let Some(file) = recap {
        if read_if_present(&file.path)?.as_deref() != file.original {
            return Err(io::Error::new(
                io::ErrorKind::WouldBlock,
                "The recap changed while saving.",
            ));
        }
        sidecars.push(file);
    }
    crate::prepare_seal_updates(session, &updates)?;
    if let Err(error) = publish_sidecars(&mut sidecars) {
        let _ = crate::recover_seal_updates(session);
        return Err(error);
    }
    let mut warning = None;
    let mut record = |result: io::Result<()>| {
        if let Err(error) = result {
            warning.get_or_insert_with(|| format!("Could not refresh all notebook files. {error}"));
        }
    };
    record(crate::recover_seal_updates(session));
    for projection in projections {
        record(projection.publish(session));
    }
    Ok(TextChange {
        notebook,
        changed: true,
        warning,
        selection,
    })
}

fn overlay_bytes(overlay: Option<&Value>) -> io::Result<Option<Vec<u8>>> {
    overlay
        .map(|value| {
            let mut bytes = serde_json::to_vec_pretty(value).map_err(io::Error::other)?;
            bytes.push(b'\n');
            Ok(bytes)
        })
        .transpose()
}

struct EditFile<'a> {
    name: PathBuf,
    path: PathBuf,
    original: Option<&'a [u8]>,
    proposed: Vec<u8>,
    replacement: Option<tempfile::NamedTempFile>,
    rollback: Option<tempfile::NamedTempFile>,
}

impl<'a> EditFile<'a> {
    fn stage(
        session: &Path,
        name: PathBuf,
        proposed: Vec<u8>,
        original: Option<&'a [u8]>,
    ) -> io::Result<Self> {
        let path = session.join(&name);
        let parent = path.parent().expect("a notebook sidecar has a directory");
        let stage = |bytes: &[u8]| {
            let mut temporary = tempfile::NamedTempFile::new_in(parent)?;
            temporary.write_all(bytes)?;
            temporary.as_file().sync_all()?;
            Ok::<_, io::Error>(temporary)
        };
        let replacement = stage(&proposed)?;
        let rollback = original.map(stage).transpose()?;
        Ok(Self {
            name,
            path,
            original,
            proposed,
            replacement: Some(replacement),
            rollback,
        })
    }

    fn commit(&mut self) -> io::Result<()> {
        self.replacement
            .take()
            .expect("staged once")
            .persist(&self.path)
            .map(|_| ())
            .map_err(|error| error.error)
    }

    fn undo_commit(&mut self) -> io::Result<()> {
        if fs::read(&self.path)? != self.proposed {
            return Err(io::Error::new(
                io::ErrorKind::WouldBlock,
                "A transcript sidecar changed before rollback.",
            ));
        }
        if let Some(previous) = self.rollback.take() {
            previous
                .persist(&self.path)
                .map(|_| ())
                .map_err(|error| error.error)
        } else {
            fs::remove_file(&self.path)
        }
    }
}

fn publish_sidecars(sidecars: &mut [EditFile<'_>]) -> io::Result<()> {
    for index in 0..sidecars.len() {
        if let Err(failure) = sidecars[index].commit() {
            let mut rollback_error = None;
            for file in sidecars[..index].iter_mut().rev() {
                if let Err(error) = file.undo_commit() {
                    rollback_error.get_or_insert(error);
                }
            }
            return Err(if let Some(error) = rollback_error {
                io::Error::other(format!(
                    "Could not save all transcript edits or restore the earlier files. {failure} {error}"
                ))
            } else {
                failure
            });
        }
    }
    Ok(())
}

fn checked_row<'a>(
    notebook: &'a Notebook,
    expected: &TranscriptRow,
) -> io::Result<&'a TranscriptRow> {
    notebook
        .transcript
        .iter()
        .find(|row| {
            row.seq == expected.seq
                && row.part_index == expected.part_index
                && row.insertion_id == expected.insertion_id
                && row.text == expected.text
                && row.original_text == expected.original_text
                && row.start_ms == expected.start_ms
                && row.end_ms == expected.end_ms
                && row.source == expected.source
                && row.speaker_participant_id == expected.speaker_participant_id
                && row.split == expected.split
                && row.marker == expected.marker
        })
        .filter(|row| !row.marker)
        .ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::WouldBlock,
                "This transcript line changed. Reopen the notebook and try again.",
            )
        })
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct MachineLine {
    seq: u64,
    kind: Option<String>,
    source: String,
    start_ms: u64,
    end_ms: u64,
}

fn machine_line(session: &Path, version: &str, seq: u64) -> io::Result<MachineLine> {
    let folder = if version == "v1" {
        session.to_owned()
    } else {
        session.join("versions").join(version)
    };
    let path = folder.join("transcript.jsonl");
    let input = std::io::BufRead::lines(std::io::BufReader::new(fs::File::open(&path)?));
    for (index, line) in input.enumerate() {
        let line = line?;
        if line.trim().is_empty() {
            continue;
        }
        let item: MachineLine = serde_json::from_str(&line)
            .map_err(|error| invalid(&format!("{} line {}: {error}", path.display(), index + 1)))?;
        if item.seq == seq {
            return Ok(item);
        }
    }
    Err(invalid("The machine transcript line no longer exists."))
}

fn validate_text(text: &str) -> io::Result<&str> {
    let text = text.trim();
    if text.is_empty() || text.encode_utf16().count() > 100_000 {
        return Err(invalid(
            "Enter between 1 and 100,000 characters for this line.",
        ));
    }
    Ok(text)
}

fn validate_time(notebook: &Notebook, start_ms: u64) -> io::Result<()> {
    if notebook.duration_ms > 0 && start_ms > notebook.duration_ms {
        return Err(invalid(
            "The inserted line must start within the recording.",
        ));
    }
    Ok(())
}

fn checked_participant<'a>(
    notebook: &Notebook,
    participant_id: Option<&'a str>,
) -> io::Result<Option<&'a str>> {
    if participant_id.is_some_and(|id| !notebook.participants.iter().any(|person| person.id == id))
    {
        return Err(invalid("Select a participant from this notebook."));
    }
    Ok(participant_id)
}

fn now_utc() -> io::Result<String> {
    OffsetDateTime::now_utc()
        .format(&Rfc3339)
        .map_err(io::Error::other)
}

fn insertion_ordinal(id: &str) -> Option<i32> {
    let digits = id.strip_prefix('i')?;
    if digits.is_empty() || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    digits.parse().ok()
}

fn mint_id<'a>(existing: impl Iterator<Item = &'a str>, high_water: i32) -> io::Result<String> {
    let max = existing
        .filter_map(insertion_ordinal)
        .fold(high_water, i32::max);
    let next = max
        .checked_add(1)
        .ok_or_else(|| invalid("No transcript insertion ids remain."))?;
    Ok(format!("i{next:06}"))
}

fn load_object(previous: Option<&[u8]>, max_schema: u64) -> io::Result<Value> {
    let value = match previous {
        Some(bytes) => serde_json::from_slice::<Value>(bytes).map_err(io::Error::other)?,
        None => json!({}),
    };
    if !value.is_object()
        || value.get("schemaVersion").is_some_and(|version| {
            !version
                .as_u64()
                .is_some_and(|version| (1..=max_schema).contains(&version))
        })
    {
        return Err(invalid("Unsupported notebook file format."));
    }
    Ok(value)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::verify_integrity;
    use sha2::{Digest, Sha256};

    fn basic_session(path: &Path) {
        fs::write(
            path.join("session.json"),
            r#"{"schemaVersion":4,"id":"meeting","endedAtUtc":"2026-01-01T10:00:00Z","durationMs":5000}"#,
        )
        .unwrap();
        fs::write(
            path.join("meta.json"),
            r#"{"schemaVersion":2,"title":"Review"}"#,
        )
        .unwrap();
        fs::write(
            path.join("transcript.jsonl"),
            r#"{"seq":1,"kind":"segment","source":"Local","startMs":100,"endMs":900,"text":"machine text"}"#,
        )
        .unwrap();
    }

    #[test]
    fn meeting_spelling_preserves_sources_and_only_changes_whole_words_of_the_selected_case() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path();
        basic_session(path);
        let source = r#"{"seq":1,"kind":"segment","source":"Local","startMs":100,"endMs":900,"text":"Solide, solide et solides."}"#;
        fs::write(path.join("transcript.jsonl"), source).unwrap();
        let draft = crate::NotebookDraft {
            id: uuid::Uuid::new_v4().to_string(),
            version_id: "v1".into(),
            created_utc: now_utc().unwrap(),
            input_hash: "a".repeat(64),
            model: "local".into(),
            backend: "cpu".into(),
            text: "Solide and Thilium [00:01]".into(),
            ..Default::default()
        };
        Notebook::append_draft(path, &draft).unwrap();
        let fix = crate::vocabulary::Corrections::spelling("Solide", "SOLEAD", true).unwrap();
        let updated = correct_meeting_spelling(path, "v1", Some(&draft.id), &fix).unwrap();
        assert_eq!(
            updated.notebook.transcript[0].text,
            "SOLEAD, solide et solides."
        );
        assert_eq!(
            fs::read_to_string(path.join("transcript.jsonl")).unwrap(),
            source
        );
        let fix = crate::vocabulary::Corrections::spelling("thilium", "Tealium", false).unwrap();
        assert!(
            correct_meeting_spelling(path, "v1", None, &fix)
                .unwrap()
                .changed
        );
        assert!(
            !correct_meeting_spelling(path, "v1", None, &fix)
                .unwrap()
                .changed
        );
        let versions = Notebook::read_annotations(path).unwrap().drafts;
        assert_eq!(versions.len(), 3);
        assert_eq!(versions[0].text, draft.text);
        assert_eq!(versions[2].text, "SOLEAD and Tealium [00:01]");
        assert_ne!(versions[2].id, versions[1].id);
    }

    #[test]
    fn a_batch_validates_all_edits_before_publishing_one_overlay() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path();
        basic_session(path);
        let before = fs::read(path.join("transcript.jsonl")).unwrap();
        let meta = fs::read(path.join("meta.json")).unwrap();
        let book = Notebook::open(path).unwrap();
        let expected = &book.transcript[0];

        let result = apply_transcript_edits(
            path,
            "v1",
            [
                TranscriptEdit::SetText {
                    expected,
                    text: Some("corrected words"),
                },
                TranscriptEdit::Insert {
                    text: "outside the recording",
                    start_ms: 5001,
                    participant_id: None,
                },
            ],
            [],
        );
        assert!(result.is_err());
        assert!(!path.join("edits.json").exists());
        assert!(!path.join("transcript.md").exists());
        assert_eq!(fs::read(path.join("meta.json")).unwrap(), meta);

        let invalid_speaker = crate::SpeakerEdit {
            rows: std::slice::from_ref(expected),
            target: crate::SpeakerTarget::Participant("missing-participant"),
        };
        assert!(
            apply_transcript_edits(
                path,
                "v1",
                [TranscriptEdit::SetText {
                    expected,
                    text: Some("not committed")
                }],
                [invalid_speaker],
            )
            .is_err()
        );
        assert!(!path.join("edits.json").exists());
        assert!(!path.join("speakers.json").exists());

        let changed = apply_transcript_edits(
            path,
            "v1",
            [
                TranscriptEdit::SetText {
                    expected,
                    text: Some("corrected words"),
                },
                TranscriptEdit::Insert {
                    text: "first added line",
                    start_ms: 1100,
                    participant_id: None,
                },
                TranscriptEdit::Insert {
                    text: "second added line",
                    start_ms: 1300,
                    participant_id: None,
                },
            ],
            [crate::SpeakerEdit {
                rows: std::slice::from_ref(expected),
                target: crate::SpeakerTarget::Name("Sam"),
            }],
        )
        .unwrap();
        let rows = &changed.notebook.transcript;
        assert_eq!(rows[0].text, "corrected words");
        assert_eq!(rows[0].label, "Sam");
        assert!(rows[0].pinned);
        assert_eq!(rows[1].insertion_id.as_deref(), Some("i000001"));
        assert_eq!(rows[2].insertion_id.as_deref(), Some("i000002"));
        assert_eq!(fs::read(path.join("transcript.jsonl")).unwrap(), before);
    }

    #[test]
    fn a_failed_file_replace_rolls_back_earlier_sidecars() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path();
        fs::write(path.join("edits.json"), b"prior overlays").unwrap();
        let mut files = [
            EditFile::stage(path, "speakers.json".into(), b"new file".to_vec(), None).unwrap(),
            EditFile::stage(
                path,
                "edits.json".into(),
                b"edited".to_vec(),
                Some(b"prior overlays"),
            )
            .unwrap(),
            EditFile::stage(path, "meta.json".into(), b"updated".to_vec(), None).unwrap(),
        ];
        fs::create_dir(path.join("meta.json")).unwrap();

        assert!(publish_sidecars(&mut files).is_err());
        assert!(!path.join("speakers.json").exists());
        assert_eq!(
            fs::read(path.join("edits.json")).unwrap(),
            b"prior overlays"
        );
        assert!(path.join("meta.json").is_dir());
    }

    #[test]
    fn a_split_can_be_retimed_and_subdivided_with_independent_part_speakers() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path();
        basic_session(path);
        fs::write(
            path.join("meta.json"),
            r#"{"schemaVersion":2,"title":"Review","participants":[{"id":"p-editor","name":"Camille","side":"Local"}]}"#,
        ).unwrap();
        let machine = fs::read(path.join("transcript.jsonl")).unwrap();
        let book = Notebook::open(path).unwrap();
        let part = |original_part_index, text: &str, start_ms, speaker| TranscriptPartEdit {
            original_part_index,
            text: text.into(),
            start_ms,
            speaker,
        };
        let original = [
            part(0, "first", 100, PartSpeakerEdit::Keep),
            part(0, "second part can split", 500, PartSpeakerEdit::Keep),
        ];
        let first = apply_transcript_edit(
            path,
            "v1",
            TranscriptEdit::ReviseSplit {
                expected: &book.transcript,
                parts: &original,
            },
        )
        .unwrap();
        assert_eq!(first.notebook.transcript.len(), 2);
        let next = [
            part(0, "first", 100, PartSpeakerEdit::Keep),
            part(
                1,
                "second part",
                400,
                PartSpeakerEdit::Participant("p-editor".into()),
            ),
            part(1, "can split", 700, PartSpeakerEdit::Keep),
        ];
        let expected = &first.notebook.transcript;
        let mut bad = next.clone();
        bad[1].start_ms = 80;
        let prior = fs::read(path.join("edits.json")).unwrap();
        assert!(
            apply_transcript_edit(
                path,
                "v1",
                TranscriptEdit::ReviseSplit {
                    expected,
                    parts: &bad
                }
            )
            .is_err()
        );
        assert_eq!(fs::read(path.join("edits.json")).unwrap(), prior);

        let revised = apply_transcript_edit(
            path,
            "v1",
            TranscriptEdit::ReviseSplit {
                expected,
                parts: &next,
            },
        )
        .unwrap();
        let rows = &revised.notebook.transcript;
        assert_eq!(
            rows.iter().map(|row| row.start_ms).collect::<Vec<_>>(),
            [100, 400, 700]
        );
        assert_eq!(rows[1].label, "Camille");
        assert_eq!(rows[1].end_ms, 700);
        assert_eq!(rows[2].speaker_participant_id, None);
        let reassigned = apply_transcript_edits(
            path,
            "v1",
            [],
            [crate::SpeakerEdit {
                rows: &rows[..1],
                target: crate::SpeakerTarget::Name("Speaker across parts"),
            }],
        )
        .unwrap();
        let parts = &reassigned.notebook.transcript;
        assert_eq!(parts[0].label, "Speaker across parts");
        assert_eq!(parts[1].label, "Camille");
        assert_eq!(parts[2].label, "Speaker across parts");
        assert_eq!(parts[1].machine_cluster_key, parts[0].cluster_key);
        assert_eq!(fs::read(path.join("transcript.jsonl")).unwrap(), machine);
        assert!(
            apply_transcript_edit(
                path,
                "v1",
                TranscriptEdit::ReviseSplit {
                    expected,
                    parts: &next
                }
            )
            .is_err()
        );
    }

    #[test]
    fn split_restore_and_insert_remove_keep_ids_monotonic() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path();
        basic_session(path);
        let original = Notebook::open(path).unwrap().transcript.remove(0);
        let split = apply_transcript_edit(
            path,
            "v1",
            TranscriptEdit::Split {
                expected: &original,
                first: "machine",
                second: "text",
                boundary_ms: 500,
            },
        )
        .unwrap();
        assert_eq!(split.notebook.transcript.len(), 2);
        assert_eq!(
            split.notebook.transcript[0].original_text.as_deref(),
            Some("machine text")
        );
        assert_eq!(split.notebook.transcript[1].original_text, None);
        assert_eq!(
            apply_transcript_edit(
                path,
                "v1",
                TranscriptEdit::Split {
                    expected: &original,
                    first: "stale",
                    second: "edit",
                    boundary_ms: 600,
                },
            )
            .err()
            .unwrap()
            .kind(),
            io::ErrorKind::WouldBlock
        );
        let current = split.notebook.transcript[0].clone();
        let restored = apply_transcript_edit(
            path,
            "v1",
            TranscriptEdit::RestoreSplit { expected: &current },
        )
        .unwrap();
        assert_eq!(restored.notebook.transcript.len(), 1);
        assert_eq!(restored.notebook.transcript[0].text, "machine text");

        let first = apply_transcript_edit(
            path,
            "v1",
            TranscriptEdit::Insert {
                text: "aside",
                start_ms: 200,
                participant_id: None,
            },
        )
        .unwrap();
        let insertion = first
            .notebook
            .transcript
            .iter()
            .find(|row| row.insertion_id.is_some())
            .unwrap()
            .clone();
        let first_id = insertion.insertion_id.clone().unwrap();
        let updated = apply_transcript_edit(
            path,
            "v1",
            TranscriptEdit::UpdateInsertion {
                expected: &insertion,
                text: "aside moved",
                start_ms: 250,
                participant_id: None,
            },
        )
        .unwrap();
        let insertion = updated
            .notebook
            .transcript
            .iter()
            .find(|row| row.insertion_id.as_deref() == Some(first_id.as_str()))
            .unwrap()
            .clone();
        assert_eq!(insertion.text, "aside moved");
        assert_eq!(insertion.start_ms, 250);
        let removed = apply_transcript_edit(
            path,
            "v1",
            TranscriptEdit::RemoveInsertion {
                expected: &insertion,
            },
        )
        .unwrap();
        assert_eq!(removed.notebook.transcript.len(), 1);
        let second = apply_transcript_edit(
            path,
            "v1",
            TranscriptEdit::Insert {
                text: "another",
                start_ms: 300,
                participant_id: None,
            },
        )
        .unwrap();
        let second_id = second
            .notebook
            .transcript
            .iter()
            .find_map(|row| row.insertion_id.clone())
            .unwrap();
        assert_ne!(first_id, second_id);
    }

    #[test]
    fn verbatim_corrections_override_collection_vocabulary_durably() {
        let library = tempfile::tempdir().unwrap();
        let session = library.path().join("sessions/meeting");
        let matter = library.path().join("matters/project");
        fs::create_dir_all(&session).unwrap();
        fs::create_dir_all(&matter).unwrap();
        fs::write(matter.join("matter.json"), br#"{"schemaVersion":2,"id":"project","name":"Project","vocabulary":{"corrections":{"testacme":"Acme Incorporated"}}}"#).unwrap();
        fs::write(
            session.join("session.json"),
            br#"{"schemaVersion":4,"id":"meeting","endedAtUtc":"2026-03-16T12:00:00Z"}"#,
        )
        .unwrap();
        fs::write(
            session.join("meta.json"),
            br#"{"schemaVersion":2,"title":"Project call","matterIds":["project"]}"#,
        )
        .unwrap();
        let machine = br#"{"seq":1,"kind":"segment","source":"Local","startMs":0,"endMs":1800,"text":"Call testacme"}"#;
        fs::write(session.join("transcript.jsonl"), machine).unwrap();
        let row = || Notebook::open(&session).unwrap().transcript.remove(0);
        assert_eq!(row().text, "Call Acme Incorporated");
        assert!(
            change_transcript_text(&session, "v1", &row(), Some("Call testacme"))
                .unwrap()
                .changed
        );
        assert_eq!(row().text, "Call testacme");
        change_transcript_text(&session, "v1", &row(), Some("Contact another company")).unwrap();
        assert!(
            change_transcript_text(&session, "v1", &row(), None)
                .unwrap()
                .changed
        );
        assert_eq!(row().text, "Call testacme");
        assert_eq!(fs::read(session.join("transcript.jsonl")).unwrap(), machine);
    }

    #[test]
    fn corrects_and_restores_a_line_without_changing_machine_text_or_covering_an_invalid_seal() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path();
        let segment =
            r#"{"seq":1,"kind":"segment","source":"Local","startMs":0,"text":"original"}"#;
        fs::write(
            path.join("session.json"),
            r#"{"schemaVersion":4,"id":"meeting","endedAtUtc":"2026-01-01T10:00:00Z"}"#,
        )
        .unwrap();
        fs::write(
            path.join("meta.json"),
            r#"{"schemaVersion":2,"title":"Review","extra":true}"#,
        )
        .unwrap();
        fs::write(path.join("transcript.jsonl"), segment).unwrap();
        let meta = fs::read(path.join("meta.json")).unwrap();
        fs::write(path.join("manifest.json"), serde_json::to_vec(&json!({
            "schemaVersion":1,"sessionId":"meeting","versionId":"v1","files":[
                {"name":"meta.json","sizeBytes":meta.len(),"sha256":hex::encode(Sha256::digest(meta))},
                {"name":"transcript.jsonl","sizeBytes":segment.len(),"sha256":"invalid"},
            ]
        })).unwrap()).unwrap();
        let original = Notebook::open(path).unwrap().transcript.remove(0);
        let TextChange {
            notebook,
            changed,
            warning,
            ..
        } = change_transcript_text(path, "v1", &original, Some("Corrigé")).unwrap();
        assert!(changed);
        assert!(warning.is_none());
        let corrected = &notebook.transcript[0];
        assert_eq!(corrected.text, "Corrigé");
        assert_eq!(corrected.original_text.as_deref(), Some("original"));
        assert_eq!(
            fs::read_to_string(path.join("transcript.jsonl")).unwrap(),
            segment
        );
        let report = verify_integrity(path, "meeting", "v1").unwrap().unwrap();
        assert_eq!(report.changed, ["transcript.jsonl"]);
        assert!(report.missing.is_empty());
        assert_eq!(
            change_transcript_text(path, "v1", &original, Some("stale"))
                .err()
                .unwrap()
                .kind(),
            io::ErrorKind::WouldBlock
        );
        let restored = change_transcript_text(path, "v1", corrected, None)
            .unwrap()
            .notebook;
        assert_eq!(restored.transcript[0].text, "original");
        assert!(restored.transcript[0].original_text.is_none());
        assert!(
            fs::read_to_string(path.join("meta.json"))
                .unwrap()
                .contains("\"extra\": true")
        );
    }
}
