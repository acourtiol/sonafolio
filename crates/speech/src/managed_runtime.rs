//! Pinned, on-demand whisper.cpp command-line runtimes.

use crate::download::{check_cancelled, download_to_temp, verify_contents_with_progress};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::HashSet,
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    path::{Path, PathBuf},
    sync::OnceLock,
    sync::atomic::{AtomicBool, AtomicU64, Ordering},
};

pub mod fastflowlm;
pub mod rocm;

const VERSION: &str = "b5907";
const CPU_BYTES: u64 = 9_168_428;
const CPU_SHA256: &str = "ecca07b277d943e9b9f4712856a144b857271a6b333104e511e1988e80db582b";
const CPU_URL: &str =
    "https://github.com/ggml-org/whisper.cpp/releases/download/b5907/whisper-bin-x64.zip";
const CUDA_BYTES: u64 = 735_571_214;
const CUDA_SHA256: &str = "34f872ce724ca1ff0a4afca481853e5ee74250f8cb22153e499f953562846039";
const CUDA_URL: &str = "https://github.com/ggml-org/whisper.cpp/releases/download/b5907/whisper-bin-win-cuda-12.4.0-x64.zip";
// Lemonade's last published Windows Ryzen AI package is version 1.8.4. The newer
// whisper.cpp-amd repository has no downloadable releases, so keep this pin explicit.
const NPU_BYTES: u64 = 2_975_633;
const NPU_SHA256: &str = "d21330f246323d4b3e33cea9ba9565f309a5a77cfddcc4b7e170f719a214930a";
const NPU_URL: &str = "https://github.com/lemonade-sdk/whisper.cpp-builds/releases/download/v1.8.4/whisper-v1.8.4-windows-npu-x64.zip";
const MAX_EXPANDED_BYTES: u64 = 2 * 1024 * 1024 * 1024;
const MAX_MEMBERS: usize = 4096;
const MANIFEST: &str = "localscribe-runtime.json";

#[derive(Debug, Copy, Clone, Eq, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Compute {
    #[default]
    Automatic,
    Cpu,
    Vulkan,
    Cuda,
    Rocm,
    Metal,
    CoreMl,
    Npu,
    OpenVinoNpu,
    OpenVinoGpu,
    FastFlowLmNpu,
}

impl Compute {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Automatic => "automatic",
            Self::Cpu => "cpu",
            Self::Vulkan => "vulkan",
            Self::Cuda => "cuda",
            Self::Rocm => "rocm",
            Self::Metal => "metal",
            Self::CoreMl => "coreml",
            Self::Npu => "npu",
            Self::OpenVinoNpu => "openvino-npu",
            Self::OpenVinoGpu => "openvino-gpu",
            Self::FastFlowLmNpu => "fastflowlm-npu",
        }
    }
}

#[derive(Debug, Copy, Clone, Eq, PartialEq)]
pub struct RuntimeAsset {
    pub backend: Compute,
    pub version: &'static str,
    pub bytes: u64,
    pub archive: &'static str,
    pub sha256: &'static str,
    pub url: &'static str,
}

const CPU: RuntimeAsset = RuntimeAsset {
    backend: Compute::Cpu,
    version: VERSION,
    bytes: CPU_BYTES,
    archive: "whisper-bin-x64.zip",
    sha256: CPU_SHA256,
    url: CPU_URL,
};
const CUDA: RuntimeAsset = RuntimeAsset {
    backend: Compute::Cuda,
    version: VERSION,
    bytes: CUDA_BYTES,
    archive: "whisper-bin-win-cuda-12.4.0-x64.zip",
    sha256: CUDA_SHA256,
    url: CUDA_URL,
};
const NPU: RuntimeAsset = RuntimeAsset {
    backend: Compute::Npu,
    version: "1.8.4",
    bytes: NPU_BYTES,
    archive: "whisper-v1.8.4-windows-npu-x64.zip",
    sha256: NPU_SHA256,
    url: NPU_URL,
};

