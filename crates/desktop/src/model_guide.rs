pub(crate) mod calibration;

pub(super) use calibration::{fastflowlm_configuration, whisper_configuration};

use super::{
    Reader, button,
    preferences::Preferences,
    speech_engines::{Engine, graphics_memory},
};
use crate::appearance::{Language, colors, language};
use gpui::{Context, Role, div, prelude::*};
use sonafolio_speech::{
    Configuration, SpeechAccelerator, accelerator_download_bytes,
    catalog::{
        Family, HardwareBudget, LanguagePreference, ModelCandidate, ModelChoice, ModelPreferences,
        Priority, catalog_models, choose_model, installed_models, model_family,
        recommendation_rank,
    },
    download_model_with_accelerator,
    managed_runtime::Compute,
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

struct Scan {
    hardware: HardwareBudget,
    // Downloads are a durable choice. A running call still needs headroom.
    setup_hardware: HardwareBudget,
    below_speech_floor: bool,
    cpu_label: String,
    models: Vec<ModelCandidate>,
    installed_families: Vec<Family>,
    downloads: Vec<ModelCandidate>,
    benchmarks: calibration::Benchmarks,
}

struct Download {
    family: Family,
    bytes: u64,
    received: AtomicU64,
    cancelled: AtomicBool,
}

type DownloadSelection = (ModelChoice, bool);

#[derive(Default)]
pub(super) struct ModelGuide {
    pub choice: ModelChoice,
    pub(super) final_choice: ModelChoice,
    language: LanguagePreference,
    priority: Priority,
    directory: Option<PathBuf>,
    scan: Option<Scan>,
    scan_id: u64,
    cohere_plan: Option<sonafolio_speech::cohere_install::InstallPlan>,
    cohere_plan_pending: bool,
    manual: bool,
    download: Option<Arc<Download>>,
    failed_download: Option<(ModelCandidate, Option<DownloadSelection>, String)>,
    calibration: calibration::CalibrationUi,
    onboarding_downloads: VecDeque<ModelCandidate>,
}

impl Scan {
    fn directory(
        directory: Option<&Path>,
        compute: Compute,
        compute_preference: Compute,
        calibration_inputs: calibration::Inputs,
        language: LanguagePreference,
    ) -> Self {
        let mut system = sysinfo::System::new_all()
            .unwrap_or_else(|error| panic!("Could not inspect local hardware: {error}"));
        system.refresh_memory();
        let available_ram = system.available_memory();
        let below_speech_floor = below_speech_floor(system.total_memory());
        let mut models = directory.map_or_else(Vec::new, installed_models);
        let installed_families = models.iter().map(|model| model.family).collect();
        let mut downloads = directory
            .filter(|path| path.is_absolute())
            .map_or_else(Vec::new, catalog_models);
        let openvino_only = matches!(
            compute_preference,
            Compute::OpenVinoNpu | Compute::OpenVinoGpu
        );
        if openvino_only {
            models.retain(|model| {
                model.family.openvino_name().is_some()
                    && sonafolio_speech::openvino::model_is_installed(&model.path)
            });
        }
        if openvino_only {
            downloads.retain(|model| model.family.openvino_name().is_some());
        }
        if openvino_only {
            downloads.retain(|model| !sonafolio_speech::openvino::model_is_installed(&model.path));
        } else if compute_preference == Compute::CoreMl {
            downloads.retain(|model| {
                accelerator_download_bytes(model, SpeechAccelerator::CoreMl)
                    > model.download_bytes().unwrap_or_default()
                    && !sonafolio_speech::has_coreml_encoder(&model.path)
            });
        }
        let budget_backend = if compute_preference == Compute::Automatic {
            Compute::Automatic
        } else {
            compute
        };
        let hardware = HardwareBudget {
            available_ram,
            gpu_budget: graphics_memory(available_ram, budget_backend),
            cpu_threads: std::thread::available_parallelism().map_or(1, usize::from),
        };
        let setup_hardware = HardwareBudget {
            available_ram: system.total_memory(),
            gpu_budget: graphics_memory(system.total_memory(), budget_backend),
            ..hardware
        };
        let device = calibration::device_identity(
            &mut system,
            hardware.cpu_threads,
            &calibration_inputs.drivers,
        );
        let cpu_label = system
            .cpus()
            .first()
            .map(|cpu| cpu.brand().trim())
            .filter(|brand| !brand.is_empty())
            .unwrap_or(std::env::consts::ARCH)
            .to_owned();
        let benchmarks = calibration::Benchmarks::discover(
            &models,
            calibration_inputs,
            device,
            hardware,
            language,
        );
        Self {
            hardware,
            setup_hardware,
            below_speech_floor,
            cpu_label,
            models,
            installed_families,
            downloads,
            benchmarks,
        }
    }
}

fn below_speech_floor(total_ram: u64) -> bool {
    total_ram > 0
        && choose_model(
            &catalog_models(Path::new("")),
            None,
            ModelPreferences {
                language: LanguagePreference::Detect,
                priority: Priority::Speed,
            },
            HardwareBudget {
                available_ram: total_ram,
                gpu_budget: None,
                cpu_threads: 1,
            },
        )
        .is_none()
}

// Use total RAM so launching a meeting while other apps are open does not
// change which engine Automatic chooses.
fn cohere_target(
    choice: ModelChoice,
    language: LanguagePreference,
    live: bool,
    qualified: bool,
) -> bool {
    let supported = language
        .code()
        .map_or(!live, sonafolio_speech::cohere::supports_language);
    supported
        && match choice {
            ModelChoice::Automatic => qualified,
            ModelChoice::Cohere => true,
            _ => false,
        }
}

fn cohere_memory_eligible(total_ram: u64, live: bool) -> bool {
    let model_bytes = sonafolio_speech::cohere_install::maximum_download_bytes(live, false);
    let working_memory = model_bytes.saturating_add(model_bytes / 2);
    let system_reserve = 4 * 1024 * 1024 * 1024;
    total_ram >= working_memory.saturating_add(system_reserve)
}

impl ModelGuide {
    pub(super) fn invalidate_cohere_plan(&mut self) {
        sonafolio_speech::cohere_install::InstallPlan::invalidate_cache();
        self.cohere_plan = None;
    }

    pub(super) fn record_cohere_install(&mut self, nano: bool) {
        if let Some(plan) = &mut self.cohere_plan {
            plan.record_install(nano);
        }
    }

    pub(super) fn cohere_download_bytes(&self, live: bool, include_engine: bool) -> u64 {
        self.cohere_plan.as_ref().map_or_else(
            || sonafolio_speech::cohere_install::maximum_download_bytes(live, include_engine),
            |plan| {
                plan.model_bytes(live).saturating_add(if include_engine {
                    plan.engine_bytes()
                } else {
                    0
                })
            },
        )
    }

    pub(super) fn wants_cohere(&self, live: bool, language: LanguagePreference) -> bool {
        sonafolio_speech::cohere_install::available()
            && cohere_target(
                self.stage_choice(live),
                language,
                live,
                self.scan.as_ref().is_some_and(|scan| {
                    cohere_memory_eligible(scan.setup_hardware.available_ram, live)
                }),
            )
    }

    pub(super) fn cohere_installed(&self, live: bool) -> Option<(PathBuf, PathBuf)> {
        if !self.wants_cohere(live, self.language) {
            return None;
        }
        if self
            .cohere_plan
            .as_ref()
            .is_some_and(|plan| plan.bytes(live) > 0)
        {
            return None;
        }
        sonafolio_speech::cohere_install::paths(&default_models()?, live).ok()
    }

    pub(super) fn stage_choice(&self, live: bool) -> ModelChoice {
        if live || self.choice == ModelChoice::AudioOnly {
            self.choice
        } else {
            self.final_choice
        }
    }

    pub fn from_preferences(preferences: &Preferences, model: Option<&Path>) -> Self {
        let choice = preferences.speech_choice.unwrap_or_else(|| {
            model.map_or(ModelChoice::Automatic, |path| {
                model_family(path).map_or(ModelChoice::Custom, ModelChoice::Family)
            })
        });
        let language = preferences.speech_language;
        let choice = match choice {
            ModelChoice::Family(family) if !family.supports(language) => ModelChoice::Automatic,
            other => other,
        };
        let final_choice = match preferences.final_speech_choice.unwrap_or(choice) {
            ModelChoice::Family(family) if !family.supports(language) => ModelChoice::Automatic,
            ModelChoice::AudioOnly => ModelChoice::Automatic,
            other => other,
        };
        Self {
            choice,
            final_choice,
            language,
            priority: preferences.speech_priority,
            directory: preferences.speech_models_dir.clone(),
            ..Self::default()
        }
    }

    pub fn save_to(&self, preferences: &mut Preferences) {
        preferences.speech_choice = Some(self.choice);
        preferences.final_speech_choice = Some(self.final_choice);
        preferences.speech_language = self.language;
        preferences.speech_priority = self.priority;
        preferences.speech_models_dir = self.directory.clone();
    }

    pub fn language_code(&self) -> Option<String> {
        self.language.code().map(str::to_owned)
    }

    pub(super) fn offers_speech(&self, family: Family) -> bool {
        self.scan.as_ref().is_none_or(|scan| {
            scan.installed_families.contains(&family)
                || scan.downloads.iter().any(|model| model.family == family)
        })
    }

    fn cohere_backup_download(&self) -> Option<&ModelCandidate> {
        let scan = self.scan.as_ref()?;
        if scan
            .models
            .iter()
            .any(|m| m.family == Family::Turbo && m.path.is_file())
        {
            return None;
        }
        choose_model(
            &scan.downloads,
            Some(Family::Turbo),
            self.model_preferences(),
            scan.setup_hardware,
        )
    }

    fn queue_cohere_backup(&mut self) {
        if self
            .download
            .as_ref()
            .is_some_and(|job| job.family == Family::Turbo)
            || self
                .onboarding_downloads
                .iter()
                .any(|m| m.family == Family::Turbo)
        {
            return;
        }
        if let Some(model) = self.cohere_backup_download().cloned() {
            self.onboarding_downloads.push_back(model);
        }
    }

    pub fn turbo_fallback(&self) -> Option<PathBuf> {
        self.selected_by_estimate(Some(Family::Turbo))
            .filter(|model| model.path.is_file())
            .map(|model| model.path.clone())
    }

    pub(super) fn set_initial_preferences(
        &mut self,
        language: LanguagePreference,
        priority: Priority,
    ) {
        self.language = language;
        self.priority = priority;
        for choice in [&mut self.choice, &mut self.final_choice] {
            if let ModelChoice::Family(family) = *choice
                && !family.supports(language)
            {
                *choice = ModelChoice::Automatic;
            }
        }
    }

    fn selected_by_estimate(&self, family: Option<Family>) -> Option<&ModelCandidate> {
        let scan = self.scan.as_ref()?;
        choose_model(
            &scan.models,
            family,
            self.model_preferences(),
            scan.hardware,
        )
    }

    fn measured(&self, family: Option<Family>, live: bool) -> Option<&calibration::Target> {
        let scan = self.scan.as_ref()?;
        scan.benchmarks
            .best(family, self.model_preferences(), scan.hardware, live)
    }

    fn selected(&self, family: Option<Family>, live: bool) -> Option<&ModelCandidate> {
        if family.is_none() && self.stage_choice(live) == ModelChoice::Automatic {
            let scan = self.scan.as_ref()?;
            if let Some(target) = self
                .measured_choice(live)
                .filter(|target| target.is_current(self.language, &scan.benchmarks.device))
            {
                return Some(&target.model);
            }
            return self.automatic_estimate(live, false);
        }
        self.measured(family, live)
            .map(|target| &target.model)
            .or_else(|| self.selected_by_estimate(family))
    }

    fn measured_choice(&self, live: bool) -> Option<&calibration::Target> {
        let family = match self.stage_choice(live) {
            ModelChoice::Automatic | ModelChoice::Cohere => None,
            ModelChoice::Family(family) => Some(family),
            ModelChoice::Custom | ModelChoice::AudioOnly => return None,
        };
        self.measured(family, live)
    }

    pub fn calibrated_configuration(&self, live: bool) -> Option<(Configuration, Option<Engine>)> {
        let target = self.measured_choice(live)?;
        let device = &self.scan.as_ref()?.benchmarks.device;
        target
            .is_current(self.language, device)
            .then(|| (target.configuration.clone(), target.engine.clone()))
    }

    /// Returns a qualified final target ranked for detail independently of the live preset.
    pub fn refinement_configuration(&self) -> Option<(Configuration, Option<Engine>)> {
        let scan = self.scan.as_ref()?;
        let live = self.measured_choice(true)?;
        let preferences = ModelPreferences {
            priority: Priority::Detail,
            ..self.model_preferences()
        };
        let final_target = scan
            .benchmarks
            .best(None, preferences, scan.hardware, false)?;
        let rank = |family| recommendation_rank(family, preferences, false, scan.hardware);
        (live.is_current(self.language, &scan.benchmarks.device)
            && final_target.is_current(self.language, &scan.benchmarks.device)
            && rank(final_target.model.family) < rank(live.model.family)
            && distinct_configuration(&live.configuration, &final_target.configuration))
        .then(|| {
            (
                final_target.configuration.clone(),
                final_target.engine.clone(),
            )
        })
    }

    fn automatic_candidate(&self, live: bool, include_downloads: bool) -> Option<ModelCandidate> {
        let scan = self.scan.as_ref()?;
        if let Some(target) = self
            .measured_choice(live)
            .filter(|target| target.is_current(self.language, &scan.benchmarks.device))
        {
            return Some(target.model.clone());
        }
        self.automatic_estimate(live, include_downloads).cloned()
    }

    fn automatic_estimate(&self, live: bool, include_downloads: bool) -> Option<&ModelCandidate> {
        let scan = self.scan.as_ref()?;
        let downloads = if include_downloads {
            scan.downloads.as_slice()
        } else {
            &[]
        };
        let candidates = scan.models.iter().chain(downloads).filter(|model| {
            scan.benchmarks
                .may_try_automatic_model(model, self.language, live)
        });
        let hardware = if include_downloads {
            scan.setup_hardware
        } else {
            scan.hardware
        };
        estimated_candidate(candidates, self.model_preferences(), hardware, live)
    }

    pub(super) fn allows_engine(&self, model: &Path, engine: &Engine, live: bool) -> bool {
        self.stage_choice(live) != ModelChoice::Automatic
            || self.scan.as_ref().is_none_or(|scan| {
                !scan
                    .benchmarks
                    .rejected_automatic_engine(model, engine, self.language, live)
            })
    }

    pub fn calibrated_backend(&self, live: bool) -> Option<&str> {
        self.measured_choice(live)?.measured_backend()
    }

    fn suggested_download(&self, family: Option<Family>, live: bool) -> Option<&ModelCandidate> {
        let scan = self.scan.as_ref()?;
        let model = if family.is_none() {
            self.automatic_estimate(live, true)?
        } else {
            choose_model(
                &scan.downloads,
                family,
                self.model_preferences(),
                scan.hardware,
            )?
        };
        (!scan
            .models
            .iter()
            .any(|existing| existing.path == model.path))
        .then_some(model)
    }

    pub(super) fn scan_ready(&self) -> bool {
        self.scan.is_some()
    }

    pub(super) fn setup_plan_ready(&self) -> bool {
        self.scan_ready() && !self.cohere_plan_pending
    }

    pub(super) fn has_managed_whisper(&self, directory: &Path) -> bool {
        self.scan.as_ref().is_some_and(|scan| {
            scan.models
                .iter()
                .any(|model| model.download_bytes().is_some() && model.path.starts_with(directory))
        })
    }

    fn begin_scan(&mut self, keep_current: bool) -> u64 {
        self.scan_id = self.scan_id.wrapping_add(1);
        if !keep_current {
            self.scan = None;
        }
        self.scan_id
    }

    pub(super) fn onboarding_device_label(
        &self,
        locale: Language,
        gpus: &[String],
    ) -> Option<String> {
        let scan = self.scan.as_ref()?;
        let mut parts = vec![scan.cpu_label.clone()];
        parts.extend_from_slice(gpus);
        let total = scan.setup_hardware.available_ram;
        if total > 0 {
            let gib = (total as f64 / 1_073_741_824.).round() as u64;
            parts.push(locale.message("device-memory", &[("amount", gib.to_string())]));
        }
        Some(parts.join(", "))
    }

    pub(super) fn render_hardware_warning(
        &self,
        id: &'static str,
        check_live: bool,
        cx: &Context<Reader>,
    ) -> Option<impl IntoElement> {
        let warning = self.scan.as_ref().and_then(|scan| {
            if self.stage_choice(check_live) == ModelChoice::AudioOnly {
                return None;
            }
            if scan.below_speech_floor {
                Some("local-hardware-memory-warning")
            } else {
                scan.benchmarks
                    .hardware_shortfall(self.stage_choice(check_live), self.language, check_live)
                    .map(|shortfall| match shortfall {
                        calibration::HardwareShortfall::Memory => "local-tested-memory-warning",
                        calibration::HardwareShortfall::Live => "local-live-performance-warning",
                    })
            }
        });
        warning.map(|message| {
            div()
                .id(id)
                .role(Role::Status)
                .aria_label(language(cx).text(message))
                .text_sm()
                .text_color(colors(cx).warning)
                .child(language(cx).text(message))
        })
    }

    /// Compute the setup estimate without committing draft choices to live preferences.
    pub(super) fn onboarding_plan(
        &mut self,
        language: LanguagePreference,
        priority: Priority,
        refine: bool,
        accelerator: Option<SpeechAccelerator>,
    ) -> ([Option<ModelCandidate>; 2], Vec<ModelCandidate>) {
        let prior = (self.language, self.priority, self.choice, self.final_choice);
        self.set_initial_preferences(language, priority);
        let mut stages = self.onboarding_stages(accelerator);
        if !refine {
            stages[1] = None;
        }
        let downloads = self.onboarding_download_models(&stages, accelerator);
        (self.language, self.priority, self.choice, self.final_choice) = prior;
        (stages, downloads)
    }

    pub(super) fn onboarding_stages(
        &self,
        accelerator: Option<SpeechAccelerator>,
    ) -> [Option<ModelCandidate>; 2] {
        [true, false].map(|live| match self.stage_choice(live) {
            ModelChoice::Automatic | ModelChoice::Cohere
                if accelerator == Some(SpeechAccelerator::OpenVino) =>
            {
                let scan = self.scan.as_ref()?;
                choose_model(
                    scan.models
                        .iter()
                        .chain(&scan.downloads)
                        .filter(|model| model.family.openvino_name().is_some()),
                    None,
                    self.model_preferences(),
                    scan.setup_hardware,
                )
                .cloned()
                .or_else(|| self.automatic_candidate(live, true))
            }
            choice
                if matches!(choice, ModelChoice::Automatic | ModelChoice::Cohere)
                    && self.wants_cohere(live, self.language) =>
            {
                self.scan
                    .as_ref()
                    .and_then(|scan| {
                        choose_model(
                            &scan.models,
                            Some(Family::Turbo),
                            self.model_preferences(),
                            scan.setup_hardware,
                        )
                    })
                    .or_else(|| self.cohere_backup_download())
                    .cloned()
                    .or_else(|| self.automatic_candidate(live, true))
            }
            ModelChoice::Automatic | ModelChoice::Cohere => self.automatic_candidate(live, true),
            ModelChoice::Family(family)
                if accelerator == Some(SpeechAccelerator::OpenVino)
                    && family.openvino_name().is_none() =>
            {
                None
            }
            ModelChoice::Family(family) => self
                .selected(Some(family), live)
                .or_else(|| self.library_offer(family))
                .cloned(),
            ModelChoice::Custom | ModelChoice::AudioOnly => None,
        })
    }

    pub(super) fn onboarding_download_models(
        &self,
        stages: &[Option<ModelCandidate>; 2],
        accelerator: Option<SpeechAccelerator>,
    ) -> Vec<ModelCandidate> {
        if stages.iter().all(Option::is_none) {
            return Vec::new();
        }
        let Some(scan) = &self.scan else {
            return Vec::new();
        };
        let candidates = if accelerator.is_some() {
            stages.iter().flatten().cloned().collect()
        } else {
            missing_stage_downloads(&scan.models, [stages[0].as_ref(), stages[1].as_ref()])
        };
        planned_speech_downloads(candidates, accelerator)
    }

    fn model_preferences(&self) -> ModelPreferences {
        ModelPreferences {
            language: self.language,
            priority: self.priority,
        }
    }

    pub(super) fn library_offer(&self, family: Family) -> Option<&ModelCandidate> {
        let scan = self.scan.as_ref()?;
        let mut preference = self.model_preferences();
        if !family.supports(preference.language) {
            preference.language = LanguagePreference::Detect;
        }
        choose_model(
            &scan.downloads,
            Some(family),
            preference,
            scan.setup_hardware,
        )
    }

    pub(super) fn library_rank(
        &self,
        family: Family,
        priority: Option<Priority>,
    ) -> (bool, bool, usize) {
        let Some(scan) = &self.scan else {
            return (
                false,
                false,
                Family::ALL
                    .iter()
                    .position(|choice| *choice == family)
                    .unwrap_or_default(),
            );
        };
        let mut preference = self.model_preferences();
        let fits =
            self.library_offer(family).is_some() || self.selected(Some(family), false).is_some();
        let language_mismatch = !family.supports(preference.language);
        if let Some(priority) = priority {
            preference.priority = priority;
        }
        (
            priority.is_none() && language_mismatch,
            priority.is_none() && !fits,
            recommendation_rank(
                family,
                preference,
                scan.hardware.gpu_budget.is_some(),
                scan.hardware,
            ),
        )
    }

    pub(super) fn library_speed(&self, family: Family) -> Option<u64> {
        self.scan.as_ref()?.benchmarks.library_speed(family)
    }

    fn catalog_model(
        &self,
        locale: Language,
        live: bool,
    ) -> Result<Option<&ModelCandidate>, String> {
        let candidate = match self.stage_choice(live) {
            ModelChoice::Automatic | ModelChoice::Cohere => self.automatic_estimate(live, false),
            ModelChoice::Family(family) => self.selected_by_estimate(Some(family)),
            _ => return Ok(None),
        };
        let Some(model) = candidate else {
            return Err(self.model_status(locale, live).to_owned());
        };
        Ok(Some(model))
    }

    pub fn model_file(
        &self,
        custom: Option<&Path>,
        locale: Language,
        live: bool,
    ) -> Result<(PathBuf, Option<Family>), String> {
        let (model, family) = if self.stage_choice(live) == ModelChoice::Custom {
            (custom, None)
        } else {
            self.catalog_model(locale, live)?
                .map_or((None, None), |candidate| {
                    (Some(candidate.path.as_path()), Some(candidate.family))
                })
        };
        model
            .filter(|path| path.is_file())
            .map(|path| (path.to_owned(), family))
            .ok_or_else(|| {
                locale
                    .text("choose-an-available-model-before-transcribing")
                    .to_owned()
            })
    }

    fn model_status(&self, locale: Language, _live: bool) -> &'static str {
        match &self.scan {
            None => locale.text("checking-installed-models"),
            Some(scan) if scan.models.is_empty() => {
                locale.text("find-the-folder-containing-your-models")
            }
            Some(_) => locale.text("no-installed-model-fits-this-language-and"),
        }
    }

    pub fn downloading(&self) -> bool {
        self.download.is_some()
    }

    pub(super) fn clear_onboarding_downloads(&mut self) {
        self.onboarding_downloads.clear();
    }

    fn next_onboarding_model(&mut self, installing: bool, paused: bool) -> Option<ModelCandidate> {
        if paused || installing || self.downloading() {
            return None;
        }
        self.onboarding_downloads.pop_front()
    }

    pub(super) fn onboarding_downloads_pending(&self) -> bool {
        self.downloading() || !self.onboarding_downloads.is_empty()
    }

    pub(super) fn has_download_failure(&self) -> bool {
        self.failed_download.is_some()
    }

    pub(super) fn render_download_failure(
        &self,
        cx: &mut Context<Reader>,
    ) -> Option<gpui::AnyElement> {
        let (model, choice, error) = self.failed_download.as_ref()?;
        let (model, choice) = (model.clone(), *choice);
        let l = language(cx);
        Some(
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap_2()
                .child(
                    div()
                        .id("speech-model-download-failure")
                        .role(Role::Status)
                        .text_sm()
                        .child(format!("{}, {error}", model.family.label())),
                )
                .child(button(
                    "retry-speech-model-download",
                    l.text("retry").into(),
                    move |reader, cx| {
                        reader.download_speech_model(model.clone(), choice, false, cx)
                    },
                    cx,
                ))
                .into_any_element(),
        )
    }

    pub fn render_download(&self, cx: &mut Context<Reader>) -> impl IntoElement {
        let locale = language(cx);
        let download = self.download.as_ref().expect("download screen is active");
        let received = download.received.load(Ordering::Relaxed);
        let message = if download.cancelled.load(Ordering::Relaxed) {
            locale.text("cancelling-download").to_owned()
        } else if received >= download.bytes {
            format!(
                "{} {}…",
                locale.text("verifying-2"),
                download.family.label()
            )
        } else {
            format!(
                "{} {}, {} / {}",
                locale.text("downloading-2"),
                download.family.label(),
                size_label(received, locale),
                size_label(download.bytes, locale)
            )
        };
        div()
            .flex()
            .flex_col()
            .gap_3()
            .child(crate::controls::download_progress(
                "speech-download-status",
                download.family.label(),
                message,
                (received < download.bytes).then_some((received, download.bytes)),
                cx,
            ))
            .child(button(
                "speech-stop-download",
                locale.text("cancel-download").into(),
                Reader::cancel_model_download,
                cx,
            ))
    }

    pub(super) fn render_model_picker(
        &self,
        allow_audio_only: bool,
        live: bool,
        cx: &mut Context<Reader>,
    ) -> impl IntoElement {
        let locale = language(cx);
        let mut model_options = vec![(
            ModelChoice::Automatic,
            locale.text("automatic").into(),
            true,
        )];
        model_options.extend(
            Family::ALL
                .into_iter()
                .filter(|family| {
                    self.selected(Some(*family), live).is_some()
                        || self.stage_choice(live) == ModelChoice::Family(*family)
                        || self
                            .scan
                            .as_ref()
                            .is_some_and(|scan| scan.installed_families.contains(family))
                })
                .map(|family| {
                    let available = family.supports(self.language)
                        && self.selected(Some(family), live).is_some();
                    let name = family.label();
                    let label = if available {
                        name.to_owned()
                    } else {
                        format!("{name}, {}", self.unavailable_family_reason(family, locale))
                    };
                    (ModelChoice::Family(family), label.into(), available)
                }),
        );
        if sonafolio_speech::cohere_install::available()
            || self.stage_choice(live) == ModelChoice::Cohere
        {
            let name = if live {
                "Cohere Transcribe 2 Nano"
            } else {
                "Cohere Transcribe 2"
            };
            let size = self.cohere_download_bytes(live, true)
                + self
                    .cohere_backup_download()
                    .map_or(0, |model| speech_model_download_bytes(model, None));
            let label = if size == 0 {
                name.to_string()
            } else {
                format!(
                    "{name} ({} {})",
                    locale.text("download"),
                    size_label(size, locale)
                )
            };
            model_options.push((
                ModelChoice::Cohere,
                label.into(),
                sonafolio_speech::cohere_install::available()
                    && cohere_target(ModelChoice::Cohere, self.language, live, false),
            ));
        }
        if self.stage_choice(live) == ModelChoice::Custom {
            model_options.push((
                ModelChoice::Custom,
                locale.text("custom-local-model").into(),
                true,
            ));
        }
        if allow_audio_only || self.stage_choice(live) == ModelChoice::AudioOnly {
            model_options.push((
                ModelChoice::AudioOnly,
                locale.text("audio-only").into(),
                allow_audio_only,
            ));
        }
        crate::controls::select(
            if live {
                "speech-live-model"
            } else {
                "speech-final-model"
            },
            locale.text(if live {
                "live-model-choice"
            } else {
                "final-model-choice"
            }),
            Some(self.stage_choice(live)),
            model_options,
            None,
            move |reader, choice, cx| reader.set_model_choice(choice, live, cx),
            cx,
        )
    }

    fn unavailable_family_reason(&self, family: Family, locale: Language) -> &'static str {
        if !family.supports(self.language) {
            return locale.text("model-language-unavailable");
        }
        let Some(scan) = &self.scan else {
            return locale.text("checking-availability");
        };
        if scan.models.iter().any(|model| model.family == family) {
            locale.text("memory-needed")
        } else if scan.installed_families.contains(&family) {
            locale.text("model-runtime-unavailable")
        } else {
            locale.text("model-files-needed")
        }
    }

    pub fn render(
        &self,
        allow_audio_only: bool,
        live: bool,
        cx: &mut Context<Reader>,
    ) -> impl IntoElement {
        let locale = language(cx);
        let summary = match self.stage_choice(live) {
            ModelChoice::Cohere => if live {
                "Cohere Transcribe 2 Nano"
            } else {
                "Cohere Transcribe 2"
            }
            .to_owned(),
            ModelChoice::Automatic if self.cohere_installed(live).is_some() => {
                locale.text("automatic").to_owned()
            }
            ModelChoice::Automatic => self.selected(None, live).map_or_else(
                || {
                    self.suggested_download(None, live).map_or_else(
                        || self.model_status(locale, live).to_owned(),
                        |model| {
                            format!("{}, {}", locale.text("recommended-2"), model.family.label())
                        },
                    )
                },
                |model| {
                    format!(
                        "{}, {}",
                        if self.measured(None, live).is_some() {
                            locale.text("selected-using-a-local-test")
                        } else {
                            locale.text("selected-automatically")
                        },
                        model.family.label()
                    )
                },
            ),
            ModelChoice::Family(family) if self.selected(Some(family), live).is_some() => {
                family.label().to_owned()
            }
            ModelChoice::Family(family) => format!(
                "{}, {}",
                family.label(),
                if self.scan.is_none() {
                    locale.text("checking-availability")
                } else {
                    locale.text("unavailable")
                }
            ),
            ModelChoice::Custom => locale.text("custom-local-model").to_owned(),
            ModelChoice::AudioOnly => locale.text("audio-only").to_owned(),
        };
        let mut view = div()
            .flex()
            .flex_col()
            .gap_2()
            .child(
                div()
                    .id("speech-model-choice-status")
                    .role(Role::Status)
                    .aria_label(summary.clone())
                    .text_sm()
                    .child(summary),
            )
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap_2()
                    .when(self.manual, |row| {
                        row.child(self.render_model_picker(allow_audio_only, live, cx))
                    })
                    .child(
                        button(
                            "speech-manual",
                            if self.manual {
                                locale.text("hide-model-details")
                            } else {
                                locale.text("browse-models")
                            }
                            .into(),
                            |reader, cx| {
                                reader.recording.model_guide.manual =
                                    !reader.recording.model_guide.manual;
                                cx.notify();
                            },
                            cx,
                        )
                        .aria_expanded(self.manual),
                    ),
            );
        if self.stage_choice(live) == ModelChoice::AudioOnly && !self.manual {
            return view;
        }
        let languages = locale.text("transcription-language");
        view = view.child(crate::controls::field(
            languages,
            crate::controls::select(
                "speech-language",
                languages,
                Some(self.language),
                speech_language_options(locale),
                None,
                Reader::set_speech_language,
                cx,
            )
            .searchable(),
        ));
        if matches!(
            self.stage_choice(live),
            ModelChoice::Automatic | ModelChoice::Family(_)
        ) {
            let priority = locale.text("preference");
            view = view.child(crate::controls::field(
                priority,
                crate::controls::select(
                    "speech-priority",
                    priority,
                    Some(self.priority),
                    [Priority::Balanced, Priority::Speed, Priority::Detail]
                        .into_iter()
                        .map(|choice| (choice, priority_label(choice, locale).into(), true))
                        .collect(),
                    None,
                    |reader, choice, cx| {
                        reader.recording.model_guide.priority = choice;
                        reader.status.clear();
                        reader.save_preferences();
                        cx.notify();
                    },
                    cx,
                ),
            ));
        }
        let visible = self.manual;
        let candidate_family = match self.stage_choice(live) {
            ModelChoice::Automatic => Some(None),
            ModelChoice::Family(family) => Some(Some(family)),
            _ => None,
        };
        if !visible
            && let Some(family) = candidate_family
            && let Some(model) = self.suggested_download(family, live)
            && let Some(bytes) = model.download_bytes()
        {
            view = view.child(button(
                "speech-recommended-download",
                format!(
                    "{} {}, {}",
                    locale.text("download"),
                    model.family.label(),
                    size_label(bytes, locale)
                ),
                move |reader, cx| reader.start_model_download(family, live, cx),
                cx,
            ));
        }
        if !visible {
            return view;
        }
        for (index, family) in Family::ALL.into_iter().enumerate() {
            if !family.supports(self.language) || !self.offers_speech(family) {
                continue;
            }
            let available = self.selected(Some(family), live).is_some();
            let status = if self.scan.is_none() {
                locale.text("checking-availability")
            } else if available {
                locale.text("ready")
            } else if self
                .scan
                .as_ref()
                .is_some_and(|scan| scan.models.iter().any(|model| model.family == family))
            {
                locale.text("memory-needed")
            } else {
                locale.text("model-files-needed")
            };
            let heading = format!("{}, {status}", family.label());
            let description = family_description(family, locale);
            let mut item = div()
                .id(("speech-family-status", index))
                .role(Role::Group)
                .aria_label(format!("{heading}. {description}"))
                .p_2()
                .rounded_md()
                .bg(colors(cx).surface)
                .child(heading)
                .child(div().text_sm().child(description));
            if !available
                && let Some(bytes) = self
                    .suggested_download(Some(family), live)
                    .and_then(ModelCandidate::download_bytes)
            {
                item = item.child(button(
                    ("speech-download-family", index),
                    format!("{}, {}", locale.text("download"), size_label(bytes, locale)),
                    move |reader, cx| reader.start_model_download(Some(family), live, cx),
                    cx,
                ));
            }
            view = view.child(item);
        }
        view
    }
}

