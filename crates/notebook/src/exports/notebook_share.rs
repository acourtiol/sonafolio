use crate::{Notebook, NotebookSlide, invalid, lock_session};
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File, Metadata},
    io::{self, Read, Write},
    path::Path,
    sync::atomic::AtomicBool,
};
use tempfile::NamedTempFile;
use uuid::Uuid;
use zip::{CompressionMethod, ZipWriter, write::SimpleFileOptions};

const MAX_ANNOTATIONS_BYTES: u64 = 32 * 1024 * 1024;
const MAX_SLIDES: usize = 1000;
const MAX_SLIDE_BYTES: u64 = 4 * 1024 * 1024;
const MAX_TOTAL_IMAGE_BYTES: u64 = 128 * 1024 * 1024;
const MAX_SHARE_TEXT_BYTES: usize = 16 * 1024 * 1024;
const COPY_BUFFER_SIZE: usize = 64 * 1024;

/// Optional slide content for a portable notebook share. Notes and marked moments are always
/// included; image pixels and recognized text are independently opt-in.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct NotebookShareOptions {
    pub include_slide_images: bool,
    pub include_slide_text: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ShareSlide<'a> {
    id: &'a str,
    elapsed_ms: u64,
    provider: &'a str,
    pinned: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    file_name: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    sha256: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    ocr_text: Option<&'a str>,
}

