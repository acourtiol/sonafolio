//! Intel OpenVINO Whisper runtime discovery and pinned model provisioning.
use crate::{
    catalog::{self, Family},
    download,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File},
    io::{self, Read},
    path::{Component, Path, PathBuf},
    process::{Command, Stdio},
    sync::atomic::{AtomicBool, AtomicU64, Ordering},
    time::Duration,
};

const MODELS: &str = include_str!("../../../build/OpenVinoModels.json");
const MAX_PROBE_OUTPUT: usize = 64 * 1024;
const PROBE_TIMEOUT: Duration = Duration::from_secs(15);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum OpenVinoDevice {
    Npu,
    Gpu,
}

impl OpenVinoDevice {
    pub const fn argument(self) -> &'static str {
        match self {
            Self::Npu => "NPU",
            Self::Gpu => "GPU",
        }
    }

    pub const fn backend(self) -> &'static str {
        match self {
            Self::Npu => "npu",
            Self::Gpu => "openvino-gpu",
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProbeResult {
    pub devices: Vec<String>,
    #[serde(default)]
    pub runtime: String,
    #[serde(default)]
    pub device_details: Vec<ProbeDevice>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct ProbeDevice {
    device: String,
    id: String,
    name: String,
    #[serde(default)]
    driver: Option<String>,
}

#[derive(Deserialize, Serialize)]
pub struct QualifiedDevices {
    reported: Vec<String>,
    details: Vec<ProbeDevice>,
    passed: Vec<String>,
}

impl QualifiedDevices {
    pub fn from_probe(probe: ProbeResult, passed: Vec<String>) -> Self {
        Self {
            reported: probe.devices,
            details: probe.device_details,
            passed,
        }
    }

    pub fn matching(self, probe: &ProbeResult) -> Option<Vec<String>> {
        (self.reported == probe.devices && self.details == probe.device_details)
            .then_some(self.passed)
    }
}

#[derive(Deserialize)]
struct Manifest {
    models: Vec<ModelEntry>,
}

#[derive(Deserialize)]
struct ModelEntry {
    family: String,
    directory: String,
    files: Vec<ModelFile>,
}

#[derive(Deserialize)]
struct ModelFile {
    file: String,
    url: String,
    sha256: String,
    bytes: u64,
}

fn manifest() -> &'static Manifest {
    static MANIFEST: std::sync::OnceLock<Manifest> = std::sync::OnceLock::new();
    MANIFEST.get_or_init(|| serde_json::from_str(MODELS).expect("OpenVINO model manifest is valid"))
}

/// Pick the matching OpenVINO export beside the ordinary Whisper weights.
pub fn model_directory(weights: &Path) -> io::Result<PathBuf> {
    let manifest_family = model_name(weights)?;
    let parent = weights
        .parent()
        .filter(|path| path.is_absolute())
        .ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                "Choose an absolute Whisper model path first.",
            )
        })?;
    let entry = entry(manifest_family)?;
    validate_component(&entry.directory)?;
    Ok(parent.join(&entry.directory))
}

pub fn model_name(weights: &Path) -> io::Result<&'static str> {
    catalog::model_family(weights)
        .and_then(Family::openvino_name)
        .ok_or_else(unsupported_family)
}

pub fn model_download_bytes(weights: &Path) -> io::Result<u64> {
    let family = entry_for_path(&model_directory(weights)?)?;
    let mut total = 0u64;
    for file in &family.files {
        validate_file(file)?;
        total = total.saturating_add(file.bytes);
    }
    Ok(total)
}

pub fn model_is_installed(weights: &Path) -> bool {
    let Ok(directory) = model_directory(weights) else {
        return false;
    };
    let Ok(entry) = entry_for_path(&directory) else {
        return false;
    };
    entry
        .files
        .iter()
        .all(|file| valid_file_size(&directory.join(&file.file), file.bytes))
}

/// Download only missing exports. Existing files are verified and never overwritten.
pub fn verify_local_model(weights: &Path, cancelled: &AtomicBool) -> io::Result<()> {
    let directory = model_directory(weights)?;
    for artifact in &entry_for_path(&directory)?.files {
        check_cancelled(cancelled)?;
        validate_file(artifact)?;
        verify_file(&directory.join(&artifact.file), artifact, cancelled)?;
    }
    Ok(())
}

