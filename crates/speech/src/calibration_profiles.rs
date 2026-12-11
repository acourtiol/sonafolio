use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
#[cfg(not(any(unix, windows)))]
use std::time::UNIX_EPOCH;
use std::{
    collections::BTreeMap,
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    path::{Path, PathBuf},
};

const STORE_VERSION: u32 = 1;
const MAX_PROFILES: usize = 256;
const MAX_STORE_BYTES: u64 = 1024 * 1024;
const MAX_RUNTIME_FILES: usize = 1024;
const MAX_DIRECTORY_ENTRIES: usize = 8192;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Profile {
    pub signature: String,
    /// Actual selected inference backend, normalized to lowercase (for example `vulkan`).
    pub backend: String,
    pub audio_seconds: f64,
    pub final_seconds: f64,
    pub load_seconds: Option<f64>,
    /// Elapsed time for a live sample of `min(audio_seconds, 8)` seconds, when measured.
    pub live_seconds: Option<f64>,
    /// Evidence from the annotated built-in English/French sample. Custom samples
    /// and fixed-language runs have no bilingual verdict.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub final_bilingual_coverage: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub live_bilingual_coverage: Option<bool>,
    pub peak_ram_bytes: u64,
    pub peak_gpu_bytes: Option<u64>,
    pub measured_at: u64,
}

impl Profile {
    pub fn bilingual_coverage(&self, live: bool) -> Option<bool> {
        if live {
            self.live_bilingual_coverage
        } else {
            self.final_bilingual_coverage
        }
    }
}

#[derive(Serialize, Deserialize)]
struct ProfileStore {
    version: u32,
    profiles: Vec<Profile>,
}

