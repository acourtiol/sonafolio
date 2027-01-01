//! Verified, on-demand transcribe.cpp and Cohere Q8 installation.

use crate::download::{
    check_cancelled, download_to_temp, download_to_temp_with_offset, verify_contents,
};
use flate2::read::GzDecoder;
use std::{
    collections::HashSet,
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    path::{Component, Path, PathBuf},
    sync::{
        Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::SystemTime,
};

pub(crate) const VERSION: &str = "0.6.0";
const MAC_ARCHIVE: Asset = Asset {
    bytes: 2_823_711,
    sha256: "fd0449374270bf29e38669dbb503d9ab646b0ee6f04a6fff208f2e76c41bde2a",
    url: "https://github.com/handy-computer/transcribe.cpp/releases/download/v0.6.0/transcribe-native-0.6.0-macos-arm64-metal.tar.gz",
    directory: "transcribe-native-macos-arm64-metal",
    library: "libtranscribe.dylib",
};
#[cfg_attr(
    not(all(target_os = "windows", target_arch = "x86_64")),
    allow(dead_code)
)]
const WINDOWS_ARCHIVE: Asset = Asset {
    bytes: 18_044_508,
    sha256: "d30604227513b5b6545544940806379b5d4e2349efd47265d4db6611cdab453f",
    url: "https://github.com/handy-computer/transcribe.cpp/releases/download/v0.6.0/transcribe-native-0.6.0-windows-x86_64-cpu-vulkan.tar.gz",
    directory: "transcribe-native-windows-x86_64-cpu-vulkan",
    library: "transcribe.dll",
};
const STANDARD: ModelAsset = ModelAsset {
    bytes: 2_352_361_856,
    sha256: "5541edf296d1c2eac72aa299d653ad750dc1161c8986e1a3df560c3f1507d9ca",
    url: "https://huggingface.co/handy-computer/cohere-transcribe-2.0-gguf/resolve/c5ee570b152bafdede71a08da15a10526d889209/cohere-transcribe-2.0-Q8_0.gguf",
    file: "cohere-transcribe-2.0-Q8_0.gguf",
};
const NANO: ModelAsset = ModelAsset {
    bytes: 527_797_280,
    sha256: "2afb16bce03e75f2c25aefc3dbc0eaba8734a98a6ddb3bba50147d6b6fcbcd89",
    url: "https://huggingface.co/handy-computer/cohere-transcribe-2.0-nano-gguf/resolve/e964315c3683c5c767418452ccce0819f455ac11/cohere-transcribe-2.0-nano-Q8_0.gguf",
    file: "cohere-transcribe-2.0-nano-Q8_0.gguf",
};

#[derive(Clone, Copy)]
struct Asset {
    bytes: u64,
    sha256: &'static str,
    url: &'static str,
    directory: &'static str,
    library: &'static str,
}

#[derive(Clone, Copy)]
struct ModelAsset {
    bytes: u64,
    sha256: &'static str,
    url: &'static str,
    file: &'static str,
}

#[derive(Clone, Copy)]
struct FilePin {
    name: &'static str,
    bytes: u64,
    sha256: &'static str,
}

#[cfg_attr(
    not(all(target_os = "macos", target_arch = "aarch64")),
    allow(dead_code)
)]
const MAC_FILES: &[FilePin] = &[
    FilePin {
        name: "contract.json",
        bytes: 113,
        sha256: "3b8503be3b694e566aafa96f43ae55ea3d7427f5a8ef557d1adb1da7074cf80a",
    },
    FilePin {
        name: "libggml-base.dylib",
        bytes: 691_520,
        sha256: "4ddd148cde174dd8f40c326ec81e1e372acdf719f05a933d7e61b4bc5f0a727c",
    },
    FilePin {
        name: "libggml-cpu.dylib",
        bytes: 934_816,
        sha256: "de4e9eeb20f2fba16342332fd962edab619e2569e08ab242a194f133f3ef4ddd",
    },
    FilePin {
        name: "libggml-metal.dylib",
        bytes: 6_040_848,
        sha256: "cd8fb672ad573d4f51e7cf026c6ec6529ae08a22e6c4393fbcd7c74b26f8445e",
    },
    FilePin {
        name: "libggml.dylib",
        bytes: 72_976,
        sha256: "9c8788ee3bf70bce6fcdaac3f7857a21ceb51a75cf7f96bef005d9efc31327e2",
    },
    FilePin {
        name: "libtranscribe.dylib",
        bytes: 2_131_104,
        sha256: "210a84a56b5541a6c7180cd644c97ff0366ed563ec0b1f6f47fe1287e497bea3",
    },
];

