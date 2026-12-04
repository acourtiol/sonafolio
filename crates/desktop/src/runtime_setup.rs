use super::{
    Reader,
    appearance::{Language, language},
    button,
    model_guide::{default_models, priority_label, size_label},
    preferences::{Preferences, RuntimeFiles, SemanticPreferences, preference_file},
    semantic_search,
    settings::option,
    speech_engines::graphics_memory,
};
use gpui::{AnyElement, Context, PathPromptOptions, Role, div, prelude::*};
use serde::{Deserialize, Serialize};
use sonafolio_assistant::SummaryRuntime;
use sonafolio_speech::{
    catalog::{AssistantModel, EmbeddingModel, ModelCandidate, Priority},
    download_assistant_model, download_catalog_component,
    managed_runtime::{Compute, RuntimeAsset},
    model_storage::{CatalogModel, SlideTextModel},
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

mod calibration;

pub(super) struct LocalSetup {
    custom: RuntimeFiles,
    custom_media: Option<PathBuf>,
    compute: Compute,
    model: Option<AssistantModel>,
    priority: Priority,
    summary_model: SummaryModel,
    semantic: SemanticPreferences,
    semantic_choices: bool,
    inventory: Inventory,
    scanning: bool,
    transfer: Option<Arc<Transfer>>,
    onboarding_resources: VecDeque<Resource>,
    onboarding_speech_models: Vec<ModelCandidate>,
    onboarding_active: bool,
    onboarding_pending: bool,
    onboarding_failed: bool,
    calibration: calibration::State,
}

#[derive(Default)]
struct Inventory {
    assistant_engines: Vec<(Compute, PathBuf)>,
    media_engine: Option<PathBuf>,
    models: Vec<(AssistantModel, PathBuf)>,
    embedding_models: Vec<(EmbeddingModel, PathBuf)>,
    acceleration: Vec<(Compute, u64)>,
    available_ram: u64,
    benchmarks: calibration::Benchmarks,
}

pub(super) struct AssistantEngine {
    pub runtime: SummaryRuntime,
    pub model: PathBuf,
    pub sha256: Option<&'static str>,
}

type InstalledEngine<'a> = (Compute, &'a Path);

struct AssistantRoute<'a> {
    primary: InstalledEngine<'a>,
    fallback: Option<InstalledEngine<'a>>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum AssistantTask {
    Question,
    Summary,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) enum SummaryModel {
    #[default]
    FollowQuestions,
    Automatic,
    Model(AssistantModel),
}

