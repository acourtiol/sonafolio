use super::{check_cancelled, containers};
use crate::{Notebook, invalid, lock_session, matters};
use serde_json::Value;
use std::{
    collections::HashSet,
    fs,
    io::{self, Write},
    path::Path,
    sync::atomic::AtomicBool,
};
use tempfile::NamedTempFile;
use zip::{ZipWriter, write::SimpleFileOptions};

/// Per-session outcome for a collection archive. Live and deleted sessions are counted as skipped.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CollectionArchiveReport {
    pub total: usize,
    pub completed: usize,
    pub added: usize,
    pub skipped: usize,
}

/// Export one collection's matter snapshot and associated finalized sessions.
///
/// Each session is locked and archived separately. The output is staged beside its destination,
/// never overwrites an existing file, and is removed automatically if the operation fails or is
/// cancelled. `progress` receives (completed, total), including an initial (0, total) update.
pub fn export_collection_archive(
    root: &Path,
    id: &str,
    destination: &Path,
    cancelled: &AtomicBool,
    mut progress: impl FnMut(usize, usize),
) -> io::Result<CollectionArchiveReport> {
    check_cancelled(cancelled)?;
    let root = root.canonicalize()?;
    let matter_bytes = matter_snapshot(&root, id)?;
    let sessions_root = match root.join("sessions").canonicalize() {
        Ok(path) if path.starts_with(&root) => path,
        Ok(_) => return Err(invalid("The sessions folder points outside this library.")),
        Err(error) if error.kind() == io::ErrorKind::NotFound => root.join("sessions"),
        Err(error) => return Err(error),
    };

    let targets = if sessions_root.is_dir() {
        Notebook::discover(&root)?
            .into_iter()
            .filter(|listing| listing.matter_ids.iter().any(|matter| matter == id))
            .filter_map(|listing| {
                listing
                    .path
                    .canonicalize()
                    .ok()
                    .filter(|path| path.parent() == Some(sessions_root.as_path()))
            })
            .collect::<Vec<_>>()
    } else {
        Vec::new()
    };
    let pending = count_tagged_unfinished(&root, &sessions_root, id, cancelled)?;
    let total = targets.len().saturating_add(pending);
    let mut report = CollectionArchiveReport {
        total,
        skipped: pending,
        ..CollectionArchiveReport::default()
    };
    progress(0, total);
    if pending > 0 {
        report.completed = pending;
        progress(report.completed, total);
    }

    let destination_parent = destination
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."))
        .canonicalize()?;
    if destination_parent.starts_with(&root) {
        return Err(invalid(
            "Choose an archive destination outside the LocalScribe library.",
        ));
    }
    let filename = destination
        .file_name()
        .ok_or_else(|| invalid("Choose an archive filename."))?;
    let destination = destination_parent.join(filename);
    if destination.try_exists()? {
        return Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            "An archive with this name already exists.",
        ));
    }

    let mut temporary = NamedTempFile::new_in(&destination_parent)?;
    {
        let mut archive = ZipWriter::new(temporary.as_file_mut());
        archive
            .start_file(
                "matter.json",
                SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated),
            )
            .map_err(zip_error)?;
        archive.write_all(&matter_bytes)?;

        for session in targets {
            check_cancelled(cancelled)?;
            match add_one_session(&mut archive, &session, cancelled) {
                Ok(true) => report.added += 1,
                Ok(false) => report.skipped += 1,
                Err(error) => return Err(error),
            }
            report.completed += 1;
            progress(report.completed, total);
        }
        check_cancelled(cancelled)?;
        archive.finish().map_err(zip_error)?;
    }
    temporary.as_file().sync_all()?;
    check_cancelled(cancelled)?;
    let temporary = temporary.into_temp_path();
    temporary
        .persist_noclobber(destination)
        .map_err(|error| error.error)?;
    Ok(report)
}

