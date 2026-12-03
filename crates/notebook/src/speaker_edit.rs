use crate::projections::{read_if_present, stage_transcript_projections, version_content_dir};
use crate::{
    Notebook, TextChange, TranscriptRow, TranscriptSelection, invalid, lock_session,
    portable_component, refresh_seals,
};
use serde_json::{Map, Value, json};
use std::{
    fs, io,
    path::{Path, PathBuf},
};
use time::{OffsetDateTime, format_description::well_known::Rfc3339};

pub enum SpeakerTarget<'a> {
    Participant(&'a str),
    Cluster(&'a str),
    Name(&'a str),
    Restore,
}

pub struct SpeakerEdit<'a> {
    pub rows: &'a [TranscriptRow],
    pub target: SpeakerTarget<'a>,
}

/// Pin machine transcript lines to a speaker identity, or restore their prior diarisation
/// by removing the manual pins. All state is version-scoped except participant
/// ownership, which is stored in the shared session metadata.
pub fn change_speaker(
    session: &Path,
    version: &str,
    expected: &[TranscriptRow],
    target: SpeakerTarget<'_>,
) -> io::Result<TextChange> {
    if expected.is_empty() {
        return Err(invalid("Select at least one transcript line."));
    }
    let _lock = lock_session(session)?;
    let snapshot = SpeakerDocuments::read(session, version)?;
    let (mut speakers, mut meta) = snapshot.documents()?;
    let book = Notebook::open_version(session, version)?;
    if let Some(selection) = apply_speaker_pin(&book, &mut speakers, &mut meta, expected, target)? {
        return snapshot.publish(&speakers, meta, selection);
    }
    Ok(TextChange {
        notebook: book,
        changed: false,
        warning: None,
        selection: None,
    })
}

pub(crate) fn apply_speaker_pin(
    book: &Notebook,
    speakers: &mut Value,
    meta: &mut Value,
    expected: &[TranscriptRow],
    target: SpeakerTarget<'_>,
) -> io::Result<Option<TranscriptSelection>> {
    if expected.is_empty() {
        return Err(invalid("Select at least one transcript line."));
    }
    let rows = validate_rows(book, expected)?;
    let side = rows[0].source.as_str();
    if !matches!(side, "Local" | "Remote") || rows.iter().any(|row| row.source != side) {
        return Err(invalid("Select lines from one audio source."));
    }
    let side_key = side.to_owned();
    let mut meta_changed = false;
    let cluster = match target {
        SpeakerTarget::Restore => None,
        SpeakerTarget::Participant(id) => {
            let participants = meta
                .get("participants")
                .and_then(Value::as_array)
                .ok_or_else(|| invalid("The notebook has no participant list."))?;
            let (index, participant_side, owned_key) = participants
                .iter()
                .enumerate()
                .find(|(_, person)| person.get("id").and_then(Value::as_str) == Some(id))
                .map(|(index, person)| {
                    (
                        index,
                        person
                            .get("side")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_owned(),
                        person
                            .get("clusterKey")
                            .and_then(Value::as_str)
                            .map(str::to_owned),
                    )
                })
                .ok_or_else(|| invalid("The selected participant no longer exists."))?;
            if participant_side != side {
                return Err(invalid(
                    "Choose a participant from the selected audio source.",
                ));
            }
            if let Some(key) = owned_key {
                if !key.starts_with(&format!("{side}:")) {
                    return Err(invalid(
                        "The participant's cluster belongs to another audio source.",
                    ));
                }
                Some(key)
            } else {
                let key = mint_cluster_key(side, speakers, meta)?;
                meta.get_mut("participants")
                    .and_then(Value::as_array_mut)
                    .and_then(|people| people.get_mut(index))
                    .ok_or_else(|| invalid("The selected participant no longer exists."))?["clusterKey"] =
                    json!(key);
                meta_changed = true;
                Some(key)
            }
        }
        SpeakerTarget::Cluster(key) => {
            if !key.starts_with(&format!("{side}:")) {
                return Err(invalid("Choose a speaker from the selected audio source."));
            }
            let known = speakers
                .get("names")
                .and_then(Value::as_object)
                .is_some_and(|names| names.contains_key(key));
            if !known {
                return Err(invalid("The selected speaker no longer exists."));
            }
            Some(key.to_owned())
        }
        SpeakerTarget::Name(name) => {
            let name = name.trim();
            if name.is_empty() || name.encode_utf16().count() > 200 {
                return Err(invalid("Enter a speaker name of 1 to 200 characters."));
            }
            let key = mint_cluster_key(side, speakers, meta)?;
            object_map(speakers, "names")?.insert(key.clone(), json!(name));
            Some(key)
        }
    };
    let mut changed = false;
    if let Some(cluster) = cluster {
        for row in &rows {
            let seq = row.seq.to_string();
            let old = speakers
                .get("assignments")
                .and_then(|a| a.get(&side_key))
                .and_then(|m| m.get(&seq))
                .and_then(Value::as_str)
                .map(str::to_owned);
            if old.as_deref() != Some(&cluster) {
                object_map(speakers, "assignments")?
                    .entry(side_key.clone())
                    .or_insert_with(|| json!({}))
                    .as_object_mut()
                    .ok_or_else(|| invalid("Invalid speaker assignments."))?
                    .insert(seq.clone(), json!(cluster));
                changed = true;
            }
            let already_pinned = speakers
                .get("pinned")
                .and_then(|p| p.get(&side_key))
                .and_then(Value::as_array)
                .is_some_and(|pins| pins.iter().any(|pin| pin.as_str() == Some(&seq)));
            if !already_pinned {
                let pins = object_map(speakers, "pinned")?
                    .entry(side_key.clone())
                    .or_insert_with(|| json!([]))
                    .as_array_mut()
                    .ok_or_else(|| invalid("Invalid pinned speaker lines."))?;
                pins.push(json!(seq));
                changed = true;
            }
        }
    } else {
        for row in &rows {
            let seq = row.seq.to_string();
            let is_pinned = speakers
                .get("pinned")
                .and_then(|p| p.get(&side_key))
                .and_then(Value::as_array)
                .is_some_and(|pins| pins.iter().any(|pin| pin.as_str() == Some(&seq)));
            if is_pinned {
                if let Some(pins) = speakers
                    .get_mut("pinned")
                    .and_then(|p| p.get_mut(&side_key))
                    .and_then(Value::as_array_mut)
                {
                    pins.retain(|pin| pin.as_str() != Some(&seq));
                }
                if let Some(by_seq) = speakers
                    .get_mut("assignments")
                    .and_then(|a| a.get_mut(&side_key))
                    .and_then(Value::as_object_mut)
                {
                    by_seq.remove(&seq);
                }
                changed = true;
            }
        }
    }
    if !changed && !meta_changed {
        return Ok(None);
    }
    Ok(Some(TranscriptSelection {
        seq: rows[0].seq,
        part_index: rows[0].part_index,
        insertion_id: None,
    }))
}

/// Rename a detected voice throughout its transcript version without pinning extra lines.
pub fn rename_speaker_cluster(
    session: &Path,
    version: &str,
    expected: &TranscriptRow,
    name: &str,
) -> io::Result<TextChange> {
    let name = name.trim();
    if name.is_empty() || name.encode_utf16().count() > 200 || name.chars().any(char::is_control) {
        return Err(invalid(
            "Enter a speaker name of 1 to 200 characters on one line.",
        ));
    }
    let key = expected
        .cluster_key
        .as_deref()
        .ok_or_else(|| invalid("Choose a detected speaker."))?;
    if expected.marker || expected.insertion_id.is_some() {
        return Err(invalid("Choose a detected speaker."));
    }
    let _lock = lock_session(session)?;
    let snapshot = SpeakerDocuments::read(session, version)?;
    let (mut speakers, mut meta) = snapshot.documents()?;
    let book = Notebook::open_version(session, version)?;
    if !book.transcript.iter().any(|row| {
        row.seq == expected.seq
            && row.part_index == expected.part_index
            && row.start_ms == expected.start_ms
            && row.end_ms == expected.end_ms
            && row.cluster_key.as_deref() == Some(key)
            && row.label == expected.label
    }) {
        return Err(io::Error::new(
            io::ErrorKind::WouldBlock,
            "The selected voice changed. Reopen speaker review and try again.",
        ));
    }
    if name == expected.label {
        return Ok(TextChange {
            notebook: book,
            changed: false,
            warning: None,
            selection: None,
        });
    }
    object_map(&mut speakers, "names")?.insert(key.to_owned(), json!(name));
    if let Some(provenance) = speakers
        .get_mut("suggestionProvenance")
        .and_then(Value::as_object_mut)
    {
        provenance.remove(key);
    }
    if let Some(participants) = meta.get_mut("participants").and_then(Value::as_array_mut) {
        for participant in participants {
            if participant.get("clusterKey").and_then(Value::as_str) == Some(key) {
                participant["name"] = json!(name);
            }
        }
    }
    snapshot.publish(
        &speakers,
        meta,
        TranscriptSelection {
            seq: expected.seq,
            part_index: expected.part_index,
            insertion_id: None,
        },
    )
}

struct SpeakerDocuments<'a> {
    session: &'a Path,
    version: &'a str,
    speakers_rel: PathBuf,
    initial_session: Vec<u8>,
    previous_speakers: Option<Vec<u8>>,
    previous_meta: Option<Vec<u8>>,
}

