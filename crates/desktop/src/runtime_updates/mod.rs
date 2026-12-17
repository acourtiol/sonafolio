use std::path::PathBuf;

pub(crate) fn cache_root() -> Option<PathBuf> {
    if let Some(path) = std::env::var_os("SONAFOLIO_RUNTIME_DIR").map(PathBuf::from) {
        return path.is_absolute().then_some(path);
    }
    #[cfg(windows)]
    let base = std::env::var_os("LOCALAPPDATA").map(PathBuf::from);
    #[cfg(target_os = "macos")]
    let base = std::env::var_os("HOME")
        .map(|home| PathBuf::from(home).join("Library/Application Support"));
    #[cfg(not(any(windows, target_os = "macos")))]
    let base = std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".local/share")));
    let runtime_folder = if cfg!(all(
        any(windows, target_os = "linux"),
        target_arch = "aarch64"
    )) {
        "runtimes-arm64"
    } else {
        "runtimes"
    };
    Some(base?.join("Sonafolio").join(runtime_folder))
}

pub(super) fn publisher_supports(id: &str) -> bool {
    RuntimePlatform::current().is_some_and(|platform| {
        runtimes::github_supported_components(platform).contains(&id) || id == "speech-openvino"
    })
}

pub(crate) fn active_path(id: &str) -> Option<PathBuf> {
    sonafolio_app_updates::runtimes::latest_path(&cache_root()?, id)
        .ok()
        .flatten()
}

mod health;