#[cfg_attr(
    not(all(target_os = "windows", target_arch = "x86_64")),
    allow(dead_code)
)]
const WINDOWS_FILES: &[FilePin] = &[
    FilePin {
        name: "contract.json",
        bytes: 125,
        sha256: "659cb55b27f41e0a29821c6bc389139da5c2a9c7fa15a8211b59383cfb93b985",
    },
    FilePin {
        name: "ggml-base.dll",
        bytes: 712_192,
        sha256: "1b654f23ed4e0a931966564eae842cbc592baa99ff186abf3c1f79faa472ba9c",
    },
    FilePin {
        name: "ggml-cpu-alderlake.dll",
        bytes: 1_114_624,
        sha256: "7f403f19221aec401ac729d56b92a2e81ed349dc5cd85e155dd07b1fe5f7f269",
    },
    FilePin {
        name: "ggml-cpu-cannonlake.dll",
        bytes: 1_232_896,
        sha256: "9213efa90456d00d7b638a19809ced43f1a0b3e2de76170a7483336e925e18d5",
    },
    FilePin {
        name: "ggml-cpu-cascadelake.dll",
        bytes: 1_235_456,
        sha256: "fe92aafc4d3070afcb7e3880fafa746e8e2bbd309daddf27ae35e379b3feefc1",
    },
    FilePin {
        name: "ggml-cpu-haswell.dll",
        bytes: 1_116_160,
        sha256: "45b56ae5547a86bb27ac4298fae6cb1a9444be6975fe99198192636b0ecd201e",
    },
    FilePin {
        name: "ggml-cpu-icelake.dll",
        bytes: 1_235_456,
        sha256: "1c085e030e136b525521b595f98219a2704f9e93526b67de673016e2d40ae3ba",
    },
    FilePin {
        name: "ggml-cpu-sandybridge.dll",
        bytes: 1_094_144,
        sha256: "5e9f9f9245db70a63aaf5fdfa7459ea66d46f7bb23083b871484e2fcdbe15858",
    },
    FilePin {
        name: "ggml-cpu-skylakex.dll",
        bytes: 1_232_896,
        sha256: "f3742dd33d3546df7d54bf19202190dbf38d8269646bc0e840d7b655f5781cf8",
    },
    FilePin {
        name: "ggml-cpu-sse42.dll",
        bytes: 861_184,
        sha256: "db4ff45b3fd9fa8b8f371760cdb98aed53a3141c77e7b53b1938239979061a81",
    },
    FilePin {
        name: "ggml-cpu-x64.dll",
        bytes: 862_208,
        sha256: "c636957d6b10291e8af897e33328534d5ae39fef4abbf5629da22143aa8de3eb",
    },
    FilePin {
        name: "ggml-vulkan.dll",
        bytes: 43_355_648,
        sha256: "fa8b8b13655cca70476c1792ad749aee3e2a60d2b376dea1c9979b2beeeefca2",
    },
    FilePin {
        name: "ggml.dll",
        bytes: 61_440,
        sha256: "c2e0953c4ec01f71a0dfb991382d8c2d240a63ade24ec390d36dfb3319fe495a",
    },
    FilePin {
        name: "transcribe.dll",
        bytes: 2_636_288,
        sha256: "5b6e946a852b995b1e2454c105bc418a5af30628e203d83e57ab4e6a55b852e7",
    },
];

fn asset() -> io::Result<Asset> {
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    {
        Ok(MAC_ARCHIVE)
    }
    #[cfg(all(target_os = "windows", target_arch = "x86_64"))]
    {
        Ok(WINDOWS_ARCHIVE)
    }
    #[cfg(not(any(
        all(target_os = "macos", target_arch = "aarch64"),
        all(target_os = "windows", target_arch = "x86_64")
    )))]
    {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "Cohere transcribe.cpp is not qualified for this platform.",
        ))
    }
}

fn file_pins() -> io::Result<&'static [FilePin]> {
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    {
        Ok(MAC_FILES)
    }
    #[cfg(all(target_os = "windows", target_arch = "x86_64"))]
    {
        Ok(WINDOWS_FILES)
    }
    #[cfg(not(any(
        all(target_os = "macos", target_arch = "aarch64"),
        all(target_os = "windows", target_arch = "x86_64")
    )))]
    {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "Cohere transcribe.cpp is not qualified for this platform.",
        ))
    }
}

fn model(nano: bool) -> ModelAsset {
    if nano { NANO } else { STANDARD }
}

fn engine_dir(root: &Path) -> PathBuf {
    root.join("engines").join("transcribe.cpp").join(VERSION)
}

/// Whether this build has a pinned package for its native platform.
pub fn available() -> bool {
    asset().is_ok()
}

/// Return installed native library and model paths after inexpensive shape checks.
pub fn paths(root: &Path, nano: bool) -> io::Result<(PathBuf, PathBuf)> {
    let asset = asset()?;
    let library = engine_dir(root).join(asset.library);
    let weights = root.join(model(nano).file);
    let library_pin = file_pins()?
        .iter()
        .find(|f| f.name == asset.library)
        .ok_or_else(|| invalid("Native library pin is missing."))?;
    ensure_shape(&library, library_pin.bytes)?;
    ensure_shape(&weights, model(nano).bytes)?;
    Ok((library, weights))
}