impl<'a> SpeakerDocuments<'a> {
    fn read(session: &'a Path, version: &'a str) -> io::Result<Self> {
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
        let speakers_rel = content.join("speakers.json");
        Ok(Self {
            session,
            version,
            previous_speakers: read_if_present(&session.join(&speakers_rel))?,
            previous_meta: read_if_present(&session.join("meta.json"))?,
            initial_session: fs::read(session.join("session.json"))?,
            speakers_rel,
        })
    }

    fn documents(&self) -> io::Result<(Value, Value)> {
        edit_documents(
            self.previous_speakers.as_deref(),
            self.previous_meta.as_deref(),
        )
    }

    fn publish(
        self,
        speakers: &Value,
        mut meta: Value,
        selection: TranscriptSelection,
    ) -> io::Result<TextChange> {
        meta["schemaVersion"] = json!(2);
        meta["edited"] = json!(true);
        meta["lastEditedAtUtc"] = json!(now_utc()?);
        let speakers_bytes = serde_json::to_vec_pretty(speakers).map_err(io::Error::other)?;
        let meta_bytes = serde_json::to_vec_pretty(&meta).map_err(io::Error::other)?;
        let projected = Notebook::project_version_with_speakers(
            self.session,
            self.version,
            &speakers_bytes,
            Some(&meta_bytes),
        )?;
        let speakers_path = self.session.join(&self.speakers_rel);
        let meta_path = self.session.join("meta.json");
        let staged_speakers = stage(&speakers_path, &speakers_bytes)?;
        let staged_meta = stage(&meta_path, &meta_bytes)?;
        let projections = stage_transcript_projections(self.session, self.version, &projected)?;
        if fs::read(self.session.join("session.json"))? != self.initial_session
            || read_if_present(&speakers_path)? != self.previous_speakers
            || read_if_present(&meta_path)? != self.previous_meta
        {
            return Err(io::Error::new(
                io::ErrorKind::WouldBlock,
                "Notebook speaker data changed while saving.",
            ));
        }
        staged_speakers
            .persist(&speakers_path)
            .map_err(|e| e.error)?;
        let mut warning = None;
        let mut record = |result: io::Result<()>| {
            if let Err(error) = result {
                warning.get_or_insert_with(|| {
                    format!("Could not refresh all notebook files. {error}")
                });
            }
        };
        let versions = [self.version.to_owned()];
        record(refresh_seals(
            self.session,
            &versions,
            &self.speakers_rel,
            self.previous_speakers.as_deref(),
        ));
        record((|| {
            staged_meta.persist(&meta_path).map_err(|e| e.error)?;
            refresh_seals(
                self.session,
                &projected.versions,
                Path::new("meta.json"),
                self.previous_meta.as_deref(),
            )
        })());
        for projection in projections {
            record(projection.publish(self.session, &versions));
        }
        Ok(TextChange {
            notebook: projected,
            changed: true,
            warning,
            selection: Some(selection),
        })
    }
}

