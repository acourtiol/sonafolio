use super::*;

// b13729-mix-2232914 ships a 189,692-byte GGML manifest. Keep an
// independent, bounded JSON limit in addition to the release asset pin.
const MANIFEST_LIMIT: u64 = 256 * 1024;

#[derive(Deserialize)]
struct WhisperManifest {
    schema_version: u32,
    packaging_tag: String,
    paired_llama_tag: String,
    paired_ggml_tree: String,
    artifacts: Vec<WhisperArtifact>,
}

#[derive(Deserialize)]
struct WhisperArtifact {
    asset: String,
    sha256: String,
    requires_llama_tag: String,
    requires_ggml_tree: String,
}

#[derive(Deserialize)]
struct GgmlManifest {
    schema_version: u32,
    resolved_source_ref: String,
    ggml_tree: String,
}

pub(super) fn revision(tag: &str) -> Option<u64> {
    let (version, build) = tag.strip_prefix('v')?.split_once("-unsloth.")?;
    let mut components = version.split('.').chain([build]);
    let revision = components.try_fold(0_u64, |total, part| {
        let n = part.parse::<u64>().ok().filter(|n| *n < 1000)?;
        total.checked_mul(1000)?.checked_add(n)
    })?;
    (version.split('.').count() == 3 && revision >= 1_009_006_008).then_some(revision)
}

pub(super) fn whisper_asset(tag: &str, platform: RuntimePlatform) -> String {
    let (platform, extension) = archive_format(platform);
    format!("whisper-{tag}-{platform}-x64-slim.{extension}")
}

fn archive_format(platform: RuntimePlatform) -> (&'static str, &'static str) {
    if platform == RuntimePlatform::LinuxX86_64 {
        ("linux", "tar.gz")
    } else {
        ("windows", "zip")
    }
}

fn valid_ggml_tag(tag: &str) -> bool {
    tag.strip_prefix('b')
        .and_then(|tag| tag.split_once("-mix-"))
        .is_some_and(|(build, commit)| {
            build.parse::<u64>().is_ok()
                && (7..=40).contains(&commit.len())
                && commit.bytes().all(|c| c.is_ascii_hexdigit())
        })
}

pub(super) fn valid_ggml_asset(name: &str, backend: &str, platform: RuntimePlatform) -> bool {
    let (platform, extension) = archive_format(platform);
    name.strip_prefix("app-")
        .and_then(|name| name.strip_suffix(&format!("-{platform}-x64-{backend}.{extension}")))
        .is_some_and(valid_ggml_tag)
}

fn pinned_asset(release: &Release, repo: &str, name: &str) -> Option<ArchivePin> {
    let asset = release.assets.iter().find(|asset| asset.name == name)?;
    let (algorithm, sha256) = parse_digest(asset.digest.as_deref()?)?;
    let url = Url::parse(&asset.browser_download_url).ok()?;
    let expected = format!(
        "https://github.com/unslothai/{repo}/releases/download/{}/{name}",
        release.tag_name
    );
    (algorithm == "sha256" && (1..=ASSET_MAX).contains(&asset.size) && url.as_str() == expected)
        .then(|| ArchivePin {
            name: asset.name.clone(),
            id: asset.id,
            url,
            sha256,
            size: asset.size,
        })
}

fn manifest<T: for<'de> Deserialize<'de>>(
    release: &Release,
    repo: &str,
    name: &str,
    cancelled: &AtomicBool,
) -> io::Result<T> {
    let pin = pinned_asset(release, repo, name)
        .ok_or_else(|| invalid("Missing or invalid Unsloth release manifest."))?;
    check_manifest_size(pin.size)?;
    let file = tempfile::NamedTempFile::new()?;
    // Close the original handle before the downloader opens the file on Windows.
    let path = file.into_temp_path();
    download_asset(&pin, &path, cancelled)?;
    serde_json::from_reader(File::open(&path)?).map_err(|error| invalid(&error.to_string()))
}

