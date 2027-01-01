use crate::catalog::{Artifact, AssistantModel, EmbeddingModel, Family, ModelCandidate, artifacts};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::atomic::{AtomicBool, AtomicU64, Ordering},
    thread,
    time::Duration,
};

const VAD_BYTES: u64 = 885_098;
pub(crate) const VAD_FILE: &str = "ggml-silero-v6.2.0.bin";
const VAD_URL: &str = "https://huggingface.co/ggml-org/whisper-vad/resolve/9ffd54a1e1ee413ddf265af9913beaf518d1639b/ggml-silero-v6.2.0.bin";
const VAD_SHA256: &str = "2aa269b785eeb53a82983a20501ddf7c1d9c48e33ab63a41391ac6c9f7fb6987";

pub(crate) fn verified_whisper_vad(weights: &Path, cancelled: &AtomicBool) -> Option<PathBuf> {
    let path = weights.with_file_name(VAD_FILE);
    if !path.symlink_metadata().ok()?.file_type().is_file() {
        return None;
    }
    verify_contents(
        &mut File::open(&path).ok()?,
        VAD_BYTES,
        VAD_SHA256,
        cancelled,
    )
    .ok()?;
    Some(path)
}

fn download_whisper_vad(weights: &Path, cancelled: &AtomicBool) -> io::Result<()> {
    let path = weights.with_file_name(VAD_FILE);
    if fs::symlink_metadata(&path).is_ok() {
        return Ok(());
    }
    let parent = path
        .parent()
        .ok_or_else(|| io::Error::other("Missing model directory"))?;
    let temporary = fetch_to_temp(VAD_URL, VAD_BYTES, VAD_SHA256, parent, cancelled, |_| {})?;
    temporary.as_file().sync_all()?;
    check_cancelled(cancelled)?;
    match temporary.persist_noclobber(path) {
        Ok(_) => Ok(()),
        Err(error) if error.error.kind() == io::ErrorKind::AlreadyExists => Ok(()),
        Err(error) => Err(error.error),
    }
}

/// Keeps the staging directory protected until the downloaded file is published or dropped.
pub(crate) struct DownloadedTemp {
    temporary: tempfile::NamedTempFile,
    _guard: File,
}

impl std::ops::Deref for DownloadedTemp {
    type Target = tempfile::NamedTempFile;

    fn deref(&self) -> &Self::Target {
        &self.temporary
    }
}

impl DownloadedTemp {
    pub(crate) fn persist_noclobber(
        self,
        path: impl AsRef<Path>,
    ) -> Result<File, tempfile::PersistError> {
        self.temporary.persist_noclobber(path)
    }
}

fn staged_download(directory: &Path) -> io::Result<DownloadedTemp> {
    let staging = directory.join(".sonafolio-downloads");
    fs::create_dir_all(&staging)?;
    if !fs::symlink_metadata(&staging)?.file_type().is_dir() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Download staging is not a directory.",
        ));
    }
    let lock_path = staging.join(".lock");
    if fs::symlink_metadata(&lock_path).is_ok_and(|metadata| !metadata.file_type().is_file()) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Invalid download lock.",
        ));
    }
    let guard = OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(lock_path)?;
    if guard.try_lock().is_ok() {
        for entry in fs::read_dir(&staging)? {
            let entry = entry?;
            let name = entry.file_name();
            let Some(name) = name.to_str() else { continue };
            let Some(suffix) = name.strip_prefix("asset-") else {
                continue;
            };
            if suffix.len() == 6
                && suffix.bytes().all(|byte| byte.is_ascii_alphanumeric())
                && entry.file_type()?.is_file()
            {
                fs::remove_file(entry.path())?;
            }
        }
        guard.unlock()?;
    }
    guard.lock_shared()?;
    let temporary = tempfile::Builder::new()
        .prefix("asset-")
        .rand_bytes(6)
        .tempfile_in(staging)?;
    Ok(DownloadedTemp {
        temporary,
        _guard: guard,
    })
}

