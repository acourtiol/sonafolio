use super::{
    Reader,
    appearance::{Language, language},
    button,
    model_guide::{default_models, priority_label, size_label},
    preferences::{Preferences, RuntimeFiles, SemanticPreferences, preference_file},
    semantic_search,
    speech_engines::graphics_memory,
};
use gpui::{AnyElement, Context, Role, div, prelude::*};
use sonafolio_app_updates::runtimes::InstallProgress;
use sonafolio_assistant::SummaryRuntime;
use sonafolio_speech::{
    catalog::{AssistantModel, EmbeddingModel, ModelCandidate, Priority},
    download_assistant_model, download_catalog_component,
    managed_runtime::{Compute, RuntimeAsset},
    model_storage::{CatalogModel, SlideTextModel},
    routing::{Device, reported_device},
    runtime_tools::{self, Package, Tool},
};
use std::{
    collections::VecDeque,
    io,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::Duration,
};

const GIB: u64 = 1024 * 1024 * 1024;
pub(super) const LIVE_ASSISTANT_ATTEMPT: Duration = Duration::from_secs(22);

mod calibration;

pub(super) struct LocalSetup {
    custom: RuntimeFiles,
    custom_media: Option<PathBuf>,
    compute: Compute,
    model: Option<AssistantModel>,
    priority: Priority,
    semantic: SemanticPreferences,
    inventory: Inventory,
    scanning: bool,
    transfer: Option<Arc<Transfer>>,
    failed_download: Option<(Resource, String)>,
    onboarding_resources: VecDeque<Resource>,
    onboarding_speech_models: Vec<ModelCandidate>,
    onboarding_active: bool,
    onboarding_pending: bool,
    onboarding_failed: bool,
    calibration: calibration::State,
}

#[derive(Default)]
struct Inventory {
    litert: Option<&'static str>,
    assistant_engines: Vec<(Compute, PathBuf)>,
    media_engine: Option<PathBuf>,
    models: Vec<(AssistantModel, PathBuf)>,
    embedding_models: Vec<(EmbeddingModel, PathBuf)>,
    acceleration: Vec<(Compute, u64)>,
    available_ram: u64,
    total_ram: u64,
    device: String,
    benchmarks: calibration::Benchmarks,
}

pub(super) struct AssistantEngine {
    pub runtime: SummaryRuntime,
    pub context: u32,
    pub model: PathBuf,
    pub sha256: Option<&'static str>,
}

type InstalledEngine<'a> = (Compute, &'a Path);

struct AssistantRoute<'a> {
    primary: InstalledEngine<'a>,
    fallbacks: Vec<InstalledEngine<'a>>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum AssistantTask {
    Question,
    Summary,
}