pub(super) fn discover(
    id: &str,
    platform: RuntimePlatform,
    spec: &Spec,
    backend: &str,
    current_revision: Option<u64>,
    cancelled: &AtomicBool,
) -> io::Result<Option<RuntimeUpdate>> {
    let releases: Vec<Release> = get_json(
        &format!("{RELEASE_API}/unslothai/whisper.cpp/releases?per_page=10"),
        API_MAX,
        cancelled,
    )?;
    let selected = releases
        .iter()
        .filter(|release| !release.draft && !release.prerelease)
        .filter_map(|release| {
            let revision = revision(&release.tag_name)?;
            let pin = pinned_asset(
                release,
                spec.repo,
                &whisper_asset(&release.tag_name, platform),
            )?;
            (current_revision.is_none_or(|current| revision > current))
                .then_some((revision, release, pin))
        })
        .max_by_key(|(revision, _, _)| *revision);
    let Some((revision, release, whisper)) = selected else {
        return Ok(None);
    };
    let pair: WhisperManifest = manifest(
        release,
        spec.repo,
        "whisper-prebuilt-manifest.json",
        cancelled,
    )?;
    if pair.schema_version != 1
        || pair.packaging_tag != release.tag_name
        || !valid_ggml_tag(&pair.paired_llama_tag)
        || !pair.artifacts.iter().any(|artifact| {
            artifact.asset == whisper.name
                && artifact.requires_llama_tag == pair.paired_llama_tag
                && artifact.requires_ggml_tree == pair.paired_ggml_tree
                && parse_digest(&format!("sha256:{}", artifact.sha256))
                    .is_some_and(|(_, digest)| digest == whisper.sha256)
        })
    {
        return Err(invalid(
            "Unsloth Whisper manifest does not describe the selected archive.",
        ));
    }
    let release_url = format!(
        "{RELEASE_API}/unslothai/llama.cpp/releases/tags/{}",
        pair.paired_llama_tag
    );
    let dependencies: Release = get_json(&release_url, API_MAX, cancelled)?;
    if dependencies.draft || dependencies.tag_name != pair.paired_llama_tag {
        return Err(invalid("Unsloth returned a different GGML release."));
    }
    let (os, extension) = archive_format(platform);
    let ggml = pinned_asset(
        &dependencies,
        "llama.cpp",
        &format!(
            "app-{}-{os}-x64-{backend}.{extension}",
            pair.paired_llama_tag
        ),
    )
    .ok_or_else(|| invalid("Unsloth has no matching accelerator archive for this platform."))?;
    let ggml_manifest: GgmlManifest = manifest(
        &dependencies,
        "llama.cpp",
        "llama-prebuilt-manifest.json",
        cancelled,
    )?;
    if ggml_manifest.schema_version != 1
        || ggml_manifest.resolved_source_ref != pair.paired_llama_tag
        || ggml_manifest.ggml_tree != pair.paired_ggml_tree
    {
        return Err(invalid("Unsloth Whisper and GGML builds do not match."));
    }
    Ok(Some(RuntimeUpdate {
        speaker_sdk_version: None,
        id: id.into(),
        revision,
        version: release.tag_name.clone(),
        bytes: whisper.size + ggml.size,
        platform,
        owner: spec.owner,
        repo: spec.repo,
        assets: vec![whisper, ggml],
        entry: spec
            .entry_for(&release.tag_name)
            .ok_or_else(|| invalid("Missing Whisper entry point."))?,
    }))
}

pub(super) fn rocm_target(architecture: &str) -> Option<(&'static str, &'static str)> {
    match architecture {
        "gfx1103" => Some(("gfx1103", "rocm-gfx110X")),
        "gfx1150" => Some(("gfx1150", "rocm-gfx1150")),
        "gfx1151" => Some(("gfx1151", "rocm-gfx1151")),
        "gfx1200" => Some(("gfx1200", "rocm-gfx120X")),
        "gfx1201" => Some(("gfx1201", "rocm-gfx120X")),
        _ => None,
    }
}

pub(super) fn llama_revision(tag: &str) -> Option<u64> {
    if !valid_ggml_tag(tag) {
        return None;
    }
    Spec::llama_revision(tag.split_once("-mix-")?.0)
}

#[derive(Deserialize)]
struct LlamaManifest {
    schema_version: u32,
    resolved_source_ref: String,
    artifacts: Vec<LlamaArtifact>,
}

#[derive(Deserialize)]
struct LlamaArtifact {
    asset_name: String,
    install_kind: String,
    #[serde(default)]
    mapped_targets: Vec<String>,
}

pub(super) fn discover_llama(
    id: &str,
    platform: RuntimePlatform,
    spec: &Spec,
    architecture: &str,
    current_revision: Option<u64>,
    cancelled: &AtomicBool,
) -> io::Result<Option<RuntimeUpdate>> {
    let releases: Vec<Release> = get_json(
        &format!("{RELEASE_API}/unslothai/llama.cpp/releases?per_page=10"),
        API_MAX,
        cancelled,
    )?;
    let candidate = releases
        .iter()
        .filter(|release| !release.draft && !release.prerelease)
        .filter_map(|release| {
            let revision = llama_revision(&release.tag_name)?;
            let name = spec.assets_for(&release.tag_name).pop()?;
            let asset = pinned_asset(release, spec.repo, &name)?;
            current_revision
                .is_none_or(|current| revision > current)
                .then_some((revision, release, asset))
        })
        .max_by_key(|(revision, _, _)| *revision);
    let Some((revision, release, asset)) = candidate else {
        return Ok(None);
    };
    let metadata: LlamaManifest = manifest(
        release,
        spec.repo,
        "llama-prebuilt-manifest.json",
        cancelled,
    )?;
    if metadata.schema_version != 1
        || metadata.resolved_source_ref != release.tag_name
        || !metadata.artifacts.iter().any(|entry| {
            entry.asset_name == asset.name
                && entry.install_kind == "windows-rocm"
                && entry
                    .mapped_targets
                    .iter()
                    .any(|target| target == architecture)
        })
    {
        return Err(invalid(
            "Unsloth llama.cpp manifest does not cover this ROCm device.",
        ));
    }
    Ok(Some(RuntimeUpdate {
        speaker_sdk_version: None,
        id: id.into(),
        revision,
        version: release.tag_name.clone(),
        bytes: asset.size,
        platform,
        owner: spec.owner,
        repo: spec.repo,
        assets: vec![asset],
        entry: PathBuf::from("llama-server.exe"),
    }))
}

