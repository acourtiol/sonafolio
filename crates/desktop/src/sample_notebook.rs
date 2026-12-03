use super::{OpenedFolder, Reader, recording};
use crate::appearance::language;
use chrono::{SecondsFormat, Utc};
use gpui::{AppContext, Context};
use localscribe_notebook::Notebook;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, OpenOptions},
    io::{self, Write},
    path::{Path, PathBuf},
};
use tempfile::Builder;
use uuid::Uuid;

pub(super) const SAMPLE_ID: &str = "LocalScribe-bilingual-sample";
const DURATION_MS: u64 = 9_634;
const PILOT_IMAGE: &[u8] = include_bytes!("../../../assets/sample/pilot.jpg");
const PILOT_AUDIO: &[u8] = include_bytes!("../../../assets/sample/pilot.flac");

impl Reader {
    /// Open the bundled bilingual sample, creating it only when the user explicitly asks.
    pub(super) fn open_sample_notebook(&mut self, cx: &mut Context<Self>) {
        if self.loading
            || self.onboarding.is_some()
            || self.editing_notebook()
            || self.recording.busy_with_audio()
        {
            return;
        }
        let root = self
            .recording
            .library
            .clone()
            .or_else(|| self.local_recordings_path())
            .or_else(|| recording::fallback_library(None));
        let Some(root) = root else {
            self.status = language(cx)
                .pick(
                    "Choose a local recordings folder before opening the sample.",
                    "Choisissez un dossier d’enregistrements local avant d’ouvrir l’exemple.",
                )
                .into();
            cx.notify();
            return;
        };
        let locale = language(cx);
        self.loading = true;
        self.status = locale
            .pick(
                "Preparing the sample notebook…",
                "Préparation du carnet exemple…",
            )
            .into();
        cx.notify();
        cx.spawn(async move |reader, cx| {
            let result = cx
                .background_spawn(async move { open_or_create(&root) })
                .await;
            _ = reader.update(cx, |reader, cx| {
                reader.loading = false;
                match result {
                    Ok((path, notebook)) => {
                        reader.show(Ok(OpenedFolder::Notebook(path, Box::new(notebook))), cx);
                        reader.status = locale.pick(
                            "Sample notebook opened. Its notes and edits are preserved when you reopen it.",
                            "Carnet exemple ouvert. Ses notes et modifications sont conservées à la prochaine ouverture.",
                        ).into();
                    }
                    Err(error) => {
                        reader.status = locale.pick(
                            format!("Could not open the sample notebook. {error}"),
                            format!("Impossible d’ouvrir le carnet exemple. {error}"),
                        );
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }
}

fn open_or_create(root: &Path) -> io::Result<(PathBuf, Notebook)> {
    let root = prepare_local_root(root)?;
    let sessions = root.join("sessions");
    match fs::symlink_metadata(&sessions) {
        Ok(metadata) if metadata.file_type().is_dir() => {}
        Ok(_) => {
            return Err(invalid(
                "The recordings sessions path is not a real directory.",
            ));
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => match fs::create_dir(&sessions) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                let metadata = fs::symlink_metadata(&sessions)?;
                if !metadata.file_type().is_dir() {
                    return Err(invalid(
                        "The recordings sessions path is not a real directory.",
                    ));
                }
            }
            Err(error) => return Err(error),
        },
        Err(error) => return Err(error),
    }
    let destination = sessions.join(SAMPLE_ID);
    if entry_exists(&destination)? {
        return open_existing(&destination);
    }

    let staging = Builder::new()
        .prefix(".localscribe-sample-")
        .tempdir_in(&root)?;
    let staged_session = staging.path().join(SAMPLE_ID);
    write_sample(&staged_session)?;
    match rename_directory_noclobber(&staged_session, &destination) {
        Ok(()) => open_existing(&destination),
        Err(error)
            if error.kind() == io::ErrorKind::AlreadyExists || entry_exists(&destination)? =>
        {
            // A concurrent click may have completed the same sample while this one staged.
            // Only reuse a fully readable notebook with our exact stable ID.
            open_existing(&destination)
        }
        Err(error) => Err(error),
    }
}

fn prepare_local_root(root: &Path) -> io::Result<PathBuf> {
    fs::create_dir_all(root)?;
    let metadata = fs::symlink_metadata(root)?;
    if !metadata.file_type().is_dir() {
        return Err(invalid(
            "The sample destination must be a local recordings directory.",
        ));
    }
    let root = root.canonicalize()?;
    if entry_exists(&root.join("library-id"))? || entry_exists(&root.join("session.json"))? {
        return Err(invalid(
            "The sample can only be saved in a local recordings library.",
        ));
    }
    Ok(root)
}

fn open_existing(path: &Path) -> io::Result<(PathBuf, Notebook)> {
    let metadata = fs::symlink_metadata(path)?;
    if !metadata.file_type().is_dir()
        || fs::symlink_metadata(path.join("session.json"))?
            .file_type()
            .is_symlink()
    {
        return Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            "A different or incomplete item already uses the sample notebook name; it was left untouched.",
        ));
    }
    reject_links(path)?;
    let notebook = Notebook::open(path)?;
    if notebook.id != SAMPLE_ID {
        return Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            "A different notebook already uses the sample notebook name; it was left untouched.",
        ));
    }
    Ok((path.to_owned(), notebook))
}

fn reject_links(root: &Path) -> io::Result<()> {
    for entry in fs::read_dir(root)? {
        let entry = entry?;
        let path = entry.path();
        let metadata = fs::symlink_metadata(&path)?;
        if metadata.file_type().is_symlink() {
            return Err(invalid(
                "The existing sample contains a linked file and was left untouched.",
            ));
        }
        if metadata.is_dir() {
            reject_links(&path)?;
        }
    }
    Ok(())
}

fn write_sample(path: &Path) -> io::Result<()> {
    fs::create_dir(path)?;
    fs::create_dir(path.join("notebook"))?;
    fs::create_dir(path.join("notebook/slides"))?;

    let now = Utc::now();
    let started = now - chrono::Duration::milliseconds(DURATION_MS as i64);
    let started_text = started.to_rfc3339_opts(SecondsFormat::Millis, true);
    let ended_text = now.to_rfc3339_opts(SecondsFormat::Millis, true);
    let session = json!({
        "schemaVersion": 4,
        "id": SAMPLE_ID,
        "app": "Manual",
        "origin": "sample",
        "startedAtUtc": started_text.clone(),
        "endedAtUtc": ended_text.clone(),
        "utcOffsetMinutes": 0,
        "durationMs": DURATION_MS,
        "sources": ["Remote"],
        "retainedAudioSources": ["Remote"],
        "activeVersion": "v1",
        "versions": [],
        "language": "mixed",
        "backend": "Synthetic example",
        "segmentCount": 2,
        "recovered": false,
        "diarised": false
    });
    let metadata = json!({
        "schemaVersion": 2,
        "title": "Sample meeting · Pilot schedule",
        "description": "A bilingual example notebook.",
        "participants": [],
        "matterIds": [],
        "archived": false,
        "edited": false
    });
    let slide_id = Uuid::new_v4();
    let slide_filename = format!("{}.jpg", slide_id.simple());
    let slide_hash = sha256(PILOT_IMAGE);
    let annotations = json!({
        "schemaVersion": 1,
        "notes": "Pilot review\nConfirm who will present the results on Friday.",
        "entries": [{
            "id": Uuid::new_v4().to_string(),
            "elapsedMs": 0,
            "kind": "Decision",
            "text": "Test the new design on Friday."
        }, {
            "id": Uuid::new_v4().to_string(),
            "elapsedMs": 4434,
            "kind": "Action",
            "text": "Prepare the prototype Thursday"
        }],
        "slides": [{
            "id": slide_id.to_string(),
            "elapsedMs": 0,
            "provider": "Example presentation",
            "pinned": false,
            "fileName": slide_filename.clone(),
            "sha256": slide_hash,
            "ocrText": "Pilot schedule\nThursday · Prepare the prototype\nFriday · Present test results"
        }],
        "drafts": []
    });

    write_new_json(&path.join("session.json"), &session)?;
    write_new_json(&path.join("meta.json"), &metadata)?;
    let transcript = concat!(
        "{\"seq\":0,\"kind\":\"Segment\",\"source\":\"Remote\",\"startMs\":0,\"endMs\":3834,\"text\":\"For the pilot, we agreed to test the new design on Friday.\",\"lang\":\"en\",\"speakerLabel\":\"Remote\"}\n",
        "{\"seq\":1,\"kind\":\"Segment\",\"source\":\"Remote\",\"startMs\":4434,\"endMs\":9034,\"text\":\"Je prépare le prototype jeudi. Alex présentera les résultats vendredi.\",\"lang\":\"fr\",\"speakerLabel\":\"Remote\"}\n"
    );
    write_new(
        path.join("transcript.jsonl").as_path(),
        transcript.as_bytes(),
    )?;
    write_new_json(&path.join("notebook/notebook.json"), &annotations)?;
    write_new(path.join("remote.flac").as_path(), PILOT_AUDIO)?;
    write_new(
        path.join("notebook/slides").join(slide_filename).as_path(),
        PILOT_IMAGE,
    )?;

    let slide_relative = format!("notebook/slides/{}.jpg", slide_id.simple());
    let sealed_names = [
        "session.json",
        "meta.json",
        "transcript.jsonl",
        "remote.flac",
        "notebook/notebook.json",
    ]
    .into_iter()
    .map(str::to_owned)
    .chain(std::iter::once(slide_relative))
    .collect::<Vec<_>>();
    let sealed = sealed_names
        .iter()
        .map(|name| seal_entry(path, name))
        .collect::<io::Result<Vec<_>>>()?;
    write_new_json(
        &path.join("manifest.json"),
        &json!({
            "schemaVersion": 1,
            "sessionId": SAMPLE_ID,
            "versionId": "v1",
            "writtenAtUtc": ended_text,
            "files": sealed
        }),
    )?;
    Ok(())
}

fn seal_entry(root: &Path, name: &str) -> io::Result<Value> {
    let path = root.join(name);
    let bytes = fs::read(&path)?;
    Ok(json!({"name": name, "sha256": sha256(&bytes), "sizeBytes": bytes.len()}))
}

fn sha256(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

fn write_new_json(path: &Path, value: &Value) -> io::Result<()> {
    let bytes = serde_json::to_vec_pretty(value).map_err(io::Error::other)?;
    write_new(path, &bytes)
}

fn write_new(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let mut file = OpenOptions::new().write(true).create_new(true).open(path)?;
    file.write_all(bytes)?;
    file.sync_all()
}

fn entry_exists(path: &Path) -> io::Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error),
    }
}