#[derive(Clone, Copy)]
pub(super) enum Resource {
    Cohere { nano: bool, bytes: u64 },
    LiteRt(&'static str),
    Package(&'static Package),
    WhisperRuntime(&'static RuntimeAsset),
    Model(AssistantModel),
    EmbeddingModel(EmbeddingModel),
    SlideText(SlideTextModel),
}

struct Transfer {
    resource: Resource,
    cancelled: AtomicBool,
    received: AtomicU64,
    publisher_progress: std::sync::Mutex<Option<InstallProgress>>,
}

impl Resource {
    pub(super) fn cohere(nano: bool, bytes: u64) -> Option<Self> {
        if !sonafolio_speech::cohere_install::available() || models_root().is_none() {
            return None;
        }
        Some(Self::Cohere { nano, bytes })
    }

    pub(super) fn package_id(self) -> Option<String> {
        match self {
            Self::Package(package) => runtime_component_id(package),
            _ => None,
        }
    }

    pub(super) fn bytes(self) -> u64 {
        match self {
            Self::Package(package) => self
                .package_id()
                .and_then(|id| sonafolio_app_updates::runtimes::catalog::cached_bytes(&id))
                .unwrap_or(package.bytes),
            Self::Cohere { bytes, .. } => bytes,
            Self::WhisperRuntime(asset) => asset.bytes,
            Self::Model(model) => model.bytes(),
            Self::EmbeddingModel(model) => model.bytes(),
            Self::LiteRt(name) => sonafolio_assistant::litert::setup::bytes(name),
            Self::SlideText(model) => CatalogModel::SlideText(model).download_bytes(),
        }
    }

    pub(super) fn label(self, locale: Language) -> &'static str {
        match self {
            Self::Package(package) if package.tool == Tool::Media => locale.text("media-decoder"),
            Self::Package(_) => locale.text("assistant-engine"),
            Self::WhisperRuntime(asset) if asset.backend == Compute::FastFlowLmNpu => {
                locale.text("fastflowlm-amd-xdna2-npu")
            }
            Self::WhisperRuntime(asset) if asset.backend == Compute::Cuda => {
                locale.text("nvidia-cuda-transcription")
            }
            Self::Cohere { nano: true, .. } => "Cohere Transcribe 2 Nano",
            Self::Cohere { nano: false, .. } => "Cohere Transcribe 2",
            Self::WhisperRuntime(_) => locale.text("whisper-engine"),
            Self::Model(model) => model.label(),
            Self::EmbeddingModel(model) => model.label(),
            Self::LiteRt(_) => locale.text("litert-assistant"),
            Self::SlideText(model) => crate::model_library::slide_model_label(model, locale),
        }
    }

    fn install(
        self,
        transfer: &Transfer,
        health_model: Option<&(PathBuf, &'static str)>,
    ) -> io::Result<PathBuf> {
        let cancelled = &transfer.cancelled;
        let received = &transfer.received;
        let missing_folder = || io::Error::other("The local app folder is unavailable.");
        match self {
            Self::Package(package) => {
                if let Some(path) = crate::runtime_updates::install_first(
                    &runtime_component_id(package).ok_or_else(|| {
                        io::Error::other("No compatible publisher engine for this device.")
                    })?,
                    health_model,
                    None,
                    cancelled,
                    &|phase| {
                        *transfer
                            .publisher_progress
                            .lock()
                            .unwrap_or_else(|e| e.into_inner()) = Some(phase)
                    },
                )? {
                    return Ok(path);
                }
                if package.tool == Tool::Assistant
                    && ((cfg!(target_os = "linux") && package.backend != Compute::Cpu)
                        || (cfg!(windows) && package.backend == Compute::Rocm))
                {
                    return Err(io::Error::other(
                        "The verified assistant runtime is unavailable.",
                    ));
                }
                *transfer
                    .publisher_progress
                    .lock()
                    .unwrap_or_else(|e| e.into_inner()) = None;
                runtime_tools::install(
                    &runtime_root().ok_or_else(missing_folder)?,
                    package,
                    None,
                    cancelled,
                    received,
                )
            }
            Self::Cohere { nano, bytes } => {
                let root = models_root().ok_or_else(missing_folder)?;
                sonafolio_speech::cohere_install::install_with_limit(
                    &root, nano, cancelled, received, bytes,
                )?;
                Ok(root)
            }
            Self::WhisperRuntime(asset) => sonafolio_speech::managed_runtime::install(
                &runtime_root().ok_or_else(missing_folder)?,
                asset,
                None,
                cancelled,
                received,
            ),
            Self::Model(model) => download_assistant_model(
                model,
                &models_root().ok_or_else(missing_folder)?,
                cancelled,
                received,
            ),
            Self::EmbeddingModel(model) => download_catalog_component(
                model.component_id(),
                &models_root().ok_or_else(missing_folder)?,
                cancelled,
                received,
            ),
            Self::LiteRt(name) => sonafolio_assistant::litert::setup::install(
                name,
                &crate::runtime_updates::cache_root().ok_or_else(missing_folder)?,
                cancelled,
                received,
            ),
            Self::SlideText(model) => download_catalog_component(
                model.component_id(),
                &models_root().ok_or_else(missing_folder)?,
                cancelled,
                received,
            ),
        }
    }
}

fn accelerator_profile(
    host: &str,
    os_major: u32,
    brand: &str,
    graphics: u64,
) -> Option<&'static str> {
    let brand = brand.to_lowercase();
    match host {
        "macos-aarch64" if os_major >= 27 => Some("apple"),
        "windows-aarch64" if brand.contains("snapdragon") && brand.contains('x') => {
            Some("qualcomm")
        }
        "windows-x86_64" if brand.contains("core") && brand.contains("ultra") => {
            let part = brand
                .split_whitespace()
                .find(|s| s.starts_with(['2', '3']) && s.len() >= 4)?;
            if part.starts_with('2') && part.ends_with('v') {
                Some("intel-lnl")
            } else if part.starts_with('3') {
                Some("intel-ptl")
            } else if graphics >= 15 * GIB {
                Some("nvidia")
            } else {
                None
            }
        }
        "linux-x86_64" | "windows-x86_64" if graphics >= 15 * GIB => Some("nvidia"),
        _ => None,
    }
}

fn accelerator_choices(name: &'static str) -> &'static [&'static str] {
    match name {
        "amd-e2b" => &["amd-12b", "amd-e2b"],
        "intel-ptl" => &["intel-ptl-12b", "intel-ptl"],
        "intel-lnl" => &["intel-lnl-12b", "intel-lnl"],
        "apple" => &["apple"],
        "qualcomm" => &["qualcomm"],
        "nvidia" => &["nvidia"],
        _ => &[],
    }
}

impl Inventory {
    fn scan(device: &str) -> Self {
        crate::speech_engines::check_cuda_driver();
        let mut system = sysinfo::System::new_all()
            .unwrap_or_else(|error| panic!("Could not inspect local hardware: {error}"));
        system.refresh_memory();
        let available_ram = system.available_memory();
        // Vulkan is the default GPU candidate on AMD. ROCm remains available and
        // measured benchmarks can promote it when it performs better.
        let mut acceleration: Vec<_> = [
            Compute::Metal,
            Compute::OpenCl,
            Compute::Cuda,
            Compute::Vulkan,
            Compute::Rocm,
        ]
        .into_iter()
        .filter_map(|backend| {
            graphics_memory(available_ram, backend)
                .filter(|budget| *budget >= 3 * GIB)
                .map(|budget| (backend, budget))
        })
        .collect();

        let managed = runtime_root();
        let installed = |package: &'static runtime_tools::Package| {
            runtime_component_id(package)
                .and_then(|id| crate::runtime_updates::active_path(&id))
                .or_else(|| runtime_tools::installed_executable(managed.as_deref()?, package))
        };
        let mut assistant_engines: Vec<_> = runtime_tools::available(Tool::Assistant)
            .filter_map(|package| Some((package.backend, installed(package)?)))
            .collect();
        if let Some(path) = crate::runtime_updates::active_path("assistant-opencl") {
            assistant_engines.push((Compute::OpenCl, path));
        }
        // The Apple Silicon package runs on the CPU when GPU offload is disabled.
        if let Some((_, executable)) = assistant_engines
            .iter()
            .find(|(kind, _)| *kind == Compute::Metal)
        {
            assistant_engines.push((Compute::Cpu, executable.clone()));
        }
        let media_engine =
            bundled_media().or_else(|| runtime_tools::available(Tool::Media).find_map(installed));

        let model_dirs = [
            models_root(),
            std::env::current_exe()
                .ok()
                .and_then(|path| Some(path.parent()?.join("models"))),
        ];
        let models: Vec<_> = AssistantModel::ALL
            .into_iter()
            .filter_map(|model| {
                let path = model_dirs
                    .iter()
                    .flatten()
                    .map(|dir| model.path(dir))
                    .find(|path| {
                        path.metadata()
                            .is_ok_and(|info| info.is_file() && info.len() == model.bytes())
                    })?;
                Some((model, path))
            })
            .collect();
        let embedding_models: Vec<_> = EmbeddingModel::ALL
            .into_iter()
            .filter_map(|model| {
                let path = model_dirs
                    .iter()
                    .flatten()
                    .map(|directory| model.path(directory))
                    .find(|path| {
                        path.metadata()
                            .is_ok_and(|info| info.is_file() && info.len() == model.bytes())
                    })?;
                Some((model, path))
            })
            .collect();
        if let Some((model, path)) = models.iter().min_by_key(|(model, _)| model.bytes())
            && let Some(server) = crate::runtime_updates::qualified_hexagon(
                Some(&(path.clone(), model.sha256())),
                false,
            )
        {
            assistant_engines.push((Compute::Hexagon, server));
            acceleration.insert(0, (Compute::Hexagon, available_ram));
        }
        let benchmarks = calibration::Benchmarks::scan(
            &mut system,
            device,
            &assistant_engines,
            &models,
            &embedding_models,
        );
        Self {
            litert: if cfg!(target_arch = "x86_64")
                && crate::speech_engines::detect_amd_npu_device()
            {
                Some("amd-e2b")
            } else {
                accelerator_profile(
                    &format!("{}-{}", std::env::consts::OS, std::env::consts::ARCH),
                    sysinfo::System::os_version()
                        .ok()
                        .and_then(|v| v.split('.').next()?.parse().ok())
                        .unwrap_or_default(),
                    system.cpus().first().map_or("", |cpu| cpu.brand()),
                    graphics_memory(available_ram, Compute::Cuda).unwrap_or_default(),
                )
            },
            assistant_engines,
            media_engine,
            models,
            embedding_models,
            acceleration,
            available_ram,
            total_ram: system.total_memory(),
            device: device.to_owned(),
            benchmarks,
        }
    }
}

impl LocalSetup {
    fn handle_cohere_failure(&mut self, needs_recheck: bool) {
        if needs_recheck {
            self.onboarding_failed |= self.onboarding_active;
            self.onboarding_resources.clear();
            self.onboarding_speech_models.clear();
        } else {
            self.onboarding_resources
                .retain(|resource| !matches!(resource, Resource::Cohere { .. }));
        }
    }

    pub(super) fn cohere_onboarding_resources(
        guide: &crate::model_guide::ModelGuide,
        language: sonafolio_speech::catalog::LanguagePreference,
        refine_after_recording: bool,
        eligible: bool,
    ) -> Vec<Resource> {
        let mut resources = Vec::new();
        if eligible {
            for live in [true, false] {
                if (live || refine_after_recording)
                    && guide.wants_cohere(live, language)
                    && let Some(resource) = Resource::cohere(
                        live,
                        guide.cohere_download_bytes(live, resources.is_empty()),
                    )
                {
                    resources.push(resource);
                }
            }
        }
        resources
    }

    pub fn from_preferences(preferences: &Preferences) -> Self {
        Self {
            custom: preferences.summary.clone(),
            custom_media: preferences.ffmpeg.clone(),
            compute: preferences.assistant_compute.unwrap_or_default(),
            model: preferences.assistant_model,
            priority: preferences.assistant_priority,
            semantic: preferences.semantic_search,
            inventory: Inventory::default(),
            scanning: false,
            transfer: None,
            failed_download: None,
            onboarding_resources: VecDeque::new(),
            onboarding_speech_models: Vec::new(),
            onboarding_active: false,
            onboarding_pending: preferences.local_setup_pending,
            onboarding_failed: preferences.local_setup_pending,
            calibration: calibration::State::default(),
        }
    }

    pub fn save_to(&self, preferences: &mut Preferences) {
        preferences.summary = self.custom.clone();
        preferences.ffmpeg = self.custom_media.clone();
        preferences.assistant_compute =
            (self.compute != Compute::Automatic).then_some(self.compute);
        preferences.assistant_model = self.model;
        preferences.assistant_priority = self.priority;
        preferences.semantic_search = self.semantic;
        preferences.local_setup_pending = self.onboarding_pending;
    }

    pub(super) fn health_model(&self) -> Option<(PathBuf, &'static str)> {
        self.inventory
            .models
            .iter()
            .min_by_key(|(model, _)| model.bytes())
            .map(|(model, path)| (path.clone(), model.sha256()))
    }

    pub(super) fn updatable_packages(&self) -> Vec<String> {
        let mut ids: Vec<_> = self
            .inventory
            .assistant_engines
            .iter()
            .filter(|(backend, _)| !(cfg!(target_os = "macos") && *backend == Compute::Cpu))
            .filter_map(|(backend, _)| assistant_component_id(*backend))
            .collect();
        if cfg!(windows) && self.inventory.media_engine.is_some() {
            ids.push("media-ffmpeg".into());
        }
        ids
    }

    pub fn installing(&self) -> bool {
        self.transfer.is_some()
    }

    pub fn scanning(&self) -> bool {
        self.scanning
    }

    pub(super) fn ready_for_onboarding(&self) -> bool {
        !self.scanning
    }

    pub(super) fn onboarding_download_resources(
        &self,
        speech_assets: impl IntoIterator<Item = &'static RuntimeAsset>,
    ) -> Vec<Resource> {
        let mut resources: Vec<_> = speech_assets
            .into_iter()
            .map(Resource::WhisperRuntime)
            .collect();
        if self.model().is_none()
            && let Some(model) = self.assistant_download_choice()
        {
            resources.push(Resource::Model(model));
        }
        let installed = self.engine().map(|(backend, _)| backend);
        let package = installed
            .is_none()
            .then(|| self.recommended_engine())
            .flatten();
        let backend = installed.or_else(|| package.map(|p| p.backend));
        let needs_cpu = backend.is_some_and(|backend| {
            (cfg!(target_os = "linux") && !matches!(backend, Compute::Cpu | Compute::Automatic))
                || backend == Compute::Hexagon
        });
        if needs_cpu
            && self.installed_engine(Compute::Cpu).is_none()
            && let Some(cpu) =
                runtime_tools::available(Tool::Assistant).find(|p| p.backend == Compute::Cpu)
        {
            resources.push(Resource::Package(cpu));
        }
        if let Some(package) = package {
            resources.push(Resource::Package(package));
        }
        if self.semantic.enabled
            && self.embedding_model().is_none()
            && let Some(model) = self.embedding_download_choice()
        {
            resources.push(Resource::EmbeddingModel(model));
        }
        resources
    }

    pub fn semantic_enabled(&self) -> bool {
        self.semantic.enabled
    }

    pub fn semantic_configuration(&self) -> Option<semantic_search::Configuration> {
        if !self.semantic.enabled {
            return None;
        }
        let (model, weights) = self.embedding_model()?;
        let cpu_executable = self.embedding_engine()?.to_owned();
        let accelerators = if self
            .custom
            .executable
            .as_deref()
            .is_some_and(embedding_engine)
        {
            Vec::new()
        } else {
            let routes = ordered_engines(self.embedding_candidates(model), |backend| {
                self.inventory.benchmarks.search_ms(backend, model)
            });
            if routes.is_empty() {
                return None;
            }
            routes
                .into_iter()
                .filter(|(backend, _)| *backend != Compute::Cpu)
                .map(|(backend, path)| (backend, path.to_owned()))
                .collect()
        };
        Some(semantic_search::Configuration {
            accelerators,
            cpu_executable,
            weights: weights.to_owned(),
            model,
            device: self.inventory.device.clone(),
        })
    }

    fn embedding_candidates(
        &self,
        model: EmbeddingModel,
    ) -> impl Iterator<Item = InstalledEngine<'_>> {
        let gpu_minimum = model.bytes().saturating_add(GIB);
        let cpu_minimum = model.bytes().saturating_mul(2).saturating_add(GIB);
        self.inventory
            .acceleration
            .iter()
            .filter(move |(_, budget)| {
                *budget >= gpu_minimum && self.inventory.available_ram >= GIB
            })
            .filter_map(|(backend, _)| self.installed_engine(*backend))
            .filter(|(_, path)| embedding_engine(path))
            .chain(
                managed_embedding_engine(&self.inventory.assistant_engines)
                    .filter(|_| self.inventory.available_ram >= cpu_minimum)
                    .map(|path| (Compute::Cpu, path)),
            )
    }

    fn embedding_engine(&self) -> Option<&Path> {
        self.custom
            .executable
            .as_deref()
            .filter(|path| embedding_engine(path))
            .or_else(|| managed_embedding_engine(&self.inventory.assistant_engines))
    }

    fn managed_embeddings(&self) -> bool {
        !self
            .custom
            .executable
            .as_deref()
            .is_some_and(embedding_engine)
            && managed_embedding_engine(&self.inventory.assistant_engines).is_some()
    }

    fn embedding_model(&self) -> Option<(EmbeddingModel, &Path)> {
        self.inventory
            .embedding_models
            .iter()
            .find(|(_, path)| path.is_file())
            .map(|(model, path)| (*model, path.as_path()))
    }

    fn embedding_download_choice(&self) -> Option<EmbeddingModel> {
        let model = EmbeddingModel::Qwen3;
        (self.inventory.total_ram.max(self.inventory.available_ram) >= model.bytes() * 2 + GIB)
            .then_some(model)
    }

    pub fn render_semantic_search(&self, cx: &mut Context<Reader>) -> impl IntoElement {
        let locale = language(cx);
        let title = locale.text("related-passages");
        let mut section = div()
            .id("semantic-search-settings")
            .flex()
            .flex_col()
            .gap_2()
            .child(
                div()
                    .id("semantic-search-heading")
                    .role(Role::Heading)
                    .aria_level(3)
                    .map(crate::typography::group)
                    .aria_label(title)
                    .child(title),
            )
            .child(
                div()
                    .text_sm()
                    .child(locale.text("find-ideas-and-paraphrases-in-your-transcripts")),
            )
            .child(crate::controls::switch(
                "toggle-semantic-search",
                title,
                self.semantic.enabled,
                |reader, _, cx| reader.toggle_semantic_search(cx),
                cx,
            ));
        if !self.semantic.enabled || self.installing() {
            return section;
        }
        if self.scanning {
            return section.child(
                div()
                    .text_sm()
                    .child(locale.text("checking-local-search-models")),
            );
        }
        if self.embedding_engine().is_none()
            && let Some(package) = self.recommended_engine()
        {
            section = section.child(button(
                "install-local-search-engine",
                locale.text("install-local-search-engine").into(),
                move |reader, cx| reader.install_local(Resource::Package(package), cx),
                cx,
            ));
        }
        if self.embedding_model().is_none()
            && let Some(model) = self.embedding_download_choice()
        {
            section = section.child(embedding_download(model, 0, cx));
        }
        section
    }

    pub(super) fn automatic_assistant(&self) -> bool {
        self.compute == Compute::Automatic && self.custom.executable.is_none()
    }

    pub(super) fn suggested_gpu(&self) -> Option<&'static str> {
        (self.automatic_assistant()
            && self
                .engine()
                .is_some_and(|(backend, _)| backend == Compute::Cpu))
        .then_some(())?;
        [
            (Compute::OpenCl, "assistant-opencl"),
            (Compute::Vulkan, "assistant-vulkan"),
        ]
        .into_iter()
        .find(|(kind, id)| {
            self.acceleration_budget(*kind) > 0 && crate::runtime_updates::publisher_supports(id)
        })
        .map(|(_, id)| id)
    }

    pub(super) fn pending_publisher(&self) -> Option<String> {
        (self.compute != Compute::Automatic && self.installed_engine(self.compute).is_none())
            .then(|| assistant_component_id(self.compute))
            .flatten()
            .filter(|id| crate::runtime_updates::publisher_supports(id))
    }

