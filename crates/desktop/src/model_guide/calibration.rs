use super::ModelGuide;
use crate::{
    Reader,
    appearance::{Language, language},
    button,
    preferences::preference_file,
    speech_engines::{Engine, describe_backend, graphics_memory},
};
use gpui::{Context, PathPromptOptions, Role, div, prelude::*};
use sonafolio_speech::{
    Configuration, Runtime,
    calibration::{
        self, LIVE_REALTIME_LIMIT, Profile, Sample, SampleIssue, final_factor, live_factor,
    },
    catalog::{
        Family, HardwareBudget, LanguagePreference, ModelCandidate, ModelChoice, ModelPreferences,
        Priority, choose_model, recommendation_rank,
    },
    has_coreml_encoder,
    managed_runtime::Compute,
    routing::{Device, reported_device},
};
use std::{
    cmp::Ordering,
    collections::{BTreeMap, BTreeSet},
    io::{self, Cursor},
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering::Relaxed},
    },
    time::Duration,
};

#[derive(serde::Serialize)]
struct DeviceReport {
    schema_version: u32,
    operating_system: &'static str,
    architecture: &'static str,
    total_memory_bytes: u64,
    cpu_threads: usize,
    gpu_memory_budget_bytes: Option<u64>,
    speech_tests: Vec<SpeechTestReport>,
    last_manual_test_error: Option<TestIssue>,
    privacy: &'static str,
}

#[derive(serde::Serialize)]
struct SpeechTestReport {
    model_family: String,
    device_class: &'static str,
    audio_seconds: f64,
    final_seconds: f64,
    live_seconds: Option<f64>,
    peak_memory_bytes: u64,
    peak_gpu_memory_bytes: Option<u64>,
}

#[derive(Clone, Copy, serde::Serialize)]
#[serde(rename_all = "snake_case")]
enum TestIssue {
    MissingCues,
    Engine,
    TestUnavailable,
}

fn test_issue(result: &io::Result<Outcome>) -> Option<TestIssue> {
    match result {
        Ok(outcome) => outcome.first_failure.as_ref().map(|error| match error {
            Diagnostic::MissingCues(_) => TestIssue::MissingCues,
            Diagnostic::Engine(_) => TestIssue::Engine,
        }),
        Err(error) if error.kind() == io::ErrorKind::Interrupted => None,
        Err(_) => Some(TestIssue::TestUnavailable),
    }
}

fn device_report_json(
    hardware: HardwareBudget,
    results: &[(String, &Profile)],
    last_manual_test_error: Option<TestIssue>,
) -> String {
    let speech_tests = results
        .iter()
        .map(|(model_family, profile)| SpeechTestReport {
            model_family: model_family.clone(),
            device_class: match reported_device(&profile.backend) {
                Some(Device::Cpu) => "cpu",
                Some(Device::Gpu) => "gpu",
                Some(Device::Npu) => "npu",
                None => "other",
            },
            audio_seconds: profile.audio_seconds,
            final_seconds: profile.final_seconds,
            live_seconds: profile.live_seconds,
            peak_memory_bytes: profile.peak_ram_bytes,
            peak_gpu_memory_bytes: profile.peak_gpu_bytes,
        })
        .collect();
    serde_json::to_string_pretty(&DeviceReport {
        schema_version: 1,
        operating_system: std::env::consts::OS,
        architecture: std::env::consts::ARCH,
        total_memory_bytes: hardware.available_ram,
        cpu_threads: hardware.cpu_threads,
        gpu_memory_budget_bytes: hardware.gpu_budget,
        speech_tests,
        last_manual_test_error,
        privacy: "Only hardware class, local timing/memory measurements and error categories are included. Audio, transcript, file paths, device identifiers, model paths, and raw errors are excluded.",
    })
    .expect("device report contains only serializable fields")
}

const TRANSCRIPTION_TIMEOUT: Duration = Duration::from_secs(30 * 60);

pub(in crate::model_guide) struct Inputs {
    pub engines: Vec<Engine>,
    pub fastflowlm_model: Option<PathBuf>,
    pub drivers: String,
}

#[derive(Clone)]
pub(super) struct Target {
    pub model: ModelCandidate,
    pub configuration: Configuration,
    pub engine: Option<Engine>,
    signature: String,
    hardware: HardwareBudget,
    profile: Option<Profile>,
    estimate_fits: bool,
}

pub(super) struct Benchmarks {
    pub device: String,
    targets: Vec<Target>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum HardwareShortfall {
    Memory,
    Live,
}

pub(in crate::model_guide) fn device_identity(
    system: &mut sysinfo::System,
    threads: usize,
    drivers: &str,
) -> String {
    system.refresh_cpu_list(sysinfo::CpuRefreshKind::everything());
    let cpu = system.cpus().first().map_or("", |cpu| cpu.brand());
    format!(
        "{}-{}|{}|{}|{}|{}|{drivers}",
        std::env::consts::OS,
        std::env::consts::ARCH,
        sysinfo::System::kernel_version().unwrap_or_default(),
        cpu,
        threads,
        system.total_memory(),
    )
}

impl Benchmarks {
    pub fn discover(
        models: &[ModelCandidate],
        inputs: Inputs,
        device: String,
        hardware: HardwareBudget,
        speech_language: LanguagePreference,
    ) -> Self {
        let profiles = profile_path().map_or_else(Vec::new, |path| calibration::load(&path));
        let preference = ModelPreferences {
            language: speech_language,
            priority: Priority::Balanced,
        };
        let mut targets = Vec::new();
        let mut register = |model: &ModelCandidate, configuration, engine, hardware| {
            if !model.family.supports(speech_language) {
                return;
            }
            let estimate_fits =
                choose_model(std::slice::from_ref(model), None, preference, hardware).is_some();
            if !estimate_fits && profiles.is_empty() {
                return;
            }
            let Ok(signature) =
                calibration::signature(&configuration, speech_language.code(), &device)
            else {
                return;
            };
            let profile = profiles
                .iter()
                .find(|profile| profile.signature == signature)
                .cloned();
            let target = Target {
                model: model.clone(),
                configuration,
                engine,
                signature,
                hardware,
                profile,
                estimate_fits,
            };
            if estimate_fits || target.profile.is_some() {
                targets.push(target);
            }
        };
        for engine in &inputs.engines {
            let hardware = HardwareBudget {
                gpu_budget: graphics_memory(hardware.available_ram, engine.backend),
                ..hardware
            };
            if engine.backend == Compute::FastFlowLmNpu {
                if let Some(directory) = &inputs.fastflowlm_model
                    && let Some(model) = ModelCandidate::fastflowlm(directory)
                {
                    let fallback = choose_model(models, Some(Family::Turbo), preference, hardware)
                        .map(|model| model.path.clone());
                    register(
                        &model,
                        fastflowlm_configuration(
                            engine,
                            directory.clone(),
                            fallback,
                            speech_language.code().map(str::to_owned),
                        ),
                        Some(engine.clone()),
                        hardware,
                    );
                }
                continue;
            }
            for model in models {
                if !crate::speech_engines::engine_supports_language(
                    engine.backend,
                    speech_language.code(),
                ) {
                    continue;
                }
                if engine.backend == Compute::CoreMl && !has_coreml_encoder(&model.path) {
                    continue;
                }
                register(
                    model,
                    whisper_configuration(
                        engine,
                        model.path.clone(),
                        speech_language.code().map(str::to_owned),
                    ),
                    Some(engine.clone()),
                    hardware,
                );
            }
        }
        Self { device, targets }
    }

