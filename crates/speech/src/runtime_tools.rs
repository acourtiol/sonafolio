//! Pinned, on-demand llama.cpp and FFmpeg packages.

use crate::{
    download::{check_cancelled, download_to_temp, verify_contents_with_progress},
    managed_runtime::Compute,
};
mod previous;

use flate2::read::GzDecoder;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    fs::{self, File, OpenOptions},
    io::{self, Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, AtomicU64, Ordering},
    thread,
    time::Duration,
};

const LLAMA_VERSION: &str = "b13656";
const FFMPEG_VERSION: &str = "9.1-56-ge31618adba";
const MAX_EXPANDED_BYTES: u64 = 4 * 1024 * 1024 * 1024;
const MAX_MEMBERS: usize = 100_000;
const MANIFEST: &str = "sonafolio-package.json";

#[derive(Copy, Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub enum Tool {
    Assistant,
    Media,
}

#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum ArchiveFormat {
    Zip,
    TarGz,
}

#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct PackageAsset {
    pub filename: &'static str,
    pub bytes: u64,
    pub sha256: &'static str,
    pub url: &'static str,
    pub format: ArchiveFormat,
}

#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct Package {
    pub id: &'static str,
    pub tool: Tool,
    pub backend: Compute,
    pub version: &'static str,
    /// Sum of the pinned compressed archive sizes.
    pub bytes: u64,
    pub assets: &'static [PackageAsset],
    /// Primary executable returned by [`installed_executable`].
    pub executable: &'static str,
    /// Other executables required for a complete package, such as ffprobe.
    pub executables: &'static [&'static str],
    layout: Layout,
}

#[derive(Copy, Clone, Debug, Eq, PartialEq)]
enum Layout {
    LlamaWindows,
    LlamaMac,
    LlamaLinux,
    FfmpegWindows,
}

const CPU_ASSET: PackageAsset = PackageAsset {
    filename: "llama-b13656-bin-win-cpu-x64.zip",
    bytes: 27_765_643,
    sha256: "d31d5d1a9ee27524ddc0d0258175d0e36791558b55edda0cdc251f65d0354426",
    url: "https://github.com/ggml-org/llama.cpp/releases/download/b13656/llama-b13656-bin-win-cpu-x64.zip",
    format: ArchiveFormat::Zip,
};
const VULKAN_ASSET: PackageAsset = PackageAsset {
    filename: "llama-b13656-bin-win-vulkan-x64.zip",
    bytes: 31_158_747,
    sha256: "8235422914b401f9f7c59ec2e7f735ac77f4e6b9ef8779617b0c131c09dba1fb",
    url: "https://github.com/ggml-org/llama.cpp/releases/download/b13656/llama-b13656-bin-win-vulkan-x64.zip",
    format: ArchiveFormat::Zip,
};
const CUDA_MAIN: PackageAsset = PackageAsset {
    filename: "llama-b13656-bin-win-cuda-12.4-x64.zip",
    bytes: 409_746_951,
    sha256: "3e584c95915097bb3a66c154a6ec3670574f597b44ed071a1974efed7b882b8e",
    url: "https://github.com/ggml-org/llama.cpp/releases/download/b13656/llama-b13656-bin-win-cuda-12.4-x64.zip",
    format: ArchiveFormat::Zip,
};
const CUDA_RUNTIME: PackageAsset = PackageAsset {
    filename: "cudart-llama-bin-win-cuda-12.4-x64.zip",
    bytes: 391_443_627,
    sha256: "8c79a9b226de4b3cacfd1f83d24f962d0773be79f1e7b75c6af4ded7e32ae1d6",
    url: "https://github.com/ggml-org/llama.cpp/releases/download/b13656/cudart-llama-bin-win-cuda-12.4-x64.zip",
    format: ArchiveFormat::Zip,
};
const HIP_ASSET: PackageAsset = PackageAsset {
    filename: "llama-b13656-bin-win-rocm-10.0-x64.zip",
    bytes: 456_727_642,
    sha256: "5bf3000db01a3ac264a515e4f8f6a2582272e93ef49613869a9864375628ad2f",
    url: "https://github.com/ggml-org/llama.cpp/releases/download/b13656/llama-b13656-bin-win-rocm-10.0-x64.zip",
    format: ArchiveFormat::Zip,
};
const MAC_ASSET: PackageAsset = PackageAsset {
    filename: "llama-b13656-bin-macos-arm64.tar.gz",
    bytes: 17_905_493,
    sha256: "4b1d5e8023ec516558b4bb900bee3c2746a64fb86d8c606c54034f05ca635013",
    url: "https://github.com/ggml-org/llama.cpp/releases/download/b13656/llama-b13656-bin-macos-arm64.tar.gz",
    format: ArchiveFormat::TarGz,
};
const FFMPEG_ASSET: PackageAsset = PackageAsset {
    filename: "ffmpeg-n9.1-56-ge31618adba-win64-lgpl-shared-9.1.zip",
    bytes: 82_925_714,
    sha256: "34a0ddaa6fb0332271b75da9f5f8cc75a08155990e5be2786678d6719e08a926",
    url: "https://github.com/FFmpeg-Builds/FFmpeg-Builds/releases/download/autobuild-2026-12-23-12-40/ffmpeg-n9.1-56-ge31618adba-win64-lgpl-shared-9.1.zip",
    format: ArchiveFormat::Zip,
};

const CPU_ASSETS: &[PackageAsset] = &[CPU_ASSET];
const VULKAN_ASSETS: &[PackageAsset] = &[VULKAN_ASSET];
const CUDA_ASSETS: &[PackageAsset] = &[CUDA_MAIN, CUDA_RUNTIME];
const HIP_ASSETS: &[PackageAsset] = &[HIP_ASSET];
const MAC_ASSETS: &[PackageAsset] = &[MAC_ASSET];
const FFMPEG_ASSETS: &[PackageAsset] = &[FFMPEG_ASSET];
const SERVER_EXE: &[&str] = &["llama-server.exe"];
const SERVER: &[&str] = &["llama-server"];
const MEDIA_EXES: &[&str] = &["ffmpeg.exe", "ffprobe.exe"];