/// Write an allowlisted, point-in-time share archive without altering the source notebook or
/// replacing an existing destination.
pub fn share_notebook(
    session: &Path,
    destination: &Path,
    options: NotebookShareOptions,
    cancelled: &AtomicBool,
) -> io::Result<()> {
    check_cancelled(cancelled)?;
    let session = session.canonicalize()?;
    if !session.is_dir() {
        return Err(invalid("Choose a notebook folder."));
    }
    let parent = destination
        .parent()
        .filter(|path| !path.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."))
        .canonicalize()?;
    if parent.starts_with(&session) {
        return Err(invalid(
            "Choose a share destination outside the notebook folder.",
        ));
    }
    let filename = destination
        .file_name()
        .ok_or_else(|| invalid("Choose a share filename."))?;
    let destination = parent.join(filename);
    if destination.try_exists()? {
        return Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            "A file with this name already exists.",
        ));
    }

    let _lock = lock_session(&session)?;
    let annotation_path = session.join("notebook/notebook.json");
    validate_optional_file(&session, &annotation_path, MAX_ANNOTATIONS_BYTES)?;
    let annotations = Notebook::read_annotations(&session)?;
    if annotations.notes.len() > MAX_SHARE_TEXT_BYTES || annotations.slides.len() > MAX_SLIDES {
        return Err(invalid(
            "Notebook share content exceeds the supported size.",
        ));
    }

    let mut notes = String::new();
    notes.push_str("# Meeting notes\n\n");
    notes.push_str(&annotations.notes);
    notes.push('\n');
    for entry in {
        let mut entries: Vec<_> = annotations.entries.iter().collect();
        entries.sort_by_key(|entry| entry.elapsed_ms);
        entries
    } {
        notes.push_str(&format!(
            "\n[{}] {} · {}\n",
            stamp(entry.elapsed_ms),
            entry.kind,
            entry.text
        ));
    }

    let mut slides = annotations.slides.iter().collect::<Vec<_>>();
    slides.sort_by_key(|slide| slide.elapsed_ms);
    if options.include_slide_images || options.include_slide_text {
        for slide in &slides {
            check_cancelled(cancelled)?;
            if options.include_slide_images {
                let filename = validate_slide_filename(slide)?;
                notes.push_str(&format!(
                    "\n[{} · {}](slides/{})\n",
                    stamp(slide.elapsed_ms),
                    slide.provider,
                    filename
                ));
            }
            if options.include_slide_text
                && let Some(text) = slide
                    .ocr_text
                    .as_deref()
                    .filter(|text| !text.trim().is_empty())
            {
                if !options.include_slide_images {
                    notes.push('\n');
                    notes.push_str(&format!(
                        "[{} · {}]\n",
                        stamp(slide.elapsed_ms),
                        slide.provider
                    ));
                }
                notes.push_str(text);
                notes.push('\n');
            }
        }
    }
    if notes.len() > MAX_SHARE_TEXT_BYTES {
        return Err(invalid("Notebook share text exceeds the supported size."));
    }

    let image_root = if options.include_slide_images && !slides.is_empty() {
        let root = session.join("notebook/slides");
        validate_directory(&session, &session.join("notebook"))?;
        validate_directory(&session, &root)?;
        Some(root.canonicalize()?)
    } else {
        None
    };

    let mut temporary = NamedTempFile::new_in(&parent)?;
    {
        let mut archive = ZipWriter::new(temporary.as_file_mut());
        let file_options =
            SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
        let stored_options =
            SimpleFileOptions::default().compression_method(CompressionMethod::Stored);

        let mut image_hashes = Vec::new();
        if options.include_slide_images {
            let mut total_bytes = 0u64;
            let mut buffer = vec![0; COPY_BUFFER_SIZE];
            for slide in &slides {
                check_cancelled(cancelled)?;
                let filename = validate_slide_filename(slide)?;
                let root = image_root
                    .as_deref()
                    .expect("slide root exists for image export");
                let path = root.join(filename);
                validate_regular_file(root, &path, MAX_SLIDE_BYTES)?;
                if !slide.sha256.is_empty() && !crate::annotations::is_sha256(&slide.sha256) {
                    return Err(invalid("A slide image has an invalid integrity snapshot."));
                }
                let mut input = File::open(&path)?;
                let opened = input.metadata()?;
                if !opened.is_file() || opened.len() == 0 || opened.len() > MAX_SLIDE_BYTES {
                    return Err(invalid("A slide image is missing or has an invalid size."));
                }
                total_bytes = total_bytes
                    .checked_add(opened.len())
                    .ok_or_else(|| invalid("Slide images exceed the supported share size."))?;
                if total_bytes > MAX_TOTAL_IMAGE_BYTES {
                    return Err(invalid("Slide images exceed the supported share size."));
                }

                archive
                    .start_file(format!("slides/{filename}"), stored_options)
                    .map_err(zip_error)?;
                let mut hasher = Sha256::new();
                let mut copied = 0u64;
                loop {
                    check_cancelled(cancelled)?;
                    let count = input.read(&mut buffer)?;
                    if count == 0 {
                        break;
                    }
                    copied = copied
                        .checked_add(count as u64)
                        .ok_or_else(|| invalid("A slide image is too large."))?;
                    if copied > MAX_SLIDE_BYTES || copied > opened.len() {
                        return Err(invalid("A slide image changed while it was being shared."));
                    }
                    hasher.update(&buffer[..count]);
                    archive.write_all(&buffer[..count])?;
                }
                let actual = hex::encode(hasher.finalize());
                if copied != opened.len()
                    || input.metadata()?.modified().ok() != opened.modified().ok()
                    || (!slide.sha256.is_empty() && !actual.eq_ignore_ascii_case(&slide.sha256))
                {
                    return Err(invalid("A slide image changed on disk."));
                }
                image_hashes.push(actual);
            }
        }

        if options.include_slide_images || options.include_slide_text {
            check_cancelled(cancelled)?;
            let manifest = slides
                .iter()
                .enumerate()
                .map(|(index, slide)| {
                    let filename = options
                        .include_slide_images
                        .then(|| validate_slide_filename(slide))
                        .transpose()?;
                    Ok(ShareSlide {
                        id: &slide.id,
                        elapsed_ms: slide.elapsed_ms,
                        provider: &slide.provider,
                        pinned: slide.pinned,
                        file_name: filename,
                        sha256: image_hashes.get(index).map(String::as_str),
                        ocr_text: options
                            .include_slide_text
                            .then_some(slide.ocr_text.as_deref())
                            .flatten(),
                    })
                })
                .collect::<io::Result<Vec<_>>>()?;
            archive
                .start_file("slides.json", file_options)
                .map_err(zip_error)?;
            serde_json::to_writer_pretty(&mut archive, &manifest).map_err(io::Error::other)?;
            archive.write_all(b"\n")?;
        }

        check_cancelled(cancelled)?;
        archive
            .start_file("notes.md", file_options)
            .map_err(zip_error)?;
        archive.write_all(notes.as_bytes())?;
        check_cancelled(cancelled)?;
        archive.finish().map_err(zip_error)?;
    }

    temporary.as_file().sync_all()?;
    check_cancelled(cancelled)?;
    temporary
        .persist_noclobber(destination)
        .map_err(|error| error.error)?;
    Ok(())
}

fn validate_slide_filename(slide: &NotebookSlide) -> io::Result<&str> {
    let id = Uuid::parse_str(&slide.id).map_err(|_| invalid("A slide has an invalid identity."))?;
    let expected = format!("{}.jpg", id.simple());
    if slide.file_name != expected {
        return Err(invalid("A slide image reference is outside this notebook."));
    }
    Ok(&slide.file_name)
}