/// Download a catalog model to the chosen folder and publish it only after verification.
pub fn download_model(
    model: &ModelCandidate,
    cancelled: &AtomicBool,
    received: &AtomicU64,
) -> io::Result<()> {
    download_model_with_accelerator(model, None, cancelled, received)
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SpeechAccelerator {
    CoreMl,
    OpenVino,
}

pub fn accelerator_download_bytes(model: &ModelCandidate, accelerator: SpeechAccelerator) -> u64 {
    match accelerator {
        SpeechAccelerator::OpenVino => {
            model.download_bytes().unwrap_or_default()
                + crate::openvino::model_download_bytes(&model.path).unwrap_or_default()
        }
        _ => {
            model.download_bytes().unwrap_or_default()
                + accelerator_artifact(model.family, accelerator)
                    .map_or(0, |artifact| artifact.bytes)
        }
    }
}

/// Download the selected Whisper weights and, when requested, their matching pinned
/// hardware encoder. Both assets are committed only after size and SHA-256 verification.
pub fn download_model_with_accelerator(
    model: &ModelCandidate,
    accelerator: Option<SpeechAccelerator>,
    cancelled: &AtomicBool,
    received: &AtomicU64,
) -> io::Result<()> {
    if accelerator == Some(SpeechAccelerator::OpenVino) {
        if model.family.openvino_name().is_none() {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "OpenVINO is available for Whisper Base and Small only.",
            ));
        }
        let mut completed = 0;
        if let Some(artifact) = model.artifact {
            download_artifact(&model.path, artifact, cancelled, |bytes| {
                received.store(bytes, Ordering::Relaxed);
            })?;
            completed = artifact.bytes;
        } else if !model.path.is_file() {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                "The selected Whisper weights are missing.",
            ));
        }
        crate::openvino::download_model(&model.path, completed, cancelled, received)?;
        return Ok(());
    }
    let artifact = model.artifact.ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "No download is available for this model.",
        )
    })?;
    download_artifact(&model.path, artifact, cancelled, |bytes| {
        received.store(bytes, Ordering::Relaxed);
    })?;
    // VAD is an optional companion: an unavailable VAD artifact must not invalidate
    // a verified transcription model. Never fetch it from the inference path.
    let _ = download_whisper_vad(&model.path, cancelled);
    check_cancelled(cancelled)?;
    let Some(accelerator) = accelerator else {
        return Ok(());
    };
    let auxiliary = accelerator_artifact(model.family, accelerator).ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::Unsupported,
            "No verified encoder artifact is available for this model and accelerator.",
        )
    })?;
    let already_installed = match accelerator {
        SpeechAccelerator::CoreMl => crate::has_coreml_encoder(&model.path),
        SpeechAccelerator::OpenVino => {
            unreachable!("OpenVINO installs its converted model directory.")
        }
    };
    if already_installed {
        received.store(artifact.bytes, Ordering::Relaxed);
        return Ok(());
    }
    let auxiliary_path = model.path.with_file_name(&auxiliary.file);
    let base_bytes = artifact.bytes;
    download_artifact(&auxiliary_path, auxiliary, cancelled, |bytes| {
        received.store(base_bytes.saturating_add(bytes), Ordering::Relaxed);
    })?;
    if accelerator == SpeechAccelerator::CoreMl {
        install_coreml_archive(&auxiliary_path, &model.path, cancelled)?;
        fs::remove_file(auxiliary_path)?;
    }
    Ok(())
}

fn accelerator_artifact(
    family: Family,
    accelerator: SpeechAccelerator,
) -> Option<&'static Artifact> {
    match accelerator {
        SpeechAccelerator::CoreMl => Some(family.whisper_artifacts().1),
        SpeechAccelerator::OpenVino => None,
    }
}