const LLAMA_CPU: Package = Package {
    id: "llama-cpu-b13656",
    tool: Tool::Assistant,
    backend: Compute::Cpu,
    version: LLAMA_VERSION,
    bytes: CPU_ASSET.bytes,
    assets: CPU_ASSETS,
    executable: "llama-server.exe",
    executables: SERVER_EXE,
    layout: Layout::LlamaWindows,
};
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
const LLAMA_LINUX_CPU_ASSET: PackageAsset = PackageAsset {
    filename: "llama-b13656-bin-ubuntu-x64.tar.gz",
    bytes: 24_813_630,
    sha256: "0e6edff6d2ca850c88bbfe83fa48c22886717be9ea0a80b22c8e6a035e92d42a",
    url: "https://github.com/ggml-org/llama.cpp/releases/download/b13656/llama-b13656-bin-ubuntu-x64.tar.gz",
    format: ArchiveFormat::TarGz,
};
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
const LLAMA_LINUX_CPU_ASSETS: &[PackageAsset] = &[LLAMA_LINUX_CPU_ASSET];
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
const LLAMA_LINUX_CPU: Package = Package {
    id: "llama-cpu-b13656-linux",
    tool: Tool::Assistant,
    backend: Compute::Cpu,
    version: "b13656",
    bytes: LLAMA_LINUX_CPU_ASSET.bytes,
    assets: LLAMA_LINUX_CPU_ASSETS,
    executable: "llama-server",
    executables: SERVER,
    layout: Layout::LlamaLinux,
};
#[cfg(all(target_os = "windows", target_arch = "aarch64"))]
const LLAMA_ARM_CPU_ASSET: PackageAsset = PackageAsset {
    filename: "llama-b13656-bin-win-cpu-arm64.zip",
    bytes: 15_588_848,
    sha256: "741620f02c0417544c4aee1cb5d7e35cb8a7fc33522f91577ae99b8fb817ee6f",
    url: "https://github.com/ggml-org/llama.cpp/releases/download/b13656/llama-b13656-bin-win-cpu-arm64.zip",
    format: ArchiveFormat::Zip,
};
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
const LLAMA_ARM_CPU_ASSET: PackageAsset = PackageAsset {
    filename: "llama-b13656-bin-ubuntu-arm64.tar.gz",
    bytes: 20_238_211,
    sha256: "0b723454378b80f31b2f929a2507eb0e433485179f80d864d76018ca3fdc2afa",
    url: "https://github.com/ggml-org/llama.cpp/releases/download/b13656/llama-b13656-bin-ubuntu-arm64.tar.gz",
    format: ArchiveFormat::TarGz,
};
#[cfg(all(any(windows, target_os = "linux"), target_arch = "aarch64"))]
const LLAMA_ARM_CPU: Package = Package {
    id: "llama-cpu-b13656-arm64",
    tool: Tool::Assistant,
    backend: Compute::Cpu,
    version: "b13656",
    bytes: LLAMA_ARM_CPU_ASSET.bytes,
    assets: &[LLAMA_ARM_CPU_ASSET],
    executable: if cfg!(windows) {
        "llama-server.exe"
    } else {
        "llama-server"
    },
    executables: if cfg!(windows) { SERVER_EXE } else { SERVER },
    layout: if cfg!(windows) {
        Layout::LlamaWindows
    } else {
        Layout::LlamaLinux
    },
};
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
const LLAMA_LINUX_CUDART: PackageAsset = PackageAsset {
    filename: "cudart-llama-b13656-bin-ubuntu-cuda-12.8-x64.tar.gz",
    bytes: 594_379_388,
    sha256: "0358c4fb22d4139b53a642dbe4c5f878120d79f079b7bdf989626814c54940d9",
    url: "https://github.com/ggml-org/llama.cpp/releases/download/b13656/cudart-llama-b13656-bin-ubuntu-cuda-12.8-x64.tar.gz",
    format: ArchiveFormat::TarGz,
};

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
const LLAMA_LINUX_VULKAN_ASSET: PackageAsset = PackageAsset {
    filename: "llama-b13656-bin-ubuntu-vulkan-x64.tar.gz",
    bytes: 29_496_192,
    sha256: "3f796667903ec0ed853f38e2061c52105288e6cc2cd6bddf0f79643746866582",
    url: "https://github.com/ggml-org/llama.cpp/releases/download/b13656/llama-b13656-bin-ubuntu-vulkan-x64.tar.gz",
    format: ArchiveFormat::TarGz,
};
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
const LLAMA_LINUX_VULKAN: Package = Package {
    id: "llama-vulkan-b13656-linux",
    tool: Tool::Assistant,
    backend: Compute::Vulkan,
    version: "b13656",
    bytes: LLAMA_LINUX_VULKAN_ASSET.bytes,
    assets: &[LLAMA_LINUX_VULKAN_ASSET],
    executable: "llama-server",
    executables: SERVER,
    layout: Layout::LlamaLinux,
};

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
const LLAMA_LINUX_CUDA_ASSET: PackageAsset = PackageAsset {
    filename: "llama-b13656-bin-ubuntu-cuda-12.8-x64.tar.gz",
    bytes: 255_005_037,
    sha256: "f48b2874f9befffb2b33241e92503fea996a11e69d3279e07010df8e9ae7b858",
    url: "https://github.com/ggml-org/llama.cpp/releases/download/b13656/llama-b13656-bin-ubuntu-cuda-12.8-x64.tar.gz",
    format: ArchiveFormat::TarGz,
};
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
const LLAMA_LINUX_CUDA: Package = Package {
    id: "llama-cuda-12.8-b13656-linux",
    tool: Tool::Assistant,
    backend: Compute::Cuda,
    version: "b13656",
    bytes: LLAMA_LINUX_CUDA_ASSET.bytes + LLAMA_LINUX_CUDART.bytes,
    assets: &[LLAMA_LINUX_CUDA_ASSET, LLAMA_LINUX_CUDART],
    executable: "llama-server",
    executables: SERVER,
    layout: Layout::LlamaLinux,
};

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
const LLAMA_LINUX_ROCM_ASSET: PackageAsset = PackageAsset {
    filename: "llama-b13368-bin-ubuntu-rocm-10.0-x64.tar.gz",
    bytes: 447_712_489,
    sha256: "3f1557a2e9a5c19f4eebb2d43a8b5a3a98c82a89083e9e0b2ea7134480437ad0",
    url: "https://github.com/ggml-org/llama.cpp/releases/download/b13368/llama-b13368-bin-ubuntu-rocm-10.0-x64.tar.gz",
    format: ArchiveFormat::TarGz,
};
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
const LLAMA_LINUX_ROCM: Package = Package {
    id: "llama-rocm-10.0-b13368-linux",
    tool: Tool::Assistant,
    backend: Compute::Rocm,
    version: "b13368",
    bytes: LLAMA_LINUX_ROCM_ASSET.bytes,
    assets: &[LLAMA_LINUX_ROCM_ASSET],
    executable: "llama-server",
    executables: SERVER,
    layout: Layout::LlamaLinux,
};
const LLAMA_VULKAN: Package = Package {
    id: "llama-vulkan-b13656",
    tool: Tool::Assistant,
    backend: Compute::Vulkan,
    version: LLAMA_VERSION,
    bytes: VULKAN_ASSET.bytes,
    assets: VULKAN_ASSETS,
    executable: "llama-server.exe",
    executables: SERVER_EXE,
    layout: Layout::LlamaWindows,
};
const LLAMA_CUDA: Package = Package {
    id: "llama-cuda-12.4-b13656",
    tool: Tool::Assistant,
    backend: Compute::Cuda,
    version: LLAMA_VERSION,
    bytes: CUDA_MAIN.bytes + CUDA_RUNTIME.bytes,
    assets: CUDA_ASSETS,
    executable: "llama-server.exe",
    executables: SERVER_EXE,
    layout: Layout::LlamaWindows,
};
const LLAMA_ROCM: Package = Package {
    id: "llama-rocm-b13656",
    tool: Tool::Assistant,
    backend: Compute::Rocm,
    version: LLAMA_VERSION,
    bytes: HIP_ASSET.bytes,
    assets: HIP_ASSETS,
    executable: "llama-server.exe",
    executables: SERVER_EXE,
    layout: Layout::LlamaWindows,
};
const LLAMA_METAL: Package = Package {
    id: "llama-metal-b13656",
    tool: Tool::Assistant,
    backend: Compute::Metal,
    version: LLAMA_VERSION,
    bytes: MAC_ASSET.bytes,
    assets: MAC_ASSETS,
    executable: "llama-server",
    executables: SERVER,
    layout: Layout::LlamaMac,
};
const FFMPEG: Package = Package {
    id: "ffmpeg-lgpl-9.1-20261217",
    tool: Tool::Media,
    backend: Compute::Cpu,
    version: FFMPEG_VERSION,
    bytes: FFMPEG_ASSET.bytes,
    assets: FFMPEG_ASSETS,
    executable: "ffmpeg.exe",
    executables: MEDIA_EXES,
    layout: Layout::FfmpegWindows,
};

#[cfg(all(target_os = "windows", target_arch = "x86_64"))]
static PACKAGES: [&Package; 5] = [&LLAMA_CPU, &LLAMA_VULKAN, &LLAMA_CUDA, &LLAMA_ROCM, &FFMPEG];
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
static PACKAGES: [&Package; 1] = [&LLAMA_METAL];
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
static PACKAGES: [&Package; 4] = [
    &LLAMA_LINUX_CPU,
    &LLAMA_LINUX_VULKAN,
    &LLAMA_LINUX_CUDA,
    &LLAMA_LINUX_ROCM,
];
#[cfg(all(any(windows, target_os = "linux"), target_arch = "aarch64"))]
static PACKAGES: [&Package; 1] = [&LLAMA_ARM_CPU];
#[cfg(not(any(
    all(target_os = "windows", target_arch = "x86_64"),
    all(target_os = "macos", target_arch = "aarch64"),
    all(target_os = "linux", target_arch = "x86_64"),
    all(any(windows, target_os = "linux"), target_arch = "aarch64")
)))]
static PACKAGES: [&Package; 0] = [];

/// Packages supported by this host for the selected tool.
pub fn available(tool: Tool) -> impl Iterator<Item = &'static Package> {
    PACKAGES
        .iter()
        .copied()
        .filter(move |package| package.tool == tool)
}

