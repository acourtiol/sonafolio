//! On-demand ROCm runtime payloads for supported AMD Windows adapters.
//!
//! The HIP executable, common ROCm libraries, and architecture-specific kernel
//! packages are pinned independently. Only the files needed by whisper.cpp are
//! installed; wheels and the upstream release ZIP are never unpacked wholesale.

use super::{Compute, InstalledFile, RuntimeAsset, check_cancelled, hash_file, write_manifest};
use crate::download::{download_to_temp_with_offset, verify_contents_with_progress};
use serde::Deserialize;
use sha2::Digest;
use std::{
    collections::{BTreeSet, HashSet},
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    path::{Path, PathBuf},
    sync::{
        OnceLock,
        atomic::{AtomicBool, AtomicU64},
    },
};

const MAX_MEMBERS: usize = 100_000;
const MAX_EXPANDED_BYTES: u64 = 4 * 1024 * 1024 * 1024;
const MANIFEST: &str = "localscribe-runtime.json";

#[derive(Debug, Deserialize)]
struct ArtifactPin {
    url: String,
    sha256: String,
    bytes: u64,
}

#[derive(Debug, Deserialize)]
struct DevicePin {
    architecture: String,
    adapters: Vec<String>,
    url: String,
    sha256: String,
    bytes: u64,
}

#[derive(Debug, Deserialize)]
struct RocmManifest {
    release: String,
    version: String,
    backend: ArtifactPin,
    libraries: ArtifactPin,
    devices: Vec<DevicePin>,
    #[serde(default)]
    legacy: Vec<LegacyReleasePin>,
}

#[derive(Debug, Deserialize)]
struct LegacyReleasePin {
    release: String,
    version: String,
    backend_sha256: String,
    libraries_sha256: String,
    devices: Vec<LegacyDevicePin>,
}

#[derive(Debug, Deserialize)]
struct LegacyDevicePin {
    architecture: String,
    sha256: String,
}

fn manifest() -> &'static RocmManifest {
    static PIN: OnceLock<RocmManifest> = OnceLock::new();
    PIN.get_or_init(|| {
        serde_json::from_str(include_str!("../../../../build/RocmRuntime.json"))
            .expect("bundled ROCm manifest is valid JSON")
    })
}

fn runtime_assets() -> &'static [RuntimeAsset] {
    static ASSETS: OnceLock<Vec<RuntimeAsset>> = OnceLock::new();
    ASSETS.get_or_init(|| {
        let manifest = manifest();
        let version =
            Box::leak(format!("{}-{}", manifest.release, manifest.version).into_boxed_str());
        manifest
            .devices
            .iter()
            .map(|device| RuntimeAsset {
                backend: Compute::Rocm,
                version,
                bytes: manifest.backend.bytes + manifest.libraries.bytes + device.bytes,
                archive: Box::leak(device.architecture.clone().into_boxed_str()),
                sha256: Box::leak(device.sha256.clone().into_boxed_str()),
                url: Box::leak(device.url.clone().into_boxed_str()),
            })
            .collect()
    })
}

#[cfg(all(target_os = "windows", target_arch = "x86_64"))]
pub(super) fn available_assets() -> &'static [RuntimeAsset] {
    runtime_assets()
}

/// A verified ROCm selection for one discovered DXGI adapter name.
#[derive(Debug, Clone, Copy)]
pub struct RocmAsset {
    pub runtime: &'static RuntimeAsset,
    pub architecture: &'static str,
    device_index: usize,
}

/// Match a DXGI adapter product name to an exactly supported architecture.
/// Matching is intentionally conservative and ignores no unknown device families.
pub fn asset_for_adapters(adapters: &[String]) -> Option<RocmAsset> {
    let matching = manifest()
        .devices
        .iter()
        .enumerate()
        .filter(|(_, device)| {
            adapters.iter().any(|adapter| {
                device.adapters.iter().any(|model| {
                    adapter
                        .to_ascii_lowercase()
                        .contains(&model.to_ascii_lowercase())
                })
            })
        })
        .map(|(index, _)| index)
        .collect::<BTreeSet<_>>();
    // Unknown names, PCI fingerprints, or mixed supported architectures are
    // not enough evidence to install a device-specific ROCm kernel bundle.
    if matching.len() != 1 {
        return None;
    }
    let index = *matching.first()?;
    let device = &manifest().devices[index];
    Some(RocmAsset {
        runtime: &runtime_assets()[index],
        architecture: device.architecture.as_str(),
        device_index: index,
    })
}