fn install_coreml_archive(
    archive_path: &Path,
    weights_path: &Path,
    cancelled: &AtomicBool,
) -> io::Result<()> {
    let parent = weights_path.parent().ok_or_else(|| {
        io::Error::new(io::ErrorKind::InvalidInput, "Choose a model folder first.")
    })?;
    let stem = weights_path
        .file_stem()
        .and_then(|value| value.to_str())
        .ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                "Invalid Whisper model filename.",
            )
        })?;
    let stem = ["-q8_0", "-q5_1", "-q5_0", "-q4_1", "-q4_0"]
        .iter()
        .find_map(|suffix| stem.strip_suffix(suffix))
        .unwrap_or(stem);
    let model_slug = stem.strip_prefix("ggml-").unwrap_or(stem);
    let encoder_name = format!("ggml-{model_slug}-encoder.mlmodelc");
    let output_name = encoder_name.clone();
    let stage = tempfile::Builder::new()
        .prefix(".coreml-stage-")
        .tempdir_in(parent)?;
    let archive_file = File::open(archive_path)?;
    let mut archive = zip::ZipArchive::new(archive_file).map_err(|error| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            format!("Invalid Core ML encoder archive: {error}"),
        )
    })?;
    if archive.len() > 20_000 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "Core ML encoder archive has too many entries.",
        ));
    }
    let mut total = 0u64;
    let mut found = false;
    for index in 0..archive.len() {
        if cancelled.load(Ordering::Relaxed) {
            return Err(io::Error::new(
                io::ErrorKind::Interrupted,
                "Model download cancelled.",
            ));
        }
        let mut entry = archive
            .by_index(index)
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
        let Some(enclosed) = entry.enclosed_name() else {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "Unsafe path in Core ML encoder archive.",
            ));
        };
        let mut components = enclosed.components();
        if components.next().and_then(|part| part.as_os_str().to_str()) != Some(&encoder_name)
            || components.clone().count() == 0 && !entry.is_dir()
            || !components
                .clone()
                .all(|part| matches!(part, std::path::Component::Normal(_)))
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "Unexpected path in Core ML encoder archive.",
            ));
        }
        let mode = entry.unix_mode().unwrap_or(0);
        if mode & 0o170000 == 0o120000 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "Symbolic link in Core ML encoder archive.",
            ));
        }
        total = total.saturating_add(entry.size());
        if total > 2 * 1024 * 1024 * 1024 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "Core ML encoder archive expands beyond its size limit.",
            ));
        }
        let relative = enclosed
            .strip_prefix(&encoder_name)
            .expect("first component validated");
        let destination = stage.path().join(&output_name).join(relative);
        if entry.is_dir() {
            fs::create_dir_all(&destination)?;
        } else {
            let metadata = entry.size();
            if metadata == 0 && destination.file_name().is_none() {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "Invalid Core ML encoder file.",
                ));
            }
            let directory = destination.parent().ok_or_else(|| {
                io::Error::new(io::ErrorKind::InvalidData, "Invalid Core ML path.")
            })?;
            fs::create_dir_all(directory)?;
            let mut output = OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&destination)?;
            let mut copied = 0u64;
            let mut buffer = [0; 64 * 1024];
            loop {
                check_cancelled(cancelled)?;
                let count = entry.read(&mut buffer)?;
                if count == 0 {
                    break;
                }
                output.write_all(&buffer[..count])?;
                copied += count as u64;
            }
            if copied != metadata {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "Truncated Core ML encoder archive entry.",
                ));
            }
            found = true;
        }
    }
    check_cancelled(cancelled)?;
    let staged_model = stage.path().join(&output_name);
    if !found
        || !staged_model.is_dir()
        || !staged_model.join("model.mil").is_file()
        || !staged_model.join("coremldata.bin").is_file()
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "Core ML encoder archive has no model files.",
        ));
    }
    let final_path = parent.join(&output_name);
    if final_path.exists() {
        return Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            "A Core ML encoder already exists and was not overwritten.",
        ));
    }
    fs::rename(stage.path().join(&output_name), final_path)?;
    Ok(())
}