    fn installed_engine(&self, backend: Compute) -> Option<InstalledEngine<'_>> {
        self.inventory
            .assistant_engines
            .iter()
            .find_map(|(kind, path)| {
                (*kind == backend && path.is_file()).then_some((backend, path.as_path()))
            })
    }

    fn automatic_engines(&self) -> impl Iterator<Item = InstalledEngine<'_>> {
        // The Windows GPU archives include a CPU backend that accepts `-ngl 0`.
        // Reuse it if a separate CPU executable has not been installed.
        let cpu = self.installed_engine(Compute::Cpu).or_else(|| {
            [Compute::Cuda, Compute::Vulkan, Compute::Rocm]
                .into_iter()
                .find_map(|backend| self.installed_engine(backend))
                .map(|(_, executable)| (Compute::Cpu, executable))
        });
        self.inventory
            .acceleration
            .iter()
            .map(|(backend, _)| *backend)
            .filter_map(|backend| self.installed_engine(backend))
            .chain(cpu)
    }

    fn engine(&self) -> Option<InstalledEngine<'_>> {
        if let Some(path) = self.custom.executable.as_deref().filter(|path| valid(path)) {
            Some((Compute::Automatic, path))
        } else if self.compute != Compute::Automatic {
            self.installed_engine(self.compute).or_else(|| {
                (matches!(
                    self.compute,
                    Compute::Rocm | Compute::Hexagon | Compute::OpenCl
                ))
                .then(|| {
                    self.automatic_engines()
                        .min_by_key(|(backend, _)| device_priority(*backend))
                })
                .flatten()
            })
        } else {
            self.automatic_engines()
                .min_by_key(|(backend, _)| device_priority(*backend))
        }
    }

    fn acceleration_budget(&self, backend: Compute) -> u64 {
        self.inventory
            .acceleration
            .iter()
            .find(|(kind, _)| *kind == backend)
            .map_or(0, |(_, bytes)| *bytes)
    }

    pub(super) fn available_ram(&self) -> u64 {
        self.inventory.available_ram
    }

    fn engine_budget(&self, backend: Compute) -> u64 {
        if backend == Compute::Cpu {
            self.inventory.available_ram
        } else {
            self.acceleration_budget(backend)
        }
    }

    fn measured_engine(
        &self,
        model: AssistantModel,
        task: AssistantTask,
    ) -> Option<(InstalledEngine<'_>, u64)> {
        let needed = assistant_memory(model.bytes());
        self.inventory.benchmarks.preferred_engine(
            self.automatic_engines()
                .filter(|(backend, _)| needed <= self.engine_budget(*backend)),
            |backend| {
                self.inventory.benchmarks.generation_ms(
                    backend,
                    model,
                    task,
                    self.engine_budget(backend),
                )
            },
        )
    }

    pub(super) fn library_assistant_rank(&self, model: AssistantModel) -> usize {
        self.model_order()
            .iter()
            .position(|candidate| *candidate == model)
            .unwrap_or(AssistantModel::ALL.len())
    }

    pub(super) fn library_assistant_speed(&self, model: AssistantModel) -> Option<u64> {
        let task = AssistantTask::Question;
        let (backend, _) = self.engine()?;
        if self.compute == Compute::Automatic && backend != Compute::Automatic {
            self.measured_engine(model, task)
                .map(|(_, elapsed)| elapsed)
        } else {
            self.inventory.benchmarks.generation_ms(
                backend,
                model,
                task,
                self.engine_budget(backend),
            )
        }
    }

    fn assistant_route<'a>(
        &'a self,
        default: InstalledEngine<'a>,
        model: (Option<AssistantModel>, &Path),
        task: AssistantTask,
        live: bool,
    ) -> Option<AssistantRoute<'a>> {
        if self.compute == default.0 || default.0 == Compute::Automatic {
            return Some(AssistantRoute {
                primary: default,
                fallbacks: Vec::new(),
            });
        }

        let bytes = model.0.map_or_else(
            || model.1.metadata().map_or(0, |metadata| metadata.len()),
            AssistantModel::bytes,
        );
        let needed = assistant_memory(bytes);
        let measured = |backend| {
            model.0.and_then(|model| {
                self.inventory.benchmarks.generation_ms(
                    backend,
                    model,
                    task,
                    self.engine_budget(backend),
                )
            })
        };
        let eligible = self
            .automatic_engines()
            .filter(move |(backend, _)| needed <= self.engine_budget(*backend))
            .filter(|(backend, _)| {
                !model.0.is_some_and(|model| {
                    self.inventory
                        .benchmarks
                        .has_generation(*backend, model, task)
                        && measured(*backend).is_none()
                })
            })
            .filter(|(backend, _)| {
                !live
                    || measured(*backend)
                        .is_none_or(|ms| u128::from(ms) <= LIVE_ASSISTANT_ATTEMPT.as_millis())
            });
        let mut ordered = ordered_engines(eligible, measured).into_iter();
        Some(AssistantRoute {
            primary: ordered.next()?,
            fallbacks: ordered.collect(),
        })
    }

    fn recommended_engine(&self) -> Option<&'static Package> {
        let package_for =
            |backend| runtime_tools::available(Tool::Assistant).find(|p| p.backend == backend);
        if self.compute == Compute::Automatic {
            return self
                .inventory
                .acceleration
                .iter()
                .filter(|(_, budget)| *budget >= assistant_memory(AssistantModel::Qwen4B.bytes()))
                .filter_map(|&(backend, _)| package_for(backend))
                .min_by_key(|package| device_priority(package.backend))
                .or_else(|| package_for(Compute::Metal))
                .or_else(|| package_for(Compute::Cpu));
        }
        package_for(self.compute).or_else(|| {
            // Apple ships a single assistant executable for GPU offload and CPU-only use.
            (self.compute == Compute::Cpu)
                .then(|| package_for(Compute::Metal))
                .flatten()
        })
    }

    fn cuda_12b_available(&self) -> bool {
        self.automatic_engines()
            .any(|(backend, _)| backend == Compute::Cuda)
            && self.engine_budget(Compute::Cuda)
                >= assistant_memory(AssistantModel::Gemma12B.bytes())
    }

    fn assistant_download_choice(&self) -> Option<AssistantModel> {
        if let Some(model) = self.model {
            return Some(model);
        }
        let budget = self
            .inventory
            .acceleration
            .iter()
            .map(|(_, budget)| *budget)
            .chain([self.inventory.total_ram, self.inventory.available_ram])
            .max()?;
        self.model_order_for(true).into_iter().find(|model| {
            assistant_memory(model.bytes()) <= budget
                && !(self.automatic_assistant()
                    && self.reserve_unified_memory()
                    && !compact_assistant(*model))
        })
    }

    fn model_order(&self) -> Vec<AssistantModel> {
        self.model_order_for(false)
    }

    fn model_order_for(&self, download: bool) -> Vec<AssistantModel> {
        if let Some(model) = self.model {
            return vec![model];
        }
        let engine = self
            .engine()
            .map(|(backend, _)| backend)
            .or_else(|| self.recommended_engine().map(|package| package.backend));
        let accelerated = match engine {
            // A busy desktop should not change the download. Runtime eligibility
            // still uses the available working set when the model is opened.
            Some(Compute::Metal) if download && self.inventory.total_ram > 0 => {
                graphics_memory(self.inventory.total_ram, Compute::Metal)
                    .unwrap_or_else(|| self.acceleration_budget(Compute::Metal))
            }
            Some(Compute::Automatic) => self
                .inventory
                .acceleration
                .iter()
                .map(|(_, budget)| *budget)
                .max()
                .unwrap_or(0),
            Some(backend) => self.acceleration_budget(backend),
            None => 0,
        };
        let ram = self.inventory.total_ram.max(self.inventory.available_ram);
        let mut order = preferred_models(accelerated, ram, self.priority);
        for &(model, _) in &self.inventory.models {
            if !order.contains(&model) && assistant_memory(model.bytes()) <= ram.max(accelerated) {
                order.push(model);
            }
        }
        if self.compute == Compute::Automatic
            && self.priority == Priority::Balanced
            && self.reserve_unified_memory()
        {
            order.sort_by_key(|model| !compact_assistant(*model));
        }
        if self.priority == Priority::Balanced
            && self.automatic_assistant()
            && self.cuda_12b_available()
        {
            order.sort_by_key(|model| *model != AssistantModel::Gemma12B);
        }
        if self.priority == Priority::Speed
            && let Some(engine) = engine
        {
            let task = AssistantTask::Question;
            calibration::order_measured(&mut order, |model| {
                if self.compute == Compute::Automatic && engine != Compute::Automatic {
                    self.measured_engine(model, task)
                        .map(|((backend, _), elapsed)| (device_priority(backend), elapsed))
                } else {
                    self.inventory
                        .benchmarks
                        .generation_ms(engine, model, task, u64::MAX)
                        .map(|elapsed| (device_priority(engine), elapsed))
                }
            });
        }
        if download
            && self.automatic_assistant()
            && accelerated >= assistant_memory(AssistantModel::Qwen4B.bytes())
        {
            order.retain(|model| assistant_memory(model.bytes()) <= accelerated);
        }
        order
    }

    fn model(&self) -> Option<(Option<AssistantModel>, &Path)> {
        self.assistant_models(false).next()
    }

    fn reserve_unified_memory(&self) -> bool {
        cfg!(all(target_os = "macos", target_arch = "aarch64"))
            && self.inventory.total_ram <= 16 * GIB
    }

    fn assistant_models(
        &self,
        reserve_headroom: bool,
    ) -> impl Iterator<Item = (Option<AssistantModel>, &Path)> {
        let custom = self.custom.model.as_deref().filter(|path| valid(path));
        let managed = self.model_order().into_iter().filter_map(move |model| {
            if custom.is_some() {
                return None;
            }
            if reserve_headroom && self.model.is_none() && !compact_assistant(model) {
                return None;
            }
            let (_, path) = self
                .inventory
                .models
                .iter()
                .find(|(installed, _)| *installed == model)?;
            path.is_file().then_some((Some(model), path.as_path()))
        });
        custom.map(|path| (None, path)).into_iter().chain(managed)
    }

    fn routed_assistant(
        &self,
        task: AssistantTask,
        live: bool,
    ) -> Option<(AssistantRoute<'_>, Option<AssistantModel>, &Path)> {
        let default = self.engine()?;
        let reserve_headroom = live && self.reserve_unified_memory();
        let mut routes = self.assistant_models(reserve_headroom).filter_map(|model| {
            self.assistant_route(default, model, task, live)
                .map(|route| (route, model.0, model.1))
        });
        if self.compute == Compute::Automatic {
            routes.min_by_key(|(route, model, _)| {
                let backend = route.primary.0;
                let time = model.and_then(|m| {
                    self.inventory.benchmarks.generation_ms(
                        backend,
                        m,
                        task,
                        self.engine_budget(backend),
                    )
                });
                // For writing, keep the strongest fitting model in preference order.
                // Within a device tier, prefer the fastest eligible model for live tasks.
                let latency = if live || self.priority == Priority::Speed {
                    time.unwrap_or(u64::MAX)
                } else {
                    0
                };
                (device_priority(backend), latency)
            })
        } else {
            routes.next()
        }
    }

    pub fn assistant(&self, task: AssistantTask) -> Option<AssistantEngine> {
        self.assistant_for_task(task, false)
    }

    // Recaps and live requests handle their own retry with the ordinary assistant.
    pub(super) fn full_assistant(&self, task: AssistantTask) -> Option<AssistantEngine> {
        if let Some(root) = self.task_accelerator(task, false)
            && let Some(engine) = sonafolio_assistant::litert::full_assistant(&root)
        {
            return Some(AssistantEngine {
                runtime: engine.runtime,
                context: engine.context,
                model: engine.model,
                sha256: Some(engine.sha256),
            });
        }
        self.assistant(task)
    }

    pub(super) fn task_accelerator(&self, task: AssistantTask, live: bool) -> Option<PathBuf> {
        let root = self.accelerator_root()?;
        let alternative_ms = self
            .routed_assistant(task, live)
            .and_then(|(route, model, _)| {
                let backend = route.primary.0;
                let model = model?;
                // A faster small model is useful during capture. For final drafts compare
                // the 12B accelerator only with a similarly capable alternative.
                if device_priority(backend) == Device::Cpu
                    || (!live
                        && self.priority != Priority::Speed
                        && model != AssistantModel::Gemma12B)
                {
                    return None;
                }
                self.inventory.benchmarks.generation_ms(
                    backend,
                    model,
                    task,
                    self.engine_budget(backend),
                )
            });
        sonafolio_assistant::litert::eligible(
            &root,
            calibration::generation_task(task),
            live,
            alternative_ms,
        )
        .then_some(root)
    }

    fn accelerator_root(&self) -> Option<PathBuf> {
        if self.automatic_assistant()
            && self.model.is_none()
            && self.custom.model.is_none()
            && !matches!(self.priority, Priority::Detail)
        {
            super::runtime_updates::cache_root()
        } else {
            None
        }
    }

    pub fn live_assistant(&self, task: AssistantTask) -> Option<AssistantEngine> {
        self.assistant_for_task(task, true)
    }

    fn assistant_for_task(&self, task: AssistantTask, live: bool) -> Option<AssistantEngine> {
        let (route, choice, model) = self.routed_assistant(task, live)?;
        let mut runtime = assistant_runtime(route.primary.0, route.primary.1);
        for (backend, executable) in route.fallbacks {
            runtime = runtime.with_startup_fallback(assistant_runtime(backend, executable));
        }
        let context = if !live
            && task == AssistantTask::Summary
            && route.primary.0 == Compute::Metal
            && choice == Some(AssistantModel::Gemma12B)
            && self.inventory.total_ram >= 24 * GIB
        {
            16_384
        } else {
            sonafolio_assistant::calibration::CONTEXT
        };
        Some(AssistantEngine {
            context,
            runtime,
            model: model.to_owned(),
            sha256: choice.map(AssistantModel::sha256),
        })
    }

    pub fn ready(&self) -> bool {
        [AssistantTask::Question, AssistantTask::Summary]
            .into_iter()
            .any(|task| self.routed_assistant(task, false).is_some())
    }

    pub fn decoder(&self) -> Option<PathBuf> {
        self.custom_media
            .as_ref()
            .filter(|path| valid(path))
            .cloned()
            .or_else(|| {
                let path = PathBuf::from(std::env::var_os("SONAFOLIO_FFMPEG")?);
                let path = if path.is_dir() {
                    path.join(ffmpeg_name())
                } else {
                    path
                };
                valid(&path).then_some(path)
            })
            .or_else(|| {
                self.inventory
                    .media_engine
                    .as_ref()
                    .filter(|path| path.is_file())
                    .cloned()
            })
    }

    pub fn render_assistant(
        &self,
        task: AssistantTask,
        advanced: bool,
        busy: bool,
        cx: &mut Context<Reader>,
    ) -> impl IntoElement {
        let locale = language(cx);
        let mut panel = div().flex().flex_col().gap_2().child(
            div()
                .id("assistant-setup-heading")
                .role(Role::Heading)
                .aria_level(3)
                .map(crate::typography::group)
                .child(locale.text("local-assistant")),
        );
        if self.scanning && !self.ready() {
            return panel.child(locale.text("checking-installed-tools-and-models"));
        }
        let engine = self.engine();
        let routed = self.routed_assistant(task, false);
        let model = routed
            .as_ref()
            .map(|(_, choice, path)| (*choice, *path))
            .or_else(|| self.model());
        if let Some(default) = engine {
            let backend = routed
                .as_ref()
                .map_or(default.0, |(route, _, _)| route.primary.0);
            let text = locale.message(
                "engine",
                &[("value1", (backend_label(backend, locale)).to_string())],
            );
            let text = if self.compute == Compute::Rocm && backend != Compute::Rocm {
                locale.message(
                    "rocm-fallback-in-use",
                    &[("backend", backend_label(backend, locale).into())],
                )
            } else {
                text
            };
            panel = panel.child(
                div()
                    .id("assistant-engine")
                    .role(Role::Status)
                    .aria_label(text.clone())
                    .child(text),
            );
        } else if !busy && let Some(package) = self.recommended_engine() {
            let size = size_label(package.bytes, locale);
            let backend = if self.compute == Compute::Cpu {
                Compute::Cpu
            } else {
                package.backend
            };
            if self.compute != Compute::Automatic
                && let Some(id) = runtime_component_id(package)
                && crate::runtime_updates::publisher_supports(&id)
            {
                panel = panel.child(button(
                    "assistant-runtime-downloads",
                    locale.text("downloads").into(),
                    Reader::open_downloads,
                    cx,
                ));
            } else {
                panel = panel.child(
                    button(
                        "assistant-install-engine",
                        locale.message(
                            "install-assistant-engine",
                            &[
                                ("value1", (backend_label(backend, locale)).to_string()),
                                ("size", (size).to_string()),
                            ],
                        ),
                        move |reader, cx| reader.install_local(Resource::Package(package), cx),
                        cx,
                    )
                    .disabled(self.installing()),
                );
            }
        }
        if let Some((choice, path)) = model {
            let name = choice.map_or_else(
                || filename(path).to_owned(),
                |model| model.label().to_owned(),
            );
            panel =
                panel.child(locale.message("runtime-setup-model", &[("name", (name).to_string())]));
            if engine.is_some() && routed.is_none() {
                panel = panel.child(locale.text("assistant-model-memory-unavailable"));
            }
        } else if !busy && (engine.is_some() || advanced) {
            if let Some(choice) = self.assistant_download_choice() {
                let size = size_label(choice.bytes(), locale);
                let name = choice.label();
                let label = if self.model.is_none() {
                    locale.message(
                        "download-recommended-model",
                        &[("name", (name).to_string()), ("size", (size).to_string())],
                    )
                } else {
                    locale.message(
                        "runtime-setup-download",
                        &[("name", (name).to_string()), ("size", (size).to_string())],
                    )
                };
                panel = panel.child(
                    button(
                        "assistant-download-model",
                        label,
                        move |reader, cx| reader.install_local(Resource::Model(choice), cx),
                        cx,
                    )
                    .disabled(self.installing()),
                );
            } else {
                panel = panel.child(locale.text("assistant-model-memory-unavailable"));
            }
        }
        if !busy {
            if advanced {
                panel = panel.child(self.render_choices(cx));
                if let Some(root) = self.accelerator_root()
                    && self.ready()
                    && let Some(name) = self.inventory.litert
                    && (name != "nvidia"
                        || root.join("litert/nvidia/qualified").is_file()
                        || !self.cuda_12b_available())
                {
                    let folder = root.join("litert");
                    let choices = accelerator_choices(name);
                    let name = choices
                        .iter()
                        .copied()
                        .chain(["nvidia"])
                        .find(|choice| folder.join(choice).join("qualified").is_file())
                        .unwrap_or(name);
                    let title = locale.text(match name {
                        "intel-ptl-12b" | "intel-lnl-12b" => "intel-large-assistant",
                        "amd-12b" => "amd-large-assistant",
                        "amd-e2b" => "amd-local-assistant",
                        "apple" => "apple-local-assistant",
                        "nvidia" => "nvidia-local-assistant",
                        "qualcomm" => "qualcomm-local-assistant",
                        _ => "intel-local-assistant",
                    });
                    if folder.join(name).join("qualified").exists() {
                        panel = panel.child(crate::controls::switch(
                            "litert-assistant-enabled",
                            title,
                            !folder.join("disabled").exists()
                                && !sonafolio_assistant::litert::failed_this_session(),
                            move |reader, enabled, cx| {
                                let result = sonafolio_assistant::litert::enable(&root, enabled);
                                if let Err(error) = result {
                                    reader.status = error.to_string();
                                }
                                cx.notify();
                            },
                            cx,
                        ));
                        if folder.join("disabled").exists() {
                            panel = panel.child(button(
                                "trash-litert",
                                locale.text("move-to-trash").into(),
                                move |reader, cx| {
                                    if !reader.app_update_idle()
                                        || !folder.join("disabled").exists()
                                    {
                                        return;
                                    }
                                    let path = folder.clone();
                                    cx.spawn(async move |reader, cx| {
                                        let result = cx
                                            .background_spawn(async move {
                                                crate::runtime_updates::trash_runtime(&path)
                                            })
                                            .await;
                                        let _ = reader.update(cx, |reader, cx| {
                                            if let Err(error) = result {
                                                reader.status = error.to_string();
                                            }
                                            cx.notify();
                                        });
                                    })
                                    .detach();
                                },
                                cx,
                            ));
                        }
                        if sonafolio_assistant::litert::failed_this_session() {
                            panel = panel.child(
                                div()
                                    .text_sm()
                                    .child(locale.text("litert-session-fallback")),
                            );
                        }
                    } else {
                        panel =
                            panel.child(div().font_weight(gpui::FontWeight::SEMIBOLD).child(title));
                        let detail = match name {
                            "nvidia" => "litert-assistant-detail",
                            "amd-e2b" => "amd-assistant-detail",
                            "intel-lnl" | "intel-ptl" => "intel-large-detail",
                            _ => "litert-live-detail",
                        };
                        panel = panel.child(div().text_sm().child(locale.text(detail)));
                        for &choice in accelerator_choices(name) {
                            let (id, label) = match choice {
                                "amd-12b" | "intel-ptl-12b" | "intel-lnl-12b" => {
                                    ("install-large-assistant", "intel-large-download")
                                }
                                "nvidia" => ("install-litert-assistant", "litert-nvidia-download"),
                                _ => ("install-litert-assistant", "litert-assistant-download"),
                            };
                            panel = panel.child(
                                button(
                                    id,
                                    locale.message(
                                        label,
                                        &[(
                                            "size",
                                            size_label(Resource::LiteRt(choice).bytes(), locale),
                                        )],
                                    ),
                                    move |reader, cx| {
                                        reader.install_local(Resource::LiteRt(choice), cx)
                                    },
                                    cx,
                                )
                                .disabled(self.installing()),
                            );
                        }
                    }
                }
            } else {
                panel = panel.child(button(
                    "assistant-open-settings",
                    locale.text("assistant-settings").into(),
                    Reader::show_settings,
                    cx,
                ));
            }
        }
        panel
    }

    fn render_choices(&self, cx: &mut Context<Reader>) -> impl IntoElement {
        let locale = language(cx);
        let mut engine_options = vec![(Compute::Automatic, locale.text("automatic").into(), true)];
        for backend in runtime_tools::available(Tool::Assistant)
            .map(|package| package.backend)
            .chain(
                self.inventory
                    .acceleration
                    .iter()
                    .filter_map(|(backend, _)| {
                        matches!(backend, Compute::OpenCl | Compute::Hexagon).then_some(*backend)
                    }),
            )
            .chain(cfg!(all(target_os = "macos", target_arch = "aarch64")).then_some(Compute::Cpu))
        {
            if !engine_options
                .iter()
                .any(|(choice, _, _)| *choice == backend)
            {
                engine_options.push((backend, backend_label(backend, locale).into(), true));
            }
        }
        let engine_label = locale.text("runtime-setup-assistant-engine");
        let engines = crate::controls::field(
            engine_label,
            crate::controls::select(
                "assistant-engine-choice",
                engine_label,
                self.custom.executable.is_none().then_some(self.compute),
                engine_options,
                None,
                Reader::select_assistant_compute,
                cx,
            ),
        );

        let mut model_options = vec![(None, locale.text("automatic").into(), true)];
        model_options.extend(AssistantModel::ALL.into_iter().map(|model| {
            let installed = self
                .inventory
                .models
                .iter()
                .any(|(choice, _)| *choice == model);
            let detail = if installed {
                locale.text("runtime-setup-installed").to_owned()
            } else {
                size_label(model.bytes(), locale)
            };
            (
                Some(model),
                format!("{}, {detail}", model.label()).into(),
                true,
            )
        }));
        let model_label = locale.text("assistant-model");
        let models = crate::controls::field(
            model_label,
            crate::controls::select(
                "assistant-model-choice",
                model_label,
                self.custom.model.is_none().then_some(self.model),
                model_options,
                None,
                Reader::select_assistant_model,
                cx,
            ),
        );
        let priority_label_text = locale.text("automatic-model-preference");
        let priority = crate::controls::field(
            priority_label_text,
            crate::controls::select(
                "assistant-priority",
                priority_label_text,
                Some(self.priority),
                [Priority::Balanced, Priority::Speed, Priority::Detail]
                    .into_iter()
                    .map(|choice| (choice, priority_label(choice, locale).into(), true))
                    .collect(),
                None,
                |reader, choice, cx| {
                    reader.stop_related_search(cx);
                    reader.local_setup.priority = choice;
                    reader.save_preferences();
                    cx.notify();
                },
                cx,
            ),
        );
        div()
            .flex()
            .flex_col()
            .gap_3()
            .child(engines)
            .child(models)
            .when_some(
                self.model.filter(|_| self.custom.model.is_none()),
                |panel, model| panel.child(div().text_sm().child(model_description(model, locale))),
            )
            .child(priority)
    }

    pub fn render_media(&self, cx: &mut Context<Reader>) -> impl IntoElement {
        let locale = language(cx);
        let mut panel = div().flex().flex_col().gap_2();
        if self.decoder().is_some() {
            panel = panel.child(locale.text("media-decoder-ready"));
        } else if self.scanning {
            panel = panel.child(locale.text("checking-for-the-media-decoder"));
        } else {
            panel = panel.child(button(
                "media-progress",
                locale.text("downloads").into(),
                Reader::open_downloads,
                cx,
            ));
        }
        if self.custom_media.is_some() {
            panel = panel.child(button(
                "media-auto-engine",
                locale.text("use-the-app-s-media-decoder").into(),
                |reader, cx| {
                    reader.local_setup.custom_media = None;
                    reader.save_preferences();
                    cx.notify();
                },
                cx,
            ));
        }
        panel
    }

    pub(super) fn has_download_failure(&self) -> bool {
        self.failed_download.is_some()
    }

    pub(super) fn render_download_failure(&self, cx: &mut Context<Reader>) -> Option<AnyElement> {
        let (resource, error) = self.failed_download.as_ref()?;
        let resource = *resource;
        let l = language(cx);
        Some(
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap_2()
                .child(
                    div()
                        .id("local-download-failure")
                        .role(Role::Status)
                        .text_sm()
                        .child(format!("{}, {error}", resource.label(l))),
                )
                .child(button(
                    "retry-local-download",
                    l.text("retry").into(),
                    move |reader, cx| reader.install_local(resource, cx),
                    cx,
                ))
                .into_any_element(),
        )
    }

    pub fn render_transfer(&self, cx: &mut Context<Reader>) -> impl IntoElement {
        let locale = language(cx);
        let job = self.transfer.as_ref().expect("transfer is active");
        let received = job.received.load(Ordering::Relaxed);
        let total = job.resource.bytes();
        let label = job.resource.label(locale);
        if matches!(job.resource, Resource::LiteRt(_))
            && received >= total
            && !job.cancelled.load(Ordering::Relaxed)
        {
            return div()
                .flex()
                .flex_col()
                .gap_2()
                .child(locale.text("litert-assistant-compiling"))
                .child(button(
                    "cancel-litert-install",
                    locale.text("cancel").into(),
                    Reader::cancel_local_setup,
                    cx,
                ))
                .into_any_element();
        }
        let publisher = *job
            .publisher_progress
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let (message, bytes) = if job.cancelled.load(Ordering::Relaxed) {
            (locale.text("cancelling-download").into(), None)
        } else if let Some(phase) = publisher {
            crate::runtime_updates::view::transfer_status(phase, locale)
        } else if received >= total {
            (
                locale.message("verifying", &[("label", (label).to_string())]),
                None,
            )
        } else {
            let size = size_label(total, locale);
            let received_label = size_label(received, locale);
            (
                locale.message(
                    "downloading",
                    &[
                        ("label", (label).to_string()),
                        ("received", received_label),
                        ("size", (size).to_string()),
                    ],
                ),
                Some((received, total)),
            )
        };
        div()
            .flex()
            .flex_wrap()
            .gap_2()
            .items_center()
            .child(crate::controls::download_progress(
                "local-package-download",
                label,
                message,
                bytes,
                cx,
            ))
            .child(button(
                "runtime-setup-cancel",
                locale.text("cancel-download").into(),
                Reader::cancel_local_setup,
                cx,
            ))
            .into_any_element()
    }
}