static ASSETS: OnceLock<Vec<RuntimeAsset>> = OnceLock::new();

/// Available managed packages for this host. Windows x64 has CPU, CUDA 12.4 and
/// Lemonade's pinned Ryzen AI 300-series NPU helper.
pub fn available() -> &'static [RuntimeAsset] {
    #[cfg(all(target_os = "windows", target_arch = "x86_64"))]
    {
        ASSETS.get_or_init(|| {
            [CPU, CUDA, NPU, fastflowlm::ASSET]
                .into_iter()
                .chain(rocm::available_assets().iter().copied())
                .collect()
        })
    }
    #[cfg(not(all(target_os = "windows", target_arch = "x86_64")))]
    {
        let _ = &ASSETS;
        &[]
    }
}

/// Available ROCm assets are deliberately selected from discovered adapter names;
/// their multi-archive payloads are not presented through the generic file picker.
pub fn rocm_asset_for_adapters(adapters: &[String]) -> Option<rocm::RocmAsset> {
    #[cfg(all(target_os = "windows", target_arch = "x86_64"))]
    {
        rocm::asset_for_adapters(adapters)
    }
    #[cfg(not(all(target_os = "windows", target_arch = "x86_64")))]
    {
        let _ = adapters;
        None
    }
}

#[derive(Debug, Serialize, Deserialize)]
struct InstalledManifest {
    backend: Compute,
    version: String,
    archive_sha256: String,
    files: Vec<InstalledFile>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct InstalledFile {
    name: String,
    bytes: u64,
    sha256: String,
}

fn runtime_dir(root: &Path, asset: &RuntimeAsset) -> PathBuf {
    if asset.backend == Compute::Rocm {
        return root
            .join("whisper.cpp")
            .join(format!("rocm-{}-{}", asset.version, asset.archive));
    }
    root.join("whisper.cpp")
        .join(format!("{}-{}", asset.backend.as_str(), asset.version))
}

fn installed_pin<'a>(root: &Path, asset: &'a RuntimeAsset) -> &'a RuntimeAsset {
    if fs::symlink_metadata(runtime_dir(root, asset)).is_err() {
        match asset.backend {
            Compute::Cpu if asset == &CPU => &RuntimeAsset {
                version: "b5454",
                sha256: "6ba69e3482d7826214f90a6a9c84ca07782aec1e1d0c6a7c30c994fd5d816ccb",
                ..CPU
            },
            Compute::Cuda if asset == &CUDA => &RuntimeAsset {
                version: "b5454",
                sha256: "afef0b881c500958921c3f5523b50e59ee2ec9b6f5cbd25b324c51ed308a957a",
                ..CUDA
            },
            _ => asset,
        }
    } else {
        asset
    }
}

/// Read the version actually installed by recommended or offline CUDA setup.
pub fn installed_cuda_version(root: &Path) -> Option<&'static str> {
    let asset = installed_pin(root, &CUDA);
    installed_executable(root, asset).map(|_| asset.version)
}

/// Return an installed executable only when its manifest and installed payload match the pin.
pub fn installed_executable(root: &Path, asset: &RuntimeAsset) -> Option<PathBuf> {
    if asset.backend == Compute::FastFlowLmNpu {
        return fastflowlm::installed_executable(root, asset);
    }
    if asset.backend == Compute::Rocm {
        return rocm::installed_executable(root, asset);
    }
    let asset = installed_pin(root, asset);
    let directory = runtime_dir(root, asset);
    let manifest: InstalledManifest =
        serde_json::from_reader(File::open(directory.join(MANIFEST)).ok()?).ok()?;
    if manifest.backend != asset.backend
        || manifest.version != asset.version
        || !manifest.archive_sha256.eq_ignore_ascii_case(asset.sha256)
    {
        return None;
    }
    let mut has_cli = false;
    for file in manifest.files {
        if !is_payload_name(&file.name) {
            return None;
        }
        let path = directory.join(&file.name);
        let metadata = fs::symlink_metadata(&path).ok()?;
        if !metadata.is_file() || metadata.len() != file.bytes {
            return None;
        }
        if file.name.eq_ignore_ascii_case("whisper-cli.exe") {
            let mut input = File::open(path).ok()?;
            if hash_file(&mut input, &AtomicBool::new(false), None).ok()?.1 != file.sha256 {
                return None;
            }
            has_cli = true;
        }
    }
    has_cli.then(|| directory.join("whisper-cli.exe"))
}