/// Build a freshness key from selected runtime/model assets without reading weight bytes.
/// This signature identifies calibration inputs; it is not an authenticity check.
pub fn signature(
    config: &crate::Configuration,
    language: Option<&str>,
    device: &str,
) -> io::Result<String> {
    let mut hash = Sha256::new();
    hash_field(&mut hash, b"sonafolio-calibration-signature-v1");
    hash_field(&mut hash, device.as_bytes());
    hash_field(
        &mut hash,
        config.language.as_deref().unwrap_or_default().as_bytes(),
    );
    hash_field(&mut hash, language.unwrap_or_default().as_bytes());

    match &config.runtime {
        crate::Runtime::FastFlowLmWhisper { .. } => {
            hash_field(&mut hash, b"fastflowlm-whisper-npu");
            hash_field(
                &mut hash,
                crate::managed_runtime::fastflowlm::VERSION.as_bytes(),
            );
            hash_field(
                &mut hash,
                crate::managed_runtime::fastflowlm::MODEL_REVISION.as_bytes(),
            );
            stamp_required(&mut hash, "fastflowlm-executable", &config.executable)?;
            stamp_required(
                &mut hash,
                "fastflowlm-weights",
                &config.model.join("model.q4nx"),
            )?;
            hash_field(
                &mut hash,
                crate::managed_runtime::fastflowlm::ASSET.sha256.as_bytes(),
            );
            hash_field(
                &mut hash,
                b"8fb97604bf5762ee26efa696cfc9eb70724110358c7b4ca628a7973bf8a16291",
            );
        }
        crate::Runtime::WhisperCpp { .. } | crate::Runtime::WhisperCppCoreMl => {
            let runtime_name = match &config.runtime {
                crate::Runtime::WhisperCppCoreMl => b"whisper-cpp-coreml".as_slice(),
                _ => b"whisper-cpp".as_slice(),
            };
            let cpu_only = matches!(
                config.runtime,
                crate::Runtime::WhisperCpp { cpu_only: true }
            );
            hash_field(&mut hash, runtime_name);
            hash_field(&mut hash, &[u8::from(cpu_only)]);
            if cpu_only {
                hash_field(
                    &mut hash,
                    &(crate::whisper_cpu_threads() as u64).to_le_bytes(),
                );
            }
            stamp_required(&mut hash, "whisper-executable", &config.executable)?;
            stamp_required(&mut hash, "whisper-model", &config.model)?;
            stamp_optional(
                &mut hash,
                "whisper-vad",
                &config.model.with_file_name(crate::download::VAD_FILE),
            )?;
            #[cfg(target_os = "macos")]
            stamp_coreml_encoder(&mut hash, &config.model)?;
            stamp_runtime_libraries(
                &mut hash,
                get_parent(&config.executable)?,
                "whisper-runtime-library",
            )?;
        }
        crate::Runtime::WhisperOpenVino { device } => {
            hash_field(&mut hash, b"openvino-whisper-genai");
            hash_field(&mut hash, device.argument().as_bytes());
            hash_field(
                &mut hash,
                Sha256::digest(include_bytes!("../../../build/OpenVinoModels.json")).as_slice(),
            );
            stamp_required(&mut hash, "openvino-python", &config.executable)?;
            let script = config
                .executable
                .parent()
                .ok_or_else(|| {
                    io::Error::new(
                        io::ErrorKind::InvalidInput,
                        "OpenVINO Python path has no parent.",
                    )
                })?
                .join("sonafolio_openvino.py");
            stamp_required(&mut hash, "openvino-script", &script)?;
            stamp_required(&mut hash, "whisper-model", &config.model)?;
            let directory = crate::openvino::model_directory(&config.model)?;
            if !crate::openvino::model_is_installed(&config.model) {
                return Err(io::Error::new(
                    io::ErrorKind::NotFound,
                    "The OpenVINO Whisper model is incomplete.",
                ));
            }
            hash_field(&mut hash, directory.to_string_lossy().as_bytes());
        }
        crate::Runtime::MlxWhisper => {
            hash_field(&mut hash, b"mlx-whisper");
            stamp_required(&mut hash, "mlx-python-executable", &config.executable)?;
            stamp_mlx_model(&mut hash, &config.model)?;
            let bin = get_parent(&config.executable)?;
            stamp_runtime_libraries(&mut hash, bin, "python-runtime-library")?;
            if let Some(prefix) = bin.parent() {
                stamp_python_packages(&mut hash, prefix)?;
            }
            hash_field(&mut hash, include_bytes!("mlx_whisper.py"));
            for name in ["VIRTUAL_ENV", "CONDA_PREFIX", "PYTHONHOME", "PYTHONPATH"] {
                hash_field(&mut hash, name.as_bytes());
                if let Some(value) = std::env::var_os(name) {
                    hash_os_string(&mut hash, &value);
                } else {
                    hash_field(&mut hash, b"<unset>");
                }
            }
        }
        crate::Runtime::Parakeet { directory } => {
            hash_field(&mut hash, b"parakeet-sherpa-cpu");
            stamp_required(&mut hash, "parakeet-helper", &config.executable)?;
            stamp_directory(&mut hash, "parakeet-runtime-directory", directory)?;
            for artifact in crate::catalog::parakeet_artifacts() {
                let filename = Path::new(&artifact.file)
                    .file_name()
                    .ok_or_else(|| invalid_data("Parakeet catalog entry has no filename."))?;
                stamp_required(
                    &mut hash,
                    "parakeet-model-file",
                    &config.model.join(filename),
                )?;
            }
            stamp_runtime_libraries(&mut hash, directory, "parakeet-runtime-library")?;
            if cfg!(target_os = "macos")
                && directory.ends_with("Contents/Resources/runtimes/speakers")
                && let Some(contents) = directory.ancestors().nth(3)
            {
                stamp_runtime_libraries(
                    &mut hash,
                    &contents.join("Frameworks"),
                    "parakeet-runtime-library",
                )?;
            }
        }
    }

    Ok(hex::encode(hash.finalize()))
}