#[derive(Clone, Copy)]
pub(super) enum Resource {
    Package(&'static Package),
    WhisperRuntime(&'static RuntimeAsset),
    Model(AssistantModel),
    EmbeddingModel(EmbeddingModel),
    SlideText(SlideTextModel),
}

#[derive(Clone, Copy)]
enum CustomResource {
    AssistantEngine,
    AssistantModel,
    Media,
}

struct Transfer {
    resource: Resource,
    cancelled: AtomicBool,
    received: AtomicU64,
}

impl Resource {
    pub(super) fn bytes(self) -> u64 {
        match self {
            Self::Package(package) => package.bytes,
            Self::WhisperRuntime(asset) => asset.bytes,
            Self::Model(model) => model.bytes(),
            Self::EmbeddingModel(model) => model.bytes(),
            Self::SlideText(model) => CatalogModel::SlideText(model).download_bytes(),
        }
    }

    pub(super) fn label(self, locale: Language) -> &'static str {
        match self {
            Self::Package(package) if package.tool == Tool::Media => {
                locale.pick("media decoder", "décodeur multimédia")
            }
            Self::Package(_) => locale.pick("assistant engine", "moteur de l’assistant"),
            Self::WhisperRuntime(asset) if asset.backend == Compute::FastFlowLmNpu => locale.pick(
                "Experimental FastFlowLM 1.0.14 · Ryzen AI 400 NPU + Whisper model",
                "FastFlowLM expérimental 1.0.14 · NPU AMD XDNA2 + modèle Whisper",
            ),
            Self::WhisperRuntime(asset) if asset.backend == Compute::Cuda => {
                locale.pick("NVIDIA CUDA transcription", "Transcription NVIDIA CUDA")
            }
            Self::WhisperRuntime(_) => locale.pick("Whisper engine", "Moteur Whisper"),
            Self::Model(model) => model.label(),
            Self::EmbeddingModel(model) => model.label(),
            Self::SlideText(model) => crate::model_library::slide_model_label(model, locale),
        }
    }

    fn install(self, transfer: &Transfer) -> io::Result<PathBuf> {
        let cancelled = &transfer.cancelled;
        let received = &transfer.received;
        let missing_folder = || io::Error::other("The local app folder is unavailable.");
        match self {
            Self::Package(package) => runtime_tools::install(
                &runtime_root().ok_or_else(missing_folder)?,
                package,
                None,
                cancelled,
                received,
            ),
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
            Self::SlideText(model) => download_catalog_component(
                model.component_id(),
                &models_root().ok_or_else(missing_folder)?,
                cancelled,
                received,
            ),
        }
    }
}

impl Inventory {
    fn scan(device: &str) -> Self {
        crate::speech_engines::check_cuda_driver();
        let mut system = sysinfo::System::new_all()
            .unwrap_or_else(|error| panic!("Could not inspect local hardware: {error}"));
        system.refresh_memory();
        let available_ram = system.available_memory();
        let acceleration = [
            Compute::Metal,
            Compute::Cuda,
            Compute::Rocm,
            Compute::Vulkan,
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
            crate::runtime_updates::active_path(&runtime_component_id(package))
                .or_else(|| runtime_tools::installed_executable(managed.as_deref()?, package))
        };
        let mut assistant_engines: Vec<_> = runtime_tools::available(Tool::Assistant)
            .filter_map(|package| Some((package.backend, installed(package)?)))
            .collect();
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
        let benchmarks = calibration::Benchmarks::scan(
            &mut system,
            device,
            &assistant_engines,
            &models,
            &embedding_models,
        );
        Self {
            assistant_engines,
            media_engine,
            models,
            embedding_models,
            acceleration,
            available_ram,
            benchmarks,
        }
    }
}

impl LocalSetup {
    pub fn from_preferences(preferences: &Preferences) -> Self {
        Self {
            custom: preferences.summary.clone(),
            custom_media: preferences.ffmpeg.clone(),
            compute: preferences.assistant_compute.unwrap_or_default(),
            model: preferences.assistant_model,
            priority: preferences.assistant_priority,
            summary_model: preferences.summary_model,
            semantic: preferences.semantic_search,
            semantic_choices: false,
            inventory: Inventory::default(),
            scanning: false,
            transfer: None,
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
        preferences.summary_model = self.summary_model;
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
            .map(|(backend, _)| format!("assistant-{}", backend.as_str()))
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
        if self.engine().is_none()
            && let Some(package) = self.recommended_engine()
        {
            resources.push(Resource::Package(package));
        }
        if self.model(AssistantTask::Question).is_none()
            && let Some(model) = self.model_order(AssistantTask::Question).into_iter().next()
        {
            resources.push(Resource::Model(model));
        }
        if self.embedding_model().is_none()
            && let Some(model) = EmbeddingModel::ALL
                .into_iter()
                .find(|model| self.inventory.available_ram >= model.bytes() * 2 + GIB)
        {
            resources.push(Resource::EmbeddingModel(model));
        }
        resources
    }

    pub(super) fn set_onboarding_speech_models(&mut self, models: Vec<ModelCandidate>) {
        self.onboarding_speech_models = models;
    }

    pub fn semantic_enabled(&self) -> bool {
        self.semantic.enabled
    }

    pub fn semantic_configuration(&self) -> Option<semantic_search::Configuration> {
        if !self.semantic.enabled {
            return None;
        }
        let executable = self.embedding_engine()?.to_owned();
        let (model, weights) = self.embedding_model()?;
        Some(semantic_search::Configuration {
            executable,
            weights: weights.to_owned(),
            model,
        })
    }

    fn embedding_engine(&self) -> Option<&Path> {
        self.custom
            .executable
            .as_deref()
            .filter(|path| embedding_engine(path))
            .or_else(|| managed_embedding_engine(&self.inventory.assistant_engines))
    }

    fn managed_embeddings(&self) -> bool {
        self.embedding_engine().is_some_and(|executable| {
            managed_embedding_engine(&self.inventory.assistant_engines) == Some(executable)
        })
    }

    fn embedding_model(&self) -> Option<(EmbeddingModel, &Path)> {
        let installed = |model| {
            self.inventory
                .embedding_models
                .iter()
                .find_map(|(candidate, path)| {
                    (*candidate == model && path.is_file()).then_some((model, path.as_path()))
                })
        };
        if let Some(model) = self.semantic.model {
            return installed(model);
        }
        let order = if self.inventory.available_ram >= 8 * GIB {
            [
                EmbeddingModel::Qwen3,
                EmbeddingModel::BgeM3,
                EmbeddingModel::Gemma,
            ]
        } else {
            EmbeddingModel::ALL
        };
        let mut eligible: Vec<_> = order
            .into_iter()
            .filter(|model| self.inventory.available_ram >= model.bytes() * 2 + GIB)
            .collect();
        if self.priority == Priority::Speed {
            eligible.sort_by_key(|model| model.bytes());
            if self.managed_embeddings() {
                self.inventory
                    .benchmarks
                    .order_search_by_speed(&mut eligible);
            }
        }
        eligible.into_iter().find_map(installed)
    }

    pub fn render_semantic_search(&self, cx: &mut Context<Reader>) -> impl IntoElement {
        let locale = language(cx);
        let title = locale.pick("Related passages", "Passages associés");
        let mut section = div().id("semantic-search-settings").flex().flex_col().gap_2().child(
            div().id("semantic-search-heading").role(Role::Heading).aria_level(3).aria_label(title).child(title)
        ).child(div().text_sm().child(locale.pick(
            "Find ideas and paraphrases in your transcripts. The model and search index stay on this computer.",
            "Retrouvez des idées et des reformulations dans vos transcriptions. Le modèle et l’index de recherche restent sur cet ordinateur.",
        ))).child(button(
            "toggle-semantic-search",
            if self.semantic.enabled {
                locale.pick("Turn off related passages", "Désactiver les passages associés")
            } else {
                locale.pick("Turn on related passages", "Activer les passages associés")
            }.into(),
            Reader::toggle_semantic_search,
            cx,
        ));
        if !self.semantic.enabled || self.installing() {
            return section;
        }
        if self.scanning {
            return section.child(div().text_sm().child(locale.pick(
                "Checking local search models…",
                "Vérification des modèles de recherche locaux…",
            )));
        }
        if self.embedding_engine().is_none()
            && let Some(package) = runtime_tools::available(Tool::Assistant)
                .min_by_key(|package| package.backend != Compute::Cpu)
        {
            section = section.child(button(
                "install-local-search-engine",
                locale
                    .pick(
                        "Install local search engine",
                        "Installer le moteur de recherche local",
                    )
                    .into(),
                move |reader, cx| reader.install_local(Resource::Package(package), cx),
                cx,
            ));
        }
        let selected = match (self.semantic.model, self.embedding_model()) {
            (None, Some((model, _))) => locale.pick(
                format!("Automatic · {}", model.label()),
                format!("Automatique · {}", model.label()),
            ),
            (Some(model), _) => model.label().to_owned(),
            (None, None) => locale
                .pick(
                    "Automatic · choose an installed model",
                    "Automatique · choisir un modèle installé",
                )
                .into(),
        };
        section = section
            .child(
                div()
                    .id("semantic-search-model-status")
                    .role(Role::Status)
                    .aria_label(selected.clone())
                    .text_sm()
                    .child(selected),
            )
            .child(button(
                "semantic-search-model-choices",
                if self.semantic_choices {
                    locale.pick("Hide search models", "Masquer les modèles de recherche")
                } else {
                    locale.pick("Choose search model", "Choisir le modèle de recherche")
                }
                .into(),
                |reader, cx| {
                    reader.local_setup.semantic_choices = !reader.local_setup.semantic_choices;
                    cx.notify();
                },
                cx,
            ));
        if !self.semantic_choices {
            if self.embedding_model().is_none() {
                section = section.child(embedding_download(
                    self.semantic.model.unwrap_or(EmbeddingModel::Gemma),
                    3,
                    cx,
                ));
            }
            return section;
        }
        if self.semantic.model.is_some() {
            section = section.child(button(
                "automatic-semantic-search-model",
                locale
                    .pick(
                        "Choose search model automatically",
                        "Choisir automatiquement le modèle de recherche",
                    )
                    .into(),
                |reader, cx| reader.select_semantic_model(None, cx),
                cx,
            ));
        }
        for (index, model) in EmbeddingModel::ALL.into_iter().enumerate() {
            let description = search_model_description(model, locale);
            let label = format!("{} · {description}", model.label());
            let mut item = div()
                .id(("semantic-model-option", index))
                .role(Role::Group)
                .aria_label(label.clone())
                .child(label);
            if self
                .inventory
                .embedding_models
                .iter()
                .any(|(installed, _)| *installed == model)
            {
                if self.semantic.model != Some(model) {
                    item = item.child(button(
                        ("use-semantic-model", index),
                        locale.pick(
                            format!("Use {}", model.label()),
                            format!("Utiliser {}", model.label()),
                        ),
                        move |reader, cx| reader.select_semantic_model(Some(model), cx),
                        cx,
                    ));
                }
            } else {
                item = item.child(embedding_download(model, index, cx));
            }
            section = section.child(item);
        }
        section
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
            self.installed_engine(self.compute)
        } else {
            self.automatic_engines().next()
        }
    }