pub fn download_model(
    weights: &Path,
    initial_completed: u64,
    cancelled: &AtomicBool,
    received: &AtomicU64,
) -> io::Result<PathBuf> {
    let directory = model_directory(weights)?;
    let entry = entry_for_path(&directory)?;
    fs::create_dir_all(&directory)?;
    let mut completed = initial_completed;
    for artifact in &entry.files {
        check_cancelled(cancelled)?;
        validate_file(artifact)?;
        let path = directory.join(&artifact.file);
        if path.exists() {
            verify_file(&path, artifact, cancelled)?;
            completed = completed.saturating_add(artifact.bytes);
            received.store(completed, Ordering::Relaxed);
            continue;
        }
        let parent = path
            .parent()
            .ok_or_else(|| invalid_manifest("Invalid OpenVINO model path."))?;
        let staged = download::download_to_temp_with_offset(
            &artifact.url,
            artifact.bytes,
            &artifact.sha256,
            parent,
            completed,
            cancelled,
            received,
        )?;
        check_cancelled(cancelled)?;
        match staged.persist_noclobber(&path) {
            Ok(_) => {}
            Err(error) if error.error.kind() == io::ErrorKind::AlreadyExists => {
                verify_file(&path, artifact, cancelled)?;
            }
            Err(error) => return Err(error.error),
        }
        completed = completed.saturating_add(artifact.bytes);
        received.store(completed, Ordering::Relaxed);
    }
    Ok(directory)
}

pub fn probe(python: &Path) -> io::Result<ProbeResult> {
    let mut command = command(python)?;
    command
        .arg("--probe")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let output = crate::runtime_tools::probe_output(&mut command, PROBE_TIMEOUT, MAX_PROBE_OUTPUT)?;
    if !output.status.success() {
        return Err(io::Error::other(format!(
            "OpenVINO device probe failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        )));
    }
    parse_probe(&output.stdout)
}

/// Build an isolated invocation of the pinned OpenVINO adapter.
pub(crate) fn command(python: &Path) -> io::Result<Command> {
    let script = python
        .parent()
        .filter(|path| path.is_absolute())
        .ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                "OpenVINO Python path must be absolute.",
            )
        })?
        .join("sonafolio_openvino.py");
    if !python.is_file() || !script.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            "The bundled Intel OpenVINO runtime is unavailable.",
        ));
    }
    let mut command = Command::new(python);
    command.args(["-I", "-B"]).arg(script);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x0800_0000);
    }
    Ok(command)
}

fn parse_probe(bytes: &[u8]) -> io::Result<ProbeResult> {
    let result: ProbeResult = serde_json::from_slice(bytes).map_err(|error| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            format!("OpenVINO probe returned invalid JSON: {error}"),
        )
    })?;
    if result.runtime != "openvino"
        || result
            .devices
            .iter()
            .any(|device| !matches!(device.as_str(), "GPU" | "NPU"))
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "OpenVINO probe returned an unsupported device list.",
        ));
    }
    Ok(result)
}

fn entry(family: &str) -> io::Result<&'static ModelEntry> {
    manifest()
        .models
        .iter()
        .find(|model| model.family == family)
        .ok_or_else(unsupported_family)
}

fn entry_for_path(directory: &Path) -> io::Result<&'static ModelEntry> {
    let name = directory
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(unsupported_family)?;
    manifest()
        .models
        .iter()
        .find(|model| model.directory == name)
        .ok_or_else(unsupported_family)
}

fn validate_file(file: &ModelFile) -> io::Result<()> {
    validate_component(&file.file)?;
    if !file.url.starts_with("https://")
        || file.bytes == 0
        || file.sha256.len() != 64
        || !file.sha256.bytes().all(|b| b.is_ascii_hexdigit())
    {
        return Err(invalid_manifest(
            "OpenVINO model manifest contains an invalid artifact.",
        ));
    }
    Ok(())
}

fn validate_component(name: &str) -> io::Result<()> {
    let mut components = Path::new(name).components();
    if name.is_empty()
        || !matches!(components.next(), Some(Component::Normal(_)))
        || components.next().is_some()
    {
        return Err(invalid_manifest(
            "OpenVINO model manifest contains an unsafe path.",
        ));
    }
    Ok(())
}

fn valid_file_size(path: &Path, bytes: u64) -> bool {
    fs::symlink_metadata(path).is_ok_and(|metadata| metadata.is_file() && metadata.len() == bytes)
}

fn verify_file(path: &Path, artifact: &ModelFile, cancelled: &AtomicBool) -> io::Result<()> {
    let metadata = fs::symlink_metadata(path)?;
    if !metadata.is_file() || metadata.len() != artifact.bytes {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!(
                "OpenVINO model file {} has an unexpected size.",
                artifact.file
            ),
        ));
    }
    let mut file = File::open(path)?;
    let mut digest = Sha256::new();
    let mut buffer = [0u8; 128 * 1024];
    loop {
        check_cancelled(cancelled)?;
        let count = file.read(&mut buffer)?;
        if count == 0 {
            break;
        }
        digest.update(&buffer[..count]);
    }
    if hex::encode(digest.finalize()) != artifact.sha256 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!(
                "OpenVINO model file {} failed integrity verification.",
                artifact.file
            ),
        ));
    }
    Ok(())
}

fn check_cancelled(cancelled: &AtomicBool) -> io::Result<()> {
    if cancelled.load(Ordering::Relaxed) {
        Err(io::Error::new(
            io::ErrorKind::Interrupted,
            "OpenVINO model download was cancelled.",
        ))
    } else {
        Ok(())
    }
}

