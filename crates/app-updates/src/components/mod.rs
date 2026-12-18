//! On-demand components with native interfaces shared with the desktop app.
mod fetch;
mod macos_media;
mod openvino;
mod speakers;

use crate::runtimes::{InstallProgress, RuntimePlatform, stage_recipe_with_assets};
use serde::Deserialize;
use std::{
    io,
    path::{Path, PathBuf},
    sync::atomic::AtomicBool,
};

#[derive(Clone, Debug, Deserialize, serde::Serialize)]
pub(crate) struct Asset {
    pub(crate) url: String,
    #[serde(alias = "size")]
    pub(crate) bytes: u64,
    pub(crate) sha256: String,
}

#[derive(Clone, Debug)]
pub struct Component {
    id: &'static str,
    version: String,
    revision: u64,
    entry: &'static str,
    recipe: Recipe,
}

#[derive(Clone, Debug)]
enum Recipe {
    OpenVino(Vec<Asset>),
    MacosMedia(Vec<Asset>),
    Speakers(Box<speakers::Pack>),
}

impl Component {
    pub fn id(&self) -> &'static str {
        self.id
    }
    pub fn version(&self) -> &str {
        &self.version
    }
    pub fn display_version(&self) -> &str {
        if let Recipe::Speakers(pack) = &self.recipe
            && let Some(sdk) = pack
                .signed_sdk
                .as_ref()
                .and_then(|update| update.speaker_sdk_version())
        {
            return sdk;
        }
        self.version()
    }
    pub fn revision(&self) -> u64 {
        self.revision
    }
    pub fn bytes(&self) -> u64 {
        match &self.recipe {
            Recipe::OpenVino(assets) | Recipe::MacosMedia(assets) => {
                assets.iter().map(|a| a.bytes).sum()
            }
            Recipe::Speakers(pack) => pack.bytes(),
        }
    }

    pub fn install(
        &self,
        root: &Path,
        cancel: &AtomicBool,
        health: impl FnMut(&Path) -> io::Result<()>,
    ) -> io::Result<PathBuf> {
        self.install_with_progress(root, cancel, &|_| {}, health)
    }

    pub fn install_with_progress(
        &self,
        root: &Path,
        cancel: &AtomicBool,
        progress: &impl Fn(InstallProgress),
        mut health: impl FnMut(&Path) -> io::Result<()>,
    ) -> io::Result<PathBuf> {
        let assets = match &self.recipe {
            Recipe::OpenVino(assets) | Recipe::MacosMedia(assets) => assets
                .iter()
                .map(|asset| (asset.url.clone(), asset.sha256.clone()))
                .collect(),
            Recipe::Speakers(pack) => pack.asset_digests(),
        };
        stage_recipe_with_assets(
            root,
            self.id,
            self.revision,
            &self.version,
            Path::new(self.entry),
            assets,
            cancel,
            |stage| {
                let client = fetch::client()?;
                let meter = &mut fetch::Progress {
                    total: self.bytes(),
                    received: 0,
                    report: progress,
                };
                match &self.recipe {
                    Recipe::OpenVino(assets) => {
                        openvino::prepare(&client, stage, assets, cancel, meter)
                    }
                    Recipe::MacosMedia(assets) => {
                        macos_media::prepare(&client, stage, assets, cancel, meter)
                    }
                    Recipe::Speakers(pack) => pack.prepare(&client, stage, cancel, meter),
                }
            },
            |path| {
                progress(InstallProgress::Testing);
                health(path)?;
                progress(InstallProgress::Activating);
                Ok(())
            },
        )
    }
}

/// Compressed bytes of the offline-qualified recipe, for the first-run estimate.
pub fn baseline_bytes(platform: RuntimePlatform, id: &str) -> Option<u64> {
    match id {
        "speakers" => speakers::discover(platform).ok(),
        "speech-openvino" if platform == RuntimePlatform::WindowsX86_64 => {
            openvino::baseline().ok()
        }
        "speech-openvino" if platform == RuntimePlatform::LinuxX86_64 => {
            openvino::baseline_linux().ok()
        }
        _ => None,
    }
    .map(|pack| pack.bytes())
}

use crate::runtimes::catalog;
pub(crate) fn resolve_record(
    platform: RuntimePlatform,
    id: &str,
    cancel: &AtomicBool,
) -> io::Result<Option<catalog::Record>> {
    let Some(c) = discover_upstream(platform, id, None, cancel)? else {
        return Ok(None);
    };
    let assets = match c.recipe {
        Recipe::OpenVino(a) | Recipe::MacosMedia(a) => a,
        _ => return Ok(None),
    };
    Ok(Some(catalog::Record::component(
        c.version, c.revision, c.entry, assets,
    )))
}

