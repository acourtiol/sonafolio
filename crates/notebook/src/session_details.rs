//! Safe, session-level metadata edits. Transcript sources and media are never edited here.
use crate::{
    Notebook, TextChange, invalid, lock_session, portable_component,
    projections::{read_if_present, stage_transcript_projections},
    refresh_seals, stage_json,
};
use serde_json::{Value, json};
use std::{
    fs,
    io::{self, Write},
    path::Path,
};
use time::{OffsetDateTime, UtcOffset, format_description::well_known::Rfc3339};

const META_SCHEMA: u64 = 2;

mod speakers;
pub use speakers::SessionSpeakers;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SessionDetails {
    pub title: String,
    pub description: String,
    pub medium: String,
    pub archived: bool,
    /// Short, user-defined labels used only by the local notebook library.
    pub tags: Vec<String>,
    pub speakers: SessionSpeakers,
}

/// Read the user-editable metadata from a finalized session.
pub fn session_details(path: &Path) -> io::Result<SessionDetails> {
    Notebook::open(path)?;
    let bytes = read_meta(path)?;
    details_from_bytes(bytes.as_deref())
}

/// Save user-visible details only when the editor's visible values still match disk.
/// Unknown metadata fields are preserved, and all version seals are refreshed for meta.json.
pub fn save_session_details(
    path: &Path,
    version: &str,
    expected: &SessionDetails,
    updated: &SessionDetails,
) -> io::Result<TextChange> {
    validate_details(updated)?;
    transact(path, version, |current, meta| {
        if current != expected {
            return Err(io::Error::new(
                io::ErrorKind::WouldBlock,
                "Session details changed while editing.",
            ));
        }
        if current == updated {
            return Ok(None);
        }
        meta["title"] = json!(updated.title);
        meta["description"] = json!(updated.description);
        meta["medium"] = json!(updated.medium);
        meta["archived"] = json!(updated.archived);
        if current.tags != updated.tags {
            meta["tags"] = json!(updated.tags);
        }
        if current.speakers != updated.speakers {
            updated.speakers.write_to(meta)?;
        }
        Ok(Some(updated.clone()))
    })
}

/// Toggle archive state from fresh metadata, so a stale caller cannot overwrite a title edit.
pub fn archive_session(path: &Path, version: &str, archived: bool) -> io::Result<TextChange> {
    transact(path, version, |current, meta| {
        if current.archived == archived {
            return Ok(None);
        }
        meta["archived"] = json!(archived);
        let mut updated = current.clone();
        updated.archived = archived;
        Ok(Some(updated))
    })
}

fn transact(
    path: &Path,
    version: &str,
    mutate: impl FnOnce(&SessionDetails, &mut Value) -> io::Result<Option<SessionDetails>>,
) -> io::Result<TextChange> {
    if !portable_component(version) {
        return Err(invalid("Invalid transcript version"));
    }
    let _guard = lock_session(path)?;
    let session_path = path.join("session.json");
    let initial_session = fs::read(&session_path)?;
    let notebook = Notebook::open_version(path, version)?;
    let meta_path = path.join("meta.json");
    let previous_meta = read_meta(path)?;
    let current = details_from_bytes(previous_meta.as_deref())?;
    let mut meta = load_meta(previous_meta.as_deref())?;
    let updated = match mutate(&current, &mut meta)? {
        Some(updated) => updated,
        None => {
            return Ok(TextChange {
                notebook,
                changed: false,
                warning: None,
                selection: None,
            });
        }
    };
    meta["schemaVersion"] = json!(META_SCHEMA);
    let staged_meta = stage_json(&meta_path, &meta)?;

    let speakers_changed = current.speakers != updated.speakers;
    let mut staged_projections = Vec::new();
    let updated_notebook = if speakers_changed || updated.title != current.title {
        let projected = Notebook::project_version_with_metadata(path, version, &meta)?;
        for item in &notebook.versions {
            let version_book = if item == version {
                projected.clone()
            } else {
                Notebook::project_version_with_metadata(path, item, &meta)?
            };
            let files = stage_transcript_projections(path, item, &version_book)?;
            staged_projections.push((item.clone(), files));
        }
        projected
    } else {
        let mut book = notebook.clone();
        book.archived = updated.archived;
        book
    };
    let session_txt = path.join("session.txt");
    let previous_session_txt = read_if_present(&session_txt)?;
    let staged_session_txt = stage_session_text(path, &updated_notebook, &updated)?;

    if read_if_present(&meta_path)? != previous_meta || fs::read(&session_path)? != initial_session
    {
        return Err(io::Error::new(
            io::ErrorKind::WouldBlock,
            "Session metadata changed while saving.",
        ));
    }
    staged_meta
        .persist(&meta_path)
        .map_err(|error| error.error)?;

    let mut warning = None;
    let mut record = |result: io::Result<()>| {
        if let Err(error) = result {
            warning.get_or_insert_with(|| {
                format!("Could not refresh all session projections. {error}")
            });
        }
    };
    record(refresh_seals(
        path,
        &notebook.versions,
        Path::new("meta.json"),
        previous_meta.as_deref(),
    ));
    record((|| {
        staged_session_txt
            .persist(&session_txt)
            .map_err(|error| error.error)?;
        refresh_seals(
            path,
            &notebook.versions,
            Path::new("session.txt"),
            previous_session_txt.as_deref(),
        )
    })());
    for (version, files) in staged_projections {
        for projection in files {
            record(projection.publish(path, std::slice::from_ref(&version)));
        }
    }
    Ok(TextChange {
        notebook: updated_notebook,
        changed: true,
        warning,
        selection: None,
    })
}

