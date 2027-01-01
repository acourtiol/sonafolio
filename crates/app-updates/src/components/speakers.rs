use super::{Asset, Component, Recipe, fetch, invalid};
use crate::runtimes::{GithubRuntimeProvider, RuntimePlatform, RuntimeUpdate, sherpa_linux_cuda};
use bzip2::read::BzDecoder;
use reqwest::blocking::Client;
use serde::Deserialize;
use std::{
    collections::{BTreeMap, HashSet},
    fs,
    io::{self, Read},
    path::Path,
    sync::atomic::AtomicBool,
};

#[derive(Deserialize)]
struct Pins {
    version: String,
    runtimes: BTreeMap<String, Asset>,
    models: BTreeMap<String, Asset>,
    licenses: BTreeMap<String, Named>,
    runtime_files: BTreeMap<String, BTreeMap<String, String>>,
}
#[derive(Clone, Debug, Deserialize)]
struct Named {
    filename: String,
    #[serde(flatten)]
    asset: Asset,
}
#[derive(Clone, Debug)]
pub(super) struct Pack {
    sdk: Option<Asset>,
    pub(super) signed_sdk: Option<RuntimeUpdate>,
    cuda: Option<(Asset, String)>,
    files: BTreeMap<String, String>,
    embedding: Asset,
    segmentation: Asset,
    licenses: Vec<Named>,
}
pub(super) fn discover(platform: RuntimePlatform) -> io::Result<Component> {
    let pins: Pins = serde_json::from_str(include_str!("../../../../build/SpeakerRuntime.json"))
        .map_err(io::Error::other)?;
    let (key, entry) = match platform {
        RuntimePlatform::WindowsX86_64 => ("windows-x64", "lib/sherpa-onnx-c-api.dll"),
        RuntimePlatform::WindowsAarch64 => ("windows-arm64", "lib/sherpa-onnx-c-api.dll"),
        RuntimePlatform::LinuxX86_64 => (
            "linux-x64",
            "models/3dspeaker_speech_campplus_sv_zh_en_16k-common_advanced.onnx",
        ),
        RuntimePlatform::LinuxAarch64 => (
            "linux-arm64",
            "models/3dspeaker_speech_campplus_sv_zh_en_16k-common_advanced.onnx",
        ),
        RuntimePlatform::MacosAarch64 => (
            "macos-arm64",
            "models/3dspeaker_speech_campplus_sv_zh_en_16k-common_advanced.onnx",
        ),
    };
    let pack = Pack {
        sdk: matches!(
            platform,
            RuntimePlatform::WindowsX86_64
                | RuntimePlatform::WindowsAarch64
                | RuntimePlatform::LinuxX86_64
                | RuntimePlatform::LinuxAarch64
        )
        .then(|| pins.runtimes[key].clone()),
        signed_sdk: None,
        cuda: None,
        files: pins.runtime_files[key].clone(),
        embedding: pins.models["campplus"].clone(),
        segmentation: pins.models["segmentation_archive"].clone(),
        licenses: pins.licenses.into_values().collect(),
    };
    Ok(Component {
        id: "speakers",
        version: pins.version,
        revision: 2_000_004,
        entry,
        recipe: Recipe::Speakers(Box::new(pack)),
    })
}

/// Keep the native SDK and speaker models in the same transactional installation.
pub(super) fn discover_pack(
    platform: RuntimePlatform,
    current: Option<u64>,
    cancel: &AtomicBool,
) -> io::Result<Option<Component>> {
    // All previous component revisions use the 2M (publisher) or 3M (Mac) range.
    const PACK_BASE: u64 = 4_000_000;
    let Some(sdk) = GithubRuntimeProvider.discover(
        platform,
        "speakers-pack",
        current.and_then(|number| number.checked_sub(PACK_BASE)),
        cancel,
    )?
    else {
        return Ok(None);
    };
    let mut component = discover(platform)?;
    component.revision = sdk
        .revision()
        .checked_add(PACK_BASE)
        .ok_or_else(|| invalid("Invalid speaker pack revision"))?;
    component.version = sdk.version().to_owned();
    let Recipe::Speakers(pack) = &mut component.recipe else {
        unreachable!("speaker discovery always returns a speaker pack");
    };
    pack.sdk = None;
    if platform == RuntimePlatform::LinuxX86_64
        && (Path::new("/dev/nvidiactl").exists()
            || Path::new("/usr/lib/wsl/lib/libcuda.so.1").exists())
        && let Some(version) = sdk.speaker_sdk_version()
    {
        pack.cuda = sherpa_linux_cuda(version, cancel).unwrap_or_default();
        fetch::check(cancel)?;
    }
    pack.signed_sdk = Some(sdk);
    Ok(Some(component))
}

impl Pack {
    pub(super) fn bytes(&self) -> u64 {
        download_bytes(
            self.sdk.as_ref().map(|sdk| sdk.bytes),
            self.signed_sdk.as_ref().map(RuntimeUpdate::bytes),
            self.cuda.as_ref().map(|(asset, _)| asset.bytes),
            [
                self.embedding.bytes,
                self.segmentation.bytes,
                self.licenses
                    .iter()
                    .map(|license| license.asset.bytes)
                    .sum(),
            ],
        )
    }
    pub(super) fn asset_digests(&self) -> BTreeMap<String, String> {
        self.sdk
            .iter()
            .chain(self.cuda.iter().map(|(asset, _)| asset))
            .chain([&self.embedding, &self.segmentation])
            .chain(self.licenses.iter().map(|license| &license.asset))
            .map(|asset| (asset.url.clone(), asset.sha256.clone()))
            .chain(
                self.signed_sdk
                    .iter()
                    .flat_map(RuntimeUpdate::asset_digests),
            )
            .collect()
    }