/// Verify every loadable engine component and the selected weights before use.
pub fn verify(library: &Path, weights: &Path, nano: bool) -> io::Result<()> {
    verify_with_cancel(library, weights, nano, &AtomicBool::new(false))
}

fn verify_with_cancel(
    library: &Path,
    weights: &Path,
    nano: bool,
    cancelled: &AtomicBool,
) -> io::Result<()> {
    let asset = asset()?;
    if library.file_name().and_then(|s| s.to_str()) != Some(asset.library) {
        return Err(invalid("Unexpected transcribe.cpp library path."));
    }
    let directory = library
        .parent()
        .ok_or_else(|| invalid("Missing engine directory."))?;
    verify_directory(directory, asset, cancelled)?;
    if weights.file_name().and_then(|s| s.to_str()) != Some(model(nano).file) {
        return Err(invalid("Unexpected Cohere model path."));
    }
    verify_file(weights, model(nano).bytes, model(nano).sha256, cancelled)
}

/// Install the platform library and selected model with verified staging and atomic publication.
pub fn install(
    root: &Path,
    nano: bool,
    cancelled: &AtomicBool,
    received: &AtomicU64,
) -> io::Result<()> {
    install_with_limit(root, nano, cancelled, received, u64::MAX)
}

#[derive(Debug)]
pub struct RecheckRequired;

impl std::fmt::Display for RecheckRequired {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("Cohere files changed after the download size was checked.")
    }
}

impl std::error::Error for RecheckRequired {}

/// Recheck the download size before making network requests.
pub fn install_with_limit(
    root: &Path,
    nano: bool,
    cancelled: &AtomicBool,
    received: &AtomicU64,
    approved_bytes: u64,
) -> io::Result<()> {
    check_cancelled(cancelled)?;
    let asset = asset()?;
    let engine_missing = engine_missing_bytes(root, cancelled)?;
    let model = model(nano);
    let target = root.join(model.file);
    let valid_model = if target_exists(&target)? {
        match verify_file(&target, model.bytes, model.sha256, cancelled) {
            Ok(()) => true,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => return Err(error),
            Err(_) => false,
        }
    } else {
        false
    };
    let required = engine_missing.saturating_add(if valid_model { 0 } else { model.bytes });
    if required > approved_bytes {
        return Err(io::Error::other(RecheckRequired));
    }
    fs::create_dir_all(root)?;
    install_engine(root, asset, engine_missing, cancelled, received)?;
    check_cancelled(cancelled)?;
    if valid_model {
        received.store(engine_missing, Ordering::Relaxed);
    } else {
        let stage = download_to_temp_with_offset(
            model.url,
            model.bytes,
            model.sha256,
            root,
            engine_missing,
            cancelled,
            received,
        )?;
        check_cancelled(cancelled)?;
        let file = stage.reopen()?;
        file.sync_all()?;
        if target_exists(&target)? {
            let backup = tempfile::Builder::new()
                .prefix(".cohere-model-rollback-")
                .tempdir_in(root)?;
            let previous = backup.path().join("previous-model");
            publish_with_rollback(&target, &previous, || {
                stage
                    .persist_noclobber(&target)
                    .map(|_| ())
                    .map_err(|error| error.error)
            })?;
        } else {
            match stage.persist_noclobber(&target) {
                Ok(_) => {}
                Err(error) if error.error.kind() == io::ErrorKind::AlreadyExists => {
                    verify_file(&target, model.bytes, model.sha256, cancelled)?
                }
                Err(error) => return Err(error.error),
            }
        }
    }
    let (library, weights) = paths(root, nano)?;
    verify_with_cancel(&library, &weights, nano, cancelled)
}

#[derive(Clone, PartialEq, Eq)]
struct Stamp {
    path: PathBuf,
    len: u64,
    modified: SystemTime,
}

fn stamp(path: &Path) -> Option<Stamp> {
    let metadata = fs::symlink_metadata(path).ok()?;
    if metadata.file_type().is_symlink() {
        return None;
    }
    Some(Stamp {
        path: path.to_owned(),
        len: metadata.len(),
        modified: metadata.modified().ok()?,
    })
}

#[derive(Clone)]
struct CheckedArtifact {
    stamps: Option<Vec<Stamp>>,
    valid: bool,
}

impl CheckedArtifact {
    fn scan(paths: &[PathBuf], previous: Option<&Self>, verify: impl FnOnce() -> bool) -> Self {
        let stamps = paths
            .iter()
            .map(|path| stamp(path))
            .collect::<Option<Vec<_>>>();
        let valid = match (&stamps, previous) {
            (Some(current), Some(old)) if old.valid && old.stamps.as_ref() == Some(current) => true,
            _ => verify(),
        };
        Self { stamps, valid }
    }
}