#[derive(Debug, Serialize, Deserialize)]
struct InstalledManifest {
    id: String,
    tool: Tool,
    backend: Compute,
    version: String,
    archive_sha256: Vec<String>,
    files: Vec<InstalledFile>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct InstalledFile {
    path: String,
    bytes: u64,
    sha256: String,
}

fn package_dir(root: &Path, package: &Package) -> PathBuf {
    root.join("runtime-tools")
        .join(match package.tool {
            Tool::Assistant => "assistant",
            Tool::Media => "media",
        })
        .join(package.id)
}

/// Find a package only when the manifest and every installed file still match its pins.
pub fn installed_executable(root: &Path, package: &Package) -> Option<PathBuf> {
    let candidate = installed_pin(root, package);
    verify_package(root, candidate, &AtomicBool::new(false)).ok()?;
    Some(package_dir(root, candidate).join(candidate.executable))
}

/// Identify the installed generation for update discovery, including the first pilot.
pub fn installed_pin<'p>(root: &Path, package: &'p Package) -> &'p Package {
    if fs::symlink_metadata(package_dir(root, package)).is_ok() {
        return package;
    }
    previous::PACKAGES
        .iter()
        .find(|old| {
            old.id.ends_with("-arm64") == package.id.ends_with("-arm64")
                && old.tool == package.tool
                && old.backend == package.backend
                && old.layout == package.layout
                && manifest_matches(&package_dir(root, old), old)
        })
        .unwrap_or(package)
}

/// Install and atomically publish one of the pinned tool packages.
/// `source` may be a local archive for a single-asset package, or a directory containing each
/// exact pinned filename for a multi-asset package.
pub fn install(
    root: &Path,
    package: &Package,
    source: Option<&Path>,
    cancelled: &AtomicBool,
    received: &AtomicU64,
) -> io::Result<PathBuf> {
    if !all_packages().iter().any(|known| **known == *package) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Unknown managed runtime package pin.",
        ));
    }
    check_cancelled(cancelled)?;
    let target = package_dir(root, package);
    if path_exists_lstat(&target)? {
        if manifest_matches(&target, package) {
            verify_package(root, package, cancelled).map_err(|error| {
                if error.kind() == io::ErrorKind::Interrupted {
                    error
                } else {
                    repair_error(&target, &error.to_string())
                }
            })?;
            received.store(package.bytes, Ordering::Relaxed);
            return Ok(target.join(package.executable));
        }
        return Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            format!(
                "A directory already exists at {} and does not have this package's manifest. It was not overwritten. Review its contents, then move or remove it before retrying installation.",
                target.display()
            ),
        ));
    }

    let parent = ensure_package_parent(root, package.tool)?;
    let stage = tempfile::Builder::new()
        .prefix(".package-stage-")
        .tempdir_in(parent)?;
    let payload = stage.path().join("payload");
    fs::create_dir(&payload)?;
    let source_files = prepare_archives(package, source, stage.path(), cancelled, received)?;
    let mut files = BTreeMap::<String, InstalledFile>::new();
    let mut expanded = 0u64;
    for (asset, archive) in source_files {
        check_cancelled(cancelled)?;
        match asset.format {
            ArchiveFormat::Zip => extract_zip(
                package,
                archive,
                &payload,
                cancelled,
                &mut files,
                &mut expanded,
            )?,
            ArchiveFormat::TarGz => extract_tar_gz(
                package,
                archive,
                &payload,
                cancelled,
                &mut files,
                &mut expanded,
            )?,
        }
    }
    for executable in package.executables {
        if !files.contains_key(*executable) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("Pinned archive is missing required executable {executable}."),
            ));
        }
    }
    let manifest = InstalledManifest {
        id: package.id.to_owned(),
        tool: package.tool,
        backend: package.backend,
        version: package.version.to_owned(),
        archive_sha256: package
            .assets
            .iter()
            .map(|asset| asset.sha256.to_ascii_lowercase())
            .collect(),
        files: files.into_values().collect(),
    };
    write_manifest(&payload, &manifest)?;
    let executable = publish_verified_payload(root, package, &payload, cancelled)?;
    received.store(package.bytes, Ordering::Relaxed);
    Ok(executable)
}

fn publish_verified_payload(
    root: &Path,
    package: &Package,
    payload: &Path,
    cancelled: &AtomicBool,
) -> io::Result<PathBuf> {
    verify_package_at(payload, package, cancelled)?;
    check_cancelled(cancelled)?;
    let target = package_dir(root, package);
    match rename_noreplace(payload, &target) {
        Ok(()) => Ok(target.join(package.executable)),
        Err(error) => {
            if path_exists_lstat(&target)? {
                if verify_package(root, package, &AtomicBool::new(false)).is_ok() {
                    return Ok(target.join(package.executable));
                }
                if manifest_matches(&target, package) {
                    return Err(repair_error(
                        &target,
                        "the concurrently published package failed full verification",
                    ));
                }
                return Err(io::Error::new(
                    io::ErrorKind::AlreadyExists,
                    format!(
                        "A runtime package appeared at {} during installation. It was not overwritten because it did not verify as this package.",
                        target.display()
                    ),
                ));
            }
            Err(error)
        }
    }
}

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
static ALL_PACKAGES: [&Package; 10] = [
    &LLAMA_CPU,
    &LLAMA_VULKAN,
    &LLAMA_CUDA,
    &LLAMA_ROCM,
    &LLAMA_METAL,
    &FFMPEG,
    &LLAMA_LINUX_CPU,
    &LLAMA_LINUX_VULKAN,
    &LLAMA_LINUX_CUDA,
    &LLAMA_LINUX_ROCM,
];
#[cfg(not(any(
    all(target_os = "linux", target_arch = "x86_64"),
    all(any(windows, target_os = "linux"), target_arch = "aarch64")
)))]
static ALL_PACKAGES: [&Package; 6] = [
    &LLAMA_CPU,
    &LLAMA_VULKAN,
    &LLAMA_CUDA,
    &LLAMA_ROCM,
    &LLAMA_METAL,
    &FFMPEG,
];
#[cfg(all(any(windows, target_os = "linux"), target_arch = "aarch64"))]
static ALL_PACKAGES: [&Package; 7] = [
    &LLAMA_ARM_CPU,
    &LLAMA_CPU,
    &LLAMA_VULKAN,
    &LLAMA_CUDA,
    &LLAMA_ROCM,
    &LLAMA_METAL,
    &FFMPEG,
];

fn all_packages() -> &'static [&'static Package] {
    &ALL_PACKAGES
}

fn path_exists_lstat(path: &Path) -> io::Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error),
    }
}

fn rename_noreplace(source: &Path, target: &Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        use rustix::fs::{CWD, RenameFlags, renameat_with};
        renameat_with(CWD, source, CWD, target, RenameFlags::NOREPLACE).map_err(io::Error::from)
    }
    #[cfg(windows)]
    {
        use windows_sys::Win32::Storage::FileSystem::MoveFileW;
        let source = windows_extended_path(source)?;
        let target = windows_extended_path(target)?;
        // MoveFileW never replaces an existing destination, including an empty directory.
        let result = unsafe { MoveFileW(source.as_ptr(), target.as_ptr()) };
        if result == 0 {
            Err(io::Error::last_os_error())
        } else {
            Ok(())
        }
    }
}

#[cfg(windows)]
fn windows_extended_path(path: &Path) -> io::Result<Vec<u16>> {
    use std::os::windows::ffi::OsStrExt;

    let parent = path
        .parent()
        .ok_or_else(|| invalid("Runtime path has no parent directory."))?;
    let leaf = path
        .file_name()
        .ok_or_else(|| invalid("Runtime path has no filename."))?;
    let absolute = fs::canonicalize(parent)?.join(leaf);
    let mut wide: Vec<u16> = absolute.as_os_str().encode_wide().collect();
    const EXTENDED: &[u16] = &[b'\\' as u16, b'\\' as u16, b'?' as u16, b'\\' as u16];
    const EXTENDED_UNC: &[u16] = &[
        b'\\' as u16,
        b'\\' as u16,
        b'?' as u16,
        b'\\' as u16,
        b'U' as u16,
        b'N' as u16,
        b'C' as u16,
        b'\\' as u16,
    ];
    if !wide.starts_with(EXTENDED) {
        if wide.starts_with(&[b'\\' as u16, b'\\' as u16]) {
            let mut unc = EXTENDED_UNC.to_vec();
            unc.extend_from_slice(&wide[2..]);
            wide = unc;
        } else {
            let mut extended = EXTENDED.to_vec();
            extended.extend_from_slice(&wide);
            wide = extended;
        }
    }
    wide.push(0);
    Ok(wide)
}

