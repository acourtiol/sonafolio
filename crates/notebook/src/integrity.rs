use crate::{invalid, portable_component, read_json, stage_json};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File},
    io::{self, Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
};
use time::{OffsetDateTime, format_description::well_known::Rfc3339};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Manifest {
    schema_version: u32,
    session_id: String,
    version_id: String,
    files: Vec<SealedFile>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct SealedFile {
    pub(crate) name: String,
    pub(crate) sha256: String,
    pub(crate) size_bytes: u64,
}

pub struct IntegrityReport {
    pub checked: usize,
    pub changed: Vec<String>,
    pub missing: Vec<String>,
}

/// Rehash each file listed by the existing .NET-compatible version seal.
pub fn verify_integrity(
    session: &Path,
    session_id: &str,
    version: &str,
) -> io::Result<Option<IntegrityReport>> {
    let Some(files) = sealed_files(session, session_id, version)? else {
        return Ok(None);
    };
    let root = session.canonicalize()?;
    let mut report = IntegrityReport {
        checked: files.len(),
        changed: Vec::new(),
        missing: Vec::new(),
    };
    for item in files {
        let relative = file_path(&item.name)?;
        let path = match root.join(relative).canonicalize() {
            Ok(path) => path,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                report.missing.push(item.name);
                continue;
            }
            Err(error) => return Err(error),
        };
        if !path.starts_with(&root) || !path.is_file() {
            return Err(invalid(
                "An integrity seal entry points outside the notebook or is not a file",
            ));
        }
        let mut file = File::open(path)?;
        if file.metadata()?.len() != item.size_bytes
            || !file_hash(&mut file)?.eq_ignore_ascii_case(&item.sha256)
        {
            report.changed.push(item.name);
        }
    }
    Ok(Some(report))
}

pub(crate) fn sealed_files(
    session: &Path,
    session_id: &str,
    version: &str,
) -> io::Result<Option<Vec<SealedFile>>> {
    let Some(mut manifest) = read_manifest(session, session_id, version)? else {
        return Ok(None);
    };
    // Older imports sealed the editable notebook document alongside provenance.
    // The backup still checks the document against its archive checksum.
    if version == "v1"
        && manifest
            .files
            .iter()
            .any(|entry| entry.name == "notebook/import-provenance.json")
        && manifest
            .files
            .iter()
            .any(|entry| entry.name == "notebook/notebook.json")
        && read_json::<Value>(&session.join("session.json"))?["origin"] == "transcript-import"
        && session
            .join("notebook/notebook.json")
            .symlink_metadata()
            .is_ok_and(|metadata| metadata.is_file())
    {
        manifest
            .files
            .retain(|entry| entry.name != "notebook/notebook.json");
    }

    // The old projection refresh could add a clone of another version's entry.
    // Accept that layout only if the projection is sealed by its declared owner.
    let mut files = Vec::with_capacity(manifest.files.len());
    for entry in manifest.files {
        if let Some(owner) = projection_owner(&entry.name)
            && owner != version
            && (owner == "v1"
                || read_json::<crate::Session>(&session.join("session.json"))?
                    .versions
                    .iter()
                    .any(|version| version.id == owner))
            && read_manifest(session, session_id, owner)?
                .is_some_and(|other| other.files.iter().any(|file| file.name == entry.name))
        {
            continue;
        }
        files.push(entry);
    }
    if files.is_empty() {
        return Err(invalid("Invalid session integrity seal"));
    }
    Ok(Some(files))
}

fn projection_owner(name: &str) -> Option<&str> {
    if matches!(name, "transcript.md" | "transcript.txt") {
        return Some("v1");
    }
    let (version, file) = name.strip_prefix("versions/")?.split_once('/')?;
    (version != "v1"
        && portable_component(version)
        && matches!(file, "transcript.md" | "transcript.txt"))
    .then_some(version)
}

