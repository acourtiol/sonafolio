//! Portable FastFlowLM Whisper runtime for a qualified AMD XDNA2 NPU.
//!
//! The official runtime exposes Whisper through an HTTP server rather than a
//! one-shot CLI. Sonafolio therefore owns a private child process, binds it to
//! an app-selected loopback port, and verifies the owner of the exact accepted
//! TCP connection before writing any request bytes.

pub mod assistant;
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
mod linux_npu;
pub mod pilot;

use super::{Compute, RuntimeAsset};
#[cfg(any(
    all(target_os = "windows", target_arch = "x86_64"),
    all(target_os = "linux", target_arch = "x86_64"),
    test
))]
use crate::download::check_cancelled;
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
use crate::download::download_to_temp;
#[cfg(any(
    all(target_os = "windows", target_arch = "x86_64"),
    all(target_os = "linux", target_arch = "x86_64")
))]
use crate::download::download_to_temp_with_offset;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
#[cfg(any(
    all(target_os = "windows", target_arch = "x86_64"),
    all(target_os = "linux", target_arch = "x86_64")
))]
use std::sync::atomic::Ordering;
#[cfg(any(
    all(target_os = "windows", target_arch = "x86_64"),
    all(target_os = "linux", target_arch = "x86_64"),
    test
))]
use std::{
    collections::HashSet,
    fs::{self, OpenOptions},
    io::Write,
};
use std::{
    fs::File,
    io::{self, Read},
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, AtomicU64},
};

const EXECUTABLE: &str = if cfg!(all(target_os = "linux", target_arch = "x86_64")) {
    "flm"
} else {
    "flm.exe"
};
pub const VERSION: &str = "1.0.17";
#[cfg(all(target_os = "windows", target_arch = "x86_64"))]
const ARCHIVE: &str = "fastflowlm_1.0.17_windows_amd64.zip";
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
const ARCHIVE: &str = "fastflowlm_1.0.17_linux.tar.gz";
#[cfg(not(any(
    all(target_os = "windows", target_arch = "x86_64"),
    all(target_os = "linux", target_arch = "x86_64")
)))]
const ARCHIVE: &str = "fastflowlm_1.0.17_windows_amd64.zip";
#[cfg(all(target_os = "windows", target_arch = "x86_64"))]
const ARCHIVE_BYTES: u64 = 67_482_834;
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
const ARCHIVE_BYTES: u64 = 79_314_981;
#[cfg(not(any(
    all(target_os = "windows", target_arch = "x86_64"),
    all(target_os = "linux", target_arch = "x86_64")
)))]
const ARCHIVE_BYTES: u64 = 67_482_834;
#[cfg(all(target_os = "windows", target_arch = "x86_64"))]
const ARCHIVE_SHA256: &str = "1cfa27b8663189ec5f3e51fef097b007dc8401fed9a3e6db4c1a86eb9b6f7ec5";
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
const ARCHIVE_SHA256: &str = "476fb9b4c6ad3c24f318424fb8769ba1fac0da155e4239d31928c1c013b27045";
#[cfg(not(any(
    all(target_os = "windows", target_arch = "x86_64"),
    all(target_os = "linux", target_arch = "x86_64")
)))]
const ARCHIVE_SHA256: &str = "1cfa27b8663189ec5f3e51fef097b007dc8401fed9a3e6db4c1a86eb9b6f7ec5";
#[cfg(all(target_os = "windows", target_arch = "x86_64"))]
const ARCHIVE_URL: &str = "https://github.com/ROCm/FastFlowLM/releases/download/v1.0.17/fastflowlm_1.0.17_windows_amd64.zip";
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
const ARCHIVE_URL: &str =
    "https://github.com/ROCm/FastFlowLM/releases/download/v1.0.17/fastflowlm_1.0.17_linux.tar.gz";
#[cfg(not(any(
    all(target_os = "windows", target_arch = "x86_64"),
    all(target_os = "linux", target_arch = "x86_64")
)))]
const ARCHIVE_URL: &str = "https://github.com/ROCm/FastFlowLM/releases/download/v1.0.17/fastflowlm_1.0.17_windows_amd64.zip";
pub const MODEL_REVISION: &str = "611f2e150c4d61fc52780c17cd2f1d2c1675fd74";
const MODEL_NAME: &str = "Whisper-V3-Turbo-NPU2";
const MODEL_BYTES: u64 = 653_190_847;
#[cfg(any(
    all(target_os = "windows", target_arch = "x86_64"),
    all(test, not(all(target_os = "linux", target_arch = "x86_64")))
))]
const MAX_ARCHIVE_BYTES: u64 = 256 * 1024 * 1024;
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
const MAX_ARCHIVE_BYTES: u64 = 2 * 1024 * 1024 * 1024;
#[cfg(any(
    all(target_os = "windows", target_arch = "x86_64"),
    all(target_os = "linux", target_arch = "x86_64"),
    test
))]
const MAX_ARCHIVE_MEMBERS: usize = 1024;
const MANIFEST: &str = "sonafolio-fastflowlm.json";
#[cfg(any(all(any(windows, target_os = "linux"), target_arch = "x86_64"), test))]
const UPDATED_RUNTIME_RECEIPT: &str = ".sonafolio-fastflowlm-runtime.json";
#[cfg(any(
    all(target_os = "windows", target_arch = "x86_64"),
    all(target_os = "linux", target_arch = "x86_64"),
    test
))]
const MODEL_FILES: [ModelFile; 5] = [
    ModelFile {
        name: "README.md",
        bytes: 21_202,
        sha256: "4a96a1187b343fee279740ffad1278bfdf6c176dcf072d4f70f99ae671f9ecc6",
    },
    ModelFile {
        name: "config.json",
        bytes: 1_283,
        sha256: "54481b3c31d2fc953ed383ec5670109bb4cbcaf1892e73ba568cbd23583688aa",
    },
    ModelFile {
        name: "tokenizer.json",
        bytes: 2_710_337,
        sha256: "297b13372ac43916285644fb9687add3cc62ee2a1adb60da3dc25cc94c1871fd",
    },
    ModelFile {
        name: "tokenizer_config.json",
        bytes: 282_897,
        sha256: "c5486679eb96d17356cc53c6c3533009cc151d0015075f2eef482dfe8484c863",
    },
    ModelFile {
        name: "model.q4nx",
        bytes: 650_175_128,
        sha256: "8fb97604bf5762ee26efa696cfc9eb70724110358c7b4ca628a7973bf8a16291",
    },
];

#[cfg(any(
    all(target_os = "windows", target_arch = "x86_64"),
    all(target_os = "linux", target_arch = "x86_64"),
    test
))]
#[derive(Debug, Copy, Clone)]
pub struct ModelFile {
    name: &'static str,
    bytes: u64,
    sha256: &'static str,
}

pub const ASSET: RuntimeAsset = RuntimeAsset {
    backend: Compute::FastFlowLmNpu,
    version: VERSION,
    // Include the verified Whisper model in onboarding's total download estimate.
    bytes: ARCHIVE_BYTES + MODEL_BYTES,
    archive: ARCHIVE,
    sha256: ARCHIVE_SHA256,
    url: ARCHIVE_URL,
};

/// Fields from the pinned publisher's `flm validate --json` contract.
#[derive(Debug, Deserialize)]
pub struct DeviceValidation {
    pub amd_device_found: bool,
    #[serde(default)]
    pub npu_driver_ok: bool,
    pub npu_platform: String,
    pub platform: String,
    pub ready: bool,
    #[serde(flatten)]
    additional: std::collections::BTreeMap<String, serde_json::Value>,
}

impl DeviceValidation {
    pub fn supports_current_platform(&self) -> bool {
        if cfg!(target_os = "linux") {
            self.supports_linux_whisper_npu2()
        } else {
            self.supports_whisper_npu2()
        }
    }

    /// Whisper-V3-Turbo-NPU2 is supported only on a ready Windows XDNA2 stack.
    /// We intentionally do not infer eligibility from a CPU brand string.
    pub fn supports_whisper_npu2(&self) -> bool {
        self.platform.eq_ignore_ascii_case("windows")
            && self.amd_device_found
            && self.npu_driver_ok
            && self.ready
            && self.npu_platform.eq_ignore_ascii_case("aie2p")
            && !self.additional.values().any(contains_busy_device_flag)
    }

    /// Linux FastFlowLM reports the XDNA2 stack through the same JSON fields.
    /// This is a prerequisite check only; actual transcripts still require
    /// positive per-process NPU activity.
    pub fn supports_linux_whisper_npu2(&self) -> bool {
        self.platform.eq_ignore_ascii_case("linux")
            && self.amd_device_found
            && self.ready
            && self.npu_platform.eq_ignore_ascii_case("aie2p")
            && self
                .additional
                .get("all_fw_ok")
                .and_then(serde_json::Value::as_bool)
                == Some(true)
            && self
                .additional
                .get("enough_cols")
                .and_then(serde_json::Value::as_bool)
                == Some(true)
            && self
                .additional
                .get("kernel_ok")
                .and_then(serde_json::Value::as_bool)
                == Some(true)
            && self
                .additional
                .get("memlock_ok")
                .and_then(serde_json::Value::as_bool)
                == Some(true)
            && !self.additional.values().any(contains_busy_device_flag)
    }
}

fn contains_busy_device_flag(value: &serde_json::Value) -> bool {
    match value {
        serde_json::Value::Object(object) => object.iter().any(|(key, value)| {
            (key.eq_ignore_ascii_case("busy") && value == true) || contains_busy_device_flag(value)
        }),
        serde_json::Value::Array(items) => items.iter().any(contains_busy_device_flag),
        _ => false,
    }
}

#[cfg(any(
    all(target_os = "windows", target_arch = "x86_64"),
    all(target_os = "linux", target_arch = "x86_64"),
    test
))]
fn parse_device_validation(bytes: &[u8]) -> io::Result<DeviceValidation> {
    serde_json::from_slice::<DeviceValidation>(bytes).map_err(|error| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            format!("FastFlowLM returned an invalid validation report: {error}"),
        )
    })
}

/// Ask the pinned FastFlowLM runtime whether the current AMD NPU stack can run
/// its XDNA2 Whisper model. This must run on a worker thread; it may take a few
/// seconds while the publisher inspects the installed driver and firmware.
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
pub fn probe_device(executable: &Path) -> io::Result<DeviceValidation> {
    use std::{
        process::{Command, Stdio},
        time::{Duration, Instant},
    };

    if executable.file_name().and_then(|name| name.to_str()) != Some("flm")
        || !std::fs::symlink_metadata(executable).is_ok_and(|metadata| metadata.is_file())
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "FastFlowLM executable is not a regular pinned binary.",
        ));
    }
    let mut report = tempfile::tempfile()?;
    let mut child = Command::new(executable)
        .args(["validate", "--json"])
        .current_dir(executable.parent().unwrap_or_else(|| Path::new(".")))
        .env("FLM_DISABLE_UPDATE_CHECK", "1")
        .stdout(Stdio::from(report.try_clone()?))
        .stderr(Stdio::null())
        .spawn()?;
    let deadline = Instant::now() + Duration::from_secs(15);
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break status;
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "FastFlowLM hardware validation exceeded 15 seconds.",
            ));
        }
        std::thread::sleep(Duration::from_millis(100));
    };
    use std::io::{Seek, SeekFrom};
    report.seek(SeekFrom::Start(0))?;
    let mut bytes = Vec::new();
    report.take(256 * 1024).read_to_end(&mut bytes)?;
    let report = parse_device_validation(&bytes)?;
    if !status.success() || !report.supports_linux_whisper_npu2() {
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "FastFlowLM did not report a ready Linux XDNA2 NPU stack.",
        ));
    }
    Ok(report)
}