/// A checked setup estimate. Inspect on a background worker, never in rendering.
#[derive(Clone)]
pub struct InstallPlan {
    engine: CheckedArtifact,
    nano: CheckedArtifact,
    standard: CheckedArtifact,
    engine_bytes: u64,
    epoch: u64,
}

static PLAN_CACHE: Mutex<Option<InstallPlan>> = Mutex::new(None);
static PLAN_EPOCH: AtomicU64 = AtomicU64::new(0);

impl InstallPlan {
    /// Force a fresh check when installation detects an unexpected change.
    pub fn invalidate_cache() {
        PLAN_EPOCH.fetch_add(1, Ordering::Relaxed);
    }

    pub fn inspect(root: &Path) -> Option<Self> {
        let asset = asset().ok()?;
        let pins = file_pins().ok()?;
        // Several model scans can overlap at startup. Serialize the expensive
        // checks and reuse their result while the file metadata stays unchanged.
        let mut cache = PLAN_CACHE.lock().unwrap_or_else(|error| error.into_inner());
        let epoch = PLAN_EPOCH.load(Ordering::Relaxed);
        let previous = cache.as_ref().filter(|plan| plan.epoch == epoch);
        let directory = engine_dir(root);
        let engine_paths: Vec<_> = std::iter::once(directory.clone())
            .chain(pins.iter().map(|pin| directory.join(pin.name)))
            .collect();
        let cancelled = AtomicBool::new(false);
        let engine =
            CheckedArtifact::scan(&engine_paths, previous.map(|plan| &plan.engine), || {
                verify_directory(&directory, asset, &cancelled).is_ok()
            });
        let check_model = |model: ModelAsset, old: Option<&CheckedArtifact>| {
            let path = root.join(model.file);
            CheckedArtifact::scan(std::slice::from_ref(&path), old, || {
                verify_file(&path, model.bytes, model.sha256, &cancelled).is_ok()
            })
        };
        let plan = Self {
            engine,
            nano: check_model(NANO, previous.map(|plan| &plan.nano)),
            standard: check_model(STANDARD, previous.map(|plan| &plan.standard)),
            engine_bytes: asset.bytes,
            epoch,
        };
        *cache = Some(plan.clone());
        Some(plan)
    }

    pub fn engine_bytes(&self) -> u64 {
        if self.engine.valid {
            0
        } else {
            self.engine_bytes
        }
    }

    pub fn model_bytes(&self, nano: bool) -> u64 {
        let (checked, model) = if nano {
            (&self.nano, NANO)
        } else {
            (&self.standard, STANDARD)
        };
        if checked.valid { 0 } else { model.bytes }
    }

    pub fn bytes(&self, nano: bool) -> u64 {
        self.engine_bytes().saturating_add(self.model_bytes(nano))
    }

    /// The installer verifies the complete engine and the selected weights before success.
    pub fn record_install(&mut self, nano: bool) {
        self.engine.valid = true;
        if nano {
            self.nano.valid = true;
        } else {
            self.standard.valid = true;
        }
    }
}

/// Maximum package size when no checked plan is available.
pub fn maximum_download_bytes(nano: bool, include_engine: bool) -> u64 {
    let engine = if include_engine {
        asset().map_or(0, |asset| asset.bytes)
    } else {
        0
    };
    engine.saturating_add(model(nano).bytes)
}

fn engine_missing_bytes(root: &Path, cancelled: &AtomicBool) -> io::Result<u64> {
    let asset = asset()?;
    match verify_directory(&engine_dir(root), asset, cancelled) {
        Ok(()) => Ok(0),
        Err(error) if error.kind() == io::ErrorKind::Interrupted => Err(error),
        Err(_) => Ok(asset.bytes),
    }
}

fn install_engine(
    root: &Path,
    asset: Asset,
    missing: u64,
    cancelled: &AtomicBool,
    received: &AtomicU64,
) -> io::Result<()> {
    let destination = engine_dir(root);
    let parent = destination
        .parent()
        .ok_or_else(|| invalid("Missing runtime parent."))?;
    fs::create_dir_all(parent)?;
    if missing == 0 {
        received.store(0, Ordering::Relaxed);
        return Ok(());
    }
    let archive = download_to_temp(
        asset.url,
        asset.bytes,
        asset.sha256,
        parent,
        cancelled,
        received,
    )?;
    let stage = tempfile::Builder::new()
        .prefix(".transcribe-stage-")
        .tempdir_in(parent)?;
    let staged = stage.path().join("new");
    fs::create_dir(&staged)?;
    extract_archive(archive.reopen()?, asset, &staged, cancelled)?;
    verify_directory(&staged, asset, cancelled)?;
    check_cancelled(cancelled)?;

    let backup = target_exists(&destination)?.then(|| stage.path().join("previous"));
    if let Some(previous) = &backup {
        publish_directory(&staged, &destination, previous)?;
    } else {
        fs::rename(&staged, &destination)?;
    }
    if let Err(error) = verify_directory(&destination, asset, cancelled) {
        if let Some(previous) = backup {
            let _ = fs::remove_dir_all(&destination);
            if let Err(restore) = fs::rename(previous, &destination) {
                return Err(io::Error::new(
                    restore.kind(),
                    format!("Engine verification failed ({error}); rollback failed ({restore})."),
                ));
            }
        }
        return Err(error);
    }
    Ok(())
}