/// Prefer the ISA reported by AMD's installed OpenCL ICD; use product names only
/// when that driver probe is unavailable. Any unsupported or mixed device set is
/// rejected so the caller can keep its general Vulkan/CPU path.
pub fn asset_for_adapters_or_architectures(
    adapters: &[String],
    architectures: &[String],
) -> Option<RocmAsset> {
    if architectures.is_empty() {
        return asset_for_adapters(adapters);
    }
    let mut matching = BTreeSet::new();
    for architecture in architectures {
        let index = manifest()
            .devices
            .iter()
            .position(|device| device.architecture.eq_ignore_ascii_case(architecture))?;
        matching.insert(index);
    }
    if matching.len() != 1 {
        return None;
    }
    let index = *matching.first()?;
    Some(RocmAsset {
        runtime: &runtime_assets()[index],
        architecture: manifest().devices[index].architecture.as_str(),
        device_index: index,
    })
}

pub(super) fn asset_for_runtime(runtime: &RuntimeAsset) -> Option<RocmAsset> {
    runtime_assets()
        .iter()
        .enumerate()
        .find(|(_, candidate)| *candidate == runtime)
        .map(|(index, _)| RocmAsset {
            runtime: &runtime_assets()[index],
            architecture: manifest().devices[index].architecture.as_str(),
            device_index: index,
        })
}

/// Architecture-specific managed runtime ID used by the shared installation inventory.
pub fn runtime_directory(root: &Path, asset: &RocmAsset) -> PathBuf {
    root.join("whisper.cpp").join(format!(
        "rocm-{}-{}",
        asset.runtime.version, asset.architecture
    ))
}

fn packaged_seed() -> io::Result<PathBuf> {
    std::env::current_exe()?
        .parent()
        .map(|parent| parent.join("runtimes/whisper/rocm-seed/whisper-cli.exe"))
        .ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::NotFound,
                "Could not locate the app runtime directory.",
            )
        })
}

pub(super) fn installed_executable(root: &Path, runtime: &RuntimeAsset) -> Option<PathBuf> {
    let asset = asset_for_runtime(runtime)?;
    let current = runtime_directory(root, &asset);
    let device = &manifest().devices[asset.device_index];
    if let Some(executable) = verified_install(
        &current,
        runtime.version,
        &pin_digest(device, manifest().backend.sha256.as_str()),
    ) {
        return Some(executable);
    }

    // Keep using runtimes installed by earlier app builds until the managed 10.2.0
    // update has completed. Each release has its own independently pinned wheel hashes.
    manifest().legacy.iter().find_map(|release| {
        let old_device = release
            .devices
            .iter()
            .find(|candidate| candidate.architecture == asset.architecture)?;
        let version = format!("{}-{}", release.release, release.version);
        let directory = root.join("whisper.cpp").join(format!(
            "rocm-{}-{}-{}",
            release.release, release.version, asset.architecture
        ));
        verified_install(
            &directory,
            &version,
            &pin_digest_parts(
                &release.backend_sha256,
                &release.libraries_sha256,
                &old_device.sha256,
            ),
        )
    })
}