#[cfg(all(target_os = "windows", target_arch = "x86_64"))]
pub fn probe_device(executable: &Path) -> io::Result<DeviceValidation> {
    use std::{
        process::{Command, Stdio},
        time::Duration,
    };

    let mut command = Command::new(executable);
    command
        .arg("validate")
        .arg("--json")
        .current_dir(executable.parent().unwrap_or_else(|| Path::new(".")))
        .env("FLM_DISABLE_UPDATE_CHECK", "1")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    let output =
        crate::runtime_tools::probe_output(&mut command, Duration::from_secs(15), 64 * 1024)?;
    if !output.status.success() && output.stdout.is_empty() {
        return Err(io::Error::other(format!(
            "FastFlowLM hardware validation failed: {}",
            output.status
        )));
    }
    parse_device_validation(&output.stdout)
}

#[derive(Debug, Serialize, Deserialize)]
struct InstallManifest {
    version: String,
    archive_sha256: String,
    flm_sha256: String,
    model_revision: String,
    files: Vec<InstalledFile>,
}

#[derive(Debug, Clone, Eq, PartialEq, Serialize, Deserialize)]
struct InstalledFile {
    name: String,
    bytes: u64,
    sha256: String,
}

#[cfg(any(all(any(windows, target_os = "linux"), target_arch = "x86_64"), test))]
#[derive(Debug, Serialize, Deserialize)]
struct UpdatedRuntimeReceipt {
    version: String,
    model_revision: String,
    files: Vec<InstalledFile>,
}

fn base_dir(root: &Path) -> PathBuf {
    root.join("fastflowlm")
}

fn runtime_dir(root: &Path, asset: &RuntimeAsset) -> PathBuf {
    base_dir(root).join(format!("runtime-{}", asset.version))
}

pub fn model_directory(root: &Path) -> PathBuf {
    base_dir(root).join("models").join(MODEL_NAME)
}

pub fn model_is_available(root: &Path) -> bool {
    model_marked_ready(root)
}

// A previously verified installation stays usable until its replacement is ready.
const PREVIOUS: &[(&str, &str, &str)] = &[
    (
        "1.0.16",
        "84fb349604eef0eb73f6eebad7ae168cf109f8e14b1dfb4fa44bd6fdd012b1d9",
        "a0cdc96e75818cf73d3f38cf05133b949d37ddf665cd5a0378b2ae51872a6338",
    ),
    (
        "1.0.14",
        "5b72ad4292e7348d6aa7170c26527aa5a5ea87a49557dd19290fadd4fbf3291c",
        "c92d73f831a03e724cc9a3f2f7bd3d3baefb90ea1c0dd24823335fbb451fba3f",
    ),
];

pub fn installed_version(root: &Path) -> &'static str {
    if std::fs::symlink_metadata(runtime_dir(root, &ASSET))
        .is_err_and(|e| e.kind() == io::ErrorKind::NotFound)
    {
        for &(version, _, _) in PREVIOUS {
            if base_dir(root).join(format!("runtime-{version}")).is_dir() {
                return version;
            }
        }
    }
    VERSION
}

fn pinned_runtime(directory: &Path, receipt: &InstallManifest) -> bool {
    (receipt.version == VERSION && receipt.archive_sha256 == ARCHIVE_SHA256)
        || PREVIOUS.iter().any(|&(version, linux, windows)| {
            receipt.version == version
                && receipt.archive_sha256
                    == if cfg!(target_os = "linux") {
                        linux
                    } else {
                        windows
                    }
                && directory.ends_with(format!("runtime-{version}"))
        })
}

/// Return the executable only when the runtime binary and install receipt still
/// match the publisher pin. Model hashes are checked on the transcription worker.
pub fn installed_executable(root: &Path, asset: &RuntimeAsset) -> Option<PathBuf> {
    if asset != &ASSET {
        return None;
    }
    let directory = base_dir(root).join(format!("runtime-{}", installed_version(root)));
    if !std::fs::symlink_metadata(&directory).is_ok_and(|metadata| metadata.is_dir())
        || !std::fs::symlink_metadata(directory.join(MANIFEST))
            .is_ok_and(|metadata| metadata.is_file())
    {
        return None;
    }
    let receipt: InstallManifest =
        serde_json::from_reader(File::open(directory.join(MANIFEST)).ok()?).ok()?;
    if !pinned_runtime(&directory, &receipt)
        || receipt.model_revision != MODEL_REVISION
        || !receipt
            .flm_sha256
            .eq_ignore_ascii_case(&hash_path(&directory.join(EXECUTABLE)).ok()?)
        || !model_marked_ready(root)
    {
        return None;
    }
    Some(directory.join(EXECUTABLE))
}

#[cfg(all(target_os = "windows", target_arch = "x86_64"))]
fn verify_runtime_files(directory: &Path, cancelled: &AtomicBool) -> io::Result<()> {
    if !std::fs::symlink_metadata(directory).is_ok_and(|metadata| metadata.is_dir())
        || !std::fs::symlink_metadata(directory.join(MANIFEST))
            .is_ok_and(|metadata| metadata.is_file())
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "FastFlowLM runtime folder is not a regular installation.",
        ));
    }
    let receipt: InstallManifest =
        serde_json::from_reader(File::open(directory.join(MANIFEST))?).map_err(io::Error::other)?;
    if !pinned_runtime(directory, &receipt) || receipt.model_revision != MODEL_REVISION {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "FastFlowLM runtime receipt does not match the publisher pin.",
        ));
    }
    let mut seen = HashSet::new();
    let mut found_flm = false;
    for file in receipt.files {
        check_cancelled(cancelled)?;
        if !safe_archive_name(&file.name, false).is_ok_and(|name| name == file.name)
            || !extract_member(&file.name)
            || !seen.insert(file.name.to_ascii_lowercase())
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "FastFlowLM install receipt contains an unsafe or duplicate file.",
            ));
        }
        let path = directory.join(&file.name);
        let metadata = std::fs::symlink_metadata(&path)?;
        if !metadata.is_file()
            || metadata.len() != file.bytes
            || !hash_path(&path)?.eq_ignore_ascii_case(&file.sha256)
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("FastFlowLM runtime file {} failed verification.", file.name),
            ));
        }
        if file.name == "flm.exe" {
            found_flm = file.sha256.eq_ignore_ascii_case(&receipt.flm_sha256);
        }
    }
    if !found_flm
        || !seen.contains("whisper_npu.dll")
        || !seen.contains("license_binary.txt")
        || !seen.contains("license_runtime.txt")
        || !seen.contains("third_party_notices.txt")
        || !seen.contains("xclbins/whisper-v3-turbo-npu2/encoder_mm.xclbin")
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "FastFlowLM runtime receipt is incomplete.",
        ));
    }
    Ok(())
}

fn model_marked_ready(root: &Path) -> bool {
    #[cfg(any(
        all(target_os = "windows", target_arch = "x86_64"),
        all(target_os = "linux", target_arch = "x86_64")
    ))]
    {
        let directory = model_directory(root);
        if !fs::symlink_metadata(&directory).is_ok_and(|metadata| metadata.is_dir())
            || !fs::symlink_metadata(directory.parent().unwrap_or(&directory))
                .is_ok_and(|metadata| metadata.is_dir())
        {
            return false;
        }
        if !fs::symlink_metadata(directory.join("sonafolio-model.json"))
            .is_ok_and(|metadata| metadata.is_file())
        {
            return false;
        }
        let Ok(file) = File::open(directory.join("sonafolio-model.json")) else {
            return false;
        };
        let Ok(manifest) = serde_json::from_reader::<_, serde_json::Value>(file) else {
            return false;
        };
        if manifest.get("revision").and_then(|value| value.as_str()) != Some(MODEL_REVISION)
            || manifest.get("model").and_then(|value| value.as_str()) != Some(MODEL_NAME)
        {
            return false;
        }
        MODEL_FILES.iter().all(|file| {
            fs::symlink_metadata(directory.join(file.name))
                .is_ok_and(|metadata| metadata.is_file() && metadata.len() == file.bytes)
        })
    }
    #[cfg(not(any(
        all(target_os = "windows", target_arch = "x86_64"),
        all(target_os = "linux", target_arch = "x86_64")
    )))]
    {
        let _ = root;
        false
    }
}

/// Install the official publisher ZIP plus its immutable, SHA-256-pinned NPU
/// Whisper model into Sonafolio's per-user runtime folder. No MSI or service is
/// installed and no existing FastFlowLM listener is used.
pub fn install(
    root: &Path,
    asset: &RuntimeAsset,
    archive_override: Option<&Path>,
    cancelled: &AtomicBool,
    received: &AtomicU64,
) -> io::Result<PathBuf> {
    install_runtime(root, asset, archive_override, cancelled, received, true)
}