// Only operator-provided Windows ARM64 runtimes can carry trusted Hexagon DSP
// libraries. Never search PATH or treat these files as downloadable packages.
pub(super) fn qualified_hexagon(
    model: Option<&(PathBuf, &'static str)>,
    speech: bool,
) -> Option<PathBuf> {
    if !cfg!(all(windows, target_arch = "aarch64")) {
        return None;
    }
    let (key, component, name) = if speech {
        (
            "SONAFOLIO_HEXAGON_WHISPER",
            "speech-hexagon",
            "whisper-cli.exe",
        )
    } else {
        (
            "SONAFOLIO_HEXAGON_SERVER",
            "assistant-hexagon",
            "llama-server.exe",
        )
    };
    let path = PathBuf::from(std::env::var_os(key)?);
    if !path.is_absolute() || !path.is_file() || path.file_name()? != name {
        return None;
    }
    // Setup can rescan many times during a download. Retain successful probes
    // for this process only, and recheck when the executable or model changes.
    type Probe = (PathBuf, std::time::SystemTime, Option<&'static str>);
    static VERIFIED: std::sync::Mutex<Vec<Probe>> = std::sync::Mutex::new(Vec::new());
    let probe = (
        path.clone(),
        path.metadata().ok()?.modified().ok()?,
        model.map(|(_, digest)| *digest),
    );
    let mut verified = VERIFIED.lock().ok()?;
    if verified.contains(&probe) {
        return Some(path);
    }
    health::verify(
        component,
        &path,
        model,
        None,
        &std::sync::atomic::AtomicBool::new(false),
    )
    .ok()?;
    verified.push(probe);
    Some(path)
}

mod models;
pub(super) mod view;

use crate::Reader;
use gpui::{Context, prelude::*};
use serde::{Deserialize, Serialize};
use sonafolio_app_updates::{
    components,
    runtimes::{self, GithubRuntimeProvider, InstallProgress, RuntimePlatform, RuntimeUpdate},
};
use std::{
    collections::{BTreeMap, BTreeSet},
    io,
    path::Path,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, SystemTime, UNIX_EPOCH},
};

#[derive(Clone, Copy, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
enum Mode {
    #[default]
    Automatic,
    Notify,
    Manual,
}

#[derive(Clone, Default, Deserialize, Serialize)]
#[serde(default, rename_all = "camelCase")]
pub(super) struct Settings {
    mode: Mode,
    recommended: bool,
    last_checked: u64,
    last_model_check: u64,
    pending: bool,
    held_revisions: BTreeMap<String, u64>,
    removed: BTreeSet<String>,
    #[serde(default)]
    pub(crate) excluded_models: BTreeSet<String>,
    pub(crate) setup_paused: bool,
}

#[derive(Clone)]
enum Offer {
    Component(components::Component),
    Github(RuntimeUpdate),
}
impl Offer {
    fn id(&self) -> &str {
        match self {
            Self::Component(c) => c.id(),
            Self::Github(c) => c.id(),
        }
    }
    fn version(&self) -> &str {
        match self {
            Self::Component(c) => c.version(),
            Self::Github(c) => c.version(),
        }
    }
    fn revision(&self) -> u64 {
        match self {
            Self::Component(component) => component.revision(),
            Self::Github(update) => update.revision(),
        }
    }

    fn bytes(&self) -> u64 {
        match self {
            Self::Component(c) => c.bytes(),
            Self::Github(c) => c.bytes(),
        }
    }
    fn install(
        &self,
        root: &Path,
        model: Option<&(PathBuf, &'static str)>,
        legacy_root: Option<&Path>,
        cancel: &AtomicBool,
        progress: &impl Fn(InstallProgress),
    ) -> io::Result<PathBuf> {
        let health = |path: &Path| health::verify(self.id(), path, model, legacy_root, cancel);
        match self {
            Self::Component(c) => c.install_with_progress(root, cancel, progress, health),
            Self::Github(c) => {
                GithubRuntimeProvider.install_with_progress(root, c, cancel, progress, health)
            }
        }
    }
}

pub(super) fn speaker_root() -> Option<PathBuf> {
    Some(active_path("speakers")?.parent()?.parent()?.to_path_buf())
}

#[derive(Clone)]
struct Installed {
    revision: u64,
    bytes: u64,
    id: String,
    version: String,
    previous: Option<(u64, String)>,
}

struct Job {
    cancel: Arc<AtomicBool>,
    installing: bool,
    checking_models: bool,
    transfer: Option<(String, Arc<Mutex<InstallProgress>>)>,
}
pub(super) struct Manager {
    pub settings: Settings,
    pub(crate) planned: bool,
    pub(crate) planned_bytes: u64,
    started: bool,
    job: Option<Job>,
    offers: Vec<Offer>,
    errors: Vec<String>,
    installed: Vec<Installed>,
    pub installed_history_open: bool,
    removing: Option<String>,
    scan_requested: bool,
    approved_offers: BTreeMap<String, u64>,
    requested_components: BTreeSet<String>,
    authorize_scan: Option<BTreeSet<String>>,
    retry_after: u64,
    next_discovery: u64,
    next_model_check: u64,
}
#[derive(Debug, PartialEq, Eq)]
enum Work {
    Scan,
    Install,
}

impl Manager {
    pub(super) fn component_pending(&self, id: &str) -> bool {
        self.authorize_scan
            .as_ref()
            .is_some_and(|ids| ids.contains(id))
            || self.job.as_ref().is_some_and(|job| {
                (!job.installing && !job.checking_models)
                    || job
                        .transfer
                        .as_ref()
                        .is_some_and(|(active, _)| active == id)
            })
            || self.offers.iter().any(|offer| {
                offer.id() == id
                    && self.offer_is_authorized(id, offer.revision())
                    && self.retry_after == 0
            })
    }

    fn should_plan(&self) -> bool {
        !self.planned && self.settings.mode == Mode::Automatic && !self.settings.setup_paused
    }

    fn offer_is_authorized(&self, id: &str, revision: u64) -> bool {
        (self.settings.mode == Mode::Automatic && !self.requested_components.contains(id))
            || self.approved_offers.get(id) == Some(&revision)
    }

    fn approve_available_offers(&mut self) {
        self.approved_offers = self
            .offers
            .iter()
            .map(|offer| (offer.id().to_owned(), offer.revision()))
            .collect();
    }

    fn clear_install_approval(&mut self) {
        self.approved_offers.clear();
        self.authorize_scan = None;
    }

    fn next_work(&self, time: u64, authorized_offer: bool) -> Option<Work> {
        if self.scan_requested {
            return Some(Work::Scan);
        }
        if self.retry_after > time {
            return None;
        }
        if authorized_offer {
            return Some(Work::Install);
        }
        let due = self.settings.mode != Mode::Manual
            && time >= self.next_discovery
            && (self.settings.last_checked > time
                || time.saturating_sub(self.settings.last_checked) >= DAY);
        due.then_some(Work::Scan)
    }

    pub fn new(settings: Settings) -> Self {
        let scan_requested = settings.pending && settings.mode != Mode::Manual;
        Self {
            settings,
            planned: false,
            planned_bytes: 0,
            started: false,
            job: None,
            offers: Vec::new(),
            errors: Vec::new(),
            installed: Vec::new(),
            installed_history_open: false,
            removing: None,
            scan_requested,
            approved_offers: BTreeMap::new(),
            requested_components: BTreeSet::new(),
            authorize_scan: None,
            retry_after: 0,
            next_discovery: 0,
            next_model_check: 0,
        }
    }
}
impl Drop for Manager {
    fn drop(&mut self) {
        if let Some(job) = &self.job {
            job.cancel.store(true, Ordering::Release);
        }
    }
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}
const DAY: u64 = 24 * 60 * 60;
const COMPONENTS: &[&str] = &[
    "mcp",
    "speakers",
    "speech-openvino",
    "speech-fastflowlm",
    "assistant-metal",
    "assistant-cpu",
    "assistant-vulkan",
    "assistant-opencl",
    "speech-opencl",
    "assistant-cuda",
    "speech-cpu",
    "speech-metal",
    "speech-coreml",
    "speech-vulkan",
    "speech-cuda",
    "assistant-rocm",
    "media-ffmpeg",
];

struct Inventory {
    offers: Vec<Offer>,
    installed: Vec<Installed>,
    errors: Vec<String>,
}

fn installed(root: &Path, id: &str) -> io::Result<Option<(u64, Installed)>> {
    let Some((revision, mut version)) = runtimes::active_version(root, id)? else {
        return Ok(None);
    };
    if id == "speakers"
        && let Some(entry) = runtimes::latest_path(root, id)?
        && let Some(base) = entry.parent().and_then(Path::parent)
        && let Ok(data) = std::fs::read(base.join("manifest.json"))
        && let Ok(manifest) = serde_json::from_slice::<serde_json::Value>(&data)
        && let Some(sdk) = manifest["version"]
            .as_str()
            .filter(|s| s.len() < 32 && s.bytes().all(|c| c.is_ascii_digit() || c == b'.'))
    {
        version = format!("{sdk} · {version}");
    }
    Ok(Some((
        revision,
        Installed {
            revision,
            bytes: runtimes::active_bytes(root, id).unwrap_or_default(),
            id: id.to_owned(),
            version,
            previous: runtimes::previous_revision(root, id)?,
        },
    )))
}

fn known_installed(root: &Path, platform: RuntimePlatform) -> Vec<Installed> {
    COMPONENTS
        .iter()
        .copied()
        .chain(runtimes::github_supported_components(platform))
        .collect::<BTreeSet<_>>()
        .into_iter()
        .filter_map(|id| installed(root, id).ok().flatten().map(|(_, item)| item))
        .collect()
}

fn legacy_revision(platform: RuntimePlatform, id: &str) -> Option<u64> {
    use sonafolio_speech::{
        managed_runtime::fastflowlm,
        runtime_tools::{self, Tool},
    };
    if id == "speech-fastflowlm" {
        let version = crate::preferences::preference_file()
            .and_then(|path| {
                path.parent()
                    .map(|dir| fastflowlm::installed_version(&dir.join("runtimes")))
            })
            .unwrap_or(fastflowlm::VERSION);
        return runtimes::github_revision_for_version(id, platform, version);
    }
    let tool = if id == "media-ffmpeg" {
        Tool::Media
    } else {
        Tool::Assistant
    };
    let package = runtime_tools::available(tool)
        .find(|pack| tool == Tool::Media || id == format!("assistant-{}", pack.backend.as_str()));
    let root = crate::preferences::preference_file()
        .and_then(|path| path.parent().map(|dir| dir.join("runtimes")));
    let installed = package.map(|pack| {
        root.as_deref()
            .map_or(pack, |root| runtime_tools::installed_pin(root, pack))
    });
    if id == "media-ffmpeg" {
        if installed.is_some_and(|p| p.id == "ffmpeg-lgpl-9.1-20261216") {
            return Some(890_731_434);
        }
        if installed.is_some_and(|p| p.id == "ffmpeg-lgpl-9.1-20261203") {
            return Some(827_170_404);
        }
        if installed.is_some_and(|p| p.id == "ffmpeg-lgpl-9.1") {
            return Some(812_654_893);
        }
        return runtimes::github_packaged_baseline(id, platform);
    }
    installed.and_then(|pack| runtimes::github_revision_for_version(id, platform, pack.version))
}

fn include_managed_cuda(
    ids: &mut BTreeSet<String>,
    platform: RuntimePlatform,
    pinned_root: Option<&Path>,
) -> Option<u64> {
    if platform != RuntimePlatform::WindowsX86_64 {
        return None;
    }
    let version = sonafolio_speech::managed_runtime::installed_cuda_version(pinned_root?)?;
    let revision = runtimes::github_revision_for_version("speech-cuda", platform, version)?;
    ids.insert("speech-cuda".into());
    Some(revision)
}

fn discover_offer(
    platform: RuntimePlatform,
    id: &str,
    revision: Option<u64>,
    cancel: &AtomicBool,
) -> io::Result<Option<Offer>> {
    match id {
        "speakers" | "speech-openvino" => {
            components::discover(platform, id, revision, cancel).map(|p| p.map(Offer::Component))
        }
        "media-ffmpeg" if platform == RuntimePlatform::MacosAarch64 => {
            components::discover(platform, id, revision, cancel).map(|p| p.map(Offer::Component))
        }
        _ => GithubRuntimeProvider
            .discover(platform, id, revision, cancel)
            .map(|p| p.map(Offer::Github)),
    }
}

/// Install from the same publisher recipe used by background updates. A missing
/// offer permits the caller to use its qualified bootstrap package.
pub(super) fn install_first(
    id: &str,
    model: Option<&(PathBuf, &'static str)>,
    legacy_root: Option<&Path>,
    cancel: &AtomicBool,
    progress: &impl Fn(InstallProgress),
) -> io::Result<Option<PathBuf>> {
    let Some((root, platform)) = cache_root().zip(RuntimePlatform::current()) else {
        return Ok(None);
    };
    if let Some(path) = runtimes::latest_path(&root, id)? {
        return Ok(Some(path));
    }
    let offer = match discover_offer(platform, id, None, cancel) {
        Ok(offer) => offer,
        Err(_)
            if !runtimes::catalog::enabled()
                && !id.starts_with("assistant-rocm-")
                && !cancel.load(Ordering::Acquire) =>
        {
            return Ok(None);
        }
        Err(error) => return Err(error),
    };
    offer
        .map(|offer| offer.install(&root, model, legacy_root, cancel, progress))
        .transpose()
}

fn discover(
    root: &Path,
    platform: RuntimePlatform,
    mut ids: BTreeSet<String>,
    held: &BTreeMap<String, u64>,
    cancel: &AtomicBool,
) -> Inventory {
    let mut result = Inventory {
        offers: Vec::new(),
        installed: known_installed(root, platform),
        errors: Vec::new(),
    };
    // Onboarding and offline installs predate the versioned background-update store.
    let cuda_revision = include_managed_cuda(
        &mut ids,
        platform,
        crate::speech_engines::runtime_root().as_deref(),
    );
    for id in ids {
        if cancel.load(Ordering::Acquire) {
            break;
        }
        let offer = (|| {
            if matches!(
                id.as_str(),
                "speech-cpu"
                    | "speech-metal"
                    | "speech-coreml"
                    | "speech-openvino"
                    | "speech-opencl"
                    | "speech-vulkan"
                    | "speech-cuda"
            ) || id.starts_with("speech-rocm-")
            {
                let models = health::local_whisper_candidates()?;
                if !models.iter().any(|model| match id.as_str() {
                    "speech-coreml" => sonafolio_speech::has_coreml_encoder(&model.path),
                    "speech-openvino" => {
                        sonafolio_speech::openvino::model_name(&model.path).is_ok()
                    }
                    _ => true,
                }) {
                    return Ok(None);
                }
            }
            let active = installed(root, &id)?;
            let revision = active.map(|(revision, _)| revision).or_else(|| {
                if id == "speech-cuda" {
                    cuda_revision
                } else {
                    legacy_revision(platform, &id)
                }
            });
            let revision = revision.max(held.get(&id).copied());
            discover_offer(platform, &id, revision, cancel)
        })();
        match offer {
            Ok(Some(offer)) => result.offers.push(offer),
            Ok(None) => (),
            Err(e) => result.errors.push(format!("{id} · {e}")),
        }
    }
    result
}

impl Reader {
    pub(super) fn recommended_downloads(&self) -> Vec<(&'static str, u64)> {
        let Some(platform) = RuntimePlatform::current() else {
            return Vec::new();
        };
        self.recommended_components()
            .into_iter()
            .filter(|id| active_path(id).is_none())
            .filter_map(|id| {
                runtimes::catalog::cached_bytes(id)
                    .or_else(|| match id {
                        "speech-metal" | "speech-coreml" => Some(4_000_000),
                        "speech-cpu" => Some(match platform {
                            RuntimePlatform::LinuxX86_64 => 10_413_708,
                            RuntimePlatform::LinuxAarch64 => 4_623_550,
                            RuntimePlatform::WindowsAarch64 => 4_379_517,
                            RuntimePlatform::WindowsX86_64 | RuntimePlatform::MacosAarch64 => {
                                9_168_428
                            }
                        }),
                        "speech-vulkan" if platform == RuntimePlatform::LinuxX86_64 => {
                            Some(30_981_577)
                        }
                        "speech-cuda" if platform == RuntimePlatform::LinuxX86_64 => {
                            Some(512_313_289)
                        }
                        "speech-vulkan" => Some(26_500_000),
                        "assistant-vulkan" => Some(39_000_000),
                        "speech-cuda" => Some(735_571_214),
                        "media-ffmpeg" if platform == RuntimePlatform::MacosAarch64 => {
                            Some(57_164_381)
                        }
                        _ => components::baseline_bytes(platform, id),
                    })
                    .map(|bytes| (id, bytes))
            })
            .collect()
    }
    fn recommended_components(&self) -> Vec<&'static str> {
        let mut ids = Vec::new();
        if self.local_setup.decoder().is_none()
            && (publisher_supports("media-ffmpeg")
                || cfg!(all(target_os = "macos", target_arch = "aarch64")))
        {
            ids.push("media-ffmpeg");
        }
        if self.speakers.automatic && sonafolio_speakers::LocalSpeakers::discover().is_err() {
            ids.push("speakers");
        }
        let cuda = self.recording.engines.onboarding_cuda_asset().is_some();
        let suggested = self.recording.engines.suggested_runtime_pack_ids();
        if suggested.iter().any(|id| id == "speech-cpu") {
            ids.push("speech-cpu");
        }
        let accelerator = if cuda
            || (cfg!(target_os = "linux") && suggested.iter().any(|id| id == "speech-cuda"))
        {
            Some("speech-cuda")
        } else {
            [
                "speech-coreml",
                "speech-metal",
                "speech-openvino",
                "speech-opencl",
                "speech-vulkan",
            ]
            .into_iter()
            .find(|id| suggested.iter().any(|candidate| candidate == *id))
        };
        ids.extend(accelerator);
        if self.assistant.enabled
            && let Some(id) = self.local_setup.suggested_gpu()
        {
            ids.push(id);
        }
        ids.retain(|id| !self.runtime_updates.settings.removed.contains(*id));
        ids
    }

    pub(super) fn rescan_after_speech_model_download(&mut self) {
        self.runtime_updates.next_model_check = 0;
        let rocm_selected =
            self.recording.engines.preference == sonafolio_speech::managed_runtime::Compute::Rocm;
        let recommended = self.runtime_updates.settings.recommended;
        if recommended {
            let ids = self.recommended_components().into_iter().map(str::to_owned);
            self.runtime_updates
                .authorize_scan
                .get_or_insert_with(BTreeSet::new)
                .extend(ids);
            self.runtime_updates.retry_after = 0;
            self.runtime_updates.scan_requested = true;
        } else if rocm_selected || !self.runtime_updates.requested_components.is_empty() {
            self.runtime_updates.scan_requested = true;
        } else if sonafolio_speech::supports_mlx()
            && self.recording.engines.preference
                == sonafolio_speech::managed_runtime::Compute::CoreMl
            && active_path("speech-coreml").is_none()
        {
            self.runtime_updates
                .authorize_scan
                .get_or_insert_with(BTreeSet::new)
                .insert("speech-coreml".into());
            self.runtime_updates.scan_requested = true;
        }
    }

    pub(super) fn review_selected_runtimes(&mut self, cx: &mut Context<Self>) {
        let pending = [
            self.recording.engines.pending_publisher(),
            self.local_setup.pending_publisher(),
        ];
        for id in pending.into_iter().flatten() {
            if !self.runtime_updates.requested_components.contains(&id)
                && !self
                    .runtime_updates
                    .offers
                    .iter()
                    .any(|offer| offer.id() == id)
            {
                self.review_runtime_component(&id, cx);
            }
        }
    }

    pub(super) fn review_runtime_component(&mut self, id: &str, cx: &mut Context<Self>) {
        self.runtime_updates
            .requested_components
            .insert(id.to_owned());
        self.runtime_updates
            .errors
            .retain(|error| !error.starts_with(&format!("{id} ·")));
        self.runtime_updates.retry_after = 0;
        self.runtime_updates.scan_requested = true;
        self.start_runtime_updates(cx);
        self.runtime_tick(cx);
        cx.notify();
    }

    pub(super) fn request_recommended_runtime_packs(&mut self, cx: &mut Context<Self>) {
        self.runtime_updates.settings.recommended = true;
        self.runtime_updates.retry_after = 0;
        self.runtime_updates.scan_requested = true;
        self.runtime_updates.authorize_scan = Some(
            self.recommended_components()
                .into_iter()
                .map(str::to_owned)
                .collect(),
        );
        self.save_preferences();
        self.start_runtime_updates(cx);
        self.runtime_tick(cx);
    }

    pub(super) fn request_media_runtime(&mut self, cx: &mut Context<Self>) {
        self.request_runtime_component("media-ffmpeg", cx);
    }

    pub(super) fn request_speaker_runtime(&mut self, cx: &mut Context<Self>) {
        self.request_runtime_component("speakers", cx);
    }

    pub(super) fn request_runtime_component(&mut self, component: &str, cx: &mut Context<Self>) {
        self.runtime_updates
            .authorize_scan
            .get_or_insert_with(BTreeSet::new)
            .insert(component.to_owned());
        self.runtime_updates.retry_after = 0;
        self.runtime_updates.scan_requested = true;
        self.start_runtime_updates(cx);
        self.runtime_tick(cx);
        cx.notify();
    }

    pub(super) fn start_runtime_updates(&mut self, cx: &mut Context<Self>) {
        let Some(platform) = RuntimePlatform::current() else {
            return;
        };
        if self.runtime_updates.started {
            return;
        }
        self.runtime_updates.started = true;
        if let Some(root) = cache_root() {
            cx.spawn(async move |reader, cx| {
                let versions = cx
                    .background_spawn(async move { known_installed(&root, platform) })
                    .await;
                _ = reader.update(cx, |reader, cx| {
                    if reader.runtime_updates.installed.is_empty() {
                        reader.runtime_updates.installed = versions;
                        cx.notify();
                    }
                });
            })
            .detach();
        }
        self.recording.engines.refresh(cx);
        self.refresh_local_setup(cx);
        if self.runtime_updates.settings.mode == Mode::Automatic
            && self
                .recording
                .engines
                .suggested_runtime_pack_ids()
                .iter()
                .any(|id| id == "speech-cpu")
        {
            self.runtime_updates.scan_requested = true;
        }
        cx.spawn(async move |reader, cx| {
            let mut delay = Duration::from_secs(2);
            loop {
                cx.background_executor().timer(delay).await;
                let Ok(next) = reader.update(cx, |reader, cx| {
                    reader.runtime_tick(cx);
                    reader.app_update_tick(cx);
                    if reader
                        .runtime_updates
                        .job
                        .as_ref()
                        .is_some_and(|job| job.installing)
                    {
                        cx.notify();
                    }
                    let manager = &reader.runtime_updates;
                    if manager.job.as_ref().is_some_and(|job| job.installing) {
                        Duration::from_millis(350)
                    } else if manager.job.is_some()
                        || manager.scan_requested
                        || !manager.approved_offers.is_empty()
                        || (manager.settings.mode == Mode::Automatic && !manager.offers.is_empty())
                    {
                        Duration::from_secs(2)
                    } else {
                        Duration::from_secs(60)
                    }
                }) else {
                    break;
                };
                delay = next;
            }
        })
        .detach();
    }

    pub(super) fn pause_runtime_install(&self) {
        if let Some(job) = self
            .runtime_updates
            .job
            .as_ref()
            .filter(|job| job.installing)
        {
            job.cancel.store(true, Ordering::Release);
        }
    }

    fn remove_pack(&mut self, id: String, revision: u64, cx: &mut Context<Self>) {
        if !self.runtime_idle() || self.runtime_updates.job.is_some() {
            return;
        }
        let Some(root) = cache_root() else { return };
        if self.runtime_updates.removing.as_ref() != Some(&id) {
            self.runtime_updates.removing = Some(id);
            cx.notify();
            return;
        }
        self.runtime_updates.removing = None;
        let cancel = Arc::new(AtomicBool::new(false));
        self.runtime_updates.job = Some(Job {
            cancel: cancel.clone(),
            installing: true,
            checking_models: false,
            transfer: None,
        });
        cx.spawn(async move |reader, cx| {
            let component = id.clone();
            let result = cx
                .background_spawn(async move {
                    runtimes::retire(&root, &component, revision, |path| {
                        if cancel.load(Ordering::Acquire) {
                            return Err(io::Error::from(io::ErrorKind::Interrupted));
                        }
                        #[cfg(target_os = "linux")]
                        {
                            let status = std::process::Command::new("/usr/bin/gio")
                                .arg("trash")
                                .arg("--")
                                .arg(path)
                                .status()?;
                            if !status.success() {
                                return Err(io::Error::other("Could not move runtime to Trash"));
                            }
                            Ok(())
                        }
                        #[cfg(not(target_os = "linux"))]
                        crate::system_trash::move_to_trash(path)
                    })
                })
                .await;
            _ = reader.update(cx, |reader, cx| {
                let updates = &mut reader.runtime_updates;
                updates.job = None;
                match result {
                    Ok(()) => {
                        updates.installed.retain(|i| i.id != id);
                        updates.offers.retain(|o| o.id() != id);
                        updates.settings.held_revisions.remove(&id);
                        updates.approved_offers.remove(&id);
                        updates.requested_components.remove(&id);
                        updates.settings.removed.insert(id);
                        reader.recording.engines.refresh(cx);
                        reader.refresh_local_setup(cx);
                        reader.scan_models(cx);
                        reader.save_preferences();
                    }
                    Err(e) => updates.errors.push(format!("{id} · {e}")),
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn restore_runtime(&mut self, id: String, revision: u64, cx: &mut Context<Self>) {
        if self.runtime_updates.job.is_some() || !self.runtime_idle() {
            return;
        }
        let Some(root) = cache_root() else {
            return;
        };
        let cancel = Arc::new(AtomicBool::new(false));
        let model = self.local_setup.health_model();
        let legacy_root = self.recording.engines.fastflowlm_legacy_root();
        self.runtime_updates.job = Some(Job {
            cancel: cancel.clone(),
            installing: true,
            checking_models: false,
            transfer: None,
        });
        cx.notify();
        cx.spawn(async move |reader, cx| {
            let result = cx
                .background_spawn({
                    let id = id.clone();
                    async move {
                        let held = runtimes::active_version(&root, &id)?
                            .ok_or_else(|| io::Error::other("Missing active runtime"))?
                            .0;
                        runtimes::rollback(&root, &id, revision, |p| {
                            health::verify(&id, p, model.as_ref(), legacy_root.as_deref(), &cancel)
                        })?;
                        Ok::<_, io::Error>(held)
                    }
                })
                .await;
            _ = reader.update(cx, |reader, cx| {
                reader.runtime_updates.job = None;
                match result {
                    Ok(held) => {
                        reader
                            .runtime_updates
                            .settings
                            .held_revisions
                            .insert(id.clone(), held);
                        reader.runtime_updates.scan_requested = true;
                        reader.runtime_updates.offers.retain(|o| o.id() != id);
                        reader.recording.engines.refresh(cx);
                        reader.refresh_local_setup(cx);
                        reader.scan_models(cx);
                        reader.save_preferences();
                    }
                    Err(e) => reader.runtime_updates.errors.push(format!("{id} · {e}")),
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn app_update_idle(&self) -> bool {
        self.runtime_idle()
            && self.runtime_updates.job.is_none()
            && !self.loading
            && self.onboarding.is_none()
    }

    fn runtime_idle(&self) -> bool {
        !self.recording.busy_with_audio()
            && !self.assistant.generating()
            && !self.chat_working()
            && !self.related_search_working()
            && !self.speaker_detection_running()
            && !self.local_setup.installing()
            && !self.recording.downloading_tools()
            && !self.assistant_testing()
            && !self.recording.model_guide.testing_models()
            && !self.notebook_drafting()
    }

    pub(crate) fn setup_space_available(&self, bytes: u64) -> bool {
        bytes == 0
            || cache_root()
                .and_then(|path| sonafolio_recorder::available_bytes(&path).ok())
                .is_none_or(|free| free >= bytes.saturating_mul(2))
    }

    fn plan_idle_setup(&mut self, cx: &mut Context<Self>) {
        use crate::runtime_setup::Resource;
        use sonafolio_speech::{SpeechAccelerator, model_storage::CatalogModel};
        let accelerator = self
            .recording
            .engines
            .supports_openvino_hardware()
            .then_some(SpeechAccelerator::OpenVino);
        let fast = self
            .recording
            .engines
            .supports_amd_fastflowlm_device()
            .then(|| self.recording.engines.onboarding_fastflowlm_asset())
            .flatten();
        let guide = &self.recording.model_guide;
        let mut stages = guide.onboarding_stages();
        if !self.recording.refine_after_recording {
            stages[1] = None;
        }
        let mut models = guide.onboarding_download_models(&stages, accelerator);
        let mut resources = self.local_setup.onboarding_download_resources(fast);
        let settings = &self.runtime_updates.settings;
        let allowed = |m: CatalogModel| !settings.excluded_models.contains(&format!("{m:?}"));
        models.retain(|m| allowed(CatalogModel::Speech(m.family)));
        resources.retain(|r| match r {
            Resource::Model(m) => self.assistant.enabled && allowed(CatalogModel::Assistant(*m)),
            Resource::EmbeddingModel(m) => allowed(CatalogModel::Search(*m)),
            Resource::Package(_) => {
                (self.assistant.enabled || self.local_setup.semantic_enabled())
                    && r.package_id().is_none_or(|id| {
                        !settings.removed.contains(&id)
                            && !settings.held_revisions.contains_key(&id)
                    })
            }
            Resource::WhisperRuntime(_) => !settings.removed.contains("speech-fastflowlm"),
            Resource::SlideText(m) => allowed(CatalogModel::SlideText(*m)),
        });
        let bytes = models
            .iter()
            .map(|m| crate::model_guide::speech_model_download_bytes(m, accelerator))
            .sum::<u64>()
            + resources.iter().map(|r| r.bytes()).sum::<u64>()
            + self
                .recommended_downloads()
                .iter()
                .filter(|(id, _)| {
                    !resources
                        .iter()
                        .any(|r| r.package_id().as_deref() == Some(*id))
                })
                .map(|(_, b)| *b)
                .sum::<u64>();
        self.runtime_updates.planned = true;
        self.runtime_updates.planned_bytes = bytes;
        if !self.setup_space_available(bytes) {
            self.runtime_updates.settings.setup_paused = true;
            self.runtime_updates
                .errors
                .push(crate::appearance::language(cx).text("setup-space").into());
            cx.notify();
            return;
        }
        let first = !self.runtime_updates.settings.recommended;
        self.runtime_updates.settings.recommended = true;
        self.runtime_updates.scan_requested |= first || bytes > 0;
        if first && let Err(e) = self.try_save_preferences() {
            self.runtime_updates.settings.recommended = false;
            self.status = e.to_string();
            cx.notify();
            return;
        }
        if models.is_empty() && resources.is_empty() {
            return;
        }
        if accelerator.is_some() {
            self.local_setup
                .set_onboarding_speech_models(models.clone());
        }
        if fast.is_none() {
            self.start_onboarding_model_downloads(models, cx);
        }
        self.local_setup_recommended(resources, cx);
        cx.notify();
    }

    fn runtime_tick(&mut self, cx: &mut Context<Self>) {
        if let Some(job) = &self.runtime_updates.job {
            if job.installing && !self.runtime_idle() {
                job.cancel.store(true, Ordering::Release);
            }
            return;
        }
        let s = &self.runtime_updates;
        if !self.runtime_idle() || self.local_setup.scanning() {
            return;
        }
        if s.should_plan()
            && self.onboarding.is_none()
            && !self.loading
            && self.recording.model_guide.scan_ready()
        {
            self.plan_idle_setup(cx);
            return;
        }
        let has_offer = s.offers.iter().any(|offer| {
            s.offer_is_authorized(offer.id(), offer.revision())
                && self.runtime_offer_ready(offer.id())
        });
        match s.next_work(now(), has_offer) {
            Some(Work::Scan) => self.scan_runtime_updates(cx),
            Some(Work::Install) => self.install_runtime_update(cx),
            None if self.check_managed_models_when_due(cx) => (),
            None if self.runtime_updates.settings.recommended
                && self.runtime_updates.settings.mode == Mode::Automatic
                && self.runtime_updates.retry_after <= now() =>
            {
                self.calibrate_speech_if_idle(cx);
                if !self.recording.model_guide.testing_models() {
                    self.calibrate_assistant_if_idle(cx);
                }
            }
            None => (),
        }
    }

    fn scan_runtime_updates(&mut self, cx: &mut Context<Self>) {
        let Some((root, platform)) = cache_root().zip(RuntimePlatform::current()) else {
            return;
        };
        let mut ids: BTreeSet<_> = self.local_setup.updatable_packages().into_iter().collect();
        if self.runtime_updates.settings.recommended
            && self
                .recording
                .engines
                .suggested_runtime_pack_ids()
                .iter()
                .any(|id| id == "speech-cpu")
        {
            ids.insert("speech-cpu".into());
        }
        if self.runtime_updates.settings.recommended {
            ids.extend(self.recommended_components().into_iter().map(str::to_owned));
        }
        ids.extend(self.runtime_updates.requested_components.iter().cloned());
        let authorize_scan = self.runtime_updates.authorize_scan.take();
        if let Some(components) = &authorize_scan {
            ids.extend(components.iter().cloned());
        }
        for &id in COMPONENTS {
            if root.join(id).is_dir() {
                ids.insert(id.into());
            }
        }
        if let Some(id) = self.recording.engines.rocm_runtime_id()
            && (self.recording.engines.preference
                == sonafolio_speech::managed_runtime::Compute::Rocm
                || root.join(&id).is_dir())
        {
            ids.insert(id);
        }
        // FLM uses a separate verified model store. Only update users who have provisioned it.
        if self
            .recording
            .engines
            .calibration_engines(None)
            .iter()
            .any(|e| e.backend == sonafolio_speech::managed_runtime::Compute::FastFlowLmNpu)
        {
            ids.insert("speech-fastflowlm".into());
        }
        ids.retain(|id| {
            !self.runtime_updates.settings.removed.contains(id)
                || self.runtime_updates.requested_components.contains(id)
                || authorize_scan.as_ref().is_some_and(|s| s.contains(id))
                || active_path(id).is_some()
        });
        let held = self.runtime_updates.settings.held_revisions.clone();
        self.runtime_updates.scan_requested = false;
        let cancel = Arc::new(AtomicBool::new(false));
        self.runtime_updates.job = Some(Job {
            cancel: cancel.clone(),
            installing: false,
            checking_models: false,
            transfer: None,
        });
        cx.notify();
        cx.spawn(async move |reader, cx| {
            let result = cx
                .background_spawn({
                    let cancel = cancel.clone();
                    async move { discover(&root, platform, ids, &held, &cancel) }
                })
                .await;
            _ = reader.update(cx, |reader, cx| {
                let updates = &mut reader.runtime_updates;
                updates.job = None;
                if !cancel.load(Ordering::Acquire) {
                    updates.settings.pending = !result.offers.is_empty();
                    updates.offers = result.offers;
                    updates.installed = result.installed;
                    updates.errors = result.errors;
                    updates.approved_offers.retain(|id, revision| {
                        updates
                            .offers
                            .iter()
                            .any(|offer| offer.id() == id && offer.revision() == *revision)
                    });
                    if let Some(components) = authorize_scan {
                        updates.approved_offers.extend(
                            updates
                                .offers
                                .iter()
                                .filter(|offer| components.contains(offer.id()))
                                .map(|offer| (offer.id().to_owned(), offer.revision())),
                        );
                    }
                    if updates.errors.is_empty() {
                        updates.settings.last_checked = now();
                        updates.next_discovery = 0;
                    } else {
                        updates.next_discovery = now() + 3600;
                    }
                    reader.save_preferences();
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn runtime_offer_ready(&self, id: &str) -> bool {
        !id.starts_with("assistant-rocm-") || self.local_setup.health_model().is_some()
    }

    fn install_runtime_update(&mut self, cx: &mut Context<Self>) {
        let Some(offer) = self
            .runtime_updates
            .offers
            .iter()
            .find(|offer| {
                self.runtime_updates
                    .offer_is_authorized(offer.id(), offer.revision())
                    && self.runtime_offer_ready(offer.id())
            })
            .cloned()
        else {
            return;
        };
        let Some(root) = cache_root() else {
            return;
        };
        let cancel = Arc::new(AtomicBool::new(false));
        let model = self.local_setup.health_model();
        let legacy_root = self.recording.engines.fastflowlm_legacy_root();
        let progress = Arc::new(Mutex::new(InstallProgress::Preparing));
        self.runtime_updates.job = Some(Job {
            cancel: cancel.clone(),
            installing: true,
            checking_models: false,
            transfer: Some((offer.id().to_owned(), progress.clone())),
        });
        self.download_started(crate::notifications::Download::Publisher, cx);
        cx.spawn(async move |reader, cx| {
            let (result, previous, phase, entry) = cx
                .background_spawn({
                    let offer = offer.clone();
                    let cancel = cancel.clone();
                    async move {
                        let result = offer.install(
                            &root,
                            model.as_ref(),
                            legacy_root.as_deref(),
                            &cancel,
                            &|phase| {
                                *progress.lock().unwrap_or_else(|e| e.into_inner()) = phase;
                            },
                        );
                        let phase = *progress.lock().unwrap_or_else(|e| e.into_inner());
                        if result.is_ok() && !cancel.load(Ordering::Acquire) {
                            let _ = runtimes::prune_obsolete_versions(
                                &root,
                                offer.id(),
                                Duration::from_secs(DAY * 7),
                            );
                        }
                        let previous = runtimes::previous_revision(&root, offer.id())
                            .ok()
                            .flatten();
                        let entry = installed(&root, offer.id())
                            .ok()
                            .flatten()
                            .map(|(_, item)| item);
                        (result, previous, phase, entry)
                    }
                })
                .await;
            _ = reader.update(cx, |reader, cx| {
                use crate::notifications::{Download, Outcome};
                let updates = &mut reader.runtime_updates;
                updates.job = None;
                let mut detail = None;
                let outcome = match result {
                    Ok(path) => {
                        if offer.id() == "speakers"
                            && path
                                .parent()
                                .and_then(Path::parent)
                                .is_some_and(|root| root.join("speaker-cuda-unavailable").is_file())
                        {
                            detail = Some(
                                crate::appearance::language(cx)
                                    .text("speaker-cuda-unavailable")
                                    .to_owned(),
                            );
                        }
                        updates.approved_offers.remove(offer.id());
                        updates.requested_components.remove(offer.id());
                        updates.offers.retain(|p| p.id() != offer.id());
                        updates
                            .installed
                            .retain(|installed| installed.id != offer.id());
                        updates.settings.held_revisions.remove(offer.id());
                        updates.settings.removed.remove(offer.id());
                        updates.installed.push(entry.unwrap_or_else(|| Installed {
                            bytes: 0,
                            revision: offer.revision(),
                            id: offer.id().into(),
                            version: offer.version().into(),
                            previous,
                        }));
                        updates.settings.pending = !updates.offers.is_empty();
                        reader.save_preferences();
                        reader.recording.engines.refresh(cx);
                        reader.refresh_local_setup(cx);
                        reader.scan_models(cx);
                        Outcome::Ready
                    }
                    Err(e)
                        if e.kind() == io::ErrorKind::Interrupted
                            || cancel.load(Ordering::Acquire) =>
                    {
                        Outcome::Cancelled
                    }
                    Err(e) => {
                        updates.approved_offers.remove(offer.id());
                        updates.requested_components.insert(offer.id().into());
                        updates.errors.push(format!(
                            "{} · {} · {e}",
                            offer.id(),
                            view::phase_label(phase, crate::appearance::language(cx))
                        ));
                        updates.offers.retain(|p| p.id() != offer.id());
                        updates.retry_after = now() + 300;
                        updates.settings.pending = !updates.offers.is_empty();
                        reader.save_preferences();
                        Outcome::Failed
                    }
                };
                reader.download_finished(
                    Download::Publisher,
                    view::name(offer.id()),
                    outcome,
                    detail,
                    cx,
                );
            });
        })
        .detach();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(all(windows, target_arch = "x86_64"))]
    #[test]
    fn first_background_check_finds_cuda_in_the_onboarding_store() {
        use sha2::{Digest, Sha256};
        use sonafolio_speech::managed_runtime::{self, Compute};
        let win = RuntimePlatform::WindowsX86_64;
        let root = tempfile::tempdir().unwrap();
        let mut ids = BTreeSet::new();
        assert_eq!(include_managed_cuda(&mut ids, win, Some(root.path())), None);
        assert!(ids.is_empty());
        let asset = managed_runtime::available()
            .iter()
            .find(|asset| asset.backend == Compute::Cuda)
            .unwrap();
        let directory = root
            .path()
            .join("whisper.cpp")
            .join(format!("cuda-{}", asset.version));
        std::fs::create_dir_all(&directory).unwrap();
        let bytes = b"fixture";
        std::fs::write(directory.join("whisper-cli.exe"), bytes).unwrap();
        let manifest = serde_json::json!({
            "backend": "cuda", "version": asset.version, "archive_sha256": asset.sha256,
            "files": [{"name": "whisper-cli.exe", "bytes": bytes.len(), "sha256": hex::encode(Sha256::digest(bytes))}]
        });
        std::fs::write(
            directory.join("sonafolio-runtime.json"),
            manifest.to_string(),
        )
        .unwrap();
        assert_eq!(
            include_managed_cuda(&mut ids, win, Some(root.path())),
            runtimes::github_revision_for_version("speech-cuda", win, asset.version)
        );
        assert!(ids.contains("speech-cuda"));
    }

    #[test]
    fn legacy_media_and_npu_packs_already_have_a_publisher_revision() {
        let win = RuntimePlatform::WindowsX86_64;
        assert_eq!(
            legacy_revision(win, "media-ffmpeg"),
            runtimes::github_packaged_baseline("media-ffmpeg", win)
        );
        assert!(legacy_revision(win, "speech-fastflowlm").is_some());
        assert_eq!(legacy_revision(win, "speakers"), None);
    }

    #[test]
    fn background_setup_honors_manual_and_paused_preferences() {
        let mut manager = Manager::new(serde_json::from_str("{}").unwrap());
        assert!(manager.should_plan());
        manager.planned = true;
        assert!(!manager.should_plan());
        for json in [
            r#"{"mode":"manual"}"#,
            r#"{"mode":"notify"}"#,
            r#"{"setupPaused":true}"#,
        ] {
            let manager = Manager::new(serde_json::from_str(json).unwrap());
            assert!(!manager.should_plan());
        }
    }

    #[test]
    fn manually_selected_package_requires_approval_even_in_automatic_mode() {
        let mut manager = Manager::new(Settings {
            mode: Mode::Automatic,
            ..Settings::default()
        });
        let id = "assistant-rocm-gfx1201";
        manager.requested_components.insert(id.into());
        assert!(!manager.offer_is_authorized(id, 12));
        manager.approved_offers.insert(id.into(), 12);
        assert!(manager.offer_is_authorized(id, 12));
        assert!(!manager.offer_is_authorized(id, 13));
        assert!(manager.offer_is_authorized("speech-vulkan", 12));
    }

    #[test]
    fn install_approval_applies_only_to_the_requested_revision() {
        for mode in [Mode::Notify, Mode::Manual] {
            let mut manager = Manager::new(Settings {
                mode,
                ..Settings::default()
            });
            manager.approved_offers.insert("speakers".into(), 12);
            assert!(manager.offer_is_authorized("speakers", 12));
            assert!(!manager.offer_is_authorized("speakers", 13));
            assert!(!manager.offer_is_authorized("media-ffmpeg", 12));
            manager.clear_install_approval();
            assert!(!manager.offer_is_authorized("speakers", 12));
        }
    }

    #[test]
    fn one_offline_publisher_does_not_block_known_updates_or_spin() {
        let mut manager = Manager::new(Settings::default());
        let today = DAY * 10;
        manager.next_discovery = today + 3600;
        assert_eq!(manager.next_work(today, true), Some(Work::Install));
        manager.settings.mode = Mode::Notify;
        assert_eq!(manager.next_work(today, false), None);
        assert_eq!(manager.next_work(today, true), Some(Work::Install));
        assert_eq!(manager.next_work(today, false), None);
        manager.settings.mode = Mode::Manual;
        assert_eq!(manager.next_work(today + DAY, false), None);
        manager.scan_requested = true;
        assert_eq!(manager.next_work(today, false), Some(Work::Scan));
    }
}
