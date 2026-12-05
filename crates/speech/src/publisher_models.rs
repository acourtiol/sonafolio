//! Immutable upgrades for catalog Whisper weights. The previous weights stay
//! available for an accelerator that needs the original paired model.
use crate::{
    catalog::Artifact,
    download::{check_cancelled, curl_executable, download_to_temp, verify_contents},
    model_storage::guard_links,
};
use serde::{Deserialize, Serialize};
use std::{
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::atomic::{AtomicBool, AtomicU64},
    thread,
    time::Duration,
};

#[derive(Clone, Debug, Deserialize, Serialize)]
pub(crate) struct ModelRevision {
    pub revision: String,
    pub sha256: String,
    pub bytes: u64,
}

#[derive(Deserialize)]
struct HubModel {
    sha: String,
    siblings: Vec<HubFile>,
}

#[derive(Deserialize)]
struct HubFile {
    rfilename: String,
    lfs: Option<Lfs>,
}

#[derive(Deserialize)]
struct Lfs {
    sha256: String,
    size: u64,
}

fn source(artifact: &Artifact) -> Option<(&str, &str, &str)> {
    let path = artifact.url.strip_prefix("https://huggingface.co/")?;
    let (repo, file) = path.split_once("/resolve/")?;
    let (owner, name) = repo.split_once('/')?;
    let (revision, filename) = file.split_once('/')?;
    let safe_segment = |part: &str| {
        !part.is_empty()
            && !matches!(part, "." | "..")
            && part
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
    };
    (safe_segment(owner)
        && safe_segment(name)
        && safe_segment(filename)
        && safe_segment(&artifact.id)
        && hex_len(revision, 40)
        && filename == artifact.file
        && filename.ends_with(".bin"))
    .then_some((repo, revision, filename))
}

fn hex_len(data: &str, len: usize) -> bool {
    data.len() == len
        && data
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

fn valid(revision: &ModelRevision, artifact: &Artifact) -> bool {
    hex_len(&revision.revision, 40)
        && hex_len(&revision.sha256, 64)
        && revision.bytes >= 48
        && revision.bytes <= artifact.bytes.saturating_mul(2)
}

fn managed_root(directory: &Path, artifact: &Artifact) -> Option<PathBuf> {
    source(artifact)?;
    Some(directory.join(".sonafolio-models").join(&artifact.id))
}

/// Include only paths matching the catalog asset in the removal inventory.
pub(crate) fn installed_paths(directory: &Path, artifact: &Artifact) -> io::Result<Vec<PathBuf>> {
    let Some(root) = managed_root(directory, artifact) else {
        return Ok(Vec::new());
    };
    guard_links(&root)?;
    let entries = match fs::read_dir(&root) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error),
    };
    let mut paths = vec![root.join("active.json")];
    for entry in entries {
        let entry = entry?;
        if entry
            .file_name()
            .to_str()
            .is_some_and(|name| hex_len(name, 40))
        {
            paths.push(entry.path().join(&artifact.file));
        }
    }
    paths.sort_unstable();
    Ok(paths)
}

pub(crate) fn installed(directory: &Path, artifact: &Artifact) -> Option<(PathBuf, ModelRevision)> {
    let root = managed_root(directory, artifact)?;
    let receipt = root.join("active.json");
    guard_links(&receipt).ok()?;
    let file = File::open(receipt).ok()?;
    let revision: ModelRevision = serde_json::from_reader(file.take(2048)).ok()?;
    if !valid(&revision, artifact) {
        return None;
    }
    let path = root.join(&revision.revision).join(&artifact.file);
    guard_links(&path).ok()?;
    let metadata = fs::symlink_metadata(&path).ok()?;
    (metadata.is_file() && metadata.len() == revision.bytes).then_some((path, revision))
}