fn verified_install(directory: &Path, version: &str, digest: &str) -> Option<PathBuf> {
    let installed_manifest: super::InstalledManifest =
        serde_json::from_reader(File::open(directory.join(MANIFEST)).ok()?).ok()?;
    if installed_manifest.backend != Compute::Rocm
        || installed_manifest.version != version
        || !installed_manifest
            .archive_sha256
            .eq_ignore_ascii_case(digest)
    {
        return None;
    }
    let mut has_cli = false;
    for file in installed_manifest.files {
        validate_relative(&file.name).ok()?;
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

/// Download, validate and atomically publish the minimal ROCm runtime.
/// `offline_archives` is for qualification/tests and must contain backend, libraries,
/// and device wheels in that order; every pin is still checked before extraction.
pub fn install(
    root: &Path,
    asset: RocmAsset,
    offline_archives: Option<[&Path; 3]>,
    cancelled: &AtomicBool,
    received: &AtomicU64,
) -> io::Result<PathBuf> {
    let seed = packaged_seed()?;
    install_with_seed(root, asset, offline_archives, &seed, cancelled, received)
}

fn install_with_seed(
    root: &Path,
    asset: RocmAsset,
    offline_archives: Option<[&Path; 3]>,
    seed: &Path,
    cancelled: &AtomicBool,
    received: &AtomicU64,
) -> io::Result<PathBuf> {
    if asset.device_index >= manifest().devices.len()
        || asset.architecture != manifest().devices[asset.device_index].architecture
        || asset.runtime != &runtime_assets()[asset.device_index]
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Unknown ROCm architecture pin.",
        ));
    }
    check_cancelled(cancelled)?;
    let parent = root.join("whisper.cpp");
    fs::create_dir_all(&parent)?;
    let target = runtime_directory(root, &asset);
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
        .prefix(".rocm-stage-")
        .tempdir_in(&parent)?;
    if !fs::symlink_metadata(seed)?.file_type().is_file() {
        return Err(invalid(
            "The packaged ROCm whisper-cli seed is not a regular file.",
        ));
    }
    fs::copy(seed, stage.path().join("whisper-cli.exe"))?;
    let pins = manifest();
    let device = &pins.devices[asset.device_index];
    let specs = [
        (
            pins.backend.url.as_str(),
            pins.backend.bytes,
            pins.backend.sha256.as_str(),
        ),
        (
            pins.libraries.url.as_str(),
            pins.libraries.bytes,
            pins.libraries.sha256.as_str(),
        ),
        (device.url.as_str(), device.bytes, device.sha256.as_str()),
    ];
    let mut archives = Vec::with_capacity(3);
    let mut offset = 0u64;
    for (index, (url, bytes, digest)) in specs.iter().enumerate() {
        check_cancelled(cancelled)?;
        let file = if let Some(paths) = offline_archives {
            let mut input = File::open(paths[index])?;
            verify_contents_with_progress(&mut input, *bytes, digest, cancelled, Some(received))?;
            input
        } else {
            let file = download_to_temp_with_offset(
                url,
                *bytes,
                digest,
                stage.path(),
                offset,
                cancelled,
                received,
            )?;
            file.reopen()?
        };
        archives.push(file);
        offset = offset.saturating_add(*bytes);
    }
    let mut files = BTreeSet::from(["whisper-cli.exe".to_owned()]);
    extract_backend(archives.remove(0), stage.path(), cancelled, &mut files)?;
    extract_libraries(archives.remove(0), stage.path(), cancelled, &mut files)?;
    extract_device(
        archives.remove(0),
        stage.path(),
        cancelled,
        asset.architecture,
        &mut files,
    )?;
    if !files.contains("whisper-cli.exe")
        || !files
            .iter()
            .any(|name| name.starts_with("rocblas/library/"))
        || !files
            .iter()
            .any(|name| name.starts_with("hipblaslt/library/"))
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "ROCm archive is missing required kernel libraries.",
        ));
    }
    let manifest_files = files
        .iter()
        .map(|name| hash_installed(stage.path(), name, cancelled))
        .collect::<io::Result<Vec<_>>>()?;
    write_manifest(
        stage.path(),
        asset.runtime,
        &pin_digest(device, &pins.backend.sha256),
        &manifest_files,
    )?;
    check_cancelled(cancelled)?;
    let staged = stage.keep();
    match fs::rename(&staged, &target) {
        Ok(()) => Ok(target.join("whisper-cli.exe")),
        Err(error) => {
            let _ = fs::remove_dir_all(&staged);
            Err(error)
        }
    }
}

fn hash_installed(root: &Path, name: &str, cancelled: &AtomicBool) -> io::Result<InstalledFile> {
    let path = root.join(name);
    let mut file = File::open(&path)?;
    let (bytes, sha256) = hash_file(&mut file, cancelled, None)?;
    Ok(InstalledFile {
        name: name.to_owned(),
        bytes,
        sha256,
    })
}