fn invalid(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message)
}

fn rename_directory_noclobber(source: &Path, destination: &Path) -> io::Result<()> {
    #[cfg(target_os = "linux")]
    {
        use std::{
            ffi::CString,
            os::raw::{c_char, c_int, c_uint},
            os::unix::ffi::OsStrExt,
        };
        unsafe extern "C" {
            fn renameat2(
                old_dir: c_int,
                old: *const c_char,
                new_dir: c_int,
                new: *const c_char,
                flags: c_uint,
            ) -> c_int;
        }
        let source = CString::new(source.as_os_str().as_bytes())
            .map_err(|_| invalid("Invalid staging path."))?;
        let destination = CString::new(destination.as_os_str().as_bytes())
            .map_err(|_| invalid("Invalid sample path."))?;
        // SAFETY: both paths are valid, NUL-terminated C strings and AT_FDCWD addresses the
        // existing source/destination parents. RENAME_NOREPLACE prevents a concurrent clobber.
        if unsafe { renameat2(-100, source.as_ptr(), -100, destination.as_ptr(), 1) } == 0 {
            Ok(())
        } else {
            Err(io::Error::last_os_error())
        }
    }
    #[cfg(target_os = "macos")]
    {
        use std::{
            ffi::CString,
            os::raw::{c_char, c_int, c_uint},
            os::unix::ffi::OsStrExt,
        };
        unsafe extern "C" {
            fn renameatx_np(
                old_dir: c_int,
                old: *const c_char,
                new_dir: c_int,
                new: *const c_char,
                flags: c_uint,
            ) -> c_int;
        }
        let source = CString::new(source.as_os_str().as_bytes())
            .map_err(|_| invalid("Invalid staging path."))?;
        let destination = CString::new(destination.as_os_str().as_bytes())
            .map_err(|_| invalid("Invalid sample path."))?;
        // SAFETY: both paths are valid, NUL-terminated C strings and AT_FDCWD addresses the
        // existing source/destination parents. RENAME_EXCL prevents a concurrent clobber.
        if unsafe { renameatx_np(-2, source.as_ptr(), -2, destination.as_ptr(), 4) } == 0 {
            Ok(())
        } else {
            Err(io::Error::last_os_error())
        }
    }
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn MoveFileW(existing: *const u16, new: *const u16) -> i32;
        }
        fn wide(path: &Path) -> io::Result<Vec<u16>> {
            let parent = path
                .parent()
                .ok_or_else(|| invalid("Sample path has no parent directory."))?;
            let leaf = path
                .file_name()
                .ok_or_else(|| invalid("Sample path has no filename."))?;
            let absolute = fs::canonicalize(parent)?.join(leaf);
            let mut value: Vec<u16> = absolute.as_os_str().encode_wide().collect();
            let prefix = [b'\\' as u16, b'\\' as u16, b'?' as u16, b'\\' as u16];
            if !value.starts_with(&prefix) {
                if value.starts_with(&[b'\\' as u16, b'\\' as u16]) {
                    let mut unc = [
                        b'\\' as u16,
                        b'\\' as u16,
                        b'?' as u16,
                        b'\\' as u16,
                        b'U' as u16,
                        b'N' as u16,
                        b'C' as u16,
                        b'\\' as u16,
                    ]
                    .to_vec();
                    unc.extend_from_slice(&value[2..]);
                    value = unc;
                } else {
                    let mut extended = prefix.to_vec();
                    extended.extend_from_slice(&value);
                    value = extended;
                }
            }
            value.push(0);
            Ok(value)
        }
        let source = wide(source)?;
        let destination = wide(destination)?;
        // SAFETY: both arguments are NUL-terminated UTF-16 paths owned for the duration of call.
        if unsafe { MoveFileW(source.as_ptr(), destination.as_ptr()) } != 0 {
            Ok(())
        } else {
            Err(io::Error::last_os_error())
        }
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
    {
        let _ = (source, destination);
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "Atomic no-replace directory publication is unavailable on this platform.",
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn creates_bilingual_sample_with_audio_slide_and_action() {
        let temp = tempfile::tempdir().unwrap();
        let (path, notebook) = open_or_create(temp.path()).unwrap();
        assert_eq!(notebook.id, SAMPLE_ID);
        assert!(notebook.title.contains("Pilot schedule"));
        assert_eq!(notebook.duration_ms, DURATION_MS);
        assert_eq!(notebook.transcript.len(), 2);
        assert_eq!(
            notebook.transcript[0].text,
            "For the pilot, we agreed to test the new design on Friday."
        );
        assert_eq!(
            notebook.transcript[1].text,
            "Je prépare le prototype jeudi. Alex présentera les résultats vendredi."
        );
        assert_eq!(notebook.audio, vec![path.join("remote.flac")]);
        assert_eq!(notebook.slides.len(), 1);
        assert!(
            notebook.slides[0]
                .ocr_text
                .as_deref()
                .unwrap()
                .contains("Pilot schedule")
        );
        let annotations = Notebook::read_annotations(&path).unwrap();
        assert_eq!(
            annotations.notes,
            "Pilot review\nConfirm who will present the results on Friday."
        );
        assert_eq!(annotations.entries.len(), 2);
        assert_eq!(annotations.entries[0].kind, "Decision");
        assert_eq!(
            annotations.entries[0].elapsed_ms,
            notebook.transcript[0].start_ms
        );
        assert_eq!(annotations.entries[1].kind, "Action");
        assert_eq!(
            annotations.entries[1].elapsed_ms,
            notebook.transcript[1].start_ms
        );
        assert_eq!(
            localscribe_notebook::verify_integrity(&path, SAMPLE_ID, "v1")
                .unwrap()
                .unwrap()
                .changed
                .len(),
            0
        );
    }

    #[test]
    fn reopening_preserves_user_edits() {
        let temp = tempfile::tempdir().unwrap();
        let (path, _) = open_or_create(temp.path()).unwrap();
        Notebook::save_notes(
            &path,
            "Pilot review\nConfirm who will present the results on Friday.",
            "My revised notes",
        )
        .unwrap();
        let (again, notebook) = open_or_create(temp.path()).unwrap();
        assert_eq!(again, path);
        assert_eq!(notebook.notes, "My revised notes");
        assert_eq!(fs::read(path.join("remote.flac")).unwrap(), PILOT_AUDIO);
    }

    #[test]
    fn no_replace_publish_preserves_an_empty_collision() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let staged = root.join("staged");
        let target = root.join("target");
        fs::create_dir(&staged).unwrap();
        fs::write(staged.join("payload"), b"new").unwrap();
        fs::create_dir(&target).unwrap();
        assert_eq!(
            rename_directory_noclobber(&staged, &target)
                .unwrap_err()
                .kind(),
            io::ErrorKind::AlreadyExists
        );
        assert!(target.is_dir());
        assert!(!target.join("payload").exists());
        assert!(staged.join("payload").is_file());
    }

    #[test]
    fn concurrent_creation_publishes_one_complete_sample() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().to_owned();
        let barrier = std::sync::Arc::new(std::sync::Barrier::new(6));
        let workers = (0..6)
            .map(|_| {
                let root = root.clone();
                let barrier = barrier.clone();
                std::thread::spawn(move || {
                    barrier.wait();
                    open_or_create(&root).map(|(_, notebook)| notebook)
                })
            })
            .collect::<Vec<_>>();
        for worker in workers {
            let notebook = worker.join().unwrap().unwrap();
            assert_eq!(notebook.id, SAMPLE_ID);
            assert_eq!(notebook.transcript.len(), 2);
            assert_eq!(notebook.slides.len(), 1);
        }
    }
}