fn matter_snapshot(root: &Path, id: &str) -> io::Result<Vec<u8>> {
    let matters_root = root.join("matters").canonicalize()?;
    if !matters_root.starts_with(root) {
        return Err(invalid("The matters folder points outside this library."));
    }
    let matter_path = matters_root.join(id).join("matter.json");
    let canonical_matter = matter_path.canonicalize()?;
    if !canonical_matter.starts_with(&matters_root)
        || canonical_matter
            .file_name()
            .is_none_or(|name| name != "matter.json")
    {
        return Err(invalid("The collection file points outside this library."));
    }
    let _guard = lock_session(&matters_root)?;
    matters::open(root, id)?.ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::NotFound,
            "The selected collection no longer exists.",
        )
    })?;
    fs::read(canonical_matter)
}

fn add_one_session<W: Write + io::Seek>(
    archive: &mut ZipWriter<W>,
    session: &Path,
    cancelled: &AtomicBool,
) -> io::Result<bool> {
    if session.canonicalize().ok().as_deref() != Some(session) {
        return Ok(false);
    }
    let _guard = match lock_session(session) {
        Ok(guard) => guard,
        Err(error) if error.kind() == io::ErrorKind::NotFound && !session.exists() => {
            return Ok(false);
        }
        Err(error) => return Err(error),
    };
    if !session.join("session.json").is_file() {
        return Ok(false);
    }
    let book = match Notebook::open(session) {
        Ok(book) => book,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(error),
    };
    let directory_id = session
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| invalid("A session folder has an invalid name."))?;
    if book.id != directory_id || !safe_archive_component(&book.id) {
        return Err(invalid(
            "A session ID cannot be represented safely in the archive.",
        ));
    }
    check_cancelled(cancelled)?;
    containers::add_session_folder(archive, session, &format!("{}/", book.id), cancelled)?;
    Ok(true)
}

fn count_tagged_unfinished(
    root: &Path,
    sessions_root: &Path,
    matter_id: &str,
    cancelled: &AtomicBool,
) -> io::Result<usize> {
    let staging = root.join("recording-staging");
    let mut pending = HashSet::new();
    for location in [sessions_root, staging.as_path()] {
        let Ok(metadata) = fs::symlink_metadata(location) else {
            continue;
        };
        if !metadata.is_dir() || is_reparse_point(&metadata) {
            continue;
        }
        for entry in fs::read_dir(location)? {
            check_cancelled(cancelled)?;
            let entry = entry?;
            let id = entry.file_name();
            if id.to_string_lossy().starts_with('.') {
                continue;
            }
            let path = entry.path();
            let metadata = fs::symlink_metadata(&path)?;
            if !metadata.is_dir() || is_reparse_point(&metadata) {
                continue;
            }
            let canonical = match path.canonicalize() {
                Ok(path) if path.parent() == Some(location) && path.starts_with(root) => path,
                _ => continue,
            };
            let Ok(meta) = read_json_value(&canonical.join("meta.json")) else {
                continue;
            };
            let tagged = meta
                .get("matterIds")
                .and_then(Value::as_array)
                .is_some_and(|ids| ids.iter().any(|value| value.as_str() == Some(matter_id)));
            if tagged
                && read_json_value(&sessions_root.join(&id).join("session.json"))
                    .ok()
                    .and_then(|session| session["endedAtUtc"].as_str().map(str::is_empty))
                    .unwrap_or(true)
            {
                pending.insert(id);
            }
        }
    }
    Ok(pending.len())
}

#[cfg(windows)]
fn is_reparse_point(metadata: &fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    metadata.file_attributes() & 0x400 != 0
}

#[cfg(not(windows))]
fn is_reparse_point(metadata: &fs::Metadata) -> bool {
    metadata.file_type().is_symlink()
}

fn read_json_value(path: &Path) -> io::Result<Value> {
    serde_json::from_slice(&fs::read(path)?).map_err(io::Error::other)
}