pub(super) fn extract_ggml(
    path: &Path,
    destination: &Path,
    name: &str,
    platform: RuntimePlatform,
    id: &str,
    cancel: &AtomicBool,
) -> io::Result<()> {
    let rocm = id.starts_with("speech-rocm-");
    let linux = platform == RuntimePlatform::LinuxX86_64;
    let payload = TempBuilder::new().prefix("ggml-").tempdir_in(destination)?;
    extract_archive(path, payload.path(), name, cancel)?;
    for item in fs::read_dir(payload.path())? {
        check_cancelled(cancel)?;
        let item = item?;
        let name = item.file_name();
        let name_text = name.to_string_lossy();
        let kind = item.file_type()?;
        let dll = kind.is_file()
            && name_text.ends_with(".dll")
            && (name_text.starts_with("ggml")
                || name_text == "libomp140.x86_64.dll"
                || (rocm && !name_text.starts_with("llama") && name_text != "mtmd.dll"));
        let kernels =
            rocm && kind.is_dir() && matches!(name_text.as_ref(), "hipblaslt" | "rocblas");
        let library = linux
            && kind.is_file()
            && (name_text.ends_with(".so") || name_text.contains(".so."))
            && !name_text.starts_with("libllama")
            && !name_text.starts_with("libmtmd");
        if dll || kernels || library {
            let target = destination.join(name);
            if fs::symlink_metadata(&target).is_ok() {
                return Err(invalid("Unsloth GGML and Whisper payloads overlap."));
            }
            fs::rename(item.path(), target)?;
        }
    }
    if linux {
        let accelerator = if rocm {
            "libggml-hip.so"
        } else if id == "speech-cuda" {
            "libggml-cuda.so"
        } else {
            "libggml-vulkan.so"
        };
        for required in ["libggml.so.1", "libggml-base.so.1", accelerator] {
            ensure_regular_file(&destination.join(required))?;
        }
    } else {
        let accelerator = if rocm {
            "ggml-hip.dll"
        } else {
            "ggml-vulkan.dll"
        };
        for required in ["ggml.dll", "ggml-base.dll", accelerator] {
            ensure_regular_file(&destination.join(required))?;
        }
    }
    // The full Linux app archives can put the license in the combined notices.
    let license = payload.path().join("LICENSE");
    let notices = payload.path().join("THIRD_PARTY_LICENSES.txt");
    if license.try_exists()? || (!rocm && !(linux && notices.is_file())) {
        fs::copy(license, destination.join("GGML-LICENSE"))?;
    }
    if linux && notices.is_file() {
        fs::copy(notices, destination.join("GGML-THIRD-PARTY-NOTICES.txt"))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_assistant_requires_the_exact_architecture_archive() {
        let platform = RuntimePlatform::WindowsX86_64;
        let spec = asset_spec("assistant-rocm-gfx1201", platform).unwrap();
        let tag = "b13029-mix-3d14997";
        assert_eq!(spec.owner, "unslothai");
        assert_eq!(
            spec.assets_for(tag),
            ["app-b13029-mix-3d14997-windows-x64-rocm-gfx120X.zip"]
        );
        assert_eq!(spec.revision_for(tag), Some(1_000_000_013_029));
        assert!(spec.assets_for("b13030").is_empty());
        assert!(asset_spec("assistant-rocm", platform).is_none());
        assert!(asset_spec("assistant-rocm-gfx9999", platform).is_none());
    }

    #[test]
    fn only_supported_unambiguous_publisher_tags_qualify() {
        assert_eq!(revision("v1.9.6-unsloth.8"), Some(1_009_006_008));
        assert!(revision("v1.9.6-unsloth.7").is_none());
        assert!(revision("v1.9.6.1-unsloth.8").is_none());
        assert!(valid_ggml_asset(
            "app-b12966-mix-e49c75f-windows-x64-vulkan.zip",
            "vulkan",
            RuntimePlatform::WindowsX86_64
        ));
        assert!(!valid_ggml_asset(
            "app-b12966-mix-../etc-windows-x64-vulkan.zip",
            "vulkan",
            RuntimePlatform::WindowsX86_64
        ));
    }
}

fn check_manifest_size(size: u64) -> io::Result<()> {
    if (1..=MANIFEST_LIMIT).contains(&size) {
        Ok(())
    } else {
        Err(invalid(
            "Unsloth release manifest exceeds the supported size.",
        ))
    }
}

#[cfg(test)]
#[test]
fn accepts_current_ggml_metadata_but_bounds_oversized_manifests() {
    assert!(check_manifest_size(189_692).is_ok());
    assert!(check_manifest_size(MANIFEST_LIMIT).is_ok());
    assert!(check_manifest_size(MANIFEST_LIMIT + 1).is_err());
    assert!(check_manifest_size(0).is_err());
}