#[cfg(test)]
mod accelerator_archive_tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn coreml_archive_is_safely_installed_beside_quantized_weights() {
        let directory = tempfile::tempdir().unwrap();
        let archive_path = directory.path().join("encoder.zip");
        let archive_file = File::create(&archive_path).unwrap();
        let mut archive = zip::ZipWriter::new(archive_file);
        let options = zip::write::SimpleFileOptions::default();
        archive
            .start_file("ggml-base-encoder.mlmodelc/model.mil", options)
            .unwrap();
        archive.write_all(b"model").unwrap();
        archive
            .start_file("ggml-base-encoder.mlmodelc/coremldata.bin", options)
            .unwrap();
        archive.write_all(b"data").unwrap();
        archive.finish().unwrap();
        let weights = directory.path().join("ggml-base-q8_0.bin");
        install_coreml_archive(&archive_path, &weights, &AtomicBool::new(false)).unwrap();
        assert!(crate::has_coreml_encoder(&weights));
    }

    #[test]
    fn coreml_archive_rejects_paths_outside_the_model_bundle() {
        let directory = tempfile::tempdir().unwrap();
        let archive_path = directory.path().join("encoder.zip");
        let archive_file = File::create(&archive_path).unwrap();
        let mut archive = zip::ZipWriter::new(archive_file);
        archive
            .start_file(
                "ggml-base-encoder.mlmodelc/../../escaped",
                zip::write::SimpleFileOptions::default(),
            )
            .unwrap();
        archive.write_all(b"bad").unwrap();
        archive.finish().unwrap();
        let weights = directory.path().join("ggml-base-q8_0.bin");
        assert_eq!(
            install_coreml_archive(&archive_path, &weights, &AtomicBool::new(false))
                .unwrap_err()
                .kind(),
            io::ErrorKind::InvalidData
        );
        assert!(!directory.path().join("escaped").exists());
    }
}

#[cfg(test)]
mod staging_tests {
    use super::*;

    #[test]
    fn partial_copy_failure_restarts_cleanly_except_on_cancellation() {
        let directory = tempfile::tempdir().unwrap();
        let stage = staged_download(directory.path()).unwrap();
        let path = directory.path().join("partial");
        fs::write(&path, b"saved prefix").unwrap();
        for cancelled in [true, false] {
            let result = recover_prefix(&path, &stage, &AtomicBool::new(cancelled), || {
                fs::write(stage.path(), b"broken")?;
                Err(io::Error::other("test write error"))
            });
            if cancelled {
                assert_eq!(result.unwrap_err().kind(), io::ErrorKind::Interrupted);
                assert!(path.exists());
            } else {
                assert_eq!(result.unwrap(), 0);
                assert_eq!(stage.as_file().metadata().unwrap().len(), 0);
                assert!(!path.exists());
            }
        }
    }

    #[test]
    fn resumes_only_full_pinned_downloads_and_rechecks_the_prefix() {
        let directory = tempfile::tempdir().unwrap();
        let stage = staged_download(directory.path()).unwrap();
        let digest = hex::encode(Sha256::digest(b"abcd"));
        assert!(partial_path(&stage, 1 << 30, "../invalid", None).is_none());
        assert!(partial_path(&stage, 1 << 30, &digest, Some(1)).is_none());
        let path = partial_path(&stage, 1 << 30, &digest, None).unwrap();
        fs::write(&path, b"ab").unwrap();
        let cancelled = AtomicBool::new(true);
        assert!(copy_partial(&path, &stage, 4, &cancelled).is_err());
        assert!(path.exists());
        cancelled.store(false, Ordering::Relaxed);
        assert_eq!(copy_partial(&path, &stage, 4, &cancelled).unwrap(), 2);
        OpenOptions::new()
            .append(true)
            .open(stage.path())
            .unwrap()
            .write_all(b"cd")
            .unwrap();
        verify_contents(&mut stage.reopen().unwrap(), 4, &digest, &cancelled).unwrap();
        fs::write(stage.path(), b"xbcd").unwrap();
        assert!(verify_contents(&mut stage.reopen().unwrap(), 4, &digest, &cancelled).is_err());
    }

