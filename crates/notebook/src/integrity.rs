use crate::{invalid, portable_component, read_json, stage_json};
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    fs::File,
    io::{self, Read, Seek, SeekFrom},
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

fn manifest_path(session: &Path, version: &str) -> PathBuf {
    if version == "v1" {
        session.join("manifest.json")
    } else {
        session.join("versions").join(version).join("manifest.json")
    }
}

/// Refresh one deliberately changed text file in existing version seals.
/// Call inside the session write lock with the exact bytes observed before the write.
pub fn refresh_seals(
    session: &Path,
    versions: &[String],
    file: &Path,
    previous: Option<&[u8]>,
) -> io::Result<()> {
    let name = file
        .iter()
        .map(|part| part.to_str().filter(|part| portable_component(part)))
        .collect::<Option<Vec<_>>>()
        .filter(|parts| !parts.is_empty())
        .ok_or_else(|| invalid("Invalid sealed file path"))?
        .join("/");
    let current = session.join(file);
    let mut input = File::open(current)?;
    let metadata = input.metadata()?;
    let modified = OffsetDateTime::from(metadata.modified()?)
        .format(&Rfc3339)
        .map_err(io::Error::other)?;
    let hash = file_hash(&mut input)?;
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
    let previous = previous.map(|bytes| (bytes.len() as u64, hex::encode(Sha256::digest(bytes))));
    for version in versions {
        if !portable_component(version) {
            return Err(invalid("Invalid transcript version"));
        }
        let path = manifest_path(session, version);
        let mut manifest: Value = match read_json(&path) {
            Ok(value) => value,
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            Err(error) => return Err(error),
        };
        if manifest["schemaVersion"] != 1 || manifest["versionId"] != version.as_str() {
            return Err(invalid("Invalid session integrity seal"));
        }
        let files = manifest["files"]
            .as_array_mut()
            .ok_or_else(|| invalid("Invalid integrity seal entries"))?;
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