pub(crate) fn validate_optional_file(root: &Path, path: &Path, max_bytes: u64) -> io::Result<()> {
    let relative = path
        .strip_prefix(root)
        .map_err(|_| invalid("Notebook file escaped its folder."))?;
    let mut current = root.to_path_buf();
    for component in relative.parent().into_iter().flat_map(Path::components) {
        current.push(component.as_os_str());
        match fs::symlink_metadata(&current) {
            Ok(_) => validate_directory(root, &current)?,
            Err(error) if error.kind() == io::ErrorKind::NotFound => break,
            Err(error) => return Err(error),
        }
    }
    match fs::symlink_metadata(path) {
        Ok(metadata) => {
            ensure_not_reparse(&metadata)?;
            if !metadata.file_type().is_file() || metadata.len() > max_bytes {
                return Err(invalid(
                    "Notebook annotations have an invalid file type or size.",
                ));
            }
            Ok(())
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error),
    }
}

fn validate_directory(root: &Path, path: &Path) -> io::Result<()> {
    let metadata = fs::symlink_metadata(path)?;
    ensure_not_reparse(&metadata)?;
    if !metadata.is_dir() {
        return Err(invalid(
            "A notebook image folder is not a regular directory.",
        ));
    }
    let canonical = path.canonicalize()?;
    if !canonical.starts_with(root) {
        return Err(invalid("Notebook image folder escaped the session."));
    }
    Ok(())
}

fn validate_regular_file(root: &Path, path: &Path, max_bytes: u64) -> io::Result<Metadata> {
    let metadata = fs::symlink_metadata(path)?;
    ensure_not_reparse(&metadata)?;
    if !metadata.file_type().is_file() || metadata.len() == 0 || metadata.len() > max_bytes {
        return Err(invalid("A slide image is missing or has an invalid size."));
    }
    let canonical = path.canonicalize()?;
    if !canonical.starts_with(root) {
        return Err(invalid("A slide image escaped the notebook folder."));
    }
    Ok(metadata)
}

fn ensure_not_reparse(metadata: &Metadata) -> io::Result<()> {
    if metadata.file_type().is_symlink() || is_windows_reparse_point(metadata) {
        return Err(invalid("Notebook share files cannot be symbolic links."));
    }
    Ok(())
}

#[cfg(windows)]
fn is_windows_reparse_point(metadata: &Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    metadata.file_attributes() & 0x400 != 0
}

#[cfg(not(windows))]
fn is_windows_reparse_point(_: &Metadata) -> bool {
    false
}

fn stamp(milliseconds: u64) -> String {
    let total_seconds = milliseconds / 1000;
    format!(
        "{:02}:{:02}:{:02}",
        total_seconds / 3600,
        total_seconds / 60 % 60,
        total_seconds % 60
    )
}

fn check_cancelled(cancelled: &AtomicBool) -> io::Result<()> {
    super::check_cancelled(cancelled)
}