fn estimated_candidate<'a>(
    candidates: impl IntoIterator<Item = &'a ModelCandidate>,
    mut preference: ModelPreferences,
    hardware: HardwareBudget,
    live: bool,
) -> Option<&'a ModelCandidate> {
    // On the qualified desktop GPU class, the stock Turbo weights keep both
    // pilot languages within the live budget. Keep a smaller starting point
    // for constrained hardware until it has its own measurement.
    let multilingual_gpu = hardware
        .gpu_budget
        .is_some_and(|budget| budget >= 8 * 1024 * 1024 * 1024);
    preference.priority = match (preference.priority, live) {
        (Priority::Balanced, true) if !multilingual_gpu => Priority::Speed,
        (Priority::Detail, true) => Priority::Balanced,
        (priority, _) => priority,
    };
    choose_model(candidates, None, preference, hardware)
}

fn distinct_configuration(live: &Configuration, final_target: &Configuration) -> bool {
    live.executable != final_target.executable
        || live.model != final_target.model
        || live.language != final_target.language
        || live.runtime != final_target.runtime
}

pub(super) fn speech_model_download_bytes(
    model: &ModelCandidate,
    accelerator: Option<SpeechAccelerator>,
) -> u64 {
    let total = accelerator.map_or_else(
        || model.download_bytes().unwrap_or_default(),
        |accelerator| accelerator_download_bytes(model, accelerator),
    );
    let base = model.download_bytes().unwrap_or_default();
    let base_present = model
        .path
        .metadata()
        .is_ok_and(|metadata| metadata.is_file() && metadata.len() == model.file_bytes());
    let auxiliary_present = match accelerator {
        Some(SpeechAccelerator::CoreMl) => sonafolio_speech::has_coreml_encoder(&model.path),
        Some(SpeechAccelerator::OpenVino) => {
            sonafolio_speech::openvino::model_is_installed(&model.path)
        }
        None => true,
    };
    total
        .saturating_sub(if base_present { base } else { 0 })
        .saturating_sub(if auxiliary_present {
            total.saturating_sub(base)
        } else {
            0
        })
}

