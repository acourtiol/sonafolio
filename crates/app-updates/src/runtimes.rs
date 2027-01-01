//! Transactional, per-component runtime installation from pinned upstream assets.
//!
//! Runtime archives are selected from fixed GitHub owners/repositories and constrained asset patterns.
//! No catalog URL, owner, repository, redirect target, or archive digest is supplied by the UI.

use super::{check_cancelled, http_client, new_runtime};
use reqwest::StatusCode;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, HashSet},
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    path::{Component, Path, PathBuf},
    sync::atomic::AtomicBool,
    thread,
    time::{Duration, Instant},
};
use tempfile::Builder as TempBuilder;
use url::Url;

pub mod catalog;
mod unsloth;

const API_MAX: usize = 12 * 1024 * 1024;
const ASSET_MAX: u64 = 2 * 1024 * 1024 * 1024;
const EXTRACT_MAX: u64 = 4 * 1024 * 1024 * 1024;
const MAX_ENTRIES: usize = 20_000;
const LOCK_WAIT: Duration = Duration::from_secs(30);
const PACK_REPO: &str = "sonafolio-runtimes";
const RELEASE_API: &str = "https://api.github.com/repos";

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RuntimePlatform {
    WindowsX86_64,
    WindowsAarch64,
    MacosAarch64,
    LinuxX86_64,
    LinuxAarch64,
}

impl RuntimePlatform {
    pub fn current() -> Option<Self> {
        #[cfg(all(target_os = "windows", target_arch = "x86_64"))]
        {
            return Some(Self::WindowsX86_64);
        }
        #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
        {
            return Some(Self::MacosAarch64);
        }
        #[cfg(all(target_os = "windows", target_arch = "aarch64"))]
        {
            return Some(Self::WindowsAarch64);
        }
        #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
        {
            return Some(Self::LinuxX86_64);
        }
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        {
            return Some(Self::LinuxAarch64);
        }
        #[allow(unreachable_code)]
        None
    }
}

/// Components for which this build has a fixed GitHub provider recipe. Other component IDs
/// may use `stage_recipe` with a caller-owned official publisher recipe.
pub fn github_supported_components(platform: RuntimePlatform) -> Vec<&'static str> {
    [
        "assistant-cpu",
        "assistant-vulkan",
        "assistant-hexagon",
        "speech-hexagon",
        "assistant-opencl",
        "speech-opencl",
        "assistant-cuda",
        "assistant-rocm",
        "assistant-rocm-gfx1103",
        "assistant-rocm-gfx1150",
        "assistant-rocm-gfx1151",
        "assistant-rocm-gfx1200",
        "assistant-rocm-gfx1201",
        "speech-cpu",
        "speech-metal",
        "speech-coreml",
        "speech-vulkan",
        "speech-rocm-gfx1103",
        "speech-rocm-gfx1150",
        "speech-rocm-gfx1151",
        "speech-rocm-gfx1200",
        "speech-rocm-gfx1201",
        "speech-cuda",
        "assistant-metal",
        "speech-fastflowlm",
        "media-ffmpeg",
    ]
    .into_iter()
    .filter(|id| asset_spec(id, platform).is_some())
    .collect()
}

/// Turn the publisher's supported release tag into the comparable revision used by discovery.
/// This lets packaged llama.cpp builds provide their exact minimum supported b build.
pub fn github_revision_for_version(
    id: &str,
    platform: RuntimePlatform,
    version: &str,
) -> Option<u64> {
    asset_spec(id, platform)?.revision_for(version)
}