fn read_manifest(session: &Path, session_id: &str, version: &str) -> io::Result<Option<Manifest>> {
    if !portable_component(version) {
        return Err(invalid("Invalid transcript version"));
    }
    let manifest: Manifest = match read_json(&manifest_path(session, version)) {
        Ok(manifest) => manifest,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    if manifest.schema_version != 1
        || manifest.session_id != session_id
        || manifest.version_id != version
        || manifest.files.is_empty()
    {
        return Err(invalid("Invalid session integrity seal"));
    }
    Ok(Some(manifest))
}

/// Remove known invalid preview entries under the session write lease. Existing
/// hashes for canonical files and valid projections are never replaced here.
pub(crate) fn repair_preview_seals(session: &Path, versions: &[String]) -> io::Result<()> {
    let descriptor: Value = read_json(&session.join("session.json"))?;
    let id = descriptor["id"]
        .as_str()
        .ok_or_else(|| invalid("Invalid session identifier"))?;
    let root = session.canonicalize()?;
    let mut manifests = std::collections::BTreeMap::new();
    for version in versions
        .iter()
        .filter(|version| portable_component(version))
    {
        let path = manifest_path(session, version);
        let Ok(value) = read_json::<Value>(&path) else {
            continue;
        };
        if value["schemaVersion"] == 1
            && value["sessionId"] == id
            && value["versionId"] == version.as_str()
            && value["files"].is_array()
        {
            manifests.insert(version, value);
        }
    }

    for (version, manifest) in &manifests {
        let mut repaired = manifest.clone();
        let files = repaired["files"]
            .as_array_mut()
            .expect("manifest file array checked");
        let before = files.len();
        let imported = *version == "v1"
            && files.iter().any(|entry| {
                entry["name"] == "notebook/import-provenance.json"
                    && sealed_entry_matches(&root, entry)
            });
        files.retain(|entry| {
            if imported && entry["name"] == "notebook/notebook.json" {
                return false;
            }
            !versions
                .iter()
                .filter(|owner| portable_component(owner))
                .any(|owner| {
                    owner != *version
                        && ["txt", "md"].iter().any(|extension| {
                            let foreign = if owner == "v1" {
                                format!("transcript.{extension}")
                            } else {
                                format!("versions/{owner}/transcript.{extension}")
                            };
                            if entry["name"] != foreign {
                                return false;
                            }
                            match manifests.get(owner) {
                                Some(owner_manifest) => {
                                    owner_manifest["files"].as_array().is_some_and(|owned| {
                                        owned.iter().any(|candidate| {
                                            candidate["name"] == foreign
                                                && sealed_entry_matches(&root, candidate)
                                        })
                                    })
                                }
                                // Preview could add an entry to other seals even when the owner
                                // did not have a seal of its own.
                                None => {
                                    fs::symlink_metadata(manifest_path(&root, owner))
                                        .is_err_and(|error| error.kind() == io::ErrorKind::NotFound)
                                        && root
                                            .join(if owner == "v1" {
                                                "transcript.jsonl".to_owned()
                                            } else {
                                                format!("versions/{owner}/transcript.jsonl")
                                            })
                                            .is_file()
                                }
                            }
                        })
                })
        });
        if files.len() != before
            && !files.is_empty()
            && files.iter().all(|entry| sealed_entry_matches(&root, entry))
        {
            let path = manifest_path(session, version);
            stage_json(&path, &repaired)?
                .persist(path)
                .map_err(|error| error.error)?;
        }
    }
    Ok(())
}

fn sealed_entry_matches(root: &Path, entry: &Value) -> bool {
    let path = (|| {
        let relative = file_path(entry["name"].as_str()?).ok()?;
        let path = root.join(relative);
        let canonical = path.canonicalize().ok()?;
        (canonical == path && canonical.starts_with(root)).then_some(canonical)
    })();
    let Some(path) = path else { return false };
    let mut options = fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW);
    }
    let Ok(mut file) = options.open(path) else {
        return false;
    };
    file.metadata().is_ok_and(|metadata| {
        metadata.is_file() && Some(metadata.len()) == entry["sizeBytes"].as_u64()
    }) && file_hash(&mut file).is_ok_and(|hash| {
        entry["sha256"]
            .as_str()
            .is_some_and(|expected| expected.eq_ignore_ascii_case(&hash))
    })
}