    #[test]
    fn retry_cleans_only_abandoned_owned_stages_and_keeps_active_downloads() {
        let directory = tempfile::tempdir().unwrap();
        let staging = directory.path().join(".sonafolio-downloads");
        fs::create_dir(&staging).unwrap();
        let abandoned = staging.join("asset-Ab1234");
        let unrelated = directory.path().join(".download-Ab1234");
        let unknown = staging.join("other-Ab1234");
        fs::write(&abandoned, b"interrupted").unwrap();
        fs::write(&unrelated, b"unrelated").unwrap();
        fs::write(&unknown, b"unrelated").unwrap();
        let active = staged_download(directory.path()).unwrap();
        assert!(!abandoned.exists());
        assert!(unrelated.exists());
        assert!(unknown.exists());
        let active_path = active.path().to_owned();
        let concurrent = staged_download(directory.path()).unwrap();
        assert!(active_path.exists());
        drop(concurrent);
        drop(active);
    }

    #[test]
    fn interrupted_process_leaves_stage_removed_by_retry() {
        const CHILD_DIRECTORY: &str = "SONAFOLIO_STAGING_TEST_DIRECTORY";
        if let Some(directory) = std::env::var_os(CHILD_DIRECTORY) {
            let stage = staged_download(Path::new(&directory)).unwrap();
            fs::write(stage.path(), vec![42; 4 * 1024 * 1024]).unwrap();
            std::process::exit(0);
        }
        let directory = tempfile::tempdir().unwrap();
        let status = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "download::staging_tests::interrupted_process_leaves_stage_removed_by_retry",
            ])
            .env(CHILD_DIRECTORY, directory.path())
            .status()
            .unwrap();
        assert!(status.success());
        let staging = directory.path().join(".sonafolio-downloads");
        assert_eq!(fs::read_dir(&staging).unwrap().count(), 2);
        let retry = staged_download(directory.path()).unwrap();
        assert_eq!(fs::read_dir(&staging).unwrap().count(), 2);
        assert_eq!(fs::metadata(retry.path()).unwrap().len(), 0);
    }
}

pub fn download_assistant_model(
    model: AssistantModel,
    directory: &Path,
    cancelled: &AtomicBool,
    received: &AtomicU64,
) -> io::Result<PathBuf> {
    let path = model.path(directory);
    download_artifact(&path, model.artifact(), cancelled, |bytes| {
        received.store(bytes, Ordering::Relaxed);
    })?;
    Ok(path)
}

/// Check a downloaded Whisper family for a new immutable publisher revision.
pub fn refresh_whisper_model(
    family: Family,
    directory: &Path,
    cancelled: &AtomicBool,
    received: &AtomicU64,
    qualify: impl FnOnce(&Path) -> io::Result<()>,
) -> io::Result<bool> {
    let candidate = crate::catalog::catalog_models(directory)
        .into_iter()
        .filter(|candidate| candidate.family == family && candidate.path.is_file())
        .filter(|candidate| candidate.artifact.is_some())
        .min_by_key(ModelCandidate::file_bytes)
        .ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::NotFound,
                "Download a catalog Whisper model first.",
            )
        })?;
    crate::publisher_models::refresh(
        directory,
        candidate.artifact.unwrap(),
        cancelled,
        received,
        qualify,
    )
}

/// Verify an installed single-file speech model against its recorded size and digest.
pub fn verify_speech_model(model: &ModelCandidate, cancelled: &AtomicBool) -> io::Result<()> {
    let artifact = model.artifact.ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "Expected a catalog Whisper model file",
        )
    })?;
    let (bytes, hash) = model
        .revision
        .as_ref()
        .map_or((artifact.bytes, artifact.sha256.as_str()), |revision| {
            (revision.bytes, revision.sha256.as_str())
        });
    verify_contents(&mut File::open(&model.path)?, bytes, hash, cancelled)
}

#[test]
fn speech_model_verification_rejects_a_same_size_replacement() {
    let dir = tempfile::tempdir().unwrap();
    let model = crate::catalog::catalog_models(dir.path())
        .into_iter()
        .filter(|model| model.artifact.is_some())
        .min_by_key(ModelCandidate::file_bytes)
        .unwrap();
    File::create(&model.path)
        .unwrap()
        .set_len(model.file_bytes())
        .unwrap();
    assert_eq!(
        verify_speech_model(&model, &AtomicBool::new(false))
            .unwrap_err()
            .kind(),
        io::ErrorKind::InvalidData
    );
}

