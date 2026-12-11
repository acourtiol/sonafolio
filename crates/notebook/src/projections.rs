use crate::{ExportFormat, Notebook, invalid, lock_session};
use std::{
    fs, io,
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
};

pub(crate) fn version_content_dir(version: &str) -> PathBuf {
    if version == "v1" {
        PathBuf::new()
    } else {
        Path::new("versions").join(version)
    }
}

pub(crate) fn read_if_present(path: &Path) -> io::Result<Option<Vec<u8>>> {
    match fs::read(path) {
        Ok(data) => Ok(Some(data)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

pub(crate) struct StagedProjection {
    version: String,
    relative_path: PathBuf,
    previous: Option<Vec<u8>>,
    temporary: tempfile::NamedTempFile,
}

/// Summary of a library-wide projection refresh. Per-session failures are counted so one
/// damaged notebook cannot prevent refreshes of later sessions.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ProjectionRefreshReport {
    pub total: usize,
    pub completed: usize,
    pub refreshed: usize,
    pub failed: usize,
    pub cancelled: bool,
}

/// Rebuild cached Markdown and plain-text projections for completed notebooks in one local
/// library. Source transcript JSONL and saved edits are read only; `Notebook::open_version`
/// applies the current global and collection vocabulary before writing the caches.
///
/// Each notebook is handled under its existing session lock, and failures are isolated to that
/// notebook. Cancellation is observed between notebooks so a session's versions are refreshed
/// together. `progress` receives (completed, total), including an initial (0, total) update.
pub fn refresh_all_projections(
    root: &Path,
    cancelled: &AtomicBool,
    mut progress: impl FnMut(usize, usize),
) -> io::Result<ProjectionRefreshReport> {
    let root = root.canonicalize()?;
    let mut listings = Notebook::discover(&root)?;
    let sessions_root = match root.join("sessions").canonicalize() {
        Ok(path) => path,
        Err(error) if error.kind() == io::ErrorKind::NotFound && listings.is_empty() => {
            progress(0, 0);
            return Ok(ProjectionRefreshReport::default());
        }
        Err(error) => return Err(error),
    };
    listings.retain(|listing| {
        listing
            .path
            .canonicalize()
            .is_ok_and(|path| path.parent() == Some(sessions_root.as_path()))
    });
    let total = listings.len();
    let mut report = ProjectionRefreshReport {
        total,
        ..ProjectionRefreshReport::default()
    };
    progress(0, total);

    for listing in listings {
        if cancelled.load(Ordering::Relaxed) {
            report.cancelled = true;
            break;
        }
        let session = match listing.path.canonicalize() {
            Ok(path) if path.parent() == Some(sessions_root.as_path()) => path,
            _ => {
                report.failed += 1;
                report.completed += 1;
                progress(report.completed, total);
                continue;
            }
        };
        if !session.join("session.json").is_file() {
            // The folder may have been removed since discovery. Do not recreate it or leave a
            // lock file in its place.
            report.completed += 1;
            progress(report.completed, total);
            continue;
        }

        let result = refresh_session_projections(&session);
        match result {
            Ok(true) => report.refreshed += 1,
            // A concurrent deletion between discovery and the lock/open is not a failed
            // maintenance run and must not recreate a removed session.
            Ok(false) => {}
            Err(_) => report.failed += 1,
        }
        report.completed += 1;
        progress(report.completed, total);
    }
    if report.completed < total && cancelled.load(Ordering::Relaxed) {
        report.cancelled = true;
    }
    Ok(report)
}

fn refresh_session_projections(session: &Path) -> io::Result<bool> {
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
    let book = Notebook::open(session)?;
    let versions = book.versions.clone();
    crate::recover_seal_updates(session)?;
    crate::integrity::repair_preview_seals(session, &versions)?;
    for version in &versions {
        let projected = Notebook::open_version(session, version)?;
        let staged = stage_transcript_projections(session, version, &projected)?;
        for projection in staged {
            projection.publish(session)?;
        }
    }
    Ok(true)
}

impl StagedProjection {
    pub fn publish(self, session: &Path) -> io::Result<()> {
        let path = session.join(&self.relative_path);
        if read_if_present(&path)? != self.previous {
            return Err(io::Error::new(
                io::ErrorKind::WouldBlock,
                "A transcript projection changed while saving.",
            ));
        }
        let proposed = fs::read(self.temporary.path())?;
        let update = crate::SealUpdate::new(
            std::slice::from_ref(&self.version),
            &self.relative_path,
            self.previous.as_deref(),
            &proposed,
        );
        crate::prepare_seal_updates(session, &[update])?;
        if let Err(error) = self.temporary.persist(path) {
            let _ = crate::recover_seal_updates(session);
            return Err(error.error);
        }
        crate::recover_seal_updates(session)
    }
}

/// Stage the cached text projections in the folder of the transcript being edited.
pub(crate) fn stage_transcript_projections(
    session: &Path,
    version: &str,
    book: &Notebook,
) -> io::Result<Vec<StagedProjection>> {
    let relative = version_content_dir(version);
    let folder = session.join(&relative);
    if !folder.canonicalize()?.starts_with(session.canonicalize()?) {
        return Err(invalid(
            "Transcript version folder points outside this notebook.",
        ));
    }
    [
        ("transcript.txt", ExportFormat::Text),
        ("transcript.md", ExportFormat::Markdown),
    ]
    .into_iter()
    .map(|(name, format)| {
        let relative_path = relative.join(name);
        let previous = read_if_present(&session.join(&relative_path))?;
        let mut temporary = tempfile::NamedTempFile::new_in(&folder)?;
        book.write_transcript(&mut temporary, format)?;
        temporary.as_file().sync_all()?;
        Ok(StagedProjection {
            version: version.to_owned(),
            relative_path,
            previous,
            temporary,
        })
    })
    .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use sha2::{Digest, Sha256};

    fn finished_session(root: &Path, id: &str, with_review: bool) -> PathBuf {
        let session = root.join("sessions").join(id);
        fs::create_dir_all(&session).unwrap();
        let versions = if with_review {
            fs::create_dir_all(session.join("versions/v2-review")).unwrap();
            fs::write(
                session.join("versions/v2-review/transcript.jsonl"),
                r#"{"seq":1,"kind":"segment","source":"Local","startMs":0,"endMs":900,"text":"Borealis reviewed"}"#,
            )
            .unwrap();
            fs::write(
                session.join("versions/v2-review/edits.json"),
                r#"{"schemaVersion":2,"corrections":{"1":{"text":"Human-reviewed wording"}}}"#,
            )
            .unwrap();
            r#", "versions":[{"id":"v2-review","language":"en"}]"#
        } else {
            ""
        };
        fs::write(
            session.join("session.json"),
            format!(
                r#"{{"schemaVersion":4,"id":"{id}","startedAtUtc":"2026-12-01T10:00:00Z","endedAtUtc":"2026-12-01T11:00:00Z","activeVersion":"v1"{versions}}}"#
            ),
        )
        .unwrap();
        fs::write(
            session.join("meta.json"),
            r#"{"schemaVersion":2,"title":"Review","matterIds":["case"]}"#,
        )
        .unwrap();
        fs::write(
            session.join("transcript.jsonl"),
            r#"{"seq":1,"kind":"segment","source":"Local","startMs":0,"endMs":900,"text":"Borealis original"}"#,
        )
        .unwrap();
        fs::write(session.join("transcript.txt"), "stale text\n").unwrap();
        fs::write(session.join("transcript.md"), "stale markdown\n").unwrap();
        write_seal(&session, id, "v1");
        if with_review {
            let version_dir = session.join("versions/v2-review");
            fs::write(version_dir.join("transcript.txt"), "stale text\n").unwrap();
            fs::write(version_dir.join("transcript.md"), "stale markdown\n").unwrap();
            write_seal(&version_dir, id, "v2-review");
        }
        session
    }

    fn write_seal(directory: &Path, session_id: &str, version: &str) {
        let files = ["transcript.txt", "transcript.md"]
            .into_iter()
            .map(|name| {
                let bytes = fs::read(directory.join(name)).unwrap();
                let relative = version_content_dir(version).join(name);
                let name = relative.to_str().unwrap().replace('\\', "/");
                serde_json::json!({
                    "name": name,
                    "sha256": hex::encode(Sha256::digest(&bytes)),
                    "sizeBytes": bytes.len(),
                })
            })
            .collect::<Vec<_>>();
        fs::write(
            directory.join("manifest.json"),
            serde_json::to_vec(&serde_json::json!({
                "schemaVersion": 1,
                "sessionId": session_id,
                "versionId": version,
                "files": files,
            }))
            .unwrap(),
        )
        .unwrap();
    }

    #[test]
    fn new_projections_do_not_cross_version_seals() {
        let root = tempfile::tempdir().unwrap();
        let session = finished_session(root.path(), "meeting", true);
        fs::remove_file(session.join("transcript.txt")).unwrap();
        fs::remove_file(session.join("transcript.md")).unwrap();
        fs::remove_file(session.join("manifest.json")).unwrap();
        let report =
            refresh_all_projections(root.path(), &AtomicBool::new(false), |_, _| {}).unwrap();
        assert_eq!(report.refreshed, 1);
        let book = Notebook::open_version(&session, "v1").unwrap();
        crate::change_transcript_text(
            &session,
            "v1",
            &book.transcript[0],
            Some("Human correction"),
        )
        .unwrap();
        let check = crate::verify_integrity(&session, "meeting", "v2-review")
            .unwrap()
            .unwrap();
        assert!(check.changed.is_empty());
        assert!(check.missing.is_empty());
        crate::backup::export_backup(&session, &root.path().join("meeting.zip")).unwrap();
    }

    #[test]
    fn refresh_repairs_only_foreign_projection_entries_in_preview_seals() {
        let root = tempfile::tempdir().unwrap();
        let session = finished_session(root.path(), "meeting", true);
        let v2 = session.join("versions/v2-review/manifest.json");
        let mut seal: serde_json::Value = crate::read_json(&v2).unwrap();
        let foreign = fs::read(session.join("transcript.txt")).unwrap();
        seal["files"]
            .as_array_mut()
            .unwrap()
            .push(serde_json::json!({
                "name": "transcript.txt",
                "sizeBytes": foreign.len(),
                "sha256": hex::encode(Sha256::digest(&foreign)),
            }));
        fs::write(&v2, serde_json::to_vec(&seal).unwrap()).unwrap();
        fs::remove_file(session.join("manifest.json")).unwrap();
        let book = Notebook::open_version(&session, "v1").unwrap();
        crate::change_transcript_text(
            &session,
            "v1",
            &book.transcript[0],
            Some("Human correction"),
        )
        .unwrap();
        assert_eq!(
            crate::verify_integrity(&session, "meeting", "v2-review")
                .unwrap()
                .unwrap()
                .changed,
            ["transcript.txt"]
        );
        let report =
            refresh_all_projections(root.path(), &AtomicBool::new(false), |_, _| {}).unwrap();
        assert_eq!(report.refreshed, 1);
        assert!(
            crate::verify_integrity(&session, "meeting", "v2-review")
                .unwrap()
                .unwrap()
                .changed
                .is_empty()
        );
    }

    #[test]
    fn refresh_uses_current_vocabulary_for_every_version_without_editing_sources() {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path();
        fs::create_dir_all(root.join("sessions")).unwrap();
        fs::create_dir_all(root.join("matters/case")).unwrap();
        fs::write(
            root.join("matters/case/matter.json"),
            r#"{"schemaVersion":2,"id":"case","name":"Case","vocabulary":{"corrections":{"Borealis":"Boréalys"}}}"#,
        )
        .unwrap();
        let session = finished_session(root, "meeting", true);
        let source_v1 = fs::read(session.join("transcript.jsonl")).unwrap();
        let source_v2 = fs::read(session.join("versions/v2-review/transcript.jsonl")).unwrap();
        let edits_v2 = fs::read(session.join("versions/v2-review/edits.json")).unwrap();
        let mut updates = Vec::new();

        let report = refresh_all_projections(root, &AtomicBool::new(false), |done, total| {
            updates.push((done, total));
        })
        .unwrap();

        assert_eq!(report.total, 1);
        assert_eq!(report.completed, 1);
        assert_eq!(report.refreshed, 1);
        assert_eq!(report.failed, 0);
        assert_eq!(updates, [(0, 1), (1, 1)]);
        assert_eq!(
            fs::read(session.join("transcript.jsonl")).unwrap(),
            source_v1
        );
        assert_eq!(
            fs::read(session.join("versions/v2-review/transcript.jsonl")).unwrap(),
            source_v2
        );
        assert_eq!(
            fs::read(session.join("versions/v2-review/edits.json")).unwrap(),
            edits_v2
        );
        for projection in [
            session.join("transcript.txt"),
            session.join("transcript.md"),
        ] {
            assert!(fs::read_to_string(projection).unwrap().contains("Boréalys"));
        }
        for projection in [
            session.join("versions/v2-review/transcript.txt"),
            session.join("versions/v2-review/transcript.md"),
        ] {
            assert!(
                fs::read_to_string(projection)
                    .unwrap()
                    .contains("Human-reviewed wording")
            );
        }
        assert!(
            crate::verify_integrity(&session, "meeting", "v1")
                .unwrap()
                .unwrap()
                .changed
                .is_empty()
        );
        assert!(
            crate::verify_integrity(&session, "meeting", "v2-review")
                .unwrap()
                .unwrap()
                .changed
                .is_empty()
        );
    }

    #[test]
    fn legacy_projection_entries_do_not_invalidate_another_version() {
        let directory = tempfile::tempdir().unwrap();
        let session = finished_session(directory.path(), "meeting", true);
        let manifest_path = session.join("versions/v2-review/manifest.json");
        let primary: serde_json::Value = crate::read_json(&session.join("manifest.json")).unwrap();
        let mut reviewed: serde_json::Value = crate::read_json(&manifest_path).unwrap();
        reviewed["files"]
            .as_array_mut()
            .unwrap()
            .push(primary["files"][0].clone());
        fs::write(&manifest_path, serde_json::to_vec(&reviewed).unwrap()).unwrap();
        assert!(refresh_session_projections(&session).unwrap());
        let reviewed = crate::verify_integrity(&session, "meeting", "v2-review")
            .unwrap()
            .unwrap();
        assert!(reviewed.changed.is_empty());
        let backup = directory.path().join("backup.zip");
        crate::backup::export_backup(&session, &backup).unwrap();
        fs::write(session.join("transcript.txt"), "altered").unwrap();
        assert!(
            crate::backup::export_backup(&session, &directory.path().join("altered.zip")).is_err()
        );
    }

    #[test]
    fn refresh_counts_bad_session_and_continues_to_later_notebooks() {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path();
        fs::create_dir_all(root.join("sessions")).unwrap();
        finished_session(root, "good", false);
        let bad = finished_session(root, "bad", false);
        fs::write(bad.join("transcript.jsonl"), b"not jsonl\n").unwrap();

        let report = refresh_all_projections(root, &AtomicBool::new(false), |_, _| {}).unwrap();

        assert_eq!(report.total, 2);
        assert_eq!(report.completed, 2);
        assert_eq!(report.refreshed, 1);
        assert_eq!(report.failed, 1);
        assert!(
            fs::read_to_string(root.join("sessions/good/transcript.md"))
                .unwrap()
                .contains("Borealis original")
        );
        assert_eq!(
            fs::read_to_string(bad.join("transcript.md")).unwrap(),
            "stale markdown\n"
        );
    }

    #[test]
    fn refresh_cancellation_stops_before_touching_a_session() {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path();
        fs::create_dir_all(root.join("sessions")).unwrap();
        let session = finished_session(root, "meeting", false);
        let cancelled = AtomicBool::new(true);

        let report = refresh_all_projections(root, &cancelled, |_, _| {}).unwrap();

        assert_eq!(report.total, 1);
        assert_eq!(report.completed, 0);
        assert_eq!(report.refreshed, 0);
        assert!(report.cancelled);
        assert_eq!(
            fs::read_to_string(session.join("transcript.md")).unwrap(),
            "stale markdown\n"
        );
    }
}