/// Prepare the root session metadata document from a finalized or pending projection.
pub fn stage_current_session_text(
    path: &Path,
    notebook: &Notebook,
) -> io::Result<tempfile::NamedTempFile> {
    let details = details_from_bytes(read_meta(path)?.as_deref())?;
    stage_session_text(path, notebook, &details)
}

fn stage_session_text(
    path: &Path,
    notebook: &Notebook,
    details: &SessionDetails,
) -> io::Result<tempfile::NamedTempFile> {
    let mut staged = tempfile::NamedTempFile::new_in(path)?;
    let session: Value =
        serde_json::from_slice(&fs::read(path.join("session.json"))?).map_err(io::Error::other)?;
    let matters = if notebook.matter_ids.is_empty() {
        "(none)".to_owned()
    } else {
        notebook.matter_ids.join(", ")
    };
    let participants = if notebook.participants.is_empty() {
        "(none)".to_owned()
    } else {
        notebook
            .participants
            .iter()
            .map(|person| {
                if person.name.trim().is_empty() {
                    format!("{} ({})", person.side, person.id)
                } else {
                    person.name.clone()
                }
            })
            .collect::<Vec<_>>()
            .join(", ")
    };
    let medium = &details.medium;
    writeln!(staged, "{}\n", notebook.title)?;
    writeln!(staged, "Matter(s): {matters}")?;
    writeln!(staged, "Participants: {participants}")?;
    writeln!(
        staged,
        "Date: {}",
        date_line(&session, notebook.duration_ms)
    )?;
    writeln!(staged, "Medium: {medium}")?;
    writeln!(
        staged,
        "Description: {}",
        if details.description.is_empty() {
            "(none)"
        } else {
            &details.description
        }
    )?;
    writeln!(staged, "Summary: (none)")?;
    staged.as_file().sync_all()?;
    Ok(staged)
}

fn date_line(session: &Value, duration_ms: u64) -> String {
    let started = session["startedAtUtc"]
        .as_str()
        .and_then(|value| OffsetDateTime::parse(value, &Rfc3339).ok());
    let offset_minutes = session["utcOffsetMinutes"].as_i64().unwrap_or(0);
    let offset = i32::try_from(offset_minutes)
        .ok()
        .and_then(|minutes| minutes.checked_mul(60))
        .and_then(|seconds| UtcOffset::from_whole_seconds(seconds).ok())
        .unwrap_or(UtcOffset::UTC);
    let Some(started) = started.map(|value| value.to_offset(offset)) else {
        return "(unknown)".into();
    };
    let start = format!(
        "{:04}-{:02}-{:02} {:02}:{:02}",
        started.year(),
        started.month() as u8,
        started.day(),
        started.hour(),
        started.minute()
    );
    let minutes = (duration_ms as f64 / 60_000.0).round() as u64;
    let ended = session["endedAtUtc"]
        .as_str()
        .and_then(|value| OffsetDateTime::parse(value, &Rfc3339).ok())
        .map(|value| value.to_offset(offset));
    if let Some(ended) = ended {
        format!(
            "{start} - {:02}:{:02} ({minutes} min)",
            ended.hour(),
            ended.minute()
        )
    } else {
        format!("{start} ({minutes} min)")
    }
}