    fn acceleration_budget(&self, backend: Compute) -> u64 {
        self.inventory
            .acceleration
            .iter()
            .find(|(kind, _)| *kind == backend)
            .map_or(0, |(_, bytes)| *bytes)
    }

    fn engine_budget(&self, backend: Compute) -> u64 {
        if backend == Compute::Cpu {
            self.inventory.available_ram
        } else {
            self.acceleration_budget(backend)
        }
    }

    fn fastest_engine(
        &self,
        model: AssistantModel,
        task: AssistantTask,
    ) -> Option<(InstalledEngine<'_>, u64)> {
        self.automatic_engines()
            .filter_map(|engine| {
                let elapsed = self.inventory.benchmarks.generation_ms(
                    engine.0,
                    model,
                    task,
                    self.engine_budget(engine.0),
                )?;
                Some((engine, elapsed))
            })
            .min_by_key(|(_, elapsed)| *elapsed)
    }

    pub(super) fn library_assistant_rank(&self, model: AssistantModel) -> usize {
        self.model_order(AssistantTask::Question)
            .iter()
            .position(|candidate| *candidate == model)
            .unwrap_or(AssistantModel::ALL.len())
    }

    pub(super) fn library_assistant_speed(&self, model: AssistantModel) -> Option<u64> {
        let task = AssistantTask::Question;
        let (backend, _) = self.engine()?;
        if self.compute == Compute::Automatic && backend != Compute::Automatic {
            self.fastest_engine(model, task).map(|(_, elapsed)| elapsed)
        } else {
            self.inventory.benchmarks.generation_ms(
                backend,
                model,
                task,
                self.engine_budget(backend),
            )
        }
    }

    pub(super) fn library_search_rank(&self, model: EmbeddingModel, by_speed: bool) -> usize {
        let mut order = EmbeddingModel::ALL;
        if by_speed || self.priority == Priority::Speed {
            order.sort_by_key(|model| model.bytes());
            if self.managed_embeddings() {
                self.inventory.benchmarks.order_search_by_speed(&mut order);
            }
        } else if self.inventory.available_ram >= 8 * GIB {
            order = [
                EmbeddingModel::Qwen3,
                EmbeddingModel::BgeM3,
                EmbeddingModel::Gemma,
            ];
        }
        order
            .iter()
            .position(|candidate| *candidate == model)
            .unwrap_or_default()
    }

    fn assistant_route<'a>(
        &'a self,
        default: InstalledEngine<'a>,
        model: (Option<AssistantModel>, &Path),
        task: AssistantTask,
    ) -> AssistantRoute<'a> {
        if self.compute != Compute::Automatic || default.0 == Compute::Automatic {
            return AssistantRoute {
                primary: default,
                fallback: None,
            };
        }