/// Install one of the pinned archives and atomically publish its curated payload.
/// `archive_override` is intended for offline installs and tests; pins are always enforced.
pub fn install(
    root: &Path,
    asset: &RuntimeAsset,
    archive_override: Option<&Path>,
    cancelled: &AtomicBool,
    received: &AtomicU64,
) -> io::Result<PathBuf> {
    if asset.backend == Compute::FastFlowLmNpu {
        return fastflowlm::install(root, asset, archive_override, cancelled, received);
    }
    if asset.backend == Compute::Rocm {
        if archive_override.is_some() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "ROCm uses three separately verified archives and cannot be installed from one archive.",
            ));
        }
        let rocm_asset = rocm::asset_for_runtime(asset).ok_or_else(|| {
            io::Error::new(io::ErrorKind::InvalidInput, "Unknown ROCm runtime pin.")
        })?;
        return rocm::install(root, rocm_asset, None, cancelled, received);
    }
    if ![CPU, CUDA, NPU].contains(asset) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Unknown whisper runtime pin.",
        ));
    }
    check_cancelled(cancelled)?;
    let target = runtime_dir(root, asset);
    if target.exists() {
        if manifest_matches(&target, asset) {
            if let Err(error) = verify_installed(root, asset, cancelled) {
                if error.kind() == io::ErrorKind::Interrupted {
                    return Err(error);
                }
                return Err(repair_error(&target, &error.to_string()));
            }
            return installed_executable(root, asset).ok_or_else(|| {
                repair_error(
                    &target,
                    "the runtime passed file hashing but failed its inventory check",
                )
            });
        }
        return Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            format!(
                "A directory already exists at {} and does not have this runtime's manifest. It was not overwritten. Review its contents, then move or remove it before retrying installation.",
                target.display()
            ),
        ));
    }
    let parent = root.join("whisper.cpp");
    fs::create_dir_all(&parent)?;

    // Both archive download and extracted files live on the destination volume.
    let stage = tempfile::Builder::new()
        .prefix(".runtime-stage-")
        .tempdir_in(&parent)?;
    let archive_file;
    if let Some(path) = archive_override {
        let mut file = File::open(path)?;
        verify_contents_with_progress(
            &mut file,
            asset.bytes,
            asset.sha256,
            cancelled,
            Some(received),
        )?;
        archive_file = file;
    } else {
        let archive = download_to_temp(
            asset.url,
            asset.bytes,
            asset.sha256,
            stage.path(),
            cancelled,
            received,
        )?;
        archive_file = archive.reopen()?;
    }
    check_cancelled(cancelled)?;
    publish_archive(root, asset, archive_file, cancelled)
}

fn publish_archive(
    root: &Path,
    asset: &RuntimeAsset,
    archive_file: File,
    cancelled: &AtomicBool,
) -> io::Result<PathBuf> {
    let parent = root.join("whisper.cpp");
    fs::create_dir_all(&parent)?;
    let target = runtime_dir(root, asset);
    if target.exists() {
        return Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            format!(
                "A runtime directory already exists at {}. It was not overwritten.",
                target.display()
            ),
        ));
    }
    let stage = tempfile::Builder::new()
        .prefix(".runtime-stage-")
        .tempdir_in(&parent)?;
    let files = extract_payload(archive_file, stage.path(), cancelled)?;
    write_manifest(stage.path(), asset, asset.sha256, &files)?;
    check_cancelled(cancelled)?;
    let staged = stage.keep();
    match fs::rename(&staged, &target) {
        Ok(()) => {}
        Err(error) => {
            let _ = fs::remove_dir_all(&staged);
            if target.exists() {
                return Err(io::Error::new(
                    io::ErrorKind::AlreadyExists,
                    format!(
                        "A runtime directory appeared at {} during installation. It was not overwritten.",
                        target.display()
                    ),
                ));
            }
            return Err(error);
        }
    }
    if let Err(error) = verify_installed(root, asset, cancelled) {
        let _ = fs::remove_dir_all(&target);
        if error.kind() == io::ErrorKind::Interrupted {
            return Err(error);
        }
        return Err(repair_error(&target, &error.to_string()));
    }
    installed_executable(root, asset).ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            "Installed runtime failed its post-install check.",
        )
    })
}