/// A freshness key for local engine benchmarks with a caller-provided workload and device identity.
pub fn local_engine_signature(
    executable: &Path,
    model: &Path,
    identity: &str,
) -> io::Result<String> {
    let mut hash = Sha256::new();
    hash_field(&mut hash, b"sonafolio-local-engine-signature-v1");
    hash_field(&mut hash, identity.as_bytes());
    stamp_required(&mut hash, "engine", executable)?;
    stamp_required(&mut hash, "model", model)?;
    stamp_runtime_libraries(&mut hash, get_parent(executable)?, "engine-library")?;
    Ok(hex::encode(hash.finalize()))
}

/// Read valid profiles only. Missing, corrupt, unsupported, or oversized stores are treated
/// as empty so a bad calibration cache never prevents the app from starting.
pub fn load(path: &Path) -> Vec<Profile> {
    let Ok(metadata) = fs::metadata(path) else {
        return Vec::new();
    };
    if !metadata.is_file() || metadata.len() > MAX_STORE_BYTES {
        return Vec::new();
    }
    let Ok(file) = File::open(path) else {
        return Vec::new();
    };
    let mut bytes = Vec::with_capacity(metadata.len() as usize);
    if file
        .take(MAX_STORE_BYTES + 1)
        .read_to_end(&mut bytes)
        .is_err()
        || bytes.len() as u64 > MAX_STORE_BYTES
    {
        return Vec::new();
    }
    let Ok(value) = serde_json::from_slice::<serde_json::Value>(&bytes) else {
        return Vec::new();
    };
    if value.get("version").and_then(serde_json::Value::as_u64) != Some(u64::from(STORE_VERSION)) {
        return Vec::new();
    }
    let Some(entries) = value.get("profiles").and_then(serde_json::Value::as_array) else {
        return Vec::new();
    };

    let mut newest = BTreeMap::<String, Profile>::new();
    for entry in entries {
        let Ok(profile) = serde_json::from_value::<Profile>(entry.clone()) else {
            continue;
        };
        if !valid_profile(&profile) {
            continue;
        }
        insert_newest(&mut newest, profile);
    }
    bounded_profiles(newest)
}

/// Merge successful samples by signature and atomically replace the bounded store.
/// The lock is OS-backed and held across read/merge/publish, including other processes.
pub fn save(path: &Path, profiles: &[Profile]) -> io::Result<()> {
    for profile in profiles {
        if !valid_profile(profile) {
            return Err(invalid_data("Calibration profile has invalid values."));
        }
    }

    let parent = storage_parent(path)?;
    fs::create_dir_all(parent)?;
    let lock_path = lock_path(path);
    let lock = OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(lock_path)?;
    lock.lock()?;

    let mut newest = BTreeMap::<String, Profile>::new();
    for profile in load(path) {
        insert_newest(&mut newest, profile);
    }
    for profile in profiles {
        insert_newest(&mut newest, profile.clone());
    }
    let profiles = bounded_profiles(newest);
    let store = ProfileStore {
        version: STORE_VERSION,
        profiles,
    };

    let mut staged = tempfile::NamedTempFile::new_in(parent)?;
    serde_json::to_writer(&mut staged, &store).map_err(io::Error::other)?;
    staged.write_all(b"\n")?;
    staged.as_file().sync_all()?;
    staged.persist(path).map_err(|error| error.error)?;
    sync_directory(parent);
    Ok(())
}

fn valid_profile(profile: &Profile) -> bool {
    valid_signature(&profile.signature)
        && valid_backend(&profile.backend)
        && profile.audio_seconds.is_finite()
        && (5.0..=30.0).contains(&profile.audio_seconds)
        && profile.final_seconds.is_finite()
        && profile.final_seconds > 0.0
        && profile.final_seconds <= 600.0
        && valid_optional_seconds(profile.load_seconds)
        && profile
            .live_seconds
            .is_none_or(|seconds| seconds.is_finite() && seconds > 0.0 && seconds <= 600.0)
        && profile.peak_ram_bytes > 0
        && profile.measured_at > 0
}