fn install_runtime(
    root: &Path,
    asset: &RuntimeAsset,
    archive_override: Option<&Path>,
    cancelled: &AtomicBool,
    received: &AtomicU64,
    whisper: bool,
) -> io::Result<PathBuf> {
    if asset != &ASSET {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Unknown FastFlowLM runtime pin.",
        ));
    }
    #[cfg(not(any(
        all(target_os = "windows", target_arch = "x86_64"),
        all(target_os = "linux", target_arch = "x86_64")
    )))]
    {
        let _ = (root, archive_override, cancelled, received, whisper);
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "FastFlowLM requires x86-64 Windows or Linux.",
        ))
    }
    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    {
        check_cancelled(cancelled)?;
        let parent = base_dir(root);
        fs::create_dir_all(&parent)?;
        if !fs::symlink_metadata(&parent)?.is_dir() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "FastFlowLM install folder must be a regular directory.",
            ));
        }
        let runtime = runtime_dir(root, asset);
        let stage = if runtime.exists() {
            None
        } else {
            let stage = tempfile::Builder::new()
                .prefix(".fastflowlm-stage-")
                .tempdir_in(&parent)?;
            let archive = if let Some(path) = archive_override {
                let mut file = File::open(path)?;
                crate::download::verify_contents_with_progress(
                    &mut file,
                    ARCHIVE_BYTES,
                    ARCHIVE_SHA256,
                    cancelled,
                    Some(received),
                )?;
                file
            } else {
                download_to_temp(
                    ARCHIVE_URL,
                    ARCHIVE_BYTES,
                    ARCHIVE_SHA256,
                    stage.path(),
                    cancelled,
                    received,
                )?
                .reopen()?
            };
            let files = extract_runtime_linux(archive, stage.path(), cancelled)?;
            let flm_sha256 = files
                .iter()
                .find(|file| file.name == "flm")
                .map(|file| file.sha256.clone())
                .ok_or_else(|| {
                    io::Error::new(
                        io::ErrorKind::InvalidData,
                        "FastFlowLM archive did not include flm.",
                    )
                })?;
            let receipt = InstallManifest {
                version: VERSION.into(),
                archive_sha256: ARCHIVE_SHA256.into(),
                flm_sha256,
                model_revision: MODEL_REVISION.into(),
                files,
            };
            serde_json::to_writer(File::create(stage.path().join(MANIFEST))?, &receipt)
                .map_err(io::Error::other)?;
            Some(stage)
        };
        let directory = stage
            .as_ref()
            .map_or(runtime.as_path(), |stage| stage.path());
        let staged_executable = directory.join(EXECUTABLE);
        verify_runtime_files_linux(directory, cancelled)?;
        let report = probe_device(&staged_executable)?;
        if !whisper {
            if !report.supports_current_platform() {
                return Err(io::Error::other("The AMD XDNA2 NPU is unavailable."));
            }
            if let Some(stage) = stage {
                check_cancelled(cancelled)?;
                fs::rename(stage.path(), &runtime)?;
            }
            return Ok(runtime.join(EXECUTABLE));
        }
        if !model_marked_ready(root) {
            install_model(root, cancelled, received)?;
        }
        if let Some(stage) = stage {
            run_qualification_health(&staged_executable, root, cancelled)?;
            check_cancelled(cancelled)?;
            fs::rename(stage.path(), &runtime)?;
        }
        let executable = installed_executable(root, asset).ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                "FastFlowLM install verification failed.",
            )
        })?;
        Ok(executable)
    }
    #[cfg(all(target_os = "windows", target_arch = "x86_64"))]
    {
        check_cancelled(cancelled)?;
        let parent = base_dir(root);
        fs::create_dir_all(&parent)?;
        if !fs::symlink_metadata(&parent)?.is_dir() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "FastFlowLM install folder must be a regular directory.",
            ));
        }
        let runtime = runtime_dir(root, asset);
        if runtime.exists() {
            // A valid runtime can be retained after a negative hardware probe;
            // recheck it on retry so a driver update can qualify later.
            verify_runtime_files(&runtime, cancelled)?;
        } else {
            let stage = tempfile::Builder::new()
                .prefix(".fastflowlm-stage-")
                .tempdir_in(&parent)?;
            let archive = if let Some(path) = archive_override {
                let mut file = File::open(path)?;
                crate::download::verify_contents_with_progress(
                    &mut file,
                    ARCHIVE_BYTES,
                    ARCHIVE_SHA256,
                    cancelled,
                    Some(received),
                )?;
                file
            } else {
                crate::download::download_to_temp(
                    ARCHIVE_URL,
                    ARCHIVE_BYTES,
                    ARCHIVE_SHA256,
                    stage.path(),
                    cancelled,
                    received,
                )?
                .reopen()?
            };
            let files = extract_runtime(archive, stage.path(), cancelled)?;
            let flm_sha = files
                .iter()
                .find(|file| file.name == "flm.exe")
                .map(|file| file.sha256.clone())
                .ok_or_else(|| {
                    io::Error::new(
                        io::ErrorKind::InvalidData,
                        "FastFlowLM archive did not include flm.exe.",
                    )
                })?;
            check_cancelled(cancelled)?;
            let receipt = InstallManifest {
                version: VERSION.into(),
                archive_sha256: ARCHIVE_SHA256.into(),
                flm_sha256: flm_sha,
                model_revision: MODEL_REVISION.into(),
                files,
            };
            serde_json::to_writer(File::create(stage.path().join(MANIFEST))?, &receipt)
                .map_err(io::Error::other)?;
            let staged = stage.keep();
            match fs::rename(&staged, &runtime) {
                Ok(()) => {}
                Err(error) => {
                    let _ = fs::remove_dir_all(&staged);
                    return Err(error);
                }
            }
        }
        check_cancelled(cancelled)?;
        let report = probe_device(&runtime.join("flm.exe"))?;
        if !report.supports_whisper_npu2() {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "FastFlowLM does not report a ready AMD XDNA2 NPU. The runtime is retained; check the NPU driver and retry setup.",
            ));
        }
        if !whisper {
            return Ok(runtime.join(EXECUTABLE));
        }
        install_model(root, cancelled, received)?;
        let executable = installed_executable(root, asset).ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                "FastFlowLM install verification failed.",
            )
        })?;
        let output = version_output(&executable)?;
        if !output.status.success() {
            return Err(io::Error::other(
                "The pinned FastFlowLM binary did not pass its version check.",
            ));
        }
        Ok(executable)
    }
}

#[cfg(any(
    all(windows, target_arch = "x86_64"),
    all(test, not(all(target_os = "linux", target_arch = "x86_64")))
))]
fn extract_runtime(
    archive_file: File,
    destination: &Path,
    cancelled: &AtomicBool,
) -> io::Result<Vec<InstalledFile>> {
    let mut archive = zip::ZipArchive::new(archive_file).map_err(zip_error)?;
    if archive.len() > MAX_ARCHIVE_MEMBERS {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "FastFlowLM archive has too many members.",
        ));
    }
    let mut seen = HashSet::new();
    let mut expanded = 0u64;
    let mut files = Vec::new();
    for index in 0..archive.len() {
        check_cancelled(cancelled)?;
        let mut entry = archive.by_index(index).map_err(zip_error)?;
        let raw = entry.name().map_err(zip_error)?;
        let name = safe_archive_name(&raw, entry.is_dir())?;
        if entry.encrypted()
            || entry.is_symlink()
            || entry.external_attributes() & 0x400 != 0
            || entry.unix_mode().is_some_and(|mode| {
                mode & 0o170000 != 0 && !matches!(mode & 0o170000, 0o040000 | 0o100000)
            })
            || !seen.insert(name.to_ascii_lowercase())
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "FastFlowLM archive contains an unsafe or duplicate member.",
            ));
        }
        let size = entry.size();
        expanded = expanded
            .checked_add(size)
            .filter(|total| *total <= MAX_ARCHIVE_BYTES)
            .ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::InvalidData,
                    "FastFlowLM archive exceeds its expanded-size limit.",
                )
            })?;
        if entry.is_dir() {
            fs::create_dir_all(destination.join(&name))?;
            continue;
        }
        if !extract_member(&name) {
            continue;
        }
        let target = destination.join(&name);
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent)?;
        }
        let mut output = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&target)?;
        let mut digest = Sha256::new();
        let mut copied = 0u64;
        let mut buffer = [0u8; 64 * 1024];
        loop {
            check_cancelled(cancelled)?;
            let count = entry.read(&mut buffer)?;
            if count == 0 {
                break;
            }
            copied = copied
                .checked_add(count as u64)
                .filter(|count| *count <= size)
                .ok_or_else(|| {
                    io::Error::new(
                        io::ErrorKind::InvalidData,
                        "FastFlowLM archive member exceeds its declared size.",
                    )
                })?;
            digest.update(&buffer[..count]);
            output.write_all(&buffer[..count])?;
        }
        if copied != size {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "FastFlowLM archive member size mismatch.",
            ));
        }
        output.sync_all()?;
        files.push(InstalledFile {
            name,
            bytes: copied,
            sha256: hex::encode(digest.finalize()),
        });
    }
    let has = |name: &str| files.iter().any(|file| file.name == name);
    if !has("flm.exe")
        || !has("whisper_npu.dll")
        || !has("LICENSE_BINARY.txt")
        || !has("LICENSE_RUNTIME.txt")
        || !has("THIRD_PARTY_NOTICES.txt")
        || !has("xclbins/Whisper-V3-Turbo-NPU2/encoder_mm.xclbin")
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "FastFlowLM archive is missing a required Whisper runtime or license file.",
        ));
    }
    Ok(files)
}

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
fn extract_runtime_linux(
    archive_file: File,
    destination: &Path,
    cancelled: &AtomicBool,
) -> io::Result<Vec<InstalledFile>> {
    use std::{collections::BTreeMap, os::unix::fs::PermissionsExt, path::Component};

    let decoder = flate2::read::GzDecoder::new(archive_file);
    let mut archive = tar::Archive::new(decoder);
    let mut aliases = BTreeMap::new();
    let mut seen = HashSet::new();
    let mut expanded = 0u64;
    let invalid = |message| io::Error::new(io::ErrorKind::InvalidData, message);
    let add_bytes = |total: u64, size| {
        total
            .checked_add(size)
            .filter(|bytes| *bytes <= MAX_ARCHIVE_BYTES)
            .ok_or_else(|| invalid("FastFlowLM archive exceeds its expanded-size limit."))
    };
    for entry in archive.entries()? {
        check_cancelled(cancelled)?;
        let mut entry = entry?;
        let kind = entry.header().entry_type();
        let name = safe_archive_name(
            entry
                .path()?
                .to_str()
                .ok_or_else(|| invalid("FastFlowLM archive path is not UTF-8."))?,
            kind.is_dir(),
        )?;
        if !seen.insert(name.clone()) || seen.len() > MAX_ARCHIVE_MEMBERS {
            return Err(invalid(
                "FastFlowLM archive has duplicate entries or too many members.",
            ));
        }
        let target = destination.join(&name);
        if kind.is_dir() {
            fs::create_dir_all(&target)?;
            continue;
        }
        if !extract_linux_member(&name) {
            return Err(invalid("FastFlowLM archive contains an unknown file."));
        }
        if kind.is_symlink() && name.starts_with("lib/") {
            let alias = entry
                .link_name()?
                .ok_or_else(|| invalid("FastFlowLM library alias is empty."))?;
            let relative = Path::new(&name);
            let mut source = relative
                .parent()
                .unwrap_or_else(|| Path::new(""))
                .to_path_buf();
            for component in alias.components() {
                match component {
                    Component::Normal(segment) => source.push(segment),
                    Component::CurDir => (),
                    Component::ParentDir
                        if source.as_path() != Path::new("lib") && source.pop() => {}
                    _ => {
                        return Err(invalid(
                            "FastFlowLM library alias leaves its library directory.",
                        ));
                    }
                }
            }
            if !source.starts_with("lib") {
                return Err(invalid(
                    "FastFlowLM library alias leaves its library directory.",
                ));
            }
            safe_archive_name(
                source
                    .to_str()
                    .ok_or_else(|| invalid("FastFlowLM library alias is not UTF-8."))?,
                false,
            )?;
            aliases.insert(target, destination.join(source));
            continue;
        }
        if !kind.is_file() {
            return Err(invalid(
                "FastFlowLM archive contains an unsupported file type.",
            ));
        }
        let size = entry.size();
        expanded = add_bytes(expanded, size)?;
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent)?;
        }
        let mut output = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&target)?;
        if io::copy(&mut entry, &mut output)? != size {
            return Err(invalid("FastFlowLM archive member size mismatch."));
        }
        output.sync_all()?;
        if name == "flm" || name == "flm-real" {
            fs::set_permissions(&target, fs::Permissions::from_mode(0o755))?;
        }
    }
    for (target, mut source) in &aliases {
        check_cancelled(cancelled)?;
        let mut visited = HashSet::new();
        while let Some(next) = aliases.get(source) {
            if !visited.insert(source) || visited.len() > 40 {
                return Err(invalid(
                    "FastFlowLM archive contains an invalid library alias chain.",
                ));
            }
            source = next;
        }
        let metadata = fs::symlink_metadata(source)?;
        if !metadata.is_file() {
            return Err(invalid(
                "FastFlowLM library alias target is not a regular file.",
            ));
        }
        expanded = add_bytes(expanded, metadata.len())?;
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent)?;
        }
        let mut input = File::open(source)?;
        let mut output = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(target)?;
        if io::copy(&mut input, &mut output)? != metadata.len() {
            return Err(invalid("FastFlowLM library alias size mismatch."));
        }
        output.sync_all()?;
    }
    let files = collect_runtime_files(destination, cancelled)?;
    if !required_runtime_files(&files)
        || [
            "LICENSE_BINARY.txt",
            "LICENSE_RUNTIME.txt",
            "THIRD_PARTY_NOTICES.txt",
        ]
        .iter()
        .any(|name| !files.iter().any(|file| file.name == *name))
    {
        return Err(invalid(
            "FastFlowLM archive is missing a required Whisper runtime or license file.",
        ));
    }
    Ok(files)
}

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
fn extract_linux_member(name: &str) -> bool {
    name == "flm"
        || name == "flm-real"
        || name == "model_list.json"
        || name == "model_info.json"
        || name == "LICENSE_BINARY.txt"
        || name == "LICENSE_RUNTIME.txt"
        || name == "THIRD_PARTY_NOTICES.txt"
        || name.starts_with("lib/")
        || name.starts_with("xclbins/")
        || name.starts_with("include/AutoModel/")
        || name.starts_with("share/flm/schemas/")
}