fn ensure_package_parent(root: &Path, tool: Tool) -> io::Result<PathBuf> {
    fs::create_dir_all(root)?;
    let runtime_root = root.join("runtime-tools");
    let tool_root = runtime_root.join(match tool {
        Tool::Assistant => "assistant",
        Tool::Media => "media",
    });
    for path in [&runtime_root, &tool_root] {
        match fs::symlink_metadata(path) {
            Ok(metadata) if metadata.is_dir() && !metadata.file_type().is_symlink() => {}
            Ok(_) => {
                return Err(invalid(
                    "Runtime package parent is not an app-owned directory.",
                ));
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                match fs::create_dir(path) {
                    Ok(()) => {}
                    Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
                    Err(error) => return Err(error),
                }
                let metadata = fs::symlink_metadata(path)?;
                if !metadata.is_dir() || metadata.file_type().is_symlink() {
                    return Err(invalid(
                        "Runtime package parent is not an app-owned directory.",
                    ));
                }
            }
            Err(error) => return Err(error),
        }
    }
    check_package_parent(root, tool)
}

fn check_package_parent(root: &Path, tool: Tool) -> io::Result<PathBuf> {
    let runtime_root = root.join("runtime-tools");
    let tool_root = runtime_root.join(match tool {
        Tool::Assistant => "assistant",
        Tool::Media => "media",
    });
    for path in [&runtime_root, &tool_root] {
        let metadata = fs::symlink_metadata(path)?;
        if !metadata.is_dir() || metadata.file_type().is_symlink() {
            return Err(invalid(
                "Runtime package parent is not an app-owned directory.",
            ));
        }
    }
    Ok(tool_root)
}

fn prepare_archives(
    package: &Package,
    source: Option<&Path>,
    temporary_directory: &Path,
    cancelled: &AtomicBool,
    received: &AtomicU64,
) -> io::Result<Vec<(PackageAsset, File)>> {
    let mut files = Vec::new();
    let mut completed = 0u64;
    if let Some(source) = source {
        let metadata = fs::symlink_metadata(source)?;
        if metadata.file_type().is_symlink() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "Archive source cannot be a symbolic link.",
            ));
        }
        if metadata.is_dir() {
            if package.assets.len() == 1 {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "This package expects a single archive file.",
                ));
            }
            let mut expected = HashSet::new();
            for asset in package.assets {
                expected.insert(asset.filename.to_ascii_lowercase());
                let path = source.join(asset.filename);
                let metadata = fs::symlink_metadata(&path)?;
                if !metadata.is_file() || metadata.file_type().is_symlink() {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidInput,
                        "Each package source must be a regular archive file.",
                    ));
                }
                let mut verify = File::open(&path)?;
                verify_contents_with_progress(
                    &mut verify,
                    asset.bytes,
                    asset.sha256,
                    cancelled,
                    None,
                )?;
                verify.seek(SeekFrom::Start(0))?;
                completed = completed.saturating_add(asset.bytes);
                received.store(completed, Ordering::Relaxed);
                files.push((*asset, verify));
            }
            for entry in fs::read_dir(source)? {
                let entry = entry?;
                let metadata = entry.file_type()?;
                let name = entry.file_name().to_string_lossy().to_ascii_lowercase();
                if metadata.is_symlink() || !metadata.is_file() || !expected.remove(&name) {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidInput,
                        "A package source directory must contain only the exact pinned archive filenames.",
                    ));
                }
            }
            if !expected.is_empty() {
                return Err(io::Error::new(
                    io::ErrorKind::NotFound,
                    "A pinned archive is missing from the package source directory.",
                ));
            }
        } else if metadata.is_file() && package.assets.len() == 1 {
            let asset = package.assets[0];
            let mut verify = File::open(source)?;
            verify_contents_with_progress(
                &mut verify,
                asset.bytes,
                asset.sha256,
                cancelled,
                Some(received),
            )?;
            verify.seek(SeekFrom::Start(0))?;
            files.push((asset, verify));
        } else {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "The package source must be the pinned archive file.",
            ));
        }
    } else {
        for asset in package.assets {
            check_cancelled(cancelled)?;
            let part_received = AtomicU64::new(0);
            let done = AtomicBool::new(false);
            let result = thread::scope(|scope| {
                let watcher = scope.spawn(|| {
                    while !done.load(Ordering::Relaxed) {
                        received.store(
                            completed
                                .saturating_add(part_received.load(Ordering::Relaxed))
                                .min(package.bytes),
                            Ordering::Relaxed,
                        );
                        thread::sleep(Duration::from_millis(100));
                    }
                });
                let result = download_to_temp(
                    asset.url,
                    asset.bytes,
                    asset.sha256,
                    temporary_directory,
                    cancelled,
                    &part_received,
                );
                done.store(true, Ordering::Relaxed);
                watcher
                    .join()
                    .expect("progress watcher thread should not panic");
                result
            })?;
            let path = temporary_directory.join(asset.filename);
            result
                .persist_noclobber(&path)
                .map_err(|error| error.error)?;
            completed = completed.saturating_add(asset.bytes);
            received.store(completed, Ordering::Relaxed);
            files.push((*asset, File::open(path)?));
        }
    }
    Ok(files)
}

fn extract_zip(
    package: &Package,
    input: File,
    destination: &Path,
    cancelled: &AtomicBool,
    files: &mut BTreeMap<String, InstalledFile>,
    expanded: &mut u64,
) -> io::Result<()> {
    let mut archive = zip::ZipArchive::new(input).map_err(zip_error)?;
    if archive.len() > MAX_MEMBERS {
        return Err(invalid("Archive has too many members."));
    }
    let mut seen = HashSet::new();
    for index in 0..archive.len() {
        check_cancelled(cancelled)?;
        let mut entry = archive.by_index(index).map_err(zip_error)?;
        let raw = entry.name().map_err(zip_error)?.into_owned();
        if entry.encrypted()
            || entry.is_symlink()
            || entry.external_attributes() & 0x400 != 0
            || entry.unix_mode().is_some_and(|mode| {
                let kind = mode & 0o170000;
                kind != 0 && kind != 0o100000 && kind != 0o040000
            })
        {
            return Err(invalid(
                "Archive contains an encrypted entry, symlink, or reparse point.",
            ));
        }
        let components = safe_archive_path(&raw, entry.is_dir())?;
        let folded = components.join("/").to_ascii_lowercase();
        if !seen.insert(folded) {
            return Err(invalid("Archive contains duplicate paths."));
        }
        *expanded = expanded
            .checked_add(entry.size())
            .filter(|sum| *sum <= MAX_EXPANDED_BYTES)
            .ok_or_else(|| invalid("Archive expands beyond the safety limit."))?;
        if entry.is_dir() {
            continue;
        }
        if let Some(output) = zip_output(package, &components) {
            if files.keys().any(|name| name.eq_ignore_ascii_case(&output)) {
                return Err(invalid(
                    "Package archives contain colliding payload filenames.",
                ));
            }
            let size = entry.size();
            let item = write_payload(destination, &output, &mut entry, size, cancelled, None)?;
            files.insert(output, item);
        }
    }
    Ok(())
}

fn zip_output(package: &Package, components: &[String]) -> Option<String> {
    let leaf = components.last()?.as_str();
    match package.layout {
        Layout::LlamaWindows => {
            if components.len() == 1 {
                if leaf.to_ascii_lowercase().ends_with(".dll")
                    || leaf.eq_ignore_ascii_case("llama-server.exe")
                {
                    Some(leaf.to_owned())
                } else {
                    None
                }
            } else if package.backend == Compute::Rocm
                && components.len() == 3
                && components[0] == "hipblaslt"
                && components[1] == "library"
                && matches!(
                    Path::new(leaf).extension().and_then(|e| e.to_str()),
                    Some("co" | "dat" | "hsaco")
                )
            {
                Some(components.join("/"))
            } else {
                None
            }
        }
        Layout::FfmpegWindows => {
            let root = components.first().is_some_and(|component| {
                component == "ffmpeg-n9.1-56-ge31618adba-win64-lgpl-shared-9.1"
            });
            let license = components.len() == 2 && leaf.eq_ignore_ascii_case("license.txt");
            let binary = components.len() == 3
                && components[1] == "bin"
                && (leaf.eq_ignore_ascii_case("ffmpeg.exe")
                    || leaf.eq_ignore_ascii_case("ffprobe.exe")
                    || leaf.to_ascii_lowercase().ends_with(".dll"));
            if root && (license || binary) {
                Some(leaf.to_owned())
            } else {
                None
            }
        }
        Layout::LlamaMac | Layout::LlamaLinux => None,
    }
}