pub(crate) fn edit_documents(
    speakers: Option<&[u8]>,
    meta: Option<&[u8]>,
) -> io::Result<(Value, Value)> {
    let mut speakers = parse_object(speakers)?;
    let meta = parse_object(meta)?;
    if meta.get("schemaVersion").is_some_and(|version| {
        !version
            .as_u64()
            .is_some_and(|value| (1..=2).contains(&value))
    }) {
        return Err(invalid("Unsupported session metadata."));
    }
    if speakers
        .get("schemaVersion")
        .is_some_and(|version| version.as_u64() != Some(1))
    {
        return Err(invalid("Unsupported speakers file format."));
    }
    speakers["schemaVersion"] = json!(1);
    Ok((speakers, meta))
}

fn validate_rows<'a>(
    book: &'a Notebook,
    expected: &[TranscriptRow],
) -> io::Result<Vec<&'a TranscriptRow>> {
    let mut rows = Vec::with_capacity(expected.len());
    for wanted in expected {
        if wanted.marker || wanted.insertion_id.is_some() || wanted.part_index != 0 {
            return Err(invalid(
                "Choose the first part of a machine transcript line to reassign it.",
            ));
        }
        let current = book
            .transcript
            .iter()
            .find(|row| {
                row.seq == wanted.seq
                    && row.part_index == wanted.part_index
                    && row.insertion_id == wanted.insertion_id
                    && row.text == wanted.text
                    && row.original_text == wanted.original_text
                    && row.start_ms == wanted.start_ms
                    && row.end_ms == wanted.end_ms
                    && row.source == wanted.source
                    && row.split == wanted.split
                    && row.marker == wanted.marker
                    && row.speaker_participant_id == wanted.speaker_participant_id
                    && row.cluster_key == wanted.cluster_key
                    && row.machine_cluster_key == wanted.machine_cluster_key
                    && row.pinned == wanted.pinned
            })
            .ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::WouldBlock,
                    "A selected transcript line changed. Reopen the notebook and try again.",
                )
            })?;
        if rows
            .iter()
            .any(|row: &&TranscriptRow| row.seq == current.seq)
        {
            return Err(invalid("A transcript line is selected more than once."));
        }
        rows.push(current);
    }
    rows.sort_by_key(|row| row.seq);
    Ok(rows)
}