fn verify_installed(root: &Path, asset: &RuntimeAsset, cancelled: &AtomicBool) -> io::Result<()> {
    let directory = runtime_dir(root, asset);
    let manifest: InstalledManifest =
        serde_json::from_reader(File::open(directory.join(MANIFEST))?)
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
    if manifest.backend != asset.backend
        || manifest.version != asset.version
        || !manifest.archive_sha256.eq_ignore_ascii_case(asset.sha256)
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "Runtime manifest does not match the pinned archive.",
        ));
    }
    for file in manifest.files {
        check_cancelled(cancelled)?;
        if !is_payload_name(&file.name) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "Runtime manifest contains an unexpected file.",
            ));
        }
        let path = directory.join(&file.name);
        let metadata = fs::symlink_metadata(&path)?;
        if !metadata.is_file() || metadata.len() != file.bytes {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("Runtime file {} is missing or has changed size.", file.name),
            ));
        }
        let mut input = File::open(path)?;
        let (_, digest) = hash_file(&mut input, cancelled, None)?;
        if digest != file.sha256 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("Runtime file {} failed integrity verification.", file.name),
            ));
        }
    }
    Ok(())
}

fn manifest_matches(directory: &Path, asset: &RuntimeAsset) -> bool {
    let Ok(file) = File::open(directory.join(MANIFEST)) else {
        return false;
    };
    let Ok(manifest) = serde_json::from_reader::<_, InstalledManifest>(file) else {
        return false;
    };
    manifest.backend == asset.backend
        && manifest.version == asset.version
        && manifest.archive_sha256.eq_ignore_ascii_case(asset.sha256)
}

fn repair_error(directory: &Path, detail: &str) -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        format!(
            "The managed runtime at {} is incomplete or was modified ({detail}). Remove that runtime directory and retry installation.",
            directory.display()
        ),
    )
}