fn extract_tar_gz(
    package: &Package,
    input: File,
    destination: &Path,
    cancelled: &AtomicBool,
    files: &mut BTreeMap<String, InstalledFile>,
    expanded: &mut u64,
) -> io::Result<()> {
    let decoder = GzDecoder::new(input);
    let expected_root = format!("llama-{}", package.version);
    let mut archive = tar::Archive::new(decoder);
    let entries = archive.entries()?;
    let mut count = 0usize;
    let mut seen = HashSet::new();
    let mut links = HashMap::<String, String>::new();
    let mut regular_paths = HashMap::<String, PathBuf>::new();
    for result in entries {
        check_cancelled(cancelled)?;
        count += 1;
        if count > MAX_MEMBERS {
            return Err(invalid("Archive has too many members."));
        }
        let mut entry = result?;
        let raw_bytes = entry.path_bytes();
        let raw = std::str::from_utf8(raw_bytes.as_ref())
            .map_err(|_| invalid("Archive contains a non-UTF-8 path."))?;
        let components = safe_archive_path(raw, entry.header().entry_type().is_dir())?;
        let folded = components.join("/").to_ascii_lowercase();
        if !seen.insert(folded) {
            return Err(invalid("Archive contains duplicate paths."));
        }
        let entry_type = entry.header().entry_type();
        let size = entry.size();
        *expanded = expanded
            .checked_add(size)
            .filter(|sum| *sum <= MAX_EXPANDED_BYTES)
            .ok_or_else(|| invalid("Archive expands beyond the safety limit."))?;
        if entry_type.is_dir() {
            if components.len() != 1 || components[0] != expected_root {
                return Err(invalid("Llama package contains an unexpected directory."));
            }
            continue;
        }
        if entry_type.is_symlink() {
            if !matches!(package.layout, Layout::LlamaMac | Layout::LlamaLinux)
                || components.len() != 2
                || components[0] != expected_root
            {
                return Err(invalid("Archive contains an unexpected symlink."));
            }
            let name = components[1].clone();
            let allowed_link = if package.layout == Layout::LlamaLinux {
                name.contains(".so")
            } else {
                name.to_ascii_lowercase().ends_with(".dylib")
            };
            if !allowed_link {
                return Err(invalid("Llama package symlink has an unsupported name."));
            }
            let target = entry
                .link_name()?
                .ok_or_else(|| invalid("Metal package symlink has no target."))?;
            let target = target
                .to_str()
                .ok_or_else(|| invalid("Metal package symlink target is not UTF-8."))?;
            let target_components = safe_archive_path(target, false)?;
            let target_allowed = if package.layout == Layout::LlamaLinux {
                target.contains(".so")
            } else {
                target.to_ascii_lowercase().ends_with(".dylib")
            };
            if target_components.len() != 1 || !target_allowed {
                return Err(invalid(
                    "Llama package symlink target must be a same-directory library name.",
                ));
            }
            links.insert(name, target.to_owned());
            continue;
        }
        if !entry_type.is_file() {
            return Err(invalid("Metal archive contains a non-file member."));
        }
        if components.len() != 2 || components[0] != expected_root {
            return Err(invalid(
                "Llama archive file is outside the expected package directory.",
            ));
        }
        let name = components[1].clone();
        let wanted = name == "llama-server"
            || name == "LICENSE"
            || name.to_ascii_lowercase().ends_with(".dylib")
            || (package.layout == Layout::LlamaLinux
                && name.starts_with("lib")
                && name.contains(".so"));
        if !wanted {
            // Upstream ships CLI utilities too; only the server and its dylib dependencies belong
            // in the managed runtime.
            continue;
        }
        if files.contains_key(&name) {
            return Err(invalid(
                "Metal package contains duplicate payload filenames.",
            ));
        }
        let output = destination.join(&name);
        let mode = entry.header().mode().unwrap_or(0o644);
        let item = write_payload(destination, &name, &mut entry, size, cancelled, Some(mode))?;
        regular_paths.insert(name.clone(), output);
        files.insert(name, item);
    }
    if !matches!(package.layout, Layout::LlamaMac | Layout::LlamaLinux) {
        return Err(invalid("Tar archive is not valid for this package."));
    }
    let mut state = HashMap::<String, LinkState>::new();
    for name in links.keys() {
        let target = resolve_link(name, &links, &regular_paths, &mut state)?;
        if files.contains_key(name) {
            return Err(invalid("Dylib alias collides with an archive file."));
        }
        let mut input = File::open(regular_paths.get(&target).expect("resolved target exists"))?;
        let destination_path = destination.join(name);
        let mut output = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&destination_path)?;
        let (bytes, digest) = copy_hash(&mut input, &mut output, cancelled)?;
        *expanded = (*expanded)
            .checked_add(bytes)
            .filter(|sum| *sum <= MAX_EXPANDED_BYTES)
            .ok_or_else(|| invalid("Materialized dylib aliases exceed the safety limit."))?;
        output.sync_all()?;
        files.insert(
            name.clone(),
            InstalledFile {
                path: name.clone(),
                bytes,
                sha256: digest,
            },
        );
    }
    Ok(())
}

#[derive(Clone)]
enum LinkState {
    Visiting,
    Resolved(String),
}

fn resolve_link(
    name: &str,
    links: &HashMap<String, String>,
    regular_paths: &HashMap<String, PathBuf>,
    state: &mut HashMap<String, LinkState>,
) -> io::Result<String> {
    if let Some(value) = state.get(name) {
        return match value {
            LinkState::Visiting => Err(invalid("Metal dylib aliases contain a cycle.")),
            LinkState::Resolved(path) => Ok(path.clone()),
        };
    }
    let target = links
        .get(name)
        .ok_or_else(|| invalid("Metal dylib alias target is missing."))?;
    state.insert(name.to_owned(), LinkState::Visiting);
    let resolved = if regular_paths.contains_key(target) {
        target.clone()
    } else {
        resolve_link(target, links, regular_paths, state)?
    };
    state.insert(name.to_owned(), LinkState::Resolved(resolved.clone()));
    Ok(resolved)
}

fn safe_archive_path(raw: &str, directory: bool) -> io::Result<Vec<String>> {
    if raw.is_empty()
        || !raw.is_ascii()
        || raw.contains('\\')
        || raw.starts_with('/')
        || raw.contains(':')
    {
        return Err(invalid("Archive contains an unsafe path."));
    }
    let body = if directory {
        raw.strip_suffix('/').unwrap_or(raw)
    } else {
        raw
    };
    let components: Vec<String> = body.split('/').map(str::to_owned).collect();
    if components.is_empty()
        || components.len() > 8
        || components.iter().any(|component| {
            component.is_empty()
                || component == "."
                || component == ".."
                || component.ends_with([' ', '.'])
                || !component
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'))
                || is_device_name(component)
        })
    {
        return Err(invalid("Archive contains an unsafe path."));
    }
    Ok(components)
}

fn is_device_name(name: &str) -> bool {
    let base = name.split('.').next().unwrap_or("").to_ascii_uppercase();
    matches!(base.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || ["COM", "LPT"].iter().any(|prefix| {
            base.strip_prefix(prefix).is_some_and(|tail| {
                matches!(tail, "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9")
            })
        })
}

fn write_payload<R: Read>(
    destination: &Path,
    relative: &str,
    input: &mut R,
    expected_size: u64,
    cancelled: &AtomicBool,
    mode: Option<u32>,
) -> io::Result<InstalledFile> {
    let relative_components = safe_archive_path(relative, false)?;
    let relative = relative_components.join("/");
    let output_path = destination.join(Path::new(&relative));
    if let Some(parent) = output_path.parent() {
        fs::create_dir_all(parent)?;
    }
    let mut output = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&output_path)?;
    let (bytes, digest) = copy_hash(input, &mut output, cancelled)?;
    if bytes != expected_size {
        return Err(invalid("Archive member size did not match its header."));
    }
    output.sync_all()?;
    if let Some(mode) = mode {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&output_path, fs::Permissions::from_mode(mode & 0o777))?;
        }
        #[cfg(not(unix))]
        let _ = mode;
    }
    Ok(InstalledFile {
        path: relative,
        bytes,
        sha256: digest,
    })
}