fn valid_optional_seconds(value: Option<f64>) -> bool {
    value.is_none_or(|seconds| seconds.is_finite() && (0.0..=600.0).contains(&seconds))
}

fn valid_signature(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

fn valid_backend(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 32
        && value.bytes().all(|byte| {
            byte.is_ascii_lowercase() || byte.is_ascii_digit() || matches!(byte, b'-' | b'_')
        })
}

fn insert_newest(profiles: &mut BTreeMap<String, Profile>, mut profile: Profile) {
    if let Some(current) = profiles.get(&profile.signature) {
        if profile.measured_at < current.measured_at {
            return;
        }
        if profile.backend == current.backend {
            // Timing a custom sample cannot erase the annotated pilot verdict.
            profile.final_bilingual_coverage = profile
                .final_bilingual_coverage
                .or(current.final_bilingual_coverage);
            profile.live_bilingual_coverage = profile
                .live_bilingual_coverage
                .or(current.live_bilingual_coverage);
        }
    }
    profiles.insert(profile.signature.clone(), profile);
}

fn bounded_profiles(profiles: BTreeMap<String, Profile>) -> Vec<Profile> {
    let mut profiles: Vec<_> = profiles.into_values().collect();
    profiles.sort_by(|left, right| {
        right
            .measured_at
            .cmp(&left.measured_at)
            .then_with(|| left.signature.cmp(&right.signature))
    });
    profiles.truncate(MAX_PROFILES);
    profiles
}

fn hash_field(hash: &mut Sha256, field: &[u8]) {
    hash.update((field.len() as u64).to_le_bytes());
    hash.update(field);
}

fn hash_os_string(hash: &mut Sha256, value: &std::ffi::OsStr) {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        hash_field(hash, value.as_bytes());
    }
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        let bytes: Vec<_> = value.encode_wide().flat_map(u16::to_le_bytes).collect();
        hash_field(hash, &bytes);
    }
    #[cfg(not(any(unix, windows)))]
    hash_field(hash, value.to_string_lossy().as_bytes());
}

fn stamp_required(hash: &mut Sha256, label: &str, path: &Path) -> io::Result<()> {
    stamp_path(hash, label, path, true)
}

fn stamp_optional(hash: &mut Sha256, label: &str, path: &Path) -> io::Result<()> {
    stamp_path(hash, label, path, false)
}

fn stamp_directory(hash: &mut Sha256, label: &str, path: &Path) -> io::Result<()> {
    stamp_one(hash, label, path, true, true)
}

fn stamp_path(hash: &mut Sha256, label: &str, path: &Path, required: bool) -> io::Result<()> {
    stamp_one(hash, label, path, required, false)
}

fn stamp_one(
    hash: &mut Sha256,
    label: &str,
    path: &Path,
    required: bool,
    directory: bool,
) -> io::Result<()> {
    if !path.is_absolute() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!(
                "Calibration asset path must be absolute: {}",
                path.display()
            ),
        ));
    }
    hash_field(hash, label.as_bytes());
    hash_os_string(hash, path.as_os_str());
    let metadata = match fs::metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if !required && error.kind() == io::ErrorKind::NotFound => {
            hash_field(hash, b"<missing>");
            return Ok(());
        }
        Err(error) => return Err(error),
    };
    if (directory && !metadata.is_dir()) || (!directory && !metadata.is_file()) {
        if !required {
            hash_field(hash, b"<not-a-file>");
            return Ok(());
        }
        return Err(invalid_data("Calibration asset has the wrong file type."));
    }
    let canonical = path.canonicalize()?;
    hash_field(hash, b"<present>");
    hash_os_string(hash, canonical.as_os_str());
    hash_metadata(hash, &metadata);
    Ok(())
}