    pub(super) fn prepare(
        &self,
        client: &Client,
        stage: &Path,
        cancel: &AtomicBool,
        progress: &mut fetch::Progress<'_>,
    ) -> io::Result<()> {
        let temp = tempfile::tempdir_in(stage)?;
        if let Some(asset) = &self.sdk {
            let sdk = temp.path().join("sdk.tar.bz2");
            fetch::download(client, asset, &sdk, cancel, progress)?;
            unpack(&sdk, stage, &self.files, cancel)?;
        }
        if let Some(sdk) = &self.signed_sdk {
            sdk.prepare_with_progress(stage, cancel, &|step| {
                let step = match step {
                    crate::runtimes::InstallProgress::Downloading { received, .. } => {
                        crate::runtimes::InstallProgress::Downloading {
                            received: progress.received + received,
                            total: progress.total,
                        }
                    }
                    other => other,
                };
                (progress.report)(step);
            })?;
            progress.received += sdk.bytes();
        }
        let resources = stage.join("resources");
        if resources.is_dir() {
            for name in ["models", "licenses"] {
                fs::rename(resources.join(name), stage.join(name))?;
            }
            fs::remove_dir(resources)?;
        } else {
            let models = stage.join("models");
            fs::create_dir_all(&models)?;
            fetch::download(
                client,
                &self.embedding,
                &models.join("3dspeaker_speech_campplus_sv_zh_en_16k-common_advanced.onnx"),
                cancel,
                progress,
            )?;
            let seg = temp.path().join("segment.tar.bz2");
            fetch::download(client, &self.segmentation, &seg, cancel, progress)?;
            let files = ["model.onnx", "LICENSE"]
                .into_iter()
                .map(|leaf| {
                    let src = format!("sherpa-onnx-pyannote-segmentation-3-0/{leaf}");
                    (src.clone(), format!("models/{src}"))
                })
                .collect();
            unpack(&seg, stage, &files, cancel)?;
            let licenses = stage.join("licenses");
            fs::create_dir_all(&licenses)?;
            for item in &self.licenses {
                fetch::download(
                    client,
                    &item.asset,
                    &licenses.join(&item.filename),
                    cancel,
                    progress,
                )?;
            }
        }
        if let Some((asset, prefix)) = &self.cuda {
            let downloaded = temp.path().join("cuda.tar.bz2");
            let files = [
                "libonnxruntime.so",
                "libonnxruntime_providers_shared.so",
                "libonnxruntime_providers_cuda.so",
                "libsherpa-onnx-c-api.so",
            ]
            .into_iter()
            .map(|name| (format!("{prefix}/lib/{name}"), format!("lib/{name}")))
            .collect();
            // The accelerator is optional. Leave the verified baseline intact if the publisher
            // archive is unavailable or has a different layout.
            let accelerator = temp.path().join("cuda");
            let result = fetch::download(client, asset, &downloaded, cancel, progress)
                .and_then(|()| {
                    unpack_with_limit(&downloaded, &accelerator, &files, cancel, 2 << 30)
                })
                .and_then(|()| {
                    let parent = stage.join("accelerators");
                    fs::create_dir_all(&parent)?;
                    fs::rename(accelerator, parent.join("cuda"))
                });
            if result.is_err() {
                fetch::check(cancel)?;
                fs::write(stage.join("speaker-cuda-unavailable"), b"")?;
            }
        }
        Ok(())
    }
}

fn download_bytes(
    sdk: Option<u64>,
    signed_sdk: Option<u64>,
    cuda: Option<u64>,
    fallback_assets: [u64; 3],
) -> u64 {
    sdk.unwrap_or_default()
        + signed_sdk.unwrap_or_default()
        + cuda.unwrap_or_default()
        + if signed_sdk.is_some() {
            0
        } else {
            fallback_assets.into_iter().sum()
        }
}

fn unpack(
    archive: &Path,
    stage: &Path,
    files: &BTreeMap<String, String>,
    cancel: &AtomicBool,
) -> io::Result<()> {
    unpack_with_limit(archive, stage, files, cancel, 128 << 20)
}

fn unpack_with_limit(
    archive: &Path,
    stage: &Path,
    files: &BTreeMap<String, String>,
    cancel: &AtomicBool,
    limit: u64,
) -> io::Result<()> {
    let decoder = BzDecoder::new(fs::File::open(archive)?);
    let mut tar = tar::Archive::new(decoder.take(limit));
    let mut found = HashSet::new();
    for item in tar.entries()? {
        fetch::check(cancel)?;
        let mut item = item?;
        let source = item
            .path()?
            .to_str()
            .ok_or_else(|| invalid("Invalid SDK archive path"))?
            .to_owned();
        if let Some(relative) = files.get(&source) {
            if !item.header().entry_type().is_file() || !found.insert(source) {
                return Err(invalid("Invalid member in pinned SDK archive"));
            }
            let size = item.size();
            if size > limit.min(512 << 20) {
                return Err(invalid("SDK file exceeds size limit"));
            }
            fetch::copy_item(&mut item, &stage.join(relative), size, cancel)?;
        }
    }
    if found.len() != files.len() {
        return Err(invalid("Speaker package is missing required files"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::download_bytes;

    #[test]
    fn signed_pack_counts_embedded_models_and_licenses_once() {
        assert_eq!(
            download_bytes(
                None,
                Some(44_000_000),
                Some(12_000_000),
                [28_000_000, 7_000_000, 500_000]
            ),
            56_000_000
        );
    }

    #[test]
    fn direct_download_fallback_counts_models_and_licenses() {
        assert_eq!(
            download_bytes(
                Some(10_000_000),
                None,
                None,
                [28_000_000, 7_000_000, 500_000]
            ),
            45_500_000
        );
    }
}