fn zip_error(error: zip::result::ZipError) -> io::Error {
    io::Error::other(error)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, io::Read};
    use zip::ZipArchive;

    fn fixture(root: &Path) -> std::path::PathBuf {
        let session = root.join("meeting");
        fs::create_dir_all(session.join("notebook/slides")).unwrap();
        fs::write(session.join("session.json"), "{}").unwrap();
        let id = "a9afaf31-8439-4478-b711-c8ca5657f59c";
        let file_name = "a9afaf3184394478b711c8ca5657f59c.jpg";
        let image = b"synthetic slide bytes";
        let hash = hex::encode(Sha256::digest(image));
        fs::write(session.join("notebook/slides").join(file_name), image).unwrap();
        let annotations = serde_json::json!({
            "schemaVersion": 1,
            "notes": "Review the launch.",
            "entries": [
                {"id":"later", "elapsedMs":42000, "kind":"Action", "text":"Send the draft"},
                {"id":"earlier", "elapsedMs":1250, "kind":"Decision", "text":"Ship Friday"}
            ],
            "slides": [{
                "id": id,
                "elapsedMs": 3100,
                "provider": "Google Meet",
                "pinned": true,
                "fileName": file_name,
                "sha256": hash,
                "ocrText": "Q3 launch plan",
                "futurePrivateField": "must not escape"
            }],
            "drafts": [{"text":"private generated draft"}],
            "futurePrivateField": "must not escape"
        });
        fs::write(
            session.join("notebook/notebook.json"),
            serde_json::to_vec(&annotations).unwrap(),
        )
        .unwrap();
        session
    }

    fn entries(path: &Path) -> (Vec<String>, Vec<u8>) {
        let file = File::open(path).unwrap();
        let mut archive = ZipArchive::new(file).unwrap();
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
        let mut notes = String::new();
        archive
            .by_name("notes.md")
            .unwrap()
            .read_to_string(&mut notes)
            .unwrap();
        (names, notes.into_bytes())
    }

    #[test]
    fn legacy_slide_gets_an_integrity_fingerprint_in_the_shared_copy() {
        let root = tempfile::tempdir().unwrap();
        let session = fixture(root.path());
        let annotation_path = session.join("notebook/notebook.json");
        let mut annotations: serde_json::Value =
            serde_json::from_slice(&fs::read(&annotation_path).unwrap()).unwrap();
        let hash = annotations["slides"][0]
            .as_object_mut()
            .unwrap()
            .remove("sha256")
            .unwrap();
        fs::write(&annotation_path, serde_json::to_vec(&annotations).unwrap()).unwrap();
        let archive = root.path().join("legacy-slide.zip");
        share_notebook(
            &session,
            &archive,
            NotebookShareOptions {
                include_slide_images: true,
                include_slide_text: false,
            },
            &AtomicBool::new(false),
        )
        .unwrap();
        let mut archive = ZipArchive::new(File::open(archive).unwrap()).unwrap();
        let shared: serde_json::Value =
            serde_json::from_reader(archive.by_name("slides.json").unwrap()).unwrap();
        assert_eq!(shared[0]["sha256"], hash);
        assert!(annotations["slides"][0]["sha256"].is_null());
    }

    #[test]
    fn each_toggle_has_an_exact_allowlist_and_text_only_has_no_image_reference() {
        let root = tempfile::tempdir().unwrap();
        let session = fixture(root.path());

        let plain = root.path().join("plain.zip");
        share_notebook(
            &session,
            &plain,
            NotebookShareOptions::default(),
            &AtomicBool::new(false),
        )
        .unwrap();
        let (names, notes) = entries(&plain);
        assert_eq!(names, ["notes.md"]);
        let notes = String::from_utf8(notes).unwrap();
        assert!(notes.contains("[00:00:01] Decision · Ship Friday"));
        assert!(notes.find("Ship Friday").unwrap() < notes.find("Send the draft").unwrap());
        assert!(!notes.contains("Q3 launch plan"));

        let image_only = root.path().join("image-only.zip");
        share_notebook(
            &session,
            &image_only,
            NotebookShareOptions {
                include_slide_images: true,
                include_slide_text: false,
            },
            &AtomicBool::new(false),
        )
        .unwrap();
        let (names, notes) = entries(&image_only);
        assert_eq!(
            names,
            [
                "slides/a9afaf3184394478b711c8ca5657f59c.jpg",
                "slides.json",
                "notes.md"
            ]
        );
        let notes = String::from_utf8(notes).unwrap();
        assert!(notes.contains("](slides/a9afaf3184394478b711c8ca5657f59c.jpg)"));
        assert!(!notes.contains("Q3 launch plan"));
        let mut archive = ZipArchive::new(File::open(&image_only).unwrap()).unwrap();
        let mut image = Vec::new();
        archive
            .by_name("slides/a9afaf3184394478b711c8ca5657f59c.jpg")
            .unwrap()
            .read_to_end(&mut image)
            .unwrap();
        assert_eq!(image, b"synthetic slide bytes");

        let text_only = root.path().join("text-only.zip");
        share_notebook(
            &session,
            &text_only,
            NotebookShareOptions {
                include_slide_images: false,
                include_slide_text: true,
            },
            &AtomicBool::new(false),
        )
        .unwrap();
        let mut archive = ZipArchive::new(File::open(&text_only).unwrap()).unwrap();
        assert_eq!(
            (0..archive.len())
                .map(|i| archive.by_index(i).unwrap().name().unwrap().into_owned())
                .collect::<Vec<_>>(),
            ["slides.json", "notes.md"]
        );
        let mut manifest = String::new();
        archive
            .by_name("slides.json")
            .unwrap()
            .read_to_string(&mut manifest)
            .unwrap();
        assert!(manifest.contains("\"ocrText\": \"Q3 launch plan\""));
        assert!(!manifest.contains("fileName"));
        assert!(!manifest.contains("sha256"));
        assert!(
            String::from_utf8(entries(&text_only).1)
                .unwrap()
                .contains("Q3 launch plan")
        );

        let both = root.path().join("both.zip");
        share_notebook(
            &session,
            &both,
            NotebookShareOptions {
                include_slide_images: true,
                include_slide_text: true,
            },
            &AtomicBool::new(false),
        )
        .unwrap();
        assert_eq!(
            entries(&both).0,
            [
                "slides/a9afaf3184394478b711c8ca5657f59c.jpg",
                "slides.json",
                "notes.md"
            ]
        );
        let mut archive = ZipArchive::new(File::open(&both).unwrap()).unwrap();
        let mut manifest = String::new();
        archive
            .by_name("slides.json")
            .unwrap()
            .read_to_string(&mut manifest)
            .unwrap();
        for field in [
            "\"id\"",
            "\"elapsedMs\"",
            "\"provider\"",
            "\"pinned\"",
            "\"fileName\"",
            "\"sha256\"",
            "\"ocrText\"",
        ] {
            assert!(manifest.contains(field), "missing {field}");
        }
        assert!(!manifest.contains("futurePrivateField"));
        let notes = String::from_utf8(entries(&both).1).unwrap();
        assert!(notes.contains("](slides/a9afaf3184394478b711c8ca5657f59c.jpg)"));
        assert!(notes.contains("Q3 launch plan"));
    }

    #[test]
    fn tampered_slide_and_cancellation_leave_existing_or_missing_output_untouched() {
        let root = tempfile::tempdir().unwrap();
        let session = fixture(root.path());
        let output = root.path().join("share.zip");
        fs::write(
            session.join("notebook/slides/a9afaf3184394478b711c8ca5657f59c.jpg"),
            b"tampered",
        )
        .unwrap();
        let error = share_notebook(
            &session,
            &output,
            NotebookShareOptions {
                include_slide_images: true,
                include_slide_text: false,
            },
            &AtomicBool::new(false),
        )
        .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
        assert!(!output.exists());

        let cancelled = root.path().join("cancelled.zip");
        let error = share_notebook(
            &session,
            &cancelled,
            NotebookShareOptions::default(),
            &AtomicBool::new(true),
        )
        .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::Interrupted);
        assert!(!cancelled.exists());
        assert_eq!(
            fs::read_dir(root.path())
                .unwrap()
                .filter_map(Result::ok)
                .filter(|entry| entry.file_name().to_string_lossy().contains(".tmp"))
                .count(),
            0
        );
    }

    #[test]
    fn rejects_noncanonical_slide_filename_and_never_clobbers_destination() {
        let root = tempfile::tempdir().unwrap();
        let session = fixture(root.path());
        let manifest = session.join("notebook/notebook.json");
        let mut value: serde_json::Value =
            serde_json::from_slice(&fs::read(&manifest).unwrap()).unwrap();
        value["slides"][0]["fileName"] = serde_json::Value::String("../secret.jpg".to_owned());
        fs::write(&manifest, serde_json::to_vec(&value).unwrap()).unwrap();
        let output = root.path().join("bad-name.zip");
        let error = share_notebook(
            &session,
            &output,
            NotebookShareOptions {
                include_slide_images: true,
                include_slide_text: false,
            },
            &AtomicBool::new(false),
        )
        .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
        assert!(!output.exists());

        let existing = root.path().join("existing.zip");
        fs::write(&existing, b"prior content").unwrap();
        assert_eq!(
            share_notebook(
                &session,
                &existing,
                NotebookShareOptions::default(),
                &AtomicBool::new(false)
            )
            .unwrap_err()
            .kind(),
            io::ErrorKind::AlreadyExists
        );
        assert_eq!(fs::read(existing).unwrap(), b"prior content");
    }

    #[cfg(unix)]
    #[test]
    fn refuses_symlinked_slide_images() {
        use std::os::unix::fs::symlink;
        let root = tempfile::tempdir().unwrap();
        let session = fixture(root.path());
        let image = session.join("notebook/slides/a9afaf3184394478b711c8ca5657f59c.jpg");
        let outside = root.path().join("external.jpg");
        fs::rename(&image, &outside).unwrap();
        symlink(&outside, &image).unwrap();
        let output = root.path().join("link.zip");
        assert!(
            share_notebook(
                &session,
                &output,
                NotebookShareOptions {
                    include_slide_images: true,
                    include_slide_text: false
                },
                &AtomicBool::new(false),
            )
            .is_err()
        );
        assert!(!output.exists());
    }
}