        let bytes = model.0.map_or_else(
            || model.1.metadata().map_or(0, |metadata| metadata.len()),
            AssistantModel::bytes,
        );
        let needed = assistant_memory(bytes);
        let default = if needed > self.engine_budget(default.0) {
            self.automatic_engines()
                .find(|(backend, _)| needed <= self.engine_budget(*backend))
                .unwrap_or(default)
        } else {
            default
        };
        let primary = model
            .0
            .and_then(|model| self.fastest_engine(model, task))
            .map_or(default, |(engine, _)| engine);
        let fallback = std::iter::once(default)
            .chain(self.installed_engine(Compute::Cpu))
            .chain(self.automatic_engines())
            .find(|engine| *engine != primary && needed <= self.engine_budget(engine.0));
        AssistantRoute { primary, fallback }
    }

    fn recommended_engine(&self) -> Option<&'static Package> {
        let package_for =
            |backend| runtime_tools::available(Tool::Assistant).find(|p| p.backend == backend);
        if self.compute == Compute::Automatic {
            return self
                .inventory
                .acceleration
                .iter()
                .map(|&(backend, _)| backend)
                .chain([Compute::Cpu, Compute::Metal])
                .find_map(package_for);
        }
        package_for(self.compute).or_else(|| {
            // Apple ships a single assistant executable for GPU offload and CPU-only use.
            (self.compute == Compute::Cpu)
                .then(|| package_for(Compute::Metal))
                .flatten()
        })
    }

    fn inherits_question_model(&self, task: AssistantTask) -> bool {
        task == AssistantTask::Question || self.summary_model == SummaryModel::FollowQuestions
    }

    fn pinned_model(&self, task: AssistantTask) -> Option<AssistantModel> {
        if self.inherits_question_model(task) {
            self.model
        } else if let SummaryModel::Model(model) = self.summary_model {
            Some(model)
        } else {
            None
        }
    }

    fn model_order(&self, task: AssistantTask) -> Vec<AssistantModel> {
        if let Some(model) = self.pinned_model(task) {
            return vec![model];
        }
        let engine = self
            .engine()
            .map(|(backend, _)| backend)
            .or_else(|| self.recommended_engine().map(|package| package.backend));
        let accelerated = match engine {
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
        let mut order = preferred_models(accelerated, self.inventory.available_ram, self.priority);
        if self.priority == Priority::Speed
            && let Some(engine) = engine
        {
            let task = if self.inherits_question_model(task) {
                AssistantTask::Question
            } else {
                task
            };
            calibration::order_measured(&mut order, |model| {
                if self.compute == Compute::Automatic && engine != Compute::Automatic {
                    self.fastest_engine(model, task).map(|(_, elapsed)| elapsed)
                } else {
                    self.inventory
                        .benchmarks
                        .generation_ms(engine, model, task, u64::MAX)
                }
            });
        }
        order
    }

    fn model(&self, task: AssistantTask) -> Option<(Option<AssistantModel>, &Path)> {
        if self.inherits_question_model(task)
            && let Some(path) = self.custom.model.as_deref().filter(|path| valid(path))
        {
            return Some((None, path));
        }
        self.model_order(task).into_iter().find_map(|model| {
            let (_, path) = self
                .inventory
                .models
                .iter()
                .find(|(installed, _)| *installed == model)?;
            path.is_file().then_some((Some(model), path.as_path()))
        })
    }

    pub fn assistant(&self, task: AssistantTask) -> Option<AssistantEngine> {
        let default = self.engine()?;
        let (choice, model) = self.model(task)?;
        let route = self.assistant_route(default, (choice, model), task);
        let mut runtime = assistant_runtime(route.primary.0, route.primary.1);
        if let Some((backend, executable)) = route.fallback {
            runtime = runtime.with_local_startup_fallback(executable, cpu_layers(backend));
        }
        Some(AssistantEngine {
            runtime,
            model: model.to_owned(),
            sha256: choice.map(AssistantModel::sha256),
        })
    }

    pub fn ready(&self, task: AssistantTask) -> bool {
        self.engine().is_some() && self.model(task).is_some()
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
                .child(locale.pick("Local assistant", "Assistant local")),
        );
        if self.installing() {
            return panel.child(self.render_transfer(cx));
        }
        if self.scanning && !self.ready(task) {
            return panel.child(locale.pick(
                "Checking installed tools and models…",
                "Vérification des outils et modèles installés…",
            ));
        }
        let engine = self.engine();
        let model = self.model(task);
        if let Some(default) = engine {
            let backend = model.map_or(default.0, |model| {
                self.assistant_route(default, model, task).primary.0
            });
            let text = locale.pick(
                format!("Engine · {}", backend_label(backend, locale)),
                format!("Moteur · {}", backend_label(backend, locale)),
            );
            panel = panel.child(
                div()
                    .id("assistant-engine")
                    .role(Role::Status)
                    .aria_label(text.clone())
                    .child(text),
            );
        } else if !busy {
            if let Some(package) = self.recommended_engine() {
                let size = size_label(package.bytes, locale);
                let backend = if self.compute == Compute::Cpu {
                    Compute::Cpu
                } else {
                    package.backend
                };
                panel = panel.child(button(
                    "assistant-install-engine",
                    locale.pick(
                        format!(
                            "Install assistant engine · {} · {size}",
                            backend_label(backend, locale)
                        ),
                        format!(
                            "Installer le moteur de l’assistant · {} · {size}",
                            backend_label(backend, locale)
                        ),
                    ),
                    move |reader, cx| reader.install_local(Resource::Package(package), cx),
                    cx,
                ));
            } else if !advanced {
                panel = panel.child(custom_button(
                    CustomResource::AssistantEngine,
                    self.custom.executable.as_deref(),
                    cx,
                ));
            }
        }
        if let Some((choice, path)) = model {
            let name = choice.map_or_else(
                || filename(path).to_owned(),
                |model| model.label().to_owned(),
            );
            panel = panel.child(locale.pick(format!("Model · {name}"), format!("Modèle · {name}")));
        } else if !busy && (engine.is_some() || advanced) {
            let choice = self.model_order(task)[0];
            let size = size_label(choice.bytes(), locale);
            let name = choice.label();
            let label = if self.pinned_model(task).is_none() {
                locale.pick(
                    format!("Download recommended model · {name} · {size}"),
                    format!("Télécharger le modèle recommandé · {name} · {size}"),
                )
            } else {
                locale.pick(
                    format!("Download {name} · {size}"),
                    format!("Télécharger {name} · {size}"),
                )
            };
            panel = panel.child(button(
                "assistant-download-model",
                label,
                move |reader, cx| reader.install_local(Resource::Model(choice), cx),
                cx,
            ));
        }
        if !busy {
            if advanced {
                panel = panel.child(self.render_choices(cx));
            } else {
                panel = panel.child(button(
                    "assistant-open-settings",
                    locale
                        .pick("Assistant settings", "Paramètres de l’assistant")
                        .into(),
                    Reader::show_settings,
                    cx,
                ));
            }
        }
        panel
    }

    fn render_choices(&self, cx: &mut Context<Reader>) -> impl IntoElement {
        let locale = language(cx);
        let mut engines = div().flex().flex_wrap().gap_2();
        if self.compute != Compute::Automatic || self.custom.executable.is_some() {
            engines = engines.child(button(
                "assistant-auto-engine",
                locale
                    .pick(
                        "Choose engine automatically",
                        "Choisir le moteur automatiquement",
                    )
                    .into(),
                |reader, cx| reader.select_assistant_compute(Compute::Automatic, cx),
                cx,
            ));
        }
        let choices = runtime_tools::available(Tool::Assistant)
            .map(|package| package.backend)
            .chain(cfg!(all(target_os = "macos", target_arch = "aarch64")).then_some(Compute::Cpu));
        for backend in choices {
            if self.compute == backend && self.custom.executable.is_none() {
                continue;
            }
            engines = engines.child(button(
                ("assistant-engine-choice", backend as usize),
                backend_label(backend, locale).into(),
                move |reader, cx| reader.select_assistant_compute(backend, cx),
                cx,
            ));
        }
        engines = engines.child(custom_button(
            CustomResource::AssistantEngine,
            self.custom.executable.as_deref(),
            cx,
        ));

        let mut models = div().flex().flex_col().gap_2();
        if self.model.is_some() || self.custom.model.is_some() {
            models = models.child(button(
                "assistant-auto-model",
                locale
                    .pick(
                        "Choose model automatically",
                        "Choisir le modèle automatiquement",
                    )
                    .into(),
                |reader, cx| reader.select_assistant_model(None, cx),
                cx,
            ));
        }
        for (index, model) in AssistantModel::ALL.into_iter().enumerate() {
            let installed = self
                .inventory
                .models
                .iter()
                .any(|(choice, _)| *choice == model);
            let detail = if installed {
                locale.pick("Installed", "Installé").to_owned()
            } else {
                size_label(model.bytes(), locale)
            };
            let label = format!("{} · {detail}", model.label());
            let selected = self.custom.model.is_none() && self.model == Some(model);
            let item = div()
                .flex()
                .gap_2()
                .items_center()
                .flex_wrap()
                .child(if selected {
                    div()
                        .id(("assistant-selected-model", index))
                        .role(Role::Status)
                        .child(label)
                        .into_any_element()
                } else {
                    button(
                        ("assistant-model-choice", index),
                        label,
                        move |reader, cx| reader.select_assistant_model(Some(model), cx),
                        cx,
                    )
                    .into_any_element()
                });
            models = models.child(item.child(model_description(model, locale)));
        }
        let models = models.child(custom_button(
            CustomResource::AssistantModel,
            self.custom.model.as_deref(),
            cx,
        ));
        let priority = [Priority::Balanced, Priority::Speed, Priority::Detail]
            .into_iter()
            .enumerate()
            .fold(div().flex().flex_wrap().gap_2(), |row, (index, choice)| {
                row.child(option(
                    ("assistant-priority", index),
                    priority_label(choice, locale),
                    self.priority == choice,
                    move |reader, cx| {
                        reader.stop_related_search(cx);
                        reader.local_setup.priority = choice;
                        reader.save_preferences();
                        cx.notify();
                    },
                    cx,
                ))
            });
        div()
            .flex()
            .flex_col()
            .gap_3()
            .child(engines)
            .child(
                div()
                    .child(locale.pick(
                        "Automatic model preference",
                        "Préférence du modèle automatique",
                    ))
                    .child(priority),
            )
            .child(
                div()
                    .child(locale.pick("Question model", "Modèle pour les questions"))
                    .child(models),
            )
            .child(self.render_summary_model(cx))
    }

    fn render_summary_model(&self, cx: &mut Context<Reader>) -> impl IntoElement {
        let locale = language(cx);
        let mut options = div().flex().flex_wrap().gap_2();
        for (index, choice) in [SummaryModel::FollowQuestions, SummaryModel::Automatic]
            .into_iter()
            .chain(AssistantModel::ALL.map(SummaryModel::Model))
            .enumerate()
        {
            let label = match choice {
                SummaryModel::FollowQuestions => locale.pick(
                    "Use question model",
                    "Utiliser le modèle pour les questions",
                ),
                SummaryModel::Automatic => locale.pick("Automatic", "Automatique"),
                SummaryModel::Model(model) => model.label(),
            };
            options = options.child(option(
                ("summary-model-choice", index),
                label,
                self.summary_model == choice,
                move |reader, cx| {
                    reader.local_setup.summary_model = choice;
                    reader.save_preferences();
                    cx.notify();
                },
                cx,
            ));
        }
        let task = AssistantTask::Summary;
        let mut panel = div()
            .flex()
            .flex_col()
            .gap_2()
            .child(locale.pick(
                "Summary and recap model",
                "Modèle pour les résumés et comptes rendus",
            ))
            .child(options);
        if self.summary_model != SummaryModel::FollowQuestions {
            if let Some((Some(model), _)) = self.model(task) {
                let name = model.label();
                panel =
                    panel.child(locale.pick(format!("Model · {name}"), format!("Modèle · {name}")));
            } else {
                let model = self.model_order(task)[0];
                let name = model.label();
                let size = size_label(model.bytes(), locale);
                panel = panel.child(div().flex().child(button(
                    "summary-download-model",
                    locale.pick(
                        format!("Download {name} · {size}"),
                        format!("Télécharger {name} · {size}"),
                    ),
                    move |reader, cx| reader.install_local(Resource::Model(model), cx),
                    cx,
                )));
            }
        }
        panel
    }

    pub fn render_media(&self, cx: &mut Context<Reader>) -> impl IntoElement {
        let locale = language(cx);
        let mut panel = div().flex().flex_col().gap_2();
        if self.decoder().is_some() {
            panel = panel.child(locale.pick("Media decoder ready", "Décodeur multimédia prêt"));
        } else if self.scanning {
            panel = panel.child(locale.pick(
                "Checking for the media decoder…",
                "Recherche du décodeur multimédia…",
            ));
        } else if sonafolio_speech::supports_mlx() {
            panel = panel.child(button(
                "media-install-publisher",
                locale
                    .pick("Install media decoder", "Installer le décodeur multimédia")
                    .into(),
                Reader::request_media_runtime,
                cx,
            ));
        } else if let Some(package) = runtime_tools::available(Tool::Media).next() {
            let size = size_label(package.bytes, locale);
            panel = panel.child(button(
                "media-install-engine",
                locale.pick(
                    format!("Install media decoder · {size}"),
                    format!("Installer le décodeur multimédia · {size}"),
                ),
                move |reader, cx| reader.install_local(Resource::Package(package), cx),
                cx,
            ));
        }
        panel = panel.child(custom_button(
            CustomResource::Media,
            self.custom_media.as_deref(),
            cx,
        ));
        if self.custom_media.is_some() {
            panel = panel.child(button(
                "media-auto-engine",
                locale
                    .pick(
                        "Use the app’s media decoder",
                        "Utiliser le décodeur multimédia de l’application",
                    )
                    .into(),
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

    pub fn render_transfer(&self, cx: &mut Context<Reader>) -> impl IntoElement {
        let locale = language(cx);
        let job = self.transfer.as_ref().expect("transfer is active");
        let received = job.received.load(Ordering::Relaxed);
        let total = job.resource.bytes();
        let label = job.resource.label(locale);
        let message = if job.cancelled.load(Ordering::Relaxed) {
            locale.pick(
                "Cancelling download…".into(),
                "Annulation du téléchargement…".into(),
            )
        } else if received >= total {
            locale.pick(
                format!("Verifying {label}…"),
                format!("Vérification · {label}…"),
            )
        } else {
            let size = size_label(total, locale);
            let received = size_label(received, locale);
            locale.pick(
                format!("Downloading {label} · {received} / {size}"),
                format!("Téléchargement · {label} · {received} / {size}"),
            )
        };
        div()
            .flex()
            .flex_wrap()
            .gap_2()
            .items_center()
            .child(
                div()
                    .id("runtime-setup-progress")
                    .role(Role::Status)
                    .aria_label(message.clone())
                    .child(message),
            )
            .child(button(
                "runtime-setup-cancel",
                locale
                    .pick("Cancel download", "Annuler le téléchargement")
                    .into(),
                Reader::cancel_local_setup,
                cx,
            ))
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
        locale.pick(
            format!("Download {name} · {size}"),
            format!("Télécharger {name} · {size}"),
        ),
        move |reader, cx| reader.install_local(Resource::EmbeddingModel(model), cx),
        cx,
    )
}

fn preferred_models(accelerated: u64, ram: u64, priority: Priority) -> Vec<AssistantModel> {
    let quality = [
        AssistantModel::Gemma12B,
        AssistantModel::Qwen35,
        AssistantModel::GemmaE4B,
    ];
    let fits = |model: AssistantModel, budget| assistant_memory(model.bytes()) <= budget;
    if priority != Priority::Balanced {
        let mut order: Vec<_> = quality
            .into_iter()
            .filter(|model| fits(*model, accelerated.max(ram)))
            .chain(std::iter::once(AssistantModel::Qwen4B))
            .collect();
        if priority == Priority::Speed {
            order.sort_by_key(|model| model.bytes());
        }
        return order;
    }
    quality
        .into_iter()
        .filter(|model| fits(*model, accelerated))
        .chain(std::iter::once(AssistantModel::Qwen4B))
        .chain(
            quality
                .into_iter()
                .rev()
                .filter(|model| !fits(*model, accelerated) && fits(*model, ram)),
        )
        .collect()
}

fn assistant_memory(bytes: u64) -> u64 {
    bytes.saturating_add(bytes / 4).saturating_add(3 * GIB / 2)
}

fn cpu_layers(backend: Compute) -> Option<u32> {
    (backend == Compute::Cpu).then_some(0)
}

fn assistant_runtime(backend: Compute, executable: &Path) -> SummaryRuntime {
    let mut runtime = SummaryRuntime::new(executable);
    runtime.gpu_layers = cpu_layers(backend);
    if backend == Compute::Cuda {
        runtime.with_cuda_preference()
    } else {
        runtime
    }
}

pub(super) fn model_description(model: AssistantModel, locale: Language) -> &'static str {
    match model {
        AssistantModel::Qwen4B => locale.pick(
            "Fast answers with less memory.",
            "Réponses rapides avec moins de mémoire.",
        ),
        AssistantModel::GemmaE4B => locale.pick(
            "Everyday summaries for French and mixed-language meetings.",
            "Résumés de réunions en français ou multilingues.",
        ),
        AssistantModel::Qwen35 => locale.pick(
            "Detailed multilingual answers on a capable computer.",
            "Réponses multilingues détaillées sur un ordinateur puissant.",
        ),
        AssistantModel::Gemma12B => locale.pick(
            "Detailed summaries and answers. Best with a high-memory GPU.",
            "Résumés et réponses détaillés. Préférez un GPU avec beaucoup de mémoire.",
        ),
    }
}

pub(super) fn search_model_description(model: EmbeddingModel, locale: Language) -> &'static str {
    match model {
        EmbeddingModel::Gemma => locale.pick(
            "Compact multilingual search",
            "Recherche multilingue légère",
        ),
        EmbeddingModel::Qwen3 => locale.pick(
            "Multilingual search with a larger index",
            "Recherche multilingue avec un index plus volumineux",
        ),
        EmbeddingModel::BgeM3 => locale.pick(
            "Multilingual search with the largest index",
            "Recherche multilingue avec l’index le plus volumineux",
        ),
    }
}

fn backend_label(backend: Compute, locale: Language) -> &'static str {
    match backend {
        Compute::Automatic => locale.pick("Custom", "Personnalisé"),
        Compute::Cpu => locale.pick("Processor (CPU)", "Processeur (CPU)"),
        Compute::Vulkan => locale.pick("Vulkan (most GPUs)", "Vulkan (la plupart des GPU)"),
        Compute::Rocm => "ROCm (AMD)",
        Compute::Cuda => "CUDA (NVIDIA)",
        Compute::Metal => "Metal (Apple Silicon)",
        Compute::CoreMl => "Core ML (Apple Neural Engine)",
        Compute::FastFlowLmNpu => "FastFlowLM NPU (Ryzen AI 400 experimental)",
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

fn runtime_component_id(package: &runtime_tools::Package) -> String {
    if package.tool == Tool::Media {
        "media-ffmpeg".into()
    } else {
        format!("assistant-{}", package.backend.as_str())
    }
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

fn custom_button(
    resource: CustomResource,
    selected: Option<&Path>,
    cx: &mut Context<Reader>,
) -> AnyElement {
    let locale = language(cx);
    let (id, label) = match resource {
        CustomResource::AssistantEngine => (
            "assistant-custom-engine",
            locale.pick(
                "Choose an assistant executable",
                "Choisir un exécutable d’assistant",
            ),
        ),
        CustomResource::AssistantModel => (
            "assistant-custom-model",
            locale.pick(
                "Choose a local model file",
                "Choisir un fichier de modèle local",
            ),
        ),
        CustomResource::Media => (
            "import-decoder",
            locale.pick(
                "Choose an FFmpeg executable",
                "Choisir un exécutable FFmpeg",
            ),
        ),
    };
    let label = selected.map_or_else(
        || label.to_owned(),
        |path| format!("{label} · {}", filename(path)),
    );
    button(
        id,
        label,
        move |reader, cx| reader.pick_local_resource(resource, cx),
        cx,
    )
    .into_any_element()
}

impl Reader {
    pub(super) fn sample_setup_footer(&self, cx: &mut Context<Self>) -> AnyElement {
        if let Some(progress) = self.render_setup_progress(cx) {
            return progress;
        }
        let l = language(cx);
        let mut footer = div()
            .flex()
            .flex_wrap()
            .gap_2()
            .items_center()
            .child(button(
                "sample-record",
                l.pick("Record my meeting", "Enregistrer ma réunion").into(),
                Reader::quick_record,
                cx,
            ));
        if self.recording.model_guide.scan_ready()
            && !self.local_setup.scanning()
            && (!self.local_setup.ready(AssistantTask::Summary)
                || !self
                    .recording
                    .speech_configuration(l)
                    .is_ok_and(|s| s.is_some()))
        {
            footer = footer.child(button(
                "sample-setup",
                l.pick("Set up local features", "Configurer les fonctions locales")
                    .into(),
                Reader::review_device_setup,
                cx,
            ));
        }
        footer.into_any_element()
    }

    pub(super) fn render_setup_progress(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if !self.local_setup.installing()
            && !self.recording.model_guide.downloading()
            && !self.local_setup.onboarding_pending
        {
            return None;
        }
        let locale = language(cx);
        let mut ready =
            vec![locale.pick("notes and sample playback", "notes et écoute de l’exemple")];
        if self
            .recording
            .speech_configuration(locale)
            .is_ok_and(|s| s.is_some())
        {
            ready.push(locale.pick("transcription", "transcription"));
        }
        if self.assistant.enabled && self.local_setup.ready(AssistantTask::Summary) {
            ready.push(locale.pick("local summaries", "résumés locaux"));
        }
        if self.local_setup.semantic_configuration().is_some() {
            ready.push(locale.pick("semantic search", "recherche sémantique"));
        }
        let readiness = format!(
            "{} · {}",
            locale.pick("Ready now", "Disponible"),
            ready.join(", ")
        );
        Some(div().flex().flex_col().gap_2().p_3().rounded_md()
            .bg(crate::appearance::colors(cx).surface)
            .child(locale.pick("Setting up local features", "Configuration des fonctions locales"))
            .child(div().text_sm().text_color(crate::appearance::colors(cx).muted).child(readiness))
            .when(self.local_setup.installing(), |panel| panel.child(self.local_setup.render_transfer(cx)))
            .when(self.recording.model_guide.downloading(), |panel| panel.child(self.recording.model_guide.render_download(cx)))
            .when(self.local_setup.onboarding_active && !self.local_setup.installing(), |panel| panel
                .child(locale.pick("Waiting for the device to finish its current task…", "Attente de la fin de la tâche en cours…"))
                .child(button("cancel-waiting-setup", locale.pick("Cancel setup", "Annuler la configuration").into(), Reader::cancel_local_setup, cx)))
            .when(self.local_setup.onboarding_pending && !self.local_setup.onboarding_active && !self.recording.model_guide.downloading(), |panel| panel
                .child(locale.pick("Review the remaining downloads to resume setup.", "Vérifiez les téléchargements restants pour reprendre la configuration."))
                .child(button("resume-local-setup", locale.pick("Resume setup", "Reprendre la configuration").into(), Reader::review_device_setup, cx)))
            .into_any_element())
    }

    pub(super) fn download_library_model(&mut self, model: CatalogModel, cx: &mut Context<Self>) {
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
        cx: &mut Context<Self>,
    ) {
        let setup = &mut self.local_setup;
        setup.onboarding_active = true;
        setup.onboarding_pending = true;
        setup.onboarding_failed = false;
        setup.onboarding_resources = resources.into();
        self.save_preferences();
        self.install_next_onboarding_resource(cx);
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

    fn select_semantic_model(&mut self, model: Option<EmbeddingModel>, cx: &mut Context<Self>) {
        self.stop_related_search(cx);
        self.local_setup.semantic.model = model;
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

    fn pick_local_resource(&mut self, resource: CustomResource, cx: &mut Context<Self>) {
        let locale = language(cx);
        let prompt = match resource {
            CustomResource::AssistantEngine => locale.pick(
                "Choose a local llama-server or llama-cli executable",
                "Choisir un exécutable local llama-server ou llama-cli",
            ),
            CustomResource::AssistantModel => {
                locale.pick("Choose a local GGUF model", "Choisir un modèle GGUF local")
            }
            CustomResource::Media => locale.pick(
                "Choose a local FFmpeg executable",
                "Choisir un exécutable FFmpeg local",
            ),
        };
        let picked = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some(prompt.into()),
        });
        cx.spawn(async move |reader, cx| {
            let result = picked.await;
            _ = reader.update(cx, |reader, cx| {
                if reader.local_setup.installing()
                    || reader.assistant.generating()
                    || reader.chat_working()
                {
                    return;
                }
                match result {
                    Ok(Ok(Some(paths))) => {
                        if let Some(path) = paths.into_iter().next().filter(|path| valid(path)) {
                            match resource {
                                CustomResource::AssistantEngine => {
                                    reader.local_setup.custom.executable = Some(path)
                                }
                                CustomResource::AssistantModel => {
                                    reader.local_setup.custom.model = Some(path)
                                }
                                CustomResource::Media => {
                                    reader.local_setup.custom_media = Some(path)
                                }
                            }
                            reader.status.clear();
                            reader.save_preferences();
                        }
                    }
                    Ok(Ok(None)) => {}
                    _ => {
                        reader.status = locale
                            .pick(
                                "The system file picker could not be opened.",
                                "Impossible d’ouvrir le sélecteur de fichiers.",
                            )
                            .into()
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn install_local(&mut self, resource: Resource, cx: &mut Context<Self>) {
        if self.loading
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
        let transfer = Arc::new(Transfer {
            resource,
            cancelled: AtomicBool::new(false),
            received: AtomicU64::new(0),
        });
        self.local_setup.transfer = Some(Arc::clone(&transfer));
        self.status.clear();
        cx.notify();
        cx.spawn(async move |reader, cx| {
            let result = cx
                .background_spawn(async move { resource.install(&transfer) })
                .await;
            _ = reader.update(cx, |reader, cx| {
                reader.local_setup.transfer = None;
                let whisper_runtime = matches!(resource, Resource::WhisperRuntime(_));
                let succeeded = result.is_ok();
                if !succeeded && reader.local_setup.onboarding_active {
                    reader.local_setup.onboarding_failed = true;
                }
                reader.status = match result {
                    Ok(_) => match resource {
                        Resource::Package(package) if package.tool == Tool::Media => locale
                            .pick("Media decoder ready.", "Décodeur multimédia prêt.")
                            .into(),
                        Resource::Package(_) => locale
                            .pick("Assistant engine ready.", "Moteur de l’assistant prêt.")
                            .into(),
                        resource => {
                            let model = resource.label(locale);
                            locale.pick(format!("{model} ready."), format!("{model} est prêt."))
                        }
                    },
                    Err(error) if error.kind() == io::ErrorKind::Interrupted => locale
                        .pick("Download cancelled.", "Téléchargement annulé.")
                        .into(),
                    Err(error) => connection_guidance(&error, locale)
                        .map(str::to_owned)
                        .unwrap_or_else(|| {
                            locale.pick(
                                format!("Could not complete the download. {error}"),
                                format!("Impossible de terminer le téléchargement. {error}"),
                            )
                        }),
                };
                if whisper_runtime {
                    reader.recording.engines.refresh(cx);
                    let models = std::mem::take(&mut reader.local_setup.onboarding_speech_models);
                    if !models.is_empty() {
                        reader.start_onboarding_model_downloads(models, cx);
                    }
                    reader.scan_models(cx);
                }
                reader.refresh_model_library(cx);
                if reader.local_setup.onboarding_active && succeeded {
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
        self.local_setup.onboarding_active = false;
        self.local_setup.onboarding_resources.clear();
        self.local_setup.onboarding_pending = false;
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
            self.status = self
                .appearance
                .language
                .resolve()
                .pick(
                    "Local setup is ready.",
                    "La configuration locale est prête.",
                )
                .into();
            self.save_preferences();
        }
    }

    pub(super) fn cancel_pending_setup(&mut self) {
        self.local_setup.onboarding_pending = false;
        self.save_preferences();
    }

    pub(super) fn mark_pending_setup_failed(&mut self) {
        self.local_setup.onboarding_failed = true;
    }
}

pub(super) fn connection_guidance(error: &io::Error, locale: Language) -> Option<&'static str> {
    match error.kind() {
        io::ErrorKind::HostUnreachable | io::ErrorKind::ConnectionRefused | io::ErrorKind::NetworkUnreachable => Some(locale.pick(
            "Couldn’t reach the download server. Check your internet connection and try again.",
            "Serveur de téléchargement inaccessible. Vérifiez votre connexion internet et réessayez.",
        )),
        io::ErrorKind::TimedOut => Some(locale.pick(
            "The download timed out. Check your connection and try again.",
            "Le téléchargement a expiré. Vérifiez votre connexion et réessayez.",
        )),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn automatic_skips_accelerators_without_a_host_assistant_package() {
        let mut setup = LocalSetup::from_preferences(&Preferences::default());
        setup.inventory.acceleration = vec![(Compute::FastFlowLmNpu, 8 * GIB)];
        let fallback = setup.recommended_engine().unwrap().backend;
        assert!(matches!(fallback, Compute::Cpu | Compute::Metal));
        if let Some(gpu) =
            runtime_tools::available(Tool::Assistant).find(|p| p.backend != Compute::Cpu)
        {
            setup.inventory.acceleration.push((gpu.backend, 4 * GIB));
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
            AssistantModel::GemmaE4B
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
            let route =
                setup.assistant_route(primary, (Some(model), &model_path), AssistantTask::Question);
            assert_eq!(route.primary, cpu);
            assert_eq!(assistant_runtime(cpu.0, cpu.1).gpu_layers, Some(0));

            setup.inventory.acceleration = vec![(backend, 12 * GIB)];
            let route = setup.assistant_route(
                primary,
                (Some(AssistantModel::Qwen4B), &model_path),
                AssistantTask::Question,
            );
            assert_eq!(route.primary, primary);
            assert_eq!(route.fallback, Some(cpu));
        }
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
    fn writing_model_can_follow_questions_or_resolve_separately() {
        let models = tempfile::tempdir().unwrap();
        let compact = models.path().join("compact.gguf");
        let detailed = models.path().join("detailed.gguf");
        let custom = models.path().join("custom.gguf");
        for path in [&compact, &detailed, &custom] {
            std::fs::write(path, b"fixture").unwrap();
        }
        let legacy: Preferences = serde_json::from_str("{}").unwrap();
        let mut setup = LocalSetup::from_preferences(&legacy);
        assert_eq!(setup.summary_model, SummaryModel::FollowQuestions);
        setup.model = Some(AssistantModel::Gemma12B);
        setup.inventory.available_ram = 24 * GIB;
        setup.inventory.models = vec![
            (AssistantModel::Qwen4B, compact.clone()),
            (AssistantModel::Gemma12B, detailed.clone()),
        ];
        assert_eq!(setup.model(AssistantTask::Summary).unwrap().1, detailed);

        setup.summary_model = SummaryModel::Automatic;
        assert_eq!(setup.model(AssistantTask::Summary).unwrap().1, compact);
        assert_eq!(setup.model(AssistantTask::Question).unwrap().1, detailed);

        setup.summary_model = SummaryModel::Model(AssistantModel::Qwen4B);
        setup.custom.model = Some(custom.clone());
        setup.priority = Priority::Detail;
        assert_eq!(setup.model(AssistantTask::Question).unwrap().1, custom);
        assert_eq!(setup.model(AssistantTask::Summary).unwrap().1, compact);

        let mut saved = Preferences::default();
        setup.save_to(&mut saved);
        let encoded = serde_json::to_string(&saved).unwrap();
        let reloaded = LocalSetup::from_preferences(&serde_json::from_str(&encoded).unwrap());
        assert_eq!(
            reloaded.summary_model,
            SummaryModel::Model(AssistantModel::Qwen4B)
        );
        assert_eq!(reloaded.priority, Priority::Detail);
    }

    #[test]
    fn unavailable_writing_pin_does_not_change_question_order() {
        let mut setup = LocalSetup::from_preferences(&Preferences::default());
        setup.summary_model = SummaryModel::Model(AssistantModel::Gemma12B);
        assert_eq!(
            setup.model_order(AssistantTask::Summary),
            [AssistantModel::Gemma12B]
        );
        assert!(setup.model(AssistantTask::Summary).is_none());
        assert_eq!(
            setup.model_order(AssistantTask::Question),
            [AssistantModel::Qwen4B]
        );
    }
}