fn mint_cluster_key(side: &str, speakers: &Value, meta: &Value) -> io::Result<String> {
    let prefix = format!("{side}:");
    let mut max = -1_i64;
    let mut consider = |key: &str| {
        if let Some(number) = key
            .strip_prefix(&prefix)
            .and_then(|value| value.parse::<i64>().ok())
        {
            max = max.max(number);
        }
    };
    if let Some(names) = speakers.get("names").and_then(Value::as_object) {
        names.keys().map(String::as_str).for_each(&mut consider);
    }
    if let Some(assignments) = speakers.get("assignments").and_then(Value::as_object)
        && let Some(by_seq) = assignments.get(side).and_then(Value::as_object)
    {
        by_seq
            .values()
            .filter_map(Value::as_str)
            .for_each(&mut consider);
    }
    if let Some(participants) = meta.get("participants").and_then(Value::as_array) {
        for key in participants
            .iter()
            .filter_map(|p| p.get("clusterKey").and_then(Value::as_str))
        {
            consider(key);
        }
    }
    Ok(format!(
        "{prefix}{}",
        max.checked_add(1)
            .ok_or_else(|| invalid("No speaker cluster ids remain."))?
    ))
}

fn object_map<'a>(value: &'a mut Value, key: &str) -> io::Result<&'a mut Map<String, Value>> {
    if value.get(key).is_none() {
        value[key] = json!({});
    }
    value
        .get_mut(key)
        .and_then(Value::as_object_mut)
        .ok_or_else(|| invalid(&format!("Invalid speakers {key}.")))
}