#[cfg(any(
    all(target_os = "windows", target_arch = "x86_64"),
    all(target_os = "linux", target_arch = "x86_64"),
    test
))]
fn safe_archive_name(raw: &str, directory: bool) -> io::Result<String> {
    if raw.is_empty()
        || raw.contains('\\')
        || raw.starts_with('/')
        || raw.contains(':')
        || !raw.is_ascii()
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "FastFlowLM archive contains an unsafe path.",
        ));
    }
    let body = raw.strip_suffix('/').unwrap_or(raw);
    if body.split('/').any(|part| {
        part.is_empty()
            || matches!(part, "." | "..")
            || part.ends_with([' ', '.'])
            || !part.bytes().all(|b| {
                b.is_ascii_alphanumeric()
                    || matches!(b, b'.' | b'_' | b'-')
                    || (cfg!(all(target_os = "linux", target_arch = "x86_64")) && b == b'+')
            })
    }) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "FastFlowLM archive contains an unsafe path component.",
        ));
    }
    let first = body
        .split('/')
        .next()
        .unwrap_or_default()
        .split('.')
        .next()
        .unwrap_or_default()
        .to_ascii_uppercase();
    if matches!(first.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || ["COM", "LPT"].iter().any(|prefix| {
            first.strip_prefix(prefix).is_some_and(|suffix| {
                matches!(suffix, "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9")
            })
        })
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "FastFlowLM archive contains a reserved path.",
        ));
    }
    if directory && body.ends_with('/') {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "Invalid directory entry.",
        ));
    }
    Ok(body.to_owned())
}

#[cfg(any(all(target_os = "windows", target_arch = "x86_64"), test))]
fn extract_member(name: &str) -> bool {
    name == "flm.exe"
        || name == "model_list.json"
        || name == "model_info.json"
        || name == "LICENSE_BINARY.txt"
        || name == "LICENSE_RUNTIME.txt"
        || name == "THIRD_PARTY_NOTICES.txt"
        || name.to_ascii_lowercase().ends_with(".dll")
        || name.starts_with("xclbins/")
}

#[cfg(any(
    all(target_os = "windows", target_arch = "x86_64"),
    all(target_os = "linux", target_arch = "x86_64")
))]
fn install_model(root: &Path, cancelled: &AtomicBool, received: &AtomicU64) -> io::Result<()> {
    let parent = base_dir(root).join("models");
    fs::create_dir_all(&parent)?;
    if !fs::symlink_metadata(&parent)?.is_dir() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "FastFlowLM model folder must be a regular directory.",
        ));
    }
    let target = model_directory(root);
    if target.exists() {
        verify_model_dir(&target)?;
        received.store(ASSET.bytes, Ordering::Relaxed);
        return Ok(());
    }
    let stage = tempfile::Builder::new()
        .prefix(".whisper-npu-stage-")
        .tempdir_in(&parent)?;
    for (index, file) in MODEL_FILES.iter().enumerate() {
        check_cancelled(cancelled)?;
        let url = format!(
            "https://huggingface.co/FastFlowLM/{MODEL_NAME}/resolve/{MODEL_REVISION}/{}",
            file.name
        );
        let downloaded = download_to_temp_with_offset(
            &url,
            file.bytes,
            file.sha256,
            stage.path(),
            ARCHIVE_BYTES
                + MODEL_FILES[..index]
                    .iter()
                    .map(|item| item.bytes)
                    .sum::<u64>(),
            cancelled,
            received,
        )?;
        downloaded
            .persist_noclobber(stage.path().join(file.name))
            .map_err(|error| error.error)?;
    }
    let manifest =
        serde_json::json!({"publisher":"FastFlowLM","revision":MODEL_REVISION,"model":MODEL_NAME});
    serde_json::to_writer(
        File::create(stage.path().join("sonafolio-model.json"))?,
        &manifest,
    )
    .map_err(io::Error::other)?;
    check_cancelled(cancelled)?;
    match fs::rename(stage.keep(), &target) {
        Ok(()) => {}
        Err(error) => {
            if target.exists() {
                return Err(io::Error::new(
                    io::ErrorKind::AlreadyExists,
                    "FastFlowLM model folder appeared during install.",
                ));
            }
            return Err(error);
        }
    }
    verify_model_dir(&target)?;
    received.store(ASSET.bytes, Ordering::Relaxed);
    Ok(())
}

#[cfg(any(
    all(target_os = "windows", target_arch = "x86_64"),
    all(target_os = "linux", target_arch = "x86_64"),
    test
))]
fn verify_model_dir(directory: &Path) -> io::Result<()> {
    let parent = directory.parent().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "FastFlowLM model path is invalid.",
        )
    })?;
    if !std::fs::symlink_metadata(directory).is_ok_and(|metadata| metadata.is_dir())
        || !std::fs::symlink_metadata(parent).is_ok_and(|metadata| metadata.is_dir())
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "FastFlowLM model folder is not a regular directory.",
        ));
    }
    let manifest: serde_json::Value =
        serde_json::from_reader(File::open(directory.join("sonafolio-model.json"))?)
            .map_err(io::Error::other)?;
    if manifest.get("revision").and_then(|value| value.as_str()) != Some(MODEL_REVISION)
        || manifest.get("model").and_then(|value| value.as_str()) != Some(MODEL_NAME)
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "FastFlowLM model receipt does not match its pin.",
        ));
    }
    for file in MODEL_FILES {
        let path = directory.join(file.name);
        let metadata = fs::symlink_metadata(&path)?;
        if !metadata.is_file()
            || metadata.len() != file.bytes
            || !hash_path(&path)?.eq_ignore_ascii_case(file.sha256)
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("FastFlowLM model file {} failed verification.", file.name),
            ));
        }
    }
    Ok(())
}

/// Qualify a staged, verified publisher archive before activation. The
/// upstream installer has already verified the full archive digest; this
/// routine verifies the existing pinned Whisper model and XDNA2 readiness,
/// then writes a per-file digest receipt into the staged runtime folder.
/// Session startup requires this receipt and rehashes the complete runtime.
#[cfg(all(any(windows, target_os = "linux"), target_arch = "x86_64"))]
pub fn qualify_updated_runtime(
    staged_executable: &Path,
    legacy_root: &Path,
    cancelled: &AtomicBool,
) -> io::Result<()> {
    check_cancelled(cancelled)?;
    if !staged_executable.is_absolute()
        || staged_executable.file_name().and_then(|name| name.to_str()) != Some(EXECUTABLE)
        || !std::fs::symlink_metadata(staged_executable)?.is_file()
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "The staged FastFlowLM executable is not a regular file.",
        ));
    }
    verify_model_dir(&model_directory(legacy_root))?;
    let version = publisher_version(staged_executable)?;
    if !compatible_model_runtime_version(&version) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "The staged FastFlowLM version does not match the pinned Whisper model contract.",
        ));
    }
    check_cancelled(cancelled)?;
    if !probe_device(staged_executable)?.supports_current_platform() {
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "FastFlowLM does not report a ready AMD XDNA2 NPU.",
        ));
    }
    let directory = staged_executable.parent().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "FastFlowLM runtime folder is invalid.",
        )
    })?;
    let receipt_path = directory.join(UPDATED_RUNTIME_RECEIPT);
    if receipt_path.exists() {
        // Runtime update retries and rollbacks may call the health hook for an
        // already attested revision. Verify its complete receipt and model;
        // never replace a receipt that failed verification.
        verify_updated_runtime(staged_executable, cancelled)?;
        return run_qualification_health(staged_executable, legacy_root, cancelled);
    }
    let receipt = UpdatedRuntimeReceipt {
        version,
        model_revision: MODEL_REVISION.into(),
        files: collect_runtime_files(directory, cancelled)?,
    };
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&receipt_path)?;
    serde_json::to_writer(&mut file, &receipt).map_err(io::Error::other)?;
    file.sync_all()?;
    drop(file);

    let health = run_qualification_health(staged_executable, legacy_root, cancelled);
    if health.is_err() {
        let _ = fs::remove_file(receipt_path);
    }
    health
}

#[cfg(all(any(windows, target_os = "linux"), target_arch = "x86_64"))]
fn run_qualification_health(
    executable: &Path,
    legacy_root: &Path,
    cancelled: &AtomicBool,
) -> io::Result<()> {
    let mut session = Session::start(
        executable,
        &model_directory(legacy_root),
        std::time::Duration::from_secs(180),
        cancelled,
    )?;
    let transcript = session.transcribe_bytes(
        &qualification_wav(),
        Some(5_000),
        None,
        None,
        std::time::Duration::from_secs(60),
        cancelled,
    )?;
    if transcript.backend != "npu" {
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "The staged FastFlowLM runtime did not complete a Whisper request with verified NPU attribution.",
        ));
    }
    Ok(())
}

#[cfg(any(all(any(windows, target_os = "linux"), target_arch = "x86_64"), test))]
fn compatible_model_runtime_version(version: &str) -> bool {
    let mut parts = version.split('.');
    let Some(major) = parts.next().and_then(|part| part.parse::<u64>().ok()) else {
        return false;
    };
    let Some(minor) = parts.next().and_then(|part| part.parse::<u64>().ok()) else {
        return false;
    };
    let Some(patch) = parts
        .next()
        .and_then(|part| part.split(['-', '+']).next())
        .and_then(|part| part.parse::<u64>().ok())
    else {
        return false;
    };
    let current = (major, minor, patch);
    current.0 == 1 && current >= (1, 0, 14)
}

#[cfg(all(any(windows, target_os = "linux"), target_arch = "x86_64"))]
fn version_output(executable: &Path) -> io::Result<std::process::Output> {
    let mut command = std::process::Command::new(executable);
    command
        .current_dir(executable.parent().unwrap_or_else(|| Path::new(".")))
        .arg("--version")
        .env("FLM_DISABLE_UPDATE_CHECK", "1");
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    command.output()
}

#[cfg(all(any(windows, target_os = "linux"), target_arch = "x86_64"))]
fn publisher_version(executable: &Path) -> io::Result<String> {
    let output = version_output(executable)?;
    if !output.status.success() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "The staged FastFlowLM binary did not pass its version check.",
        ));
    }
    let version = String::from_utf8_lossy(&output.stdout)
        .split_whitespace()
        .find_map(|part| {
            part.strip_prefix('v')
                .filter(|value| compatible_model_runtime_version(value))
        })
        .map(str::to_owned)
        .ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                "The staged FastFlowLM version does not match the pinned Whisper model contract.",
            )
        })?;
    Ok(version)
}