fn copy_hash<R: Read, W: Write>(
    input: &mut R,
    output: &mut W,
    cancelled: &AtomicBool,
) -> io::Result<(u64, String)> {
    let mut hash = Sha256::new();
    let mut total = 0u64;
    let mut buffer = [0; 65536];
    loop {
        check_cancelled(cancelled)?;
        let count = input.read(&mut buffer)?;
        if count == 0 {
            break;
        }
        total = total
            .checked_add(count as u64)
            .filter(|bytes| *bytes <= MAX_EXPANDED_BYTES)
            .ok_or_else(|| invalid("Expanded package exceeds the safety limit."))?;
        hash.update(&buffer[..count]);
        output.write_all(&buffer[..count])?;
    }
    Ok((total, hex::encode(hash.finalize())))
}

fn verify_package(root: &Path, package: &Package, cancelled: &AtomicBool) -> io::Result<()> {
    check_package_parent(root, package.tool)?;
    verify_package_at(&package_dir(root, package), package, cancelled)
}

fn verify_package_at(
    directory: &Path,
    package: &Package,
    cancelled: &AtomicBool,
) -> io::Result<()> {
    let metadata = fs::symlink_metadata(directory)?;
    if !metadata.is_dir() || metadata.file_type().is_symlink() {
        return Err(invalid("Package root is not a regular directory."));
    }
    let manifest_path = directory.join(MANIFEST);
    let manifest_metadata = fs::symlink_metadata(&manifest_path)?;
    if !manifest_metadata.is_file() || manifest_metadata.file_type().is_symlink() {
        return Err(invalid("Package manifest is not a regular file."));
    }
    let manifest: InstalledManifest = serde_json::from_reader(File::open(manifest_path)?)
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
    if !manifest_matches_data(&manifest, package) {
        return Err(invalid(
            "Package manifest does not match the pinned assets.",
        ));
    }
    let mut names = HashSet::new();
    for file in &manifest.files {
        check_cancelled(cancelled)?;
        if !valid_payload_path(package, &file.path) || !names.insert(file.path.to_ascii_lowercase())
        {
            return Err(invalid(
                "Package manifest contains an invalid or duplicate path.",
            ));
        }
        let path = directory.join(Path::new(&file.path));
        let metadata = fs::symlink_metadata(&path)?;
        if !metadata.is_file() || metadata.file_type().is_symlink() || metadata.len() != file.bytes
        {
            return Err(invalid(&format!(
                "Package file {} is missing or changed size.",
                file.path
            )));
        }
        let mut input = File::open(path)?;
        let digest = hash_file(&mut input, cancelled)?;
        if digest != file.sha256 {
            return Err(invalid(&format!(
                "Package file {} failed integrity verification.",
                file.path
            )));
        }
    }
    if package
        .executables
        .iter()
        .any(|exe| !names.contains(&exe.to_ascii_lowercase()))
    {
        return Err(invalid("Package is missing a required executable."));
    }
    Ok(())
}

fn valid_payload_path(package: &Package, path: &str) -> bool {
    let Ok(parts) = safe_archive_path(path, false) else {
        return false;
    };
    match package.layout {
        Layout::LlamaWindows => {
            if parts.len() == 1 {
                parts[0].to_ascii_lowercase().ends_with(".dll")
                    || parts[0].eq_ignore_ascii_case("llama-server.exe")
            } else {
                package.backend == Compute::Rocm
                    && parts.len() == 3
                    && parts[0] == "hipblaslt"
                    && parts[1] == "library"
                    && matches!(
                        Path::new(&parts[2]).extension().and_then(|e| e.to_str()),
                        Some("co" | "dat" | "hsaco")
                    )
            }
        }
        Layout::LlamaLinux => {
            parts.len() == 1
                && (parts[0] == "llama-server"
                    || parts[0] == "LICENSE"
                    || (parts[0].starts_with("lib") && parts[0].contains(".so")))
        }
        Layout::LlamaMac => {
            parts.len() == 1
                && (parts[0] == "llama-server"
                    || parts[0] == "LICENSE"
                    || parts[0].to_ascii_lowercase().ends_with(".dylib"))
        }
        Layout::FfmpegWindows => {
            parts.len() == 1
                && (parts[0].eq_ignore_ascii_case("ffmpeg.exe")
                    || parts[0].eq_ignore_ascii_case("ffprobe.exe")
                    || parts[0].eq_ignore_ascii_case("license.txt")
                    || parts[0].to_ascii_lowercase().ends_with(".dll"))
        }
    }
}

fn manifest_matches(directory: &Path, package: &Package) -> bool {
    let Ok(file) = File::open(directory.join(MANIFEST)) else {
        return false;
    };
    let Ok(manifest) = serde_json::from_reader::<_, InstalledManifest>(file) else {
        return false;
    };
    manifest_matches_data(&manifest, package)
}

fn manifest_matches_data(manifest: &InstalledManifest, package: &Package) -> bool {
    manifest.id == package.id
        && manifest.tool == package.tool
        && manifest.backend == package.backend
        && manifest.version == package.version
        && manifest.archive_sha256
            == package
                .assets
                .iter()
                .map(|asset| asset.sha256.to_ascii_lowercase())
                .collect::<Vec<_>>()
}

fn write_manifest(directory: &Path, manifest: &InstalledManifest) -> io::Result<()> {
    let contents = serde_json::to_vec(manifest).map_err(io::Error::other)?;
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(directory.join(MANIFEST))?;
    file.write_all(&contents)?;
    file.sync_all()
}

fn hash_file(file: &mut File, cancelled: &AtomicBool) -> io::Result<String> {
    let mut hash = Sha256::new();
    let mut buffer = [0; 65536];
    loop {
        check_cancelled(cancelled)?;
        let count = file.read(&mut buffer)?;
        if count == 0 {
            break;
        }
        hash.update(&buffer[..count]);
    }
    Ok(hex::encode(hash.finalize()))
}

fn repair_error(directory: &Path, detail: &str) -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        format!(
            "Managed package at {} is incomplete or modified ({detail}). Review or remove that package directory, then retry installation.",
            directory.display()
        ),
    )
}