fn safe_archive_component(value: &str) -> bool {
    !value.is_empty()
        && value != "."
        && value != ".."
        && !value.contains(['/', '\\', ':'])
        && !value.chars().any(char::is_control)
        && Path::new(value).components().count() == 1
}

fn zip_error(error: zip::result::ZipError) -> io::Error {
    io::Error::other(error)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        fs::{self, File},
        io::Read,
        path::PathBuf,
        sync::atomic::AtomicBool,
    };
    use zip::ZipArchive;

    fn setup(root: &Path) -> (PathBuf, PathBuf, PathBuf) {
        let matters = root.join("matters/case");
        fs::create_dir_all(&matters).unwrap();
        let matter_path = matters.join("matter.json");
        fs::write(
            &matter_path,
            br#"{"schemaVersion":2,"id":"case","name":"Case","future":true}"#,
        )
        .unwrap();
        let sessions = root.join("sessions");
        let complete = sessions.join("meeting-a");
        fs::create_dir_all(complete.join("notebook")).unwrap();
        fs::create_dir_all(complete.join("versions/v2")).unwrap();
        fs::write(
            complete.join("session.json"),
            br#"{"schemaVersion":4,"id":"meeting-a","endedAtUtc":"2026-12-01T10:00:00Z"}"#,
        )
        .unwrap();
        fs::write(
            complete.join("meta.json"),
            br#"{"schemaVersion":2,"matterIds":["case"]}"#,
        )
        .unwrap();
        fs::write(complete.join("transcript.jsonl"), "").unwrap();
        fs::write(complete.join("versions/v2/transcript.jsonl"), "").unwrap();
        fs::write(complete.join("audio.wav"), b"audio bytes").unwrap();
        fs::write(complete.join("embeddings.json"), b"private vector").unwrap();
        fs::write(complete.join("speaker-hints.json"), b"private cue").unwrap();
        fs::write(
            complete.join("notebook/notebook.json"),
            br#"{"schemaVersion":1,"notes":"private notes","entries":[],"slides":[],"drafts":[]}"#,
        )
        .unwrap();
        fs::write(complete.join("cache.tmp"), b"temporary").unwrap();

        let unrelated = sessions.join("meeting-b");
        fs::create_dir_all(&unrelated).unwrap();
        fs::write(
            unrelated.join("session.json"),
            br#"{"schemaVersion":4,"id":"meeting-b","endedAtUtc":"2026-12-01T10:00:00Z"}"#,
        )
        .unwrap();
        fs::write(unrelated.join("meta.json"), br#"{"matterIds":[]}"#).unwrap();
        fs::write(unrelated.join("transcript.jsonl"), "unrelated\n").unwrap();

        let unfinished = sessions.join("meeting-live");
        fs::create_dir_all(&unfinished).unwrap();
        fs::write(
            unfinished.join("session.json"),
            br#"{"schemaVersion":4,"id":"meeting-live"}"#,
        )
        .unwrap();
        fs::write(unfinished.join("meta.json"), br#"{"matterIds":["case"]}"#).unwrap();
        (matter_path, complete, unfinished)
    }

    #[test]
    fn exports_matter_snapshot_and_finalized_tagged_sessions_with_privacy_filters() {
        let root = tempfile::tempdir().unwrap();
        let (matter_path, complete, _) = setup(root.path());
        let staged = root.path().join("recording-staging/meeting-in-progress");
        fs::create_dir_all(&staged).unwrap();
        fs::write(staged.join("meta.json"), br#"{"matterIds":["case"]}"#).unwrap();
        let matter_bytes = fs::read(&matter_path).unwrap();
        let output_dir = tempfile::tempdir().unwrap();
        let output = output_dir.path().join("case.zip");
        let mut updates = Vec::new();

        let report = export_collection_archive(
            root.path(),
            "case",
            &output,
            &AtomicBool::new(false),
            |done, total| updates.push((done, total)),
        )
        .unwrap();

        assert_eq!(report.total, 3);
        assert_eq!(report.completed, 3);
        assert_eq!(report.added, 1);
        assert_eq!(report.skipped, 2);
        assert_eq!(updates, [(0, 3), (2, 3), (3, 3)]);
        let mut archive = ZipArchive::new(File::open(&output).unwrap()).unwrap();
        let names = (0..archive.len())
            .map(|index| {
                archive
                    .by_index(index)
                    .unwrap()
                    .name()
                    .unwrap()
                    .into_owned()
            })
            .collect::<Vec<_>>();
        assert!(names.contains(&"matter.json".to_owned()));
        assert!(names.contains(&"meeting-a/session.json".to_owned()));
        assert!(names.contains(&"meeting-a/versions/v2/transcript.jsonl".to_owned()));
        assert!(names.contains(&"meeting-a/audio.wav".to_owned()));
        assert!(!names.iter().any(|name| name.starts_with("meeting-b/")));
        assert!(!names.iter().any(|name| name.starts_with("meeting-live/")));
        assert!(!names.iter().any(|name| name.contains("notebook/")));
        assert!(!names.iter().any(|name| name.ends_with("embeddings.json")));
        assert!(
            !names
                .iter()
                .any(|name| name.ends_with("speaker-hints.json"))
        );
        assert!(!names.iter().any(|name| name.ends_with(".tmp")));
        let mut archived_matter = Vec::new();
        archive
            .by_name("matter.json")
            .unwrap()
            .read_to_end(&mut archived_matter)
            .unwrap();
        assert_eq!(archived_matter, matter_bytes);
        assert_eq!(fs::read(complete.join("transcript.jsonl")).unwrap(), b"");
    }

    #[test]
    fn archive_is_no_clobber_and_cancellation_leaves_no_output() {
        let root = tempfile::tempdir().unwrap();
        setup(root.path());
        let output_dir = tempfile::tempdir().unwrap();
        let output = output_dir.path().join("case.zip");
        fs::write(&output, b"keep existing").unwrap();
        assert_eq!(
            export_collection_archive(
                root.path(),
                "case",
                &output,
                &AtomicBool::new(false),
                |_, _| {},
            )
            .unwrap_err()
            .kind(),
            io::ErrorKind::AlreadyExists
        );
        assert_eq!(fs::read(&output).unwrap(), b"keep existing");

        let cancelled = output_dir.path().join("cancelled.zip");
        assert_eq!(
            export_collection_archive(
                root.path(),
                "case",
                &cancelled,
                &AtomicBool::new(true),
                |_, _| {},
            )
            .unwrap_err()
            .kind(),
            io::ErrorKind::Interrupted
        );
        assert!(!cancelled.exists());
    }

    #[test]
    fn deleted_session_is_skipped_without_recreation() {
        let root = tempfile::tempdir().unwrap();
        let (_, _, live) = setup(root.path());
        let next = root.path().join("sessions/meeting-c");
        fs::create_dir_all(&next).unwrap();
        fs::write(
            next.join("session.json"),
            br#"{"schemaVersion":4,"id":"meeting-c","endedAtUtc":"2026-12-01T10:00:00Z"}"#,
        )
        .unwrap();
        fs::write(
            next.join("meta.json"),
            br#"{"schemaVersion":2,"matterIds":["case"]}"#,
        )
        .unwrap();
        fs::write(next.join("transcript.jsonl"), "").unwrap();
        let output_dir = tempfile::tempdir().unwrap();
        let output = output_dir.path().join("case.zip");
        let report = export_collection_archive(
            root.path(),
            "case",
            &output,
            &AtomicBool::new(false),
            |done, _| {
                if done == 2 {
                    fs::remove_dir_all(&next).unwrap();
                }
            },
        )
        .unwrap();
        assert_eq!(report.added, 1);
        assert_eq!(report.skipped, 2);
        assert!(!next.exists());
        assert!(live.exists());
    }
}