fn planned_speech_downloads(
    candidates: Vec<ModelCandidate>,
    accelerator: Option<SpeechAccelerator>,
) -> Vec<ModelCandidate> {
    let mut downloads = Vec::new();
    for candidate in candidates {
        if speech_model_download_bytes(&candidate, accelerator) > 0
            && !downloads
                .iter()
                .any(|model: &ModelCandidate| model.path == candidate.path)
        {
            downloads.push(candidate);
        }
    }
    downloads
}

fn missing_stage_downloads(
    installed: &[ModelCandidate],
    stages: [Option<&ModelCandidate>; 2],
) -> Vec<ModelCandidate> {
    let mut downloads = Vec::new();
    for candidate in stages.into_iter().flatten() {
        if candidate.download_bytes().is_some()
            && !installed.iter().any(|model| model.path == candidate.path)
            && !downloads
                .iter()
                .any(|model: &ModelCandidate| model.path == candidate.path)
        {
            downloads.push(candidate.clone());
        }
    }
    downloads
}

fn speech_language_label(choice: LanguagePreference, locale: Language) -> &'static str {
    match choice {
        LanguagePreference::Detect => locale.text("detect-language"),
        LanguagePreference::ENGLISH => locale.text("model-guide-english"),
        LanguagePreference::FRENCH => locale.text("french"),
        LanguagePreference::Fixed(language) => language.name,
    }
}