fn manifest_path(session: &Path, version: &str) -> PathBuf {
    if version == "v1" {
        session.join("manifest.json")
    } else {
        session.join("versions").join(version).join("manifest.json")
    }
}

type ContentStamp = (u64, String);

fn stamp(bytes: &[u8]) -> ContentStamp {
    (bytes.len() as u64, hex::encode(Sha256::digest(bytes)))
}

/// Evidence for refreshing a seal after an interrupted canonical file replacement.
#[derive(Serialize, Deserialize)]
pub struct SealUpdate {
    versions: Vec<String>,
    file: PathBuf,
    before: Option<ContentStamp>,
    after: ContentStamp,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    replay: Option<String>,
}

impl SealUpdate {
    pub fn new(versions: &[String], file: &Path, before: Option<&[u8]>, after: &[u8]) -> Self {
        Self {
            versions: versions.to_vec(),
            file: file.to_owned(),
            before: before.map(stamp),
            after: stamp(after),
            replay: None,
        }
    }

    pub(crate) fn with_replay(mut self, bytes: &[u8]) -> io::Result<Self> {
        self.replay = Some(
            std::str::from_utf8(bytes)
                .map_err(io::Error::other)?
                .to_owned(),
        );
        Ok(self)
    }
}

fn seal_intent_path(session: &Path) -> io::Result<PathBuf> {
    let path = session.canonicalize()?;
    let key = hex::encode(Sha256::digest(path.as_os_str().as_encoded_bytes()));
    let settings = crate::vocabulary::store::user_settings_dir()
        .ok_or_else(|| io::Error::other("Could not locate private notebook recovery settings."))?;
    Ok(settings
        .join("notebook-seal-recovery")
        .join(format!("{key}.json")))
}