fn embedding_engine(path: &Path) -> bool {
    valid(path)
        && path
            .file_stem()
            .and_then(|name| name.to_str())
            .is_some_and(|stem| stem.eq_ignore_ascii_case("llama-server"))
}

fn managed_embedding_engine(engines: &[(Compute, PathBuf)]) -> Option<&Path> {
    engines
        .iter()
        .filter(|(_, path)| embedding_engine(path))
        .min_by_key(|(compute, _)| *compute != Compute::Cpu)
        .map(|(_, path)| path.as_path())
}

fn embedding_download(
    model: EmbeddingModel,
    index: usize,
    cx: &mut Context<Reader>,
) -> impl IntoElement {
    let locale = language(cx);
    let size = size_label(model.bytes(), locale);
    let name = model.label();
    button(
        ("download-semantic-model", index),
        locale.message(
            "runtime-setup-download",
            &[("name", (name).to_string()), ("size", (size).to_string())],
        ),
        move |reader, cx| reader.install_local(Resource::EmbeddingModel(model), cx),
        cx,
    )
}

fn preferred_models(accelerated: u64, ram: u64, priority: Priority) -> Vec<AssistantModel> {
    use AssistantModel::{Gemma12B, Qwen4B};
    let needed = assistant_memory(Gemma12B.bytes());
    if accelerated.max(ram) < needed {
        return vec![Qwen4B];
    }
    if priority == Priority::Detail || (priority == Priority::Balanced && accelerated >= needed) {
        vec![Gemma12B, Qwen4B]
    } else {
        vec![Qwen4B, Gemma12B]
    }
}