/// A qualified baseline is available for first setup even during a PyPI metadata outage.
pub fn discover(
    platform: RuntimePlatform,
    id: &str,
    current: Option<u64>,
    cancel: &AtomicBool,
) -> io::Result<Option<Component>> {
    fetch::check(cancel)?;
    if id == "speakers" {
        return speakers::discover_pack(platform, current, cancel);
    }
    if catalog::enabled() {
        let (id, entry, recipe): (_, _, fn(Vec<Asset>) -> Recipe) = match (id, platform) {
            ("speech-openvino", RuntimePlatform::WindowsX86_64) => {
                ("speech-openvino", "python.exe", Recipe::OpenVino)
            }
            ("speech-openvino", RuntimePlatform::LinuxX86_64) => {
                ("speech-openvino", "python/bin/python3.15", Recipe::OpenVino)
            }
            ("media-ffmpeg", RuntimePlatform::MacosAarch64) => {
                ("media-ffmpeg", "ffmpeg", Recipe::MacosMedia)
            }
            _ => return Ok(None),
        };
        let r = catalog::lookup(platform, id, cancel)?;
        if r.entry != Path::new(entry) || r.assets.is_empty() {
            return Err(invalid("Invalid catalog component"));
        }
        return Ok(current.is_none_or(|v| v < r.revision).then(|| Component {
            id,
            version: r.version,
            revision: r.revision,
            entry,
            recipe: recipe(r.assets),
        }));
    }
    discover_upstream(platform, id, current, cancel)
}

fn discover_upstream(
    platform: RuntimePlatform,
    id: &str,
    current: Option<u64>,
    cancel: &AtomicBool,
) -> io::Result<Option<Component>> {
    let pack = match id {
        "speech-openvino" if platform == RuntimePlatform::WindowsX86_64 => {
            match openvino::discover(cancel) {
                Ok(pack) => pack,
                Err(_) if current.is_none() => {
                    fetch::check(cancel)?;
                    openvino::baseline()?
                }
                Err(error) => return Err(error),
            }
        }
        "speech-openvino" if platform == RuntimePlatform::LinuxX86_64 => {
            match openvino::discover_linux(cancel) {
                Ok(pack) => pack,
                Err(_) if current.is_none() => {
                    fetch::check(cancel)?;
                    openvino::baseline_linux()?
                }
                Err(error) => return Err(error),
            }
        }
        "media-ffmpeg" if platform == RuntimePlatform::MacosAarch64 => {
            macos_media::discover(cancel)?
        }
        _ => return Ok(None),
    };
    Ok(current
        .is_none_or(|revision| pack.revision > revision)
        .then_some(pack))
}

fn invalid(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message.into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, sync::atomic::AtomicBool};
    #[test]
    fn download_estimates_match_qualified_sources() {
        let win = RuntimePlatform::WindowsX86_64;
        let mac = RuntimePlatform::MacosAarch64;
        let linux = RuntimePlatform::LinuxX86_64;
        assert_eq!(baseline_bytes(win, "speech-openvino"), Some(120_232_209));
        assert_eq!(baseline_bytes(linux, "speech-openvino"), Some(120_257_746));
        assert_eq!(baseline_bytes(mac, "speech-openvino"), None);
        assert!(baseline_bytes(win, "speakers").unwrap() > 43_000_000);
        assert!(baseline_bytes(mac, "speakers").unwrap() < 36_000_000);
    }
    #[test]
    #[ignore = "downloads the two on-demand Windows runtime recipes directly from their publishers"]
    fn online_qualify_component_packages() {
        let temp = tempfile::tempdir().unwrap();
        let root = std::env::var_os("SONAFOLIO_TEST_COMPONENT_OUTPUT")
            .map(PathBuf::from)
            .unwrap_or_else(|| temp.path().into());
        let cancel = AtomicBool::new(false);
        for id in ["speakers", "speech-openvino"] {
            let component = if id == "speech-openvino" {
                openvino::discover(&cancel).unwrap()
            } else {
                speakers::discover(RuntimePlatform::WindowsX86_64).unwrap()
            };
            let path = component
                .install(&root, &cancel, |entry| {
                    assert!(fs::metadata(entry)?.len() > 1024);
                    if id == "speakers" {
                        assert!(
                            entry
                                .parent()
                                .unwrap()
                                .parent()
                                .unwrap()
                                .join("models/sherpa-onnx-pyannote-segmentation-3-0/model.onnx")
                                .is_file()
                        );
                    } else {
                        assert!(entry.with_file_name("sonafolio_openvino.py").is_file());
                    }
                    Ok(())
                })
                .unwrap();
            assert_eq!(crate::runtimes::latest_path(&root, id).unwrap(), Some(path));
        }
    }

    #[test]
    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    #[ignore = "downloads the on-demand Linux OpenVINO runtime from its publishers"]
    fn online_qualify_linux_openvino_package() {
        let temp = tempfile::tempdir().unwrap();
        let root = std::env::var_os("SONAFOLIO_TEST_COMPONENT_OUTPUT")
            .map(PathBuf::from)
            .unwrap_or_else(|| temp.path().into());
        let cancel = AtomicBool::new(false);
        let component = openvino::discover_linux(&cancel).unwrap();
        let path = component
            .install(&root, &cancel, |entry| {
                assert!(entry.ends_with("python/bin/python3.15"));
                assert!(entry.with_file_name("sonafolio_openvino.py").is_file());
                let output = std::process::Command::new(entry)
                    .args([
                        "-I",
                        "-B",
                        "-c",
                        "import openvino as ov; print(ov.Core().available_devices)",
                    ])
                    .output()?;
                assert!(
                    output.status.success(),
                    "OpenVINO CPU probe failed: {}",
                    String::from_utf8_lossy(&output.stderr)
                );
                assert!(String::from_utf8_lossy(&output.stdout).contains("CPU"));
                Ok(())
            })
            .unwrap();
        assert_eq!(
            crate::runtimes::latest_path(&root, "speech-openvino").unwrap(),
            Some(path)
        );
    }
}