fn extract_backend(
    file: File,
    out: &Path,
    cancelled: &AtomicBool,
    files: &mut BTreeSet<String>,
) -> io::Result<()> {
    let mut zip = zip::ZipArchive::new(file).map_err(zip_error)?;
    if zip.len() > MAX_MEMBERS {
        return Err(invalid("ROCm backend archive has too many members."));
    }
    let wanted = [
        "ggml.dll",
        "ggml-base.dll",
        "ggml-hip.dll",
        "ggml-cpu-x64.dll",
        "ggml-cpu-zen4.dll",
        "amd_comgr.dll",
        "amdhip64_7.dll",
        "rocm_kpack.dll",
        "libomp.dll",
        "license-llvm-openmp",
    ];
    let mut found = HashSet::new();
    let mut expanded = 0u64;
    for i in 0..zip.len() {
        check_cancelled(cancelled)?;
        let mut entry = zip.by_index(i).map_err(zip_error)?;
        let raw = entry.name().map_err(zip_error)?.into_owned();
        validate_member(&raw)?;
        reject_link(&entry)?;
        if entry.is_dir() {
            continue;
        }
        let leaf = raw.rsplit('/').next().unwrap_or("");
        if !wanted.iter().any(|name| leaf.eq_ignore_ascii_case(name)) {
            continue;
        }
        let canonical = if leaf.eq_ignore_ascii_case("license-llvm-openmp") {
            "LICENSE-LLVM-OpenMP"
        } else {
            leaf
        };
        let key = canonical.to_ascii_lowercase();
        if !found.insert(key) {
            return Err(invalid("ROCm backend contains duplicate runtime files."));
        }
        account_expansion(&mut expanded, entry.size())?;
        extract_entry(&mut entry, out, canonical, cancelled, files)?;
    }
    if wanted
        .iter()
        .any(|name| !found.contains(&name.to_ascii_lowercase()))
    {
        return Err(invalid("ROCm backend is missing a required runtime DLL."));
    }
    Ok(())
}

fn extract_libraries(
    file: File,
    out: &Path,
    cancelled: &AtomicBool,
    files: &mut BTreeSet<String>,
) -> io::Result<()> {
    let mut zip = zip::ZipArchive::new(file).map_err(zip_error)?;
    if zip.len() > MAX_MEMBERS {
        return Err(invalid("ROCm library wheel has too many members."));
    }
    let wanted = [
        "hipblas.dll",
        "rocblas.dll",
        "libhipblaslt.dll",
        "libtensilelite-host.dll",
        "origami.dll",
        "rocsolver.dll",
    ];
    let mut found = HashSet::new();
    let mut expanded = 0u64;
    for i in 0..zip.len() {
        check_cancelled(cancelled)?;
        let mut entry = zip.by_index(i).map_err(zip_error)?;
        let name = entry.name().map_err(zip_error)?.into_owned();
        validate_member(&name)?;
        reject_link(&entry)?;
        if entry.is_dir() {
            continue;
        }
        let prefix = "_rocm_sdk_libraries/bin/";
        if let Some(leaf) = name.strip_prefix(prefix)
            && wanted.iter().any(|w| leaf.eq_ignore_ascii_case(w))
        {
            if !found.insert(leaf.to_ascii_lowercase()) {
                return Err(invalid("ROCm library wheel contains duplicate DLLs."));
            }
            account_expansion(&mut expanded, entry.size())?;
            extract_entry(&mut entry, out, leaf, cancelled, files)?;
        }
    }
    if wanted.iter().any(|name| !found.contains(*name)) {
        return Err(invalid("ROCm library wheel is missing a required DLL."));
    }
    Ok(())
}

fn extract_device(
    file: File,
    out: &Path,
    cancelled: &AtomicBool,
    architecture: &str,
    files: &mut BTreeSet<String>,
) -> io::Result<()> {
    let mut zip = zip::ZipArchive::new(file).map_err(zip_error)?;
    if zip.len() > MAX_MEMBERS {
        return Err(invalid("ROCm device wheel has too many members."));
    }
    let base = "_rocm_sdk_libraries/bin/";
    let mut kernel_files = 0usize;
    let mut total = 0u64;
    for i in 0..zip.len() {
        check_cancelled(cancelled)?;
        let mut entry = zip.by_index(i).map_err(zip_error)?;
        let name = entry.name().map_err(zip_error)?.into_owned();
        validate_member(&name)?;
        reject_link(&entry)?;
        let Some(relative) = name.strip_prefix(base) else {
            continue;
        };
        let Some(subpath) = relative
            .strip_prefix("rocblas/library/")
            .or_else(|| relative.strip_prefix("hipblaslt/library/"))
        else {
            continue;
        };
        if entry.is_dir() {
            continue;
        }
        let group = if relative.starts_with("rocblas/library/") {
            "rocblas/library"
        } else {
            "hipblaslt/library"
        };
        let output = safe_kernel_path(group, subpath, architecture)?;
        total = total
            .checked_add(entry.size())
            .filter(|size| *size <= MAX_EXPANDED_BYTES)
            .ok_or_else(|| invalid("ROCm kernels exceed the expansion limit."))?;
        kernel_files += 1;
        extract_entry(&mut entry, out, &output, cancelled, files)?;
    }
    if kernel_files == 0 {
        return Err(invalid(
            "ROCm device wheel contains no supported kernel files.",
        ));
    }
    Ok(())
}