#[cfg(all(any(windows, target_os = "linux"), target_arch = "x86_64"))]
fn qualification_wav() -> Vec<u8> {
    let samples = 16_000_u32 * 5;
    let data_bytes = samples * 2;
    let mut wav = Vec::with_capacity((44 + data_bytes) as usize);
    wav.extend_from_slice(b"RIFF");
    wav.extend_from_slice(&(36 + data_bytes).to_le_bytes());
    wav.extend_from_slice(b"WAVEfmt ");
    wav.extend_from_slice(&16_u32.to_le_bytes());
    wav.extend_from_slice(&1_u16.to_le_bytes());
    wav.extend_from_slice(&1_u16.to_le_bytes());
    wav.extend_from_slice(&16_000_u32.to_le_bytes());
    wav.extend_from_slice(&32_000_u32.to_le_bytes());
    wav.extend_from_slice(&2_u16.to_le_bytes());
    wav.extend_from_slice(&16_u16.to_le_bytes());
    wav.extend_from_slice(b"data");
    wav.extend_from_slice(&data_bytes.to_le_bytes());
    wav.resize((44 + data_bytes) as usize, 0);
    wav
}

#[cfg(all(any(windows, target_os = "linux"), target_arch = "x86_64"))]
pub fn verify_runtime_for_execution(
    executable: &Path,
    model_directory: &Path,
    cancelled: &AtomicBool,
) -> io::Result<()> {
    check_cancelled(cancelled)?;
    let directory = executable.parent().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "FastFlowLM runtime folder is invalid.",
        )
    })?;
    if executable.file_name().and_then(|name| name.to_str()) != Some(EXECUTABLE)
        || !fs::symlink_metadata(executable)?.is_file()
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "FastFlowLM executable is not a regular file.",
        ));
    }
    if directory.join(MANIFEST).is_file() {
        #[cfg(target_os = "linux")]
        verify_runtime_files_linux(directory, cancelled)?;
        #[cfg(windows)]
        verify_runtime_files(directory, cancelled)?;
    } else {
        verify_updated_runtime(executable, cancelled)?;
    }
    verify_model_dir(model_directory)
}

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
fn verify_runtime_files_linux(directory: &Path, cancelled: &AtomicBool) -> io::Result<()> {
    let path = directory.join(MANIFEST);
    if !fs::symlink_metadata(directory)?.is_dir() || !fs::symlink_metadata(&path)?.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "FastFlowLM runtime folder is not a regular installation.",
        ));
    }
    let receipt: InstallManifest =
        serde_json::from_reader(File::open(path)?).map_err(io::Error::other)?;
    if !pinned_runtime(directory, &receipt)
        || receipt.model_revision != MODEL_REVISION
        || collect_runtime_files(directory, cancelled)? != receipt.files
        || !receipt.files.iter().any(|file| {
            file.name == EXECUTABLE && file.sha256.eq_ignore_ascii_case(&receipt.flm_sha256)
        })
        || !required_runtime_files(&receipt.files)
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "FastFlowLM runtime files do not match the publisher receipt.",
        ));
    }
    Ok(())
}

#[cfg(any(all(any(windows, target_os = "linux"), target_arch = "x86_64"), test))]
fn verify_updated_runtime(executable: &Path, cancelled: &AtomicBool) -> io::Result<()> {
    let directory = executable.parent().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "FastFlowLM runtime folder is invalid.",
        )
    })?;
    let receipt_path = directory.join(UPDATED_RUNTIME_RECEIPT);
    if executable.file_name().and_then(|name| name.to_str()) != Some(EXECUTABLE)
        || !std::fs::symlink_metadata(executable)?.is_file()
        || !std::fs::symlink_metadata(&receipt_path)?.is_file()
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "The updated FastFlowLM runtime has no verified file receipt.",
        ));
    }
    let receipt: UpdatedRuntimeReceipt =
        serde_json::from_reader(File::open(receipt_path)?).map_err(io::Error::other)?;
    if !compatible_model_runtime_version(&receipt.version)
        || receipt.model_revision != MODEL_REVISION
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "FastFlowLM runtime receipt does not match the pinned model contract.",
        ));
    }
    let observed = collect_runtime_files(directory, cancelled)?;
    if observed != receipt.files || !required_runtime_files(&receipt.files) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "One or more FastFlowLM publisher files changed after qualification.",
        ));
    }
    Ok(())
}

#[cfg(any(all(any(windows, target_os = "linux"), target_arch = "x86_64"), test))]
fn required_runtime_files(files: &[InstalledFile]) -> bool {
    let required = if cfg!(all(target_os = "linux", target_arch = "x86_64")) {
        [
            "flm",
            "flm-real",
            "lib/libwhisper_npu.so",
            "model_info.json",
            "model_list.json",
        ]
        .as_slice()
    } else {
        ["flm.exe", "whisper_npu.dll"].as_slice()
    };
    required
        .iter()
        .all(|name| files.iter().any(|file| file.name == *name))
        && files.iter().any(|file| {
            file.name
                .eq_ignore_ascii_case("xclbins/whisper-v3-turbo-npu2/encoder_mm.xclbin")
        })
}

#[cfg(any(all(any(windows, target_os = "linux"), target_arch = "x86_64"), test))]
fn collect_runtime_files(
    directory: &Path,
    cancelled: &AtomicBool,
) -> io::Result<Vec<InstalledFile>> {
    fn walk(
        root: &Path,
        current: &Path,
        output: &mut Vec<InstalledFile>,
        expanded: &mut u64,
        cancelled: &AtomicBool,
    ) -> io::Result<()> {
        for item in fs::read_dir(current)? {
            check_cancelled(cancelled)?;
            let item = item?;
            let path = item.path();
            let name = path.strip_prefix(root).map_err(io::Error::other)?;
            if name == Path::new(UPDATED_RUNTIME_RECEIPT)
                || name == Path::new(".runtime.json")
                || (cfg!(target_os = "linux") && name == Path::new(MANIFEST))
            {
                continue;
            }
            let metadata = fs::symlink_metadata(&path)?;
            if metadata.file_type().is_symlink() {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "FastFlowLM runtime contains a symlink.",
                ));
            }
            if metadata.is_dir() {
                walk(root, &path, output, expanded, cancelled)?;
            } else if metadata.is_file() {
                let name = name.to_string_lossy().replace('\\', "/");
                safe_archive_name(&name, false)?;
                if output.len() >= MAX_ARCHIVE_MEMBERS {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "FastFlowLM runtime has too many files.",
                    ));
                }
                *expanded = expanded.saturating_add(metadata.len());
                if *expanded > MAX_ARCHIVE_BYTES {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "FastFlowLM runtime is larger than expected.",
                    ));
                }
                output.push(InstalledFile {
                    name,
                    bytes: metadata.len(),
                    sha256: hash_path(&path)?,
                });
            } else {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "FastFlowLM runtime contains a special file.",
                ));
            }
        }
        Ok(())
    }
    let mut files = Vec::new();
    let mut expanded = 0;
    walk(directory, directory, &mut files, &mut expanded, cancelled)?;
    files.sort_by(|left, right| left.name.cmp(&right.name));
    Ok(files)
}

fn hash_path(path: &Path) -> io::Result<String> {
    if !std::fs::symlink_metadata(path)?.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "FastFlowLM verified file is not a regular file.",
        ));
    }
    let mut file = File::open(path)?;
    let mut digest = Sha256::new();
    let mut buffer = [0u8; 128 * 1024];
    loop {
        let count = file.read(&mut buffer)?;
        if count == 0 {
            break;
        }
        digest.update(&buffer[..count]);
    }
    Ok(hex::encode(digest.finalize()))
}

#[cfg(any(
    all(windows, target_arch = "x86_64"),
    all(test, not(all(target_os = "linux", target_arch = "x86_64")))
))]
fn zip_error(error: zip::result::ZipError) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, error)
}

/// A persistent child owned by one speech worker. It never connects to the
/// conventional FastFlowLM port and is killed when its transcriber is dropped.
pub struct Session {
    #[cfg(any(target_os = "windows", target_os = "linux"))]
    child: std::process::Child,
    #[cfg(any(target_os = "windows", target_os = "linux"))]
    port: u16,
}

pub(crate) struct TranscriptOptions<'a> {
    pub(crate) duration_ms: Option<u64>,
    pub(crate) language: Option<&'a str>,
    pub(crate) prompt: Option<&'a str>,
    pub(crate) timeout: std::time::Duration,
}

impl Session {
    pub(crate) fn sample_calibration_usage(
        &self,
        usage: &mut crate::calibration_usage::ProcessUsage,
    ) {
        #[cfg(any(target_os = "windows", target_os = "linux"))]
        usage.sample(&self.child);
        #[cfg(not(any(target_os = "windows", target_os = "linux")))]
        let _ = usage;
    }

