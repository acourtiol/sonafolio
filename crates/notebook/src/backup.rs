//! Full, user-owned offline notebook backups. These are intentionally distinct from share
//! archives: they preserve notebook-private material while omitting machine-local state.
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File, OpenOptions},
    io::{self, Read, Seek, SeekFrom, Write},
    path::{Component, Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
};
use tempfile::NamedTempFile;
use walkdir::WalkDir;
use zip::{CompressionMethod, ZipArchive, ZipWriter, write::SimpleFileOptions};

const MANIFEST: &str = "backup-manifest.json";
const MAX_FILES: usize = 50_000;
const MAX_FILE_SIZE: u64 = 2 * 1024 * 1024 * 1024;
const MAX_TOTAL_SIZE: u64 = 8 * 1024 * 1024 * 1024;
const MAX_MANIFEST_SIZE: u64 = 16 * 1024 * 1024;

#[derive(Debug, Serialize, Deserialize)]
struct BackupManifest {
    format: String,
    schema_version: u32,
    files: BTreeMap<String, FileRecord>,
}

#[derive(Debug, Serialize, Deserialize)]
struct FileRecord {
    size: u64,
    sha256: String,
}

fn invalid(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

fn safe_path(name: &str) -> bool {
    if name.is_empty() || name.contains('\\') || name.starts_with('/') {
        return false;
    }
    name.split('/').all(|part| {
        if part.is_empty()
            || part == "."
            || part == ".."
            || part.ends_with(['.', ' '])
            || part
                .chars()
                .any(|character| character.is_control() || "<>:\"|?*".contains(character))
        {
            return false;
        }
        let stem = part.split('.').next().unwrap_or("").to_ascii_uppercase();
        !matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL")
            && !(stem.len() == 4
                && (stem.starts_with("COM") || stem.starts_with("LPT"))
                && matches!(stem.as_bytes()[3], b'1'..=b'9'))
    }) && Path::new(name)
        .components()
        .all(|component| matches!(component, Component::Normal(_)))
}

/// Local-only files omitted from full notebook archives. Paths are relative to the notebook.
pub fn is_excluded_path(path: &Path) -> bool {
    path.components().any(|component| {
        let Some(part) = component.as_os_str().to_str() else {
            return true;
        };
        let name = part.to_ascii_lowercase();
        name.starts_with('.') || name == "embeddings.json"
    })
}

fn archive_path(root: &Path, name: &str) -> PathBuf {
    name.split('/')
        .fold(root.to_owned(), |path, part| path.join(part))
}

fn safe_id(id: &str) -> bool {
    !id.starts_with('.') && !id.contains('/') && safe_path(id)
}

fn regular_file_entry(mode: Option<u32>) -> bool {
    mode.is_none_or(|mode| matches!(mode & 0o170000, 0 | 0o100000))
}

fn digest_file(path: &Path, cancel: &AtomicBool) -> io::Result<(u64, String)> {
    let mut file = File::open(path)?;
    let mut hasher = Sha256::new();
    let mut size = 0u64;
    let mut buffer = [0u8; 64 * 1024];
    loop {
        check_cancelled(cancel)?;
        let count = file.read(&mut buffer)?;
        if count == 0 {
            break;
        }
        size = size
            .checked_add(count as u64)
            .ok_or_else(|| invalid("backup size overflow"))?;
        if size > MAX_FILE_SIZE {
            return Err(io::Error::new(
                io::ErrorKind::FileTooLarge,
                "Notebook file exceeds the backup size limit.",
            ));
        }
        hasher.update(&buffer[..count]);
    }
    Ok((size, hex::encode(hasher.finalize())))
}

fn check_notebook_seals(
    root: &Path,
    book: &crate::Notebook,
    files: &BTreeMap<String, FileRecord>,
) -> io::Result<()> {
    for version in &book.versions {
        if !safe_id(version) {
            return Err(invalid("backup has an invalid transcript version"));
        }
        let Some(seal) = crate::integrity::sealed_files(root, &book.id, version)? else {
            continue;
        };
        let excluded_embedding = if version == "v1" {
            "embeddings.json".to_owned()
        } else {
            format!("versions/{version}/embeddings.json")
        };
        let mut archived_entries = seal
            .into_iter()
            .filter(|entry| entry.name != excluded_embedding)
            .peekable();
        if archived_entries.peek().is_none()
            || !archived_entries.all(|entry| {
                files.get(&entry.name).is_some_and(|file| {
                    file.size == entry.size_bytes && file.sha256.eq_ignore_ascii_case(&entry.sha256)
                })
            })
        {
            return Err(invalid(
                "A transcript version failed its integrity check. Open the notebook to review the damaged or missing files before backing it up.",
            ));
        }
    }
    Ok(())
}

fn check_cancelled(cancel: &AtomicBool) -> io::Result<()> {
    if cancel.load(Ordering::Acquire) {
        return Err(io::Error::new(
            io::ErrorKind::Interrupted,
            "Notebook backup operation cancelled.",
        ));
    }
    Ok(())
}

fn zip_io(error: zip::result::ZipError) -> io::Error {
    match error {
        zip::result::ZipError::Io(error) => error,
        error => io::Error::other(error),
    }
}

struct ArchiveOutput<'a> {
    file: &'a mut File,
    limit: u64,
    position: u64,
}