pub(super) fn speech_language_options(
    locale: Language,
) -> Vec<(LanguagePreference, gpui::SharedString, bool)> {
    let choices = crate::controls::meeting_languages();
    std::iter::once((
        LanguagePreference::Detect,
        speech_language_label(LanguagePreference::Detect, locale).into(),
        true,
    ))
    .chain(
        choices
            .into_iter()
            .map(|(language, label)| (LanguagePreference::Fixed(language), label, true)),
    )
    .collect()
}

pub(super) fn priority_label(choice: Priority, locale: Language) -> &'static str {
    match choice {
        Priority::Balanced => locale.text("balanced"),
        Priority::Speed => locale.text("faster"),
        Priority::Detail => locale.text("more-detail"),
    }
}

pub(super) fn family_description(family: Family, locale: Language) -> &'static str {
    match family {
        Family::Base => locale.text("lightweight-transcription-for-less-powerful-computers"),
        Family::Small => locale.text("quick-transcription-on-a-cpu"),
        Family::Turbo => locale.text("everyday-transcription-with-accelerated-hardware"),
    }
}

pub(super) fn size_label(bytes: u64, locale: Language) -> String {
    if bytes >= 1_000_000_000 {
        let value = format!("{:.1}", bytes as f64 / 1e9);
        let value = if locale == Language::FRENCH {
            value.replace('.', ",")
        } else {
            value
        };
        format!("{value} {}", locale.text("gb"))
    } else if bytes >= 1_000_000 {
        format!("{:.0} {}", bytes as f64 / 1e6, locale.text("mb"))
    } else if bytes >= 1_000 {
        format!("{:.0} {}", bytes as f64 / 1e3, locale.text("kb"))
    } else {
        format!("{bytes} {}", locale.text("b"))
    }
}