    pub fn best(
        &self,
        family: Option<Family>,
        preference: ModelPreferences,
        hardware: HardwareBudget,
        live: bool,
    ) -> Option<&Target> {
        let automatic_bilingual =
            family.is_none() && preference.language == LanguagePreference::Detect;
        let measured = self
            .for_selection(family, preference.language, live)
            .filter_map(|target| {
                let profile = target.profile.as_ref()?;
                if automatic_bilingual && profile.bilingual_coverage(live) == Some(false) {
                    return None;
                }
                let factor = target.eligible_factor(profile, live)?;
                let rank = recommendation_rank(
                    target.model.family,
                    preference,
                    hardware.gpu_budget.is_some(),
                    hardware,
                );
                Some((target, profile, factor, rank))
            });
        let best = measured.min_by(|a, b| {
            let device =
                |profile: &Profile| reported_device(&profile.backend).unwrap_or(Device::Cpu);
            let by_speed = || a.2.total_cmp(&b.2).then(a.3.cmp(&b.3));
            let by_family = || a.3.cmp(&b.3).then_with(|| a.2.total_cmp(&b.2));
            let order = match preference.priority {
                Priority::Speed => by_speed(),
                Priority::Balanced => match (a.2 <= 1.0, b.2 <= 1.0) {
                    (true, true) => by_family(),
                    (true, false) => Ordering::Less,
                    (false, true) => Ordering::Greater,
                    (false, false) => by_speed(),
                },
                Priority::Detail => {
                    a.3.cmp(&b.3)
                        .then_with(|| b.0.model.file_bytes().cmp(&a.0.model.file_bytes()))
                        .then_with(|| a.2.total_cmp(&b.2))
                }
            };
            device(a.1)
                .cmp(&device(b.1))
                .then_with(|| {
                    let unchecked = |profile: &Profile| {
                        automatic_bilingual && profile.bilingual_coverage(live) != Some(true)
                    };
                    unchecked(a.1).cmp(&unchecked(b.1))
                })
                .then(order)
                .then(b.1.measured_at.cmp(&a.1.measured_at))
        })?;
        Some(best.0)
    }

    pub(super) fn may_try_automatic_model(
        &self,
        model: &ModelCandidate,
        language: LanguagePreference,
        live: bool,
    ) -> bool {
        let mut routes = self
            .targets
            .iter()
            .filter(|target| target.model.path == model.path)
            .peekable();
        routes.peek().is_none()
            || routes.any(|target| !target.rejected_automatic(live, language, &self.device))
    }

    pub(super) fn rejected_automatic_engine(
        &self,
        model: &Path,
        engine: &Engine,
        language: LanguagePreference,
        live: bool,
    ) -> bool {
        self.targets.iter().any(|target| {
            target.model.path == model
                && target.engine.as_ref().is_some_and(|candidate| {
                    candidate.backend == engine.backend && candidate.path == engine.path
                })
                && target.rejected_automatic(live, language, &self.device)
        })
    }

    pub(super) fn hardware_shortfall(
        &self,
        choice: ModelChoice,
        language: LanguagePreference,
        live: bool,
    ) -> Option<HardwareShortfall> {
        let family = match choice {
            ModelChoice::AudioOnly | ModelChoice::Custom | ModelChoice::Cohere => return None,
            ModelChoice::Family(family) => Some(family),
            ModelChoice::Automatic => None,
        };
        let mut shortfall = None;
        for target in self.for_selection(family, language, live) {
            let profile = target.profile.as_ref()?;
            if !target.accepts_backend(&profile.backend) {
                return None;
            }
            if !target.memory_fits(profile)? {
                shortfall = shortfall.or(Some(HardwareShortfall::Memory));
            } else if live && live_factor(profile)? > LIVE_REALTIME_LIMIT {
                shortfall = Some(HardwareShortfall::Live);
            } else {
                return None;
            }
        }
        shortfall
    }

    fn for_selection(
        &self,
        family: Option<Family>,
        _language: LanguagePreference,
        _live: bool,
    ) -> impl Iterator<Item = &Target> {
        self.targets
            .iter()
            .filter(move |target| family.is_none_or(|family| family == target.model.family))
    }

    fn for_choices(&self, choices: [ModelChoice; 2]) -> impl Iterator<Item = &Target> {
        self.targets.iter().filter(move |target| {
            choices.iter().any(|choice| {
                *choice == ModelChoice::Automatic
                    || *choice == ModelChoice::Family(target.model.family)
            }) && (target.estimate_fits
                || target
                    .profile
                    .as_ref()
                    .and_then(|profile| target.eligible_factor(profile, false))
                    .is_some())
        })
    }

    pub(super) fn library_speed(&self, family: Family) -> Option<u64> {
        self.targets
            .iter()
            .filter(|target| target.model.family == family)
            .filter_map(|target| target.eligible_factor(target.profile.as_ref()?, false))
            .map(|factor| (factor * 1_000_000.0) as u64)
            .min()
    }
}

impl Target {
    fn rejected_automatic(&self, live: bool, language: LanguagePreference, device: &str) -> bool {
        self.profile.as_ref().is_some_and(|profile| {
            ((language == LanguagePreference::Detect
                && profile.bilingual_coverage(live) == Some(false))
                || !self.accepts_backend(&profile.backend)
                || self.memory_fits(profile) == Some(false)
                || (live
                    && live_factor(profile).is_some_and(|factor| factor > LIVE_REALTIME_LIMIT)))
                && self.is_current(language, device)
        })
    }

    pub fn measured_backend(&self) -> Option<&str> {
        self.profile
            .as_ref()
            .map(|profile| profile.backend.as_str())
    }

    fn accepts_backend(&self, backend: &str) -> bool {
        if let Runtime::WhisperOpenVino { device } = self.configuration.runtime {
            return backend == device.backend();
        }
        match self
            .engine
            .as_ref()
            .map_or(Compute::Cpu, |engine| engine.backend)
        {
            Compute::Automatic => {
                reported_device(backend).is_some()
                    || matches!(backend, "coreml" | "opencl" | "sycl")
            }
            Compute::Metal => backend == "metal",
            Compute::CoreMl => {
                backend == "coreml"
                    || (self.configuration.runtime == Runtime::WhisperCppCoreMl && backend == "npu")
            }
            Compute::FastFlowLmNpu => matches!(backend, "npu" | "fastflowlm-npu"),
            backend_choice => backend == backend_choice.as_str(),
        }
    }

    fn eligible_factor(&self, profile: &Profile, live: bool) -> Option<f64> {
        if !self.accepts_backend(&profile.backend) || !self.memory_fits(profile)? {
            return None;
        }
        if live {
            live_factor(profile).filter(|factor| *factor <= LIVE_REALTIME_LIMIT)
        } else {
            Some(final_factor(profile))
        }
    }