fn extract_payload(
    archive_file: File,
    destination: &Path,
    cancelled: &AtomicBool,
) -> io::Result<Vec<InstalledFile>> {
    let mut archive = zip::ZipArchive::new(archive_file).map_err(|error| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            format!("Invalid runtime ZIP: {error}"),
        )
    })?;
    if archive.len() > MAX_MEMBERS {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "Runtime archive has too many members.",
        ));
    }
    let mut seen = HashSet::new();
    let mut files = Vec::new();
    let mut expanded = 0u64;
    let mut buffer = [0; 65536];
    for index in 0..archive.len() {
        check_cancelled(cancelled)?;
        let mut entry = archive.by_index(index).map_err(zip_error)?;
        let raw_name = entry.name().map_err(zip_error)?.into_owned();
        if entry.encrypted()
            || entry.is_symlink()
            || entry.external_attributes() & 0x400 != 0
            || entry.unix_mode().is_some_and(|mode| {
                let kind = mode & 0o170000;
                kind != 0 && kind != 0o100000 && kind != 0o040000
            })
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "Runtime archive contains an encrypted entry or symlink.",
            ));
        }
        let name = normalized_member(&raw_name, entry.is_dir())?;
        let folded = name.to_ascii_lowercase();
        if !seen.insert(folded) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "Runtime archive contains duplicate paths.",
            ));
        }
        if entry.is_dir() {
            if name != "Release" {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "Runtime archive contains an unexpected directory.",
                ));
            }
            continue;
        }
        // Upstream ggml.org archives use Release/, while Lemonade's verified NPU
        // archive intentionally contains its binaries at the archive root.
        let leaf = name.strip_prefix("Release/").unwrap_or(&name);
        if !is_archive_member(leaf) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "Runtime archive contains an unexpected member.",
            ));
        }
        let declared = entry.size();
        expanded = expanded
            .checked_add(declared)
            .filter(|total| *total <= MAX_EXPANDED_BYTES)
            .ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::InvalidData,
                    "Runtime archive expands beyond the safety limit.",
                )
            })?;
        let wanted = leaf.eq_ignore_ascii_case("whisper-cli.exe")
            || leaf.to_ascii_lowercase().ends_with(".dll");
        if !wanted {
            // Upstream also packages unrelated test and benchmark executables. Validate their
            // names and archive metadata, but never extract or run them.
            continue;
        }
        let target = destination.join(leaf);
        let mut output = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&target)?;
        let mut digest = Sha256::new();
        let mut copied = 0u64;
        loop {
            check_cancelled(cancelled)?;
            let count = entry.read(&mut buffer)?;
            if count == 0 {
                break;
            }
            copied = copied
                .checked_add(count as u64)
                .filter(|value| *value <= declared && *value <= MAX_EXPANDED_BYTES)
                .ok_or_else(|| {
                    io::Error::new(
                        io::ErrorKind::InvalidData,
                        "Runtime member exceeds its declared size.",
                    )
                })?;
            digest.update(&buffer[..count]);
            output.write_all(&buffer[..count])?;
        }
        if copied != declared {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "Runtime member size did not match its directory entry.",
            ));
        }
        output.sync_all()?;
        files.push(InstalledFile {
            name: leaf.to_owned(),
            bytes: copied,
            sha256: hex::encode(digest.finalize()),
        });
    }
    if !files
        .iter()
        .any(|file| file.name.eq_ignore_ascii_case("whisper-cli.exe"))
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "Runtime archive does not contain whisper-cli.exe.",
        ));
    }
    Ok(files)
}

fn normalized_member(name: &str, is_dir: bool) -> io::Result<String> {
    if name.is_empty()
        || name.contains('\\')
        || name.starts_with('/')
        || name.contains(':')
        || !name.is_ascii()
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "Runtime archive contains an unsafe path.",
        ));
    }
    let body = name.strip_suffix('/').unwrap_or(name);
    let parts: Vec<_> = body.split('/').collect();
    let expected_shape = if is_dir {
        parts.len() == 1 && parts[0] == "Release"
    } else {
        (parts.len() == 1 && !parts[0].is_empty()) || (parts.len() == 2 && parts[0] == "Release")
    };
    if !expected_shape
        || parts.iter().any(|part| {
            part.is_empty() || *part == "." || *part == ".." || part.ends_with([' ', '.'])
        })
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "Runtime archive contains an unsafe path.",
        ));
    }
    if is_dir {
        return Ok("Release".to_owned());
    }
    let leaf = *parts
        .last()
        .expect("validated archive path has a file name");
    let device_base = leaf.split('.').next().unwrap_or("").to_ascii_uppercase();
    if matches!(device_base.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || ["COM", "LPT"].iter().any(|prefix| {
            device_base.strip_prefix(prefix).is_some_and(|suffix| {
                matches!(suffix, "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9")
            })
        })
        || !leaf
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'))
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "Runtime archive contains an unsafe file name.",
        ));
    }
    Ok(name.to_owned())
}