fn publish_with_rollback(
    destination: &Path,
    previous: &Path,
    publish: impl FnOnce() -> io::Result<()>,
) -> io::Result<()> {
    fs::rename(destination, previous)?;
    match publish() {
        Ok(_) => Ok(()),
        Err(error) => {
            if let Err(restore) = fs::rename(previous, destination) {
                return Err(io::Error::new(
                    restore.kind(),
                    format!(
                        "Model publication failed ({}); rollback failed ({restore}).",
                        error
                    ),
                ));
            }
            Err(error)
        }
    }
}

fn publish_directory(staged: &Path, destination: &Path, previous: &Path) -> io::Result<()> {
    fs::rename(destination, previous)?;
    if let Err(error) = fs::rename(staged, destination) {
        if let Err(restore) = fs::rename(previous, destination) {
            return Err(io::Error::new(
                restore.kind(),
                format!("Engine publication failed ({error}); rollback failed ({restore})."),
            ));
        }
        return Err(error);
    }
    Ok(())
}

fn extract_archive(
    file: File,
    asset: Asset,
    destination: &Path,
    cancelled: &AtomicBool,
) -> io::Result<()> {
    let decoder = GzDecoder::new(file);
    let mut archive = tar::Archive::new(decoder);
    let pins = file_pins()?;
    let mut seen = HashSet::new();
    let mut total = 0u64;
    for item in archive.entries()? {
        check_cancelled(cancelled)?;
        let mut entry = item?;
        let path = entry.path()?.into_owned();
        let mut parts = path.components();
        if parts.next() != Some(Component::Normal(asset.directory.as_ref())) {
            return Err(invalid("Native archive contains an unexpected root."));
        }
        let relative = parts.collect::<PathBuf>();
        if relative.as_os_str().is_empty() {
            continue;
        }
        if relative
            .components()
            .any(|c| !matches!(c, Component::Normal(_)))
        {
            return Err(invalid("Native archive contains an unsafe path."));
        }
        if relative.starts_with("licenses") {
            if entry.header().entry_type().is_dir() {
                fs::create_dir_all(destination.join(&relative))?;
                continue;
            }
            if !entry.header().entry_type().is_file() || relative.components().count() > 5 {
                return Err(invalid(
                    "Native archive contains an unsupported license entry.",
                ));
            }
        } else {
            let name = relative
                .to_str()
                .ok_or_else(|| invalid("Native archive filename is invalid."))?;
            if !pins.iter().any(|p| p.name == name) || !entry.header().entry_type().is_file() {
                return Err(invalid(
                    "Native archive contains an unexpected engine file.",
                ));
            }
            if !seen.insert(name.to_owned()) {
                return Err(invalid("Native archive contains a duplicate file."));
            }
        }
        let declared = entry.header().size()?;
        total = total
            .checked_add(declared)
            .filter(|n| *n <= 256 * 1024 * 1024)
            .ok_or_else(|| invalid("Native archive expands beyond its safety limit."))?;
        let target = destination.join(&relative);
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent)?;
        }
        let mut output = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(target)?;
        let mut copied = 0u64;
        let mut buffer = [0; 65536];
        loop {
            check_cancelled(cancelled)?;
            let count = entry.read(&mut buffer)?;
            if count == 0 {
                break;
            }
            copied = copied
                .checked_add(count as u64)
                .filter(|n| *n <= declared)
                .ok_or_else(|| invalid("Native archive entry exceeds its declared size."))?;
            output.write_all(&buffer[..count])?;
        }
        if copied != declared {
            return Err(invalid("Native archive entry size is invalid."));
        }
        output.sync_all()?;
    }
    if seen.len() != pins.len() {
        return Err(invalid("Native archive is missing a pinned engine file."));
    }
    Ok(())
}

fn verify_directory(directory: &Path, asset: Asset, cancelled: &AtomicBool) -> io::Result<()> {
    let pins = file_pins()?;
    verify_engine_tree(directory, pins)?;
    for pin in pins {
        verify_file(&directory.join(pin.name), pin.bytes, pin.sha256, cancelled)?;
    }
    let contract = fs::read(directory.join("contract.json"))?;
    // The pinned file hash above also covers whitespace and platform line endings.
    let (backend, lane) = if asset.directory == MAC_ARCHIVE.directory {
        ("metal", "metal")
    } else {
        ("vulkan", "cpu-vulkan")
    };
    let expected = serde_json::json!({
        "version": VERSION,
        "header_hash": "bbf5386cbd965136",
        "backends": [backend, "cpu"],
        "lane": lane,
    });
    if serde_json::from_slice::<serde_json::Value>(&contract)? != expected {
        return Err(invalid(
            "Unexpected transcribe.cpp version or ABI contract.",
        ));
    }
    Ok(())
}