    fn memory_fits(&self, profile: &Profile) -> Option<bool> {
        if with_headroom(profile.peak_ram_bytes) > self.hardware.available_ram {
            return Some(false);
        }
        if cfg!(any(target_os = "windows", target_os = "linux"))
            && reported_device(&profile.backend) == Some(Device::Gpu)
        {
            let peak = profile
                .peak_gpu_bytes
                .filter(|bytes| *bytes > 0)
                .unwrap_or_else(|| self.model.estimated_working_memory());
            if cfg!(windows) && self.hardware.gpu_budget.is_none() {
                return None;
            }
            return Some(
                self.hardware
                    .gpu_budget
                    .is_none_or(|budget| with_headroom(peak) <= budget),
            );
        }
        // On Apple silicon, the model and decoder share RAM with Metal. The
        // process peak is a conservative proxy where a GPU peak is unavailable.
        if cfg!(all(target_os = "macos", target_arch = "aarch64"))
            && (matches!(profile.backend.as_str(), "metal" | "coreml")
                || (self.configuration.runtime == Runtime::WhisperCppCoreMl
                    && profile.backend == "npu"))
        {
            let peak = profile.peak_gpu_bytes.unwrap_or(profile.peak_ram_bytes);
            return Some(with_headroom(peak) <= self.hardware.gpu_budget?);
        }
        Some(true)
    }

    pub fn is_current(&self, language: LanguagePreference, device: &str) -> bool {
        calibration::signature(&self.configuration, language.code(), device)
            .is_ok_and(|signature| signature == self.signature)
    }
}

fn with_headroom(bytes: u64) -> u64 {
    bytes.saturating_add(bytes / 4)
}

pub(crate) fn whisper_configuration(
    engine: &Engine,
    model: PathBuf,
    language: Option<String>,
) -> Configuration {
    Configuration {
        executable: engine.path.clone(),
        model,
        language,
        prompt: None,
        runtime: if engine.backend == Compute::CoreMl {
            Runtime::WhisperCppCoreMl
        } else if engine.backend == Compute::OpenVinoNpu {
            Runtime::WhisperOpenVino {
                device: sonafolio_speech::OpenVinoDevice::Npu,
            }
        } else if engine.backend == Compute::OpenVinoGpu {
            Runtime::WhisperOpenVino {
                device: sonafolio_speech::OpenVinoDevice::Gpu,
            }
        } else {
            Runtime::WhisperCpp {
                cpu_only: engine.backend == Compute::Cpu,
            }
        },
        fallbacks: Vec::new(),
        timeout: TRANSCRIPTION_TIMEOUT,
    }
}

pub(crate) fn fastflowlm_configuration(
    engine: &Engine,
    directory: PathBuf,
    fallback_model: Option<PathBuf>,
    language: Option<String>,
) -> Configuration {
    Configuration {
        executable: engine.path.clone(),
        model: directory,
        language,
        prompt: None,
        runtime: Runtime::FastFlowLmWhisper { fallback_model },
        fallbacks: Vec::new(),
        timeout: TRANSCRIPTION_TIMEOUT,
    }
}

fn profile_path() -> Option<PathBuf> {
    Some(preference_file()?.parent()?.join("speech-calibration.json"))
}

#[derive(Default)]
pub(super) struct CalibrationUi {
    picking: Option<Arc<()>>,
    run: Option<Arc<CalibrationRun>>,
    message: String,
    details: bool,
    automatic_attempts: BTreeMap<String, u8>,
    automatic_session_attempts: usize,
    last_manual_test_error: Option<TestIssue>,
}

const AUTOMATIC_CALIBRATION_SESSION_LIMIT: usize = 4;
const AUTOMATIC_CALIBRATION_RETRY_LIMIT: u8 = 2;

impl Drop for CalibrationUi {
    fn drop(&mut self) {
        if let Some(run) = &self.run {
            run.cancelled.store(true, Relaxed);
        }
    }
}

struct CalibrationRun {
    cancelled: AtomicBool,
    tested: AtomicUsize,
    total: usize,
}

struct Outcome {
    successful: usize,
    attempted: usize,
    first_failure: Option<Diagnostic>,
}

enum Diagnostic {
    MissingCues(Family),
    Engine(String),
}

impl Diagnostic {
    fn message(self, locale: Language) -> String {
        match self {
            Self::MissingCues(family) => locale.message(
                "speech-test-missed-bilingual-cues",
                &[("model", family.label().into())],
            ),
            Self::Engine(error) => error,
        }
    }
}

impl ModelGuide {
    pub(crate) fn testing_models(&self) -> bool {
        self.calibration.picking.is_some() || self.calibration.run.is_some()
    }