fn current_stamp(root: &Path, update: &SealUpdate) -> io::Result<Option<ContentStamp>> {
    let name = sealed_name(&update.file)?;
    let relative = file_path(&name)?;
    let path = root.join(relative);
    match fs::symlink_metadata(&path) {
        Ok(metadata) if metadata.file_type().is_file() && path.canonicalize()? == path => {
            let hash = file_hash(&mut File::open(path)?)?;
            Ok(Some((metadata.len(), hash)))
        }
        Ok(_) => Err(invalid(
            "The interrupted notebook change no longer points to a regular file.",
        )),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

/// Record the evidence before publishing replacements. The caller holds the session write lease.
pub fn prepare_seal_updates(session: &Path, updates: &[SealUpdate]) -> io::Result<()> {
    if updates.is_empty() {
        return Ok(());
    }
    let intent = seal_intent_path(session)?;
    let root = session.canonicalize()?;
    for update in updates {
        if current_stamp(&root, update)? != update.before {
            return Err(io::Error::new(
                io::ErrorKind::WouldBlock,
                "A sealed file changed before publication.",
            ));
        }
    }
    let parent = intent
        .parent()
        .expect("private notebook recovery directory");
    fs::create_dir_all(parent)?;
    let value = serde_json::to_value(updates).map_err(io::Error::other)?;
    stage_json(&intent, &value)?
        .persist_noclobber(&intent)
        .map_err(|error| error.error)?;
    #[cfg(unix)]
    File::open(parent)?.sync_all()?;
    Ok(())
}

/// Refresh only replacements whose exact new bytes reached disk. Keep an ambiguous
/// intent for inspection. Verification and read-only callers do not run recovery.
pub fn recover_seal_updates(session: &Path) -> io::Result<()> {
    let intent = seal_intent_path(session)?;
    let updates: Vec<SealUpdate> = match fs::symlink_metadata(&intent) {
        Ok(metadata) if metadata.file_type().is_file() => read_json(&intent)?,
        Ok(_) => {
            return Err(invalid(
                "The notebook recovery intent is not a regular file.",
            ));
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error),
    };
    let root = session.canonicalize()?;
    let mut committed = Vec::new();
    let mut waiting = Vec::new();
    for update in updates {
        let current = current_stamp(&root, &update)?;
        if current == update.before {
            waiting.push(update);
        } else if current.as_ref() == Some(&update.after) {
            committed.push(update);
        } else {
            return Err(invalid(
                "A file changed after an interrupted notebook update. The original seals were preserved.",
            ));
        }
    }
    // A partially applied edit batch needs all of its sidecars. Leave an
    // entirely untouched intent alone when its caller never published a file.
    if !committed.is_empty() {
        for update in waiting {
            let Some(replay) = &update.replay else {
                continue;
            };
            if stamp(replay.as_bytes()) != update.after
                || current_stamp(&root, &update)? != update.before
            {
                return Err(invalid(
                    "An interrupted edit does not match its saved replacement.",
                ));
            }
            let target = root.join(file_path(&sealed_name(&update.file)?)?);
            let parent = target
                .parent()
                .ok_or_else(|| invalid("Invalid recovery target."))?;
            if parent.canonicalize()? != parent {
                return Err(invalid("The recovery folder moved outside the notebook."));
            }
            let mut temporary = tempfile::NamedTempFile::new_in(parent)?;
            temporary.write_all(replay.as_bytes())?;
            temporary.as_file().sync_all()?;
            if current_stamp(&root, &update)? != update.before {
                return Err(invalid(
                    "A notebook sidecar changed while finishing an interrupted edit.",
                ));
            }
            temporary.persist(target).map_err(|error| error.error)?;
            committed.push(update);
        }
    }
    for update in committed {
        refresh_seals_from_stamp(
            &root,
            &update.versions,
            &update.file,
            update.before,
            Some(&update.after),
        )?;
    }
    fs::remove_file(intent)
}

fn sealed_name(file: &Path) -> io::Result<String> {
    file.iter()
        .map(|part| part.to_str().filter(|part| portable_component(part)))
        .collect::<Option<Vec<_>>>()
        .filter(|parts| !parts.is_empty() && !file.is_absolute())
        .map(|parts| parts.join("/"))
        .ok_or_else(|| invalid("Invalid sealed file path"))
}

/// Refresh one deliberately changed text file in existing version seals.
/// Call inside the session write lock with the exact bytes observed before the write.
pub fn refresh_seals(
    session: &Path,
    versions: &[String],
    file: &Path,
    previous: Option<&[u8]>,
) -> io::Result<()> {
    refresh_seals_from_stamp(session, versions, file, previous.map(stamp), None)
}

fn refresh_seals_from_stamp(
    session: &Path,
    versions: &[String],
    file: &Path,
    previous: Option<ContentStamp>,
    expected: Option<&ContentStamp>,
) -> io::Result<()> {
    let name = sealed_name(file)?;
    let current = session.join(file);
    let mut input = File::open(current)?;
    let metadata = input.metadata()?;
    let modified = OffsetDateTime::from(metadata.modified()?)
        .format(&Rfc3339)
        .map_err(io::Error::other)?;
    let hash = file_hash(&mut input)?;
    if let Some((length, expected_hash)) = expected
        && (metadata.len() != *length || &hash != expected_hash)
    {
        return Err(invalid(
            "The recovered file changed before its seal was refreshed.",
        ));
    }
    let inserted = if file.file_name().is_some_and(|name| name == "edits.json") {
        input.seek(SeekFrom::Start(0))?;
        let edits: Value = serde_json::from_reader(&mut input).map_err(io::Error::other)?;
        Some(
            edits["insertions"]
                .as_object()
                .into_iter()
                .flatten()
                .map(|(id, line)| {
                    json!({
                        "id": id,
                        "startMs": line["startMs"].as_u64().unwrap_or(0),
                        "addedAtUtc": line["addedAtUtc"].as_str().unwrap_or("0001-01-01T00:00:00Z"),
                    })
                })
                .collect::<Vec<_>>(),
        )
    } else {
        None
    };
    for version in versions {
        if !portable_component(version) {
            return Err(invalid("Invalid transcript version"));
        }
        let path = manifest_path(session, version);
        let mut manifest: Value = match read_json(&path) {
            Ok(value) => value,
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            // An unsupported or damaged seal must remain evidence and must
            // not prevent recovery of other, valid seals in the notebook.
            Err(error) if expected.is_some() && error.kind() == io::ErrorKind::InvalidData => {
                continue;
            }
            Err(error) => return Err(error),
        };
        if manifest["schemaVersion"] != 1 || manifest["versionId"] != version.as_str() {
            if expected.is_some() {
                continue;
            }
            return Err(invalid("Invalid session integrity seal"));
        }
        let Some(files) = manifest["files"].as_array_mut() else {
            if expected.is_some() {
                continue;
            }
            return Err(invalid("Invalid integrity seal entries"));
        };
        if let Some(entry) = files.iter_mut().find(|entry| entry["name"] == name) {
            // A mismatch belongs to the previous state. Keep the seal that discloses it.
            if !previous.as_ref().is_some_and(|(len, digest)| {
                entry["sizeBytes"].as_u64() == Some(*len)
                    && entry["sha256"]
                        .as_str()
                        .is_some_and(|hash| hash.eq_ignore_ascii_case(digest))
            }) {
                continue;
            }
            entry["sizeBytes"] = json!(metadata.len());
            entry["sha256"] = json!(hash);
            entry["modifiedUtc"] = json!(modified);
        } else if previous.is_none() {
            files.push(json!({
                "name": name, "sizeBytes": metadata.len(),
                "sha256": hash, "modifiedUtc": modified
            }));
        } else {
            continue;
        }
        files.sort_by(|a, b| a["name"].as_str().cmp(&b["name"].as_str()));
        if let Some(insertions) = &inserted {
            manifest["insertedLines"] = json!(insertions);
        }
        manifest["writtenAtUtc"] = json!(modified);
        stage_json(&path, &manifest)?
            .persist(path)
            .map_err(|error| error.error)?;
    }
    Ok(())
}

fn file_path(name: &str) -> io::Result<PathBuf> {
    let mut path = PathBuf::new();
    for component in name.split('/') {
        if !portable_component(component) {
            return Err(invalid("An integrity seal entry has an invalid file path"));
        }
        path.push(component);
    }
    Ok(path)
}

fn file_hash(file: &mut File) -> io::Result<String> {
    let mut hasher = Sha256::new();
    let mut buffer = [0; 65536];
    loop {
        let count = file.read(&mut buffer)?;
        if count == 0 {
            break;
        }
        hasher.update(&buffer[..count]);
    }
    Ok(hex::encode(hasher.finalize()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn edited_import_backup_and_legacy_annotation_seal_repair() {
        let root = tempfile::tempdir().unwrap();
        let (session, book) = crate::transcript_import::import_transcript(
            root.path(),
            None,
            "notes.txt",
            "Example sentence from the first guest.",
        )
        .unwrap();
        let annotations = fs::read(session.join("notebook/notebook.json")).unwrap();
        let manifest_path = session.join("manifest.json");
        let mut manifest: Value = read_json(&manifest_path).unwrap();
        assert!(
            manifest["files"]
                .as_array()
                .unwrap()
                .iter()
                .all(|entry| entry["name"] != "notebook/notebook.json")
        );
        let (size, sha) = stamp(&annotations);
        manifest["files"].as_array_mut().unwrap().push(json!({
            "name": "notebook/notebook.json", "sizeBytes": size, "sha256": sha,
        }));
        stage_json(&manifest_path, &manifest)
            .unwrap()
            .persist(&manifest_path)
            .unwrap();
        crate::Notebook::save_notes(&session, &book.notes, "My changes").unwrap();
        crate::backup::export_backup(&session, &root.path().join("before.zip")).unwrap();
        crate::refresh_all_projections(
            root.path(),
            &std::sync::atomic::AtomicBool::new(false),
            |_, _| {},
        )
        .unwrap();
        let repaired: Value = read_json(&manifest_path).unwrap();
        assert!(
            repaired["files"]
                .as_array()
                .unwrap()
                .iter()
                .all(|entry| entry["name"] != "notebook/notebook.json")
        );
        assert!(
            verify_integrity(&session, &book.id, "v1")
                .unwrap()
                .unwrap()
                .changed
                .is_empty()
        );
        crate::backup::export_backup(&session, &root.path().join("after.zip")).unwrap();
    }

    #[test]
    fn seals_recover_only_an_exact_known_replacement() {
        let root = tempfile::tempdir().unwrap();
        let session = root.path();
        let transcript = Path::new("transcript.txt");
        fs::write(session.join(transcript), "before").unwrap();
        let (size, hash) = stamp(b"before");
        let manifest = session.join("manifest.json");
        fs::write(
            &manifest,
            serde_json::to_vec(&json!({
                "schemaVersion": 1, "sessionId": "meeting", "versionId": "v1",
                "files": [{"name": "transcript.txt", "sizeBytes": size, "sha256": hash}]
            }))
            .unwrap(),
        )
        .unwrap();
        let versions = ["v1".to_owned()];
        prepare_seal_updates(
            session,
            &[SealUpdate::new(
                &versions,
                transcript,
                Some(b"before"),
                b"after",
            )],
        )
        .unwrap();
        fs::write(session.join(transcript), "different").unwrap();
        assert!(recover_seal_updates(session).is_err());
        assert_eq!(
            verify_integrity(session, "meeting", "v1")
                .unwrap()
                .unwrap()
                .changed,
            ["transcript.txt"]
        );
        fs::write(session.join(transcript), "after").unwrap();
        recover_seal_updates(session).unwrap();
        assert!(
            verify_integrity(session, "meeting", "v1")
                .unwrap()
                .unwrap()
                .changed
                .is_empty()
        );
    }

    #[test]
    fn recovery_finishes_an_interrupted_sidecar_batch() {
        let root = tempfile::tempdir().unwrap();
        let session = root.path();
        let edits = Path::new("edits.json");
        let meta = Path::new("meta.json");
        fs::write(session.join(edits), "{}").unwrap();
        fs::write(session.join(meta), "{}").unwrap();
        let versions = ["v1".to_owned()];
        let proposed_edits = br#"{"schemaVersion":2}"#;
        let proposed_meta = br#"{"title":"Updated title"}"#;
        prepare_seal_updates(
            session,
            &[
                SealUpdate::new(&versions, edits, Some(b"{}"), proposed_edits)
                    .with_replay(proposed_edits)
                    .unwrap(),
                SealUpdate::new(&versions, meta, Some(b"{}"), proposed_meta)
                    .with_replay(proposed_meta)
                    .unwrap(),
            ],
        )
        .unwrap();
        fs::write(session.join(edits), proposed_edits).unwrap();
        recover_seal_updates(session).unwrap();
        assert_eq!(fs::read(session.join(meta)).unwrap(), proposed_meta);
        assert!(recover_seal_updates(session).is_ok());
    }

    #[test]
    fn detects_missing_and_same_size_changed_files() {
        let session = tempfile::tempdir().unwrap();
        let root = session.path();
        let transcript = root.join("transcript.jsonl");
        fs::write(&transcript, "original").unwrap();
        fs::write(root.join("manifest.json"), serde_json::to_vec(&serde_json::json!({
            "schemaVersion": 1, "sessionId": "meeting", "versionId": "v1",
            "files": [
                { "name": "transcript.jsonl", "sizeBytes": 8, "sha256": hex::encode(Sha256::digest(b"original")) },
                { "name": "local.wav", "sizeBytes": 1, "sha256": "" }
            ]
        })).unwrap()).unwrap();
        let first = verify_integrity(root, "meeting", "v1").unwrap().unwrap();
        assert!(first.changed.is_empty());
        assert_eq!(first.missing, ["local.wav"]);
        fs::write(transcript, "replaced").unwrap();
        let second = verify_integrity(root, "meeting", "v1").unwrap().unwrap();
        assert_eq!(second.changed, ["transcript.jsonl"]);
    }
}