/// Inspect the exact catalog filename at the publisher, then load the candidate
/// through the supplied local inference probe before making it visible.
pub(crate) fn refresh(
    directory: &Path,
    artifact: &Artifact,
    cancel: &AtomicBool,
    received: &AtomicU64,
    qualify: impl FnOnce(&Path) -> io::Result<()>,
) -> io::Result<bool> {
    let (repo, baseline_revision, filename) = source(artifact)
        .ok_or_else(|| io::Error::other("This model has no publisher revision channel."))?;
    check_cancelled(cancel)?;
    let root = managed_root(directory, artifact).unwrap();
    guard_links(&root)?;
    fs::create_dir_all(&root)?;
    let lock_path = root.join(".lock");
    guard_links(&lock_path)?;
    let lock = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(lock_path)?;
    lock.try_lock().map_err(io::Error::other)?;
    let metadata = tempfile::NamedTempFile::new_in(&root)?;
    let mut command = Command::new(curl_executable());
    command
        .args([
            "--disable",
            "--fail",
            "--silent",
            "--proto",
            "=https",
            "--connect-timeout",
            "8",
            "--max-time",
            "25",
            "--max-filesize",
            "2097152",
            "--output",
        ])
        .arg(metadata.path())
        .arg(format!(
            "https://huggingface.co/api/models/{repo}?blobs=true"
        ))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x0800_0000);
    }
    let mut worker = command.spawn()?;
    let status = loop {
        if let Err(error) = check_cancelled(cancel) {
            let _ = worker.kill();
            let _ = worker.wait();
            return Err(error);
        }
        match worker.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => thread::sleep(Duration::from_millis(100)),
            Err(error) => {
                let _ = worker.kill();
                let _ = worker.wait();
                return Err(error);
            }
        }
    };
    if !status.success() {
        return Err(io::Error::other("Could not check the model publisher."));
    }
    let index: HubModel = serde_json::from_reader(metadata.reopen()?.take(2 * 1024 * 1024))
        .map_err(io::Error::other)?;
    let pin = index
        .siblings
        .into_iter()
        .find(|f| f.rfilename == filename)
        .and_then(|f| f.lfs)
        .ok_or_else(|| io::Error::other("The publisher did not provide a model digest."))?;
    let revision = ModelRevision {
        revision: index.sha,
        sha256: pin.sha256,
        bytes: pin.size,
    };
    if !valid(&revision, artifact) {
        return Err(io::Error::other(
            "The publisher returned an invalid model revision.",
        ));
    }
    if revision.revision == baseline_revision
        || revision.sha256 == artifact.sha256
        || installed(directory, artifact)
            .is_some_and(|(_, current)| current.sha256 == revision.sha256)
    {
        return Ok(false);
    }
    let baseline = directory.join(filename);
    guard_links(&baseline)?;
    let mut baseline_header = [0; 48];
    verify_contents(
        &mut File::open(&baseline)?,
        artifact.bytes,
        &artifact.sha256,
        cancel,
    )?;
    File::open(&baseline)?.read_exact(&mut baseline_header)?;
    let version = root.join(&revision.revision);
    guard_links(&version)?;
    fs::create_dir_all(&version)?;
    let target = version.join(filename);
    guard_links(&target)?;
    let url = format!(
        "https://huggingface.co/{repo}/resolve/{}/{filename}",
        revision.revision
    );
    if target.try_exists()? {
        let mut existing = File::open(&target)?;
        verify_contents(&mut existing, revision.bytes, &revision.sha256, cancel)?;
        let mut header = [0; 48];
        File::open(&target)?.read_exact(&mut header)?;
        if header != baseline_header {
            return Err(io::Error::other(
                "The publisher model changed its Whisper format or dimensions.",
            ));
        }
        qualify(&target)?;
    } else {
        let temporary = download_to_temp(
            &url,
            revision.bytes,
            &revision.sha256,
            &version,
            cancel,
            received,
        )?;
        let mut header = [0; 48];
        temporary.reopen()?.read_exact(&mut header)?;
        if header != baseline_header {
            return Err(io::Error::other(
                "The publisher model changed its Whisper format or dimensions.",
            ));
        }
        qualify(temporary.path())?;
        check_cancelled(cancel)?;
        temporary.as_file().sync_all()?;
        temporary
            .persist_noclobber(&target)
            .map_err(|error| error.error)?;
    }
    check_cancelled(cancel)?;
    let mut receipt = tempfile::NamedTempFile::new_in(&root)?;
    serde_json::to_writer(&mut receipt, &revision).map_err(io::Error::other)?;
    receipt.flush()?;
    receipt.as_file().sync_all()?;
    guard_links(&root.join("active.json"))?;
    receipt
        .persist(root.join("active.json"))
        .map_err(|error| error.error)?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::catalog::artifacts;

    #[test]
    fn only_a_complete_active_receipt_exposes_a_revision() {
        let directory = tempfile::tempdir().unwrap();
        let directory = directory.path().canonicalize().unwrap();
        let artifact = artifacts().iter().find(|a| a.id == "whisper-base").unwrap();
        let root = managed_root(&directory, artifact).unwrap();
        let revision = ModelRevision {
            revision: "a".repeat(40),
            sha256: "b".repeat(64),
            bytes: 48,
        };
        let version = root.join(&revision.revision);
        fs::create_dir_all(&version).unwrap();
        let path = version.join(&artifact.file);
        fs::write(&path, [0; 48]).unwrap();
        assert!(installed(&directory, artifact).is_none());
        let receipt = root.join("active.json");
        serde_json::to_writer(File::create(&receipt).unwrap(), &revision).unwrap();
        assert_eq!(installed(&directory, artifact).unwrap().0, path);
        fs::write(&path, [0; 32]).unwrap();
        assert!(installed(&directory, artifact).is_none());
    }

    #[test]
    fn publisher_revision_keeps_the_exact_catalog_file_and_bounds_metadata() {
        let artifact = artifacts().iter().find(|a| a.id == "whisper-base").unwrap();
        let (repo, _, filename) = source(artifact).unwrap();
        assert_eq!(repo, "ggerganov/whisper.cpp");
        assert_eq!(filename, "ggml-base-q8_0.bin");
        let mut revision = ModelRevision {
            revision: "a".repeat(40),
            sha256: "b".repeat(64),
            bytes: artifact.bytes,
        };
        assert!(valid(&revision, artifact));
        revision.revision = "../active.json".into();
        assert!(!valid(&revision, artifact));
    }
}