fn compact_assistant(model: AssistantModel) -> bool {
    model == AssistantModel::Qwen4B
}

pub(super) fn assistant_memory(bytes: u64) -> u64 {
    bytes.saturating_add(bytes / 4).saturating_add(3 * GIB / 2)
}

fn device_priority(backend: Compute) -> Device {
    reported_device(backend.as_str()).unwrap_or(Device::Cpu)
}

fn ordered_engines<'a>(
    engines: impl Iterator<Item = InstalledEngine<'a>>,
    measured: impl Fn(Compute) -> Option<u64>,
) -> Vec<InstalledEngine<'a>> {
    let mut engines: Vec<_> = engines.collect();
    engines.sort_by_cached_key(|(backend, _)| {
        let time = measured(*backend);
        (device_priority(*backend), time.unwrap_or(u64::MAX))
    });
    engines
}

fn cpu_layers(backend: Compute) -> Option<u32> {
    (backend == Compute::Cpu).then_some(0)
}

fn assistant_runtime(backend: Compute, executable: &Path) -> SummaryRuntime {
    let mut runtime = SummaryRuntime::new(executable);
    runtime.gpu_layers = cpu_layers(backend);
    if matches!(
        reported_device(backend.as_str()),
        Some(Device::Npu | Device::Gpu)
    ) {
        runtime = runtime.expecting_backend(backend.as_str());
    }
    if backend == Compute::Cuda {
        runtime.with_cuda_preference()
    } else {
        runtime
    }
}

pub(super) fn model_description(model: AssistantModel, locale: Language) -> &'static str {
    match model {
        AssistantModel::Qwen4B => locale.text("fast-answers-with-less-memory"),
        AssistantModel::Gemma12B => locale.text("detailed-summaries-and-answers-best-with-a"),
    }
}

pub(super) fn search_model_description(model: EmbeddingModel, locale: Language) -> &'static str {
    match model {
        EmbeddingModel::Qwen3 => locale.text("multilingual-search-with-a-larger-index"),
    }
}

fn backend_label(backend: Compute, locale: Language) -> &'static str {
    match backend {
        Compute::Automatic => locale.text("custom"),
        Compute::Cpu => locale.text("processor-cpu"),
        Compute::Vulkan => locale.text("vulkan-most-gpus"),
        Compute::OpenCl => "Adreno GPU (OpenCL)",
        Compute::Hexagon => "Hexagon NPU",
        Compute::Rocm => "ROCm (AMD)",
        Compute::Cuda => "CUDA (NVIDIA)",
        Compute::Metal => "Metal (Apple Silicon)",
        Compute::CoreMl => "Core ML",
        Compute::FastFlowLmNpu => "AMD XDNA2 NPU, FastFlowLM",
        Compute::OpenVinoNpu => "Intel OpenVINO NPU",
        Compute::OpenVinoGpu => "OpenVINO GPU",
    }
}

fn valid(path: &Path) -> bool {
    path.is_absolute() && path.is_file()
}

fn filename(path: &Path) -> &str {
    path.file_name()
        .and_then(|name| name.to_str())
        .unwrap_or_default()
}

fn ffmpeg_name() -> &'static str {
    if cfg!(windows) {
        "ffmpeg.exe"
    } else {
        "ffmpeg"
    }
}

fn runtime_component_id(package: &runtime_tools::Package) -> Option<String> {
    if package.tool == Tool::Media {
        Some("media-ffmpeg".into())
    } else {
        assistant_component_id(package.backend)
    }
}

fn assistant_component_id(backend: Compute) -> Option<String> {
    if backend == Compute::Hexagon {
        return None;
    }
    if cfg!(windows) && backend == Compute::Rocm {
        return crate::speech_engines::detected_rocm_architecture()
            .map(|arch| format!("assistant-rocm-{arch}"));
    }
    Some(format!("assistant-{}", backend.as_str()))
}

fn bundled_media() -> Option<PathBuf> {
    if let Some(path) = crate::runtime_updates::active_path("media-ffmpeg") {
        return Some(path);
    }
    let executable = std::env::current_exe().ok()?;
    #[cfg(target_os = "macos")]
    if let Some(path) = macos_bundle_helper(&executable, ffmpeg_name()) {
        return Some(path);
    }
    let path = executable
        .parent()?
        .join("runtimes/media")
        .join(ffmpeg_name());
    if path.is_file() {
        return Some(path);
    }
    #[cfg(target_os = "linux")]
    return std::env::split_paths(&std::env::var_os("PATH")?)
        .map(|directory| directory.join(ffmpeg_name()))
        .find(|candidate| candidate.is_file());
    #[cfg(not(target_os = "linux"))]
    None
}

#[cfg(any(target_os = "macos", test))]
pub(super) fn macos_bundle_helper(executable: &Path, name: &str) -> Option<PathBuf> {
    let executable_directory = executable.parent()?;
    if !executable_directory.ends_with("Contents/MacOS") {
        return None;
    }
    let path = executable_directory.parent()?.join("Helpers").join(name);
    path.is_file().then_some(path)
}

fn runtime_root() -> Option<PathBuf> {
    Some(preference_file()?.parent()?.join("runtimes"))
}

fn models_root() -> Option<PathBuf> {
    default_models().filter(|path| path.is_absolute())
}

impl Reader {
    pub(super) fn render_setup_progress(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if !self.local_setup.installing()
            && !self.recording.model_guide.downloading()
            && !self.local_setup.onboarding_pending
        {
            return None;
        }
        let locale = language(cx);
        let mut ready = vec![locale.text("notes")];
        if self
            .recording
            .speech_configuration(locale)
            .is_ok_and(|s| s.is_some())
        {
            ready.push(locale.text("runtime-setup-transcription"));
        }
        if self.assistant.enabled && self.local_setup.ready() {
            ready.push(locale.text("local-summaries"));
        }
        if self.local_setup.semantic_configuration().is_some() {
            ready.push(locale.text("semantic-search"));
        }
        let readiness = format!("{}, {}", locale.text("ready-now"), ready.join(", "));
        Some(
            div()
                .flex()
                .flex_col()
                .gap_2()
                .p_3()
                .rounded_md()
                .bg(crate::appearance::colors(cx).surface)
                .child(
                    div()
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .child(locale.text("setting-up-local-features")),
                )
                .when(self.runtime_updates.planned_bytes > 0, |v| {
                    v.child(locale.message(
                        "estimated-download",
                        &[(
                            "value1",
                            size_label(self.runtime_updates.planned_bytes, locale),
                        )],
                    ))
                })
                .child(
                    div()
                        .text_sm()
                        .text_color(crate::appearance::colors(cx).muted)
                        .child(readiness),
                )
                .when(self.local_setup.installing(), |panel| {
                    panel.child(self.local_setup.render_transfer(cx))
                })
                .when(self.recording.model_guide.downloading(), |panel| {
                    panel.child(self.recording.model_guide.render_download(cx))
                })
                .when(
                    self.local_setup.onboarding_active && !self.local_setup.installing(),
                    |panel| {
                        panel
                            .child(locale.text("waiting-for-the-device-to-finish-its"))
                            .child(button(
                                "cancel-waiting-setup",
                                locale.text("cancel-setup").into(),
                                Reader::cancel_local_setup,
                                cx,
                            ))
                    },
                )
                .when(
                    self.local_setup.onboarding_pending
                        && !self.local_setup.onboarding_active
                        && !self.recording.model_guide.downloading(),
                    |panel| {
                        panel
                            .child(locale.text("review-the-remaining-downloads-to-resume-setup"))
                            .child(button(
                                "resume-local-setup",
                                locale.text("resume-setup").into(),
                                Reader::review_device_setup,
                                cx,
                            ))
                    },
                )
                .into_any_element(),
        )
    }

    pub(super) fn download_library_model(&mut self, model: CatalogModel, cx: &mut Context<Self>) {
        if self
            .runtime_updates
            .settings
            .excluded_models
            .remove(&format!("{model:?}"))
        {
            self.save_preferences();
        }
        let resource = match model {
            CatalogModel::Speech(family) => return self.download_library_speech(family, cx),
            CatalogModel::Assistant(model) => Resource::Model(model),
            CatalogModel::Search(model) => Resource::EmbeddingModel(model),
            CatalogModel::SlideText(model) => Resource::SlideText(model),
        };
        self.install_local(resource, cx);
    }