fn verify_engine_tree(directory: &Path, pins: &[FilePin]) -> io::Result<()> {
    let expected = pins.iter().map(|pin| pin.name).collect::<HashSet<_>>();
    for entry in fs::read_dir(directory)? {
        let entry = entry?;
        let name = entry.file_name();
        let name = name
            .to_str()
            .ok_or_else(|| invalid("Engine directory contains an invalid filename."))?;
        let metadata = fs::symlink_metadata(entry.path())?;
        if !metadata.file_type().is_file() && !metadata.file_type().is_dir() {
            return Err(invalid("Engine directory contains a link or special file."));
        }
        if name == "licenses" {
            verify_license_tree(&entry.path())?;
        } else if !expected.contains(&name) {
            return Err(invalid("Engine directory contains an unpinned file."));
        }
    }
    for pin in pins {
        ensure_shape(&directory.join(pin.name), pin.bytes)?;
    }
    Ok(())
}

fn verify_license_tree(directory: &Path) -> io::Result<()> {
    for entry in fs::read_dir(directory)? {
        let entry = entry?;
        let metadata = fs::symlink_metadata(entry.path())?;
        if metadata.file_type().is_symlink()
            || (!metadata.file_type().is_file() && !metadata.file_type().is_dir())
        {
            return Err(invalid(
                "Engine license folder contains a link or special file.",
            ));
        }
        if metadata.file_type().is_dir() {
            verify_license_tree(&entry.path())?;
        } else if entry
            .path()
            .extension()
            .and_then(|extension| extension.to_str())
            .is_some_and(|extension| {
                matches!(
                    extension.to_ascii_lowercase().as_str(),
                    "dll" | "dylib" | "so"
                )
            })
        {
            return Err(invalid(
                "Engine license folder contains an unpinned dynamic library.",
            ));
        }
    }
    Ok(())
}

fn verify_file(path: &Path, bytes: u64, hash: &str, cancelled: &AtomicBool) -> io::Result<()> {
    let metadata = fs::symlink_metadata(path)?;
    if !metadata.file_type().is_file() {
        return Err(invalid("Pinned artifact is not a regular file."));
    }
    verify_contents(&mut File::open(path)?, bytes, hash, cancelled)
}

fn ensure_shape(path: &Path, bytes: u64) -> io::Result<()> {
    let metadata = fs::symlink_metadata(path)?;
    if !metadata.file_type().is_file() || metadata.len() != bytes {
        return Err(invalid("Pinned artifact is not installed."));
    }
    Ok(())
}

fn target_exists(path: &Path) -> io::Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.file_type().is_dir() || metadata.file_type().is_file() => Ok(true),
        Ok(_) => Err(invalid(
            "Install target is not a regular file or directory.",
        )),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error),
    }
}

