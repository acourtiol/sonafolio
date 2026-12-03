use crate::catalog::{
    Artifact, AssistantModel, EmbeddingModel, Family, ModelCandidate, artifacts, parakeet_artifacts,
};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File},
    io::{self, Read},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::atomic::{AtomicBool, AtomicU64, Ordering},
    thread,
    time::Duration,
};

/// Download a catalog model to the chosen folder and publish it only after verification.
pub fn download_model(
    model: &ModelCandidate,
    cancelled: &AtomicBool,
    received: &AtomicU64,
) -> io::Result<()> {
    if model.family == Family::Parakeet {
        let directory = model.path.parent().ok_or_else(|| {
            io::Error::new(io::ErrorKind::InvalidInput, "Choose a model folder first.")
        })?;
        let mut completed = 0;
        for artifact in parakeet_artifacts() {
            download_artifact(
                &directory.join(&artifact.file),
                artifact,
                cancelled,
                |bytes| {
                    received.store(completed + bytes, Ordering::Relaxed);
                },
            )?;
            completed += artifact.bytes;
        }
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
    })
}

pub(crate) fn verify_parakeet(directory: &Path, cancelled: &AtomicBool) -> io::Result<()> {
    for artifact in parakeet_artifacts() {
        let filename = Path::new(&artifact.file)
            .file_name()
            .expect("a Parakeet component has a file name");
        let path = directory.join(filename);
        File::open(path)
            .and_then(|mut file| {
                verify_contents(&mut file, artifact.bytes, &artifact.sha256, cancelled)
            })
            .map_err(|error| {
                io::Error::new(
                    error.kind(),
                    format!(
                        "Parakeet model file {}: {error}",
                        filename.to_string_lossy()
                    ),
                )
            })?;
    }
    Ok(())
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

/// Verify an existing local embedding asset before using it for notebook search.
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
) -> io::Result<tempfile::NamedTempFile> {
    fetch_to_temp(url, bytes, sha256, directory, cancelled, |count| {
        received.store(count, Ordering::Relaxed);
    })
}

fn fetch_to_temp(
    url: &str,
    bytes: u64,
    sha256: &str,
    directory: &Path,
    cancelled: &AtomicBool,
    report_bytes: impl Fn(u64),
) -> io::Result<tempfile::NamedTempFile> {
    check_cancelled(cancelled)?;
    let temporary = tempfile::Builder::new()
        .prefix(".download-")
        .tempfile_in(directory)?;
    let mut command = Command::new(curl_executable());
    command
        .args([
            "--disable",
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
                break Err(io::Error::other(format!(
                    "Model download failed with {status}."
                )));
            }
            Ok(None) => thread::sleep(Duration::from_millis(100)),
            Err(error) => break Err(error),
        }
    };
    if let Err(error) = result {
        let _ = child.kill();
        let _ = child.wait();
        return Err(error);
    }

    let mut contents = temporary.reopen()?;
    verify_contents(&mut contents, bytes, sha256, cancelled)?;
    report_bytes(bytes);
    check_cancelled(cancelled)?;
    contents.sync_all()?;
    Ok(temporary)
}

fn curl_executable() -> PathBuf {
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
    if !format!("{:x}", digest.finalize()).eq_ignore_ascii_case(sha256) {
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
        let correct = format!("{:x}", Sha256::digest(b"right"));
        assert_eq!(
            verify_contents(&mut file, 5, &correct, &cancelled)
                .unwrap_err()
                .kind(),
            io::ErrorKind::InvalidData
        );
    }
}