fn unsupported_family() -> io::Error {
    io::Error::new(
        io::ErrorKind::Unsupported,
        "OpenVINO supports Whisper Base and Small models.",
    )
}

fn invalid_manifest(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn probes_only_accept_explicit_openvino_devices() {
        let probe =
            parse_probe(br#"{"runtime":"openvino","devices":["NPU","GPU"],"deviceDetails":[]}"#)
                .unwrap();
        assert_eq!(probe.devices, ["NPU", "GPU"]);
        assert_eq!(probe.runtime, "openvino");
        assert!(parse_probe(br#"{"runtime":"openvino","devices":["CPU"]}"#).is_err());
        assert!(parse_probe(br#"{"runtime":"other","devices":["GPU"]}"#).is_err());
    }

    #[test]
    fn adapter_command_rejects_missing_or_relative_runtime_paths() {
        assert_eq!(
            command(Path::new("python")).unwrap_err().kind(),
            io::ErrorKind::InvalidInput
        );
        let directory = tempfile::tempdir().unwrap();
        let python = directory.path().join("python");
        fs::write(&python, "#!/bin/sh\nexit 0\n").unwrap();
        assert_eq!(
            command(&python).unwrap_err().kind(),
            io::ErrorKind::NotFound
        );
        fs::write(
            directory.path().join("sonafolio_openvino.py"),
            "# adapter\n",
        )
        .unwrap();
        let command = command(&python).unwrap();
        assert_eq!(command.get_program(), python.as_os_str());
    }

    #[test]
    fn model_directory_resolves_only_the_pinned_base_and_small_families() {
        let directory = tempfile::tempdir().unwrap();
        let base = directory.path().join("ggml-base-q8_0.bin");
        let small = directory.path().join("ggml-small-q8_0.bin");
        let turbo = directory.path().join("ggml-large-v3-turbo.bin");
        assert_eq!(model_name(&base).unwrap(), "base");
        assert_eq!(
            model_directory(&base).unwrap(),
            directory.path().join("openvino-whisper-base-fp16")
        );
        assert_eq!(model_name(&small).unwrap(), "small");
        assert_eq!(
            model_directory(&small).unwrap(),
            directory.path().join("openvino-whisper-small-fp16")
        );
        assert_eq!(
            model_directory(&turbo).unwrap_err().kind(),
            io::ErrorKind::Unsupported
        );
        assert!(model_download_bytes(&base).unwrap() > 0);
    }

    #[cfg(unix)]
    #[test]
    fn transcription_requires_the_explicit_openvino_device_marker() {
        use crate::{Configuration, Runtime, transcribe};
        use std::{os::unix::fs::PermissionsExt, time::Duration};

        let root = tempfile::tempdir().unwrap();
        let weights = root.path().join("ggml-base-q8_0.bin");
        let model = model_directory(&weights).unwrap();
        fs::create_dir_all(&model).unwrap();
        for artifact in &entry("base").unwrap().files {
            let path = model.join(&artifact.file);
            File::create(path).unwrap().set_len(artifact.bytes).unwrap();
        }
        let runtime = root.path().join("python");
        let args = root.path().join("args.txt");
        fs::write(
            &runtime,
            format!(
                "#!/bin/sh\nprintf '%s\\n' \"$@\" > '{}'\noutput=''\nwhile [ \"$#\" -gt 0 ]; do if [ \"$1\" = '--output' ]; then shift; output=$1; fi; shift; done\nprintf '%s' '{{\"transcription\":[{{\"text\":\"fixture transcript\",\"offsets\":{{\"from\":100,\"to\":700}}}}],\"result\":{{\"language\":\"en\"}}}}' > \"$output\"\necho 'sonafolio-openvino: executed on NPU' >&2\n",
                args.display()
            ),
        )
        .unwrap();
        fs::set_permissions(&runtime, fs::Permissions::from_mode(0o755)).unwrap();
        fs::write(
            runtime.with_file_name("sonafolio_openvino.py"),
            "# test adapter\n",
        )
        .unwrap();
        let wav = root.path().join("fixture.wav");
        fs::write(&wav, []).unwrap();
        let configuration = Configuration {
            executable: runtime,
            model: weights,
            language: Some("en".into()),
            prompt: Some("Sonafolio".into()),
            runtime: Runtime::WhisperOpenVino {
                device: OpenVinoDevice::Npu,
            },
            fallbacks: Vec::new(),
            timeout: Duration::from_secs(5),
        };
        let transcript = transcribe(&configuration, &wav).unwrap();
        assert_eq!(transcript.backend, "npu");
        assert_eq!(transcript.model, "base");
        assert_eq!(transcript.segments[0].start_ms, 100);
        let args = fs::read_to_string(args).unwrap();
        assert!(args.contains("--device\nNPU\n"));
        assert!(args.contains("--language\nen\n"));
        assert!(args.contains("--prompt\nSonafolio\n"));
    }
}