pub(super) fn qualify_publisher_model(
    executable: &Path,
    candidate: &Path,
    cancelled: &std::sync::atomic::AtomicBool,
) -> std::io::Result<()> {
    use sonafolio_speech::{Configuration, Runtime, Transcriber};
    use std::{io, time::Duration};

    let sample = calibration::bundled_pilot_sample(cancelled)?;
    let config = Configuration {
        executable: executable.to_owned(),
        model: candidate.to_owned(),
        language: Some("en".into()),
        prompt: None,
        runtime: Runtime::WhisperCpp { cpu_only: true },
        fallbacks: Vec::new(),
        timeout: Duration::from_secs(60),
    };
    let transcript = Transcriber::new(&config)
        .transcribe_wav_bytes(sample.full_wav_bytes().to_vec(), cancelled)?;
    if transcript.backend != "cpu"
        || !transcript
            .segments
            .iter()
            .any(|segment| segment.text.chars().any(char::is_alphanumeric))
    {
        return Err(io::Error::other(
            "The updated model did not transcribe the health sample.",
        ));
    }
    Ok(())
}

pub(super) fn default_models() -> Option<PathBuf> {
    if let Some(path) = std::env::var_os("SONAFOLIO_MODELS") {
        return Some(path.into());
    }
    if cfg!(windows) {
        return std::env::var_os("LOCALAPPDATA")
            .map(|path| PathBuf::from(path).join("SonafolioModels"));
    }
    super::preferences::preference_file()?
        .parent()
        .map(|path| path.join("Models"))
}

impl Reader {
    fn start_model_download(&mut self, family: Option<Family>, live: bool, cx: &mut Context<Self>) {
        if !self.recording.is_configuring() || self.local_setup.installing() {
            return;
        }
        let Some(model) = self
            .recording
            .model_guide
            .suggested_download(family, live)
            .cloned()
        else {
            return;
        };
        self.download_speech_model(
            model,
            Some((
                family.map_or(ModelChoice::Automatic, ModelChoice::Family),
                live,
            )),
            false,
            cx,
        );
    }

    pub(super) fn start_onboarding_model_downloads(
        &mut self,
        models: Vec<ModelCandidate>,
        cx: &mut Context<Reader>,
    ) {
        self.recording.model_guide.onboarding_downloads = models.into();
        self.start_next_onboarding_model_download(cx);
    }

    pub(super) fn start_next_onboarding_model_download(&mut self, cx: &mut Context<Reader>) {
        let paused = self.runtime_updates.settings.setup_paused;
        while let Some(model) = self
            .recording
            .model_guide
            .next_onboarding_model(self.local_setup.installing(), paused)
        {
            self.download_speech_model(model, None, true, cx);
            if self.recording.model_guide.downloading() {
                return;
            }
            // An earlier job may already have installed these weights.
        }
        if !paused {
            self.finish_pending_setup_if_ready();
        }
    }

    pub(super) fn download_library_speech(&mut self, family: Family, cx: &mut Context<Self>) {
        if let Some(model) = self.recording.model_guide.library_offer(family).cloned() {
            self.download_speech_model(model, None, false, cx);
        }
    }

    pub(super) fn check_whisper_publisher_revision(
        &mut self,
        family: Family,
        cx: &mut Context<Self>,
    ) {
        let Some((directory, engine)) = default_models().zip(self.recording.engines.cpu_engine())
        else {
            return;
        };
        if self.recording.downloading_tools() || self.recording.model_guide.testing_models() {
            return;
        }
        let download = Arc::new(Download {
            family,
            bytes: sonafolio_speech::model_storage::CatalogModel::Speech(family).download_bytes(),
            received: AtomicU64::new(0),
            cancelled: AtomicBool::new(false),
        });
        self.recording.model_guide.download = Some(Arc::clone(&download));
        self.download_started(crate::notifications::Download::SpeechModel, cx);
        self.poll_model_download(cx);
        cx.spawn(async move |reader, cx| {
            let result = cx
                .background_spawn(async move {
                    sonafolio_speech::refresh_whisper_model(
                        family,
                        &directory,
                        &download.cancelled,
                        &download.received,
                        |candidate| {
                            qualify_publisher_model(&engine.path, candidate, &download.cancelled)
                        },
                    )
                })
                .await;
            _ = reader.update(cx, |reader, cx| {
                use crate::notifications::{Download, Outcome};
                reader.recording.model_guide.download = None;
                let locale = language(cx);
                let (outcome, detail) = match result {
                    Ok(true) => {
                        reader.scan_models(cx);
                        reader.refresh_model_library(cx);
                        (Outcome::Ready, None)
                    }
                    Ok(false) => (Outcome::Current, None),
                    Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {
                        (Outcome::Cancelled, None)
                    }
                    Err(error) => (
                        Outcome::Failed,
                        Some(locale.message(
                            "could-not-update-the-model",
                            &[("error", (error).to_string())],
                        )),
                    ),
                };
                reader.download_finished(
                    Download::SpeechModel,
                    family.label(),
                    outcome,
                    detail,
                    cx,
                );
                reader.start_next_onboarding_model_download(cx);
            });
        })
        .detach();
    }

    fn download_speech_model(
        &mut self,
        model: ModelCandidate,
        select: Option<DownloadSelection>,
        onboarding: bool,
        cx: &mut Context<Self>,
    ) {
        if self.recording.model_guide.downloading() || self.local_setup.installing() {
            return;
        }
        let backend = self
            .recording
            .engines
            .resolve(self.recording.custom_whisper())
            .map(|engine| engine.backend)
            .unwrap_or(self.recording.engines.preference);
        let accelerator = match backend {
            Compute::CoreMl => Some(SpeechAccelerator::CoreMl),
            Compute::OpenVinoNpu | Compute::OpenVinoGpu
                if model.family.openvino_name().is_some() =>
            {
                Some(SpeechAccelerator::OpenVino)
            }
            _ => None,
        };
        let model_bytes = model.download_bytes().unwrap_or_default();
        if model_bytes == 0 && accelerator.is_none() {
            return;
        }
        let bytes = accelerator.map_or(model_bytes, |accelerator| {
            accelerator_download_bytes(&model, accelerator)
        });
        let download = Arc::new(Download {
            family: model.family,
            bytes,
            received: AtomicU64::new(0),
            cancelled: AtomicBool::new(false),
        });
        self.recording.model_guide.download = Some(Arc::clone(&download));
        if !onboarding
            || self
                .recording
                .model_guide
                .failed_download
                .as_ref()
                .is_some_and(|(failed, _, _)| failed.path == model.path)
        {
            self.recording.model_guide.failed_download = None;
        }
        self.status.clear();
        self.download_started(crate::notifications::Download::SpeechModel, cx);
        self.poll_model_download(cx);
        let retry = model.clone();
        cx.spawn(async move |reader, cx| {
            let result = cx
                .background_spawn(async move {
                    download_model_with_accelerator(
                        &model,
                        accelerator,
                        &download.cancelled,
                        &download.received,
                    )
                })
                .await;
            _ = reader.update(cx, |reader, cx| {
                use crate::notifications::{Download, Outcome};
                reader.recording.model_guide.download = None;
                let l = language(cx);
                let (outcome, detail) = match result {
                    Ok(()) => {
                        if let Some((choice, live)) = select {
                            reader.set_model_choice(choice, live, cx);
                        }
                        reader.refresh_models_for_recording(cx);
                        reader.rescan_after_speech_model_download();
                        (Outcome::Ready, None)
                    }
                    Err(error) if error.kind() == io::ErrorKind::Interrupted => {
                        if onboarding {
                            reader.recording.model_guide.onboarding_downloads.clear();
                            reader.scan_models(cx);
                        }
                        (Outcome::Cancelled, None)
                    }
                    Err(error) => {
                        if onboarding {
                            reader.mark_pending_setup_failed();
                            reader.recording.model_guide.onboarding_downloads.clear();
                            reader.scan_models(cx);
                        }
                        let detail = crate::runtime_setup::connection_guidance(&error, l)
                            .map(str::to_owned)
                            .unwrap_or_else(|| {
                                format!("{} {error}", l.text("could-not-install-this-model"))
                            });
                        reader.recording.model_guide.failed_download =
                            Some((retry.clone(), select, detail.clone()));
                        (Outcome::Failed, Some(detail))
                    }
                };
                reader.download_finished(
                    Download::SpeechModel,
                    retry.family.label(),
                    outcome,
                    detail,
                    cx,
                );
                if outcome == Outcome::Ready || !onboarding {
                    reader.start_next_onboarding_model_download(cx);
                }
                reader.refresh_model_library(cx);
                cx.notify();
            });
        })
        .detach();
    }