    pub fn start(
        executable: &Path,
        model_directory: &Path,
        startup_timeout: std::time::Duration,
        cancelled: &AtomicBool,
    ) -> io::Result<Self> {
        #[cfg(not(any(
            all(target_os = "windows", target_arch = "x86_64"),
            all(target_os = "linux", target_arch = "x86_64")
        )))]
        {
            let _ = (executable, model_directory, startup_timeout, cancelled);
            Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "FastFlowLM NPU transcription requires x86-64 Windows or Linux.",
            ))
        }
        #[cfg(any(
            all(target_os = "windows", target_arch = "x86_64"),
            all(target_os = "linux", target_arch = "x86_64")
        ))]
        {
            if !executable.is_absolute()
                || !executable.is_file()
                || executable.file_name().and_then(|name| name.to_str()) != Some(EXECUTABLE)
            {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "FastFlowLM executable is not the installed pinned binary.",
                ));
            }
            // The publisher's catalog appends models/<name> to FLM_MODEL_PATH.
            let model_root = model_directory
                .parent()
                .filter(|dir| dir.ends_with("models"))
                .and_then(Path::parent)
                .ok_or_else(|| {
                    io::Error::new(
                        io::ErrorKind::InvalidInput,
                        "FastFlowLM model folder is invalid.",
                    )
                })?;
            verify_runtime_for_execution(executable, model_directory, cancelled)?;
            Self::start_verified(
                executable,
                model_root,
                &["-a", "whisper-v3:turbo"],
                startup_timeout,
                cancelled,
            )
        }
    }

    #[cfg(all(any(windows, target_os = "linux"), target_arch = "x86_64"))]
    fn start_verified(
        executable: &Path,
        model_root: &Path,
        models: &[&str],
        startup_timeout: std::time::Duration,
        cancelled: &AtomicBool,
    ) -> io::Result<Self> {
        check_cancelled(cancelled)?;
        let port = reserve_loopback_port()?;
        use std::process::{Command, Stdio};
        let mut command = Command::new(executable);
        command
            .arg("serve")
            .args(models)
            .args([
                "--host",
                "127.0.0.1",
                "--port",
                &port.to_string(),
                "--socket",
                "1",
                "--q-len",
                "1",
                "--quiet",
            ])
            .env("FLM_MODEL_PATH", model_root)
            .env("FLM_DISABLE_UPDATE_CHECK", "1")
            .env("FLM_LOG_CONTENT", "0")
            .env("FLM_LOG_RAW_OUTPUT", "0")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        #[cfg(target_os = "windows")]
        {
            use std::os::windows::process::CommandExt;
            command.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
        }
        let mut child = command.spawn()?;
        let pid = child.id();
        let deadline =
            std::time::Instant::now() + startup_timeout.min(std::time::Duration::from_secs(180));
        loop {
            if cancelled.load(Ordering::Relaxed) {
                let _ = child.kill();
                let _ = child.wait();
                return Err(io::Error::new(
                    io::ErrorKind::Interrupted,
                    "transcription cancelled",
                ));
            }
            match child.try_wait() {
                Ok(Some(status)) => {
                    return Err(io::Error::other(format!(
                        "The private FastFlowLM process exited during startup ({status})."
                    )));
                }
                Ok(None) => {}
                Err(error) => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(error);
                }
            }
            match request(port, pid, "GET", "/v1/models", None, cancelled, deadline) {
                Ok((200, _)) => break,
                Ok((status, _)) if status != 0 => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(io::Error::other(format!(
                        "The private FastFlowLM process returned HTTP {status} during startup."
                    )));
                }
                Err(error) if error.kind() == io::ErrorKind::PermissionDenied => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(error);
                }
                Err(_) => {}
                _ => {}
            }
            if std::time::Instant::now() >= deadline {
                let _ = child.kill();
                let _ = child.wait();
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "The private FastFlowLM process did not become ready.",
                ));
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
        Ok(Self { child, port })
    }

    pub fn transcribe_file(
        &mut self,
        path: &Path,
        duration_ms: Option<u64>,
        language: Option<&str>,
        prompt: Option<&str>,
        timeout: std::time::Duration,
        cancelled: &AtomicBool,
    ) -> io::Result<crate::Transcript> {
        self.transcribe_source(
            path,
            None,
            TranscriptOptions {
                duration_ms,
                language,
                prompt,
                timeout,
            },
            cancelled,
        )
    }

    pub fn transcribe_bytes(
        &mut self,
        bytes: &[u8],
        duration_ms: Option<u64>,
        language: Option<&str>,
        prompt: Option<&str>,
        timeout: std::time::Duration,
        cancelled: &AtomicBool,
    ) -> io::Result<crate::Transcript> {
        self.transcribe_source(
            Path::new("audio.wav"),
            Some(bytes),
            TranscriptOptions {
                duration_ms,
                language,
                prompt,
                timeout,
            },
            cancelled,
        )
    }

    fn transcribe_source(
        &mut self,
        path: &Path,
        bytes: Option<&[u8]>,
        options: TranscriptOptions<'_>,
        cancelled: &AtomicBool,
    ) -> io::Result<crate::Transcript> {
        let TranscriptOptions {
            duration_ms,
            language,
            prompt,
            timeout,
        } = options;
        #[cfg(not(any(
            all(target_os = "windows", target_arch = "x86_64"),
            all(target_os = "linux", target_arch = "x86_64")
        )))]
        {
            let _ = (
                path,
                bytes,
                duration_ms,
                language,
                prompt,
                timeout,
                cancelled,
            );
            Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "FastFlowLM NPU transcription requires x86-64 Windows or Linux.",
            ))
        }
        #[cfg(any(
            all(target_os = "windows", target_arch = "x86_64"),
            all(target_os = "linux", target_arch = "x86_64")
        ))]
        {
            if timeout.is_zero() {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "transcription timeout must be positive",
                ));
            }
            let ((status, body), used_npu) = self.observe_npu(|port, pid| {
                request_multipart(
                    port,
                    pid,
                    path,
                    bytes,
                    "/v1/audio/transcriptions",
                    TranscriptOptions {
                        duration_ms,
                        language,
                        prompt,
                        timeout,
                    },
                    cancelled,
                )
            })?;
            if status != 200 {
                return Err(io::Error::other(format!(
                    "FastFlowLM transcription returned HTTP {status}."
                )));
            }
            if !used_npu {
                return Err(io::Error::new(
                    io::ErrorKind::Unsupported,
                    "FastFlowLM returned a transcript but did not report this process using the AMD NPU; accelerator attribution is unknown.",
                ));
            }
            let response: FlmTranscript = serde_json::from_slice(&body)
                .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
            let duration = duration_ms.unwrap_or_default();
            let mut segments = Vec::new();
            if let Some(items) = response.segments {
                for item in items {
                    let start_ms = seconds_to_ms(item.start)?;
                    let mut end_ms = seconds_to_ms(item.end)?;
                    if end_ms < start_ms {
                        return Err(io::Error::new(
                            io::ErrorKind::InvalidData,
                            "FastFlowLM returned invalid transcript timestamps.",
                        ));
                    }
                    if duration_ms.is_some() && start_ms >= duration {
                        continue;
                    }
                    if duration_ms.is_some() {
                        end_ms = end_ms.min(duration);
                    }
                    segments.push(crate::Segment {
                        text: item.text,
                        start_ms,
                        end_ms,
                    });
                }
            }
            if segments.is_empty() && !response.text.trim().is_empty() {
                segments.push(crate::Segment {
                    text: response.text,
                    start_ms: 0,
                    end_ms: duration,
                });
            }
            Ok(crate::Transcript {
                segments,
                language: response.language,
                backend: "npu".into(),
                initialized_ggml_backend: None,
                weights_file: "model.q4nx".into(),
                model: "whisper-v3:turbo".into(),
            })
        }
    }

    #[cfg(all(any(windows, target_os = "linux"), target_arch = "x86_64"))]
    fn observe_npu<T>(
        &mut self,
        run: impl FnOnce(u16, u32) -> io::Result<T>,
    ) -> io::Result<(T, bool)> {
        let pid = self.child.id();
        if self.child.try_wait()?.is_some() {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                "The private FastFlowLM process exited.",
            ));
        }
        #[cfg(target_os = "linux")]
        let activity = linux_npu::ActivityProbe::begin(pid)?;
        #[cfg(windows)]
        let (active, confirmed, monitor) = {
            let active = std::sync::Arc::new(AtomicBool::new(true));
            let confirmed = std::sync::Arc::new(AtomicBool::new(false));
            let monitor_active = std::sync::Arc::clone(&active);
            let monitor_confirmed = std::sync::Arc::clone(&confirmed);
            let port = self.port;
            let monitor = std::thread::Builder::new()
                .name("fastflowlm-device-watch".into())
                .spawn(move || {
                    while monitor_active.load(Ordering::Relaxed) {
                        if let Ok((200, body)) = request(
                            port,
                            pid,
                            "GET",
                            "/v1/flm/devices",
                            None,
                            &AtomicBool::new(false),
                            std::time::Instant::now() + std::time::Duration::from_secs(2),
                        ) && device_report_confirms_npu(&body)
                        {
                            monitor_confirmed.store(true, Ordering::Relaxed);
                        }
                        std::thread::sleep(std::time::Duration::from_millis(400));
                    }
                })?;
            (active, confirmed, monitor)
        };
        let result = run(self.port, pid);
        #[cfg(windows)]
        let used_npu = {
            active.store(false, Ordering::Relaxed);
            let _ = monitor.join();
            confirmed.load(Ordering::Relaxed)
        };
        #[cfg(target_os = "linux")]
        let used_npu = activity.completed_work();
        result.map(|output| (output, used_npu))
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        #[cfg(any(target_os = "windows", target_os = "linux"))]
        {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}

#[cfg(any(
    all(target_os = "windows", target_arch = "x86_64"),
    all(target_os = "linux", target_arch = "x86_64")
))]
#[derive(Deserialize)]
struct FlmTranscript {
    text: String,
    language: Option<String>,
    segments: Option<Vec<FlmSegment>>,
}
#[cfg(any(
    all(target_os = "windows", target_arch = "x86_64"),
    all(target_os = "linux", target_arch = "x86_64")
))]
#[derive(Deserialize)]
struct FlmSegment {
    start: f64,
    end: f64,
    text: String,
}

#[cfg(any(
    all(target_os = "windows", target_arch = "x86_64"),
    all(target_os = "linux", target_arch = "x86_64")
))]
fn seconds_to_ms(seconds: f64) -> io::Result<u64> {
    if !seconds.is_finite() || seconds < 0.0 || seconds > u64::MAX as f64 / 1000.0 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "FastFlowLM returned an invalid timestamp.",
        ));
    }
    Ok((seconds * 1000.0).round() as u64)
}

#[cfg(any(all(windows, target_arch = "x86_64"), test))]
fn device_report_confirms_npu(body: &[u8]) -> bool {
    let Ok(value) = serde_json::from_slice::<serde_json::Value>(body) else {
        return false;
    };
    let Some(npu) = value.get("devices").and_then(|devices| devices.get("npu")) else {
        return false;
    };
    let owned = npu
        .get("own_utilization_percent")
        .and_then(serde_json::Value::as_f64)
        .unwrap_or_default();
    let busy = value
        .get("server")
        .and_then(|server| server.get("accelerator_busy"))
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(false);
    busy && owned > 0.0
}

#[cfg(any(
    all(target_os = "windows", target_arch = "x86_64"),
    all(target_os = "linux", target_arch = "x86_64")
))]
pub(crate) fn reserve_loopback_port() -> io::Result<u16> {
    let listener = std::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))?;
    Ok(listener.local_addr()?.port())
}

#[cfg(any(
    all(target_os = "windows", target_arch = "x86_64"),
    all(target_os = "linux", target_arch = "x86_64")
))]
pub(crate) fn request_multipart(
    port: u16,
    pid: u32,
    path: &Path,
    bytes: Option<&[u8]>,
    endpoint: &str,
    options: TranscriptOptions<'_>,
    cancelled: &AtomicBool,
) -> io::Result<(u16, Vec<u8>)> {
    let TranscriptOptions {
        language,
        prompt,
        timeout,
        ..
    } = options;
    use std::time::Instant;
    let input_len = if let Some(bytes) = bytes {
        bytes.len() as u64
    } else {
        fs::metadata(path)?.len()
    };
    let boundary = format!(
        "sonafolio-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos()
    );
    let mut prefix = Vec::new();
    let fastflowlm = endpoint == "/v1/audio/transcriptions";
    if fastflowlm {
        append_field(&mut prefix, &boundary, "model", "whisper-v3:turbo")?;
    }
    append_field(&mut prefix, &boundary, "response_format", "verbose_json")?;
    if let Some(language) =
        language.filter(|value| !value.is_empty() && (!fastflowlm || *value != "auto"))
    {
        append_field(&mut prefix, &boundary, "language", language)?;
    }
    if let Some(prompt) = prompt.filter(|value| !value.is_empty()) {
        append_field(&mut prefix, &boundary, "prompt", prompt)?;
    }
    prefix.extend_from_slice(format!("--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"audio.wav\"\r\nContent-Type: audio/wav\r\n\r\n").as_bytes());
    let suffix = format!("\r\n--{boundary}--\r\n");
    let content_length = prefix.len() as u64 + input_len + suffix.len() as u64;
    let deadline = Instant::now() + timeout;
    let mut stream = connect_verified(port, pid, deadline)?;
    stream.set_write_timeout(Some(std::time::Duration::from_secs(2)))?;
    stream.set_read_timeout(Some(std::time::Duration::from_millis(250)))?;
    write!(
        stream,
        "POST {endpoint} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\nContent-Type: multipart/form-data; boundary={boundary}\r\nContent-Length: {content_length}\r\n\r\n"
    )?;
    stream.write_all(&prefix)?;
    if let Some(bytes) = bytes {
        for chunk in bytes.chunks(64 * 1024) {
            check_cancelled(cancelled)?;
            check_deadline(deadline)?;
            stream.write_all(chunk)?;
        }
    } else {
        let mut file = File::open(path)?;
        let mut buffer = [0u8; 64 * 1024];
        loop {
            check_cancelled(cancelled)?;
            check_deadline(deadline)?;
            let count = file.read(&mut buffer)?;
            if count == 0 {
                break;
            }
            stream.write_all(&buffer[..count])?;
        }
    }
    stream.write_all(suffix.as_bytes())?;
    read_http_response(stream, deadline, cancelled)
}