fn hash_metadata(hash: &mut Sha256, metadata: &fs::Metadata) {
    hash_field(hash, &metadata.len().to_le_bytes());

    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        for value in [
            metadata.dev(),
            metadata.ino(),
            metadata.mode().into(),
            metadata.mtime() as u64,
            metadata.mtime_nsec() as u64,
            metadata.ctime() as u64,
            metadata.ctime_nsec() as u64,
        ] {
            hash_field(hash, &value.to_le_bytes());
        }
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        hash_field(hash, &metadata.file_attributes().to_le_bytes());
        hash_field(hash, &metadata.creation_time().to_le_bytes());
        hash_field(hash, &metadata.last_write_time().to_le_bytes());
    }
    #[cfg(not(any(unix, windows)))]
    if let Ok(modified) = metadata.modified()
        && let Ok(duration) = modified.duration_since(UNIX_EPOCH)
    {
        hash_field(hash, &duration.as_secs().to_le_bytes());
        hash_field(hash, &duration.subsec_nanos().to_le_bytes());
    }
}

fn get_parent(path: &Path) -> io::Result<&Path> {
    path.parent()
        .ok_or_else(|| invalid_data("Runtime executable has no parent directory."))
}

fn stamp_runtime_libraries(hash: &mut Sha256, directory: &Path, label: &str) -> io::Result<()> {
    let mut libraries = Vec::new();
    let mut visited = 0;
    collect_libraries(directory, 0, &mut libraries, &mut visited)?;
    libraries.sort();
    libraries.dedup();
    for library in libraries {
        stamp_required(hash, label, &library)?;
    }
    Ok(())
}

fn collect_libraries(
    directory: &Path,
    depth: usize,
    output: &mut Vec<PathBuf>,
    visited: &mut usize,
) -> io::Result<()> {
    if depth > 2 {
        return Ok(());
    }
    for entry in fs::read_dir(directory)? {
        *visited += 1;
        if *visited > MAX_DIRECTORY_ENTRIES {
            return Err(invalid_data(
                "Runtime folder has too many entries to stamp.",
            ));
        }
        let entry = entry?;
        let path = entry.path();
        let file_type = entry.file_type()?;
        if file_type.is_dir() {
            if depth < 2 && matches!(entry.file_name().to_str(), Some("lib" | "lib64" | "bin")) {
                collect_libraries(&path, depth + 1, output, visited)?;
            }
        } else if (file_type.is_file() || file_type.is_symlink()) && is_shared_library(&path) {
            output.push(path);
            if output.len() > MAX_RUNTIME_FILES {
                return Err(invalid_data(
                    "Runtime folder has too many shared libraries.",
                ));
            }
        }
    }
    Ok(())
}

fn stamp_python_packages(hash: &mut Sha256, prefix: &Path) -> io::Result<()> {
    stamp_optional(hash, "python-environment", &prefix.join("pyvenv.cfg"))?;
    let lib = prefix.join("lib");
    let mut packages = Vec::new();
    for version in fs::read_dir(lib).into_iter().flatten().take(256).flatten() {
        if !version
            .file_name()
            .to_string_lossy()
            .starts_with("python3.")
        {
            continue;
        }
        let site = version.path().join("site-packages");
        for item in fs::read_dir(site)
            .into_iter()
            .flatten()
            .take(MAX_DIRECTORY_ENTRIES)
            .flatten()
        {
            let filename = item.file_name();
            let name = filename.to_string_lossy();
            if name.ends_with(".dist-info")
                && ["mlx-", "mlx_whisper-", "numpy-"]
                    .iter()
                    .any(|prefix| name.starts_with(prefix))
            {
                packages.push(item.path().join("METADATA"));
            }
        }
    }
    packages.sort();
    for package in packages {
        stamp_optional(hash, "python-package", &package)?;
    }
    Ok(())
}

fn is_shared_library(path: &Path) -> bool {
    let name = path
        .file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .to_ascii_lowercase();
    name.ends_with(".dll") || name.ends_with(".dylib") || name.contains(".so")
}