impl Write for ArchiveOutput<'_> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if buf.len() as u64 > self.limit.saturating_sub(self.position) {
            return Err(io::Error::new(
                io::ErrorKind::FileTooLarge,
                "Notebook backup exceeds the archive size limit.",
            ));
        }
        let count = self.file.write(buf)?;
        self.position += count as u64;
        Ok(count)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.file.flush()
    }
}

impl Seek for ArchiveOutput<'_> {
    fn seek(&mut self, position: SeekFrom) -> io::Result<u64> {
        self.position = self.file.seek(position)?;
        Ok(self.position)
    }
}

/// Write a full local backup archive, preserving private notebook contents and excluding local
/// sync ancestry and voice embeddings. The destination is published atomically and never replaced.
pub fn export_backup(notebook: &Path, destination: &Path) -> io::Result<()> {
    export_backup_with_limit(
        notebook,
        destination,
        MAX_TOTAL_SIZE,
        &AtomicBool::new(false),
    )
}

/// Write a backup with a caller-specific compressed size limit and cancellation.
pub fn export_backup_with_limit(
    notebook: &Path,
    destination: &Path,
    archive_limit: u64,
    cancel: &AtomicBool,
) -> io::Result<()> {
    check_cancelled(cancel)?;
    let root_metadata = fs::symlink_metadata(notebook)?;
    if !root_metadata.file_type().is_dir() {
        return Err(invalid("notebook must be a real directory"));
    }
    let notebook = notebook.canonicalize()?;
    if !notebook.is_dir() {
        return Err(invalid("notebook must be a directory"));
    }
    let _lease = crate::lock_session(&notebook)?;
    let session_meta = fs::symlink_metadata(notebook.join("session.json"))?;
    if !session_meta.file_type().is_file() || session_meta.len() > 1024 * 1024 {
        return Err(invalid("invalid notebook session descriptor"));
    }
    let session: serde_json::Value =
        serde_json::from_reader(File::open(notebook.join("session.json"))?.take(1024 * 1024 + 1))?;
    if session["endedAtUtc"].as_str().is_none_or(str::is_empty) {
        return Err(invalid("only completed notebooks can be backed up"));
    }
    if !session["id"].as_str().is_some_and(safe_id) {
        return Err(invalid("notebook session identifier is invalid"));
    }

    let mut files = BTreeMap::new();
    let mut portable_names = BTreeSet::new();
    let mut total = 0u64;
    for item in WalkDir::new(&notebook).follow_links(false).min_depth(1) {
        check_cancelled(cancel)?;
        let item = item.map_err(io::Error::other)?;
        if item.file_type().is_symlink() {
            return Err(invalid("notebook contains a symbolic link"));
        }
        if !item.file_type().is_file()
            || is_excluded_path(
                item.path()
                    .strip_prefix(&notebook)
                    .map_err(io::Error::other)?,
            )
        {
            continue;
        }
        let relative = item
            .path()
            .strip_prefix(&notebook)
            .map_err(io::Error::other)?;
        let name = relative
            .to_str()
            .ok_or_else(|| invalid("notebook has a non-UTF-8 path"))?
            .replace(std::path::MAIN_SEPARATOR, "/");
        if !safe_path(&name)
            || name.eq_ignore_ascii_case(MANIFEST)
            || !portable_names.insert(name.to_lowercase())
        {
            return Err(invalid("notebook contains an unsafe path"));
        }
        let (size, sha256) = digest_file(item.path(), cancel)?;
        total = total
            .checked_add(size)
            .ok_or_else(|| invalid("backup size overflow"))?;
        if total > MAX_TOTAL_SIZE || files.len() >= MAX_FILES {
            return Err(io::Error::new(
                io::ErrorKind::FileTooLarge,
                "Notebook exceeds the backup file count or size limit.",
            ));
        }
        files.insert(name, FileRecord { size, sha256 });
    }
    if !files.contains_key("session.json") {
        return Err(invalid("notebook has no session descriptor"));
    }
    let book = crate::Notebook::open(&notebook)?;
    check_notebook_seals(&notebook, &book, &files)?;
    let manifest = BackupManifest {
        format: "sonafolio-notebook-backup".into(),
        schema_version: 1,
        files,
    };
    let manifest_bytes = serde_json::to_vec(&manifest)?;
    if manifest_bytes.len() as u64 > MAX_MANIFEST_SIZE {
        return Err(invalid("notebook backup manifest is too large"));
    }
    let parent = destination
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let mut temp = NamedTempFile::new_in(parent)?;
    {
        let mut zip = ZipWriter::new(ArchiveOutput {
            file: temp.as_file_mut(),
            limit: archive_limit.min(MAX_TOTAL_SIZE),
            position: 0,
        });
        // Drive uses the archive digest to recognize a notebook version. The
        // time of export must not create another copy of identical content.
        let options = SimpleFileOptions::default()
            .compression_method(CompressionMethod::Deflated)
            .last_modified_time(zip::DateTime::default());
        for (name, record) in &manifest.files {
            zip.start_file(name, options).map_err(zip_io)?;
            let mut input = File::open(archive_path(&notebook, name))?;
            let mut hasher = Sha256::new();
            let mut size = 0u64;
            let mut buffer = [0u8; 64 * 1024];
            loop {
                check_cancelled(cancel)?;
                let count = input.read(&mut buffer)?;
                if count == 0 {
                    break;
                }
                size += count as u64;
                hasher.update(&buffer[..count]);
                zip.write_all(&buffer[..count])?;
            }
            if size != record.size || hex::encode(hasher.finalize()) != record.sha256 {
                return Err(invalid("notebook changed while backup was being written"));
            }
        }
        zip.start_file(MANIFEST, options).map_err(zip_io)?;
        zip.write_all(&manifest_bytes)?;
        zip.finish().map_err(zip_io)?;
    }
    temp.as_file().sync_all()?;
    check_cancelled(cancel)?;
    temp.persist_noclobber(destination)
        .map_err(|error| error.error)?;
    Ok(())
}