#[cfg(any(
    all(target_os = "windows", target_arch = "x86_64"),
    all(target_os = "linux", target_arch = "x86_64")
))]
fn append_field(output: &mut Vec<u8>, boundary: &str, name: &str, value: &str) -> io::Result<()> {
    if value.contains(['\r', '\n', '\0']) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Invalid local speech multipart field.",
        ));
    }
    output.extend_from_slice(
        format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"{name}\"\r\n\r\n{value}\r\n"
        )
        .as_bytes(),
    );
    Ok(())
}

#[cfg(any(
    all(target_os = "windows", target_arch = "x86_64"),
    all(target_os = "linux", target_arch = "x86_64")
))]
pub(crate) fn request(
    port: u16,
    pid: u32,
    method: &str,
    path: &str,
    body: Option<&[u8]>,
    cancelled: &AtomicBool,
    deadline: std::time::Instant,
) -> io::Result<(u16, Vec<u8>)> {
    let mut stream = connect_verified(port, pid, deadline)?;
    stream.set_write_timeout(Some(std::time::Duration::from_secs(2)))?;
    stream.set_read_timeout(Some(std::time::Duration::from_secs(2)))?;
    let length = body.map_or(0, <[u8]>::len);
    write!(
        stream,
        "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\nContent-Length: {length}\r\n\r\n"
    )?;
    if let Some(body) = body {
        stream.write_all(body)?;
    }
    check_cancelled(cancelled)?;
    let deadline = deadline.min(std::time::Instant::now() + std::time::Duration::from_secs(2));
    read_http_response(stream, deadline, cancelled)
}

#[cfg(any(
    all(target_os = "windows", target_arch = "x86_64"),
    all(target_os = "linux", target_arch = "x86_64")
))]
fn connect_verified(
    port: u16,
    pid: u32,
    deadline: std::time::Instant,
) -> io::Result<std::net::TcpStream> {
    use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpStream};
    let address = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), port);
    let stream = TcpStream::connect_timeout(
        &address,
        deadline
            .saturating_duration_since(std::time::Instant::now())
            .min(std::time::Duration::from_secs(2)),
    )?;
    let peer = stream.peer_addr()?;
    if !peer.ip().is_loopback() || peer.port() != port {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "Local speech connection escaped loopback.",
        ));
    }
    #[cfg(windows)]
    let local_port = stream.local_addr()?.port();
    let check_until = std::time::Instant::now() + std::time::Duration::from_millis(500);
    loop {
        #[cfg(windows)]
        let owned = tcp_connection_owned_by(pid, port, local_port)?;
        #[cfg(target_os = "linux")]
        let owned = crate::linux_process_socket::child_owns_connection(pid, &stream);
        if owned {
            return Ok(stream);
        }
        if std::time::Instant::now() >= check_until || std::time::Instant::now() >= deadline {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "The accepted local speech TCP connection is not owned by the spawned child process.",
            ));
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
}

#[cfg(any(all(target_os = "windows", target_arch = "x86_64"), test))]
#[repr(C)]
#[derive(Clone, Copy)]
struct TcpRowOwnerPid {
    state: u32,
    local_addr: u32,
    local_port: u32,
    remote_addr: u32,
    remote_port: u32,
    pid: u32,
}

#[cfg(any(all(target_os = "windows", target_arch = "x86_64"), test))]
fn tcp_row_matches_peer(row: TcpRowOwnerPid, pid: u32, server_port: u16, client_port: u16) -> bool {
    let local = u16::from_be((row.local_port & 0xffff) as u16);
    let remote = u16::from_be((row.remote_port & 0xffff) as u16);
    let local_ip = std::net::Ipv4Addr::from(row.local_addr.to_ne_bytes());
    let remote_ip = std::net::Ipv4Addr::from(row.remote_addr.to_ne_bytes());
    row.state == 5
        && row.pid == pid
        && local == server_port
        && remote == client_port
        && local_ip.is_loopback()
        && remote_ip.is_loopback()
}

#[cfg(all(target_os = "windows", target_arch = "x86_64"))]
fn tcp_connection_owned_by(pid: u32, server_port: u16, client_port: u16) -> io::Result<bool> {
    #[link(name = "iphlpapi")]
    unsafe extern "system" {
        fn GetExtendedTcpTable(
            table: *mut core::ffi::c_void,
            size: *mut u32,
            order: i32,
            family: u32,
            class: u32,
            reserved: u32,
        ) -> u32;
    }
    const ERROR_INSUFFICIENT_BUFFER: u32 = 122;
    const TCP_TABLE_OWNER_PID_ALL: u32 = 5;
    let mut size = 0u32;
    // SAFETY: null buffer with zero size is the documented sizing call.
    let first = unsafe {
        GetExtendedTcpTable(
            std::ptr::null_mut(),
            &mut size,
            0,
            2,
            TCP_TABLE_OWNER_PID_ALL,
            0,
        )
    };
    if first != ERROR_INSUFFICIENT_BUFFER || size < 4 {
        return Err(io::Error::from_raw_os_error(first as i32));
    }
    let mut storage = vec![0u64; (size as usize).div_ceil(8)];
    // SAFETY: storage is aligned and at least the size returned by the sizing call.
    let result = unsafe {
        GetExtendedTcpTable(
            storage.as_mut_ptr().cast(),
            &mut size,
            0,
            2,
            TCP_TABLE_OWNER_PID_ALL,
            0,
        )
    };
    if result != 0 {
        return Err(io::Error::from_raw_os_error(result as i32));
    }
    let count = unsafe { std::ptr::read_unaligned(storage.as_ptr().cast::<u32>()) } as usize;
    let base = unsafe { (storage.as_ptr().cast::<u8>()).add(4) };
    let row_size = std::mem::size_of::<TcpRowOwnerPid>();
    if count > (size as usize).saturating_sub(4) / row_size {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "Windows TCP table was malformed.",
        ));
    }
    for index in 0..count {
        // SAFETY: the count and buffer size above bound each fixed-size row.
        let row = unsafe {
            std::ptr::read_unaligned(base.add(index * row_size).cast::<TcpRowOwnerPid>())
        };
        if tcp_row_matches_peer(row, pid, server_port, client_port) {
            return Ok(true);
        }
    }
    Ok(false)
}

#[cfg(any(
    all(target_os = "windows", target_arch = "x86_64"),
    all(target_os = "linux", target_arch = "x86_64")
))]
fn read_http_response(
    mut stream: std::net::TcpStream,
    deadline: std::time::Instant,
    cancelled: &AtomicBool,
) -> io::Result<(u16, Vec<u8>)> {
    const MAX_RESPONSE: usize = 16 * 1024 * 1024;
    let mut response = Vec::new();
    let mut buffer = [0u8; 64 * 1024];
    loop {
        check_cancelled(cancelled)?;
        check_deadline(deadline)?;
        match stream.read(&mut buffer) {
            Ok(0) => break,
            Ok(count) => {
                if response.len().saturating_add(count) > MAX_RESPONSE {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "Local speech response exceeded its size limit.",
                    ));
                }
                response.extend_from_slice(&buffer[..count]);
            }
            Err(error)
                if error.kind() == io::ErrorKind::TimedOut
                    || error.kind() == io::ErrorKind::WouldBlock =>
            {
                continue;
            }
            Err(error) => return Err(error),
        }
    }
    let split = response
        .windows(4)
        .position(|window| window == b"\r\n\r\n")
        .ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                "Local speech engine returned an invalid HTTP response.",
            )
        })?;
    let headers = std::str::from_utf8(&response[..split]).map_err(io::Error::other)?;
    let status = headers
        .lines()
        .next()
        .and_then(|line| line.split_whitespace().nth(1))
        .and_then(|value| value.parse::<u16>().ok())
        .ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                "Local speech engine returned an invalid HTTP status.",
            )
        })?;
    Ok((status, response[split + 4..].to_vec()))
}