pub fn verify_embedding_model(
    model: EmbeddingModel,
    path: &Path,
    cancelled: &AtomicBool,
) -> io::Result<()> {
    let artifact = model.artifact();
    verify_contents(
        &mut File::open(path)?,
        artifact.bytes,
        &artifact.sha256,
        cancelled,
    )
}

/// Install an additional component from the same size- and hash-pinned model catalog.
pub fn download_catalog_component(
    id: &str,
    directory: &Path,
    cancelled: &AtomicBool,
    received: &AtomicU64,
) -> io::Result<PathBuf> {
    let artifact = artifacts()
        .iter()
        .find(|item| item.id == id)
        .ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                "Unknown model catalog component.",
            )
        })?;
    let relative = Path::new(&artifact.file);
    if relative.as_os_str().is_empty()
        || !relative
            .components()
            .all(|part| matches!(part, std::path::Component::Normal(_)))
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "Invalid catalog file path.",
        ));
    }
    let path = directory.join(relative);
    download_artifact(&path, artifact, cancelled, |bytes| {
        received.store(bytes, Ordering::Relaxed);
    })?;
    Ok(path)
}

fn download_artifact(
    path: &Path,
    artifact: &Artifact,
    cancelled: &AtomicBool,
    report_bytes: impl Fn(u64),
) -> io::Result<()> {
    let directory = path
        .parent()
        .filter(|path| path.is_absolute())
        .ok_or_else(|| {
            io::Error::new(io::ErrorKind::InvalidInput, "Choose a model folder first.")
        })?;
    if !path.ends_with(Path::new(&artifact.file)) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Invalid model destination.",
        ));
    }
    check_cancelled(cancelled)?;
    fs::create_dir_all(directory)?;
    let verify_existing = || {
        verify_contents(
            &mut File::open(path)?,
            artifact.bytes,
            &artifact.sha256,
            cancelled,
        )?;
        report_bytes(artifact.bytes);
        Ok(())
    };
    if path.try_exists()? {
        return verify_existing();
    }

    let temporary = fetch_to_temp(
        &artifact.url,
        artifact.bytes,
        &artifact.sha256,
        directory,
        cancelled,
        &report_bytes,
    )?;
    let contents = temporary.reopen()?;
    check_cancelled(cancelled)?;
    contents.sync_all()?;
    drop(contents);
    match temporary.persist_noclobber(path) {
        Ok(_) => Ok(()),
        Err(error) if error.error.kind() == io::ErrorKind::AlreadyExists => verify_existing(),
        Err(error) => Err(error.error),
    }
}

/// Fetch an HTTPS artifact into a temporary file, enforcing its pinned size and digest.
pub(crate) fn download_to_temp(
    url: &str,
    bytes: u64,
    sha256: &str,
    directory: &Path,
    cancelled: &AtomicBool,
    received: &AtomicU64,
) -> io::Result<DownloadedTemp> {
    fetch_to_temp(url, bytes, sha256, directory, cancelled, |count| {
        received.store(count, Ordering::Relaxed);
    })
}

pub(crate) fn download_to_temp_with_offset(
    url: &str,
    bytes: u64,
    sha256: &str,
    directory: &Path,
    offset: u64,
    cancelled: &AtomicBool,
    received: &AtomicU64,
) -> io::Result<DownloadedTemp> {
    fetch_to_temp(url, bytes, sha256, directory, cancelled, |count| {
        received.store(offset.saturating_add(count), Ordering::Relaxed);
    })
}

fn fetch_to_temp(
    url: &str,
    bytes: u64,
    sha256: &str,
    directory: &Path,
    cancelled: &AtomicBool,
    report_bytes: impl Fn(u64),
) -> io::Result<DownloadedTemp> {
    fetch_range(url, bytes, sha256, directory, cancelled, report_bytes, None)
}

/// Save a pinned artifact in a private staging directory. A byte range
/// selects one compressed member of a vendor archive without fetching every SDK.
pub fn stage_pinned(
    url: &str,
    bytes: u64,
    sha256: &str,
    destination: &Path,
    cancelled: &AtomicBool,
    report: impl Fn(u64),
    offset: Option<u64>,
) -> io::Result<()> {
    let dir = destination
        .parent()
        .ok_or_else(|| io::Error::other("Missing staging folder"))?;
    fetch_range(url, bytes, sha256, dir, cancelled, report, offset)?
        .persist_noclobber(destination)?;
    Ok(())
}