fn parse_object(bytes: Option<&[u8]>) -> io::Result<Value> {
    let value = match bytes {
        Some(bytes) => serde_json::from_slice(bytes).map_err(io::Error::other)?,
        None => json!({}),
    };
    if !value.is_object() {
        return Err(invalid("Invalid speaker data."));
    }
    Ok(value)
}

fn stage(path: &Path, bytes: &[u8]) -> io::Result<tempfile::NamedTempFile> {
    let mut file = tempfile::NamedTempFile::new_in(
        path.parent()
            .ok_or_else(|| invalid("Missing notebook directory"))?,
    )?;
    use std::io::Write;
    file.write_all(bytes)?;
    file.write_all(b"\n")?;
    file.as_file().sync_all()?;
    Ok(file)
}

fn now_utc() -> io::Result<String> {
    OffsetDateTime::now_utc()
        .format(&Rfc3339)
        .map_err(io::Error::other)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture(path: &Path) {
        fs::write(
            path.join("session.json"),
            r#"{"schemaVersion":4,"id":"meeting","endedAtUtc":"2026-01-01T10:00:00Z"}"#,
        )
        .unwrap();
        fs::write(
            path.join("meta.json"),
            r#"{"schemaVersion":2,"title":"Review","participants":[{"id":"p1","name":"Alex","side":"Local","role":"Host","isSelf":true}] ,"extraMeta":42}"#,
        )
        .unwrap();
        fs::write(
            path.join("transcript.jsonl"),
            concat!(
                r#"{"seq":1,"kind":"segment","source":"Local","startMs":0,"endMs":400,"text":"first"}"#,
                "\n",
                r#"{"seq":2,"kind":"segment","source":"Local","startMs":500,"endMs":900,"text":"second"}"#,
                "\n",
                r#"{"seq":3,"kind":"segment","source":"Remote","startMs":1000,"endMs":1400,"text":"remote"}"#
            ),
        )
        .unwrap();
        fs::write(
            path.join("speakers.json"),
            r#"{"schemaVersion":1,"assignments":{"Local":{"1":"Local:2","99":"Local:7"},"Remote":{"8":"Remote:1"}},"pinned":{"Local":["1"]},"names":{"Local:2":"Old","Local:7":"Seven"},"diarisedSources":["Local"],"method":"whisper","unknownField":{"keep":true}}"#,
        )
        .unwrap();
    }

    #[test]
    fn participant_pin_preserves_speaker_maps_and_restore_removes_only_selected_pin() {
        let temp = tempfile::tempdir().unwrap();
        fixture(temp.path());
        let original = Notebook::open(temp.path()).unwrap().transcript[0].clone();
        let pinned = change_speaker(
            temp.path(),
            "v1",
            std::slice::from_ref(&original),
            SpeakerTarget::Participant("p1"),
        )
        .unwrap();
        assert!(pinned.changed);
        assert_eq!(pinned.notebook.transcript[0].label, "Alex");
        assert!(pinned.notebook.transcript[0].pinned);
        let speakers: Value =
            serde_json::from_slice(&fs::read(temp.path().join("speakers.json")).unwrap()).unwrap();
        assert_eq!(speakers["assignments"]["Local"]["1"], "Local:8");
        assert_eq!(speakers["assignments"]["Local"]["99"], "Local:7");
        assert_eq!(speakers["assignments"]["Remote"]["8"], "Remote:1");
        assert_eq!(speakers["pinned"]["Local"], json!(["1"]));
        assert_eq!(speakers["unknownField"]["keep"], true);
        assert_eq!(speakers["diarisedSources"], json!(["Local"]));
        let meta: Value =
            serde_json::from_slice(&fs::read(temp.path().join("meta.json")).unwrap()).unwrap();
        assert_eq!(meta["participants"][0]["clusterKey"], "Local:8");
        assert_eq!(meta["extraMeta"], 42);
        assert_eq!(
            change_speaker(temp.path(), "v1", &[original], SpeakerTarget::Restore)
                .err()
                .unwrap()
                .kind(),
            io::ErrorKind::WouldBlock
        );
        let row = pinned.notebook.transcript[0].clone();
        let restored = change_speaker(temp.path(), "v1", &[row], SpeakerTarget::Restore).unwrap();
        assert!(!restored.notebook.transcript[0].pinned);
        let after: Value =
            serde_json::from_slice(&fs::read(temp.path().join("speakers.json")).unwrap()).unwrap();
        assert!(after["assignments"]["Local"].get("1").is_none());
        assert_eq!(after["assignments"]["Local"]["99"], "Local:7");
        assert_eq!(after["assignments"]["Remote"]["8"], "Remote:1");
        assert_eq!(after["unknownField"]["keep"], true);
    }

    #[test]
    fn named_target_mints_fresh_cluster_and_wrong_side_participant_is_rejected() {
        let temp = tempfile::tempdir().unwrap();
        fixture(temp.path());
        let rows = Notebook::open(temp.path()).unwrap().transcript;
        let named = change_speaker(
            temp.path(),
            "v1",
            &[rows[1].clone()],
            SpeakerTarget::Name("New voice"),
        )
        .unwrap();
        assert_eq!(named.notebook.transcript[1].label, "New voice");
        let speakers: Value =
            serde_json::from_slice(&fs::read(temp.path().join("speakers.json")).unwrap()).unwrap();
        assert_eq!(speakers["names"]["Local:8"], "New voice");
        assert_eq!(speakers["pinned"]["Local"], json!(["1", "2"]));
        assert_eq!(
            change_speaker(
                temp.path(),
                "v1",
                &[rows[2].clone()],
                SpeakerTarget::Participant("p1")
            )
            .err()
            .unwrap()
            .kind(),
            io::ErrorKind::InvalidData
        );
    }

    #[test]
    fn manual_cluster_rename_clears_qualified_name_provenance() {
        let temp = tempfile::tempdir().unwrap();
        fixture(temp.path());
        let speaker_path = temp.path().join("speakers.json");
        let mut speakers: Value =
            serde_json::from_slice(&fs::read(&speaker_path).unwrap()).unwrap();
        speakers["suggestionProvenance"] = json!({"Local:2": {
            "personId":"person-1", "score":0.99,
            "acceptedAtUtc":"2026-01-01T00:00:00Z", "qualificationDatasetSha256":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
        }});
        fs::write(&speaker_path, serde_json::to_vec(&speakers).unwrap()).unwrap();
        let row = Notebook::open(temp.path()).unwrap().transcript[0].clone();
        rename_speaker_cluster(temp.path(), "v1", &row, "Renamed manually").unwrap();
        let actual: Value = serde_json::from_slice(&fs::read(&speaker_path).unwrap()).unwrap();
        assert_eq!(actual["names"]["Local:2"], "Renamed manually");
        assert!(actual["suggestionProvenance"].get("Local:2").is_none());
    }

    #[test]
    fn rebuilds_only_the_edited_transcript_version() {
        let temp = tempfile::tempdir().unwrap();
        let session = temp.path();
        fixture(session);
        let version = "v2-distil-v3.5-2026-01-01";
        fs::write(
            session.join("session.json"),
            serde_json::to_vec(&json!({
                "schemaVersion": 4, "id": "meeting", "endedAtUtc": "2026-01-01T10:00:00Z",
                "versions": [{"id": version}],
            }))
            .unwrap(),
        )
        .unwrap();
        let content = session.join("versions").join(version);
        fs::create_dir_all(&content).unwrap();
        fs::copy(
            session.join("transcript.jsonl"),
            content.join("transcript.jsonl"),
        )
        .unwrap();
        fs::write(session.join("transcript.txt"), "Version one").unwrap();
        let rows = Notebook::open_version(session, version).unwrap().transcript;
        change_speaker(
            session,
            version,
            &rows[0..1],
            SpeakerTarget::Name("Version two"),
        )
        .unwrap();
        assert_eq!(
            fs::read_to_string(session.join("transcript.txt")).unwrap(),
            "Version one"
        );
        assert!(
            fs::read_to_string(content.join("transcript.txt"))
                .unwrap()
                .contains("Version two")
        );
    }
}