fn safe_kernel_path(group: &str, subpath: &str, architecture: &str) -> io::Result<String> {
    if subpath.is_empty()
        || !subpath.is_ascii()
        || subpath.contains('\\')
        || subpath.starts_with('/')
    {
        return Err(invalid("ROCm kernel path is unsafe."));
    }
    let parts: Vec<_> = subpath.split('/').collect();
    if parts.iter().any(|part| !safe_component(part)) {
        return Err(invalid("ROCm kernel path is unsafe."));
    }
    // AMD wheels can contain kernels for multiple architectures; install only the
    // files matching this adapter, while retaining library-specific nested paths.
    if !subpath
        .to_ascii_lowercase()
        .contains(&architecture.to_ascii_lowercase())
    {
        return Ok(String::new());
    }
    Ok(format!("{group}/{}", parts.join("/")))
}

fn extract_entry<R: Read>(
    entry: &mut zip::read::ZipFile<'_, R>,
    out: &Path,
    name: &str,
    cancelled: &AtomicBool,
    files: &mut BTreeSet<String>,
) -> io::Result<()> {
    if name.is_empty() {
        return Ok(());
    }
    validate_relative(name)?;
    if !files.insert(name.to_ascii_lowercase()) {
        return Err(invalid("ROCm archives contain duplicate curated files."));
    }
    let target = out.join(name);
    if let Some(parent) = target.parent() {
        fs::create_dir_all(parent)?;
    }
    let mut output = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(target)?;
    let declared = entry.size();
    if declared > MAX_EXPANDED_BYTES {
        return Err(invalid("ROCm archive member is too large."));
    }
    let mut copied = 0u64;
    let mut buffer = [0; 65536];
    loop {
        check_cancelled(cancelled)?;
        let n = entry.read(&mut buffer)?;
        if n == 0 {
            break;
        }
        copied = copied
            .checked_add(n as u64)
            .filter(|v| *v <= declared)
            .ok_or_else(|| invalid("ROCm archive member exceeds its declared size."))?;
        output.write_all(&buffer[..n])?;
    }
    if copied != declared {
        return Err(invalid("ROCm archive member size mismatch."));
    }
    output.sync_all()?;
    Ok(())
}

fn validate_relative(name: &str) -> io::Result<()> {
    if !name.is_ascii()
        || name.contains('\\')
        || name.starts_with('/')
        || name.contains(':')
        || name.split('/').any(|part| !safe_component(part))
    {
        return Err(invalid("ROCm payload path is unsafe."));
    }
    Ok(())
}

fn validate_member(name: &str) -> io::Result<()> {
    let body = name.strip_suffix('/').unwrap_or(name);
    if body.is_empty()
        || !body.is_ascii()
        || body.contains('\\')
        || body.starts_with('/')
        || body.contains(':')
        || body.split('/').any(|part| !safe_component(part))
    {
        return Err(invalid("ROCm archive contains an unsafe path."));
    }
    Ok(())
}