fn is_payload_name(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    let device_base = name.split('.').next().unwrap_or("").to_ascii_uppercase();
    !name.is_empty()
        && name.is_ascii()
        && !name.ends_with([' ', '.'])
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'))
        && !matches!(device_base.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        && !["COM", "LPT"].iter().any(|prefix| {
            device_base.strip_prefix(prefix).is_some_and(|suffix| {
                matches!(suffix, "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9")
            })
        })
        && (lower == "whisper-cli.exe" || lower.ends_with(".dll"))
}

fn is_archive_member(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower.ends_with(".dll") || lower.ends_with(".exe")
}

fn write_manifest(
    directory: &Path,
    asset: &RuntimeAsset,
    digest: &str,
    files: &[InstalledFile],
) -> io::Result<()> {
    let manifest = InstalledManifest {
        backend: asset.backend,
        version: asset.version.to_owned(),
        archive_sha256: digest.to_owned(),
        files: files.to_vec(),
    };
    let bytes = serde_json::to_vec(&manifest).map_err(io::Error::other)?;
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(directory.join(MANIFEST))?;
    file.write_all(&bytes)?;
    file.sync_all()
}

fn hash_file(
    file: &mut File,
    cancelled: &AtomicBool,
    mut received: Option<&mut AtomicU64>,
) -> io::Result<(u64, String)> {
    let mut digest = Sha256::new();
    let mut buffer = [0; 65536];
    let mut bytes = 0u64;
    loop {
        check_cancelled(cancelled)?;
        let count = file.read(&mut buffer)?;
        if count == 0 {
            break;
        }
        bytes += count as u64;
        if let Some(progress) = received.as_deref_mut() {
            progress.store(bytes, Ordering::Relaxed);
        }
        digest.update(&buffer[..count]);
    }
    Ok((bytes, hex::encode(digest.finalize())))
}

fn zip_error(error: zip::result::ZipError) -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        format!("Invalid runtime ZIP: {error}"),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;
    use zip::write::SimpleFileOptions;

    fn archive(entries: &[(&str, &[u8])]) -> Vec<u8> {
        let mut writer = zip::ZipWriter::new(Cursor::new(Vec::new()));
        for (name, contents) in entries {
            writer
                .start_file(*name, SimpleFileOptions::default())
                .unwrap();
            writer.write_all(contents).unwrap();
        }
        writer.finish().unwrap().into_inner()
    }

    fn synthetic_asset(contents: &[u8]) -> RuntimeAsset {
        RuntimeAsset {
            backend: Compute::Cpu,
            version: "test",
            bytes: contents.len() as u64,
            archive: "test.zip",
            sha256: Box::leak(hex::encode(Sha256::digest(contents)).into_boxed_str()),
            url: "https://invalid.test/test.zip",
        }
    }

    #[test]
    fn extracts_curated_payload_and_keeps_other_upstream_programs_out() {
        let root = tempfile::tempdir().unwrap();
        let bytes = archive(&[
            ("Release/whisper-cli.exe", b"cli"),
            ("Release/ggml.dll", b"dll"),
            ("Release/whisper-bench.exe", b"ignore"),
        ]);
        let asset = synthetic_asset(&bytes);
        let zip_path = root.path().join("archive.zip");
        fs::write(&zip_path, &bytes).unwrap();
        let exe = publish_archive(
            root.path(),
            &asset,
            File::open(zip_path).unwrap(),
            &AtomicBool::new(false),
        )
        .unwrap();
        assert_eq!(fs::read(&exe).unwrap(), b"cli");
        assert!(
            !root
                .path()
                .join("whisper.cpp/cpu-test/whisper-bench.exe")
                .exists()
        );
        assert!(installed_executable(root.path(), &asset).is_some());
        assert!(
            publish_archive(
                root.path(),
                &asset,
                File::open(root.path().join("archive.zip")).unwrap(),
                &AtomicBool::new(false),
            )
            .is_err()
        );
    }

    #[test]
    #[ignore = "set SONAFOLIO_TEST_WHISPER_CUDA to the official pinned Windows CUDA archive"]
    fn official_cuda_archive_installs_with_its_runtime_libraries() {
        let archive = PathBuf::from(std::env::var_os("SONAFOLIO_TEST_WHISPER_CUDA").unwrap());
        let root = tempfile::tempdir().unwrap();
        let executable = install(
            root.path(),
            &CUDA,
            Some(&archive),
            &AtomicBool::new(false),
            &AtomicU64::new(0),
        )
        .unwrap();
        assert_eq!(
            installed_executable(root.path(), &CUDA).as_deref(),
            Some(executable.as_path())
        );
        let folder = executable.parent().unwrap();
        for name in [
            "ggml-cuda.dll",
            "cudart64_12.dll",
            "cublas64_12.dll",
            "cublasLt64_12.dll",
        ] {
            assert!(folder.join(name).is_file(), "{name}");
        }
    }

    #[test]
    fn extracts_the_pinned_root_level_ryzen_ai_archive() {
        assert_eq!(NPU.version, "1.8.4");
        assert_eq!(NPU.bytes, 2_975_633);
        assert_eq!(
            NPU.sha256,
            "d21330f246323d4b3e33cea9ba9565f309a5a77cfddcc4b7e170f719a214930a"
        );

        let root = tempfile::tempdir().unwrap();
        let bytes = archive(&[
            ("whisper-cli.exe", b"cli"),
            ("flexmlrt.dll", b"runtime"),
            ("whisper.dll", b"whisper"),
            ("whisper-server.exe", b"ignore"),
        ]);
        let mut asset = synthetic_asset(&bytes);
        asset.backend = Compute::Npu;
        let zip_path = root.path().join("amd-npu.zip");
        fs::write(&zip_path, &bytes).unwrap();
        let executable = publish_archive(
            root.path(),
            &asset,
            File::open(zip_path).unwrap(),
            &AtomicBool::new(false),
        )
        .unwrap();
        assert_eq!(fs::read(executable).unwrap(), b"cli");
        assert_eq!(
            fs::read(runtime_dir(root.path(), &asset).join("flexmlrt.dll")).unwrap(),
            b"runtime"
        );
        assert!(
            !runtime_dir(root.path(), &asset)
                .join("whisper-server.exe")
                .exists()
        );
        assert!(installed_executable(root.path(), &asset).is_some());
    }

    #[test]
    fn full_install_verification_detects_same_size_dll_tampering() {
        let root = tempfile::tempdir().unwrap();
        let bytes = archive(&[
            ("Release/whisper-cli.exe", b"cli"),
            ("Release/ggml.dll", b"dll"),
        ]);
        let asset = synthetic_asset(&bytes);
        let zip_path = root.path().join("archive.zip");
        fs::write(&zip_path, &bytes).unwrap();
        publish_archive(
            root.path(),
            &asset,
            File::open(zip_path).unwrap(),
            &AtomicBool::new(false),
        )
        .unwrap();
        fs::write(runtime_dir(root.path(), &asset).join("ggml.dll"), b"bad").unwrap();
        assert!(installed_executable(root.path(), &asset).is_some());
        let error = verify_installed(root.path(), &asset, &AtomicBool::new(false)).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
    }

    #[test]
    fn rejects_traversal_and_duplicate_members_without_publishing() {
        for entries in [
            vec![
                ("Release/whisper-cli.exe", b"cli".as_slice()),
                ("Release/../escape.dll", b"bad".as_slice()),
            ],
            vec![
                ("Release/whisper-cli.exe", b"cli".as_slice()),
                ("release/WHISPER-CLI.EXE", b"other".as_slice()),
            ],
        ] {
            let root = tempfile::tempdir().unwrap();
            let bytes = archive(&entries);
            let asset = synthetic_asset(&bytes);
            let error = extract_payload(
                File::open({
                    let p = root.path().join("a.zip");
                    fs::write(&p, bytes).unwrap();
                    p
                })
                .unwrap(),
                root.path(),
                &AtomicBool::new(false),
            )
            .unwrap_err();
            assert_eq!(error.kind(), io::ErrorKind::InvalidData);
            assert!(!runtime_dir(root.path(), &asset).exists());
        }
    }

    #[test]
    fn rejects_symlink_members() {
        let mut writer = zip::ZipWriter::new(Cursor::new(Vec::new()));
        writer
            .start_file(
                "Release/whisper-cli.exe",
                SimpleFileOptions::default().unix_permissions(0o100644),
            )
            .unwrap();
        writer.write_all(b"cli").unwrap();
        // add_symlink marks the creator system as Unix even when this test runs on Windows;
        // setting only Unix mode bits on a regular entry would produce a DOS-origin entry.
        writer
            .add_symlink(
                "Release/ggml.dll",
                "whisper-cli.exe",
                SimpleFileOptions::default(),
            )
            .unwrap();
        let bytes = writer.finish().unwrap().into_inner();
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("symlink.zip");
        fs::write(&path, bytes).unwrap();
        let error = extract_payload(
            File::open(path).unwrap(),
            root.path(),
            &AtomicBool::new(false),
        )
        .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
    }

    #[test]
    fn rejects_dos_reparse_point_attributes() {
        let mut writer = zip::ZipWriter::new(Cursor::new(Vec::new()));
        writer
            .start_file(
                "Release/whisper-cli.exe",
                SimpleFileOptions::default().external_attributes(0x20),
            )
            .unwrap();
        writer.write_all(b"cli").unwrap();
        writer
            .start_file(
                "Release/ggml.dll",
                SimpleFileOptions::default().external_attributes(0x400),
            )
            .unwrap();
        writer.write_all(b"dll").unwrap();
        let bytes = writer.finish().unwrap().into_inner();
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("reparse.zip");
        fs::write(&path, bytes).unwrap();
        let error = extract_payload(
            File::open(path).unwrap(),
            root.path(),
            &AtomicBool::new(false),
        )
        .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
    }

    #[test]
    fn refuses_to_overwrite_an_unrelated_runtime_tree() {
        let root = tempfile::tempdir().unwrap();
        let asset = RuntimeAsset {
            version: "b5907",
            ..CPU
        };
        let target = runtime_dir(root.path(), &asset);
        fs::create_dir_all(&target).unwrap();
        fs::write(target.join("user-data"), b"keep").unwrap();
        // The archive cannot verify against the official pin, so the existing-tree guard runs first.
        let error = install(
            root.path(),
            &asset,
            None,
            &AtomicBool::new(false),
            &AtomicU64::new(0),
        )
        .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(fs::read(target.join("user-data")).unwrap(), b"keep");
    }

    #[test]
    fn validates_real_cpu_archive_when_a_scratch_path_is_supplied() {
        let Some(path) = std::env::var_os("LOCALSCRIBE_WHISPER_RUNTIME_ZIP") else {
            return;
        };
        let root = tempfile::tempdir().unwrap();
        let mut archive = File::open(path).unwrap();
        verify_contents_with_progress(
            &mut archive,
            CPU.bytes,
            CPU.sha256,
            &AtomicBool::new(false),
            None,
        )
        .unwrap();
        let exe = publish_archive(root.path(), &CPU, archive, &AtomicBool::new(false)).unwrap();
        assert!(exe.is_file());
        assert!(runtime_dir(root.path(), &CPU).join("ggml.dll").is_file());
    }

    #[test]
    fn validates_real_ryzen_ai_archive_when_a_scratch_path_is_supplied() {
        let Some(path) = std::env::var_os("SONAFOLIO_RYZEN_AI_RUNTIME_ZIP") else {
            return;
        };
        let root = tempfile::tempdir().unwrap();
        let mut archive = File::open(path).unwrap();
        verify_contents_with_progress(
            &mut archive,
            NPU.bytes,
            NPU.sha256,
            &AtomicBool::new(false),
            None,
        )
        .unwrap();
        let exe = publish_archive(root.path(), &NPU, archive, &AtomicBool::new(false)).unwrap();
        assert!(exe.is_file());
        let installed = runtime_dir(root.path(), &NPU);
        assert!(installed.join("flexmlrt.dll").is_file());
        assert!(installed.join("whisper.dll").is_file());
        assert!(!installed.join("whisper-server.exe").exists());
    }
}