// Reuse a partial only for a complete, pinned large artifact. Copy into a
// new private file so curl never writes through a pre-existing link. The
// entire result, including the prefix, is verified before publication.
fn partial_path(
    stage: &DownloadedTemp,
    bytes: u64,
    hash: &str,
    offset: Option<u64>,
) -> Option<PathBuf> {
    (offset.is_none()
        && bytes >= 64 * 1024 * 1024
        && hash.len() == 64
        && hash.bytes().all(|b| b.is_ascii_hexdigit()))
    .then(|| stage.path().with_file_name(format!("partial-{hash}")))
}

fn copy_partial(
    path: &Path,
    stage: &DownloadedTemp,
    bytes: u64,
    cancelled: &AtomicBool,
) -> io::Result<u64> {
    let metadata = match fs::symlink_metadata(path) {
        Ok(meta) if meta.is_file() && meta.len() > 0 && meta.len() < bytes => meta,
        _ => return Ok(0),
    };
    let mut source = File::open(path)?.take(metadata.len());
    let mut target = stage.reopen()?;
    let mut buffer = vec![0; 256 * 1024];
    loop {
        check_cancelled(cancelled)?;
        let n = source.read(&mut buffer)?;
        if n == 0 {
            break;
        }
        target.write_all(&buffer[..n])?;
    }
    drop(source);
    let _ = fs::remove_file(path);
    Ok(target.metadata()?.len())
}

fn recover_prefix(
    path: &Path,
    stage: &DownloadedTemp,
    cancelled: &AtomicBool,
    copy: impl FnOnce() -> io::Result<u64>,
) -> io::Result<u64> {
    match copy() {
        Ok(length) => Ok(length),
        Err(error) if error.kind() == io::ErrorKind::Interrupted => Err(error),
        Err(_) => {
            check_cancelled(cancelled)?;
            // A stale or unreadable cache entry cannot block a fresh install.
            stage.as_file().set_len(0)?;
            if fs::symlink_metadata(path).is_ok_and(|m| m.is_file()) {
                let _ = fs::remove_file(path);
            }
            Ok(0)
        }
    }
}

fn fetch_range(
    url: &str,
    bytes: u64,
    sha256: &str,
    directory: &Path,
    cancelled: &AtomicBool,
    report_bytes: impl Fn(u64),
    offset: Option<u64>,
) -> io::Result<DownloadedTemp> {
    check_cancelled(cancelled)?;
    let temporary = staged_download(directory)?;
    let partial = partial_path(&temporary, bytes, sha256, offset);
    let resume = match &partial {
        Some(path) => recover_prefix(path, &temporary, cancelled, || {
            copy_partial(path, &temporary, bytes, cancelled)
        })?,
        None => 0,
    };
    let mut command = Command::new(curl_executable());
    command.arg("--disable");
    if resume > 0 {
        command.arg("--continue-at").arg(resume.to_string());
    }
    // Retry transient CDN errors while retaining the same pinned revision and hash.
    if url.starts_with("https://huggingface.co/litert-community/")
        || url.starts_with("https://huggingface.co/FastFlowLM/")
    {
        command.args(["--retry", "2", "--retry-max-time", "180"]);
    }
    if let Some(start) = offset {
        let end = start
            .checked_add(bytes)
            .and_then(|n| n.checked_sub(1))
            .ok_or_else(|| io::Error::other("Invalid range"))?;
        command.arg("--range").arg(format!("{start}-{end}"));
    }
    command
        .args([
            "--fail",
            "--silent",
            "--location",
            "--proto",
            "=https",
            "--proto-redir",
            "=https",
            "--connect-timeout",
            "20",
            "--max-time",
            "1800",
            "--max-filesize",
        ])
        .arg(bytes.to_string())
        .arg("--output")
        .arg(temporary.path())
        .arg(url)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .stdout(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x0800_0000);
    }
    let mut child = command.spawn()?;
    let result = loop {
        if let Err(error) = check_cancelled(cancelled) {
            break Err(error);
        }
        let count = match temporary.as_file().metadata() {
            Ok(metadata) => metadata.len(),
            Err(error) => break Err(error),
        };
        report_bytes(count.min(bytes));
        if count > bytes {
            break Err(io::Error::other("The download exceeded its pinned size."));
        }
        match child.try_wait() {
            Ok(Some(status)) if status.success() => break Ok(()),
            Ok(Some(status)) => {
                let kind = match status.code() {
                    Some(5 | 6) => io::ErrorKind::HostUnreachable,
                    Some(7) => io::ErrorKind::ConnectionRefused,
                    Some(28) => io::ErrorKind::TimedOut,
                    _ => io::ErrorKind::Other,
                };
                break Err(io::Error::new(
                    kind,
                    format!("Model download failed with {status}."),
                ));
            }
            Ok(None) => thread::sleep(Duration::from_millis(100)),
            Err(error) => break Err(error),
        }
    };
    if let Err(error) = result {
        let _ = child.kill();
        let _ = child.wait();
        if let Some(path) = partial
            && let Ok(meta) = temporary.as_file().metadata()
            && meta.len() > resume
            && meta.len() < bytes
        {
            // A concurrent transfer may already have saved its prefix.
            let _ = temporary.persist_noclobber(path);
        }
        return Err(error);
    }

    let mut contents = temporary.reopen()?;
    verify_contents(&mut contents, bytes, sha256, cancelled)?;
    report_bytes(bytes);
    check_cancelled(cancelled)?;
    contents.sync_all()?;
    Ok(temporary)
}