#[cfg(target_os = "macos")]
fn stamp_coreml_encoder(hash: &mut Sha256, model: &Path) -> io::Result<()> {
    let stem = model.file_stem().unwrap_or_default();
    let base = stem
        .to_str()
        .and_then(|stem| {
            let (base, suffix) = stem.rsplit_once('-')?;
            matches!(suffix.as_bytes(), [b'q', _, b'_', _]).then_some(std::ffi::OsStr::new(base))
        })
        .unwrap_or(stem);
    let mut name = base.to_owned();
    name.push("-encoder.mlmodelc");
    let encoder = model.with_file_name(name);
    stamp_one(hash, "coreml-encoder", &encoder, false, true)?;
    for component in [
        "coremldata.bin",
        "model.mil",
        "model.espresso.weights",
        "weights/weight.bin",
    ] {
        stamp_optional(hash, "coreml-encoder-component", &encoder.join(component))?;
    }
    Ok(())
}

fn stamp_mlx_model(hash: &mut Sha256, directory: &Path) -> io::Result<()> {
    stamp_directory(hash, "mlx-model-directory", directory)?;
    let mut files = Vec::new();
    let mut visited = 0;
    let mut has_config = false;
    let mut has_weights = false;
    for entry in fs::read_dir(directory)? {
        visited += 1;
        if visited > MAX_DIRECTORY_ENTRIES {
            return Err(invalid_data(
                "MLX model folder has too many entries to stamp.",
            ));
        }
        let entry = entry?;
        let path = entry.path();
        let file_type = entry.file_type()?;
        if (file_type.is_file() || file_type.is_symlink()) && is_mlx_model_asset(&path) {
            let name = path
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .to_ascii_lowercase();
            has_config |= name == "config.json";
            has_weights |= is_mlx_weight(&path);
            files.push(path);
        }
    }
    files.sort();
    if !has_config || !has_weights || files.len() > MAX_RUNTIME_FILES {
        return Err(invalid_data(
            "MLX model folder needs config.json and supported weights, with a bounded asset list.",
        ));
    }
    for path in files {
        stamp_required(hash, "mlx-model-asset", &path)?;
    }
    Ok(())
}

fn is_mlx_model_asset(path: &Path) -> bool {
    let name = path
        .file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .to_ascii_lowercase();
    let extension = path
        .extension()
        .unwrap_or_default()
        .to_string_lossy()
        .to_ascii_lowercase();
    matches!(
        name.as_str(),
        "config.json"
            | "generation_config.json"
            | "tokenizer.json"
            | "tokenizer_config.json"
            | "special_tokens_map.json"
            | "added_tokens.json"
            | "vocab.json"
            | "merges.txt"
            | "model.safetensors"
            | "weights.safetensors"
            | "weights.npz"
    ) || matches!(extension.as_str(), "safetensors" | "npz")
}

fn is_mlx_weight(path: &Path) -> bool {
    let name = path
        .file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .to_ascii_lowercase();
    matches!(
        name.as_str(),
        "model.safetensors" | "weights.safetensors" | "weights.npz"
    ) || matches!(
        path.extension()
            .unwrap_or_default()
            .to_string_lossy()
            .to_ascii_lowercase()
            .as_str(),
        "safetensors" | "npz"
    )
}

fn storage_parent(path: &Path) -> io::Result<&Path> {
    path.parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .or(Some(Path::new(".")))
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "Store path has no parent."))
}

fn lock_path(path: &Path) -> PathBuf {
    let mut name = path.as_os_str().to_os_string();
    name.push(".lock");
    PathBuf::from(name)
}

fn sync_directory(path: &Path) {
    #[cfg(unix)]
    if let Ok(directory) = File::open(path) {
        let _ = directory.sync_all();
    }
    #[cfg(not(unix))]
    let _ = path;
}