/// Minimum revision of the LGPL FFmpeg package already shipped by Windows builds.
pub fn github_packaged_baseline(id: &str, platform: RuntimePlatform) -> Option<u64> {
    match (id, platform) {
        ("media-ffmpeg", RuntimePlatform::WindowsX86_64) => Some(895_798_005),
        _ => None,
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum InstallProgress {
    #[default]
    Preparing,
    Downloading {
        received: u64,
        total: u64,
    },
    Verifying,
    Extracting,
    Testing,
    Activating,
}

#[derive(Clone, Debug)]
pub struct RuntimeUpdate {
    speaker_sdk_version: Option<String>,
    id: String,
    revision: u64,
    version: String,
    bytes: u64,
    platform: RuntimePlatform,
    owner: &'static str,
    repo: &'static str,
    assets: Vec<ArchivePin>,
    entry: PathBuf,
}
impl RuntimeUpdate {
    pub(crate) fn asset_digests(&self) -> BTreeMap<String, String> {
        self.assets
            .iter()
            .map(|pin| (pin.url.to_string(), hex::encode(pin.sha256)))
            .collect()
    }

    pub(crate) fn prepare_with_progress(
        &self,
        staging: &Path,
        cancelled: &AtomicBool,
        progress: &impl Fn(InstallProgress),
    ) -> io::Result<()> {
        validate_update(self)?;
        let mut completed = 0;
        for (index, pin) in self.assets.iter().enumerate() {
            check_cancelled(cancelled)?;
            let archive_path = staging.join(&pin.name);
            download_asset_with_progress(
                pin,
                &archive_path,
                cancelled,
                &|received| {
                    progress(InstallProgress::Downloading {
                        received: completed + received,
                        total: self.bytes,
                    });
                },
                &|| progress(InstallProgress::Verifying),
            )?;
            completed += pin.size;
            progress(InstallProgress::Extracting);
            if index == 1
                && (self.id == "speech-vulkan"
                    || self.id.starts_with("speech-rocm-")
                    || (self.id == "speech-cuda" && self.platform == RuntimePlatform::LinuxX86_64))
            {
                unsloth::extract_ggml(
                    &archive_path,
                    staging,
                    &pin.name,
                    self.platform,
                    &self.id,
                    cancelled,
                )?;
            } else {
                extract_archive(&archive_path, staging, &pin.name, cancelled)?;
            }
            fs::remove_file(archive_path)?;
        }
        #[cfg(target_os = "macos")]
        if self.platform == RuntimePlatform::MacosAarch64 && self.repo == PACK_REPO {
            verify_macos_code(&staging.join(&self.entry))?;
            if self.id == "speakers-pack" {
                for library in ["libsherpa-onnx-c-api.dylib", "libonnxruntime.dylib"] {
                    verify_macos_code(&staging.join("lib").join(library))?;
                }
            }
        }
        Ok(())
    }

    pub(crate) fn speaker_sdk_version(&self) -> Option<&str> {
        self.speaker_sdk_version.as_deref()
    }

    pub fn id(&self) -> &str {
        &self.id
    }
    pub fn revision(&self) -> u64 {
        self.revision
    }
    pub fn version(&self) -> &str {
        &self.version
    }
    pub fn bytes(&self) -> u64 {
        self.bytes
    }
    pub fn platform(&self) -> RuntimePlatform {
        self.platform
    }
}

#[derive(Clone, Debug)]
struct ArchivePin {
    name: String,
    id: u64,
    url: Url,
    sha256: [u8; 32],
    size: u64,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct GithubRuntimeProvider;

impl GithubRuntimeProvider {
    /// Check official GitHub release metadata for a supported component. Only explicitly
    /// supported release channels and exact platform asset names with GitHub SHA-256 digests qualify.
    pub fn discover(
        &self,
        platform: RuntimePlatform,
        id: &str,
        current_revision: Option<u64>,
        cancelled: &AtomicBool,
    ) -> io::Result<Option<RuntimeUpdate>> {
        if catalog::enabled() && asset_spec(id, platform).is_some() {
            let Some(record) = catalog::optional_record(platform, id, cancelled)? else {
                if matches!(id, "assistant-hexagon" | "speech-hexagon") {
                    return Ok(None);
                }
                return Err(invalid(
                    "Component unavailable in the signed runtime catalog",
                ));
            };
            if current_revision.is_some_and(|r| r >= record.revision) {
                return Ok(None);
            }
            return record.offer(platform, id).map(Some);
        }
        if matches!(id, "assistant-hexagon" | "speech-hexagon") {
            return Ok(None);
        }
        self.discover_upstream(platform, id, current_revision, cancelled)
    }

    fn discover_upstream(
        &self,
        platform: RuntimePlatform,
        id: &str,
        current_revision: Option<u64>,
        cancelled: &AtomicBool,
    ) -> io::Result<Option<RuntimeUpdate>> {
        check_cancelled(cancelled)?;
        let Some(spec) = asset_spec(id, platform) else {
            return Ok(None);
        };
        if let AssetPattern::WhisperUnsloth(backend) = spec.assets {
            return unsloth::discover(id, platform, &spec, backend, current_revision, cancelled);
        }
        if let AssetPattern::LlamaUnslothRocm(architecture, _) = spec.assets {
            return unsloth::discover_llama(
                id,
                platform,
                &spec,
                architecture,
                current_revision,
                cancelled,
            );
        }
        let api = format!(
            "{RELEASE_API}/{}/{}/releases?per_page={}",
            spec.owner,
            spec.repo,
            if spec.repo == PACK_REPO { 100 } else { 30 }
        );
        let mut releases: Vec<Release> = get_json(&api, API_MAX, cancelled)?;
        // The publisher no longer includes Linux ROCm in every nightly. Keep
        // the pinned build discoverable even after it leaves the releases page.
        if matches!(spec.assets, AssetPattern::LlamaLinuxGpu("rocm-10.0"))
            && !releases.iter().any(|r| {
                let names = spec.assets_for(&r.tag_name);
                !r.draft
                    && r.assets
                        .iter()
                        .any(|a| names.contains(&a.name) && a.digest.is_some())
            })
        {
            let pinned: Release = get_json(
                &format!("{RELEASE_API}/ggml-org/llama.cpp/releases/tags/b13468"),
                API_MAX,
                cancelled,
            )?;
            if pinned.tag_name == "b13468" {
                releases.push(pinned);
            }
        }
        releases.sort_by_key(|r| std::cmp::Reverse(r.id));
        for release in releases {
            check_cancelled(cancelled)?;
            let nightly_build = (spec.repo == "llama.cpp"
                && Spec::llama_revision(&release.tag_name).is_some())
                || (matches!(
                    spec.assets,
                    AssetPattern::WhisperArchive(_) | AssetPattern::WhisperCuda
                ) && Spec::whisper_revision(&release.tag_name).is_some());
            if release.draft || (release.prerelease && !nightly_build) {
                continue;
            }
            let mut selected = Vec::new();
            let expected_assets = if matches!(
                spec.assets,
                AssetPattern::FfmpegN91(_) | AssetPattern::FfmpegLinux(_)
            ) {
                release
                    .assets
                    .iter()
                    .find(|asset| spec.matches_asset(&asset.name))
                    .map(|a| vec![a.name.clone()])
                    .unwrap_or_default()
            } else {
                spec.assets_for(&release.tag_name)
            };
            if expected_assets.is_empty() {
                continue;
            }
            for expected in &expected_assets {
                let Some(asset) = release.assets.iter().find(|a| a.name == *expected) else {
                    selected.clear();
                    break;
                };
                if asset.size == 0 || asset.size > ASSET_MAX {
                    selected.clear();
                    break;
                }
                let Some((scheme, digest)) = asset.digest.as_deref().and_then(parse_digest) else {
                    selected.clear();
                    break;
                };
                if scheme != "sha256" {
                    selected.clear();
                    break;
                }
                let url = Url::parse(&asset.browser_download_url)
                    .map_err(|_| invalid("GitHub returned an invalid runtime download URL."))?;
                let expected_path = format!(
                    "/{}/{}/releases/download/{}/{}",
                    spec.owner, spec.repo, release.tag_name, expected
                );
                if url.scheme() != "https"
                    || url.host_str() != Some("github.com")
                    || !url.username().is_empty()
                    || url.password().is_some()
                    || url.port().is_some()
                    || url.path() != expected_path
                    || url.query().is_some()
                    || url.fragment().is_some()
                {
                    selected.clear();
                    break;
                }
                selected.push(ArchivePin {
                    name: asset.name.clone(),
                    id: asset.id,
                    url,
                    sha256: digest,
                    size: asset.size,
                });
            }
            if selected.len() != expected_assets.len() {
                continue;
            }
            let bytes = selected.iter().map(|a| a.size).sum();
            let version = spec
                .version_for(&release.tag_name, &selected)
                .ok_or_else(|| invalid("The upstream runtime version is unsupported."))?;
            let revision = spec
                .revision_for(&version)
                .or_else(|| selected.first().map(|a| a.id))
                .ok_or_else(|| invalid("The upstream runtime revision is missing."))?;
            if current_revision.is_some_and(|r| revision <= r) {
                continue;
            }
            let entry = spec
                .entry_for(&version)
                .ok_or_else(|| invalid("The upstream runtime entrypoint is unsupported."))?;
            return Ok(Some(RuntimeUpdate {
                speaker_sdk_version: if id == "speakers-pack" {
                    release
                        .body
                        .as_deref()
                        .and_then(speaker_sdk_version)
                        .map(str::to_owned)
                } else {
                    None
                },
                id: id.into(),
                revision,
                version,
                bytes,
                platform,
                owner: spec.owner,
                repo: spec.repo,
                assets: selected,
                entry,
            }));
        }
        Ok(None)
    }

    /// Download, hash, unpack, health-check, then atomically activate a discovered revision.
    pub fn install<F>(
        &self,
        root: &Path,
        update: &RuntimeUpdate,
        cancelled: &AtomicBool,
        health: F,
    ) -> io::Result<PathBuf>
    where
        F: FnMut(&Path) -> io::Result<()>,
    {
        self.install_with_progress(root, update, cancelled, &|_| {}, health)
    }

    pub fn install_with_progress<F>(
        &self,
        root: &Path,
        update: &RuntimeUpdate,
        cancelled: &AtomicBool,
        progress: &impl Fn(InstallProgress),
        mut health: F,
    ) -> io::Result<PathBuf>
    where
        F: FnMut(&Path) -> io::Result<()>,
    {
        validate_update(update)?;
        let id = validate_id(&update.id)?;
        let component = root.join(id);
        fs::create_dir_all(&component)?;
        let _lock = ComponentLock::acquire(&component, cancelled)?;
        if let Some((revision, _)) = active_version(root, id)?
            && update.revision <= revision
        {
            return Err(invalid(
                "This runtime revision is no longer newer than the active version.",
            ));
        }
        let assets: BTreeMap<_, _> = update
            .assets
            .iter()
            .map(|pin| (pin.name.clone(), hex::encode(pin.sha256)))
            .collect();
        if let Some(existing) = find_matching_version(
            &component,
            update.revision,
            &update.version,
            &update.entry,
            &assets,
            cancelled,
        )? {
            let executable = existing.path.join(&update.entry);
            progress(InstallProgress::Testing);
            if health(&executable).is_ok() {
                check_cancelled(cancelled)?;
                write_active(
                    &component,
                    &ActiveRecord {
                        revision: update.revision,
                        version: update.version.clone(),
                        directory: existing.name,
                        entry: update.entry.clone(),
                    },
                )?;
                return Ok(executable);
            }
            check_cancelled(cancelled)?;
        }
        let staging = TempBuilder::new()
            .prefix(".stage-")
            .tempdir_in(&component)?;
        update.prepare_with_progress(staging.path(), cancelled, progress)?;
        check_cancelled(cancelled)?;
        let executable = staging.path().join(&update.entry);
        ensure_regular_file(&executable)?;
        progress(InstallProgress::Testing);
        health(&executable)?;
        check_cancelled(cancelled)?;
        progress(InstallProgress::Activating);
        write_version_metadata(
            staging.path(),
            &VersionMetadata {
                revision: update.revision,
                version: update.version.clone(),
                entry: update.entry.clone(),
                assets,
                payload: Some(payload_digests(staging.path(), cancelled)?),
            },
        )?;
        let versions = component.join("versions");
        fs::create_dir_all(&versions)?;
        let safe_version = safe_segment(&update.version);
        let dirname = format!(
            "{}-{safe_version}-{}",
            update.revision,
            staging_suffix(staging.path())
        );
        let final_dir = versions.join(&dirname);
        install_and_probe(staging.path(), &final_dir, &update.entry, cancelled, health)?;
        write_active(
            &component,
            &ActiveRecord {
                revision: update.revision,
                version: update.version.clone(),
                directory: dirname,
                entry: update.entry.clone(),
            },
        )?;
        Ok(final_dir.join(&update.entry))
    }
}

/// Download and validate a caller-owned multi-source recipe, then activate it transactionally.
/// `prepare` must verify every downloaded upstream part before returning. `health` receives an
/// absolute path to the staged executable; failed preparation/health never changes active state.
#[allow(clippy::too_many_arguments)] // Stable shared recipe API requested by the desktop runtime providers.
pub fn stage_recipe<P, H>(
    root: &Path,
    id: &str,
    revision: u64,
    version: &str,
    entry: &Path,
    cancel: &AtomicBool,
    prepare: P,
    health: H,
) -> io::Result<PathBuf>
where
    P: FnOnce(&Path) -> io::Result<()>,
    H: FnMut(&Path) -> io::Result<()>,
{
    stage_recipe_with_assets(
        root,
        id,
        revision,
        version,
        entry,
        BTreeMap::new(),
        cancel,
        prepare,
        health,
    )
}

#[allow(clippy::too_many_arguments)]
pub(super) fn stage_recipe_with_assets<P, H>(
    root: &Path,
    id: &str,
    revision: u64,
    version: &str,
    entry: &Path,
    assets: BTreeMap<String, String>,
    cancel: &AtomicBool,
    prepare: P,
    mut health: H,
) -> io::Result<PathBuf>
where
    P: FnOnce(&Path) -> io::Result<()>,
    H: FnMut(&Path) -> io::Result<()>,
{
    let id = validate_id(id)?;
    if revision == 0
        || version.is_empty()
        || version.len() > 128
        || version.chars().any(char::is_control)
    {
        return Err(invalid(
            "The runtime recipe revision or version is invalid.",
        ));
    }
    validate_relative(entry)?;
    check_cancelled(cancel)?;
    let component = root.join(id);
    fs::create_dir_all(&component)?;
    let _lock = ComponentLock::acquire(&component, cancel)?;
    if active_version(root, id)?.is_some_and(|(active, _)| revision <= active) {
        return Err(invalid(
            "This runtime revision is no longer newer than the active version.",
        ));
    }
    if let Some(existing) =
        find_matching_version(&component, revision, version, entry, &assets, cancel)?
    {
        let executable = existing.path.join(entry);
        if health(&executable).is_ok() {
            check_cancelled(cancel)?;
            write_active(
                &component,
                &ActiveRecord {
                    revision,
                    version: version.into(),
                    directory: existing.name,
                    entry: entry.into(),
                },
            )?;
            return Ok(executable);
        }
        check_cancelled(cancel)?;
    }
    let staging = TempBuilder::new()
        .prefix(".stage-")
        .tempdir_in(&component)?;
    prepare(staging.path())?;
    check_cancelled(cancel)?;
    let executable = staging.path().join(entry);
    ensure_regular_file(&executable)?;
    health(&executable)?;
    check_cancelled(cancel)?;
    write_version_metadata(
        staging.path(),
        &VersionMetadata {
            revision,
            version: version.into(),
            entry: entry.into(),
            assets,
            payload: Some(payload_digests(staging.path(), cancel)?),
        },
    )?;
    let versions = component.join("versions");
    fs::create_dir_all(&versions)?;
    let dirname = format!(
        "{}-{}-{}",
        revision,
        safe_segment(version),
        staging_suffix(staging.path())
    );
    let final_dir = versions.join(&dirname);
    install_and_probe(staging.path(), &final_dir, entry, cancel, health)?;
    write_active(
        &component,
        &ActiveRecord {
            revision,
            version: version.into(),
            directory: dirname,
            entry: entry.into(),
        },
    )?;
    Ok(final_dir.join(entry))
}

// A relocated runtime may lose sibling libraries or fail platform policy.
// Probe the installed path while the component lock still protects the old
// active record. A failed trial must never be visible through latest_path.
fn install_and_probe(
    staging: &Path,
    installed: &Path,
    entry: &Path,
    cancel: &AtomicBool,
    health: impl FnOnce(&Path) -> io::Result<()>,
) -> io::Result<()> {
    fs::rename(staging, installed)?;
    let result = check_cancelled(cancel)
        .and_then(|()| {
            if is_windows_executable(entry) {
                check_sibling_dlls(installed, &read_version_metadata(installed)?)?;
            }
            health(&installed.join(entry))
        })
        .and_then(|()| check_cancelled(cancel));
    if result.is_err() {
        // Return this candidate to its TempDir for cleanup. If a platform
        // still holds it open, orphan reuse will recheck digests and health.
        let _ = fs::rename(installed, staging);
    }
    result
}

pub fn latest_path(root: &Path, id: &str) -> io::Result<Option<PathBuf>> {
    let id = validate_id(id)?;
    let component = root.join(id);
    let Some(record) = read_active(&component)? else {
        return Ok(None);
    };
    let base = component.join("versions").join(record.directory);
    if !fs::symlink_metadata(&base)?.file_type().is_dir() {
        return Err(invalid(
            "The active runtime directory is not a regular directory.",
        ));
    }
    if is_windows_executable(&record.entry) {
        let meta = read_version_metadata(&base)?;
        if meta.entry != record.entry
            || meta.revision != record.revision
            || meta.version != record.version
        {
            return Err(invalid(
                "The active runtime does not match its installation record.",
            ));
        }
        check_sibling_dlls(&base, &meta)?;
    }
    let path = base.join(record.entry);
    ensure_regular_file(&path)?;
    Ok(Some(path))
}

pub fn active_version(root: &Path, id: &str) -> io::Result<Option<(u64, String)>> {
    let id = validate_id(id)?;
    Ok(read_active(&root.join(id))?.map(|r| (r.revision, r.version)))
}

/// Highest installed revision below the active one, for a caller to offer an explicit rollback.
pub fn previous_revision(root: &Path, id: &str) -> io::Result<Option<(u64, String)>> {
    let id = validate_id(id)?;
    let component = root.join(id);
    let Some((active, _)) = active_version(root, id)? else {
        return Ok(None);
    };
    let versions = component.join("versions");
    let read = match fs::read_dir(versions) {
        Ok(v) => v,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    let mut previous: Option<(u64, String)> = None;
    for item in read {
        let item = item?;
        if !item.file_type()?.is_dir() {
            continue;
        }
        let Ok(meta) = read_version_metadata(&item.path()) else {
            continue;
        };
        if meta.revision < active
            && check_sibling_dlls(&item.path(), &meta).is_ok()
            && previous
                .as_ref()
                .is_none_or(|(revision, _)| meta.revision > *revision)
        {
            previous = Some((meta.revision, meta.version));
        }
    }
    Ok(previous)
}

/// Best-effort cleanup of old managed revisions. Call only after the app has confirmed that no
/// runtime jobs are using component files. Active and previous revisions are always retained;
/// unmanaged files, stage directories, and non-directory entries are never touched.
pub fn prune_obsolete_versions(root: &Path, id: &str, minimum_age: Duration) -> io::Result<usize> {
    let id = validate_id(id)?;
    let component = root.join(id);
    let _lock = ComponentLock::acquire(&component, &AtomicBool::new(false))?;
    let Some(active) = read_active(&component)? else {
        return Ok(0);
    };
    let versions = component.join("versions");
    let entries = match fs::read_dir(&versions) {
        Ok(v) => v,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(0),
        Err(e) => return Err(e),
    };
    let mut managed = Vec::new();
    for item in entries {
        let item = item?;
        if !item.file_type()?.is_dir() {
            continue;
        }
        let path = item.path();
        let Ok(meta) = read_version_metadata(&path) else {
            continue;
        };
        let Some(modified) = fs::metadata(&path).ok().and_then(|m| m.modified().ok()) else {
            continue;
        };
        managed.push((
            path,
            item.file_name().to_string_lossy().into_owned(),
            meta,
            modified,
        ));
    }
    let previous = managed
        .iter()
        .filter(|(_, _, meta, _)| meta.revision < active.revision)
        .map(|(_, _, meta, _)| meta.revision)
        .max();
    let now = std::time::SystemTime::now();
    let mut removed = 0;
    for (path, name, meta, modified) in managed {
        if name == active.directory
            || meta.revision == active.revision
            || Some(meta.revision) == previous
        {
            continue;
        }
        if now
            .duration_since(modified)
            .is_ok_and(|age| age >= minimum_age)
            && fs::remove_dir_all(path).is_ok()
        {
            removed += 1;
        }
    }
    Ok(removed)
}

/// Only operate on a version store entirely owned by this component.
/// Hold the same lock as activation, including while the OS accepts the move.
pub fn retire(
    root: &Path,
    id: &str,
    expected: u64,
    trash: impl FnOnce(&Path) -> io::Result<()>,
) -> io::Result<()> {
    let component = root.join(validate_id(id)?);
    let versions = component.join("versions");
    for dir in [&component, &versions] {
        if !fs::symlink_metadata(dir)?.file_type().is_dir() {
            return Err(invalid("Expected a managed runtime directory"));
        }
    }
    let _guard = ComponentLock::acquire(&component, &AtomicBool::new(false))?;
    let active = read_active(&component)?.ok_or_else(|| invalid("Runtime already removed"))?;
    if active.revision != expected {
        return Err(invalid("The runtime changed. Refresh the installed list."));
    }
    for entry in fs::read_dir(&versions)? {
        let entry = entry?;
        if !entry.file_type()?.is_dir() || read_version_metadata(&entry.path()).is_err() {
            return Err(invalid("Unexpected file in managed runtime store"));
        }
    }
    fs::remove_file(component.join("active.json"))?;
    if let Err(e) = trash(&versions) {
        write_active(&component, &active)?;
        return Err(e);
    }
    Ok(())
}

pub fn active_bytes(root: &Path, id: &str) -> io::Result<u64> {
    let component = root.join(validate_id(id)?);
    let Some(active) = read_active(&component)? else {
        return Ok(0);
    };
    let base = component.join("versions").join(active.directory);
    let mut total = 0u64;
    let mut dirs = vec![base];
    while let Some(dir) = dirs.pop() {
        if !fs::symlink_metadata(&dir)?.file_type().is_dir() {
            continue;
        }
        for entry in fs::read_dir(dir)? {
            let entry = entry?;
            let ty = entry.file_type()?;
            if ty.is_file() {
                total = total.saturating_add(entry.metadata()?.len())
            } else if ty.is_dir() {
                dirs.push(entry.path())
            }
        }
    }
    Ok(total)
}

/// Explicit rollback to an already installed immutable revision. The caller must health-check it.
pub fn rollback<F>(root: &Path, id: &str, revision: u64, health: F) -> io::Result<PathBuf>
where
    F: FnOnce(&Path) -> io::Result<()>,
{
    let id = validate_id(id)?;
    let component = root.join(id);
    let _lock = ComponentLock::acquire(&component, &AtomicBool::new(false))?;
    let versions = component.join("versions");
    let mut chosen = None;
    for item in fs::read_dir(&versions)? {
        let item = item?;
        if !item.file_type()?.is_dir() {
            continue;
        }
        let path = item.path();
        let Some(name) = path.file_name().and_then(|n| n.to_str()).map(str::to_owned) else {
            continue;
        };
        if name.starts_with(&format!("{revision}-"))
            && let Ok(meta) = read_version_metadata(&path)
            && meta.revision == revision
            && validate_relative(&meta.entry).is_ok()
            && check_sibling_dlls(&path, &meta).is_ok()
        {
            chosen = Some((path, name, meta));
            break;
        }
    }
    let (dir, dirname, meta) = chosen
        .ok_or_else(|| invalid("The requested rollback revision is unavailable or incomplete."))?;
    let entry = dir.join(&meta.entry);
    ensure_regular_file(&entry)?;
    health(&entry)?;
    write_active(
        &component,
        &ActiveRecord {
            revision,
            version: meta.version,
            directory: dirname,
            entry: meta.entry,
        },
    )?;
    Ok(entry)
}

#[derive(Deserialize)]
struct Release {
    id: u64,
    body: Option<String>,
    tag_name: String,
    draft: bool,
    prerelease: bool,
    assets: Vec<Asset>,
}
fn speaker_sdk_version(notes: &str) -> Option<&str> {
    let line = notes
        .lines()
        .find(|line| line.starts_with("Sherpa-ONNX: "))?;
    let version = line.strip_prefix("Sherpa-ONNX: ")?;
    let fields = version.split('.').collect::<Vec<_>>();
    (fields.len() == 3
        && fields.iter().all(|field| {
            !field.is_empty() && field.len() <= 4 && field.bytes().all(|byte| byte.is_ascii_digit())
        }))
    .then_some(version)
}

/// Get the exact CUDA SDK matching the helper compiled by the speaker-pack workflow.
pub(crate) fn sherpa_linux_cuda(
    version: &str,
    cancel: &AtomicBool,
) -> io::Result<Option<(crate::components::Asset, String)>> {
    let repo = "k2-fsa/sherpa-onnx";
    let tag = format!("v{version}");
    let release: Release = get_json(
        &format!("{RELEASE_API}/{repo}/releases/tags/{tag}"),
        API_MAX,
        cancel,
    )?;
    if release.draft || release.prerelease || release.tag_name != tag {
        return Ok(None);
    }
    let prefix = format!("sherpa-onnx-{tag}-cuda-12.x-cudnn-9.x-onnxruntime");
    for asset in release.assets {
        let Some(runtime_version) = asset
            .name
            .strip_prefix(&prefix)
            .and_then(|name| name.strip_suffix("-linux-x64-gpu.tar.bz2"))
        else {
            continue;
        };
        if !runtime_version
            .bytes()
            .all(|byte| byte.is_ascii_digit() || byte == b'.')
            || runtime_version.is_empty()
        {
            continue;
        }
        let url = format!(
            "https://github.com/{repo}/releases/download/{tag}/{}",
            asset.name
        );
        let Some(("sha256", digest)) = asset.digest.as_deref().and_then(parse_digest) else {
            continue;
        };
        if asset.browser_download_url == url && asset.size > 0 && asset.size <= 512 * 1024 * 1024 {
            let directory = asset.name.trim_end_matches(".tar.bz2").to_owned();
            return Ok(Some((
                crate::components::Asset {
                    url,
                    bytes: asset.size,
                    sha256: hex::encode(digest),
                },
                directory,
            )));
        }
    }
    Ok(None)
}

#[derive(Deserialize)]
struct Asset {
    id: u64,
    name: String,
    size: u64,
    digest: Option<String>,
    browser_download_url: String,
}
struct Spec {
    owner: &'static str,
    repo: &'static str,
    assets: AssetPattern,
    entry: EntryPattern,
}
enum AssetPattern {
    Hexagon(&'static str),
    MacRuntime(&'static str),
    SpeakerPack(&'static str),
    VersionedFastFlow,
    LinuxFastFlow,
    FfmpegN91(&'static str),
    FfmpegLinux(&'static str),
    LlamaWindows(&'static str),
    LlamaVulkan,
    LlamaCuda,
    LlamaUnslothRocm(&'static str, &'static str),
    LlamaMac,
    LlamaLinux(&'static str),
    LlamaLinuxGpu(&'static str),
    WhisperArchive(&'static str),
    WhisperCuda,
    WhisperUnsloth(&'static str),
}
enum EntryPattern {
    Fixed(&'static str),
    LlamaMacServer,
    LlamaLinuxServer,
    FfmpegTools,
    FfmpegLinuxTools,
}
impl Spec {
    fn assets_for(&self, tag: &str) -> Vec<String> {
        match self.assets {
            AssetPattern::Hexagon(component) => self
                .revision_for(tag)
                .map(|_| format!("sonafolio-{component}-hexagon-windows-arm64.zip"))
                .into_iter()
                .collect(),
            AssetPattern::SpeakerPack(platform) => self
                .revision_for(tag)
                .map(|_| format!("sonafolio-speakers-v1-{platform}.tar.gz"))
                .into_iter()
                .collect(),
            AssetPattern::MacRuntime(component) => self
                .revision_for(tag)
                .map(|_| format!("sonafolio-{component}-macos-arm64.tar.gz"))
                .into_iter()
                .collect(),
            AssetPattern::VersionedFastFlow => vec![format!(
                "fastflowlm_{}_windows_amd64.zip",
                tag.trim_start_matches('v')
            )],
            AssetPattern::LinuxFastFlow => vec![format!(
                "fastflowlm_{}_linux.tar.gz",
                tag.trim_start_matches('v')
            )],
            AssetPattern::LlamaLinuxGpu(backend) if Self::llama_revision(tag).is_some() => {
                let name = format!("llama-{tag}-bin-ubuntu-{backend}-x64.tar.gz");
                if backend == "cuda-12.8" {
                    vec![
                        name,
                        format!("cudart-llama-{tag}-bin-ubuntu-cuda-12.8-x64.tar.gz"),
                    ]
                } else {
                    vec![name]
                }
            }
            AssetPattern::LlamaWindows(flavor) if Self::llama_revision(tag).is_some() => {
                vec![format!("llama-{tag}-bin-win-{flavor}.zip")]
            }
            AssetPattern::LlamaVulkan if Self::llama_revision(tag).is_some() => {
                vec![format!("llama-{tag}-bin-win-vulkan-x64.zip")]
            }
            AssetPattern::LlamaCuda if Self::llama_revision(tag).is_some() => vec![
                format!("llama-{tag}-bin-win-cuda-12.4-x64.zip"),
                "cudart-llama-bin-win-cuda-12.4-x64.zip".to_owned(),
            ],
            AssetPattern::LlamaUnslothRocm(_, family) => unsloth::llama_revision(tag)
                .map(|_| format!("app-{tag}-windows-x64-{family}.zip"))
                .into_iter()
                .collect(),
            AssetPattern::LlamaMac if Self::llama_revision(tag).is_some() => {
                vec![format!("llama-{tag}-bin-macos-arm64.tar.gz")]
            }
            AssetPattern::LlamaLinux(arch) if Self::llama_revision(tag).is_some() => {
                vec![format!("llama-{tag}-bin-ubuntu-{arch}.tar.gz")]
            }
            AssetPattern::WhisperCuda if Self::whisper_revision(tag).is_some() => {
                vec!["whisper-bin-win-cuda-12.4.0-x64.zip".to_owned()]
            }
            AssetPattern::WhisperArchive(filename) if Self::whisper_revision(tag).is_some() => {
                vec![filename.to_owned()]
            }
            AssetPattern::WhisperUnsloth(_) if unsloth::revision(tag).is_some() => {
                vec![unsloth::whisper_asset(
                    tag,
                    if matches!(self.entry, EntryPattern::Fixed("whisper-server")) {
                        RuntimePlatform::LinuxX86_64
                    } else {
                        RuntimePlatform::WindowsX86_64
                    },
                )]
            }
            AssetPattern::WhisperArchive(_)
            | AssetPattern::WhisperCuda
            | AssetPattern::WhisperUnsloth(_) => Vec::new(),
            AssetPattern::LlamaWindows(_)
            | AssetPattern::LlamaVulkan
            | AssetPattern::LlamaCuda
            | AssetPattern::LlamaMac
            | AssetPattern::LlamaLinux(_)
            | AssetPattern::LlamaLinuxGpu(_) => Vec::new(),
            AssetPattern::FfmpegN91(_) | AssetPattern::FfmpegLinux(_) => {
                vec![format!("ffmpeg-{tag}{}", self.ffmpeg_suffix().unwrap())]
            }
        }
    }
    fn revision_for(&self, tag: &str) -> Option<u64> {
        match self.assets {
            AssetPattern::Hexagon(_)
            | AssetPattern::MacRuntime(_)
            | AssetPattern::SpeakerPack(_) => tag
                .strip_prefix(match self.assets {
                    AssetPattern::Hexagon(_) => "runtime-hexagon-v1-",
                    AssetPattern::SpeakerPack(_) => "runtime-speakers-v1-",
                    _ => "runtime-macos-v1-",
                })?
                .parse::<u64>()
                .ok()
                .filter(|revision| *revision > 0),

            AssetPattern::LlamaWindows(_)
            | AssetPattern::LlamaVulkan
            | AssetPattern::LlamaCuda
            | AssetPattern::LlamaMac
            | AssetPattern::LlamaLinux(_)
            | AssetPattern::LlamaLinuxGpu(_) => Self::llama_revision(tag),
            AssetPattern::WhisperArchive(_) | AssetPattern::WhisperCuda => {
                Self::whisper_revision(tag)
            }
            AssetPattern::WhisperUnsloth(_) => unsloth::revision(tag),
            AssetPattern::LlamaUnslothRocm(..) => unsloth::llama_revision(tag),
            AssetPattern::VersionedFastFlow | AssetPattern::LinuxFastFlow => {
                let v = tag.strip_prefix('v').unwrap_or(tag);
                let mut p = v.split('.');
                let a = p.next()?.parse::<u64>().ok()?;
                let b = p.next()?.parse::<u64>().ok()?;
                let c = p.next()?.split('-').next()?.parse::<u64>().ok()?;
                Some(
                    a.checked_mul(1_000_000)?
                        .checked_add(b.checked_mul(1_000)?)?
                        .checked_add(c)?,
                )
            }
            AssetPattern::FfmpegN91(_) | AssetPattern::FfmpegLinux(_) => None,
        }
    }
    fn entry_for(&self, tag: &str) -> Option<PathBuf> {
        match self.entry {
            EntryPattern::Fixed(path) => Some(path.into()),
            EntryPattern::LlamaMacServer if Self::llama_revision(tag).is_some() => {
                Some(format!("llama-{tag}/llama-server").into())
            }
            EntryPattern::LlamaMacServer => None,
            EntryPattern::LlamaLinuxServer if Self::llama_revision(tag).is_some() => {
                Some(format!("llama-{tag}/llama-server").into())
            }
            EntryPattern::LlamaLinuxServer => None,
            EntryPattern::FfmpegTools if tag.starts_with("n9.1-") => {
                let directory = self.ffmpeg_suffix()?.strip_suffix(".zip")?;
                Some(format!("ffmpeg-{tag}{directory}/bin/ffmpeg.exe").into())
            }
            EntryPattern::FfmpegLinuxTools if tag.starts_with("n9.1-") => {
                let directory = self.ffmpeg_suffix()?.strip_suffix(".tar.xz")?;
                Some(format!("ffmpeg-{tag}{directory}/bin/ffmpeg").into())
            }
            EntryPattern::FfmpegTools | EntryPattern::FfmpegLinuxTools => None,
        }
    }
    fn ffmpeg_suffix(&self) -> Option<&'static str> {
        match self.assets {
            AssetPattern::FfmpegN91(suffix) | AssetPattern::FfmpegLinux(suffix) => Some(suffix),
            _ => None,
        }
    }

    fn matches_asset(&self, name: &str) -> bool {
        let Some(version) = self
            .ffmpeg_suffix()
            .and_then(|suffix| name.strip_prefix("ffmpeg-")?.strip_suffix(suffix))
        else {
            return false;
        };
        let Some(rest) = version.strip_prefix("n9.1-") else {
            return false;
        };
        let Some((build, commit)) = rest.split_once("-g") else {
            return false;
        };
        !build.is_empty()
            && build.bytes().all(|c| c.is_ascii_digit())
            && commit.len() >= 7
            && commit.len() <= 40
            && commit.bytes().all(|c| c.is_ascii_hexdigit())
    }
    fn version_for(&self, release_tag: &str, assets: &[ArchivePin]) -> Option<String> {
        if let Some(suffix) = self.ffmpeg_suffix() {
            return assets
                .first()?
                .name
                .strip_prefix("ffmpeg-")?
                .strip_suffix(suffix)
                .map(str::to_owned);
        }
        Some(release_tag.to_owned())
    }

    fn llama_revision(tag: &str) -> Option<u64> {
        if let Some(build) = tag.strip_prefix('b') {
            return build
                .parse::<u64>()
                .ok()
                .filter(|n| *n >= 10221)
                .map(|n| 1_000_000_000_000 + n);
        }
        let version = tag.strip_prefix('v')?;
        let mut parts = version.split('.');
        let major = parts.next()?.parse::<u64>().ok()?;
        let minor = parts.next()?.parse::<u64>().ok()?;
        let patch = parts.next()?.split('-').next()?.parse::<u64>().ok()?;
        if parts.next().is_some() || major > 999 || minor > 999 || patch > 999 {
            return None;
        }
        major
            .checked_mul(1_000_000_000_000)?
            .checked_add(minor.checked_mul(1_000_000_000)?)?
            .checked_add(patch.checked_mul(1_000_000)?)
    }
    fn whisper_revision(tag: &str) -> Option<u64> {
        let build = tag.strip_prefix('b')?.parse::<u64>().ok()?;
        (build > 0).then_some(build)
    }
}
fn asset_spec(id: &str, platform: RuntimePlatform) -> Option<Spec> {
    if platform == RuntimePlatform::WindowsX86_64
        && let Some(architecture) = id.strip_prefix("assistant-rocm-")
    {
        let (architecture, family) = unsloth::rocm_target(architecture)?;
        return Some(Spec {
            owner: "unslothai",
            repo: "llama.cpp",
            assets: AssetPattern::LlamaUnslothRocm(architecture, family),
            entry: EntryPattern::Fixed("llama-server.exe"),
        });
    }
    if platform == RuntimePlatform::WindowsX86_64
        && let Some(architecture) = id.strip_prefix("speech-rocm-")
    {
        return Some(Spec {
            owner: "unslothai",
            repo: "whisper.cpp",
            assets: AssetPattern::WhisperUnsloth(match architecture {
                "gfx1103" => "rocm-gfx110X",
                "gfx1150" => "rocm-gfx1150",
                "gfx1151" => "rocm-gfx1151",
                "gfx1200" | "gfx1201" => "rocm-gfx120X",
                _ => return None,
            }),
            entry: EntryPattern::Fixed("whisper-server.exe"),
        });
    }
    if platform == RuntimePlatform::LinuxX86_64 {
        let accelerator = match id {
            "speech-vulkan" => Some("vulkan"),
            "speech-cuda" => Some("cuda12-portable"),
            "speech-rocm-gfx1103" => Some("rocm-gfx110X"),
            "speech-rocm-gfx1150" => Some("rocm-gfx1150"),
            "speech-rocm-gfx1151" => Some("rocm-gfx1151"),
            "speech-rocm-gfx1200" | "speech-rocm-gfx1201" => Some("rocm-gfx120X"),
            _ => None,
        };
        if let Some(accelerator) = accelerator {
            return Some(Spec {
                owner: "unslothai",
                repo: "whisper.cpp",
                assets: AssetPattern::WhisperUnsloth(accelerator),
                entry: EntryPattern::Fixed("whisper-server"),
            });
        }
        let assistant = match id {
            "assistant-vulkan" => Some("vulkan"),
            "assistant-cuda" => Some("cuda-12.8"),
            "assistant-rocm" => Some("rocm-10.0"),
            _ => None,
        };
        if let Some(assistant) = assistant {
            return Some(Spec {
                owner: "ggml-org",
                repo: "llama.cpp",
                assets: AssetPattern::LlamaLinuxGpu(assistant),
                entry: EntryPattern::LlamaLinuxServer,
            });
        }
    }
    if id == "speakers-pack" {
        let (platform, entry) = match platform {
            RuntimePlatform::LinuxX86_64 => ("linux-x64", "bin/sonafolio-speaker-helper"),
            RuntimePlatform::LinuxAarch64 => ("linux-arm64", "bin/sonafolio-speaker-helper"),
            RuntimePlatform::WindowsX86_64 => ("windows-x64", "bin/sonafolio-speaker-helper.exe"),
            RuntimePlatform::WindowsAarch64 => {
                ("windows-arm64", "bin/sonafolio-speaker-helper.exe")
            }
            RuntimePlatform::MacosAarch64 => ("macos-arm64", "bin/sonafolio-speaker-helper"),
        };
        return Some(Spec {
            owner: "acourtiol",
            repo: PACK_REPO,
            assets: AssetPattern::SpeakerPack(platform),
            entry: EntryPattern::Fixed(entry),
        });
    }
    if platform == RuntimePlatform::MacosAarch64 {
        let (component, entry) = match id {
            "speech-cpu" => ("speech-cpu", "bin/whisper-cli"),
            "speech-metal" => ("speech-metal", "bin/whisper-cli"),
            "speech-coreml" => ("speech-coreml", "bin/whisper-cli"),
            _ => ("", ""),
        };
        if !component.is_empty() {
            return Some(Spec {
                owner: "acourtiol",
                repo: PACK_REPO,
                assets: AssetPattern::MacRuntime(component),
                entry: EntryPattern::Fixed(entry),
            });
        }
    }
    match (id, platform) {
        ("assistant-cpu", RuntimePlatform::WindowsX86_64 | RuntimePlatform::WindowsAarch64) => {
            Some(Spec {
                owner: "ggml-org",
                repo: "llama.cpp",
                assets: AssetPattern::LlamaWindows(
                    if platform == RuntimePlatform::WindowsAarch64 {
                        "cpu-arm64"
                    } else {
                        "cpu-x64"
                    },
                ),
                entry: EntryPattern::Fixed("llama-server.exe"),
            })
        }
        ("assistant-hexagon" | "speech-hexagon", RuntimePlatform::WindowsAarch64) => {
            let (component, entry) = if id == "speech-hexagon" {
                ("speech", "whisper-cli.exe")
            } else {
                ("assistant", "llama-server.exe")
            };
            Some(Spec {
                owner: "acourtiol",
                repo: PACK_REPO,
                assets: AssetPattern::Hexagon(component),
                entry: EntryPattern::Fixed(entry),
            })
        }
        ("assistant-opencl", RuntimePlatform::WindowsAarch64) => Some(Spec {
            owner: "ggml-org",
            repo: "llama.cpp",
            assets: AssetPattern::LlamaWindows("opencl-adreno-arm64"),
            entry: EntryPattern::Fixed("llama-server.exe"),
        }),
        ("speech-opencl", RuntimePlatform::WindowsAarch64) => Some(Spec {
            owner: "ggml-org",
            repo: "whisper.cpp",
            assets: AssetPattern::WhisperArchive("whisper-bin-win-opencl-adreno-arm64.zip"),
            entry: EntryPattern::Fixed("Release/whisper-cli.exe"),
        }),
        ("assistant-vulkan", RuntimePlatform::WindowsX86_64) => Some(Spec {
            owner: "ggml-org",
            repo: "llama.cpp",
            assets: AssetPattern::LlamaVulkan,
            entry: EntryPattern::Fixed("llama-server.exe"),
        }),
        ("assistant-cuda", RuntimePlatform::WindowsX86_64) => Some(Spec {
            owner: "ggml-org",
            repo: "llama.cpp",
            assets: AssetPattern::LlamaCuda,
            entry: EntryPattern::Fixed("llama-server.exe"),
        }),
        ("speech-cpu", RuntimePlatform::WindowsX86_64) => Some(Spec {
            owner: "ggml-org",
            repo: "whisper.cpp",
            assets: AssetPattern::WhisperArchive("whisper-bin-x64.zip"),
            entry: EntryPattern::Fixed("Release/whisper-cli.exe"),
        }),
        ("speech-cpu", RuntimePlatform::LinuxX86_64) => Some(Spec {
            owner: "ggml-org",
            repo: "whisper.cpp",
            assets: AssetPattern::WhisperArchive("whisper-bin-ubuntu-x64.tar.gz"),
            entry: EntryPattern::Fixed("whisper-bin-ubuntu-x64/whisper-cli"),
        }),
        ("speech-cpu", RuntimePlatform::WindowsAarch64) => Some(Spec {
            owner: "ggml-org",
            repo: "whisper.cpp",
            assets: AssetPattern::WhisperArchive("whisper-bin-win-cpu-arm64.zip"),
            entry: EntryPattern::Fixed("Release/whisper-cli.exe"),
        }),
        ("speech-cpu", RuntimePlatform::LinuxAarch64) => Some(Spec {
            owner: "ggml-org",
            repo: "whisper.cpp",
            assets: AssetPattern::WhisperArchive("whisper-bin-ubuntu-arm64.tar.gz"),
            entry: EntryPattern::Fixed("whisper-bin-ubuntu-arm64/whisper-cli"),
        }),
        ("speech-vulkan", RuntimePlatform::WindowsX86_64) => Some(Spec {
            owner: "unslothai",
            repo: "whisper.cpp",
            assets: AssetPattern::WhisperUnsloth("vulkan"),
            entry: EntryPattern::Fixed("whisper-server.exe"),
        }),
        ("speech-cuda", RuntimePlatform::WindowsX86_64) => Some(Spec {
            owner: "ggml-org",
            repo: "whisper.cpp",
            assets: AssetPattern::WhisperCuda,
            entry: EntryPattern::Fixed("Release/whisper-cli.exe"),
        }),
        ("assistant-cpu", RuntimePlatform::LinuxX86_64 | RuntimePlatform::LinuxAarch64) => {
            Some(Spec {
                owner: "ggml-org",
                repo: "llama.cpp",
                assets: AssetPattern::LlamaLinux(if platform == RuntimePlatform::LinuxAarch64 {
                    "arm64"
                } else {
                    "x64"
                }),
                entry: EntryPattern::LlamaLinuxServer,
            })
        }
        ("assistant-metal", RuntimePlatform::MacosAarch64) => Some(Spec {
            owner: "ggml-org",
            repo: "llama.cpp",
            assets: AssetPattern::LlamaMac,
            entry: EntryPattern::LlamaMacServer,
        }),
        ("speech-fastflowlm", RuntimePlatform::WindowsX86_64) => Some(Spec {
            owner: "ROCm",
            repo: "FastFlowLM",
            assets: AssetPattern::VersionedFastFlow,
            entry: EntryPattern::Fixed("flm.exe"),
        }),
        ("speech-fastflowlm", RuntimePlatform::LinuxX86_64) => Some(Spec {
            owner: "ROCm",
            repo: "FastFlowLM",
            assets: AssetPattern::LinuxFastFlow,
            entry: EntryPattern::Fixed("flm"),
        }),
        ("media-ffmpeg", RuntimePlatform::LinuxX86_64) => Some(Spec {
            owner: "FFmpeg-Builds",
            repo: "FFmpeg-Builds",
            assets: AssetPattern::FfmpegLinux("-linux64-lgpl-9.1.tar.xz"),
            entry: EntryPattern::FfmpegLinuxTools,
        }),
        ("media-ffmpeg", RuntimePlatform::WindowsX86_64) => Some(Spec {
            owner: "FFmpeg-Builds",
            repo: "FFmpeg-Builds",
            assets: AssetPattern::FfmpegN91("-win64-lgpl-shared-9.1.zip"),
            entry: EntryPattern::FfmpegTools,
        }),
        ("media-ffmpeg", RuntimePlatform::LinuxAarch64) => Some(Spec {
            owner: "FFmpeg-Builds",
            repo: "FFmpeg-Builds",
            assets: AssetPattern::FfmpegLinux("-linuxarm64-lgpl-9.1.tar.xz"),
            entry: EntryPattern::FfmpegLinuxTools,
        }),
        ("media-ffmpeg", RuntimePlatform::WindowsAarch64) => Some(Spec {
            owner: "FFmpeg-Builds",
            repo: "FFmpeg-Builds",
            assets: AssetPattern::FfmpegN91("-winarm64-lgpl-shared-9.1.zip"),
            entry: EntryPattern::FfmpegTools,
        }),
        _ => None,
    }
}

fn get_json<T: for<'de> Deserialize<'de>>(
    url: &str,
    max: usize,
    cancel: &AtomicBool,
) -> io::Result<T> {
    let parsed =
        Url::parse(url).map_err(|_| invalid("The upstream release API URL is invalid."))?;
    if parsed.scheme() != "https" || parsed.host_str() != Some("api.github.com") {
        return Err(invalid("The upstream API must use GitHub HTTPS."));
    }
    check_cancelled(cancel)?;
    // Multiple backend variants typically use the same release listing.
    type Listings = BTreeMap<String, (Instant, Vec<u8>)>;
    static LISTINGS: std::sync::Mutex<Listings> = std::sync::Mutex::new(BTreeMap::new());
    {
        let mut cache = LISTINGS.lock().unwrap_or_else(|e| e.into_inner());
        cache.retain(|_, (created, _)| created.elapsed() < Duration::from_secs(180));
        if let Some((_, bytes)) = cache.get(url)
            && bytes.len() <= max
        {
            return serde_json::from_slice(bytes).map_err(io::Error::other);
        }
    }
    let client = http_client()?;
    let rt = new_runtime()?;
    let mut request = client
        .get(parsed)
        .header("User-Agent", "Sonafolio-runtime-updater")
        .header("Accept", "application/vnd.github+json");
    if let Ok(token) = std::env::var("SONAFOLIO_RUNTIME_RESOLVER_TOKEN") {
        request = request.bearer_auth(token);
    }
    let response = rt.block_on(async {
        tokio::select! { _ = tokio::time::sleep(Duration::from_secs(30)) => Err(io::Error::other("GitHub release lookup timed out.")), result = request.send() => result.map_err(|_| io::Error::other("Could not check upstream GitHub releases.")) }
    })?;
    check_cancelled(cancel)?;
    if response.status() == StatusCode::FORBIDDEN {
        return Err(io::Error::other(
            "GitHub rate limit reached. Try checking for runtime updates later.",
        ));
    }
    if !response.status().is_success() {
        return Err(io::Error::other(format!(
            "GitHub runtime lookup failed (HTTP {}).",
            response.status().as_u16()
        )));
    }
    if response
        .content_length()
        .is_some_and(|size| size > max as u64)
    {
        return Err(invalid("GitHub release metadata exceeded its size limit."));
    }
    let bytes = rt.block_on(async {
        use futures_util::StreamExt;
        let mut stream = response.bytes_stream();
        let mut bytes = Vec::new();
        loop {
            check_cancelled(cancel)?;
            let next = tokio::time::timeout(Duration::from_secs(20), stream.next())
                .await
                .map_err(|_| io::Error::other("GitHub release metadata stream timed out."))?;
            let Some(chunk) = next else { break };
            let chunk =
                chunk.map_err(|_| io::Error::other("Could not read GitHub release metadata."))?;
            if bytes.len().saturating_add(chunk.len()) > max {
                return Err(invalid("GitHub release metadata exceeded its size limit."));
            }
            bytes.extend_from_slice(&chunk);
        }
        Ok::<_, io::Error>(bytes)
    })?;
    let result = serde_json::from_slice(&bytes)
        .map_err(|_| invalid("GitHub returned malformed release metadata."))?;
    let mut cache = LISTINGS.lock().unwrap_or_else(|e| e.into_inner());
    if cache.values().map(|(_, data)| data.len()).sum::<usize>() + bytes.len() <= 24 * 1024 * 1024 {
        cache.insert(url.to_owned(), (Instant::now(), bytes));
    }
    Ok(result)
}

fn download_asset(pin: &ArchivePin, dest: &Path, cancel: &AtomicBool) -> io::Result<()> {
    download_asset_with_progress(pin, dest, cancel, &|_| {}, &|| {})
}

fn download_asset_with_progress(
    pin: &ArchivePin,
    dest: &Path,
    cancel: &AtomicBool,
    progress: &impl Fn(u64),
    verifying: &impl Fn(),
) -> io::Result<()> {
    progress(0);
    let client = http_client()?;
    let rt = new_runtime()?;
    let mut current = pin.url.clone();
    rt.block_on(async {
        for _ in 0..6 {
            check_cancelled(cancel)?;
            let r = tokio::select! { _ = tokio::time::sleep(Duration::from_secs(45)) => return Err(io::Error::other("Runtime download timed out.")), result = client.get(current.clone()).header("User-Agent","Sonafolio-runtime-updater").send() => result.map_err(|_| io::Error::other("Could not download the upstream runtime archive."))? };
            if r.status().is_redirection() {
                let loc = r.headers().get(reqwest::header::LOCATION).and_then(|v|v.to_str().ok()).ok_or_else(||invalid("GitHub returned an invalid download redirect."))?;
                let next = current.join(loc).map_err(|_|invalid("GitHub returned an invalid download redirect."))?;
                if !allowed_download_url(&next) { return Err(invalid("GitHub redirected the runtime download to an untrusted host.")); }
                current = next; continue;
            }
            if !r.status().is_success() { return Err(io::Error::other(format!("Runtime download failed (HTTP {}).",r.status().as_u16()))); }
            let mut file = File::create(dest)?;
            let mut stream = r.bytes_stream();
            use futures_util::StreamExt;
            let mut written=0u64; let mut hasher=Sha256::new();
            loop { check_cancelled(cancel)?; let next=tokio::time::timeout(Duration::from_secs(30),stream.next()).await.map_err(|_|io::Error::other("Runtime download stream timed out."))?; let Some(chunk)=next else{break}; let chunk=chunk.map_err(|_|io::Error::other("Runtime download was interrupted."))?; written=written.saturating_add(chunk.len() as u64); if written>pin.size || written>ASSET_MAX { return Err(invalid("Runtime download exceeded its pinned size.")); } hasher.update(&chunk); file.write_all(&chunk)?; progress(written); }
            verifying();
            file.sync_all()?;
            if !archive_digest_matches(written, pin.size, hasher.finalize().into(), pin.sha256) { let _=fs::remove_file(dest); return Err(invalid("The runtime archive did not match GitHub's published size and SHA-256 digest.")); }
            return Ok(());
        }
        Err(invalid("GitHub returned too many runtime download redirects."))
    })
}

fn archive_digest_matches(
    written: u64,
    expected_size: u64,
    actual: [u8; 32],
    expected: [u8; 32],
) -> bool {
    written == expected_size && actual == expected
}

pub(super) fn allowed_download_url(url: &Url) -> bool {
    url.scheme() == "https"
        && url.username().is_empty()
        && url.password().is_none()
        && url.port().is_none()
        && matches!(
            url.host_str(),
            Some(
                "github.com"
                    | "release-assets.githubusercontent.com"
                    | "objects.githubusercontent.com"
                    | "github-releases.githubusercontent.com"
            )
        )
}
fn parse_digest(value: &str) -> Option<(&str, [u8; 32])> {
    let (alg, hex) = value.split_once(':')?;
    if hex.len() != 64 {
        return None;
    }
    let mut out = [0; 32];
    for (i, byte) in out.iter_mut().enumerate() {
        let pair = &hex.as_bytes()[i * 2..i * 2 + 2];
        *byte = (nibble(pair[0])? << 4) | nibble(pair[1])?;
    }
    Some((alg, out))
}
fn nibble(x: u8) -> Option<u8> {
    match x {
        b'0'..=b'9' => Some(x - b'0'),
        b'a'..=b'f' => Some(x - b'a' + 10),
        b'A'..=b'F' => Some(x - b'A' + 10),
        _ => None,
    }
}
fn validate_update(u: &RuntimeUpdate) -> io::Result<()> {
    validate_id(&u.id)?;
    let Some(spec) = asset_spec(&u.id, u.platform) else {
        return Err(invalid(
            "The selected runtime component is not supported on this platform.",
        ));
    };
    let mut expected = spec.assets_for(&u.version);
    if let AssetPattern::WhisperUnsloth(backend) = spec.assets {
        expected.push(
            u.assets
                .get(1)
                .filter(|pin| unsloth::valid_ggml_asset(&pin.name, backend, u.platform))
                .ok_or_else(|| invalid("Missing paired GGML accelerator archive."))?
                .name
                .clone(),
        );
    }
    let expected_revision = spec.revision_for(&u.version).or_else(|| {
        matches!(
            spec.assets,
            AssetPattern::FfmpegN91(_) | AssetPattern::FfmpegLinux(_)
        )
        .then(|| u.assets.first().map(|a| a.id))
        .flatten()
    });
    let assets_match = u.assets.len() == expected.len()
        && u.assets.iter().zip(expected).all(|(a, name)| {
            a.name == name
                && (!matches!(
                    spec.assets,
                    AssetPattern::Hexagon(_)
                        | AssetPattern::MacRuntime(_)
                        | AssetPattern::SpeakerPack(_)
                        | AssetPattern::LlamaUnslothRocm(..)
                ) || (a.url.host_str() == Some("github.com")
                    && a.url.path()
                        == format!(
                            "/{}/{}/releases/download/{}/{}",
                            spec.owner, spec.repo, u.version, name
                        )
                    && a.url.query().is_none()
                    && a.url.fragment().is_none()))
                && (!matches!(
                    spec.assets,
                    AssetPattern::FfmpegN91(_) | AssetPattern::FfmpegLinux(_)
                ) || spec.matches_asset(&a.name))
        });
    let repo_match = u.owner == spec.owner && u.repo == spec.repo;
    if !assets_match
        || !repo_match
        || expected_revision != Some(u.revision)
        || u.assets
            .iter()
            .any(|a| a.size == 0 || a.size > ASSET_MAX || !allowed_download_url(&a.url))
    {
        return Err(invalid("The selected runtime release is invalid."));
    }
    Ok(())
}

/// Verify downloaded native code before starting a process or loading a library.
#[cfg(target_os = "macos")]
pub fn verify_macos_code(path: &Path) -> io::Result<()> {
    use std::process::Command;

    fn team(path: &Path) -> io::Result<Option<String>> {
        ensure_regular_file(path)?;
        let output = Command::new("/usr/bin/codesign")
            .args(["--display", "--verbose=4"])
            .arg(path)
            .output()?;
        if !output.status.success() {
            return Err(invalid("Cannot read the macOS code signing identity."));
        }
        let info = String::from_utf8_lossy(&output.stderr);
        if let Some(team) = info
            .lines()
            .find_map(|line| line.strip_prefix("TeamIdentifier="))
            .filter(|value| *value != "not set" && !value.is_empty())
        {
            return Ok(Some(team.to_owned()));
        }
        if info.lines().any(|line| line == "Signature=adhoc") {
            return Ok(None);
        }
        Err(invalid("The macOS code signing identity is missing."))
    }

    if !Command::new("/usr/bin/codesign")
        .args(["--verify", "--strict"])
        .arg(path)
        .status()?
        .success()
        || team(path)? != team(&std::env::current_exe()?)?
    {
        return Err(invalid(
            "The macOS runtime signature does not match Sonafolio.",
        ));
    }
    Ok(())
}

fn copy_runtime_file(
    input: &mut impl Read,
    output: &mut impl Write,
    cancel: &AtomicBool,
) -> io::Result<u64> {
    let mut buffer = [0; 64 * 1024];
    let mut total = 0;
    loop {
        check_cancelled(cancel)?;
        let count = input.read(&mut buffer)?;
        if count == 0 {
            return Ok(total);
        }
        output.write_all(&buffer[..count])?;
        total += count as u64;
    }
}

fn extract_archive(
    path: &Path,
    destination: &Path,
    name: &str,
    cancel: &AtomicBool,
) -> io::Result<()> {
    if name.ends_with(".tar.gz") {
        return extract_tar(
            flate2::read::GzDecoder::new(File::open(path)?),
            destination,
            cancel,
        );
    }
    if name.ends_with(".tar.xz") {
        let input = lzma_rust2::XzReader::new_mem_limit(File::open(path)?, false, 288 * 1024);
        return extract_tar(input, destination, cancel);
    }
    if !name.ends_with(".zip") {
        return Err(invalid("The upstream archive format is not supported."));
    }
    let file = File::open(path)?;
    let mut zip = zip::ZipArchive::new(file)
        .map_err(|_| invalid("The upstream runtime archive is not a valid ZIP."))?;
    if zip.len() > MAX_ENTRIES {
        return Err(invalid("Runtime archive contains too many files."));
    }
    let mut total = 0u64;
    let mut seen = HashSet::new();
    for i in 0..zip.len() {
        check_cancelled(cancel)?;
        let mut item = zip
            .by_index(i)
            .map_err(|_| invalid("Runtime archive contains an invalid entry."))?;
        let enclosed = item
            .enclosed_name()
            .ok_or_else(|| invalid("Runtime archive contains an unsafe path."))?
            .to_path_buf();
        validate_relative(&enclosed)?;
        let mode = item.unix_mode().unwrap_or(0);
        if mode & 0o170000 == 0o120000 {
            return Err(invalid("Runtime archive contains a symbolic link."));
        }
        let key = enclosed.to_string_lossy().to_lowercase();
        if !seen.insert(key) {
            return Err(invalid("Runtime archive contains colliding paths."));
        }
        total = total
            .checked_add(item.size())
            .ok_or_else(|| invalid("Runtime archive size overflow."))?;
        if total > EXTRACT_MAX {
            return Err(invalid("Runtime archive expands beyond the allowed size."));
        }
        let out = destination.join(&enclosed);
        if item.is_dir() {
            fs::create_dir_all(&out)?;
            continue;
        }
        if let Some(p) = out.parent() {
            fs::create_dir_all(p)?;
        }
        let mut f = OpenOptions::new().write(true).create_new(true).open(&out)?;
        let copied = copy_runtime_file(&mut item, &mut f, cancel)?;
        if copied != item.size() {
            return Err(invalid("Runtime archive entry had an unexpected size."));
        }
        f.sync_all()?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let executable = mode & 0o111 != 0;
            fs::set_permissions(
                &out,
                fs::Permissions::from_mode(if executable { 0o755 } else { 0o644 }),
            )?;
        }
    }
    Ok(())
}

fn extract_tar(decoder: impl Read, destination: &Path, cancel: &AtomicBool) -> io::Result<()> {
    let mut archive = tar::Archive::new(decoder);
    let entries = archive
        .entries()
        .map_err(|_| invalid("The upstream runtime archive is not a valid tarball."))?;
    let mut total = 0u64;
    let mut count = 0usize;
    let mut seen = HashSet::new();
    let mut pending_links = Vec::new();
    for entry in entries {
        check_cancelled(cancel)?;
        let mut entry = entry.map_err(|error| {
            invalid(&format!(
                "Runtime archive contains an invalid entry: {error}"
            ))
        })?;
        count += 1;
        if count > MAX_ENTRIES {
            return Err(invalid("Runtime archive contains too many files."));
        }
        let kind = entry.header().entry_type();
        let is_link = kind.is_symlink() || kind.is_hard_link();
        if !kind.is_file() && !kind.is_dir() && !is_link {
            return Err(invalid("Runtime archive contains a special file."));
        }
        let relative = entry
            .path()
            .map_err(|_| invalid("Runtime archive contains an unsafe path."))?
            .into_owned();
        let relative = relative.strip_prefix(".").unwrap_or(&relative);
        if relative.as_os_str().is_empty() && kind.is_dir() {
            continue;
        }
        validate_relative(relative)?;
        let key = relative.to_string_lossy().to_lowercase();
        if !seen.insert(key) {
            return Err(invalid("Runtime archive contains colliding paths."));
        }
        let out = destination.join(relative);
        if kind.is_dir() {
            fs::create_dir_all(&out)?;
            continue;
        }
        if is_link {
            let link = entry
                .header()
                .link_name()
                .map_err(|_| invalid("Runtime archive contains an invalid link."))?
                .ok_or_else(|| invalid("Runtime archive contains a link without a target."))?;
            let target = safe_tar_link_target(relative, &link, kind.is_hard_link())?;
            pending_links.push((out, destination.join(target)));
            continue;
        }
        let size = entry.size();
        total = total
            .checked_add(size)
            .ok_or_else(|| invalid("Runtime archive size overflow."))?;
        if total > EXTRACT_MAX {
            return Err(invalid("Runtime archive expands beyond the allowed size."));
        }
        if let Some(parent) = out.parent() {
            fs::create_dir_all(parent)?;
        }
        let mut output = OpenOptions::new().write(true).create_new(true).open(&out)?;
        let copied = copy_runtime_file(&mut entry, &mut output, cancel)?;
        if copied != size {
            return Err(invalid("Runtime archive entry had an unexpected size."));
        }
        output.sync_all()?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let executable = entry.header().mode().unwrap_or(0) & 0o111 != 0;
            fs::set_permissions(
                &out,
                fs::Permissions::from_mode(if executable { 0o755 } else { 0o644 }),
            )?;
        }
    }
    let mut pending = pending_links;
    while !pending.is_empty() {
        let before = pending.len();
        let mut next = Vec::new();
        for (out, source) in pending {
            let Ok(metadata) = fs::symlink_metadata(&source) else {
                next.push((out, source));
                continue;
            };
            if !metadata.file_type().is_file() {
                return Err(invalid(
                    "Runtime archive link target is not a regular file.",
                ));
            }
            total = total
                .checked_add(metadata.len())
                .ok_or_else(|| invalid("Runtime archive size overflow."))?;
            if total > EXTRACT_MAX {
                return Err(invalid("Runtime archive expands beyond the allowed size."));
            }
            if let Some(parent) = out.parent() {
                fs::create_dir_all(parent)?;
            }
            check_cancelled(cancel)?;
            let mode = fs::metadata(&source)?.permissions();
            let mut output = OpenOptions::new().write(true).create_new(true).open(&out)?;
            copy_runtime_file(&mut File::open(source)?, &mut output, cancel)?;
            fs::set_permissions(&out, mode)?;
            output.sync_all()?;
        }
        if next.len() == before {
            return Err(invalid("Runtime archive link target is missing or cyclic."));
        }
        pending = next;
    }
    Ok(())
}

fn safe_tar_link_target(entry: &Path, target: &Path, hard_link: bool) -> io::Result<PathBuf> {
    if target.is_absolute() {
        return Err(invalid("Runtime archive contains an absolute link."));
    }
    let mut resolved = if hard_link {
        PathBuf::new()
    } else {
        entry
            .parent()
            .unwrap_or_else(|| Path::new(""))
            .to_path_buf()
    };
    for component in target.components() {
        match component {
            Component::Normal(part) => resolved.push(part),
            Component::CurDir => {}
            Component::ParentDir => {
                if !resolved.pop() {
                    return Err(invalid("Runtime archive link escapes its root."));
                }
            }
            _ => return Err(invalid("Runtime archive contains an unsafe link.")),
        }
    }
    validate_relative(&resolved)?;
    Ok(resolved)
}

#[derive(serde::Serialize, Deserialize)]
struct ActiveRecord {
    revision: u64,
    version: String,
    directory: String,
    entry: PathBuf,
}
fn read_active(component: &Path) -> io::Result<Option<ActiveRecord>> {
    let path = component.join("active.json");
    match fs::read(&path) {
        Ok(b) => {
            let r: ActiveRecord = serde_json::from_slice(&b)
                .map_err(|_| invalid("The active runtime record is damaged."))?;
            if !matches!(
                Path::new(&r.directory).components().next(),
                Some(Component::Normal(_))
            ) || r.directory.contains('/')
                || r.directory.contains('\\')
            {
                return Err(invalid("The active runtime record is invalid."));
            }
            validate_relative(&r.entry)?;
            Ok(Some(r))
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}
fn write_active(component: &Path, record: &ActiveRecord) -> io::Result<()> {
    let bytes = serde_json::to_vec(record)
        .map_err(|_| io::Error::other("Could not write runtime activation record."))?;
    let mut tmp = TempBuilder::new()
        .prefix(".active-")
        .tempfile_in(component)?;
    tmp.write_all(&bytes)?;
    tmp.as_file().sync_all()?;
    let temp_path = tmp.into_temp_path();
    let destination = component.join("active.json");
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        use windows_sys::Win32::Storage::FileSystem::{
            MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH, MoveFileExW,
        };
        let from: Vec<u16> = temp_path.as_os_str().encode_wide().chain(Some(0)).collect();
        let to: Vec<u16> = destination
            .as_os_str()
            .encode_wide()
            .chain(Some(0))
            .collect();
        let ok = unsafe {
            MoveFileExW(
                from.as_ptr(),
                to.as_ptr(),
                MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
            )
        };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
    }
    #[cfg(not(windows))]
    {
        fs::rename(&temp_path, &destination)?;
    }
    Ok(())
}
#[derive(serde::Serialize, Deserialize)]
struct VersionMetadata {
    revision: u64,
    version: String,
    entry: PathBuf,
    #[serde(default)]
    assets: BTreeMap<String, String>,
    #[serde(default)]
    payload: Option<BTreeMap<PathBuf, String>>,
}
fn is_windows_executable(path: &Path) -> bool {
    path.extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("exe"))
}

// Windows can display a blocking loader dialog before a health probe gets control.
// Check the sidecars recorded at install time without rehashing large GPU libraries
// on every lookup. Staging and reuse still verify the complete payload.
fn check_sibling_dlls(base: &Path, meta: &VersionMetadata) -> io::Result<()> {
    if !is_windows_executable(&meta.entry) {
        return Ok(());
    }
    validate_relative(&meta.entry)?;
    let payload = meta
        .payload
        .as_ref()
        .filter(|files| files.contains_key(&meta.entry))
        .ok_or_else(|| invalid("Missing runtime file inventory. Reinstall this engine."))?;
    for relative in payload.keys().filter(|path| {
        path.parent() == meta.entry.parent()
            && path
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("dll"))
    }) {
        validate_relative(relative)?;
        let file = fs::symlink_metadata(base.join(relative)).map_err(|_| {
            invalid("A required runtime library is missing. Reinstall this engine.")
        })?;
        if !file.is_file() || file.len() == 0 {
            return Err(invalid(
                "A required runtime library is damaged. Reinstall this engine.",
            ));
        }
    }
    Ok(())
}

fn read_version_metadata(dir: &Path) -> io::Result<VersionMetadata> {
    serde_json::from_slice(&fs::read(dir.join(".runtime.json"))?)
        .map_err(|_| invalid("The installed runtime metadata is damaged."))
}
struct VersionDirectory {
    path: PathBuf,
    name: String,
}
fn payload_digests(root: &Path, cancel: &AtomicBool) -> io::Result<BTreeMap<PathBuf, String>> {
    let mut result = BTreeMap::new();
    let mut directories = vec![root.to_owned()];
    let mut buffer = [0; 64 * 1024];
    while let Some(directory) = directories.pop() {
        for entry in fs::read_dir(directory)? {
            check_cancelled(cancel)?;
            let entry = entry?;
            let path = entry.path();
            let relative = path.strip_prefix(root).map_err(io::Error::other)?;
            if relative == Path::new(".runtime.json") {
                continue;
            }
            let kind = entry.file_type()?;
            if kind.is_dir() {
                directories.push(path);
                continue;
            }
            if !kind.is_file() {
                return Err(invalid("The runtime contains an unsupported file type."));
            }
            let mut file = File::open(&path)?;
            let mut hash = Sha256::new();
            loop {
                check_cancelled(cancel)?;
                let count = file.read(&mut buffer)?;
                if count == 0 {
                    break;
                }
                hash.update(&buffer[..count]);
            }
            result.insert(relative.to_owned(), hex::encode(hash.finalize()));
        }
    }
    Ok(result)
}

fn find_matching_version(
    component: &Path,
    revision: u64,
    version: &str,
    entry: &Path,
    assets: &BTreeMap<String, String>,
    cancel: &AtomicBool,
) -> io::Result<Option<VersionDirectory>> {
    let versions = component.join("versions");
    let read = match fs::read_dir(versions) {
        Ok(v) => v,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    for item in read {
        let item = item?;
        if !item.file_type()?.is_dir() {
            continue;
        }
        let path = item.path();
        let Ok(meta) = read_version_metadata(&path) else {
            continue;
        };
        if meta.revision == revision
            && meta.version == version
            && meta.entry == entry
            && &meta.assets == assets
            && let Some(expected) = &meta.payload
            && expected.contains_key(entry)
            && payload_digests(&path, cancel).is_ok_and(|actual| &actual == expected)
        {
            return Ok(Some(VersionDirectory {
                path,
                name: item.file_name().to_string_lossy().into_owned(),
            }));
        }
    }
    check_cancelled(cancel)?;
    Ok(None)
}
fn staging_suffix(path: &Path) -> String {
    path.file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("candidate")
        .trim_start_matches(".stage-")
        .to_owned()
}
fn write_version_metadata(dir: &Path, meta: &VersionMetadata) -> io::Result<()> {
    let path = dir.join(".runtime.json");
    if path.exists() {
        return Err(invalid(
            "The runtime recipe reserved metadata path already exists.",
        ));
    }
    validate_relative(&meta.entry)?;
    let bytes = serde_json::to_vec(meta)
        .map_err(|_| io::Error::other("Could not write runtime metadata."))?;
    let mut f = OpenOptions::new().write(true).create_new(true).open(path)?;
    f.write_all(&bytes)?;
    f.sync_all()
}

struct ComponentLock {
    _file: File,
}
impl ComponentLock {
    fn acquire(component: &Path, cancel: &AtomicBool) -> io::Result<Self> {
        let path = component.join(".install.lock");
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(path)?;
        let start = Instant::now();
        loop {
            check_cancelled(cancel)?;
            match file.try_lock() {
                Ok(()) => return Ok(Self { _file: file }),
                Err(std::fs::TryLockError::WouldBlock) if start.elapsed() < LOCK_WAIT => {
                    thread::sleep(Duration::from_millis(100))
                }
                Err(std::fs::TryLockError::WouldBlock) => {
                    return Err(io::Error::other(
                        "Another runtime installation is still active.",
                    ));
                }
                Err(std::fs::TryLockError::Error(e)) => return Err(e),
            }
        }
    }
}
fn validate_id(id: &str) -> io::Result<&str> {
    if id.is_empty()
        || id.len() > 64
        || !id
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
    {
        return Err(invalid("The runtime component ID is invalid."));
    }
    Ok(id)
}
fn validate_relative(p: &Path) -> io::Result<()> {
    if p.as_os_str().is_empty() || p.components().any(|c| !matches!(c, Component::Normal(_))) {
        return Err(invalid("The runtime entry path is unsafe."));
    }
    Ok(())
}
fn ensure_regular_file(p: &Path) -> io::Result<()> {
    let m = fs::symlink_metadata(p).map_err(|e| {
        io::Error::new(
            e.kind(),
            format!("Runtime entrypoint is unavailable at {}: {e}", p.display()),
        )
    })?;
    if !m.file_type().is_file() {
        return Err(invalid("The runtime entrypoint is not a regular file."));
    }
    Ok(())
}
fn safe_segment(v: &str) -> String {
    let s: String = v
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_') {
                c
            } else {
                '_'
            }
        })
        .take(100)
        .collect();
    if s.is_empty() { "version".into() } else { s }
}
fn invalid(s: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, s)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Read;

    #[test]
    fn arm64_recipes_use_native_cpu_archives() {
        for (platform, assistant, speech, entry) in [
            (
                RuntimePlatform::WindowsAarch64,
                "llama-b13019-bin-win-cpu-arm64.zip",
                "whisper-bin-win-cpu-arm64.zip",
                "Release/whisper-cli.exe",
            ),
            (
                RuntimePlatform::LinuxAarch64,
                "llama-b13019-bin-ubuntu-arm64.tar.gz",
                "whisper-bin-ubuntu-arm64.tar.gz",
                "whisper-bin-ubuntu-arm64/whisper-cli",
            ),
        ] {
            let llama = asset_spec("assistant-cpu", platform).unwrap();
            assert_eq!(llama.assets_for("b13019"), [assistant]);
            let whisper = asset_spec("speech-cpu", platform).unwrap();
            assert_eq!(whisper.assets_for("b5907"), [speech]);
            assert_eq!(whisper.entry_for("b5907"), Some(PathBuf::from(entry)));
            assert!(asset_spec("speech-cuda", platform).is_none());
            assert!(asset_spec("speech-fastflowlm", platform).is_none());
        }
    }

    #[test]
    fn hexagon_packs_require_the_dedicated_arm64_channel() {
        for component in ["speech", "assistant"] {
            let id = format!("{component}-hexagon");
            assert!(asset_spec(&id, RuntimePlatform::WindowsX86_64).is_none());
            assert!(asset_spec(&id, RuntimePlatform::LinuxAarch64).is_none());
            let recipe = asset_spec(&id, RuntimePlatform::WindowsAarch64).unwrap();
            assert_eq!(recipe.repo, "sonafolio-runtimes");
            assert!(recipe.assets_for("runtime-speakers-v1-1001").is_empty());
            assert!(recipe.assets_for("runtime-hexagon-v1-0").is_empty());
            assert_eq!(
                recipe.assets_for("runtime-hexagon-v1-1"),
                vec![format!("sonafolio-{component}-hexagon-windows-arm64.zip")]
            );
        }
    }

    #[test]
    fn adreno_archives_only_target_windows_arm64() {
        for (id, tag, asset, entry) in [
            (
                "assistant-opencl",
                "b13418",
                "llama-b13418-bin-win-opencl-adreno-arm64.zip",
                "llama-server.exe",
            ),
            (
                "speech-opencl",
                "b5907",
                "whisper-bin-win-opencl-adreno-arm64.zip",
                "Release/whisper-cli.exe",
            ),
        ] {
            let spec = asset_spec(id, RuntimePlatform::WindowsAarch64).unwrap();
            assert_eq!(spec.assets_for(tag), [asset]);
            assert_eq!(spec.entry_for(tag), Some(PathBuf::from(entry)));
            assert!(asset_spec(id, RuntimePlatform::WindowsX86_64).is_none());
            assert!(asset_spec(id, RuntimePlatform::LinuxAarch64).is_none());
        }
    }

    #[test]
    fn arm64_media_recipes_exclude_x64_assets() {
        let version = "n9.1-15-gf808c539ae";
        for (platform, native, other) in [
            (
                RuntimePlatform::WindowsAarch64,
                "winarm64-lgpl-shared-9.1.zip",
                "win64-lgpl-shared-9.1.zip",
            ),
            (
                RuntimePlatform::LinuxAarch64,
                "linuxarm64-lgpl-9.1.tar.xz",
                "linux64-lgpl-9.1.tar.xz",
            ),
        ] {
            let spec = asset_spec("media-ffmpeg", platform).unwrap();
            assert!(spec.matches_asset(&format!("ffmpeg-{version}-{native}")));
            assert!(!spec.matches_asset(&format!("ffmpeg-{version}-{other}")));
            assert!(spec.entry_for(version).is_some());
        }
    }

    #[test]
    fn mac_runtime_packs_bind_component_platform_tag_and_repository() {
        let version = "runtime-macos-v1-42";
        let platform = RuntimePlatform::MacosAarch64;
        let spec = asset_spec("speech-metal", platform).unwrap();
        assert_eq!(spec.revision_for(version), Some(42));
        assert!(spec.assets_for("v1.0.0").is_empty());
        assert!(asset_spec("speech-metal", RuntimePlatform::LinuxX86_64).is_none());
        let name = "sonafolio-speech-metal-macos-arm64.tar.gz";
        assert_eq!(spec.assets_for(version), [name]);
        let mut update = RuntimeUpdate {
            speaker_sdk_version: None,
            id: "speech-metal".into(),
            revision: 42,
            version: version.into(),
            platform,
            owner: spec.owner,
            repo: spec.repo,
            bytes: 42,
            assets: vec![ArchivePin {
                id: 21,
                name: name.into(),
                url: Url::parse(&format!(
                    "https://github.com/acourtiol/sonafolio/releases/download/{version}/{name}"
                ))
                .unwrap(),
                size: 42,
                sha256: [0; 32],
            }],
            entry: "bin/whisper-cli".into(),
        };
        assert!(validate_update(&update).is_err());
        update.assets[0].url.set_path(&format!(
            "/acourtiol/{PACK_REPO}/releases/download/{version}/{name}"
        ));
        assert!(validate_update(&update).is_ok());
        update.assets[0].url.set_path(&format!(
            "/other/sonafolio/releases/download/{version}/{name}"
        ));
        assert!(validate_update(&update).is_err());
    }

    #[test]
    fn speaker_sdk_version_only_accepts_a_numeric_publisher_tag() {
        assert_eq!(
            speaker_sdk_version("description\nSherpa-ONNX: 2.0.3\n"),
            Some("2.0.3")
        );
        for malformed in [
            "no version",
            "Sherpa-ONNX: ../../other",
            "Sherpa-ONNX: 2.0.3-beta",
        ] {
            assert_eq!(speaker_sdk_version(malformed), None);
        }
    }

    #[test]
    fn speaker_packs_require_their_channel_and_exact_platform_archive() {
        for (platform, key, entry) in [
            (
                RuntimePlatform::LinuxX86_64,
                "linux-x64",
                "sonafolio-speaker-helper",
            ),
            (
                RuntimePlatform::LinuxAarch64,
                "linux-arm64",
                "sonafolio-speaker-helper",
            ),
            (
                RuntimePlatform::WindowsX86_64,
                "windows-x64",
                "sonafolio-speaker-helper.exe",
            ),
            (
                RuntimePlatform::WindowsAarch64,
                "windows-arm64",
                "sonafolio-speaker-helper.exe",
            ),
            (
                RuntimePlatform::MacosAarch64,
                "macos-arm64",
                "sonafolio-speaker-helper",
            ),
        ] {
            let spec = asset_spec("speakers-pack", platform).unwrap();
            let version = "runtime-speakers-v1-12";
            assert_eq!(spec.revision_for(version), Some(12));
            assert!(spec.assets_for("runtime-macos-v1-12").is_empty());
            assert_eq!(
                spec.assets_for(version),
                [format!("sonafolio-speakers-v1-{key}.tar.gz")]
            );
            assert_eq!(spec.entry_for(version), Some(Path::new("bin").join(entry)));
        }
    }

    #[test]
    fn missing_whisper_dll_blocks_resolution_and_rollback_before_probe() {
        let root = tempfile::tempdir().unwrap();
        let id = "speech-cpu";
        let install = |revision| {
            stage_recipe(
                root.path(),
                id,
                revision,
                &format!("b{revision}"),
                Path::new("Release/whisper-cli.exe"),
                &AtomicBool::new(false),
                |dir| {
                    let bin = dir.join("Release");
                    fs::create_dir(&bin)?;
                    fs::write(bin.join("ggml.dll"), b"ggml")?;
                    fs::write(bin.join("whisper-cli.exe"), b"cli")
                },
                |_| Ok(()),
            )
            .unwrap()
        };
        let cli = install(1);
        assert_eq!(latest_path(root.path(), id).unwrap().as_ref(), Some(&cli));
        let dll = cli.with_file_name("ggml.dll");
        fs::write(&dll, b"").unwrap();
        assert!(latest_path(root.path(), id).is_err());
        fs::remove_file(&dll).unwrap();
        assert!(latest_path(root.path(), id).is_err());
        let next = install(2);
        assert!(previous_revision(root.path(), id).unwrap().is_none());
        assert!(
            rollback(root.path(), id, 1, |_| panic!(
                "incomplete runtime launched"
            ))
            .is_err()
        );
        assert_eq!(latest_path(root.path(), id).unwrap(), Some(next));
    }

    #[test]
    fn recipe_activation_is_transactional_and_rollback_keeps_old_revision() {
        let temp = tempfile::tempdir().unwrap();
        let cancel = AtomicBool::new(false);
        let first = stage_recipe(
            temp.path(),
            "speakers",
            1,
            "1.0",
            Path::new("lib/helper.dll"),
            &cancel,
            |dir| {
                fs::create_dir_all(dir.join("lib"))?;
                fs::write(dir.join("lib/helper.dll"), b"known-good")
            },
            |exe| {
                assert_eq!(fs::read(exe)?, b"known-good");
                Ok(())
            },
        )
        .unwrap();
        assert!(first.is_absolute());
        assert!(active_bytes(temp.path(), "speakers").unwrap() > 0);
        assert!(retire(temp.path(), "speakers", 2, |_| panic!("stale revision")).is_err());
        assert!(
            retire(temp.path(), "speakers", 1, |_| Err(io::Error::other(
                "Trash unavailable"
            )))
            .is_err()
        );
        assert_eq!(
            active_version(temp.path(), "speakers").unwrap(),
            Some((1, "1.0".into()))
        );
        let failed = stage_recipe(
            temp.path(),
            "speakers",
            2,
            "2.0",
            Path::new("lib/helper.dll"),
            &cancel,
            |dir| {
                fs::create_dir_all(dir.join("lib"))?;
                fs::write(dir.join("lib/helper.dll"), b"bad")
            },
            |_| Err(io::Error::other("probe failed")),
        );
        assert!(failed.is_err());
        assert_eq!(
            fs::read(latest_path(temp.path(), "speakers").unwrap().unwrap()).unwrap(),
            b"known-good"
        );
        stage_recipe(
            temp.path(),
            "speakers",
            2,
            "2.0",
            Path::new("lib/helper.dll"),
            &cancel,
            |dir| {
                fs::create_dir_all(dir.join("lib"))?;
                fs::write(dir.join("lib/helper.dll"), b"new-good")
            },
            |_| Ok(()),
        )
        .unwrap();
        assert_eq!(
            active_version(temp.path(), "speakers").unwrap(),
            Some((2, "2.0".into()))
        );
        assert_eq!(
            previous_revision(temp.path(), "speakers").unwrap(),
            Some((1, "1.0".into()))
        );
        assert!(
            stage_recipe(
                temp.path(),
                "speakers",
                1,
                "downgrade",
                Path::new("lib/helper.dll"),
                &cancel,
                |dir| {
                    fs::create_dir_all(dir.join("lib"))?;
                    fs::write(dir.join("lib/helper.dll"), b"old")
                },
                |_| Ok(())
            )
            .is_err()
        );
        rollback(temp.path(), "speakers", 1, |_| Ok(())).unwrap();
        assert_eq!(
            fs::read(latest_path(temp.path(), "speakers").unwrap().unwrap()).unwrap(),
            b"known-good"
        );
    }

    #[test]
    fn installed_path_failure_keeps_the_known_good_runtime_active() {
        let temp = tempfile::tempdir().unwrap();
        let cancel = AtomicBool::new(false);
        let entry = Path::new("helper");
        let install = |revision, health| {
            stage_recipe(
                temp.path(),
                "speakers",
                revision,
                &format!("{revision}.0"),
                entry,
                &cancel,
                |dir| fs::write(dir.join(entry), [revision as u8]),
                health,
            )
        };
        let good = install(1, (|_: &Path| Ok(())) as fn(&Path) -> io::Result<()>).unwrap();
        let error = install(2, |path: &Path| {
            if path
                .parent()
                .unwrap()
                .parent()
                .unwrap()
                .ends_with("versions")
            {
                return Err(io::Error::other("missing installed sidecar"));
            }
            Ok(())
        })
        .unwrap_err();
        assert_eq!(error.to_string(), "missing installed sidecar");
        assert_eq!(latest_path(temp.path(), "speakers").unwrap(), Some(good));
        assert_eq!(
            active_version(temp.path(), "speakers").unwrap().unwrap().0,
            1
        );
    }

    #[test]
    fn recipe_rejects_unsafe_ids_and_entrypaths() {
        let temp = tempfile::tempdir().unwrap();
        let cancel = AtomicBool::new(false);
        assert!(
            stage_recipe(
                temp.path(),
                "../escape",
                1,
                "x",
                Path::new("run"),
                &cancel,
                |_| Ok(()),
                |_| Ok(())
            )
            .is_err()
        );
        assert!(
            stage_recipe(
                temp.path(),
                "speakers",
                1,
                "x",
                Path::new("../escape"),
                &cancel,
                |_| Ok(()),
                |_| Ok(())
            )
            .is_err()
        );
    }

    #[test]
    fn publisher_selection_is_backend_specific_and_revision_gated() {
        let platform = RuntimePlatform::WindowsX86_64;
        assert_eq!(
            github_revision_for_version("assistant-vulkan", platform, "b10220"),
            None
        );
        assert!(github_revision_for_version("assistant-vulkan", platform, "b10221").is_some());
        let spec = asset_spec("media-ffmpeg", platform).unwrap();
        assert!(spec.matches_asset("ffmpeg-n9.1-7-gb19b76de55-win64-lgpl-shared-9.1.zip"));
        assert!(!spec.matches_asset("ffmpeg-n9.1-latest-win64-gpl-shared-9.1.zip"));
        assert!(!spec.matches_asset("ffmpeg-n9.1-7-gb19b76de55-win64-gpl-shared-9.1.zip"));
        assert_eq!(
            github_packaged_baseline("media-ffmpeg", platform),
            Some(895_798_005)
        );
    }

    #[test]
    fn assistant_cuda_updates_stay_on_the_qualified_cuda_124_family() {
        let platform = RuntimePlatform::WindowsX86_64;
        let spec = asset_spec("assistant-cuda", platform).unwrap();
        for tag in ["b12963", "b12966"] {
            let assets = spec.assets_for(tag);
            assert_eq!(
                assets,
                [
                    format!("llama-{tag}-bin-win-cuda-12.4-x64.zip"),
                    "cudart-llama-bin-win-cuda-12.4-x64.zip".to_owned(),
                ]
            );
            assert!(assets.iter().all(|asset| !asset.contains("13.5")));
        }
        assert_eq!(
            spec.assets_for("b12963")[0],
            "llama-b12963-bin-win-cuda-12.4-x64.zip"
        );
        assert_eq!(
            github_revision_for_version("assistant-cuda", platform, "b12963"),
            Some(1_000_000_012_963)
        );
    }

    #[test]
    fn assistant_cuda_baseline_archives_match_the_qualified_legacy_pins() {
        // GitHub release API values for the already-qualified b12963 Windows CUDA 12.4 pair.
        // The runtime's first-install package pins these same archive sizes and hashes.
        let official = [
            (
                "llama-b12963-bin-win-cuda-12.4-x64.zip",
                375_547_382,
                "sha256:b7e719aa92a68fd79910b9f4b5b2bf5950e6337a3fb8b8235ed80875a2a57b93",
            ),
            (
                "cudart-llama-bin-win-cuda-12.4-x64.zip",
                391_443_627,
                "sha256:8c79a9b226de4b3cacfd1f83d24f962d0773be79f1e7b75c6af4ded7e32ae1d6",
            ),
        ];
        let spec = asset_spec("assistant-cuda", RuntimePlatform::WindowsX86_64).unwrap();
        assert_eq!(
            spec.assets_for("b12963"),
            official.map(|(name, _, _)| name.to_owned())
        );
        for (_, size, digest) in official {
            assert!(size > 0 && size <= ASSET_MAX);
            assert!(parse_digest(digest).is_some());
        }
    }

    #[test]
    fn speech_cuda_packages_keep_their_platform_specific_format() {
        let windows = RuntimePlatform::WindowsX86_64;
        assert!(github_supported_components(windows).contains(&"speech-cuda"));
        let linux = RuntimePlatform::LinuxX86_64;
        assert!(github_supported_components(linux).contains(&"speech-cuda"));
        let linux_spec = asset_spec("speech-cuda", linux).unwrap();
        assert_eq!(
            linux_spec.assets_for("v1.9.6-unsloth.8"),
            ["whisper-v1.9.6-unsloth.8-linux-x64-slim.tar.gz"]
        );
        assert_eq!(
            linux_spec.entry_for("v1.9.6-unsloth.8").unwrap(),
            PathBuf::from("whisper-server")
        );
        assert_eq!(
            github_revision_for_version("speech-cuda", windows, "b5907"),
            Some(5907)
        );
        assert_eq!(
            github_revision_for_version("speech-cuda", windows, "v1.9.6"),
            None
        );
        assert_eq!(
            github_revision_for_version("speech-cuda", windows, "b0"),
            None
        );
        let spec = asset_spec("speech-cuda", windows).unwrap();
        assert_eq!(
            spec.assets_for("b5907"),
            ["whisper-bin-win-cuda-12.4.0-x64.zip"]
        );
        assert_eq!(
            spec.entry_for("b5907").unwrap(),
            PathBuf::from("Release/whisper-cli.exe")
        );
    }

    #[test]
    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    #[ignore = "downloads real Linux publisher packages over HTTPS"]
    fn linux_publisher_install_smoke() {
        let temporary = tempfile::tempdir().unwrap();
        let root = std::env::var_os("SONAFOLIO_TEST_RUNTIME_OUTPUT")
            .map(PathBuf::from)
            .unwrap_or_else(|| temporary.path().to_path_buf());
        let cancel = AtomicBool::new(false);
        let components = std::env::var("SONAFOLIO_TEST_LINUX_RUNTIMES").unwrap_or_else(|_| {
            [
                "speech-vulkan",
                "speech-cuda",
                "speech-rocm-gfx1150",
                "assistant-vulkan",
                "assistant-cuda",
                "assistant-rocm",
                "speech-fastflowlm",
                "media-ffmpeg",
            ]
            .join(",")
        });
        for id in components.split(',') {
            let platform = RuntimePlatform::LinuxX86_64;
            let update = GithubRuntimeProvider
                .discover(platform, id, None, &cancel)
                .unwrap()
                .unwrap_or_else(|| panic!("missing current Linux package for {id}"));
            let active = GithubRuntimeProvider
                .install(&root, &update, &cancel, |path| {
                    let argument = match id {
                        "media-ffmpeg" => "-version",
                        "speech-fastflowlm" => "--version",
                        _ => "--help",
                    };
                    let output = std::process::Command::new(path)
                        .current_dir(
                            path.parent()
                                .ok_or_else(|| io::Error::other("Missing runtime directory"))?,
                        )
                        .arg(argument)
                        .env_remove("SONAFOLIO_RUNTIME_RESOLVER_TOKEN")
                        .env("FLM_DISABLE_UPDATE_CHECK", "1")
                        .output()?;
                    if !output.status.success() {
                        return Err(io::Error::other(format!(
                            "{id} could not load ({}): {} {}",
                            output.status,
                            String::from_utf8_lossy(
                                &output.stderr[..output.stderr.len().min(1024)]
                            ),
                            String::from_utf8_lossy(
                                &output.stdout[..output.stdout.len().min(1024)]
                            )
                        )));
                    }
                    if id == "media-ffmpeg" {
                        let output = std::process::Command::new(path.with_file_name("ffprobe"))
                            .arg("-version")
                            .output()?;
                        if !output.status.success() {
                            return Err(io::Error::other("FFprobe could not load."));
                        }
                    }
                    Ok(())
                })
                .unwrap_or_else(|error| panic!("{id} package install: {error}"));
            assert_eq!(latest_path(&root, id).unwrap().as_ref(), Some(&active));
            println!("{id} {} staged and loaded", update.version());
        }
    }

    #[test]
    fn retry_recovers_verified_orphan_without_replacing_its_directory() {
        let temp = tempfile::tempdir().unwrap();
        let component = temp.path().join("speakers");
        let orphan = component.join("versions/3-3.0-interrupted");
        fs::create_dir_all(&orphan).unwrap();
        fs::write(orphan.join("helper"), b"healthy staged image").unwrap();
        write_version_metadata(
            &orphan,
            &VersionMetadata {
                revision: 3,
                version: "3.0".into(),
                entry: PathBuf::from("helper"),
                assets: BTreeMap::new(),
                payload: Some(payload_digests(&orphan, &AtomicBool::new(false)).unwrap()),
            },
        )
        .unwrap();
        let cancel = AtomicBool::new(false);
        let path = stage_recipe(
            temp.path(),
            "speakers",
            3,
            "3.0",
            Path::new("helper"),
            &cancel,
            |_| panic!("a verified orphan should be reused"),
            |exe| {
                assert_eq!(fs::read(exe)?, b"healthy staged image");
                Ok(())
            },
        )
        .unwrap();
        assert_eq!(path, orphan.join("helper"));
        assert_eq!(
            active_version(temp.path(), "speakers").unwrap(),
            Some((3, "3.0".into()))
        );
    }

    #[test]
    fn invalid_orphan_is_restaged_without_replacing_the_active_runtime_on_failure() {
        let temp = tempfile::tempdir().unwrap();
        let cancel = AtomicBool::new(false);
        let entry = Path::new("helper");
        let active = stage_recipe(
            temp.path(),
            "speakers",
            1,
            "1.0",
            entry,
            &cancel,
            |dir| fs::write(dir.join(entry), b"known-good"),
            |_| Ok(()),
        )
        .unwrap();

        let orphan = temp.path().join("speakers/versions/2-interrupted");
        fs::create_dir_all(&orphan).unwrap();
        fs::write(orphan.join(entry), b"verified").unwrap();
        write_version_metadata(
            &orphan,
            &VersionMetadata {
                revision: 2,
                version: "2.0".into(),
                entry: entry.to_owned(),
                assets: BTreeMap::new(),
                payload: Some(payload_digests(&orphan, &cancel).unwrap()),
            },
        )
        .unwrap();
        fs::write(orphan.join(entry), b"corrupted").unwrap();

        let error = stage_recipe(
            temp.path(),
            "speakers",
            2,
            "2.0",
            entry,
            &cancel,
            |dir| fs::write(dir.join(entry), b"fresh"),
            |path| {
                assert_eq!(fs::read(path)?, b"fresh");
                Err(io::Error::other("health check failed"))
            },
        )
        .unwrap_err();
        assert_eq!(error.to_string(), "health check failed");
        assert_eq!(latest_path(temp.path(), "speakers").unwrap(), Some(active));
    }

    #[test]
    fn pruning_keeps_active_and_previous_managed_revision_only() {
        let temp = tempfile::tempdir().unwrap();
        let cancel = AtomicBool::new(false);
        for revision in 1..=3 {
            let version = format!("{revision}.0");
            stage_recipe(
                temp.path(),
                "media-ffmpeg",
                revision,
                &version,
                Path::new("bin/ffmpeg.exe"),
                &cancel,
                |dir| {
                    fs::create_dir_all(dir.join("bin"))?;
                    fs::write(dir.join("bin/ffmpeg.exe"), b"MZ")
                },
                |_| Ok(()),
            )
            .unwrap();
        }
        assert_eq!(
            prune_obsolete_versions(temp.path(), "media-ffmpeg", Duration::ZERO).unwrap(),
            1
        );
        assert_eq!(
            active_version(temp.path(), "media-ffmpeg").unwrap(),
            Some((3, "3.0".into()))
        );
        assert_eq!(
            previous_revision(temp.path(), "media-ffmpeg").unwrap(),
            Some((2, "2.0".into()))
        );
        assert_eq!(
            fs::read_dir(temp.path().join("media-ffmpeg/versions"))
                .unwrap()
                .count(),
            2
        );
    }

    #[test]
    fn archive_validation_rejects_digest_mismatch_and_zip_traversal() {
        assert!(archive_digest_matches(
            3,
            3,
            Sha256::digest(b"zip").into(),
            Sha256::digest(b"zip").into()
        ));
        assert!(!archive_digest_matches(
            3,
            4,
            Sha256::digest(b"bad").into(),
            Sha256::digest(b"zip").into()
        ));
        let temp = tempfile::tempdir().unwrap();
        let archive = temp.path().join("unsafe.zip");
        let file = File::create(&archive).unwrap();
        let mut writer = zip::ZipWriter::new(file);
        writer
            .start_file("../escape.txt", zip::write::SimpleFileOptions::default())
            .unwrap();
        writer.write_all(b"escape").unwrap();
        writer.finish().unwrap();
        assert!(
            extract_archive(&archive, temp.path(), "unsafe.zip", &AtomicBool::new(false)).is_err()
        );
        assert!(!temp.path().parent().unwrap().join("escape.txt").exists());
    }

    /// Full anonymous GitHub API and release-asset qualification. This uses no account data;
    /// run explicitly with `cargo test -p sonafolio-app-updates -- --ignored`.
    #[test]
    #[ignore = "downloads a public upstream Windows runtime archive"]
    fn online_llama_vulkan_windows_asset_qualification() {
        let temp = tempfile::tempdir().unwrap();
        let cancel = AtomicBool::new(false);
        let baseline = github_revision_for_version(
            "assistant-vulkan",
            RuntimePlatform::WindowsX86_64,
            "b10221",
        )
        .unwrap();
        let update = GithubRuntimeProvider
            .discover(
                RuntimePlatform::WindowsX86_64,
                "assistant-vulkan",
                Some(baseline),
                &cancel,
            )
            .unwrap()
            .expect("supported llama.cpp b-build with a digest-pinned Vulkan archive");
        assert_eq!(update.owner, "ggml-org");
        assert_eq!(update.repo, "llama.cpp");
        assert!(update.revision() > baseline);
        assert!(
            update
                .version()
                .strip_prefix('b')
                .and_then(|v| v.parse::<u64>().ok())
                .is_some_and(|v| v >= 10221)
        );
        let entry = GithubRuntimeProvider
            .install(temp.path(), &update, &cancel, |exe| {
                assert!(exe.file_name().unwrap() == "llama-server.exe");
                assert!(fs::metadata(exe)?.len() > 4 * 1024);
                assert!(
                    exe.parent()
                        .unwrap()
                        .join("llama-server-impl.dll")
                        .is_file()
                );
                assert!(exe.parent().unwrap().join("ggml-vulkan.dll").is_file());
                Ok(())
            })
            .unwrap();
        assert_eq!(
            latest_path(temp.path(), "assistant-vulkan")
                .unwrap()
                .unwrap(),
            entry
        );
        assert_eq!(
            active_version(temp.path(), "assistant-vulkan").unwrap(),
            Some((update.revision, update.version().to_owned()))
        );
    }

    #[test]
    #[ignore = "downloads a public upstream macOS runtime archive"]
    fn online_llama_metal_macos_asset_qualification() {
        let temp = tempfile::tempdir().unwrap();
        let cancel = AtomicBool::new(false);
        let baseline =
            github_revision_for_version("assistant-metal", RuntimePlatform::MacosAarch64, "b10221")
                .unwrap();
        let update = GithubRuntimeProvider
            .discover(
                RuntimePlatform::MacosAarch64,
                "assistant-metal",
                Some(baseline),
                &cancel,
            )
            .unwrap()
            .expect("supported llama.cpp macOS arm64 archive");
        assert!(update.revision() > baseline);
        let entry = GithubRuntimeProvider
            .install(temp.path(), &update, &cancel, |exe| {
                assert_eq!(exe.file_name().unwrap(), "llama-server");
                assert!(fs::metadata(exe)?.len() > 4 * 1024);
                assert!(
                    exe.parent()
                        .unwrap()
                        .join("libllama-server-impl.dylib")
                        .is_file()
                );
                Ok(())
            })
            .unwrap();
        assert_eq!(
            latest_path(temp.path(), "assistant-metal")
                .unwrap()
                .unwrap(),
            entry
        );
    }

    #[test]
    #[ignore = "downloads a public upstream Windows LGPL FFmpeg archive"]
    fn online_ffmpeg_lgpl_asset_qualification() {
        let temp = tempfile::tempdir().unwrap();
        let cancel = AtomicBool::new(false);
        // Exercise upgrading a previous install even when the packaged build is current.
        let baseline = 827_170_404;
        let update = GithubRuntimeProvider
            .discover(
                RuntimePlatform::WindowsX86_64,
                "media-ffmpeg",
                Some(baseline),
                &cancel,
            )
            .unwrap()
            .expect("newer BtbN n9.1 LGPL shared Windows release with publisher digest");
        assert!(update.revision() > baseline);
        assert!(update.version().starts_with("n9.1-"));
        let entry = GithubRuntimeProvider
            .install(temp.path(), &update, &cancel, |ffmpeg| {
                let ffprobe = ffmpeg.parent().unwrap().join("ffprobe.exe");
                for path in [ffmpeg, &ffprobe] {
                    assert!(path.is_file());
                    let mut file = File::open(path)?;
                    let mut header = [0; 2];
                    file.read_exact(&mut header)?;
                    assert_eq!(&header, b"MZ");
                }
                Ok(())
            })
            .unwrap();
        assert!(entry.parent().unwrap().join("ffprobe.exe").is_file());
        assert_eq!(
            latest_path(temp.path(), "media-ffmpeg").unwrap().unwrap(),
            entry
        );
    }

    #[test]
    #[ignore = "downloads a public upstream FastFlowLM Windows runtime archive"]
    fn online_fastflowlm_windows_asset_qualification() {
        let temp = tempfile::tempdir().unwrap();
        let cancel = AtomicBool::new(false);
        let update = GithubRuntimeProvider
            .discover(
                RuntimePlatform::WindowsX86_64,
                "speech-fastflowlm",
                None,
                &cancel,
            )
            .unwrap()
            .expect("stable FastFlowLM Windows release with publisher digest");
        let entry = GithubRuntimeProvider
            .install(temp.path(), &update, &cancel, |exe| {
                assert_eq!(exe.file_name().unwrap(), "flm.exe");
                assert!(fs::metadata(exe)?.len() > 128 * 1024);
                let mut file = File::open(exe)?;
                let mut header = [0; 2];
                file.read_exact(&mut header)?;
                assert_eq!(&header, b"MZ");
                Ok(())
            })
            .unwrap();
        assert_eq!(
            latest_path(temp.path(), "speech-fastflowlm")
                .unwrap()
                .unwrap(),
            entry
        );
        assert_eq!(
            active_version(temp.path(), "speech-fastflowlm").unwrap(),
            Some((update.revision, update.version().to_owned()))
        );
    }
}