#[cfg(any(
    all(target_os = "windows", target_arch = "x86_64"),
    all(target_os = "linux", target_arch = "x86_64")
))]
fn check_deadline(deadline: std::time::Instant) -> io::Result<()> {
    if std::time::Instant::now() >= deadline {
        Err(io::Error::new(
            io::ErrorKind::TimedOut,
            "Local speech transcription timed out.",
        ))
    } else {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vendor_validation_requires_a_ready_amd_xdna2_stack() {
        let report = parse_device_validation(
            br#"{"amd_device_found":true,"npu_driver_ok":true,"npu_platform":"aie2p","object":"npu_stack_validation","platform":"windows","ready":true}"#,
        )
        .unwrap();
        assert!(report.supports_whisper_npu2());

        for invalid in [
            br#"{"amd_device_found":false,"npu_driver_ok":true,"npu_platform":"aie2p","platform":"windows","ready":false}"#.as_slice(),
            br#"{"amd_device_found":true,"npu_driver_ok":false,"npu_platform":"aie2p","platform":"windows","ready":false}"#,
            br#"{"amd_device_found":true,"npu_driver_ok":true,"npu_platform":"aie2","platform":"windows","ready":true}"#,
            br#"{"amd_device_found":true,"npu_driver_ok":true,"npu_platform":"aie2p","platform":"linux","ready":true}"#,
            br#"{"amd_device_found":true,"npu_driver_ok":true,"npu_platform":"aie2p","platform":"windows","ready":true,"devices":{"npu":{"busy":true}}}"#,
        ] {
            assert!(!parse_device_validation(invalid)
                .unwrap()
                .supports_whisper_npu2());
        }
        assert!(parse_device_validation(br#"{"ready":true}"#).is_err());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn linux_validation_requires_kernel_firmware_columns_and_detected_npu() {
        let valid = parse_device_validation(br#"{"all_fw_ok":true,"amd_device_found":true,"devices":[{"device":"/dev/accel/accel0"}],"enough_cols":true,"kernel_ok":true,"memlock_ok":true,"npu_platform":"aie2p","object":"npu_stack_validation","platform":"linux","ready":true}"#).unwrap();
        assert!(valid.supports_linux_whisper_npu2());
        for invalid in [
            br#"{"all_fw_ok":true,"amd_device_found":false,"enough_cols":true,"kernel_ok":true,"npu_platform":"aie2p","platform":"linux","ready":false}"#.as_slice(),
            br#"{"all_fw_ok":false,"amd_device_found":true,"enough_cols":true,"kernel_ok":true,"npu_platform":"aie2p","platform":"linux","ready":false}"#,
            br#"{"all_fw_ok":true,"amd_device_found":true,"enough_cols":false,"kernel_ok":true,"npu_platform":"aie2p","platform":"linux","ready":false}"#,
            br#"{"all_fw_ok":true,"amd_device_found":true,"enough_cols":true,"kernel_ok":false,"npu_platform":"aie2p","platform":"linux","ready":false}"#,
            br#"{"all_fw_ok":true,"amd_device_found":true,"enough_cols":true,"kernel_ok":true,"memlock_ok":false,"npu_platform":"aie2p","platform":"linux","ready":false}"#,
        ] {
            assert!(!parse_device_validation(invalid).unwrap().supports_linux_whisper_npu2());
        }
    }

    #[test]
    fn model_runtime_version_check_accepts_compatible_v1_updates() {
        assert!(compatible_model_runtime_version("1.0.14"));
        assert!(compatible_model_runtime_version("1.1.0"));
        assert!(!compatible_model_runtime_version("1.0.13"));
        assert!(!compatible_model_runtime_version("2.0.0"));
        assert!(!compatible_model_runtime_version("not-a-version"));
    }

    #[test]
    fn updated_runtime_receipt_detects_missing_changed_and_unlisted_files() {
        let directory = tempfile::tempdir().unwrap();
        let executable = directory.path().join(EXECUTABLE);
        let npu =
            directory
                .path()
                .join(if cfg!(all(target_os = "linux", target_arch = "x86_64")) {
                    "lib/libwhisper_npu.so"
                } else {
                    "whisper_npu.dll"
                });
        if cfg!(all(target_os = "linux", target_arch = "x86_64")) {
            fs::create_dir(directory.path().join("lib")).unwrap();
            for name in ["flm-real", "model_info.json", "model_list.json"] {
                fs::write(directory.path().join(name), b"runtime dependency").unwrap();
            }
        }
        let xclbin = directory
            .path()
            .join("xclbins/Whisper-V3-Turbo-NPU2/encoder_mm.xclbin");
        fs::create_dir_all(xclbin.parent().unwrap()).unwrap();
        fs::write(&executable, b"publisher executable").unwrap();
        fs::write(&npu, b"npu plugin").unwrap();
        fs::write(&xclbin, b"whisper NPU image").unwrap();
        let receipt = UpdatedRuntimeReceipt {
            version: "1.0.17".into(),
            model_revision: MODEL_REVISION.into(),
            files: collect_runtime_files(directory.path(), &AtomicBool::new(false)).unwrap(),
        };
        serde_json::to_writer(
            File::create(directory.path().join(UPDATED_RUNTIME_RECEIPT)).unwrap(),
            &receipt,
        )
        .unwrap();
        verify_updated_runtime(&executable, &AtomicBool::new(false)).unwrap();

        fs::write(&npu, b"modified plugin").unwrap();
        assert_eq!(
            verify_updated_runtime(&executable, &AtomicBool::new(false))
                .unwrap_err()
                .kind(),
            io::ErrorKind::InvalidData
        );
        fs::write(&npu, b"npu plugin").unwrap();
        fs::write(directory.path().join("unexpected.dll"), b"unlisted").unwrap();
        assert_eq!(
            verify_updated_runtime(&executable, &AtomicBool::new(false))
                .unwrap_err()
                .kind(),
            io::ErrorKind::InvalidData
        );
    }

    #[cfg(all(target_os = "windows", target_arch = "x86_64"))]
    #[test]
    fn synthetic_fastflow_health_audio_is_a_valid_pcm_wav() {
        let wav = qualification_wav();
        assert_eq!(&wav[..4], b"RIFF");
        assert_eq!(&wav[8..12], b"WAVE");
        assert_eq!(u32::from_le_bytes(wav[40..44].try_into().unwrap()), 160_000);
        assert_eq!(wav.len(), 160_044);
    }

    #[test]
    fn runtime_and_model_are_independently_pinned_and_estimated() {
        assert_eq!(ASSET.backend, Compute::FastFlowLmNpu);
        assert_eq!(ASSET.version, "1.0.17");
        if cfg!(all(target_os = "linux", target_arch = "x86_64")) {
            assert_eq!(ASSET.bytes, 732_505_828);
        } else {
            assert_eq!(ASSET.bytes, 720_673_681);
        }
        assert_eq!(MODEL_REVISION, "611f2e150c4d61fc52780c17cd2f1d2c1675fd74");
        assert_eq!(
            MODEL_FILES.iter().map(|file| file.bytes).sum::<u64>(),
            MODEL_BYTES
        );
        assert_eq!(
            MODEL_FILES.iter().map(|file| file.name).collect::<Vec<_>>(),
            [
                "README.md",
                "config.json",
                "tokenizer.json",
                "tokenizer_config.json",
                "model.q4nx"
            ]
        );
        assert!(MODEL_FILES.iter().all(|file| file.sha256.len() == 64));
        assert!(extract_member(
            "xclbins/Whisper-V3-Turbo-NPU2/encoder_mm.xclbin"
        ));
        assert!(extract_member("xclbins/Qwen3-NPU2/layer.xclbin"));
    }

    #[test]
    fn telemetry_requires_same_process_npu_activity_during_inference() {
        assert!(device_report_confirms_npu(br#"{"devices":{"npu":{"own_utilization_percent":4.2}},"server":{"accelerator_busy":true}}"#));
        assert!(!device_report_confirms_npu(br#"{"devices":{"npu":{"own_utilization_percent":0},"gpu":{"utilization_percent":90}},"server":{"accelerator_busy":true}}"#));
        assert!(!device_report_confirms_npu(br#"{"devices":{"npu":{"utilization_percent":90,"own_utilization_percent":0}},"server":{"accelerator_busy":false}}"#));
    }

    #[cfg(not(all(target_os = "windows", target_arch = "x86_64")))]
    #[test]
    fn non_windows_session_fails_closed_without_launching_a_process() {
        let error = match Session::start(
            Path::new("/does/not/need/to/exist/flm.exe"),
            Path::new("/does/not/need/to/exist/model"),
            std::time::Duration::from_secs(5),
            &AtomicBool::new(false),
        ) {
            Ok(_) => panic!("FastFlowLM started without a verified executable."),
            Err(error) => error,
        };
        assert_eq!(
            error.kind(),
            if cfg!(all(target_os = "linux", target_arch = "x86_64")) {
                io::ErrorKind::InvalidInput
            } else {
                io::ErrorKind::Unsupported
            }
        );
    }

    #[test]
    fn peer_pid_contract_matches_the_exact_loopback_connection_tuple() {
        let row = TcpRowOwnerPid {
            state: 5,
            local_addr: u32::from_ne_bytes([127, 0, 0, 1]),
            local_port: u32::from(8123u16.to_be()),
            remote_addr: u32::from_ne_bytes([127, 0, 0, 1]),
            remote_port: u32::from(49152u16.to_be()),
            pid: 321,
        };
        assert!(tcp_row_matches_peer(row, 321, 8123, 49152));
        assert!(!tcp_row_matches_peer(row, 999, 8123, 49152));
        assert!(!tcp_row_matches_peer(row, 321, 8124, 49152));
        assert!(!tcp_row_matches_peer(
            TcpRowOwnerPid {
                local_addr: u32::from_ne_bytes([10, 0, 0, 1]),
                ..row
            },
            321,
            8123,
            49152
        ));
    }

    #[test]
    fn rejects_windows_path_escape_and_reserved_names() {
        for path in [
            "../escape.dll",
            "C:/outside.dll",
            "xclbins\\escape",
            "CON/file.dll",
        ] {
            assert!(safe_archive_name(path, false).is_err(), "{path}");
        }
        assert_eq!(
            safe_archive_name("xclbins/Whisper-V3-Turbo-NPU2/encoder_mm.xclbin", false).unwrap(),
            "xclbins/Whisper-V3-Turbo-NPU2/encoder_mm.xclbin"
        );
    }

    #[test]
    fn stages_the_real_pinned_publisher_archive_when_supplied() {
        let temp = tempfile::tempdir().unwrap();
        let cancel = AtomicBool::new(false);
        #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
        let downloaded = std::env::var_os("SONAFOLIO_TEST_FASTFLOWLM_PUBLISHER").map(|_| {
            download_to_temp(
                ARCHIVE_URL,
                ARCHIVE_BYTES,
                ARCHIVE_SHA256,
                temp.path(),
                &cancel,
                &AtomicU64::new(0),
            )
            .unwrap()
        });
        let supplied = std::env::var_os("SONAFOLIO_FASTFLOWLM_ARCHIVE").map(PathBuf::from);
        #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
        let supplied = supplied.or_else(|| downloaded.as_ref().map(|file| file.path().to_owned()));
        let Some(path) = supplied else {
            return;
        };
        let stage = tempfile::tempdir_in(temp.path()).unwrap();
        let mut archive = File::open(&path).unwrap();
        crate::download::verify_contents_with_progress(
            &mut archive,
            ARCHIVE_BYTES,
            ARCHIVE_SHA256,
            &cancel,
            None,
        )
        .unwrap();
        #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
        let files =
            extract_runtime_linux(File::open(path).unwrap(), stage.path(), &cancel).unwrap();
        #[cfg(not(all(target_os = "linux", target_arch = "x86_64")))]
        let files = extract_runtime(File::open(path).unwrap(), stage.path(), &cancel).unwrap();
        let executable = stage.path().join(EXECUTABLE);
        let digest = files.iter().find(|file| file.name == EXECUTABLE).unwrap();
        assert_eq!(digest.sha256, hash_path(&executable).unwrap());
        assert!(required_runtime_files(&files));
        assert!(stage.path().join("LICENSE_BINARY.txt").is_file());
        assert!(stage.path().join("LICENSE_RUNTIME.txt").is_file());
        assert!(stage.path().join("THIRD_PARTY_NOTICES.txt").is_file());
        assert!(
            stage
                .path()
                .join("xclbins/Whisper-V3-Turbo-NPU2/encoder_mm.xclbin")
                .is_file()
        );
        #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
        {
            let receipt = InstallManifest {
                version: VERSION.into(),
                archive_sha256: ARCHIVE_SHA256.into(),
                flm_sha256: digest.sha256.clone(),
                model_revision: MODEL_REVISION.into(),
                files,
            };
            serde_json::to_writer(File::create(stage.path().join(MANIFEST)).unwrap(), &receipt)
                .unwrap();
            verify_runtime_files_linux(stage.path(), &cancel).unwrap();
            assert_eq!(publisher_version(&executable).unwrap(), VERSION);
            fs::write(stage.path().join("lib/unlisted.so"), b"unlisted").unwrap();
            assert!(verify_runtime_files_linux(stage.path(), &cancel).is_err());
        }
    }

    #[test]
    fn validates_real_huggingface_model_files_when_supplied() {
        let Ok(path) = std::env::var("SONAFOLIO_FASTFLOWLM_MODEL") else {
            return;
        };
        verify_model_dir(Path::new(&path)).unwrap();
    }

    #[cfg(all(target_os = "windows", target_arch = "x86_64"))]
    #[test]
    fn native_pinned_flm_reports_no_amd_npu_when_supplied() {
        let Some(executable) = std::env::var_os("SONAFOLIO_FASTFLOWLM_EXE") else {
            return;
        };
        let report = probe_device(Path::new(&executable)).unwrap();
        assert!(
            !report.supports_whisper_npu2(),
            "the available RX 9070 XT/9800X3D system must not qualify as an AMD NPU"
        );
        assert!(!report.amd_device_found);
        assert!(!report.ready);
    }
}