fn invalid(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pins_match_qualification_manifest_and_platform_paths_are_stable() {
        let pins: serde_json::Value = serde_json::from_str(include_str!(
            "../../../packaging/qualification/cohere-pins.json"
        ))
        .unwrap();
        assert_eq!(pins["version"], VERSION);
        for (target, archive) in [
            ("macos-arm64-metal", MAC_ARCHIVE),
            ("windows-x86_64-cpu-vulkan", WINDOWS_ARCHIVE),
        ] {
            let pin = &pins["engines"][target];
            assert_eq!(pin["bytes"], archive.bytes);
            assert_eq!(pin["sha256"], archive.sha256);
            assert_eq!(pin["library"], archive.library);
            assert_eq!(archive.directory, format!("transcribe-native-{target}"));
            assert!(archive.url.ends_with(&format!(
                "/v{VERSION}/transcribe-native-{VERSION}-{target}.tar.gz"
            )));
        }
        for (name, model) in [("standard", STANDARD), ("nano", NANO)] {
            let pin = &pins["models"][name];
            assert_eq!(pin["bytes"], model.bytes);
            assert_eq!(pin["sha256"], model.sha256);
            let revision = pin["revision"].as_str().unwrap();
            assert!(
                model
                    .url
                    .ends_with(&format!("/resolve/{revision}/{}", model.file))
            );
        }
        if available() {
            let directory = tempfile::tempdir().unwrap();
            let root = directory.path();
            let standard = paths(root, false).unwrap_err();
            assert_eq!(standard.kind(), io::ErrorKind::NotFound);
        }
    }

    #[test]
    fn download_size_accounts_for_model_and_engine_independently() {
        if available() {
            let directory = tempfile::tempdir().unwrap();
            let root = directory.path();
            let plan = InstallPlan::inspect(root).unwrap();
            assert_eq!(plan.bytes(false), asset().unwrap().bytes + STANDARD.bytes);
            assert_eq!(plan.bytes(true), asset().unwrap().bytes + NANO.bytes);
        } else {
            assert!(InstallPlan::inspect(Path::new("/tmp/unused")).is_none());
        }
    }

    #[test]
    fn verification_cache_rechecks_changed_files() {
        use std::cell::Cell;

        let directory = tempfile::tempdir().unwrap();
        let file = directory.path().join("model");
        fs::write(&file, b"good").unwrap();
        let calls = Cell::new(0);
        let check = || {
            calls.set(calls.get() + 1);
            fs::read(&file).unwrap() == b"good"
        };
        let first = CheckedArtifact::scan(std::slice::from_ref(&file), None, check);
        assert!(first.valid);
        let reused = CheckedArtifact::scan(std::slice::from_ref(&file), Some(&first), check);
        assert!(reused.valid);
        assert_eq!(calls.get(), 1);
        let changed_time =
            fs::metadata(&file).unwrap().modified().unwrap() + std::time::Duration::from_secs(2);
        fs::write(&file, b"evil").unwrap();
        fs::OpenOptions::new()
            .write(true)
            .open(&file)
            .unwrap()
            .set_times(fs::FileTimes::new().set_modified(changed_time))
            .unwrap();
        let changed = CheckedArtifact::scan(std::slice::from_ref(&file), Some(&reused), check);
        assert!(!changed.valid);
        assert_eq!(calls.get(), 2);
    }

    #[test]
    fn verification_cache_retries_a_transient_failure_without_file_changes() {
        use std::cell::Cell;

        let directory = tempfile::tempdir().unwrap();
        let file = directory.path().join("model");
        fs::write(&file, b"valid").unwrap();
        let calls = Cell::new(0);
        let check = || {
            calls.set(calls.get() + 1);
            calls.get() > 1
        };
        let first = CheckedArtifact::scan(std::slice::from_ref(&file), None, check);
        assert!(!first.valid);
        let second = CheckedArtifact::scan(std::slice::from_ref(&file), Some(&first), check);
        assert!(second.valid);
        let third = CheckedArtifact::scan(std::slice::from_ref(&file), Some(&second), check);
        assert!(third.valid);
        assert_eq!(calls.get(), 2);
    }

    #[test]
    fn recording_a_verified_install_preserves_the_other_model_status() {
        let valid = CheckedArtifact {
            stamps: None,
            valid: true,
        };
        let missing = CheckedArtifact {
            stamps: None,
            valid: false,
        };
        let mut plan = InstallPlan {
            engine: missing.clone(),
            nano: missing,
            standard: valid,
            engine_bytes: 123,
            epoch: 0,
        };
        plan.record_install(true);
        assert_eq!(plan.bytes(true), 0);
        assert_eq!(plan.bytes(false), 0);

        plan.standard.valid = false;
        plan.record_install(true);
        assert_eq!(plan.model_bytes(false), STANDARD.bytes);
    }

    #[test]
    fn changed_install_requires_a_new_size_approval_before_creating_files() {
        if !available() {
            return;
        }
        let directory = tempfile::tempdir().unwrap();
        let cancelled = AtomicBool::new(false);
        let received = AtomicU64::new(0);
        let error =
            install_with_limit(directory.path(), true, &cancelled, &received, 0).unwrap_err();
        assert!(
            error
                .get_ref()
                .is_some_and(|cause| cause.is::<RecheckRequired>())
        );
        assert_eq!(received.load(Ordering::Relaxed), 0);
        assert_eq!(fs::read_dir(directory.path()).unwrap().count(), 0);
    }

    #[test]
    fn checked_setup_plan_counts_same_size_corrupt_artifacts_for_repair() {
        if !available() {
            return;
        }
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path();
        let engine = engine_dir(root);
        fs::create_dir_all(&engine).unwrap();
        for pin in file_pins().unwrap() {
            File::create(engine.join(pin.name))
                .unwrap()
                .set_len(pin.bytes)
                .unwrap();
        }
        File::create(root.join(NANO.file))
            .unwrap()
            .set_len(NANO.bytes)
            .unwrap();
        let plan = InstallPlan::inspect(root).unwrap();
        assert_eq!(plan.bytes(true), asset().unwrap().bytes + NANO.bytes);
        assert_eq!(plan.model_bytes(false), STANDARD.bytes);
    }

    #[test]
    fn engine_tree_rejects_unpinned_dynamic_libraries() {
        if let Ok(pins) = file_pins() {
            let directory = tempfile::tempdir().unwrap();
            for pin in pins {
                File::create(directory.path().join(pin.name))
                    .unwrap()
                    .set_len(pin.bytes)
                    .unwrap();
            }
            assert!(verify_engine_tree(directory.path(), pins).is_ok());
            fs::write(directory.path().join("unexpected.dylib"), b"not trusted").unwrap();
            assert_eq!(
                verify_engine_tree(directory.path(), pins)
                    .unwrap_err()
                    .kind(),
                io::ErrorKind::InvalidData
            );
        }
    }

    #[test]
    fn staged_engine_replaces_a_damaged_install_without_leaving_backup_files() {
        let directory = tempfile::tempdir().unwrap();
        let destination = directory.path().join("engine");
        let staged = directory.path().join("staged");
        let previous = directory.path().join("rollback");
        fs::create_dir(&destination).unwrap();
        fs::write(destination.join("broken.bin"), b"old install").unwrap();
        fs::create_dir(&staged).unwrap();
        fs::write(staged.join("contract.json"), b"pinned contract").unwrap();

        publish_directory(&staged, &destination, &previous).unwrap();

        assert_eq!(
            fs::read(previous.join("broken.bin")).unwrap(),
            b"old install"
        );
        assert!(!destination.join("broken.bin").exists());
        assert_eq!(
            fs::read(destination.join("contract.json")).unwrap(),
            b"pinned contract"
        );
    }

    #[test]
    fn staged_model_replaces_a_corrupt_file_and_cleans_rollback_copy() {
        let directory = tempfile::tempdir().unwrap();
        let destination = directory.path().join("weights.gguf");
        let previous = directory.path().join("previous-model");
        let mut stage = tempfile::NamedTempFile::new_in(directory.path()).unwrap();
        stage.write_all(b"verified model").unwrap();
        fs::write(&destination, b"corrupt").unwrap();

        publish_with_rollback(&destination, &previous, || {
            stage
                .persist_noclobber(&destination)
                .map(|_| ())
                .map_err(|error| error.error)
        })
        .unwrap();

        assert_eq!(fs::read(&previous).unwrap(), b"corrupt");
        assert_eq!(fs::read(destination).unwrap(), b"verified model");
    }

    #[test]
    fn file_verification_observes_cancellation() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("artifact");
        fs::write(&path, b"payload").unwrap();
        let cancelled = AtomicBool::new(true);
        let error = verify_file(
            &path,
            7,
            "239f59ed55e737c77147cf55ad0c1b030b6d7ee748a7426952f9b852d5a935e5",
            &cancelled,
        )
        .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::Interrupted);
    }

    #[cfg(unix)]
    #[test]
    fn engine_tree_rejects_symlinked_sidecars() {
        if let Ok(pins) = file_pins() {
            let directory = tempfile::tempdir().unwrap();
            for pin in pins {
                File::create(directory.path().join(pin.name))
                    .unwrap()
                    .set_len(pin.bytes)
                    .unwrap();
            }
            let sidecar = pins.iter().find(|pin| pin.name != "contract.json").unwrap();
            let original = directory.path().join(sidecar.name);
            let target = directory.path().join("temporary-sidecar");
            fs::rename(&original, &target).unwrap();
            std::os::unix::fs::symlink(&target, &original).unwrap();
            assert_eq!(
                verify_engine_tree(directory.path(), pins)
                    .unwrap_err()
                    .kind(),
                io::ErrorKind::InvalidData
            );
        }
    }

    #[test]
    #[ignore = "requires the pinned platform archive from the local qualification scratch folder"]
    fn pinned_archive_extracts_to_a_verified_native_tree() {
        let archive_path = std::env::var_os("SONAFOLIO_TEST_COHERE_ARCHIVE")
            .expect("set SONAFOLIO_TEST_COHERE_ARCHIVE");
        let asset = asset().unwrap();
        let mut file = File::open(archive_path).unwrap();
        verify_contents(
            &mut file,
            asset.bytes,
            asset.sha256,
            &AtomicBool::new(false),
        )
        .unwrap();
        use std::io::Seek;
        file.rewind().unwrap();
        let root = tempfile::tempdir().unwrap();
        let engine = engine_dir(root.path());
        fs::create_dir_all(&engine).unwrap();
        extract_archive(file, asset, &engine, &AtomicBool::new(false)).unwrap();
        verify_directory(&engine, asset, &AtomicBool::new(false)).unwrap();
        let library = engine.join(asset.library);
        let manifest = file_pins()
            .unwrap()
            .iter()
            .find(|pin| pin.name == "contract.json")
            .unwrap();
        verify_file(
            &engine.join(manifest.name),
            manifest.bytes,
            manifest.sha256,
            &AtomicBool::new(false),
        )
        .unwrap();
        assert!(library.is_file());

        let received = AtomicU64::new(asset.bytes);
        install_engine(root.path(), asset, 0, &AtomicBool::new(false), &received).unwrap();
        assert_eq!(received.load(Ordering::Relaxed), 0);
        let plan = InstallPlan::inspect(root.path()).unwrap();
        assert_eq!(plan.engine_bytes(), 0);
        assert_eq!(plan.bytes(false), STANDARD.bytes);
    }
}