fn read_meta(path: &Path) -> io::Result<Option<Vec<u8>>> {
    match fs::read(path.join("meta.json")) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

fn load_meta(bytes: Option<&[u8]>) -> io::Result<Value> {
    let value = match bytes {
        Some(bytes) => serde_json::from_slice::<Value>(bytes).map_err(io::Error::other)?,
        None => json!({}),
    };
    let object = value
        .as_object()
        .ok_or_else(|| invalid("Invalid session metadata"))?;
    let version = object
        .get("schemaVersion")
        .and_then(Value::as_u64)
        .unwrap_or(1);
    if version > META_SCHEMA {
        return Err(invalid("Unsupported session metadata version"));
    }
    Ok(value)
}

fn details_from_bytes(bytes: Option<&[u8]>) -> io::Result<SessionDetails> {
    let value = load_meta(bytes)?;
    let object = value
        .as_object()
        .ok_or_else(|| invalid("Invalid session metadata"))?;
    let string = |key: &str, default: &str| -> io::Result<String> {
        match object.get(key) {
            None | Some(Value::Null) => Ok(default.to_owned()),
            Some(Value::String(value)) => Ok(value.clone()),
            _ => Err(invalid("Invalid session metadata field")),
        }
    };
    let medium = normalize_medium(&string("medium", "Webex")?);
    let archived = match object.get("archived") {
        None | Some(Value::Null) => false,
        Some(Value::Bool(value)) => *value,
        _ => return Err(invalid("Invalid session metadata field")),
    };
    let tags = match object.get("tags") {
        None | Some(Value::Null) => Vec::new(),
        Some(Value::Array(values)) => values
            .iter()
            .map(|value| {
                value
                    .as_str()
                    .map(str::to_owned)
                    .ok_or_else(|| invalid("Invalid session metadata field"))
            })
            .collect::<io::Result<Vec<_>>>()?,
        _ => return Err(invalid("Invalid session metadata field")),
    };
    Ok(SessionDetails {
        title: string("title", "")?,
        description: string("description", "")?,
        medium,
        archived,
        tags,
        speakers: serde_json::from_value(value).map_err(io::Error::other)?,
    })
}

fn validate_details(details: &SessionDetails) -> io::Result<()> {
    validate_medium(&details.medium)?;
    if details.title.chars().count() > 500 || details.description.chars().count() > 20_000 {
        return Err(invalid("Session title or description is too long"));
    }
    if details.tags.len() > 12 {
        return Err(invalid("Use at most 12 notebook tags."));
    }
    let mut seen = std::collections::BTreeSet::new();
    for tag in &details.tags {
        let trimmed = tag.trim();
        if trimmed.is_empty()
            || trimmed.chars().count() > 32
            || trimmed.chars().any(char::is_control)
            || !seen.insert(trimmed.to_lowercase())
        {
            return Err(invalid(
                "Notebook tags must be unique labels of 1–32 characters.",
            ));
        }
    }
    Ok(())
}

fn validate_medium(medium: &str) -> io::Result<()> {
    if ["Webex", "Zoom", "Teams", "Phone", "In-person", "Other"].contains(&medium) {
        Ok(())
    } else {
        Err(invalid("Invalid session medium"))
    }
}

fn normalize_medium(medium: &str) -> String {
    match medium {
        "InPerson" => "In-person".to_owned(),
        "Manual" => "Other".to_owned(),
        "Webex" | "Zoom" | "Teams" | "Phone" | "In-person" | "Other" => medium.to_owned(),
        _ => "Other".to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::SpeakerSource;

    fn fixture() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path();
        fs::write(
            path.join("session.json"),
            r#"{"schemaVersion":4,"id":"meeting","endedAtUtc":"2026-12-01T10:00:00Z","activeVersion":"v1","versions":[]}"#,
        ).unwrap();
        fs::write(path.join("meta.json"), r#"{"schemaVersion":1,"title":"Old title","description":"Old description","medium":"Teams","participantIds":["p1"],"externalField":{"kept":true}}"#).unwrap();
        fs::write(
            path.join("transcript.jsonl"),
            r#"{"seq":1,"source":"Local","startMs":1000,"text":"Original record"}"#,
        )
        .unwrap();
        fs::write(path.join("local.wav"), b"audio bytes").unwrap();
        dir
    }

    #[test]
    fn speaker_edits_refresh_every_version_and_preserve_raw_transcripts() {
        let dir = fixture();
        let path = dir.path();
        let session_path = path.join("session.json");
        let mut session: Value = serde_json::from_slice(&fs::read(&session_path).unwrap()).unwrap();
        session["versions"] = json!([{"id":"v2-review"}]);
        fs::write(&session_path, serde_json::to_vec(&session).unwrap()).unwrap();
        let meta_path = path.join("meta.json");
        let mut meta: Value = serde_json::from_slice(&fs::read(&meta_path).unwrap()).unwrap();
        meta["participants"] = json!([{"id":"p-self","name":"Camille","side":"Local","isSelf":true,"role":"Analyst","future":7}]);
        fs::write(&meta_path, serde_json::to_vec(&meta).unwrap()).unwrap();
        let version = path.join("versions/v2-review");
        fs::create_dir_all(&version).unwrap();
        fs::write(
            version.join("transcript.jsonl"),
            r#"{"seq":1,"source":"Local","startMs":1000,"text":"Reviewed record"}"#,
        )
        .unwrap();
        for (directory, version_id) in [(path, "v1"), (&version, "v2-review")] {
            let seal =
                json!({"schemaVersion":1,"sessionId":"meeting","versionId":version_id,"files":[]});
            fs::write(
                directory.join("manifest.json"),
                serde_json::to_vec(&seal).unwrap(),
            )
            .unwrap();
        }
        let original_raw = fs::read(path.join("transcript.jsonl")).unwrap();
        let reviewed_raw = fs::read(version.join("transcript.jsonl")).unwrap();

        let saved = session_details(path).unwrap();
        let mut pending = saved.clone();
        pending.speakers.rename("p-self", "Ari");
        assert!(pending.speakers.add(
            SpeakerSource::Remote,
            Some("roster-member"),
            "Sam",
            Some("Chair")
        ));
        assert!(
            !pending
                .speakers
                .add(SpeakerSource::Local, Some("roster-member"), "Sam", None)
        );
        assert!(saved.speakers.changes_attribution(&pending.speakers));
        let outcome = save_session_details(path, "v2-review", &saved, &pending).unwrap();
        assert_eq!(outcome.notebook.transcript[0].label, "Ari");
        assert!(outcome.warning.is_none());
        assert_eq!(session_details(path).unwrap(), pending);
        assert_eq!(
            fs::read(path.join("transcript.jsonl")).unwrap(),
            original_raw
        );
        assert_eq!(
            fs::read(version.join("transcript.jsonl")).unwrap(),
            reviewed_raw
        );
        for folder in [path, &version] {
            assert!(
                fs::read_to_string(folder.join("transcript.txt"))
                    .unwrap()
                    .contains("Ari")
            );
        }
        let seal = |folder: &Path| -> Vec<String> {
            let manifest: Value =
                serde_json::from_slice(&fs::read(folder.join("manifest.json")).unwrap()).unwrap();
            manifest["files"]
                .as_array()
                .unwrap()
                .iter()
                .filter_map(|file| file["name"].as_str().map(str::to_owned))
                .collect()
        };
        let baseline = seal(path);
        assert!(baseline.iter().any(|name| name == "transcript.txt"));
        assert!(baseline.iter().all(|name| !name.starts_with("versions/")));
        let reviewed = seal(&version);
        assert!(
            reviewed
                .iter()
                .any(|name| name == "versions/v2-review/transcript.txt")
        );
        assert!(reviewed.iter().all(|name| name != "transcript.txt"));
        let meta: Value = serde_json::from_slice(&fs::read(meta_path).unwrap()).unwrap();
        assert_eq!(meta["participants"][0]["future"], 7);
        assert_eq!(meta["participants"][1]["role"], "Chair");
        assert_eq!(meta["externalField"]["kept"], true);
        let stale = save_session_details(path, "v1", &saved, &pending)
            .err()
            .unwrap();
        assert_eq!(stale.kind(), io::ErrorKind::WouldBlock);
    }

    #[test]
    fn rename_restore_and_archive_preserve_raw_record_and_unknown_metadata() {
        let dir = fixture();
        let path = dir.path();
        let transcript = fs::read(path.join("transcript.jsonl")).unwrap();
        let audio = fs::read(path.join("local.wav")).unwrap();
        let original = session_details(path).unwrap();
        let renamed = SessionDetails {
            title: "New title".into(),
            description: "Updated note".into(),
            medium: "In-person".into(),
            tags: vec!["follow-up".into(), "Q4".into()],
            ..original.clone()
        };
        let saved = save_session_details(path, "v1", &original, &renamed).unwrap();
        assert!(saved.changed);
        assert_eq!(saved.notebook.title, "New title");
        assert_eq!(session_details(path).unwrap(), renamed);

        let restored = save_session_details(path, "v1", &renamed, &original).unwrap();
        assert!(restored.changed);
        assert_eq!(session_details(path).unwrap(), original);

        let archived = archive_session(path, "v1", true).unwrap();
        assert!(archived.notebook.archived);
        assert!(session_details(path).unwrap().archived);
        let unarchived = archive_session(path, "v1", false).unwrap();
        assert!(!unarchived.notebook.archived);
        assert!(!session_details(path).unwrap().archived);

        assert_eq!(fs::read(path.join("transcript.jsonl")).unwrap(), transcript);
        assert_eq!(fs::read(path.join("local.wav")).unwrap(), audio);
        let meta: Value =
            serde_json::from_slice(&fs::read(path.join("meta.json")).unwrap()).unwrap();
        assert_eq!(meta["externalField"]["kept"], true);
        assert_eq!(meta["participantIds"][0], "p1");
        assert_eq!(meta["schemaVersion"], 2);
    }

    #[test]
    fn tags_are_short_unique_labels_and_unknown_fields_survive() {
        let dir = fixture();
        let path = dir.path();
        let original = session_details(path).unwrap();
        let updated = SessionDetails {
            tags: vec!["Planning".into(), "planning".into()],
            ..original.clone()
        };
        assert_eq!(
            save_session_details(path, "v1", &original, &updated)
                .err()
                .unwrap()
                .kind(),
            io::ErrorKind::InvalidData
        );
        let updated = SessionDetails {
            tags: vec!["Planning".into()],
            ..original.clone()
        };
        save_session_details(path, "v1", &original, &updated).unwrap();
        let meta: Value =
            serde_json::from_slice(&fs::read(path.join("meta.json")).unwrap()).unwrap();
        assert_eq!(meta["externalField"]["kept"], true);
        assert_eq!(session_details(path).unwrap().tags, ["Planning"]);
    }

    #[test]
    fn stale_details_are_rejected_and_archive_reads_fresh_title() {
        let dir = fixture();
        let path = dir.path();
        let stale = session_details(path).unwrap();
        let mut external: Value =
            serde_json::from_slice(&fs::read(path.join("meta.json")).unwrap()).unwrap();
        external["title"] = json!("Concurrent title");
        fs::write(
            path.join("meta.json"),
            serde_json::to_vec(&external).unwrap(),
        )
        .unwrap();
        let attempted = SessionDetails {
            title: "stale overwrite".into(),
            ..stale.clone()
        };
        assert_eq!(
            save_session_details(path, "v1", &stale, &attempted)
                .err()
                .unwrap()
                .kind(),
            io::ErrorKind::WouldBlock
        );
        archive_session(path, "v1", true).unwrap();
        let details = session_details(path).unwrap();
        assert_eq!(details.title, "Concurrent title");
        assert!(details.archived);
    }

    #[test]
    fn harmless_metadata_edit_preserves_a_preexisting_raw_integrity_mismatch() {
        let dir = fixture();
        let path = dir.path();
        fs::write(
            path.join("manifest.json"),
            r#"{"schemaVersion":1,"sessionId":"meeting","versionId":"v1","files":[{"name":"transcript.jsonl","sizeBytes":1,"sha256":"00"}]}"#,
        )
        .unwrap();
        let before = crate::verify_integrity(path, "meeting", "v1")
            .unwrap()
            .unwrap();
        assert_eq!(before.changed, ["transcript.jsonl"]);

        let original = session_details(path).unwrap();
        let updated = SessionDetails {
            title: "Renamed despite prior mismatch".into(),
            ..original.clone()
        };
        assert!(
            save_session_details(path, "v1", &original, &updated)
                .unwrap()
                .changed
        );
        let after = crate::verify_integrity(path, "meeting", "v1")
            .unwrap()
            .unwrap();
        assert_eq!(after.changed, ["transcript.jsonl"]);
    }
}