fn invalid(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

fn zip_error(error: zip::result::ZipError) -> io::Error {
    invalid(&format!("Invalid package ZIP: {error}"))
}

/// Run a local hardware probe with bounded output and a single deadline.
pub fn probe_output(
    command: &mut std::process::Command,
    timeout: std::time::Duration,
    limit: usize,
) -> std::io::Result<std::process::Output> {
    use std::{
        io::{self, Read},
        process::Stdio,
        sync::mpsc,
        thread,
        time::{Duration, Instant},
    };

    fn read_pipe(
        pipe: impl Read + Send + 'static,
        limit: usize,
    ) -> mpsc::Receiver<io::Result<Vec<u8>>> {
        let (sender, receiver) = mpsc::channel();
        thread::spawn(move || {
            let mut bytes = Vec::new();
            let result = pipe
                .take(limit as u64 + 1)
                .read_to_end(&mut bytes)
                .and_then(|_| {
                    if bytes.len() > limit {
                        Err(io::Error::new(
                            io::ErrorKind::InvalidData,
                            "Hardware probe output exceeds its limit.",
                        ))
                    } else {
                        Ok(bytes)
                    }
                });
            let _ = sender.send(result);
        });
        receiver
    }

    let deadline = Instant::now() + timeout;
    let timed_out = || io::Error::new(io::ErrorKind::TimedOut, "The hardware probe timed out.");
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let stdout = read_pipe(child.stdout.take().expect("piped probe stdout"), limit);
    let stderr = read_pipe(child.stderr.take().expect("piped probe stderr"), limit);
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if Instant::now() < deadline => thread::sleep(Duration::from_millis(20)),
            outcome => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(outcome.err().unwrap_or_else(timed_out));
            }
        }
    };
    Ok(std::process::Output {
        status,
        stdout: stdout
            .recv_timeout(deadline.saturating_duration_since(Instant::now()))
            .map_err(|_| timed_out())??,
        stderr: stderr
            .recv_timeout(deadline.saturating_duration_since(Instant::now()))
            .map_err(|_| timed_out())??,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::{Compression, write::GzEncoder};
    use std::io::Cursor;
    use tar::{Builder as TarBuilder, EntryType, Header};
    use zip::write::SimpleFileOptions;

    #[cfg(unix)]
    #[test]
    fn probe_drains_both_streams_with_output_and_time_limits() {
        use std::{io::ErrorKind, process::Command, time::Duration};
        let result = probe_output(
            Command::new("sh").args(["-c", "head -c 32768 /dev/zero; head -c 32768 /dev/zero >&2"]),
            Duration::from_secs(3),
            65536,
        )
        .unwrap();
        assert_eq!((result.stdout.len(), result.stderr.len()), (32768, 32768));
        let oversized = probe_output(
            Command::new("sh").args(["-c", "head -c 32768 /dev/zero"]),
            Duration::from_secs(3),
            4096,
        )
        .unwrap_err();
        assert_eq!(oversized.kind(), ErrorKind::InvalidData);
        let timeout = probe_output(
            Command::new("sleep").arg("3"),
            Duration::from_millis(40),
            4096,
        )
        .unwrap_err();
        assert_eq!(timeout.kind(), ErrorKind::TimedOut);
    }

    #[test]
    fn all_advertised_packages_pass_the_installer_pin_check() {
        for package in PACKAGES {
            assert!(
                all_packages().contains(&package),
                "missing pin {}",
                package.id
            );
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn installs_real_linux_llama_archive_when_provided() {
        let Some(archive) = std::env::var_os("SONAFOLIO_LLAMA_LINUX_ARCHIVE") else {
            return;
        };
        let root = tempfile::tempdir().unwrap();
        let package = available(Tool::Assistant)
            .find(|p| p.backend == Compute::Cpu)
            .unwrap();
        let installed = install(
            root.path(),
            package,
            Some(Path::new(&archive)),
            &AtomicBool::new(false),
            &AtomicU64::new(0),
        )
        .unwrap();
        assert!(installed.is_file());
        assert!(installed.parent().unwrap().join("LICENSE").is_file());
        assert!(
            installed
                .parent()
                .unwrap()
                .join("libggml-base.so")
                .is_file()
        );
        assert!(
            std::process::Command::new(installed)
                .arg("--version")
                .status()
                .unwrap()
                .success()
        );
        assert!(installed_executable(root.path(), package).is_some());
    }

    fn zip_bytes(entries: &[(&str, &[u8])]) -> Vec<u8> {
        let mut writer = zip::ZipWriter::new(Cursor::new(Vec::new()));
        for (name, bytes) in entries {
            writer
                .start_file(*name, SimpleFileOptions::default())
                .unwrap();
            writer.write_all(bytes).unwrap();
        }
        writer.finish().unwrap().into_inner()
    }

    fn tar_gz_fixture(cyclic_links: bool) -> Vec<u8> {
        let encoder = GzEncoder::new(Vec::new(), Compression::default());
        let mut builder = TarBuilder::new(encoder);
        let mut server = Header::new_gnu();
        server.set_entry_type(EntryType::Regular);
        server.set_mode(0o755);
        server.set_size(3);
        server.set_cksum();
        builder
            .append_data(&mut server, "llama-b13656/llama-server", &b"srv"[..])
            .unwrap();
        let mut dylib = Header::new_gnu();
        dylib.set_entry_type(EntryType::Regular);
        dylib.set_mode(0o755);
        dylib.set_size(3);
        dylib.set_cksum();
        builder
            .append_data(&mut dylib, "llama-b13656/libggml.0.18.dylib", &b"lib"[..])
            .unwrap();
        let mut first = Header::new_gnu();
        first.set_entry_type(EntryType::Symlink);
        first.set_size(0);
        builder
            .append_link(
                &mut first,
                "llama-b13656/libggml.0.dylib",
                "libggml.0.18.dylib",
            )
            .unwrap();
        let mut alias = Header::new_gnu();
        alias.set_entry_type(EntryType::Symlink);
        alias.set_size(0);
        builder
            .append_link(
                &mut alias,
                "llama-b13656/libggml.dylib",
                if cyclic_links {
                    "libggml.dylib"
                } else {
                    "libggml.0.dylib"
                },
            )
            .unwrap();
        let encoder = builder.into_inner().unwrap();
        encoder.finish().unwrap()
    }

    #[test]
    fn curates_windows_assistant_and_media_zip_payloads() {
        let root = tempfile::tempdir().unwrap();
        let assistant_zip = zip_bytes(&[
            ("llama-server.exe", b"server"),
            ("llama-server-impl.dll", b"impl"),
            ("ggml.dll", b"ggml"),
            ("llama-cli.exe", b"skip"),
        ]);
        let mut assistant_files = BTreeMap::new();
        extract_zip(
            &LLAMA_CPU,
            File::open(write_fixture(root.path(), "llama.zip", &assistant_zip)).unwrap(),
            root.path(),
            &AtomicBool::new(false),
            &mut assistant_files,
            &mut 0,
        )
        .unwrap();
        assert!(assistant_files.contains_key("llama-server.exe"));
        assert!(assistant_files.contains_key("llama-server-impl.dll"));
        assert!(!assistant_files.contains_key("llama-cli.exe"));

        let media_zip = zip_bytes(&[
            (
                "ffmpeg-n9.1-56-ge31618adba-win64-lgpl-shared-9.1/LICENSE.txt",
                b"LGPL",
            ),
            (
                "ffmpeg-n9.1-56-ge31618adba-win64-lgpl-shared-9.1/bin/ffmpeg.exe",
                b"ffmpeg",
            ),
            (
                "ffmpeg-n9.1-56-ge31618adba-win64-lgpl-shared-9.1/bin/ffprobe.exe",
                b"ffprobe",
            ),
            (
                "ffmpeg-n9.1-56-ge31618adba-win64-lgpl-shared-9.1/bin/avcodec-63.dll",
                b"codec",
            ),
            (
                "ffmpeg-n9.1-56-ge31618adba-win64-lgpl-shared-9.1/bin/ffplay.exe",
                b"skip",
            ),
        ]);
        let mut media_files = BTreeMap::new();
        extract_zip(
            &FFMPEG,
            File::open(write_fixture(root.path(), "ffmpeg.zip", &media_zip)).unwrap(),
            root.path(),
            &AtomicBool::new(false),
            &mut media_files,
            &mut 0,
        )
        .unwrap();
        assert!(media_files.contains_key("ffmpeg.exe"));
        assert!(media_files.contains_key("ffprobe.exe"));
        assert!(media_files.contains_key("avcodec-63.dll"));
        assert!(media_files.contains_key("LICENSE.txt"));
        assert!(!media_files.contains_key("ffplay.exe"));
    }

    #[test]
    fn materializes_safe_macos_dylib_alias_chains_and_rejects_cycles() {
        let root = tempfile::tempdir().unwrap();
        let good = tar_gz_fixture(false);
        let archive = write_fixture(root.path(), "metal.tar.gz", &good);
        let mut files = BTreeMap::new();
        extract_tar_gz(
            &LLAMA_METAL,
            File::open(archive).unwrap(),
            root.path(),
            &AtomicBool::new(false),
            &mut files,
            &mut 0,
        )
        .unwrap();
        for name in ["libggml.0.18.dylib", "libggml.0.dylib", "libggml.dylib"] {
            assert_eq!(fs::read(root.path().join(name)).unwrap(), b"lib");
            assert!(
                fs::symlink_metadata(root.path().join(name))
                    .unwrap()
                    .file_type()
                    .is_file()
            );
        }

        let cyclic = tar_gz_fixture(true);
        let cycle_root = tempfile::tempdir().unwrap();
        let archive = write_fixture(cycle_root.path(), "cycle.tar.gz", &cyclic);
        let error = extract_tar_gz(
            &LLAMA_METAL,
            File::open(archive).unwrap(),
            cycle_root.path(),
            &AtomicBool::new(false),
            &mut BTreeMap::new(),
            &mut 0,
        )
        .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
    }

    #[test]
    fn rejects_zip_traversal_and_preserves_no_payload_on_error() {
        let root = tempfile::tempdir().unwrap();
        let bad = zip_bytes(&[("llama-server.exe", b"server"), ("../outside.dll", b"bad")]);
        let error = extract_zip(
            &LLAMA_CPU,
            File::open(write_fixture(root.path(), "bad.zip", &bad)).unwrap(),
            root.path(),
            &AtomicBool::new(false),
            &mut BTreeMap::new(),
            &mut 0,
        )
        .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
        assert!(!root.path().join("outside.dll").exists());
    }

    fn write_fixture(directory: &Path, name: &str, bytes: &[u8]) -> PathBuf {
        let path = directory.join(name);
        fs::write(&path, bytes).unwrap();
        path
    }

    fn synthetic_package_directory(directory: &Path, package: &Package) {
        fs::create_dir_all(directory).unwrap();
        let payload = [
            ("llama-server.exe", b"server".as_slice()),
            ("llama-server-impl.dll", b"implementation".as_slice()),
        ];
        let files = payload
            .iter()
            .map(|(name, bytes)| {
                fs::write(directory.join(name), bytes).unwrap();
                InstalledFile {
                    path: (*name).to_owned(),
                    bytes: bytes.len() as u64,
                    sha256: hex::encode(Sha256::digest(bytes)),
                }
            })
            .collect();
        write_manifest(
            directory,
            &InstalledManifest {
                id: package.id.to_owned(),
                tool: package.tool,
                backend: package.backend,
                version: package.version.to_owned(),
                archive_sha256: package
                    .assets
                    .iter()
                    .map(|asset| asset.sha256.to_owned())
                    .collect(),
                files,
            },
        )
        .unwrap();
    }

    #[test]
    fn verifies_before_publish_and_does_not_remove_a_peer_package_on_cancel() {
        let root = tempfile::tempdir().unwrap();
        let parent = package_dir(root.path(), &LLAMA_CPU)
            .parent()
            .unwrap()
            .to_owned();
        fs::create_dir_all(&parent).unwrap();
        let payload = parent.join("staged-payload");
        synthetic_package_directory(&payload, &LLAMA_CPU);
        let cancelled = AtomicBool::new(true);
        let error =
            publish_verified_payload(root.path(), &LLAMA_CPU, &payload, &cancelled).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::Interrupted);
        assert!(!package_dir(root.path(), &LLAMA_CPU).exists());

        // Simulate another installer winning the final rename. This package is verified and
        // returned to the caller; cancellation after publication cannot delete it.
        let target = package_dir(root.path(), &LLAMA_CPU);
        synthetic_package_directory(&target, &LLAMA_CPU);
        fs::write(payload.join("llama-server.exe"), b"server").unwrap();
        let executable =
            publish_verified_payload(root.path(), &LLAMA_CPU, &payload, &AtomicBool::new(false))
                .unwrap();
        assert_eq!(executable, target.join(LLAMA_CPU.executable));
        assert!(executable.is_file());
        assert!(verify_package(root.path(), &LLAMA_CPU, &AtomicBool::new(false)).is_ok());
    }

    #[test]
    fn no_replace_publish_preserves_an_empty_concurrent_collision() {
        let root = tempfile::tempdir().unwrap();
        let parent = ensure_package_parent(root.path(), LLAMA_CPU.tool).unwrap();
        let payload = parent.join("staged-payload");
        synthetic_package_directory(&payload, &LLAMA_CPU);
        let target = package_dir(root.path(), &LLAMA_CPU);
        fs::create_dir(&target).unwrap();
        let error =
            publish_verified_payload(root.path(), &LLAMA_CPU, &payload, &AtomicBool::new(false))
                .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::AlreadyExists);
        assert!(fs::read_dir(target).unwrap().next().is_none());
        assert!(payload.join(MANIFEST).is_file());
    }

    #[test]
    fn previous_offline_package_is_verified_and_superseded_by_the_current_pin() {
        let root = tempfile::tempdir().unwrap();
        let old = previous::PACKAGES
            .iter()
            .find(|pack| pack.id == "llama-cpu-b10221")
            .unwrap();
        let directory = package_dir(root.path(), old);
        synthetic_package_directory(&directory, old);
        assert_eq!(installed_pin(root.path(), &LLAMA_CPU).version, "b10221");
        assert_eq!(
            installed_executable(root.path(), &LLAMA_CPU),
            Some(directory.join("llama-server.exe"))
        );
        fs::write(directory.join("llama-server-impl.dll"), b"modified-bytes").unwrap();
        assert_eq!(installed_executable(root.path(), &LLAMA_CPU), None);
        let current = package_dir(root.path(), &LLAMA_CPU);
        synthetic_package_directory(&current, &LLAMA_CPU);
        assert_eq!(
            installed_executable(root.path(), &LLAMA_CPU),
            Some(current.join("llama-server.exe"))
        );
    }

    #[test]
    fn existing_recognized_packages_are_fully_verified_before_reuse() {
        let root = tempfile::tempdir().unwrap();
        let target = package_dir(root.path(), &LLAMA_CPU);
        synthetic_package_directory(&target, &LLAMA_CPU);
        let executable = install(
            root.path(),
            &LLAMA_CPU,
            None,
            &AtomicBool::new(false),
            &AtomicU64::new(0),
        )
        .unwrap();
        assert!(executable.is_file());
        fs::write(target.join("llama-server-impl.dll"), b"modified-bytes").unwrap();
        let error = install(
            root.path(),
            &LLAMA_CPU,
            None,
            &AtomicBool::new(false),
            &AtomicU64::new(0),
        )
        .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
        assert_eq!(
            fs::read(target.join("llama-server.exe")).unwrap(),
            b"server"
        );
    }

    #[test]
    #[ignore = "uses the provisioned scratch FFmpeg package; run explicitly with SONAFOLIO_TEST_FFMPEG_ZIP"]
    fn scratch_ffmpeg_archive_installs_and_probes_media() {
        let archive = std::env::var_os("SONAFOLIO_TEST_FFMPEG_ZIP").expect("scratch archive path");
        let root = tempfile::tempdir().unwrap();
        let executable = install(
            root.path(),
            &FFMPEG,
            Some(Path::new(&archive)),
            &AtomicBool::new(false),
            &AtomicU64::new(0),
        )
        .unwrap();
        let directory = executable.parent().unwrap();
        assert!(directory.join("ffprobe.exe").is_file());
        #[cfg(windows)]
        {
            use std::process::Command;
            let wave = root.path().join("probe.wav");
            let status = Command::new(&executable)
                .args([
                    "-hide_banner",
                    "-f",
                    "lavfi",
                    "-i",
                    "sine=frequency=440:duration=0.1",
                    "-c:a",
                    "pcm_s16le",
                ])
                .arg(&wave)
                .status()
                .unwrap();
            assert!(status.success());
            let output = Command::new(directory.join("ffprobe.exe"))
                .args([
                    "-v",
                    "error",
                    "-show_entries",
                    "format=format_name",
                    "-of",
                    "default=noprint_wrappers=1:nokey=1",
                ])
                .arg(&wave)
                .output()
                .unwrap();
            assert!(output.status.success());
            assert!(String::from_utf8_lossy(&output.stdout).contains("wav"));
        }
    }

    #[test]
    #[ignore = "uses provisioned scratch bundles; run with SONAFOLIO_TEST_PACKAGE_<ID> paths"]
    fn scratch_runtime_archives_install_with_pinned_hashes() {
        let root = tempfile::tempdir().unwrap();
        for (package, env_name) in [
            (&LLAMA_CPU, "SONAFOLIO_TEST_PACKAGE_LLAMA_CPU"),
            (&LLAMA_VULKAN, "SONAFOLIO_TEST_PACKAGE_LLAMA_VULKAN"),
            (&LLAMA_CUDA, "SONAFOLIO_TEST_PACKAGE_LLAMA_CUDA"),
            (&LLAMA_ROCM, "SONAFOLIO_TEST_PACKAGE_LLAMA_ROCM"),
            (&LLAMA_METAL, "SONAFOLIO_TEST_PACKAGE_LLAMA_METAL"),
            (&FFMPEG, "SONAFOLIO_TEST_PACKAGE_FFMPEG"),
        ] {
            if let Some(path) = std::env::var_os(env_name) {
                let path = PathBuf::from(path);
                let executable = install(
                    root.path(),
                    package,
                    Some(&path),
                    &AtomicBool::new(false),
                    &AtomicU64::new(0),
                )
                .unwrap();
                assert!(executable.is_file());
            }
        }
    }
}