    fn poll_model_download(&self, cx: &mut Context<Self>) {
        cx.spawn(async move |reader, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(250))
                    .await;
                if !reader
                    .update(cx, |reader, cx| {
                        cx.notify();
                        reader.recording.model_guide.downloading()
                    })
                    .unwrap_or(false)
                {
                    return;
                }
            }
        })
        .detach();
    }

    fn cancel_model_download(&mut self, cx: &mut Context<Self>) {
        self.cancel_pending_setup();
        if let Some(download) = &self.recording.model_guide.download {
            download.cancelled.store(true, Ordering::Relaxed);
            cx.notify();
        }
    }

    pub(super) fn set_model_choice(
        &mut self,
        choice: ModelChoice,
        live: bool,
        cx: &mut Context<Self>,
    ) {
        let guide = &mut self.recording.model_guide;
        if live || choice == ModelChoice::AudioOnly {
            guide.choice = choice;
        } else {
            if guide.choice == ModelChoice::AudioOnly {
                guide.choice = ModelChoice::Automatic;
            }
            guide.final_choice = choice;
        }
        self.recording.model_guide.manual = false;
        self.status.clear();
        if choice == ModelChoice::Cohere {
            self.recording.model_guide.queue_cohere_backup();
            self.queue_cohere_install(live, cx);
        }
        self.save_preferences();
        cx.notify();
    }

    fn set_speech_language(&mut self, selection: LanguagePreference, cx: &mut Context<Self>) {
        let guide = &mut self.recording.model_guide;
        let previous = [guide.choice, guide.final_choice];
        guide.set_initial_preferences(selection, guide.priority);
        self.status.clear();
        if let Some(ModelChoice::Family(family)) = previous
            .into_iter()
            .find(|c| matches!(c, ModelChoice::Family(family) if !family.supports(selection)))
        {
            self.status = language(cx).message(
                "automatic-model-selection-is-on-cannot-use",
                &[("value1", (family.label()).to_string())],
            );
        }
        self.save_preferences();
        self.scan_models(cx);
        cx.notify();
    }

    pub(super) fn speech_model_directory(&self) -> Option<PathBuf> {
        self.recording
            .model_guide
            .directory
            .clone()
            .or_else(|| {
                self.recording
                    .model
                    .as_deref()
                    .and_then(Path::parent)
                    .map(Path::to_owned)
            })
            .or_else(default_models)
    }

    pub(super) fn scan_models(&mut self, cx: &mut Context<Self>) {
        self.scan_models_inner(false, cx);
    }

    pub(super) fn refresh_models_for_recording(&mut self, cx: &mut Context<Self>) {
        self.scan_models_inner(true, cx);
    }

    fn scan_models_inner(&mut self, keep_current: bool, cx: &mut Context<Self>) {
        let compute = self.recording.model_runtime();
        let calibration_inputs = calibration::Inputs {
            engines: self.recording.calibration_engines(),
            fastflowlm_model: self.recording.engines.fastflowlm_model_directory(),
            drivers: self.recording.engines.calibration_device(),
        };
        let compute_preference = self.recording.engines.preference;
        let directory = self.speech_model_directory();
        let cohere_root = default_models();
        let guide = &mut self.recording.model_guide;
        guide.cohere_plan_pending =
            cohere_root.is_some() && sonafolio_speech::cohere_install::available();
        // A runtime change or newer folder selection can finish while this scan is in flight.
        let scan_id = guide.begin_scan(keep_current);
        let speech_language = self
            .onboarding
            .as_ref()
            .map_or(guide.language, |draft| draft.language);
        cx.spawn(async move |reader, cx| {
            let scan = cx
                .background_spawn(async move {
                    Scan::directory(
                        directory.as_deref(),
                        compute,
                        compute_preference,
                        calibration_inputs,
                        speech_language,
                    )
                })
                .await;
            let current = reader
                .update(cx, |reader, cx| {
                    let guide = &mut reader.recording.model_guide;
                    if guide.scan_id != scan_id {
                        return false;
                    }
                    guide.scan = Some(scan);
                    reader.start_prepared_recording_link(cx);
                    reader.continue_onboarding_setup(cx);
                    reader.resume_automatic_refinement(cx);
                    reader.resume_deferred(cx);
                    cx.notify();
                    true
                })
                .unwrap_or(false);
            if !current || !sonafolio_speech::cohere_install::available() {
                return;
            }
            let Some(root) = cohere_root else {
                return;
            };
            let cohere_plan = cx
                .background_spawn(async move {
                    sonafolio_speech::cohere_install::InstallPlan::inspect(&root)
                })
                .await;
            _ = reader.update(cx, |reader, cx| {
                let guide = &mut reader.recording.model_guide;
                if guide.scan_id == scan_id {
                    guide.cohere_plan = cohere_plan;
                    guide.cohere_plan_pending = false;
                    reader.continue_onboarding_setup(cx);
                    cx.notify();
                }
            });
        })
        .detach();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cohere_automatic_uses_model_footprint_and_supported_languages() {
        let french = LanguagePreference::FRENCH;
        let nano_bytes = sonafolio_speech::cohere_install::maximum_download_bytes(true, false);
        let standard_bytes = sonafolio_speech::cohere_install::maximum_download_bytes(false, false);
        let reserve = 4 * GIB;
        let nano_limit = nano_bytes + nano_bytes / 2 + reserve;
        let standard_limit = standard_bytes + standard_bytes / 2 + reserve;
        assert!(cohere_memory_eligible(nano_limit, true));
        assert!(cohere_memory_eligible(standard_limit, false));
        assert!(!cohere_memory_eligible(standard_limit - 1, false));
        assert!(cohere_memory_eligible(standard_limit - 1, true));
        assert!(!cohere_memory_eligible(0, true));
        for live in [true, false] {
            assert!(cohere_target(ModelChoice::Automatic, french, live, true));
            assert!(!cohere_target(ModelChoice::Automatic, french, live, false));
            assert!(cohere_target(ModelChoice::Cohere, french, live, false));
            assert!(!cohere_target(
                ModelChoice::Family(Family::Turbo),
                french,
                live,
                true
            ));
            assert_eq!(
                cohere_target(
                    ModelChoice::Automatic,
                    LanguagePreference::Detect,
                    live,
                    true
                ),
                !live
            );
        }
    }

    #[test]
    fn automatic_cohere_uses_total_ram_even_when_free_ram_is_low() {
        if !sonafolio_speech::cohere_install::available() {
            return;
        }
        let standard_bytes = sonafolio_speech::cohere_install::maximum_download_bytes(false, false);
        let total_ram = standard_bytes + standard_bytes / 2 + 4 * GIB;
        let directory = tempfile::tempdir().unwrap();
        let mut guide = french_metal_scan(directory.path());
        let scan = guide.scan.as_mut().unwrap();
        scan.setup_hardware.available_ram = total_ram;
        scan.hardware.available_ram = 0;

        assert!(guide.wants_cohere(false, LanguagePreference::FRENCH));
    }

    #[test]
    fn minimum_memory_warning_uses_known_total_ram_and_a_multilingual_cpu_model() {
        assert!(!below_speech_floor(0));
        assert!(below_speech_floor(768 * 1024 * 1024));
        assert!(!below_speech_floor(2 * 1024 * 1024 * 1024));
    }

    #[test]
    fn onboarding_estimates_leave_the_current_model_preferences_intact() {
        let mut guide = ModelGuide {
            choice: ModelChoice::Family(Family::Base),
            language: LanguagePreference::ENGLISH,
            priority: Priority::Speed,
            ..Default::default()
        };
        let before = (guide.language, guide.priority, guide.choice);
        let _ = guide.onboarding_plan(LanguagePreference::FRENCH, Priority::Detail, true, None);
        assert_eq!((guide.language, guide.priority, guide.choice), before);
    }

    #[test]
    fn recording_setup_keeps_a_ready_scan_until_a_new_scan_replaces_it() {
        let scan = Scan::directory(
            None,
            Compute::Cpu,
            Compute::Cpu,
            calibration::Inputs {
                engines: Vec::new(),
                fastflowlm_model: None,
                drivers: String::new(),
            },
            LanguagePreference::Detect,
        );
        let mut guide = ModelGuide {
            scan: Some(scan),
            ..Default::default()
        };
        let first = guide.begin_scan(true);
        assert!(guide.scan_ready());
        guide.cohere_plan_pending = true;
        assert!(guide.scan_ready());
        assert!(!guide.setup_plan_ready());
        guide.cohere_plan_pending = false;
        assert!(guide.setup_plan_ready());
        let second = guide.begin_scan(false);
        assert_ne!(first, second);
        assert!(!guide.scan_ready());
    }

    fn french_metal_scan(directory: &Path) -> ModelGuide {
        ModelGuide {
            language: LanguagePreference::FRENCH,
            scan: Some(Scan::directory(
                Some(directory),
                Compute::Metal,
                Compute::Automatic,
                calibration::Inputs {
                    engines: Vec::new(),
                    fastflowlm_model: None,
                    drivers: String::new(),
                },
                LanguagePreference::FRENCH,
            )),
            ..Default::default()
        }
    }

    #[test]
    fn hardware_summary_shows_graphics_and_rounds_reserved_memory() {
        let directory = tempfile::tempdir().unwrap();
        let mut guide = french_metal_scan(directory.path());
        let scan = guide.scan.as_mut().unwrap();
        scan.cpu_label = "Processor".into();
        scan.setup_hardware.available_ram = 51_211_456_512;
        let names = ["Radeon RX 9070 XT".to_owned()];
        let english = guide
            .onboarding_device_label(Language::ENGLISH, &names)
            .unwrap();
        assert!(english.starts_with("Processor, Radeon RX 9070 XT, "));
        assert!(english.contains("48") && english.ends_with("GiB RAM"));
        let french = guide
            .onboarding_device_label(Language::FRENCH, &[])
            .unwrap();
        assert!(french.contains("48") && french.ends_with("Gio de mémoire vive"));
        guide.scan.as_mut().unwrap().setup_hardware.available_ram = 0;
        assert_eq!(
            guide
                .onboarding_device_label(Language::ENGLISH, &[])
                .as_deref(),
            Some("Processor")
        );
    }

    #[test]
    fn fresh_profiles_only_offer_three_multilingual_whisper_downloads() {
        let directory = tempfile::tempdir().unwrap();
        let mut guide = french_metal_scan(directory.path());
        let scan = guide.scan.as_mut().unwrap();
        scan.setup_hardware = HardwareBudget {
            available_ram: 24 * GIB,
            gpu_budget: Some(12 * GIB),
            cpu_threads: 8,
        };
        scan.hardware = scan.setup_hardware;
        for language in [
            LanguagePreference::FRENCH,
            LanguagePreference::ENGLISH,
            LanguagePreference::Detect,
        ] {
            for priority in [Priority::Balanced, Priority::Speed, Priority::Detail] {
                guide.set_initial_preferences(language, priority);
                let offers = Family::ALL
                    .into_iter()
                    .filter_map(|family| guide.library_offer(family))
                    .map(|model| model.path.file_name().unwrap().to_str().unwrap().to_owned())
                    .collect::<Vec<_>>();
                assert_eq!(
                    offers,
                    [
                        "ggml-large-v3-turbo-q8_0.bin",
                        "ggml-small-q8_0.bin",
                        "ggml-base-q8_0.bin"
                    ]
                );
                let (stages, intel) = guide.onboarding_plan(
                    language,
                    priority,
                    true,
                    Some(SpeechAccelerator::OpenVino),
                );
                assert_eq!(intel.len(), 1);
                assert!(matches!(intel[0].family, Family::Base | Family::Small));
                assert!(stages.iter().all(|stage| {
                    stage
                        .as_ref()
                        .is_some_and(|model| model.family == intel[0].family)
                }));
                let (_, downloads) = guide.onboarding_plan(language, priority, true, None);
                assert!(!downloads.is_empty());
                for model in downloads {
                    assert!(offers.iter().any(|name| model.path.ends_with(name)));
                }
            }
        }
    }

    #[test]
    fn intel_setup_uses_turbo_for_cantonese_even_when_the_desktop_is_busy() {
        let directory = tempfile::tempdir().unwrap();
        let mut guide = french_metal_scan(directory.path());
        let scan = guide.scan.as_mut().unwrap();
        scan.setup_hardware = HardwareBudget {
            available_ram: 24 * GIB,
            gpu_budget: Some(12 * GIB),
            cpu_threads: 8,
        };
        scan.hardware.available_ram = GIB;
        let cantonese = serde_json::from_str(r#""yue""#).unwrap();
        let (_, models) = guide.onboarding_plan(
            cantonese,
            Priority::Balanced,
            true,
            Some(SpeechAccelerator::OpenVino),
        );
        assert_eq!(models.len(), 1);
        assert_eq!(models[0].family, Family::Turbo);
        assert!(guide.library_offer(Family::Turbo).is_some());
    }

    #[test]
    fn openvino_setup_keeps_compatible_stage_pins_and_skips_unsupported_weights() {
        let directory = tempfile::tempdir().unwrap();
        let mut guide = french_metal_scan(directory.path());
        guide.choice = ModelChoice::Family(Family::Base);
        guide.final_choice = ModelChoice::Family(Family::Small);
        let accelerator = Some(SpeechAccelerator::OpenVino);
        let stages = guide.onboarding_stages(accelerator);
        assert_eq!(
            stages.map(|stage| stage.unwrap().family),
            [Family::Base, Family::Small]
        );
        guide.final_choice = ModelChoice::Family(Family::Turbo);
        let stages = guide.onboarding_stages(accelerator);
        assert!(stages[1].is_none());
        let downloads = guide.onboarding_download_models(&stages, accelerator);
        assert_eq!(downloads.len(), 1);
        assert_eq!(downloads[0].family, Family::Base);
    }

    #[test]
    fn both_cohere_pickers_queue_only_one_turbo_backup() {
        let directory = tempfile::tempdir().unwrap();
        let mut guide = french_metal_scan(directory.path());
        guide.scan.as_mut().unwrap().setup_hardware = HardwareBudget {
            available_ram: 24 * GIB,
            gpu_budget: Some(12 * GIB),
            cpu_threads: 10,
        };
        guide.queue_cohere_backup();
        guide.queue_cohere_backup();
        assert_eq!(guide.onboarding_downloads.len(), 1);
        assert_eq!(guide.onboarding_downloads[0].family, Family::Turbo);
    }

    #[test]
    fn cohere_setup_quotes_the_shared_engine_once() {
        if !sonafolio_speech::cohere_install::available() || default_models().is_none() {
            return;
        }
        let directory = tempfile::tempdir().unwrap();
        let mut guide = french_metal_scan(directory.path());
        guide.scan.as_mut().unwrap().setup_hardware.available_ram = 16 * GIB;
        let resources = crate::runtime_setup::LocalSetup::cohere_onboarding_resources(
            &guide,
            LanguagePreference::FRENCH,
            true,
            true,
        );
        assert_eq!(resources.len(), 2);
        assert_eq!(
            resources.iter().map(|item| item.bytes()).sum::<u64>(),
            sonafolio_speech::cohere_install::maximum_download_bytes(true, true)
                + sonafolio_speech::cohere_install::maximum_download_bytes(false, false),
        );
        assert!(
            crate::runtime_setup::LocalSetup::cohere_onboarding_resources(
                &guide,
                LanguagePreference::FRENCH,
                true,
                false,
            )
            .is_empty()
        );
    }

    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    #[test]
    #[ignore = "requires a qualified Mac with installed models in an isolated profile"]
    fn fresh_french_mac_selects_both_cohere_models_with_turbo_backup() {
        let directory = default_models().unwrap();
        let guide = french_metal_scan(&directory);
        assert_eq!(guide.stage_choice(true), ModelChoice::Automatic);
        assert_eq!(guide.stage_choice(false), ModelChoice::Automatic);
        assert!(cohere_memory_eligible(
            guide.scan.as_ref().unwrap().setup_hardware.available_ram,
            false
        ));
        for live in [true, false] {
            let (library, model) = guide.cohere_installed(live).unwrap();
            sonafolio_speech::cohere_install::verify(&library, &model, live).unwrap();
        }
        assert!(guide.turbo_fallback().is_some());
    }

    #[test]
    fn automatic_model_scan_keeps_turbo_with_an_openvino_first_use_engine() {
        let directory = tempfile::tempdir().unwrap();
        let scan = |preference| {
            Scan::directory(
                Some(directory.path()),
                Compute::OpenVinoNpu,
                preference,
                calibration::Inputs {
                    engines: Vec::new(),
                    fastflowlm_model: None,
                    drivers: String::new(),
                },
                LanguagePreference::Detect,
            )
        };
        assert!(
            scan(Compute::Automatic)
                .downloads
                .iter()
                .any(|model| model.family == Family::Turbo)
        );
        assert!(
            !scan(Compute::OpenVinoNpu)
                .downloads
                .iter()
                .any(|model| model.family == Family::Turbo)
        );
    }

    const GIB: u64 = 1024 * 1024 * 1024;

    #[test]
    fn recognizes_catalog_weights_and_keeps_custom_models() {
        let legacy = Preferences::default();
        let guide = ModelGuide::from_preferences(&legacy, Some(Path::new("ggml-small-q8_0.bin")));
        assert_eq!(guide.choice, ModelChoice::Family(Family::Small));
        assert_eq!(guide.language_code(), None);
        let custom = ModelGuide::from_preferences(&legacy, Some(Path::new("other-model.bin")));
        assert_eq!(custom.choice, ModelChoice::Custom);
    }

    #[test]
    fn onboarding_waits_for_local_install_without_losing_models() {
        let models = catalog_models(Path::new("/models"));
        let mut guide = ModelGuide {
            onboarding_downloads: models[..2].to_vec().into(),
            ..Default::default()
        };
        assert!(guide.next_onboarding_model(true, false).is_none());
        assert!(guide.next_onboarding_model(false, true).is_none());
        assert_eq!(
            guide.next_onboarding_model(false, false).unwrap().path,
            models[0].path
        );
        assert!(guide.next_onboarding_model(false, true).is_none());
        guide.clear_onboarding_downloads();
        assert!(guide.next_onboarding_model(false, false).is_none());
        assert!(!guide.onboarding_downloads_pending());
    }

    #[test]
    fn stage_pins_survive_save_and_language_changes_independently() {
        let mut prefs = Preferences {
            speech_language: LanguagePreference::ENGLISH,
            speech_choice: Some(ModelChoice::Family(Family::Base)),
            final_speech_choice: Some(ModelChoice::Family(Family::Turbo)),
            ..Default::default()
        };
        let mut guide = ModelGuide::from_preferences(&prefs, None);
        assert_eq!(guide.stage_choice(true), ModelChoice::Family(Family::Base));
        assert_eq!(
            guide.stage_choice(false),
            ModelChoice::Family(Family::Turbo)
        );
        guide.set_initial_preferences(LanguagePreference::FRENCH, Priority::Balanced);
        guide.save_to(&mut prefs);
        assert_eq!(prefs.speech_choice, Some(ModelChoice::Family(Family::Base)));
        assert_eq!(
            prefs.final_speech_choice,
            Some(ModelChoice::Family(Family::Turbo))
        );
    }

    #[test]
    fn automatic_stages_choose_fitting_live_and_final_models() {
        let models = catalog_models(Path::new("/models"));
        let stages = |available_ram, gpu_budget, cpu_threads, language| {
            let hardware = HardwareBudget {
                available_ram,
                gpu_budget,
                cpu_threads,
            };
            let preference = ModelPreferences {
                language,
                priority: Priority::Balanced,
            };
            let live = estimated_candidate(&models, preference, hardware, true).unwrap();
            let final_target = estimated_candidate(&models, preference, hardware, false).unwrap();
            (live, final_target)
        };

        // Constrained 8 GiB Apple Silicon class: stay within the catalog's RAM budget.
        let (live, final_target) = stages(8 * GIB, Some(4 * GIB), 8, LanguagePreference::Detect);
        assert_ne!(live.path, final_target.path);
        assert!(live.family.supports(LanguagePreference::Detect));
        assert!(final_target.family.supports(LanguagePreference::Detect));

        // CPU laptop and accelerated desktop/Mac budgets use the same language-aware ranking.
        for (ram, gpu, threads, language) in [
            (16 * GIB, None, 4, LanguagePreference::FRENCH),
            (32 * GIB, Some(16 * GIB), 24, LanguagePreference::ENGLISH),
            (16 * GIB, Some(8 * GIB), 10, LanguagePreference::Detect),
        ] {
            let (live, final_target) = stages(ram, gpu, threads, language);
            assert!(live.family.supports(language));
            assert!(final_target.family.supports(language));
        }

        let (live, final_target) = stages(16 * GIB, Some(8 * GIB), 10, LanguagePreference::Detect);
        assert_eq!(live.family, Family::Turbo);
        assert_eq!(live.path, final_target.path);
        let (french, _) = stages(16 * GIB, Some(8 * GIB), 10, LanguagePreference::FRENCH);
        assert_eq!(
            french.path, live.path,
            "French must retain the multilingual live model"
        );
    }

    #[test]
    fn balanced_cpu_falls_back_to_whisper_when_cohere_does_not_support_language() {
        let directory = tempfile::tempdir().unwrap();
        let mut guide = french_metal_scan(directory.path());
        let hardware = HardwareBudget {
            available_ram: 8 * GIB,
            gpu_budget: None,
            cpu_threads: 8,
        };
        let scan = guide.scan.as_mut().unwrap();
        scan.hardware = hardware;
        scan.setup_hardware = hardware;
        let russian = LanguagePreference::Fixed(
            sonafolio_languages::Language::from_code_or_name("ru").unwrap(),
        );
        guide.set_initial_preferences(russian, Priority::Balanced);
        let stages = guide.onboarding_stages(None);
        assert_eq!(stages[0].as_ref().unwrap().family, Family::Base);
        assert_eq!(stages[1].as_ref().unwrap().family, Family::Small);
    }

    #[test]
    fn balanced_cpu_setup_uses_a_smaller_final_model_than_detail() {
        let models = catalog_models(Path::new("/models"));
        let hardware = HardwareBudget {
            available_ram: 16 * GIB,
            gpu_budget: None,
            cpu_threads: 8,
        };
        let final_model = |priority| {
            estimated_candidate(
                &models,
                ModelPreferences {
                    language: LanguagePreference::Detect,
                    priority,
                },
                hardware,
                false,
            )
            .unwrap()
        };
        assert_eq!(final_model(Priority::Balanced).family, Family::Small);
        assert_eq!(final_model(Priority::Detail).family, Family::Turbo);
    }

    #[test]
    fn onboarding_download_plan_deduplicates_shared_and_installed_models() {
        let models = catalog_models(Path::new("/models"));
        let preferences = ModelPreferences {
            language: LanguagePreference::Detect,
            priority: Priority::Balanced,
        };
        let hardware = HardwareBudget {
            available_ram: 8 * GIB,
            gpu_budget: Some(4 * GIB),
            cpu_threads: 8,
        };
        let live = estimated_candidate(&models, preferences, hardware, true).unwrap();
        let final_target = estimated_candidate(&models, preferences, hardware, false).unwrap();
        assert_ne!(live.path, final_target.path);
        // A resumed setup with the live model already present should still offer the better final pass.
        let installed = std::slice::from_ref(live);
        assert_eq!(
            estimated_candidate(
                installed.iter().chain(&models),
                preferences,
                hardware,
                false
            )
            .unwrap()
            .path,
            final_target.path
        );
        let downloads = missing_stage_downloads(&[], [Some(live), Some(final_target)]);
        assert_eq!(downloads.len(), 2);
        assert_eq!(
            downloads
                .iter()
                .filter_map(ModelCandidate::download_bytes)
                .sum::<u64>(),
            live.download_bytes().unwrap() + final_target.download_bytes().unwrap()
        );
        let single = missing_stage_downloads(&[], [Some(live), Some(live)]);
        assert_eq!(single.len(), 1);
        assert_eq!(
            single[0].download_bytes(),
            live.download_bytes(),
            "the quote must use the same catalog byte count as the downloader"
        );
        assert!(
            missing_stage_downloads(std::slice::from_ref(live), [Some(live), Some(live)])
                .is_empty()
        );
        let remaining =
            missing_stage_downloads(std::slice::from_ref(live), [Some(live), Some(final_target)]);
        assert_eq!(remaining.len(), 1);
        assert_eq!(remaining[0].path, final_target.path);

        let mut guide = ModelGuide {
            language: preferences.language,
            priority: preferences.priority,
            scan: Some(Scan {
                hardware,
                setup_hardware: hardware,
                below_speech_floor: false,
                cpu_label: String::new(),
                installed_families: Default::default(),
                models: vec![live.clone()],
                downloads: models.clone(),
                benchmarks: calibration::Benchmarks::discover(
                    &[],
                    calibration::Inputs {
                        engines: Vec::new(),
                        fastflowlm_model: None,
                        drivers: String::new(),
                    },
                    String::new(),
                    hardware,
                    preferences.language,
                ),
            }),
            ..ModelGuide::default()
        };
        assert!(guide.suggested_download(None, true).is_none());
        assert_eq!(
            guide.suggested_download(None, false).unwrap().path,
            final_target.path
        );
        guide.choice = ModelChoice::Family(live.family);
        guide.final_choice = ModelChoice::Family(final_target.family);
        let stages = guide.onboarding_stages(None);
        let downloads = guide.onboarding_download_models(&stages, None);
        assert_eq!(downloads.len(), 1);
        assert_eq!(downloads[0].family, final_target.family);
        guide.choice = ModelChoice::Automatic;
        guide.final_choice = ModelChoice::Automatic;
        let expected = guide.onboarding_stages(None).map(|m| m.unwrap().path);
        guide.scan.as_mut().unwrap().hardware.available_ram = 1;
        assert_eq!(
            guide.onboarding_stages(None).map(|m| m.unwrap().path),
            expected
        );
        assert!(guide.automatic_estimate(true, false).is_none());
    }

    #[test]
    fn same_automatic_model_skips_refinement() {
        let live = whisper_configuration(
            &Engine {
                path: PathBuf::from("whisper"),
                backend: Compute::Cpu,
            },
            PathBuf::from("/models/ggml-base.bin"),
            Some("en".to_owned()),
        );
        let same = live.clone();
        let mut distinct = live.clone();
        distinct.model = PathBuf::from("/models/ggml-large.bin");
        assert!(!distinct_configuration(&live, &same));
        assert!(distinct_configuration(&live, &distinct));
    }
}
