use crate::{Notebook, invalid, lock_session, matters};
use std::{
    fs, io,
    path::{Path, PathBuf},
};

/// Verify that the confirmed notebook is still a completed local session before
/// handing the directory to the platform's recoverable Trash operation.
pub fn trash_session(
    root: &Path,
    session: &Path,
    expected_id: &str,
    move_to_trash: impl FnOnce(&Path) -> io::Result<()>,
) -> io::Result<Option<String>> {
    let root = root.canonicalize()?;
    let sessions = owned_directory(&root, &root.join("sessions"))?;
    let session = owned_directory(&sessions, session)?;
    let guard = lock_session(&session)?;
    let current = Notebook::open_transcript(&session)?;
    if current.id != expected_id {
        return Err(invalid(
            "The recording changed. Open it again before moving it to Trash.",
        ));
    }
    owned_directory(&sessions, &session)?;
    move_to_trash(&session)?;
    drop(guard);
    let warning = matters::refresh_session_counts(&root, &current.matter_ids)
        .err()
        .map(|error| error.to_string());
    Ok(warning)
}

pub(crate) fn owned_directory(parent: &Path, path: &Path) -> io::Result<PathBuf> {
    let metadata = fs::symlink_metadata(path)?;
    if !metadata.file_type().is_dir() {
        return Err(invalid("Choose an existing directory in this library."));
    }
    let path = path.canonicalize()?;
    if path.parent() != Some(parent) {
        return Err(invalid("Choose an existing directory in this library."));
    }
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn move_is_confined_to_confirmed_completed_recording() {
        let root = tempfile::tempdir().unwrap();
        let library = root.path().join("library");
        let target = library.join("sessions/call");
        let outside = root.path().join("outside");
        for path in [&target, &outside] {
            fs::create_dir_all(path).unwrap();
            fs::write(
                path.join("session.json"),
                br#"{"schemaVersion":4,"id":"call","endedAtUtc":"2026-12-01T10:00:00Z"}"#,
            )
            .unwrap();
            fs::write(path.join("transcript.jsonl"), b"").unwrap();
        }
        let prohibited = |_: &Path| panic!("unconfirmed or outside directory reached the mover");
        assert!(trash_session(&library, &outside, "call", prohibited).is_err());
        assert!(trash_session(&library, &target, "changed", prohibited).is_err());
        let cancelled = trash_session(&library, &target, "call", |_| {
            Err(io::Error::new(io::ErrorKind::Interrupted, "cancelled"))
        });
        assert_eq!(cancelled.unwrap_err().kind(), io::ErrorKind::Interrupted);
        assert!(target.is_dir());
        let trashed = root.path().join("mock-trash");
        trash_session(&library, &target, "call", |source| {
            fs::rename(source, &trashed)
        })
        .unwrap();
        assert!(trashed.join("session.json").exists());
        assert!(!trashed.join(".localscribe-session.lock").exists());
    }
}