fn safe_component(part: &str) -> bool {
    if part.is_empty()
        || part == "."
        || part == ".."
        || part.ends_with([' ', '.'])
        || !part
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
    {
        return false;
    }
    let device = part
        .split('.')
        .next()
        .unwrap_or_default()
        .to_ascii_uppercase();
    !matches!(device.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        && !["COM", "LPT"].iter().any(|prefix| {
            device.strip_prefix(prefix).is_some_and(|suffix| {
                matches!(suffix, "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9")
            })
        })
}

fn reject_link<R: Read>(entry: &zip::read::ZipFile<'_, R>) -> io::Result<()> {
    if entry.encrypted()
        || entry.is_symlink()
        || entry.external_attributes() & 0x400 != 0
        || entry.unix_mode().is_some_and(|mode| {
            let kind = mode & 0o170000;
            kind != 0 && kind != 0o100000 && kind != 0o040000
        })
    {
        return Err(invalid("ROCm archive contains a link or encrypted member."));
    }
    Ok(())
}

fn invalid(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

fn account_expansion(total: &mut u64, bytes: u64) -> io::Result<()> {
    *total = total
        .checked_add(bytes)
        .filter(|sum| *sum <= MAX_EXPANDED_BYTES)
        .ok_or_else(|| invalid("ROCm archive expands beyond the safety limit."))?;
    Ok(())
}

fn pin_digest(device: &DevicePin, backend_hash: &str) -> String {
    pin_digest_parts(backend_hash, &manifest().libraries.sha256, &device.sha256)
}

fn pin_digest_parts(backend_hash: &str, libraries_hash: &str, device_hash: &str) -> String {
    let pins = format!("{backend_hash}:{libraries_hash}:{device_hash}");
    hex::encode(sha2::Sha256::digest(pins.as_bytes()))
}
fn zip_error(error: zip::result::ZipError) -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        format!("Invalid ROCm ZIP: {error}"),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(all(target_os = "windows", target_arch = "x86_64"))]
    use crate::{Configuration, Runtime, transcribe};
    #[cfg(all(target_os = "windows", target_arch = "x86_64"))]
    use std::time::Duration;

    #[cfg(all(target_os = "windows", target_arch = "x86_64"))]
    fn env_path(name: &str) -> Option<PathBuf> {
        std::env::var_os(name).map(PathBuf::from)
    }

    #[test]
    fn adapter_assets_are_derived_from_the_generated_pinned_manifest() {
        let selected = asset_for_adapters(&["AMD Radeon RX 9070 XT".to_owned()]).unwrap();
        let manifest = manifest();
        let pin = &manifest.devices[selected.device_index];
        assert_eq!(selected.architecture, "gfx1201");
        assert_eq!(
            selected.runtime.bytes,
            manifest.backend.bytes + manifest.libraries.bytes + pin.bytes
        );
        assert_eq!(
            selected.runtime.version,
            format!("{}-{}", manifest.release, manifest.version)
        );
        assert!(asset_for_adapters(&["Unlisted test GPU".to_owned()]).is_none());
        assert!(asset_for_adapters(&["1002:7550:1043:89".to_owned()]).is_none());
        assert!(
            asset_for_adapters(&[
                "AMD Radeon RX 9070 XT".to_owned(),
                "AMD Radeon RX 9060 XT".to_owned(),
            ])
            .is_none(),
            "mixed architectures must not select an arbitrary kernel package"
        );
        assert!(validate_relative("rocblas/library/CON.dat").is_err());
        assert!(validate_relative("rocblas/library/../outside.dll").is_err());
    }

    #[test]
    fn discovers_b12963_and_b12948_rocm_10_0_installs_after_runtime_upgrade() {
        let asset = asset_for_adapters(&["AMD Radeon RX 9070 XT".to_owned()]).unwrap();
        let root = tempfile::tempdir().unwrap();
        let payload = b"previously-installed whisper runtime";
        let file = InstalledFile {
            name: "whisper-cli.exe".to_owned(),
            bytes: payload.len() as u64,
            sha256: hex::encode(sha2::Sha256::digest(payload)),
        };
        let legacy = &manifest().legacy;
        for release in legacy {
            let device = release
                .devices
                .iter()
                .find(|device| device.architecture == asset.architecture)
                .unwrap();
            let version = format!("{}-{}", release.release, release.version);
            let directory = root.path().join("whisper.cpp").join(format!(
                "rocm-{}-{}-{}",
                release.release, release.version, asset.architecture
            ));
            fs::create_dir_all(&directory).unwrap();
            fs::write(directory.join("whisper-cli.exe"), payload).unwrap();
            let old_asset = RuntimeAsset {
                backend: Compute::Rocm,
                version: Box::leak(version.clone().into_boxed_str()),
                bytes: 0,
                archive: "legacy",
                sha256: "legacy",
                url: "https://invalid.invalid/legacy",
            };
            write_manifest(
                &directory,
                &old_asset,
                &pin_digest_parts(
                    &release.backend_sha256,
                    &release.libraries_sha256,
                    &device.sha256,
                ),
                std::slice::from_ref(&file),
            )
            .unwrap();
        }
        let current = installed_executable(root.path(), asset.runtime).unwrap();
        assert!(
            current
                .to_string_lossy()
                .contains("rocm-b12963-10.0.0-gfx1201")
        );
        fs::remove_dir_all(current.parent().unwrap()).unwrap();
        let legacy_b12948 = installed_executable(root.path(), asset.runtime).unwrap();
        assert!(
            legacy_b12948
                .to_string_lossy()
                .contains("rocm-b12948-10.0.0-gfx1201")
        );
    }

    #[test]
    fn driver_reported_gfx_architecture_qualifies_unknown_product_names() {
        let selected = asset_for_adapters_or_architectures(
            &["Unrecognized future Radeon product".to_owned()],
            &["gfx1201".to_owned()],
        )
        .unwrap();
        assert_eq!(selected.architecture, "gfx1201");
        assert!(
            asset_for_adapters_or_architectures(
                &["AMD Radeon RX 9070 XT".to_owned()],
                &["gfx1100".to_owned()],
            )
            .is_none()
        );
        assert!(
            asset_for_adapters_or_architectures(
                &["AMD Radeon RX 9070 XT".to_owned()],
                &["gfx1201".to_owned(), "gfx1100".to_owned()],
            )
            .is_none()
        );
        assert!(
            asset_for_adapters_or_architectures(
                &["AMD Radeon RX 9070 XT".to_owned()],
                &["gfxfuture".to_owned()],
            )
            .is_none()
        );
    }

    /// Qualification test: set the five archive/model/audio/seed variables to the
    /// pinned cache and synthetic JFK fixture to prove native RX 9070 XT HIP use.
    #[cfg(all(target_os = "windows", target_arch = "x86_64"))]
    #[test]
    fn offline_install_runs_on_the_supported_rocm_gpu() {
        let Some(backend) = env_path("SONAFOLIO_ROCM_BACKEND_ZIP") else {
            return;
        };
        let Some(libraries) = env_path("SONAFOLIO_ROCM_LIBRARIES_WHEEL") else {
            return;
        };
        let Some(device) = env_path("SONAFOLIO_ROCM_DEVICE_WHEEL") else {
            return;
        };
        let Some(model) = env_path("SONAFOLIO_ROCM_TEST_MODEL") else {
            return;
        };
        let Some(seed) = env_path("SONAFOLIO_ROCM_SEED") else {
            return;
        };
        let Some(audio) = env_path("SONAFOLIO_ROCM_TEST_AUDIO") else {
            return;
        };
        let adapters = vec!["AMD Radeon RX 9070 XT".to_owned()];
        let asset = asset_for_adapters(&adapters).expect("RX 9070 XT has a pinned ROCm package");
        let root = tempfile::tempdir().unwrap();
        let executable = install_with_seed(
            root.path(),
            asset,
            Some([&backend, &libraries, &device]),
            &seed,
            &AtomicBool::new(false),
            &AtomicU64::new(0),
        )
        .unwrap();
        assert_eq!(
            installed_executable(root.path(), asset.runtime),
            Some(executable.clone())
        );
        let config = Configuration {
            executable,
            model,
            language: Some("en".to_owned()),
            prompt: None,
            runtime: Runtime::WhisperCpp { cpu_only: false },
            fallbacks: Vec::new(),
            timeout: Duration::from_secs(180),
        };
        let result = transcribe(&config, &audio).unwrap();
        if let Some(path) = std::env::var_os("SONAFOLIO_ROCM_TEST_LOG") {
            let _ = fs::write(
                path,
                format!(
                    "backend={}\n{}",
                    result.backend,
                    result
                        .segments
                        .iter()
                        .map(|segment| segment.text.as_str())
                        .collect::<Vec<_>>()
                        .join("\n")
                ),
            );
        }
        assert_eq!(result.backend, "rocm");
        assert!(
            result.segments.iter().any(|segment| segment
                .text
                .to_ascii_lowercase()
                .contains("fellow americans")),
            "{:#?}",
            result.segments
        );
    }
}