fn invalid_data(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        sync::{Arc, Barrier},
        thread,
    };

    fn profile(signature: &str, measured_at: u64) -> Profile {
        Profile {
            signature: signature.to_owned(),
            backend: "cpu".into(),
            audio_seconds: 10.0,
            final_seconds: 3.25,
            load_seconds: Some(0.75),
            live_seconds: None,
            final_bilingual_coverage: None,
            live_bilingual_coverage: None,
            peak_ram_bytes: 1234,
            peak_gpu_bytes: None,
            measured_at,
        }
    }

    fn signature_id(byte: char) -> String {
        std::iter::repeat_n(byte, 64).collect()
    }

    #[test]
    fn save_merges_newest_profile_by_signature_and_replaces_atomically() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("calibration.json");
        let sig = signature_id('a');
        save(&path, &[profile(&sig, 10)]).unwrap();
        save(&path, &[profile(&sig, 9), profile(&sig, 20)]).unwrap();
        let loaded = load(&path);
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded[0].measured_at, 20);
        assert_eq!(loaded[0].final_seconds, 3.25);
        assert!(serde_json::from_slice::<ProfileStore>(&fs::read(path).unwrap()).is_ok());
    }

    #[test]
    fn unlabelled_measurements_keep_the_pilot_verdict_for_the_same_backend() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("calibration.json");
        let sig = signature_id('d');
        let mut rejected = profile(&sig, 10);
        rejected.final_bilingual_coverage = Some(false);
        save(&path, &[rejected]).unwrap();
        save(&path, &[profile(&sig, 20)]).unwrap();
        assert_eq!(load(&path)[0].bilingual_coverage(false), Some(false));
        let mut new_backend = profile(&sig, 30);
        new_backend.backend = "vulkan".into();
        save(&path, &[new_backend]).unwrap();
        assert_eq!(load(&path)[0].bilingual_coverage(false), None);
    }

    #[test]
    fn load_ignores_invalid_records_and_unsupported_or_corrupt_stores() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("calibration.json");
        let valid = serde_json::to_value(profile(&signature_id('b'), 100)).unwrap();
        let mut invalid = serde_json::to_value(profile(&signature_id('c'), 101)).unwrap();
        invalid["audio_seconds"] = serde_json::json!(f64::INFINITY);
        fs::write(
            &path,
            serde_json::json!({"version": STORE_VERSION, "profiles": [valid, invalid]}).to_string(),
        )
        .unwrap();
        assert_eq!(load(&path).len(), 1);
        fs::write(&path, br#"{"version":99,"profiles":[]}"#).unwrap();
        assert!(load(&path).is_empty());
        fs::write(&path, b"not json").unwrap();
        assert!(load(&path).is_empty());
    }

    #[test]
    fn save_rejects_nonfinite_or_out_of_range_measurements() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("calibration.json");
        let mut invalid = profile(&signature_id('d'), 1);
        invalid.audio_seconds = f64::NAN;
        assert_eq!(
            save(&path, &[invalid]).unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );
        let mut invalid = profile(&signature_id('e'), 1);
        invalid.audio_seconds = 30.1;
        assert!(save(&path, &[invalid]).is_err());
        let mut invalid = profile(&signature_id('e'), 1);
        invalid.peak_ram_bytes = 0;
        assert!(save(&path, &[invalid]).is_err());
        let mut invalid = profile(&signature_id('e'), 1);
        invalid.live_seconds = Some(0.0);
        assert!(save(&path, &[invalid]).is_err());
        assert!(!path.exists());
    }

    #[test]
    fn concurrent_saves_merge_under_the_cross_process_file_lock() {
        let directory = tempfile::tempdir().unwrap();
        let path = Arc::new(directory.path().join("calibration.json"));
        let gate = Arc::new(Barrier::new(8));
        let workers: Vec<_> = (0..8)
            .map(|index| {
                let path = Arc::clone(&path);
                let gate = Arc::clone(&gate);
                thread::spawn(move || {
                    gate.wait();
                    let signature = format!("{:064x}", index + 1);
                    save(&path, &[profile(&signature, 100 + index as u64)]).unwrap();
                })
            })
            .collect();
        for worker in workers {
            worker.join().unwrap();
        }
        assert_eq!(load(&path).len(), 8);
    }

    #[test]
    fn signature_tracks_paths_file_stamps_language_and_device() {
        let directory = tempfile::tempdir().unwrap();
        let executable = directory.path().join("whisper-cli");
        let model = directory.path().join("ggml-model.bin");
        fs::write(&executable, b"runtime").unwrap();
        fs::write(&model, b"weights").unwrap();
        let config = crate::Configuration {
            executable: executable.clone(),
            model: model.clone(),
            language: None,
            prompt: None,
            runtime: crate::Runtime::WhisperCpp { cpu_only: true },
            fallbacks: Vec::new(),
            timeout: std::time::Duration::from_secs(30),
        };
        let first = signature(&config, Some("fr"), "device-a").unwrap();
        assert_ne!(first, signature(&config, Some("en"), "device-a").unwrap());
        assert_ne!(first, signature(&config, Some("fr"), "device-b").unwrap());
        fs::write(&model, b"changed weights").unwrap();
        assert_ne!(first, signature(&config, Some("fr"), "device-a").unwrap());
    }

    #[test]
    fn parakeet_signature_tracks_model_files_and_bundled_runtime_libraries() {
        let directory = tempfile::tempdir().unwrap();
        let executable = directory
            .path()
            .join("runtimes/parakeet/sonafolio-parakeet");
        let runtime = executable.parent().unwrap().to_path_buf();
        let model = directory.path().join("models/parakeet");
        fs::create_dir_all(runtime.join("lib")).unwrap();
        fs::create_dir_all(&model).unwrap();
        fs::write(&executable, b"helper").unwrap();
        let runtime_library = runtime.join("lib/libonnxruntime.so");
        fs::write(&runtime_library, b"native runtime").unwrap();
        for artifact in crate::catalog::parakeet_artifacts() {
            let filename = Path::new(&artifact.file).file_name().unwrap();
            fs::write(model.join(filename), b"model component").unwrap();
        }
        let config = crate::Configuration {
            executable,
            model: model.clone(),
            language: None,
            prompt: None,
            runtime: crate::Runtime::Parakeet { directory: runtime },
            fallbacks: Vec::new(),
            timeout: std::time::Duration::from_secs(30),
        };
        let baseline = signature(&config, None, "cpu").unwrap();
        fs::write(model.join("encoder.int8.onnx"), b"changed model component").unwrap();
        assert_ne!(baseline, signature(&config, None, "cpu").unwrap());
        fs::write(runtime_library, b"changed native runtime").unwrap();
        assert_ne!(baseline, signature(&config, None, "cpu").unwrap());
    }

    #[test]
    fn mlx_signature_requires_and_tracks_config_and_weights() {
        let directory = tempfile::tempdir().unwrap();
        let python = directory.path().join("bin/python");
        let model = directory.path().join("mlx-model");
        fs::create_dir_all(python.parent().unwrap()).unwrap();
        fs::create_dir_all(&model).unwrap();
        fs::write(&python, b"python executable").unwrap();
        fs::write(model.join("config.json"), b"{}\n").unwrap();
        fs::write(model.join("model.safetensors"), b"weights").unwrap();
        let config = crate::Configuration {
            executable: python,
            model: model.clone(),
            language: None,
            prompt: None,
            runtime: crate::Runtime::MlxWhisper,
            fallbacks: Vec::new(),
            timeout: std::time::Duration::from_secs(30),
        };
        let baseline = signature(&config, Some("en"), "mlx").unwrap();
        fs::write(model.join("config.json"), b"{\"changed\":true}\n").unwrap();
        assert_ne!(baseline, signature(&config, Some("en"), "mlx").unwrap());
        fs::remove_file(model.join("config.json")).unwrap();
        assert!(signature(&config, Some("en"), "mlx").is_err());
    }
}