pub(crate) fn curl_executable() -> PathBuf {
    #[cfg(windows)]
    if let Some(directory) = std::env::var_os("SystemRoot") {
        return PathBuf::from(directory).join("System32/curl.exe");
    }
    #[cfg(target_os = "macos")]
    return PathBuf::from("/usr/bin/curl");
    #[cfg(not(target_os = "macos"))]
    PathBuf::from(if cfg!(windows) { "curl.exe" } else { "curl" })
}

pub(crate) fn check_cancelled(cancelled: &AtomicBool) -> io::Result<()> {
    if cancelled.load(Ordering::Relaxed) {
        return Err(io::Error::new(
            io::ErrorKind::Interrupted,
            "Model download cancelled.",
        ));
    }
    Ok(())
}

pub(crate) fn verify_contents(
    file: &mut File,
    bytes: u64,
    sha256: &str,
    cancelled: &AtomicBool,
) -> io::Result<()> {
    verify_contents_with_progress(file, bytes, sha256, cancelled, None)
}

pub(crate) fn verify_contents_with_progress(
    file: &mut File,
    bytes: u64,
    sha256: &str,
    cancelled: &AtomicBool,
    received: Option<&AtomicU64>,
) -> io::Result<()> {
    if file.metadata()?.len() != bytes {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "The model file does not match the catalog size.",
        ));
    }
    let mut digest = Sha256::new();
    let mut buffer = [0; 65536];
    let mut read_bytes = 0u64;
    loop {
        check_cancelled(cancelled)?;
        let count = file.read(&mut buffer)?;
        if count == 0 {
            break;
        }
        read_bytes += count as u64;
        digest.update(&buffer[..count]);
        if let Some(received) = received {
            received.store(read_bytes.min(bytes), Ordering::Relaxed);
        }
    }
    if !hex::encode(digest.finalize()).eq_ignore_ascii_case(sha256) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "The model file failed checksum verification.",
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Seek, Write};

    #[test]
    fn rejects_same_size_wrong_model_contents() {
        let cancelled = AtomicBool::new(false);
        let mut file = tempfile::tempfile().unwrap();
        file.write_all(b"wrong").unwrap();
        file.rewind().unwrap();
        let correct = hex::encode(Sha256::digest(b"right"));
        assert_eq!(
            verify_contents(&mut file, 5, &correct, &cancelled)
                .unwrap_err()
                .kind(),
            io::ErrorKind::InvalidData
        );
    }
}