/// Verify and restore a backup under its original identity in `sessions_dir`.
/// Publishing to an existing destination is refused, preserving both the source and its citations.
pub fn restore_backup(archive_file: &Path, sessions_dir: &Path) -> io::Result<PathBuf> {
    restore_backup_cancellable(archive_file, sessions_dir, &AtomicBool::new(false))
}

pub fn restore_backup_cancellable(
    archive_file: &Path,
    sessions_dir: &Path,
    cancel: &AtomicBool,
) -> io::Result<PathBuf> {
    check_cancelled(cancel)?;
    let metadata = fs::symlink_metadata(archive_file)?;
    if !metadata.file_type().is_file() || metadata.len() > MAX_TOTAL_SIZE {
        return Err(invalid(
            "backup archive is not a regular file or is too large",
        ));
    }
    let sessions_meta = fs::symlink_metadata(sessions_dir)?;
    if !sessions_meta.file_type().is_dir() {
        return Err(invalid("restore target must be a real sessions directory"));
    }
    let sessions_dir = sessions_dir.canonicalize()?;
    let mut archive = ZipArchive::new(File::open(archive_file)?)?;
    if archive.len() > MAX_FILES + 1 {
        return Err(invalid("backup contains too many files"));
    }
    let manifest_bytes = {
        let entry = archive
            .by_name(MANIFEST)
            .map_err(|_| invalid("backup manifest is missing"))?;
        if entry.size() > MAX_MANIFEST_SIZE
            || entry.is_dir()
            || !regular_file_entry(entry.unix_mode())
        {
            return Err(invalid("invalid backup manifest entry"));
        }
        let mut bytes = Vec::with_capacity(entry.size() as usize);
        entry.take(MAX_MANIFEST_SIZE + 1).read_to_end(&mut bytes)?;
        bytes
    };
    let manifest: BackupManifest = serde_json::from_slice(&manifest_bytes)?;
    if manifest.format != "sonafolio-notebook-backup"
        || manifest.schema_version != 1
        || manifest.files.is_empty()
        || manifest.files.len() > MAX_FILES
        || !manifest.files.contains_key("session.json")
    {
        return Err(invalid("unsupported or invalid backup manifest"));
    }
    let mut total = 0u64;
    let mut portable_names = BTreeSet::new();
    for (name, file) in &manifest.files {
        if !safe_path(name)
            || name.eq_ignore_ascii_case(MANIFEST)
            || is_excluded_path(Path::new(name))
            || !portable_names.insert(name.to_lowercase())
            || file.size > MAX_FILE_SIZE
            || file.sha256.len() != 64
            || !file.sha256.bytes().all(|b| b.is_ascii_hexdigit())
        {
            return Err(invalid("backup manifest contains an unsafe file"));
        }
        total = total
            .checked_add(file.size)
            .ok_or_else(|| invalid("backup size overflow"))?;
    }
    if total > MAX_TOTAL_SIZE || archive.len() != manifest.files.len() + 1 {
        return Err(invalid("backup exceeds limits or contains unlisted files"));
    }
    if manifest
        .files
        .get("session.json")
        .is_none_or(|file| file.size > 1024 * 1024)
    {
        return Err(invalid("backup session descriptor is too large"));
    }

    let stage = tempfile::Builder::new()
        .prefix(".sonafolio-restore-")
        .tempdir_in(&sessions_dir)?;
    for (name, expected) in &manifest.files {
        let mut entry = archive
            .by_name(name)
            .map_err(|_| invalid("backup file is missing"))?;
        if entry.is_dir() || entry.size() != expected.size || !regular_file_entry(entry.unix_mode())
        {
            return Err(invalid("backup contains an invalid file entry"));
        }
        let target = archive_path(stage.path(), name);
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent)?;
        }
        let mut output = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&target)?;
        let mut hasher = Sha256::new();
        let mut size = 0u64;
        let mut buffer = [0u8; 64 * 1024];
        loop {
            check_cancelled(cancel)?;
            let count = entry.read(&mut buffer)?;
            if count == 0 {
                break;
            }
            size += count as u64;
            if size > expected.size {
                return Err(invalid("backup file exceeds declared size"));
            }
            hasher.update(&buffer[..count]);
            output.write_all(&buffer[..count])?;
        }
        if size != expected.size || hex::encode(hasher.finalize()) != expected.sha256 {
            return Err(invalid("backup checksum verification failed"));
        }
        output.sync_all()?;
    }
    let book = crate::Notebook::open(stage.path())?;
    if !safe_id(&book.id) {
        return Err(invalid("backup has an invalid notebook identifier"));
    }
    let destination = sessions_dir.join(&book.id);
    if fs::symlink_metadata(&destination).is_ok() {
        return Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            "This library already contains this meeting. Choose another library folder to restore a separate copy.",
        ));
    }
    for version in &book.versions {
        if !safe_id(version) {
            return Err(invalid("backup has an invalid transcript version"));
        }
        // Older notebooks can seal derived voice embeddings. Only that deliberately
        // omitted entry may be removed; keep every other stored checksum and citation.
        crate::speaker_analysis::remove_embedding_manifest_entry(stage.path(), version)?;
        if let Some(report) = crate::verify_integrity(stage.path(), &book.id, version)?
            && (!report.changed.is_empty() || !report.missing.is_empty())
        {
            return Err(invalid(
                "a transcript version failed its original integrity seal",
            ));
        }
    }
    check_cancelled(cancel)?;
    crate::rename_noclobber(stage.path(), &destination)?;
    Ok(destination)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn archive_limit_and_cancellation_leave_no_published_output() {
        let temp = tempfile::tempdir().unwrap();
        let source = temp.path().join("source");
        fs::create_dir(&source).unwrap();
        fs::write(
            source.join("session.json"),
            br#"{"schemaVersion":4,"id":"meeting","endedAtUtc":"2026-12-01T10:00:00Z"}"#,
        )
        .unwrap();
        fs::write(source.join("transcript.jsonl"), b"").unwrap();
        let destination = temp.path().join("backup.zip");
        let cancel = AtomicBool::new(false);
        assert_eq!(
            export_backup_with_limit(&source, &destination, 64, &cancel)
                .unwrap_err()
                .kind(),
            io::ErrorKind::FileTooLarge
        );
        assert!(!destination.exists());

        export_backup(&source, &destination).unwrap();
        let sessions = temp.path().join("sessions");
        fs::create_dir(&sessions).unwrap();
        cancel.store(true, Ordering::Release);
        assert_eq!(
            restore_backup_cancellable(&destination, &sessions, &cancel)
                .unwrap_err()
                .kind(),
            io::ErrorKind::Interrupted
        );
        assert!(fs::read_dir(sessions).unwrap().next().is_none());
    }

    #[test]
    fn full_backup_round_trips_private_notebook_data_as_a_fresh_copy() {
        let temp = tempfile::tempdir().unwrap();
        let source = temp.path().join("source/meeting");
        fs::create_dir_all(source.join("versions/v2")).unwrap();
        fs::create_dir_all(source.join("notebook")).unwrap();
        fs::write(source.join("session.json"), br#"{"schemaVersion":4,"id":"meeting","endedAtUtc":"2026-12-01T10:00:00Z","retainedAudioSources":["Local"],"activeVersion":"v2","versions":[{"id":"v2"}]}"#).unwrap();
        fs::write(source.join("meta.json"), br#"{"title":"Private meeting","notes":"keep these notes","participants":[{"id":"p1","name":"User named speaker","side":"Local"}]}"#).unwrap();
        fs::write(source.join("notebook/notebook.json"), br#"{"schemaVersion":1,"notes":"private meeting notes","entries":[],"slides":[],"drafts":[]}"#).unwrap();
        fs::write(
            source.join("versions/v2/transcript.jsonl"),
            "{\"seq\":1,\"kind\":\"segment\",\"source\":\"Local\",\"startMs\":10,\"endMs\":20,\"text\":\"transcript with edits\"}\n",
        )
        .unwrap();
        fs::write(source.join("versions/v2/edits.json"), "{\"edits\":[1]}\n").unwrap();
        fs::write(source.join("local.flac"), b"retained audio").unwrap();
        fs::write(source.join("source.mp4"), b"original recording").unwrap();
        fs::write(
            source.join("versions/v2/embeddings.json"),
            b"private voiceprint",
        )
        .unwrap();
        fs::write(source.join(".sonafolio-shared-abc.json"), b"sync ancestry").unwrap();
        let (size, hash) =
            digest_file(&source.join("session.json"), &AtomicBool::new(false)).unwrap();
        fs::write(source.join("versions/v2/manifest.json"), serde_json::to_vec(&serde_json::json!({
            "schemaVersion": 1, "sessionId": "meeting", "versionId": "v2", "files":[
                {"name":"session.json","sizeBytes":size,"sha256":hash},
                {"name":"versions/v2/embeddings.json","sizeBytes":18,"sha256":"old embedding checksum"}
            ]
        })).unwrap()).unwrap();
        let archive = temp.path().join("private-backup.zip");
        export_backup(&source, &archive).unwrap();
        let repeated = temp.path().join("same-private-backup.zip");
        export_backup(&source, &repeated).unwrap();
        assert_eq!(
            digest_file(&archive, &AtomicBool::new(false)).unwrap(),
            digest_file(&repeated, &AtomicBool::new(false)).unwrap()
        );
        let sessions = temp.path().join("restored/sessions");
        fs::create_dir_all(&sessions).unwrap();
        let restored = restore_backup(&archive, &sessions).unwrap();
        assert_eq!(restored.file_name(), Some(std::ffi::OsStr::new("meeting")));
        let session: serde_json::Value =
            serde_json::from_slice(&fs::read(restored.join("session.json")).unwrap()).unwrap();
        assert_eq!(
            session["id"],
            restored.file_name().unwrap().to_str().unwrap()
        );
        for path in [
            "meta.json",
            "notebook/notebook.json",
            "versions/v2/transcript.jsonl",
            "versions/v2/edits.json",
            "local.flac",
            "source.mp4",
        ] {
            assert_eq!(
                fs::read(source.join(path)).unwrap(),
                fs::read(restored.join(path)).unwrap(),
                "{path}"
            );
        }
        assert!(!restored.join("versions/v2/embeddings.json").exists());
        assert!(!restored.join(".sonafolio-shared-abc.json").exists());
        let opened = crate::Notebook::open(&restored).unwrap();
        assert_eq!(opened.title, "Private meeting");
        assert_eq!(opened.notes, "private meeting notes");
        assert_eq!(
            fs::read(source.join("session.json")).unwrap(),
            fs::read(restored.join("session.json")).unwrap()
        );
        assert_eq!(
            restore_backup(&archive, &sessions).unwrap_err().kind(),
            io::ErrorKind::AlreadyExists
        );
        let report = crate::verify_integrity(&restored, "meeting", "v2")
            .unwrap()
            .unwrap();
        assert_eq!(report.checked, 1);
        assert!(report.missing.is_empty() && report.changed.is_empty());

        let session_path = source.join("session.json");
        let mut descriptor = fs::read(&session_path).unwrap();
        descriptor.push(b'\n');
        fs::write(session_path, descriptor).unwrap();
        let damaged = temp.path().join("damaged.zip");
        let error = export_backup(&source, &damaged).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
        assert!(error.to_string().contains("failed its integrity check"));
        assert!(!damaged.exists());
    }

    #[test]
    fn restore_rejects_machine_local_data_even_with_a_valid_checksum() {
        let temp = tempfile::tempdir().unwrap();
        let sessions = temp.path().join("sessions");
        fs::create_dir(&sessions).unwrap();
        for (index, name) in [
            "versions/v2/Embeddings.json",
            ".Sonafolio-Shared-parent/data",
            ".sonafolio-session.lock",
            "BACKUP-MANIFEST.JSON",
        ]
        .iter()
        .enumerate()
        {
            let path = temp.path().join(format!("case-{index}.zip"));
            let mut writer = ZipWriter::new(File::create(&path).unwrap());
            let mut files = BTreeMap::new();
            for (file, bytes) in [
                (
                    "session.json",
                    &br#"{"schemaVersion":4,"id":"m","endedAtUtc":"2026-12-01T10:00:00Z"}"#[..],
                ),
                (*name, b"private".as_slice()),
            ] {
                writer
                    .start_file(file, SimpleFileOptions::default())
                    .unwrap();
                writer.write_all(bytes).unwrap();
                files.insert(
                    file.to_owned(),
                    FileRecord {
                        size: bytes.len() as u64,
                        sha256: hex::encode(Sha256::digest(bytes)),
                    },
                );
            }
            writer
                .start_file(MANIFEST, SimpleFileOptions::default())
                .unwrap();
            serde_json::to_writer(
                &mut writer,
                &BackupManifest {
                    format: "sonafolio-notebook-backup".into(),
                    schema_version: 1,
                    files,
                },
            )
            .unwrap();
            writer.finish().unwrap();
            assert_eq!(
                restore_backup(&path, &sessions).unwrap_err().kind(),
                io::ErrorKind::InvalidData
            );
            assert_eq!(fs::read_dir(&sessions).unwrap().count(), 0);
        }
    }

    #[test]
    fn rejects_bad_checksum_and_symlink_source_without_leaving_partial_restore() {
        let temp = tempfile::tempdir().unwrap();
        let source = temp.path().join("source");
        fs::create_dir_all(&source).unwrap();
        fs::write(
            source.join("session.json"),
            br#"{"id":"x","endedAtUtc":"2026-12-01T10:00:00Z"}"#,
        )
        .unwrap();
        let archive_path = temp.path().join("bad.zip");
        let mut zip = ZipWriter::new(File::create(&archive_path).unwrap());
        let options = SimpleFileOptions::default();
        zip.start_file("session.json", options).unwrap();
        zip.write_all(br#"{"id":"x","endedAtUtc":"2026-12-01T10:00:00Z"}"#)
            .unwrap();
        zip.start_file(MANIFEST, options).unwrap();
        serde_json::to_writer(
            &mut zip,
            &BackupManifest {
                format: "sonafolio-notebook-backup".into(),
                schema_version: 1,
                files: BTreeMap::from([(
                    "session.json".into(),
                    FileRecord {
                        size: 52,
                        sha256: "0".repeat(64),
                    },
                )]),
            },
        )
        .unwrap();
        zip.finish().unwrap();
        let sessions = temp.path().join("sessions");
        fs::create_dir(&sessions).unwrap();
        assert!(restore_backup(&archive_path, &sessions).is_err());
        assert_eq!(fs::read_dir(&sessions).unwrap().count(), 0);
        #[cfg(unix)]
        {
            use std::os::unix::fs::symlink;
            symlink(temp.path().join("outside"), source.join("linked")).unwrap();
            assert!(export_backup(&source, &temp.path().join("symlink.zip")).is_err());
        }
    }
}