    pub(crate) fn render_calibration(&self, cx: &mut Context<Reader>) -> impl IntoElement {
        let locale = language(cx);
        let mut panel = div()
            .id("speech-calibration-section")
            .flex()
            .flex_col()
            .gap_2()
            .child(
                div()
                    .id("speech-calibration-heading")
                    .role(Role::Heading)
                    .aria_level(3)
                    .map(crate::typography::group)
                    .child(locale.text("test-transcription-on-this-computer")),
            );
        let captions = &self.calibration;
        if let Some(run) = &captions.run {
            let progress = if run.cancelled.load(Relaxed) {
                locale.text("stopping-model-test").to_owned()
            } else {
                let tested = run.tested.load(Relaxed);
                locale.message(
                    "testing-models-locally-of-finished",
                    &[
                        ("tested", (tested).to_string()),
                        ("value2", (run.total).to_string()),
                    ],
                )
            };
            return panel.child(status(progress)).child(button(
                "speech-calibration-cancel",
                locale.text("cancel-model-test").into(),
                Reader::cancel_speech_calibration,
                cx,
            ));
        }
        panel = panel.child(
            div()
                .text_sm()
                .child(locale.text("use-a-short-wav-clip-with-speech")),
        );
        let Some(scan) = &self.scan else {
            return panel.child(status(locale.text("checking-installed-models").into()));
        };
        let can_test = scan
            .benchmarks
            .for_choices([self.choice, self.final_choice])
            .next()
            .is_some();
        if can_test && captions.picking.is_none() {
            panel = panel.child(button(
                "speech-calibration-start",
                locale.text("choose-wav-and-test-models").into(),
                Reader::choose_calibration_sample,
                cx,
            ));
        } else if captions.picking.is_none() && captions.message.is_empty() {
            panel = panel.child(status(
                locale
                    .text("install-a-compatible-model-and-engine-to")
                    .into(),
            ));
        }
        if !captions.message.is_empty() {
            panel = panel.child(status(captions.message.clone()));
        }
        let mut profiles = BTreeMap::new();
        for target in &scan.benchmarks.targets {
            let Some(profile) = &target.profile else {
                continue;
            };
            let label = (target.model.family.label(), profile.backend.as_str());
            let best = profiles.entry(label).or_insert((target, profile));
            // Present one result per visible model family and engine.
            if final_factor(profile) < final_factor(best.1) {
                *best = (target, profile);
            }
        }
        if !profiles.is_empty() || captions.last_manual_test_error.is_some() {
            panel = panel.child(button(
                "export-device-test-report",
                locale.text("export-computer-test").into(),
                Reader::export_device_test_report,
                cx,
            ));
        }
        if !profiles.is_empty() {
            panel = panel.child(button(
                "speech-calibration-results",
                if captions.details {
                    locale.text("hide-test-results")
                } else {
                    locale.text("view-test-results")
                }
                .into(),
                |reader, cx| {
                    reader.recording.model_guide.calibration.details =
                        !reader.recording.model_guide.calibration.details;
                    cx.notify();
                },
                cx,
            ));
            if captions.details {
                let results =
                    profiles
                        .into_values()
                        .enumerate()
                        .map(|(index, (target, profile))| {
                            let engine =
                                describe_backend(&profile.backend, locale).unwrap_or_default();
                            let model = target.model.family.label();
                            let time = profile.final_seconds;
                            let audio = profile.audio_seconds;
                            let memory = super::size_label(profile.peak_ram_bytes, locale);
                            let label = locale.message(
                                "s-of-audio-in-s-ram",
                                &[
                                    ("model", (model).to_string()),
                                    ("engine", (engine).to_string()),
                                    ("audio", format!("{:.1}", audio)),
                                    ("time", format!("{:.1}", time)),
                                    ("memory", (memory).to_string()),
                                ],
                            );
                            let live = if target.eligible_factor(profile, true).is_some() {
                                locale.text("ready-for-live-captions")
                            } else if target.eligible_factor(profile, false).is_some() {
                                locale.text("for-completed-recordings-and-imports")
                            } else {
                                locale.text("timing-result")
                            };
                            let label = format!("{label}, {live}");
                            div()
                                .id(("speech-calibration-result", index))
                                .role(Role::Group)
                                .aria_label(label.clone())
                                .text_sm()
                                .child(label)
                        });
                panel = panel.children(results);
            }
        }
        panel
    }
}

fn status(label: String) -> impl IntoElement {
    div()
        .id("speech-calibration-status")
        .role(Role::Status)
        .aria_label(label.clone())
        .text_sm()
        .child(label)
}

impl Reader {
    fn export_device_test_report(&mut self, cx: &mut Context<Self>) {
        let locale = language(cx);
        let Some(scan) = self.recording.model_guide.scan.as_ref() else {
            return;
        };
        let results = scan
            .benchmarks
            .targets
            .iter()
            .filter_map(|target| {
                target
                    .profile
                    .as_ref()
                    .map(|profile| (format!("{:?}", target.model.family), profile))
            })
            .collect::<Vec<_>>();
        let issue = self
            .recording
            .model_guide
            .calibration
            .last_manual_test_error;
        if results.is_empty() && issue.is_none() {
            return;
        }
        let report = device_report_json(scan.setup_hardware, &results, issue);
        let selection = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some(locale.text("choose-computer-test-folder").into()),
        });
        cx.spawn(async move |reader, cx| {
            let result = selection.await;
            _ = reader.update(cx, |_, cx| {
                let Ok(Ok(Some(paths))) = result else {
                    return;
                };
                let Some(directory) = paths.into_iter().next() else {
                    return;
                };
                let picked =
                    cx.prompt_for_new_path(&directory, Some("sonafolio-computer-test.json"));
                cx.spawn(async move |reader, cx| {
                    let result = picked.await;
                    _ = reader.update(cx, |reader, cx| {
                        let message = match result {
                            Ok(Ok(Some(path))) => std::fs::write(path, report)
                                .map(|()| language(cx).text("computer-test-saved").to_owned())
                                .unwrap_or_else(|_| {
                                    language(cx).text("computer-test-save-failed").into()
                                }),
                            Ok(Ok(None)) => return,
                            _ => language(cx).text("computer-test-save-failed").into(),
                        };
                        reader.recording.model_guide.calibration.message = message;
                        cx.notify();
                    });
                })
                .detach();
            });
        })
        .detach();
    }

    pub(crate) fn calibrate_speech_if_idle(&mut self, cx: &mut Context<Self>) {
        if self.loading
            || self.recording.model_guide.choice == ModelChoice::AudioOnly
            || (self.recording.model_guide.choice != ModelChoice::Automatic
                && (!self.recording.refine_after_recording
                    || self.recording.model_guide.final_choice != ModelChoice::Automatic))
            || self.recording.busy_with_audio()
            || self.recording.downloading_tools()
            || self.local_setup.installing()
            || self.assistant_testing()
            || self.assistant.generating()
            || self.chat_working()
            || self.notebook_drafting()
        {
            return;
        }
        {
            let calibration = &self.recording.model_guide.calibration;
            if calibration.picking.is_some()
                || calibration.run.is_some()
                || calibration.automatic_session_attempts >= AUTOMATIC_CALIBRATION_SESSION_LIMIT
            {
                return;
            }
        }
        let Some(scan) = self.recording.model_guide.scan.as_ref() else {
            return;
        };
        let guide = &self.recording.model_guide;
        let preferences = ModelPreferences {
            language: guide.language,
            priority: guide.priority,
        };
        let measured = profile_path().map_or_else(BTreeSet::new, |path| {
            calibration::load(&path)
                .into_iter()
                .map(|profile| profile.signature)
                .collect()
        });
        let target = scan
            .benchmarks
            .targets
            .iter()
            .filter(|target| target.profile.is_none())
            .filter(|target| !measured.contains(&target.signature))
            .filter(|target| {
                self.recording
                    .model_guide
                    .calibration
                    .automatic_attempts
                    .get(&target.signature)
                    .copied()
                    .unwrap_or_default()
                    < AUTOMATIC_CALIBRATION_RETRY_LIMIT
            })
            .filter(|target| {
                choose_model(
                    std::slice::from_ref(&target.model),
                    None,
                    preferences,
                    target.hardware,
                )
                .is_some()
            })
            .find(|target| target.is_current(guide.language, &scan.benchmarks.device))
            .cloned();
        let (Some(target), Some(path)) = (target, profile_path()) else {
            return;
        };
        let device = scan.benchmarks.device.clone();
        let speech_language = guide.language;
        let calibration = &mut self.recording.model_guide.calibration;
        let attempts = calibration
            .automatic_attempts
            .entry(target.signature.clone())
            .or_default();
        *attempts = attempts.saturating_add(1);
        calibration.automatic_session_attempts += 1;
        let run = Arc::new(CalibrationRun {
            cancelled: AtomicBool::new(false),
            tested: AtomicUsize::new(0),
            total: 1,
        });
        self.recording.model_guide.calibration.run = Some(Arc::clone(&run));
        cx.notify();
        cx.spawn(async move |reader, cx| {
            let result = cx
                .background_spawn(async move {
                    let sample = bundled_pilot_sample(&run.cancelled)?;
                    run_targets(&sample, vec![target], &device, speech_language, &path, &run)
                })
                .await;
            _ = reader.update(cx, |reader, cx| {
                let locale = language(cx);
                let calibration = &mut reader.recording.model_guide.calibration;
                calibration.run = None;
                if calibration.message.is_empty() {
                    match result {
                        Ok(Outcome {
                            first_failure: Some(issue),
                            ..
                        }) => {
                            calibration.message = issue.message(locale);
                        }
                        Err(error) if error.kind() != io::ErrorKind::Interrupted => {
                            calibration.message = calibration_error(locale, &error);
                        }
                        _ => {}
                    }
                }
                reader.scan_models(cx);
                cx.notify();
            });
        })
        .detach();
    }

    fn may_test_speech(&self) -> bool {
        self.settings_open
            && !self.loading
            && !self.recording.busy_with_audio()
            && !self.recording.downloading_tools()
            && !self.local_setup.installing()
            && !self.assistant_testing()
            && !self.assistant.generating()
            && !self.chat_working()
            && !self.notebook_drafting()
    }

    fn choose_calibration_sample(&mut self, cx: &mut Context<Self>) {
        let locale = language(cx);
        if self.recording.model_guide.testing_models() {
            return;
        }
        if !self.may_test_speech() {
            self.recording.model_guide.calibration.message = locale
                .text("finish-the-current-recording-or-local-task")
                .into();
            cx.notify();
            return;
        }
        let picker = Arc::new(());
        self.recording.model_guide.calibration.picking = Some(Arc::clone(&picker));
        let selection = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some(locale.text("choose-a-wav-with-at-least-five").into()),
        });
        cx.notify();
        cx.spawn(async move |reader, cx| {
            let result = selection.await;
            _ = reader.update(cx, |reader, cx| {
                let calibration = &mut reader.recording.model_guide.calibration;
                if !calibration
                    .picking
                    .as_ref()
                    .is_some_and(|pending| Arc::ptr_eq(pending, &picker))
                {
                    return;
                }
                calibration.picking = None;
                match result {
                    Ok(Ok(Some(paths))) => {
                        if let Some(path) = paths.into_iter().next() {
                            reader.start_speech_calibration(path, cx);
                        }
                    }
                    Ok(Ok(None)) => {}
                    _ => {
                        calibration.message =
                            language(cx).text("could-not-open-the-file-picker").into()
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn start_speech_calibration(&mut self, audio: PathBuf, cx: &mut Context<Self>) {
        if !self.may_test_speech() {
            return;
        }
        let Some(path) = profile_path() else {
            return;
        };
        let guide = &mut self.recording.model_guide;
        let Some(scan) = guide.scan.as_ref() else {
            return;
        };
        let targets = scan
            .benchmarks
            .for_choices([guide.choice, guide.final_choice])
            .cloned()
            .collect::<Vec<_>>();
        if targets.is_empty() {
            return;
        }
        let device = scan.benchmarks.device.clone();
        let speech_language = guide.language;
        let run = Arc::new(CalibrationRun {
            cancelled: AtomicBool::new(false),
            tested: AtomicUsize::new(0),
            total: targets.len(),
        });
        guide.calibration.run = Some(Arc::clone(&run));
        guide.calibration.message.clear();
        cx.notify();
        cx.spawn(async move |reader, cx| {
            let result = cx
                .background_spawn(async move {
                    run_tests(&audio, targets, &device, speech_language, &path, &run)
                })
                .await;
            _ = reader.update(cx, |reader, cx| {
                let locale = language(cx);
                reader
                    .recording
                    .model_guide
                    .calibration
                    .last_manual_test_error = test_issue(&result);
                let message = match result {
                    Ok(result) => {
                        let successful = result.successful;
                        let attempted = result.attempted;
                        let prefix = locale.message(
                            "saved-of-local-tests",
                            &[
                                ("successful", (successful).to_string()),
                                ("attempted", (attempted).to_string()),
                            ],
                        );
                        match result.first_failure {
                            Some(error) => format!("{prefix} {}", error.message(locale)),
                            None => prefix,
                        }
                    }
                    Err(error) if error.kind() == io::ErrorKind::Interrupted => {
                        locale.text("model-test-cancelled").into()
                    }
                    Err(error) => calibration_error(locale, &error),
                };
                let calibration = &mut reader.recording.model_guide.calibration;
                calibration.run = None;
                calibration.message = message;
                reader.scan_models(cx);
                cx.notify();
            });
        })
        .detach();
        cx.spawn(async move |reader, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(300))
                    .await;
                if !reader
                    .update(cx, |reader, cx| {
                        cx.notify();
                        reader.recording.model_guide.calibration.run.is_some()
                    })
                    .unwrap_or(false)
                {
                    break;
                }
            }
        })
        .detach();
    }

    pub(crate) fn cancel_speech_calibration(&mut self, cx: &mut Context<Self>) {
        let calibration = &mut self.recording.model_guide.calibration;
        calibration.picking = None;
        if let Some(run) = &calibration.run {
            run.cancelled.store(true, Relaxed);
            cx.notify();
        }
    }
}

fn calibration_error(locale: Language, error: &io::Error) -> String {
    let issue = error
        .get_ref()
        .and_then(|error| error.downcast_ref::<SampleIssue>());
    if let Some(issue) = issue {
        return locale
            .text(match issue {
                SampleIssue::Format => "choose-a-readable-pcm-or-float-wav",
                SampleIssue::Short => "choose-a-wav-with-at-least-five-2",
                SampleIssue::Silent => "choose-a-wav-with-audible-speech",
            })
            .into();
    }
    locale.message(
        "could-not-test-transcription",
        &[("error", (error).to_string())],
    )
}

#[cfg(test)]
mod device_report_tests {
    use super::*;

    #[test]
    fn report_contains_only_allowlisted_hardware_and_measurements() {
        let profile = Profile {
            signature: "/home/example/private/meeting.flac|secret-model-path".into(),
            backend: "vulkan-private-device-id".into(),
            audio_seconds: 8.0,
            final_seconds: 2.0,
            load_seconds: Some(0.5),
            live_seconds: Some(1.0),
            final_bilingual_coverage: None,
            live_bilingual_coverage: None,
            peak_ram_bytes: 4096,
            peak_gpu_bytes: Some(2048),
            measured_at: 123,
        };
        let json = device_report_json(
            HardwareBudget {
                available_ram: 16_000,
                gpu_budget: Some(8_000),
                cpu_threads: 8,
            },
            &[("Turbo".into(), &profile)],
            test_issue(&Ok(Outcome {
                successful: 1,
                attempted: 2,
                first_failure: Some(Diagnostic::Engine("/home/example/private".into())),
            })),
        );
        assert!(json.contains("\"last_manual_test_error\": \"engine\""));

        assert!(json.contains("\"model_family\": \"Turbo\""));
        assert!(json.contains("\"device_class\": \"other\""));
        assert!(json.contains("\"final_seconds\": 2.0"));
        for forbidden in [
            "/home/example",
            "meeting.flac",
            "secret-model-path",
            "private-device-id",
        ] {
            assert!(!json.contains(forbidden));
        }
    }
}

fn run_tests(
    audio: &Path,
    targets: Vec<Target>,
    device: &str,
    language: LanguagePreference,
    path: &Path,
    run: &CalibrationRun,
) -> io::Result<Outcome> {
    let sample = Sample::from_wav(audio, &run.cancelled)?;
    run_targets(&sample, targets, device, language, path, run)
}

fn run_targets(
    sample: &Sample,
    targets: Vec<Target>,
    device: &str,
    language: LanguagePreference,
    path: &Path,
    run: &CalibrationRun,
) -> io::Result<Outcome> {
    let mut profiles = Vec::new();
    let mut first_failure = None;
    for (index, target) in targets.into_iter().enumerate() {
        if run.cancelled.load(Relaxed) {
            return Err(cancelled());
        }
        let test = {
            let current = || target.is_current(language, device);
            if current() {
                calibration::measure(
                    &target.configuration,
                    sample,
                    target.signature.clone(),
                    &run.cancelled,
                )
                .and_then(|mut profile| {
                    profile.live_bilingual_coverage =
                        match sonafolio_recorder::live_pilot_cue_coverage(
                            &target.configuration,
                            sample,
                            &profile.backend,
                            &run.cancelled,
                        ) {
                            Ok(coverage) => coverage,
                            Err(error) if error.kind() == io::ErrorKind::Interrupted => {
                                return Err(error);
                            }
                            Err(_) => None,
                        };
                    if !current() {
                        return Err(io::Error::other(
                            "Model or engine files changed during the test.",
                        ));
                    }
                    if !target.accepts_backend(&profile.backend) {
                        return Err(io::Error::other(
                            "The selected engine did not run on the chosen hardware.",
                        ));
                    }
                    Ok(profile)
                })
            } else {
                Err(io::Error::other(
                    "Model or engine files changed before the test.",
                ))
            }
        };
        match test {
            Ok(profile) => {
                if profile.final_bilingual_coverage == Some(false)
                    || profile.live_bilingual_coverage == Some(false)
                {
                    first_failure.get_or_insert(Diagnostic::MissingCues(target.model.family));
                }
                profiles.push(profile);
            }
            Err(error) if error.kind() == io::ErrorKind::Interrupted => return Err(error),
            Err(error) => {
                first_failure.get_or_insert_with(|| {
                    Diagnostic::Engine(format!("{}, {error}", target.model.family.label()))
                });
            }
        }
        run.tested.store(index + 1, Relaxed);
    }
    if run.cancelled.load(Relaxed) {
        return Err(cancelled());
    }
    if !profiles.is_empty() {
        calibration::save(path, &profiles)?;
    }
    Ok(Outcome {
        successful: profiles.len(),
        attempted: run.total,
        first_failure,
    })
}

pub(crate) fn bundled_pilot_sample(cancelled: &AtomicBool) -> io::Result<Sample> {
    use rodio::Source;

    let decoder = rodio::Decoder::new(Cursor::new(
        include_bytes!("../../../../assets/sample/pilot.flac").as_slice(),
    ))
    .map_err(|error| {
        io::Error::other(format!(
            "Could not decode bundled calibration audio: {error}"
        ))
    })?;
    let sample_rate = decoder.sample_rate().get();
    let channels = decoder.channels().get();
    let limit = sample_rate as usize * 10 * usize::from(channels);
    let samples = decoder.take(limit).collect::<Vec<_>>();
    Sample::from_pcm(&samples, sample_rate, channels, cancelled).map(Sample::with_pilot_reference)
}

fn cancelled() -> io::Error {
    io::Error::new(io::ErrorKind::Interrupted, "Model test cancelled.")
}

#[cfg(test)]
mod tests {
    use super::*;
    use sonafolio_speech::catalog::catalog_models;

    const HARDWARE: HardwareBudget = HardwareBudget {
        available_ram: 8 * 1024 * 1024 * 1024,
        gpu_budget: None,
        cpu_threads: 8,
    };

    #[test]
    fn bundled_bilingual_pilot_decodes_to_bounded_local_sample() {
        let sample = bundled_pilot_sample(&AtomicBool::new(false)).unwrap();
        assert!((9.0..=10.0).contains(&sample.seconds()));
    }

    fn target(family: Family, final_seconds: f64, live_seconds: f64) -> Target {
        let model = catalog_models(Path::new("models"))
            .into_iter()
            .find(|model| model.family == family)
            .unwrap();
        let engine = Engine {
            path: "test-whisper".into(),
            backend: Compute::Cpu,
        };
        let configuration = whisper_configuration(&engine, model.path.clone(), None);
        Target {
            model,
            configuration,
            engine: Some(engine),
            signature: "test".into(),
            hardware: HARDWARE,
            estimate_fits: true,
            profile: Some(Profile {
                signature: "test".into(),
                backend: "cpu".into(),
                audio_seconds: 10.0,
                final_seconds,
                load_seconds: None,
                live_seconds: Some(live_seconds),
                final_bilingual_coverage: None,
                live_bilingual_coverage: None,
                peak_ram_bytes: 128 * 1024 * 1024,
                peak_gpu_bytes: None,
                measured_at: 1,
            }),
        }
    }

    #[test]
    fn bilingual_omission_blocks_only_the_matching_automatic_workload() {
        let files = tempfile::tempdir().unwrap();
        let mut fast = target(Family::Turbo, 1.0, 0.8);
        fast.model.path = files.path().join("model.bin");
        let engine = fast.engine.as_mut().unwrap();
        engine.path = files.path().join("whisper");
        std::fs::write(&fast.model.path, b"model").unwrap();
        std::fs::write(&engine.path, b"helper").unwrap();
        fast.configuration = whisper_configuration(engine, fast.model.path.clone(), None);
        fast.signature = calibration::signature(&fast.configuration, None, "").unwrap();
        fast.profile.as_mut().unwrap().final_bilingual_coverage = Some(false);
        let mut qualified = target(Family::Small, 2.0, 1.5);
        qualified.profile.as_mut().unwrap().final_bilingual_coverage = Some(true);
        let mut bench = Benchmarks {
            device: String::new(),
            targets: vec![fast, qualified],
        };
        let preference = ModelPreferences {
            language: LanguagePreference::Detect,
            priority: Priority::Speed,
        };
        assert_eq!(
            bench
                .best(None, preference, HARDWARE, false)
                .unwrap()
                .model
                .family,
            Family::Small
        );
        assert_eq!(
            bench
                .best(None, preference, HARDWARE, true)
                .unwrap()
                .model
                .family,
            Family::Turbo
        );
        assert!(
            bench
                .best(Some(Family::Turbo), preference, HARDWARE, false)
                .is_some()
        );
        let detect = LanguagePreference::Detect;
        let fast = &bench.targets[0];
        let engine = fast.engine.as_ref().unwrap();
        assert!(!bench.may_try_automatic_model(&fast.model, detect, false));
        assert!(bench.may_try_automatic_model(&fast.model, detect, true));
        assert!(bench.rejected_automatic_engine(&fast.model.path, engine, detect, false));
        assert!(!bench.rejected_automatic_engine(&fast.model.path, engine, detect, true));
        let alternate = Engine {
            path: engine.path.clone(),
            backend: Compute::Metal,
        };
        assert!(!bench.rejected_automatic_engine(&fast.model.path, &alternate, detect, false));
        bench.targets[0].profile.as_mut().unwrap().live_seconds = Some(8.0);
        let fast = &bench.targets[0];
        let engine = fast.engine.as_ref().unwrap();
        assert!(bench.rejected_automatic_engine(&fast.model.path, engine, detect, true));
        std::fs::write(&engine.path, b"replaced helper").unwrap();
        assert!(!bench.rejected_automatic_engine(&fast.model.path, engine, detect, false));
        assert!(!bench.rejected_automatic_engine(&fast.model.path, engine, detect, true));
    }

    #[test]
    fn detail_speed_and_live_require_different_measurements() {
        let bench = Benchmarks {
            device: String::new(),
            targets: vec![
                target(Family::Base, 1.0, 0.6),
                target(Family::Turbo, 2.0, 3.0),
            ],
        };
        let detail = ModelPreferences {
            language: LanguagePreference::FRENCH,
            priority: Priority::Detail,
        };
        assert_eq!(
            bench
                .best(None, detail, HARDWARE, false)
                .unwrap()
                .model
                .family,
            Family::Turbo
        );
        assert_eq!(
            bench
                .best(None, detail, HARDWARE, true)
                .unwrap()
                .model
                .family,
            Family::Base
        );
        assert!(
            bench
                .best(Some(Family::Turbo), detail, HARDWARE, true)
                .is_none()
        );
        let speed = ModelPreferences {
            priority: Priority::Speed,
            ..detail
        };
        assert_eq!(
            bench
                .best(None, speed, HARDWARE, false)
                .unwrap()
                .model
                .family,
            Family::Base
        );
    }

    #[test]
    fn memory_backend_and_language_remain_constraints() {
        let mut bad = target(Family::Turbo, 0.25, 0.1);
        bad.profile.as_mut().unwrap().backend = "vulkan".into();
        let mut oversized = target(Family::Small, 0.5, 0.2);
        oversized.profile.as_mut().unwrap().peak_ram_bytes = HARDWARE.available_ram;
        let mut untested = target(Family::Base, 1.0, 0.8);
        untested.profile = None;
        untested.estimate_fits = false;
        let mut french_only = target(Family::Small, 1.0, 1.0);
        french_only
            .profile
            .as_mut()
            .unwrap()
            .final_bilingual_coverage = Some(false);
        let bench = Benchmarks {
            device: String::new(),
            targets: vec![bad, oversized, untested, french_only],
        };
        let detect = ModelPreferences {
            language: LanguagePreference::Detect,
            priority: Priority::Speed,
        };
        assert!(bench.best(None, detect, HARDWARE, false).is_none());
        let french = ModelPreferences {
            language: LanguagePreference::FRENCH,
            ..detect
        };
        assert_eq!(
            bench
                .best(None, french, HARDWARE, false)
                .unwrap()
                .model
                .family,
            Family::Small
        );
    }

    fn vulkan_target(family: Family, final_seconds: f64, live_seconds: f64) -> Target {
        let mut gpu = target(family, final_seconds, live_seconds);
        let engine = Engine {
            path: "test-whisper-vulkan".into(),
            backend: Compute::Vulkan,
        };
        gpu.configuration = whisper_configuration(&engine, gpu.model.path.clone(), None);
        gpu.engine = Some(engine);
        let profile = gpu.profile.as_mut().unwrap();
        profile.backend = "vulkan".into();
        profile.peak_gpu_bytes = Some(1024 * 1024 * 1024);
        gpu.hardware.gpu_budget = Some(8 * 1024 * 1024 * 1024);
        gpu
    }

    #[test]
    fn offline_speech_prefers_gpu_even_when_cpu_is_faster_and_honors_pinned_family() {
        let preferences = ModelPreferences {
            language: LanguagePreference::FRENCH,
            priority: Priority::Speed,
        };
        for (pinned, gpu_family, gpu_seconds, expected) in [
            (None, Family::Base, 10.0, Compute::Vulkan),
            (Some(Family::Base), Family::Base, 10.0, Compute::Vulkan),
            (None, Family::Turbo, 1.8, Compute::Vulkan),
            (Some(Family::Base), Family::Turbo, 1.8, Compute::Cpu),
        ] {
            let bench = Benchmarks {
                device: String::new(),
                targets: vec![
                    target(Family::Base, 1.0, 1.0),
                    vulkan_target(gpu_family, gpu_seconds, gpu_seconds),
                ],
            };
            let selected = bench.best(pinned, preferences, HARDWARE, false).unwrap();
            assert_eq!(selected.engine.as_ref().unwrap().backend, expected);
        }
    }

    #[test]
    fn live_speech_reserves_cpu_headroom_when_offload_meets_the_deadline() {
        let preference = ModelPreferences {
            language: LanguagePreference::FRENCH,
            priority: Priority::Speed,
        };
        let mut bench = Benchmarks {
            device: String::new(),
            targets: vec![
                target(Family::Base, 1.0, 0.6),
                vulkan_target(Family::Base, 2.1, 2.0),
            ],
        };
        let backend = |bench: &Benchmarks, live| {
            bench
                .best(None, preference, HARDWARE, live)
                .unwrap()
                .engine
                .as_ref()
                .unwrap()
                .backend
        };
        assert_eq!(backend(&bench, false), Compute::Vulkan);
        assert_eq!(backend(&bench, true), Compute::Vulkan);
        bench.targets[1].profile.as_mut().unwrap().live_seconds = Some(3.0);
        assert_eq!(backend(&bench, true), Compute::Cpu);
    }

    #[test]
    fn complete_known_routes_distinguish_memory_from_live_performance_shortfalls() {
        let mut bench = Benchmarks {
            device: String::new(),
            targets: vec![target(Family::Base, 1.0, 3.0)],
        };
        let shortfall = |bench: &Benchmarks, choice, live| {
            bench.hardware_shortfall(choice, LanguagePreference::FRENCH, live)
        };
        let automatic = ModelChoice::Automatic;
        assert_eq!(
            shortfall(&bench, automatic, true),
            Some(HardwareShortfall::Live)
        );
        assert_eq!(shortfall(&bench, automatic, false), None);
        assert_eq!(shortfall(&bench, ModelChoice::AudioOnly, true), None);
        assert_eq!(
            shortfall(&bench, ModelChoice::Family(Family::Small), true),
            None
        );
        bench.targets.push(vulkan_target(Family::Base, 1.0, 1.0));
        assert_eq!(shortfall(&bench, automatic, true), None);
        bench.targets[1].profile = None;
        assert_eq!(shortfall(&bench, automatic, true), None);
        let mut oversized = target(Family::Small, 1.0, 1.0);
        oversized.profile.as_mut().unwrap().peak_ram_bytes = HARDWARE.available_ram;
        bench.targets[1] = oversized;
        assert_eq!(
            shortfall(&bench, automatic, true),
            Some(HardwareShortfall::Live)
        );
        assert_eq!(shortfall(&bench, automatic, false), None);
        bench.targets[0].profile.as_mut().unwrap().live_seconds = None;
        assert_eq!(shortfall(&bench, automatic, true), None);
        bench.targets[0].profile.as_mut().unwrap().peak_ram_bytes = HARDWARE.available_ram;
        assert_eq!(
            shortfall(&bench, automatic, true),
            Some(HardwareShortfall::Memory)
        );
        assert_eq!(
            shortfall(&bench, automatic, false),
            Some(HardwareShortfall::Memory)
        );
        bench.targets.pop();
        assert_eq!(
            shortfall(&bench, automatic, true),
            Some(HardwareShortfall::Memory)
        );
    }

    #[test]
    fn slower_npu_wins_against_gpu_for_the_same_qualified_openvino_artifact() {
        let make_target = |device, compute: Compute, final_seconds| {
            let mut candidate = target(Family::Base, final_seconds, 1.0);
            candidate.configuration.runtime = Runtime::WhisperOpenVino { device };
            candidate.engine.as_mut().unwrap().backend = compute;
            candidate.profile.as_mut().unwrap().backend = device.backend().into();
            // Windows excludes GPU measurements without a known memory budget.
            candidate.hardware.gpu_budget = Some(8 * 1024 * 1024 * 1024);
            candidate
        };
        let bench = Benchmarks {
            device: String::new(),
            targets: vec![
                make_target(
                    sonafolio_speech::OpenVinoDevice::Gpu,
                    Compute::OpenVinoGpu,
                    1.0,
                ),
                make_target(
                    sonafolio_speech::OpenVinoDevice::Npu,
                    Compute::OpenVinoNpu,
                    5.0,
                ),
            ],
        };
        let preference = ModelPreferences {
            language: LanguagePreference::FRENCH,
            priority: Priority::Balanced,
        };
        let mut live = Benchmarks {
            device: String::new(),
            targets: vec![target(Family::Base, 0.1, 0.1)],
        };
        live.targets.extend(bench.targets.iter().cloned());
        for expected in ["npu", "openvino-gpu", "cpu"] {
            let selected = live.best(None, preference, HARDWARE, true).unwrap();
            assert_eq!(selected.measured_backend(), Some(expected));
            live.targets.pop();
        }
        let selected = bench.best(None, preference, HARDWARE, false).unwrap();
        assert_eq!(selected.measured_backend(), Some("npu"));

        let cpu = target(Family::Base, 1.0, 1.0);
        let bench = Benchmarks {
            device: String::new(),
            targets: vec![cpu, bench.targets[1].clone()],
        };
        assert_eq!(
            bench
                .best(None, preference, HARDWARE, false)
                .unwrap()
                .measured_backend(),
            Some("npu")
        );
        assert_eq!(
            bench
                .best(Some(Family::Base), preference, HARDWARE, false)
                .unwrap()
                .measured_backend(),
            Some("npu")
        );
        let bench = Benchmarks {
            device: String::new(),
            targets: vec![
                vulkan_target(Family::Base, 1.0, 1.0),
                bench.targets[1].clone(),
            ],
        };
        assert_eq!(
            bench
                .best(
                    None,
                    ModelPreferences {
                        priority: Priority::Speed,
                        ..preference
                    },
                    HARDWARE,
                    false,
                )
                .unwrap()
                .measured_backend(),
            Some("npu")
        );
    }

    #[test]
    fn native_fastflowlm_can_be_calibrated_without_ggml_weights() {
        let fixture = tempfile::tempdir().unwrap();
        let executable = fixture.path().join("flm");
        std::fs::write(&executable, b"runtime").unwrap();
        std::fs::write(fixture.path().join("model.q4nx"), b"weights").unwrap();
        let benchmarks = Benchmarks::discover(
            &[],
            Inputs {
                engines: vec![Engine {
                    path: executable,
                    backend: Compute::FastFlowLmNpu,
                }],
                fastflowlm_model: Some(fixture.path().to_owned()),
                drivers: String::new(),
            },
            "test XDNA2 device".into(),
            HARDWARE,
            LanguagePreference::Detect,
        );
        assert_eq!(benchmarks.targets.len(), 1);
        let target = &benchmarks.targets[0];
        assert_eq!(target.model.family, Family::Turbo);
        assert!(matches!(
            target.configuration.runtime,
            Runtime::FastFlowLmWhisper {
                fallback_model: None
            }
        ));
    }

    #[test]
    fn opaque_core_ml_placement_does_not_outrank_a_confirmed_gpu() {
        let mut coreml = target(Family::Base, 1.0, 1.0);
        coreml.engine.as_mut().unwrap().backend = Compute::CoreMl;
        coreml.profile.as_mut().unwrap().backend = "coreml".into();
        coreml.hardware.gpu_budget = Some(HARDWARE.available_ram);
        let mut bench = Benchmarks {
            device: String::new(),
            targets: vec![
                target(Family::Base, 1.04, 1.04),
                coreml,
                vulkan_target(Family::Base, 1.25, 1.25),
            ],
        };
        let preferences = ModelPreferences {
            language: LanguagePreference::FRENCH,
            priority: Priority::Speed,
        };
        let selected = bench.best(None, preferences, HARDWARE, false).unwrap();
        assert_eq!(selected.engine.as_ref().unwrap().backend, Compute::Vulkan);
        bench.targets.pop();
        let selected = bench.best(None, preferences, HARDWARE, false).unwrap();
        assert_eq!(selected.engine.as_ref().unwrap().backend, Compute::CoreMl);
    }

    #[test]
    fn measured_cpu_remains_available_before_vulkan_calibration() {
        let cpu = target(Family::Base, 0.1, 0.1);
        let mut vulkan = vulkan_target(Family::Base, 1.0, 1.0);
        vulkan.profile = None;

        let bench = Benchmarks {
            device: String::new(),
            targets: vec![cpu, vulkan],
        };
        let preferences = ModelPreferences {
            language: LanguagePreference::FRENCH,
            priority: Priority::Speed,
        };
        let selected = bench.best(None, preferences, HARDWARE, false).unwrap();
        assert_eq!(selected.engine.as_ref().unwrap().backend, Compute::Cpu);
    }

    #[test]
    fn detail_prefers_qualified_npu_and_falls_back_to_gpu_for_live() {
        let mut npu = target(Family::Base, 0.5, 0.2);
        npu.configuration.runtime = Runtime::WhisperOpenVino {
            device: sonafolio_speech::OpenVinoDevice::Npu,
        };
        npu.engine.as_mut().unwrap().backend = Compute::OpenVinoNpu;
        npu.profile.as_mut().unwrap().backend = "npu".into();
        let mut bench = Benchmarks {
            device: String::new(),
            targets: vec![npu, vulkan_target(Family::Turbo, 1.0, 0.5)],
        };
        let preferences = ModelPreferences {
            language: LanguagePreference::FRENCH,
            priority: Priority::Detail,
        };
        assert_eq!(
            bench
                .best(None, preferences, HARDWARE, false)
                .unwrap()
                .model
                .family,
            Family::Base
        );
        bench.targets[0].profile.as_mut().unwrap().live_seconds = Some(3.0);
        assert_eq!(
            bench
                .best(None, preferences, HARDWARE, true)
                .unwrap()
                .model
                .family,
            Family::Turbo
        );
    }
}