    pub(super) fn refresh_local_setup(&mut self, cx: &mut Context<Self>) {
        if self.local_setup.scanning || self.local_setup.installing() {
            return;
        }
        self.local_setup.scanning = true;
        let device = self.recording.engines.calibration_device();
        cx.spawn(async move |reader, cx| {
            let inventory = cx
                .background_spawn(async move { Inventory::scan(&device) })
                .await;
            _ = reader.update(cx, |reader, cx| {
                reader.local_setup.inventory = inventory;
                reader.local_setup.scanning = false;
                reader.resume_related_search(cx);
                reader.start_pending_summary(cx);
                reader.continue_onboarding_setup(cx);
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn local_setup_recommended(
        &mut self,
        resources: Vec<Resource>,
        models: Vec<ModelCandidate>,
        cx: &mut Context<Self>,
    ) {
        let setup = &mut self.local_setup;
        setup.onboarding_active = true;
        setup.onboarding_pending = true;
        setup.onboarding_failed = false;
        setup.onboarding_resources = resources.into();
        self.recording.model_guide.clear_onboarding_downloads();
        setup.onboarding_speech_models.clear();
        // Only defer weights when the accepted plan actually installs a speech runtime.
        if setup
            .onboarding_resources
            .iter()
            .any(|r| matches!(r, Resource::WhisperRuntime(_)))
        {
            setup.onboarding_speech_models = models;
        } else {
            self.start_onboarding_model_downloads(models, cx);
        }
        self.save_preferences();
        self.install_next_onboarding_resource(cx);
    }

    pub(super) fn queue_cohere_install(&mut self, live: bool, cx: &mut Context<Self>) {
        let bytes = self.recording.model_guide.cohere_download_bytes(live, true);
        let setup = &mut self.local_setup;
        let pending = setup
            .onboarding_resources
            .iter()
            .copied()
            .chain(setup.transfer.iter().map(|t| t.resource))
            .any(|r| matches!(r, Resource::Cohere { nano, .. } if nano == live));
        if !pending && let Some(resource) = Resource::cohere(live, bytes) {
            setup.onboarding_resources.push_back(resource);
            setup.onboarding_active = true;
        }
        if !setup.installing() {
            self.install_next_onboarding_resource(cx);
            self.start_next_onboarding_model_download(cx);
        }
    }

    fn install_next_onboarding_resource(&mut self, cx: &mut Context<Self>) {
        if !self.local_setup.onboarding_active {
            return;
        }
        if self.local_setup.onboarding_resources.is_empty() {
            self.local_setup.onboarding_active = false;
            self.finish_pending_setup_if_ready();
            return;
        }
        if self.loading
            || self.recording.busy_with_audio()
            || self.local_setup.installing()
            || self.local_setup.scanning
            || self.recording.model_guide.testing_models()
            || self.assistant_testing()
            || self.assistant.generating()
            || self.notebook_drafting()
            || self.chat_working()
        {
            cx.spawn(async move |reader, cx| {
                cx.background_executor()
                    .timer(Duration::from_millis(300))
                    .await;
                _ = reader.update(cx, |reader, cx| reader.install_next_onboarding_resource(cx));
            })
            .detach();
            return;
        }
        if let Some(resource) = self.local_setup.onboarding_resources.pop_front() {
            self.install_local(resource, cx);
        }
    }

    fn select_assistant_compute(&mut self, compute: Compute, cx: &mut Context<Self>) {
        if self.assistant.generating() || self.chat_working() || self.local_setup.installing() {
            return;
        }
        self.local_setup.compute = compute;
        self.local_setup.custom.executable = None;
        self.status.clear();
        if compute != Compute::Automatic
            && self.local_setup.installed_engine(compute).is_none()
            && let Some(id) = assistant_component_id(compute)
            && crate::runtime_updates::publisher_supports(&id)
        {
            self.review_runtime_component(&id, cx);
        }
        self.save_preferences();
        cx.notify();
    }

    fn toggle_semantic_search(&mut self, cx: &mut Context<Self>) {
        self.stop_related_search(cx);
        self.local_setup.semantic.enabled = !self.local_setup.semantic.enabled;
        if !self.local_setup.semantic.enabled {
            self.cancel_search_model_test(cx);
        }
        self.save_preferences();
        cx.notify();
    }

    fn select_assistant_model(&mut self, model: Option<AssistantModel>, cx: &mut Context<Self>) {
        if self.assistant.generating()
            || self.chat_working()
            || self.notebook_drafting()
            || self.local_setup.installing()
        {
            return;
        }
        self.local_setup.model = model;
        self.local_setup.custom.model = None;
        self.status.clear();
        self.save_preferences();
        cx.notify();
    }

    pub(super) fn install_local(&mut self, resource: Resource, cx: &mut Context<Self>) {
        if self.loading
            || self.recording.busy_with_audio()
            || self.local_setup.installing()
            || self.local_setup.scanning
            || (self.recording.downloading_tools() && !self.local_setup.onboarding_active)
            || self.recording.model_guide.testing_models()
            || self.assistant_testing()
            || self.assistant.generating()
            || self.notebook_drafting()
            || self.chat_working()
        {
            return;
        }
        let locale = language(cx);
        let health_model = self.local_setup.health_model();
        if matches!(resource, Resource::LiteRt(_)) && !self.setup_space_available(resource.bytes())
        {
            self.status = locale.message(
                "litert-space",
                &[("size", size_label(resource.bytes() * 2, locale))],
            );
            cx.notify();
            return;
        }
        let transfer = Arc::new(Transfer {
            resource,
            cancelled: AtomicBool::new(false),
            received: AtomicU64::new(0),
            publisher_progress: std::sync::Mutex::new(
                matches!(resource, Resource::Package(_)).then_some(InstallProgress::Preparing),
            ),
        });
        self.local_setup.transfer = Some(Arc::clone(&transfer));
        self.local_setup.failed_download = None;
        self.status.clear();
        self.download_started(crate::notifications::Download::Local, cx);
        cx.spawn(async move |reader, cx| {
            let result = cx
                .background_spawn(async move { resource.install(&transfer, health_model.as_ref()) })
                .await;
            _ = reader.update(cx, |reader, cx| {
                reader.local_setup.transfer = None;
                let whisper_runtime = matches!(resource, Resource::WhisperRuntime(_));
                let succeeded = result.is_ok();
                let failed = result
                    .as_ref()
                    .is_err_and(|e| e.kind() != io::ErrorKind::Interrupted);
                let keep_cpu = cfg!(target_os = "linux")
                    && reader.local_setup.compute == Compute::Automatic
                    && matches!(resource, Resource::Package(package)
                        if package.tool == Tool::Assistant && package.backend != Compute::Cpu)
                    && result
                        .as_ref()
                        .is_err_and(|error| error.kind() != io::ErrorKind::Interrupted);
                let cohere_failed = failed && matches!(resource, Resource::Cohere { .. });
                let cohere_recheck = result.as_ref().err().is_some_and(|error| {
                    error.get_ref().is_some_and(|cause| {
                        cause.is::<sonafolio_speech::cohere_install::RecheckRequired>()
                    })
                });
                let continue_setup = !cohere_recheck && (succeeded || keep_cpu || cohere_failed);
                if cohere_failed {
                    reader.local_setup.handle_cohere_failure(cohere_recheck);
                } else if !continue_setup && reader.local_setup.onboarding_active {
                    reader.local_setup.onboarding_failed = true;
                }
                use crate::notifications::{Download, Outcome};
                let (outcome, detail) = match result {
                    Ok(_) => (Outcome::Ready, None),
                    Err(error) if error.kind() == io::ErrorKind::Interrupted => {
                        (Outcome::Cancelled, None)
                    }
                    Err(_) if cohere_recheck => (
                        Outcome::Failed,
                        Some(locale.text("cohere-download-recheck").to_owned()),
                    ),
                    Err(_) if cohere_failed => (
                        Outcome::Failed,
                        Some(locale.text("cohere-install-fallback").to_owned()),
                    ),
                    Err(error) => (
                        Outcome::Failed,
                        Some(
                            connection_guidance(&error, locale)
                                .map(str::to_owned)
                                .unwrap_or_else(|| {
                                    locale.message(
                                        "could-not-complete-the-download",
                                        &[("error", error.to_string())],
                                    )
                                }),
                        ),
                    ),
                };
                if failed && !cohere_recheck {
                    reader.local_setup.failed_download =
                        detail.clone().map(|message| (resource, message));
                }
                if cohere_recheck {
                    reader.recording.model_guide.invalidate_cohere_plan();
                } else if succeeded && let Resource::Cohere { nano, .. } = resource {
                    reader.recording.model_guide.record_cohere_install(nano);
                }
                if cohere_recheck {
                    reader.status = locale.text("cohere-download-recheck").into();
                }
                reader.download_finished(
                    Download::Local,
                    resource.label(locale),
                    outcome,
                    detail,
                    cx,
                );
                if whisper_runtime && succeeded {
                    reader.recording.engines.refresh(cx);
                    let models = std::mem::take(&mut reader.local_setup.onboarding_speech_models);
                    if !models.is_empty() {
                        reader.start_onboarding_model_downloads(models, cx);
                    }
                    reader.scan_models(cx);
                }
                if matches!(resource, Resource::Cohere { .. }) {
                    reader.scan_models(cx);
                }
                if !cohere_recheck {
                    reader.start_next_onboarding_model_download(cx);
                }
                reader.refresh_model_library(cx);
                if reader.local_setup.onboarding_active && continue_setup {
                    reader.install_next_onboarding_resource(cx);
                } else {
                    reader.local_setup.onboarding_active = false;
                    reader.local_setup.onboarding_resources.clear();
                    reader.refresh_local_setup(cx);
                }
                cx.notify();
            });
        })
        .detach();
        cx.spawn(async move |reader, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(150))
                    .await;
                if !reader
                    .update(cx, |reader, cx| {
                        let active = reader.local_setup.installing();
                        if active {
                            cx.notify();
                        }
                        active
                    })
                    .unwrap_or(false)
                {
                    break;
                }
            }
        })
        .detach();
    }

    fn cancel_local_setup(&mut self, cx: &mut Context<Self>) {
        self.runtime_updates.settings.setup_paused = true;
        self.local_setup.onboarding_active = false;
        self.local_setup.onboarding_resources.clear();
        self.local_setup.onboarding_pending = false;
        self.local_setup.onboarding_speech_models.clear();
        self.recording.model_guide.clear_onboarding_downloads();
        self.save_preferences();
        if let Some(job) = &self.local_setup.transfer {
            job.cancelled.store(true, Ordering::Relaxed);
            cx.notify();
        }
    }

    pub(super) fn finish_pending_setup_if_ready(&mut self) {
        if self.local_setup.onboarding_pending
            && !self.local_setup.onboarding_active
            && !self.local_setup.onboarding_failed
            && !self.recording.model_guide.onboarding_downloads_pending()
        {
            self.local_setup.onboarding_pending = false;
            self.microphone_test.offer_preview = true;
            self.status = self
                .appearance
                .language
                .resolve()
                .text("local-setup-is-ready")
                .into();
            self.save_preferences();
        }
    }

    pub(super) fn cancel_pending_setup(&mut self) {
        if self.local_setup.onboarding_pending {
            self.runtime_updates.settings.setup_paused = true;
        }
        self.local_setup.onboarding_pending = false;
        self.local_setup.onboarding_speech_models.clear();
        self.recording.model_guide.clear_onboarding_downloads();
        self.save_preferences();
    }

    pub(super) fn mark_pending_setup_failed(&mut self) {
        self.local_setup.onboarding_failed = true;
    }
}

pub(super) fn connection_guidance(error: &io::Error, locale: Language) -> Option<&'static str> {
    match error.kind() {
        io::ErrorKind::HostUnreachable
        | io::ErrorKind::ConnectionRefused
        | io::ErrorKind::NetworkUnreachable => {
            Some(locale.text("couldn-t-reach-the-download-server-check"))
        }
        io::ErrorKind::TimedOut => {
            Some(locale.text("the-download-timed-out-check-your-connection"))
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn failed_cohere_skips_later_cohere_jobs_but_keeps_fallbacks() {
        let mut setup = LocalSetup::from_preferences(&Preferences::default());
        setup.onboarding_resources = [
            Resource::Cohere {
                nano: true,
                bytes: 42,
            },
            Resource::Model(AssistantModel::Qwen4B),
            Resource::Cohere {
                nano: false,
                bytes: 27,
            },
            Resource::EmbeddingModel(EmbeddingModel::Qwen3),
        ]
        .into();
        setup.handle_cohere_failure(false);
        assert_eq!(setup.onboarding_resources.len(), 2);
        assert!(matches!(setup.onboarding_resources[0], Resource::Model(_)));
        assert!(matches!(
            setup.onboarding_resources[1],
            Resource::EmbeddingModel(_)
        ));
    }

    #[test]
    fn changed_cohere_quote_stops_the_setup_queue_for_new_consent() {
        let mut setup = LocalSetup::from_preferences(&Preferences::default());
        setup.onboarding_active = true;
        setup.onboarding_resources = [
            Resource::Cohere {
                nano: false,
                bytes: 27,
            },
            Resource::Model(AssistantModel::Qwen4B),
        ]
        .into();
        setup.handle_cohere_failure(true);
        assert!(setup.onboarding_failed);
        assert!(setup.onboarding_resources.is_empty());
        assert!(setup.onboarding_speech_models.is_empty());
    }

    #[test]
    fn accelerator_choices_are_gated_by_host_and_device() {
        assert_eq!(accelerator_profile("macos-aarch64", 26, "M4", 0), None);
        assert_eq!(
            accelerator_profile("macos-aarch64", 27, "M4", 0),
            Some("apple")
        );
        assert_eq!(
            accelerator_profile("windows-x86_64", 11, "Intel Core Ultra 7 258V", 0),
            Some("intel-lnl")
        );
        assert_eq!(
            accelerator_profile("windows-x86_64", 11, "Intel Core Ultra 9 386H", 0),
            Some("intel-ptl")
        );
        assert_eq!(
            accelerator_profile("windows-x86_64", 11, "Intel Core Ultra 7 265K", 0),
            None
        );
        assert_eq!(
            accelerator_profile("windows-aarch64", 11, "Snapdragon X Elite", 0),
            Some("qualcomm")
        );
        assert_eq!(
            accelerator_profile("linux-x86_64", 0, "", 16 * GIB),
            Some("nvidia")
        );
        assert_eq!(accelerator_profile("linux-x86_64", 0, "", 8 * GIB), None);
    }

    #[test]
    fn npu_choices_match_the_device_even_with_discrete_graphics() {
        assert_eq!(
            accelerator_profile("windows-x86_64", 11, "Intel Core Ultra 7 258V", 16 * GIB),
            Some("intel-lnl")
        );
        assert_eq!(
            accelerator_choices("intel-lnl"),
            ["intel-lnl-12b", "intel-lnl"]
        );
        assert_eq!(
            accelerator_choices("intel-ptl"),
            ["intel-ptl-12b", "intel-ptl"]
        );
        assert_eq!(accelerator_choices("amd-e2b"), ["amd-12b", "amd-e2b"]);
        assert!(accelerator_choices("unknown").is_empty());
    }

    #[test]
    fn recommended_setup_uses_one_assistant_model_for_questions_and_summaries() {
        let mut setup = LocalSetup::from_preferences(&Preferences::default());
        setup.inventory.available_ram = 8 * GIB;
        setup.semantic.enabled = false;
        let resources = setup.onboarding_download_resources([]);
        assert!(resources.iter().any(|resource| matches!(resource, Resource::Package(package) if package.tool == Tool::Assistant)));
        let models = resources
            .iter()
            .filter_map(|resource| match resource {
                Resource::Model(model) => Some(*model),
                _ => None,
            })
            .collect::<Vec<_>>();
        assert_eq!(models, [AssistantModel::Qwen4B]);
    }

    #[test]
    fn fresh_embeddings_use_one_model_and_honor_explicit_selection() {
        let mut setup = LocalSetup::from_preferences(&Preferences::default());
        let recommendation = |setup: &LocalSetup| {
            setup
                .onboarding_download_resources([])
                .into_iter()
                .find_map(|resource| match resource {
                    Resource::EmbeddingModel(model) => Some(model),
                    _ => None,
                })
        };
        setup.inventory.available_ram = 4 * GIB;
        assert_eq!(recommendation(&setup), Some(EmbeddingModel::Qwen3));
        setup.inventory.available_ram = 16 * GIB;
        assert_eq!(recommendation(&setup), Some(EmbeddingModel::Qwen3));
        setup.priority = Priority::Speed;
        assert_eq!(recommendation(&setup), Some(EmbeddingModel::Qwen3));
        assert_eq!(recommendation(&setup), Some(EmbeddingModel::Qwen3));
    }

    #[test]
    fn fresh_setup_offers_compact_generation_and_one_search_model() {
        let mut setup = LocalSetup::from_preferences(&Preferences::default());
        setup.inventory.total_ram = 16 * GIB;
        setup.inventory.available_ram = 8 * GIB;
        assert_eq!(
            AssistantModel::ALL,
            [AssistantModel::Qwen4B, AssistantModel::Gemma12B]
        );
        assert_eq!(EmbeddingModel::ALL, [EmbeddingModel::Qwen3]);
        assert_eq!(
            setup.assistant_download_choice(),
            Some(AssistantModel::Qwen4B)
        );
        assert_eq!(
            setup.embedding_download_choice(),
            Some(EmbeddingModel::Qwen3)
        );
    }

    #[test]
    fn download_checks_capacity_without_using_free_ram_as_a_model_preference() {
        let mut setup = LocalSetup::from_preferences(&Preferences::default());
        setup.inventory.total_ram = 4 * GIB;
        assert_eq!(setup.assistant_download_choice(), None);
        setup.inventory.total_ram = 16 * GIB;
        setup.inventory.available_ram = GIB;
        assert_eq!(
            setup.assistant_download_choice(),
            Some(AssistantModel::Qwen4B)
        );
        assert_eq!(
            setup.embedding_download_choice(),
            Some(EmbeddingModel::Qwen3)
        );
    }

    #[test]
    fn automatic_download_prefers_a_model_that_fits_the_selected_gpu() {
        let directory = tempfile::tempdir().unwrap();
        let engine = directory.path().join("llama-server");
        std::fs::write(&engine, b"runtime").unwrap();
        let mut setup = LocalSetup::from_preferences(&Preferences::default());
        setup.inventory.total_ram = 32 * GIB;
        setup.inventory.available_ram = 24 * GIB;
        setup.priority = Priority::Detail;
        setup.inventory.assistant_engines = vec![(Compute::Vulkan, engine)];
        setup.inventory.acceleration = vec![(Compute::Vulkan, 6 * GIB)];
        assert_eq!(
            setup.assistant_download_choice(),
            Some(AssistantModel::Qwen4B)
        );
        setup.inventory.acceleration = vec![(Compute::Vulkan, 16 * GIB)];
        assert_eq!(
            setup.assistant_download_choice(),
            Some(AssistantModel::Gemma12B)
        );
    }

    #[test]
    fn onboarding_repairs_a_missing_cpu_runtime_for_an_installed_accelerator() {
        let directory = tempfile::tempdir().unwrap();
        let executable = directory.path().join("llama-server");
        std::fs::write(&executable, b"runtime").unwrap();
        let mut setup = LocalSetup::from_preferences(&Preferences::default());
        let Some(cpu) =
            runtime_tools::available(Tool::Assistant).find(|p| p.backend == Compute::Cpu)
        else {
            return;
        };
        for backend in [Compute::Hexagon, Compute::Vulkan] {
            setup.inventory.acceleration = vec![(backend, 8 * GIB)];
            setup.inventory.assistant_engines = vec![(backend, executable.clone())];
            let has_cpu = |setup: &LocalSetup| {
                setup.onboarding_download_resources([]).iter().any(
                    |resource| matches!(resource, Resource::Package(p) if p.backend == cpu.backend),
                )
            };
            assert_eq!(
                has_cpu(&setup),
                backend == Compute::Hexagon || cfg!(target_os = "linux")
            );
            setup
                .inventory
                .assistant_engines
                .push((cpu.backend, executable.clone()));
            assert!(!has_cpu(&setup));
        }
    }

    #[test]
    fn automatic_skips_accelerators_without_a_host_assistant_package() {
        let mut setup = LocalSetup::from_preferences(&Preferences::default());
        setup.inventory.acceleration = vec![(Compute::FastFlowLmNpu, 8 * GIB)];
        let fallback = setup.recommended_engine().unwrap().backend;
        assert!(matches!(fallback, Compute::Cpu | Compute::Metal));
        if let Some(gpu) =
            runtime_tools::available(Tool::Assistant).find(|p| p.backend != Compute::Cpu)
        {
            setup.inventory.acceleration.push((gpu.backend, 6 * GIB));
            assert_eq!(setup.recommended_engine().unwrap().backend, gpu.backend);
        }
    }

    #[test]
    fn macos_bundle_uses_present_sibling_helpers() {
        let stage = tempfile::tempdir().unwrap();
        let contents = stage.path().join("Sonafolio Preview.app/Contents");
        let executable = contents.join("MacOS/sonafolio-desktop");
        let helpers = contents.join("Helpers");
        std::fs::create_dir_all(&helpers).unwrap();
        for name in ["whisper-cli", "ffmpeg"] {
            let tool = helpers.join(name);
            std::fs::write(&tool, b"fixture").unwrap();
            assert_eq!(macos_bundle_helper(&executable, name), Some(tool));
        }
        assert_eq!(macos_bundle_helper(&executable, "missing"), None);
        assert_eq!(
            macos_bundle_helper(&contents.join("development/sonafolio-desktop"), "ffmpeg"),
            None
        );
    }

    #[test]
    fn automatic_prefers_capacity_on_gpu_and_small_model_on_cpu() {
        let balanced = Priority::Balanced;
        assert_eq!(
            preferred_models(16 * GIB, 24 * GIB, balanced)[0],
            AssistantModel::Gemma12B
        );
        assert_eq!(
            preferred_models(8 * GIB, 12 * GIB, balanced)[0],
            AssistantModel::Qwen4B
        );
        assert_eq!(
            preferred_models(0, 8 * GIB, balanced)[0],
            AssistantModel::Qwen4B
        );
        assert_eq!(
            preferred_models(0, 4 * GIB, balanced),
            [AssistantModel::Qwen4B]
        );
    }

    #[test]
    fn trial_order_keeps_unmeasured_accelerators_ahead_of_cpu() {
        let cpu = (Compute::Cpu, Path::new("cpu"));
        let measured_gpu = (Compute::Vulkan, Path::new("vulkan"));
        let unmeasured_gpu = (Compute::Cuda, Path::new("cuda"));
        let npu = (Compute::OpenVinoNpu, Path::new("openvino"));
        let routes = ordered_engines(
            [cpu, unmeasured_gpu, measured_gpu, npu].into_iter(),
            |backend| match backend {
                Compute::Cpu => Some(10),
                Compute::Vulkan => Some(100),
                _ => None,
            },
        );
        assert_eq!(routes, [npu, measured_gpu, unmeasured_gpu, cpu]);
    }

    #[test]
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    fn balanced_16_gib_mac_recommends_a_compact_assistant() {
        let temp = tempfile::tempdir().unwrap();
        let executable = temp.path().join("llama-server");
        std::fs::write(&executable, b"runtime").unwrap();
        let mut setup = LocalSetup::from_preferences(&Preferences::default());
        setup.inventory.assistant_engines = vec![(Compute::Metal, executable)];
        setup.inventory.acceleration = vec![(Compute::Metal, 12 * GIB)];
        setup.inventory.available_ram = 12 * GIB;
        setup.inventory.total_ram = 16 * GIB;
        assert_eq!(setup.model_order()[0], AssistantModel::Qwen4B);
        setup.priority = Priority::Detail;
        assert_eq!(setup.model_order()[0], AssistantModel::Gemma12B);
        assert_eq!(
            setup.assistant_download_choice(),
            Some(AssistantModel::Qwen4B)
        );
    }

    #[test]
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    fn metal_download_is_stable_when_free_memory_changes() {
        let mut setup = LocalSetup::from_preferences(&Preferences::default());
        setup.inventory.total_ram = 24 * GIB;
        setup.compute = Compute::Metal;
        setup.inventory.available_ram = 20 * GIB;
        setup.inventory.acceleration = vec![(Compute::Metal, 16 * GIB)];
        let choice = setup.assistant_download_choice();
        assert!(choice.is_some());
        setup.inventory.available_ram = 5 * GIB;
        setup.inventory.acceleration = vec![(Compute::Metal, 4 * GIB)];
        assert_eq!(setup.assistant_download_choice(), choice);
        assert_eq!(setup.model_order()[0], AssistantModel::Qwen4B);
    }

    #[test]
    fn longer_metal_context_is_reserved_for_post_meeting_minutes() {
        let temp = tempfile::tempdir().unwrap();
        let executable = temp.path().join("llama-server");
        let model = temp.path().join("12b.gguf");
        for file in [&executable, &model] {
            std::fs::write(file, b"fixture").unwrap();
        }
        let mut setup = LocalSetup::from_preferences(&Preferences::default());
        setup.inventory.assistant_engines = vec![(Compute::Metal, executable)];
        setup.inventory.acceleration = vec![(Compute::Metal, 16 * GIB)];
        setup.inventory.available_ram = 16 * GIB;
        setup.inventory.total_ram = 24 * GIB;
        setup.inventory.models = vec![(AssistantModel::Gemma12B, model)];
        setup.model = Some(AssistantModel::Gemma12B);
        let baseline = sonafolio_assistant::calibration::CONTEXT;
        assert_eq!(
            setup.assistant(AssistantTask::Summary).unwrap().context,
            16_384
        );
        assert_eq!(
            setup
                .live_assistant(AssistantTask::Summary)
                .unwrap()
                .context,
            baseline
        );
        assert_eq!(
            setup.assistant(AssistantTask::Question).unwrap().context,
            baseline
        );
        setup.inventory.total_ram = 16 * GIB;
        assert_eq!(
            setup.assistant(AssistantTask::Summary).unwrap().context,
            baseline
        );
    }

    #[test]
    fn cuda_uses_one_12b_model_for_live_and_final_tasks_when_it_fits() {
        let temp = tempfile::tempdir().unwrap();
        let executable = temp.path().join("llama-server");
        let model = temp.path().join("12b.gguf");
        let small = temp.path().join("4b.gguf");
        for file in [&executable, &model, &small] {
            std::fs::write(file, b"fixture").unwrap();
        }
        let mut setup = LocalSetup::from_preferences(&Preferences::default());
        setup.inventory.assistant_engines = vec![(Compute::Cuda, executable)];
        setup.inventory.acceleration = vec![(Compute::Cuda, 16 * GIB)];
        setup.inventory.available_ram = 16 * GIB;
        setup.inventory.total_ram = 32 * GIB;
        setup.inventory.models = vec![
            (AssistantModel::Gemma12B, model.clone()),
            (AssistantModel::Qwen4B, small.clone()),
        ];
        assert!(setup.cuda_12b_available());
        for task in [AssistantTask::Question, AssistantTask::Summary] {
            assert_eq!(setup.live_assistant(task).unwrap().model, model);
            assert_eq!(setup.assistant(task).unwrap().model, model);
        }
        setup.model = Some(AssistantModel::Qwen4B);
        assert_eq!(
            setup.assistant(AssistantTask::Summary).unwrap().model,
            small
        );
        setup.inventory.acceleration = vec![(Compute::Cuda, 6 * GIB)];
        assert!(!setup.cuda_12b_available());
    }

    #[test]
    fn automatic_gpu_only_install_fits_models_and_retains_a_cpu_fallback() {
        let directory = tempfile::tempdir().unwrap();
        let executable = directory.path().join("llama-server.exe");
        let model_path = directory.path().join("model.gguf");
        std::fs::write(&executable, b"runtime").unwrap();
        std::fs::write(&model_path, b"model").unwrap();
        for backend in [Compute::Cuda, Compute::Vulkan, Compute::Rocm] {
            let mut setup = LocalSetup::from_preferences(&Preferences::default());
            setup.inventory.available_ram = 24 * GIB;
            setup.inventory.assistant_engines = vec![(backend, executable.clone())];
            let cpu = (Compute::Cpu, executable.as_path());
            assert_eq!(setup.engine(), Some(cpu));

            setup.inventory.acceleration = vec![(backend, 4 * GIB)];
            let model = AssistantModel::Gemma12B;
            assert!(assistant_memory(model.bytes()) > setup.engine_budget(backend));
            let primary = (backend, executable.as_path());
            let route = setup
                .assistant_route(
                    primary,
                    (Some(model), &model_path),
                    AssistantTask::Question,
                    false,
                )
                .unwrap();
            assert_eq!(route.primary, cpu);
            assert_eq!(assistant_runtime(cpu.0, cpu.1).gpu_layers, Some(0));

            setup.inventory.acceleration = vec![(backend, 12 * GIB)];
            let route = setup
                .assistant_route(
                    primary,
                    (Some(AssistantModel::Qwen4B), &model_path),
                    AssistantTask::Question,
                    false,
                )
                .unwrap();
            assert_eq!(route.primary, primary);
            assert_eq!(route.fallbacks, [cpu]);
        }
    }

    #[test]
    fn automatic_assistant_uses_the_best_fitting_device_before_model_rank() {
        let directory = tempfile::tempdir().unwrap();
        let file = |name| {
            let path = directory.path().join(name);
            std::fs::write(&path, b"fixture").unwrap();
            path
        };
        let mut setup = LocalSetup::from_preferences(&Preferences::default());
        let small = AssistantModel::Qwen4B;
        let large = AssistantModel::Gemma12B;
        setup.inventory.available_ram = 32 * GIB;
        setup.inventory.acceleration = vec![
            (Compute::Vulkan, 16 * GIB),
            (Compute::Hexagon, assistant_memory(small.bytes())),
        ];
        setup.inventory.assistant_engines = vec![
            (Compute::Vulkan, file("gpu")),
            (Compute::Cpu, file("cpu")),
            (Compute::Hexagon, file("npu")),
        ];
        setup.inventory.models = vec![(large, file("large")), (small, file("small"))];
        setup.priority = Priority::Detail;
        for live in [true, false] {
            let (route, model, _) = setup
                .routed_assistant(AssistantTask::Question, live)
                .unwrap();
            assert_eq!(model, Some(small));
            assert_eq!(route.primary.0, Compute::Hexagon);
            assert_eq!(
                route.fallbacks.iter().map(|r| r.0).collect::<Vec<_>>(),
                [Compute::Vulkan, Compute::Cpu]
            );
        }
        setup.model = Some(large);
        assert_eq!(
            setup
                .routed_assistant(AssistantTask::Question, false)
                .unwrap()
                .0
                .primary
                .0,
            Compute::Vulkan
        );
        setup.compute = Compute::Cpu;
        assert_eq!(
            setup
                .routed_assistant(AssistantTask::Question, true)
                .unwrap()
                .0
                .primary
                .0,
            Compute::Cpu
        );
    }

    #[test]
    fn automatic_generation_prefers_a_gpu_capable_model_over_cpu_only_detail() {
        let directory = tempfile::tempdir().unwrap();
        let fixture = |name| {
            let path = directory.path().join(name);
            std::fs::write(&path, b"fixture").unwrap();
            path
        };
        let large = AssistantModel::Gemma12B;
        let small = AssistantModel::Qwen4B;
        let large_weights = fixture("large.gguf");
        let small_weights = fixture("small.gguf");
        let mut setup = LocalSetup::from_preferences(&Preferences::default());
        setup.priority = Priority::Detail;
        setup.inventory.available_ram = 32 * GIB;
        setup.inventory.acceleration = vec![(Compute::Vulkan, assistant_memory(small.bytes()))];
        setup.inventory.assistant_engines = vec![
            (Compute::Vulkan, fixture("vulkan-server")),
            (Compute::Cpu, fixture("cpu-server")),
        ];
        setup.inventory.models = vec![
            (large, large_weights.clone()),
            (small, small_weights.clone()),
        ];
        assert_eq!(setup.model().unwrap().1, large_weights);
        let automatic = setup.assistant(AssistantTask::Question).unwrap();
        assert_eq!(automatic.model, small_weights);
        assert_eq!(automatic.runtime.gpu_layers, None);

        setup.model = Some(large);
        let pinned = setup.assistant(AssistantTask::Question).unwrap();
        assert_eq!(pinned.model, large_weights);
        assert_eq!(pinned.runtime.gpu_layers, Some(0));
    }

    #[test]
    fn semantic_search_uses_an_installed_gpu_engine_when_its_budget_fits() {
        let directory = tempfile::tempdir().unwrap();
        let vulkan = directory.path().join("vulkan/llama-server");
        let rocm = directory.path().join("rocm/llama-server");
        let cpu = directory.path().join("cpu/llama-server");
        for path in [&vulkan, &rocm, &cpu] {
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, b"runtime").unwrap();
        }
        let model = EmbeddingModel::Qwen3;
        let weights = directory.path().join("embedding.gguf");
        let file = std::fs::File::create(&weights).unwrap();
        file.set_len(model.bytes()).unwrap();
        let mut setup = LocalSetup::from_preferences(&Preferences::default());
        setup.inventory.available_ram = 16 * GIB;
        setup.inventory.embedding_models = vec![(model, weights)];
        setup.inventory.assistant_engines = vec![
            (Compute::Cpu, cpu),
            (Compute::Rocm, rocm.clone()),
            (Compute::Vulkan, vulkan.clone()),
        ];
        let budget = model.bytes() + GIB;
        setup.inventory.acceleration = vec![(Compute::Vulkan, budget), (Compute::Rocm, budget)];
        let config = setup.semantic_configuration().unwrap();
        assert_eq!(config.model, model);
        assert_eq!(
            config.accelerators,
            [(Compute::Vulkan, vulkan), (Compute::Rocm, rocm)]
        );
        setup.inventory.acceleration = vec![(Compute::Vulkan, budget - 1)];
        let fallback = setup.semantic_configuration().unwrap();
        assert!(fallback.accelerators.is_empty());
        assert_eq!(fallback.cpu_executable, config.cpu_executable);
        setup.inventory.available_ram = GIB;
        assert!(setup.semantic_configuration().is_none());
    }

    #[test]
    fn search_download_requires_room_for_cpu_fallback() {
        let mut setup = LocalSetup::from_preferences(&Preferences::default());
        setup.inventory.total_ram = GIB;
        assert_eq!(setup.embedding_download_choice(), None);
    }

    #[test]
    fn assistant_priority_changes_automatic_ranking_within_memory_budget() {
        assert_eq!(
            preferred_models(16 * GIB, 24 * GIB, Priority::Speed)[0],
            AssistantModel::Qwen4B
        );
        assert_eq!(
            preferred_models(0, 24 * GIB, Priority::Detail)[0],
            AssistantModel::Gemma12B
        );
        assert_eq!(
            preferred_models(0, 4 * GIB, Priority::Detail),
            [AssistantModel::Qwen4B]
        );
    }

    #[test]
    fn live_assistant_reserves_memory_for_recording_with_automatic_models() {
        let directory = tempfile::tempdir().unwrap();
        let large = directory.path().join("large.gguf");
        let small = directory.path().join("small.gguf");
        for path in [&large, &small] {
            std::fs::write(path, b"model").unwrap();
        }
        let mut setup = LocalSetup::from_preferences(&Preferences::default());
        setup.priority = Priority::Detail;
        setup.inventory.available_ram = 16 * GIB;
        setup.inventory.models = vec![
            (AssistantModel::Gemma12B, large.clone()),
            (AssistantModel::Qwen4B, small.clone()),
        ];
        assert_eq!(setup.model().unwrap().1, large);
        assert_eq!(setup.assistant_models(true).next().unwrap().1, small);
        setup.inventory.models.pop();
        assert!(setup.assistant_models(true).next().is_none());
        setup.model = Some(AssistantModel::Gemma12B);
        assert_eq!(setup.assistant_models(true).next().unwrap().1, large);
    }

    #[test]
    fn shared_assistant_choice_round_trips() {
        let mut preferences = Preferences::default();
        let mut setup = LocalSetup::from_preferences(&preferences);
        setup.model = Some(AssistantModel::Gemma12B);
        setup.save_to(&mut preferences);
        let saved = serde_json::to_value(&preferences).unwrap();
        assert!(saved.get("summaryModel").is_none());
        let reloaded = LocalSetup::from_preferences(&serde_json::from_value(saved).unwrap());
        assert_eq!(reloaded.model, setup.model);
    }

    #[test]
    fn both_tasks_use_the_same_installed_or_custom_model() {
        let fixture = tempfile::tempdir().unwrap();
        let executable = fixture.path().join("llama-server");
        let managed = fixture.path().join("managed.gguf");
        let custom = fixture.path().join("custom.gguf");
        for file in [&executable, &managed, &custom] {
            std::fs::write(file, b"fixture").unwrap();
        }
        let mut setup = LocalSetup::from_preferences(&Preferences::default());
        setup.model = Some(AssistantModel::Qwen4B);
        setup.inventory.models = vec![(AssistantModel::Qwen4B, managed.clone())];
        setup.custom.executable = Some(executable);
        let assert_tasks = |expected: &Path, setup: &LocalSetup| {
            assert_eq!(
                setup.assistant(AssistantTask::Question).unwrap().model,
                expected
            );
            assert_eq!(
                setup.assistant(AssistantTask::Summary).unwrap().model,
                expected
            );
        };
        assert_tasks(&managed, &setup);
        setup.custom.model = Some(custom.clone());
        assert_tasks(&custom, &setup);
    }
}
