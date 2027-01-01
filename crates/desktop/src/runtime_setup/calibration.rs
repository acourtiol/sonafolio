use super::{
    AssistantTask, InstalledEngine, LocalSetup, assistant_memory, assistant_runtime, backend_label,
    device_priority, managed_embedding_engine, preference_file, size_label, valid,
};
use crate::{
    Reader,
    appearance::{Language, language},
    assistant::assistant_error,
    button,
};
use gpui::{AnyElement, Context, Role, div, prelude::*};
use serde::{Deserialize, Serialize};
use sonafolio_assistant::{
    SummaryError, SummaryRuntime,
    calibration::{CONTEXT, Measurement, SEARCH_CONTEXT, Task, measure, verify_model},
};
use sonafolio_speech::{
    calibration::local_engine_signature,
    catalog::{AssistantModel, EmbeddingModel},
    managed_runtime::Compute,
};
use std::{
    collections::HashSet,
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering::Relaxed},
    },
    time::Duration,
};

const MAX_PROFILES: usize = 96;
const MAX_BYTES: u64 = 128 * 1024;
const MAX_AUTOMATIC_TRIALS: usize = 8;

#[derive(Default)]
pub(super) struct Benchmarks {
    targets: Vec<Target>,
    profiles: Vec<Profile>,
}

struct Target {
    engine: Compute,
    model: BenchmarkModel,
    signature: String,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum BenchmarkModel {
    Generation(AssistantModel),
    Search(EmbeddingModel),
}

impl BenchmarkModel {
    fn label(self) -> &'static str {
        match self {
            Self::Generation(model) => model.label(),
            Self::Search(model) => model.label(),
        }
    }

    fn tasks(self) -> &'static [Task] {
        match self {
            Self::Generation(_) => &Task::GENERATION,
            Self::Search(_) => &[Task::Search],
        }
    }
}

#[derive(Deserialize, Serialize)]
struct Profile {
    signature: String,
    measurement: Measurement,
}

#[derive(Deserialize, Serialize)]
struct Store {
    version: u8,
    profiles: Vec<Profile>,
}

impl Benchmarks {
    pub(super) fn scan(
        system: &mut sysinfo::System,
        device: &str,
        engines: &[(Compute, PathBuf)],
        models: &[(AssistantModel, PathBuf)],
        search_models: &[(EmbeddingModel, PathBuf)],
    ) -> Self {
        let mut benchmarks = Self::default();
        if engines.is_empty() || (models.is_empty() && search_models.is_empty()) {
            return benchmarks;
        }
        system.refresh_cpu_list(sysinfo::CpuRefreshKind::everything());
        let cpu = system.cpus().first().map_or("", |cpu| cpu.brand());
        let kernel = sysinfo::System::kernel_version().unwrap_or_default();
        let hardware = format!(
            "{}-{}|{kernel}|{cpu}|{}|{}|{device}",
            std::env::consts::OS,
            std::env::consts::ARCH,
            system.cpus().len(),
            system.total_memory()
        );
        for (engine, executable) in engines {
            for (model, path) in models {
                let signature_input = format!(
                    "assistant-v2|{hardware}|{}|{CONTEXT}|{}",
                    engine.as_str(),
                    model.sha256()
                );
                if let Ok(signature) = local_engine_signature(executable, path, &signature_input) {
                    benchmarks.targets.push(Target {
                        engine: *engine,
                        model: BenchmarkModel::Generation(*model),
                        signature,
                    });
                }
            }
        }
        let cpu_reference = managed_embedding_engine(engines);
        let search_engines = engines
            .iter()
            .filter(|(backend, path)| *backend != Compute::Cpu && super::embedding_engine(path))
            .map(|(backend, path)| (*backend, path.as_path()))
            .chain(cpu_reference.map(|path| (Compute::Cpu, path)));
        for (engine, executable) in search_engines {
            for (model, path) in search_models {
                let signature_input = format!(
                    "search-v2|{hardware}|{}|{SEARCH_CONTEXT}|{}",
                    engine.as_str(),
                    model.sha256()
                );
                if let Some(cpu) = cpu_reference
                    && let Ok(reference) = local_engine_signature(cpu, path, &signature_input)
                    && let Ok(signature) = local_engine_signature(executable, path, &reference)
                {
                    benchmarks.targets.push(Target {
                        engine,
                        model: BenchmarkModel::Search(*model),
                        signature,
                    });
                }
            }
        }
        if let Some(path) = profile_path() {
            benchmarks.profiles = load(&path);
        }
        benchmarks
    }

    fn signature(&self, engine: Compute, model: BenchmarkModel) -> Option<&str> {
        self.targets
            .iter()
            .find(|target| target.engine == engine && target.model == model)
            .map(|target| target.signature.as_str())
    }

    fn measurement(&self, signature: &str, task: Task) -> Option<&Measurement> {
        self.profiles
            .iter()
            .rev()
            .find(|profile| profile.signature == signature && profile.measurement.task == task)
            .map(|profile| &profile.measurement)
    }

    fn generation_complete(&self, engine: Compute, model: AssistantModel, signature: &str) -> bool {
        Task::GENERATION.iter().all(|task| {
            self.measurement(signature, *task)
                .is_some_and(|result| result.backend == engine.as_str())
        }) && self.signature(engine, BenchmarkModel::Generation(model)) == Some(signature)
    }

    pub(super) fn generation_ms(
        &self,
        engine: Compute,
        model: AssistantModel,
        task: AssistantTask,
        memory_budget: u64,
    ) -> Option<u64> {
        let result = self.result(
            engine,
            BenchmarkModel::Generation(model),
            generation_task(task),
        )?;
        let estimate = assistant_memory(model.bytes());
        let memory = if engine == Compute::Cpu {
            estimate.max(result.peak_process_bytes.unwrap_or(0))
        } else {
            result
                .peak_gpu_bytes
                .max(result.gpu_buffer_bytes)
                .filter(|bytes| *bytes > 0)
                .unwrap_or(estimate)
        };
        (memory <= memory_budget).then(|| {
            result
                .inference_ms
                .saturating_add(result.load_ms.unwrap_or(0))
        })
    }

    pub(super) fn has_generation(
        &self,
        engine: Compute,
        model: AssistantModel,
        task: AssistantTask,
    ) -> bool {
        self.signature(engine, BenchmarkModel::Generation(model))
            .and_then(|signature| self.measurement(signature, generation_task(task)))
            .is_some()
    }

    pub(super) fn search_ms(&self, engine: Compute, model: EmbeddingModel) -> Option<u64> {
        self.result(engine, BenchmarkModel::Search(model), Task::Search)
            .map(|result| result.inference_ms)
    }

    pub(super) fn preferred_engine<'a>(
        &self,
        engines: impl Iterator<Item = InstalledEngine<'a>>,
        duration: impl Fn(Compute) -> Option<u64>,
    ) -> Option<(InstalledEngine<'a>, u64)> {
        engines
            .filter_map(|engine| Some((engine, duration(engine.0)?)))
            .min_by_key(|((engine, _), elapsed)| (device_priority(*engine), *elapsed))
    }

    fn result(&self, engine: Compute, model: BenchmarkModel, task: Task) -> Option<&Measurement> {
        let result = self.measurement(self.signature(engine, model)?, task)?;
        (result.backend == engine.as_str()).then_some(result)
    }
}

pub(super) fn generation_task(task: AssistantTask) -> Task {
    match task {
        AssistantTask::Question => Task::Question,
        AssistantTask::Summary => Task::Summary,
    }
}

pub(super) fn order_measured<T: Copy, K: Ord>(models: &mut [T], key: impl Fn(T) -> Option<K>) {
    let (positions, mut measured): (Vec<_>, Vec<_>) = models
        .iter()
        .copied()
        .enumerate()
        .filter_map(|(index, model)| Some((index, (key(model)?, model))))
        .unzip();
    measured.sort_by(|(left, _), (right, _)| left.cmp(right));
    // A missing benchmark retains the hardware-based position for that model.
    for (position, (_, model)) in positions.into_iter().zip(measured) {
        models[position] = model;
    }
}

fn profile_path() -> Option<PathBuf> {
    Some(
        preference_file()?
            .parent()?
            .join("assistant-calibration.json"),
    )
}

fn load(path: &Path) -> Vec<Profile> {
    let Ok(file) = File::open(path) else {
        return Vec::new();
    };
    let mut bytes = Vec::new();
    if file.take(MAX_BYTES + 1).read_to_end(&mut bytes).is_err() || bytes.len() as u64 > MAX_BYTES {
        return Vec::new();
    }
    let Ok(store) = serde_json::from_slice::<Store>(&bytes) else {
        return Vec::new();
    };
    if store.version == 1 && store.profiles.len() <= MAX_PROFILES {
        store.profiles
    } else {
        Vec::new()
    }
}

fn save(path: &Path, signature: &str, measurement: &Measurement) -> io::Result<()> {
    let parent = path
        .parent()
        .ok_or_else(|| io::Error::other("Missing model test folder."))?;
    fs::create_dir_all(parent)?;
    let lock = OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(path.with_extension("lock"))?;
    lock.lock()?;
    let mut profiles = load(path);
    profiles
        .retain(|entry| entry.signature != signature || entry.measurement.task != measurement.task);
    if profiles.len() >= MAX_PROFILES {
        profiles.remove(0);
    }
    profiles.push(Profile {
        signature: signature.to_owned(),
        measurement: measurement.clone(),
    });
    let mut staged = tempfile::NamedTempFile::new_in(parent)?;
    serde_json::to_writer(
        &mut staged,
        &Store {
            version: 1,
            profiles,
        },
    )
    .map_err(io::Error::other)?;
    staged.write_all(b"\n")?;
    staged.as_file().sync_all()?;
    staged.persist(path).map_err(|error| error.error)?;
    Ok(())
}

#[derive(Default)]
pub(super) struct State {
    run: Option<Arc<Run>>,
    message: String,
    automatic_attempts: HashSet<String>,
}

impl State {
    fn reserve_automatic_signature(&mut self, signature: &str) -> bool {
        if self.automatic_attempts.len() >= MAX_AUTOMATIC_TRIALS
            || self.automatic_attempts.contains(signature)
        {
            return false;
        }
        self.automatic_attempts.insert(signature.to_owned());
        true
    }
}

struct AutomaticCandidate {
    engine: Compute,
    executable: PathBuf,
    cpu_reference: Option<PathBuf>,
    model: PathBuf,
    signature: String,
}

fn automatic_calibration_model(setup: &LocalSetup) -> Option<AssistantModel> {
    setup.model_order().first().copied()
}

fn automatic_backend_calibration_allowed(setup: &LocalSetup) -> bool {
    setup.compute == Compute::Automatic
        && !setup.custom.executable.as_deref().is_some_and(valid)
        && !setup.onboarding_active
}

impl Drop for State {
    fn drop(&mut self) {
        if let Some(run) = &self.run {
            run.cancelled.store(true, Relaxed);
        }
    }
}

struct Run {
    model: BenchmarkModel,
    cancelled: AtomicBool,
    phase: AtomicUsize,
}

impl LocalSetup {
    fn calibration_engines(&self, model: BenchmarkModel) -> Vec<InstalledEngine<'_>> {
        match model {
            BenchmarkModel::Generation(_) => self.engine().into_iter().collect(),
            BenchmarkModel::Search(choice) => self.embedding_candidates(choice).collect(),
        }
    }

    fn calibration_weights(&self, model: BenchmarkModel) -> Option<&Path> {
        let weights = match model {
            BenchmarkModel::Generation(choice) => self
                .inventory
                .models
                .iter()
                .find(|(model, _)| *model == choice)
                .map(|(_, weights)| weights),
            BenchmarkModel::Search(choice) => self
                .inventory
                .embedding_models
                .iter()
                .find(|(model, _)| *model == choice)
                .map(|(_, weights)| weights),
        };
        weights.map(PathBuf::as_path)
    }
}

impl Reader {
    pub(crate) fn assistant_testing(&self) -> bool {
        self.local_setup.calibration.run.is_some()
    }

    fn can_test_models(&self) -> bool {
        self.settings_open
            && !self.loading
            && !self.recording.busy_with_audio()
            && !self.recording.downloading_tools()
            && !self.recording.model_guide.testing_models()
            && !self.local_setup.installing()
            && !self.local_setup.scanning()
            && !self.assistant.generating()
            && !self.chat_working()
            && !self.notebook_drafting()
            && !self.assistant_testing()
    }

    fn automatic_calibration_environment_idle(&self) -> bool {
        !self.loading
            && !self.recording.busy_with_audio()
            && !self.recording.downloading_tools()
            && !self.recording.model_guide.testing_models()
            && !self.local_setup.installing()
            && !self.local_setup.scanning()
            && !self.assistant.generating()
            && !self.chat_working()
            && !self.notebook_drafting()
    }

    /// Run once from the idle recommended-setup scheduler after setup and runtime updates.
    /// Only Automatic backend selection is eligible; an explicitly selected model is retained.
    pub(crate) fn calibrate_assistant_if_idle(&mut self, cx: &mut Context<Self>) {
        if !self.assistant.enabled
            || !self.automatic_calibration_environment_idle()
            || self.assistant_testing()
            || !automatic_backend_calibration_allowed(&self.local_setup)
        {
            return;
        }
        let setup = &self.local_setup;
        let model = automatic_calibration_model(setup);
        let Some(model) = model else { return };
        let Some((_, model_path)) = setup
            .inventory
            .models
            .iter()
            .find(|(installed, path)| *installed == model && path.is_file())
        else {
            return;
        };
        let model_path = model_path.clone();
        let required = assistant_memory(model.bytes());
        let mut candidates = Vec::new();
        for (engine, executable) in setup.automatic_engines() {
            if required > setup.engine_budget(engine) {
                continue;
            }
            let benchmark_model = BenchmarkModel::Generation(model);
            let Some(signature) = setup
                .inventory
                .benchmarks
                .signature(engine, benchmark_model)
                .map(str::to_owned)
            else {
                continue;
            };
            if setup
                .inventory
                .benchmarks
                .generation_complete(engine, model, &signature)
            {
                continue;
            }
            candidates.push(AutomaticCandidate {
                engine,
                executable: executable.to_owned(),
                cpu_reference: None,
                model: model_path.clone(),
                signature,
            });
        }
        if candidates.is_empty() {
            return;
        }
        let Some(store) = profile_path() else { return };
        candidates.retain(|candidate| {
            self.local_setup
                .calibration
                .reserve_automatic_signature(&candidate.signature)
        });
        if candidates.is_empty() {
            return;
        }
        let total = candidates.len() * Task::GENERATION.len();
        let run = Arc::new(Run {
            model: BenchmarkModel::Generation(model),
            cancelled: AtomicBool::new(false),
            phase: AtomicUsize::new(0),
        });
        self.local_setup.calibration.run = Some(Arc::clone(&run));
        self.local_setup.calibration.message.clear();
        cx.notify();
        let monitor_run = Arc::clone(&run);
        cx.spawn(async move |reader, cx| {
            let worker_run = Arc::clone(&run);
            let result = cx
                .background_spawn(async move { test_candidates(candidates, &store, &worker_run) })
                .await;
            _ = reader.update(cx, |reader, cx| {
                let locale = language(cx);
                reader.local_setup.calibration.run = None;
                reader.local_setup.calibration.message = match result {
                    Ok((tested, failure)) => {
                        let summary = locale.message(
                            "saved-of-automatic-assistant-measurements",
                            &[
                                ("tested", (tested).to_string()),
                                ("total", (total).to_string()),
                            ],
                        );
                        match failure {
                            Some(error) => format!("{summary} {}", assistant_error(&error, locale)),
                            None => summary,
                        }
                    }
                    Err(SummaryError::Cancelled) => {
                        locale.text("automatic-assistant-calibration-paused").into()
                    }
                    Err(error) => assistant_error(&error, locale),
                };
                reader.refresh_local_setup(cx);
                cx.notify();
            });
        })
        .detach();
        cx.spawn(async move |reader, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(250))
                    .await;
                let running = reader
                    .update(cx, |reader, cx| {
                        if let Some(active) = &reader.local_setup.calibration.run
                            && Arc::ptr_eq(active, &monitor_run)
                        {
                            if !reader.automatic_calibration_environment_idle() {
                                monitor_run.cancelled.store(true, Relaxed);
                            }
                            cx.notify();
                            true
                        } else {
                            false
                        }
                    })
                    .unwrap_or(false);
                if !running {
                    break;
                }
            }
        })
        .detach();
    }

    pub(crate) fn render_assistant_calibration(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let mut panel = div().flex().flex_col().gap_2();
        let locale = language(cx);
        let setup = &self.local_setup;
        let state = &setup.calibration;
        if let Some(run) = &state.run {
            let phase = if run.cancelled.load(Relaxed) {
                locale.text("cancelling-model-test")
            } else {
                match run.phase.load(Relaxed) {
                    1 => locale.text("testing-questions"),
                    2 => locale.text("testing-summaries"),
                    3 => locale.text("testing-search"),
                    _ => locale.text("verifying-the-model"),
                }
            };
            let text = format!("{}, {phase}", run.model.label());
            return panel
                .child(
                    div()
                        .id("assistant-model-test-status")
                        .role(Role::Status)
                        .aria_label(text.clone())
                        .child(text),
                )
                .child(div().flex().child(button(
                    "cancel-assistant-model-test",
                    locale.text("calibration-cancel-model-test").into(),
                    Reader::cancel_assistant_calibration,
                    cx,
                )));
        }
        if !state.message.is_empty() {
            panel = panel.child(
                div()
                    .id("assistant-model-test-result")
                    .role(Role::Status)
                    .aria_label(state.message.clone())
                    .child(state.message.clone()),
            );
        }
        if self.assistant.enabled
            && let Some((engine, _)) = setup.engine()
        {
            let backend = backend_label(engine, locale);
            let title = locale.message(
                "test-assistant-models-on-this-computer",
                &[("backend", (backend).to_string())],
            );
            panel = panel.children(self.calibration_group(
                "assistant-model-tests",
                title,
                AssistantModel::ALL.map(BenchmarkModel::Generation),
                cx,
            ));
        }
        if setup.semantic_enabled() && setup.managed_embeddings() {
            let title = locale.text("test-search-models-on-this-computer");
            panel = panel.children(self.calibration_group(
                "search-model-tests",
                title.to_owned(),
                EmbeddingModel::ALL.map(BenchmarkModel::Search),
                cx,
            ));
        }
        panel
    }

    fn calibration_group(
        &self,
        id: &'static str,
        title: String,
        models: impl IntoIterator<Item = BenchmarkModel>,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let locale = language(cx);
        let tests = &self.local_setup.inventory.benchmarks;
        let can_test = self.can_test_models();
        let mut rows = Vec::new();
        for (index, model) in models.into_iter().enumerate() {
            let signatures: Vec<_> = self
                .local_setup
                .calibration_engines(model)
                .into_iter()
                .filter_map(|(engine, _)| Some((engine, tests.signature(engine, model)?)))
                .collect();
            if signatures.is_empty() {
                continue;
            }
            let name = model.label();
            let mut row = div()
                .id((id, index))
                .flex()
                .flex_wrap()
                .items_center()
                .gap_2();
            if can_test {
                row = row.child(button(
                    "test-local-model",
                    locale.message("test", &[("name", (name).to_string())]),
                    move |reader, cx| reader.start_assistant_calibration(model, cx),
                    cx,
                ));
            }
            for (engine, signature) in signatures {
                for &task in model.tasks() {
                    if let Some(result) = tests.measurement(signature, task) {
                        let text = describe(result, locale);
                        row = row.child(
                            div()
                                .id((engine.as_str(), task as usize))
                                .role(Role::Status)
                                .aria_label(text.clone())
                                .text_sm()
                                .child(text),
                        );
                    }
                }
            }
            rows.push(row);
        }
        (!rows.is_empty()).then(|| {
            div()
                .flex()
                .flex_col()
                .gap_2()
                .child(
                    div()
                        .id(id)
                        .role(Role::Heading)
                        .aria_level(3)
                        .map(crate::typography::group)
                        .aria_label(title.clone())
                        .child(title),
                )
                .children(rows)
                .into_any_element()
        })
    }

    fn start_assistant_calibration(&mut self, model: BenchmarkModel, cx: &mut Context<Self>) {
        let enabled = match model {
            BenchmarkModel::Generation(_) => self.assistant.enabled,
            BenchmarkModel::Search(_) => self.local_setup.semantic_enabled(),
        };
        if !enabled || !self.can_test_models() {
            return;
        }
        let setup = &self.local_setup;
        let Some(model_path) = setup.calibration_weights(model) else {
            return;
        };
        let candidates: Vec<_> = setup
            .calibration_engines(model)
            .into_iter()
            .filter_map(|(engine, executable)| {
                Some(AutomaticCandidate {
                    engine,
                    executable: executable.to_owned(),
                    cpu_reference: match model {
                        BenchmarkModel::Generation(_) => None,
                        BenchmarkModel::Search(_) => setup.embedding_engine().map(Path::to_owned),
                    },
                    model: model_path.to_owned(),
                    signature: setup
                        .inventory
                        .benchmarks
                        .signature(engine, model)?
                        .to_owned(),
                })
            })
            .collect();
        if candidates.is_empty() {
            return;
        }
        let Some(store) = profile_path() else { return };
        let total = model.tasks().len() * candidates.len();
        let run = Arc::new(Run {
            model,
            cancelled: AtomicBool::new(false),
            phase: AtomicUsize::new(0),
        });
        self.stop_related_search(cx);
        self.local_setup.calibration.run = Some(Arc::clone(&run));
        self.local_setup.calibration.message.clear();
        cx.notify();
        cx.spawn(async move |reader, cx| {
            let result = cx
                .background_spawn(async move { test_candidates(candidates, &store, &run) })
                .await;
            _ = reader.update(cx, |reader, cx| {
                let locale = language(cx);
                reader.local_setup.calibration.run = None;
                reader.local_setup.calibration.message = match result {
                    Ok((tested, failure)) => {
                        let prefix = if tested == 1 && total == 1 {
                            locale.text("saved-search-model-test").to_owned()
                        } else {
                            locale.message(
                                "saved-of-model-tests",
                                &[
                                    ("tested", (tested).to_string()),
                                    ("total", (total).to_string()),
                                ],
                            )
                        };
                        match failure {
                            Some(error) => format!("{prefix} {}", assistant_error(&error, locale)),
                            None => prefix,
                        }
                    }
                    Err(SummaryError::Cancelled) => {
                        locale.text("calibration-model-test-cancelled").into()
                    }
                    Err(error) => assistant_error(&error, locale),
                };
                reader.refresh_local_setup(cx);
                cx.notify();
            });
        })
        .detach();
        cx.spawn(async move |reader, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(250))
                    .await;
                if !reader
                    .update(cx, |reader, cx| {
                        let running = reader.assistant_testing();
                        if running {
                            cx.notify();
                        }
                        running
                    })
                    .unwrap_or(false)
                {
                    break;
                }
            }
        })
        .detach();
    }

    pub(crate) fn cancel_assistant_calibration(&mut self, cx: &mut Context<Self>) {
        if let Some(run) = &self.local_setup.calibration.run {
            run.cancelled.store(true, Relaxed);
            cx.notify();
        }
    }

    pub(crate) fn cancel_generation_model_test(&mut self, cx: &mut Context<Self>) {
        if self
            .local_setup
            .calibration
            .run
            .as_ref()
            .is_some_and(|run| matches!(run.model, BenchmarkModel::Generation(_)))
        {
            self.cancel_assistant_calibration(cx);
        }
    }

    pub(crate) fn cancel_search_model_test(&mut self, cx: &mut Context<Self>) {
        if self
            .local_setup
            .calibration
            .run
            .as_ref()
            .is_some_and(|run| matches!(run.model, BenchmarkModel::Search(_)))
        {
            self.cancel_assistant_calibration(cx);
        }
    }
}

fn test_model(
    runtime: &SummaryRuntime,
    engine: Compute,
    cpu_reference: Option<&Path>,
    model: &Path,
    store: &Path,
    signature: &str,
    run: &Run,
) -> Result<(usize, Option<SummaryError>), SummaryError> {
    if let BenchmarkModel::Generation(choice) = run.model {
        verify_model(runtime, model, choice.sha256(), &run.cancelled)?;
    }
    let mut saved = 0;
    let mut failure = None;
    for &task in run.model.tasks() {
        run.phase.store(task as usize + 1, Relaxed);
        let result = match run.model {
            BenchmarkModel::Generation(_) => measure(runtime, model, task, &run.cancelled),
            BenchmarkModel::Search(choice) => {
                sonafolio_assistant::calibration::measure_search_with_cpu_reference(
                    &runtime.executable,
                    cpu_reference.unwrap_or(&runtime.executable),
                    model,
                    choice,
                    engine,
                    &run.cancelled,
                )
            }
        };
        if run.cancelled.load(Relaxed) {
            return Err(SummaryError::Cancelled);
        }
        match result.and_then(|result| save(store, signature, &result).map_err(SummaryError::from))
        {
            Ok(()) => saved += 1,
            Err(error) => {
                failure.get_or_insert(error);
            }
        }
    }
    Ok((saved, failure))
}

fn test_candidates(
    candidates: Vec<AutomaticCandidate>,
    store: &Path,
    run: &Run,
) -> Result<(usize, Option<SummaryError>), SummaryError> {
    let mut tested = 0;
    let mut failure = None;
    for candidate in candidates {
        if run.cancelled.load(Relaxed) {
            return Err(SummaryError::Cancelled);
        }
        let runtime = assistant_runtime(candidate.engine, &candidate.executable);
        match test_model(
            &runtime,
            candidate.engine,
            candidate.cpu_reference.as_deref(),
            &candidate.model,
            store,
            &candidate.signature,
            run,
        ) {
            Ok((count, error)) => {
                tested += count;
                failure = failure.or(error);
            }
            Err(SummaryError::Cancelled) => return Err(SummaryError::Cancelled),
            Err(error) => {
                failure.get_or_insert(error);
            }
        }
    }
    Ok((tested, failure))
}

fn describe(result: &Measurement, locale: Language) -> String {
    let task = match result.task {
        Task::Question => locale.text("questions"),
        Task::FrenchQuestion => locale.text("questions"),
        Task::MixedQuestion => locale.text("questions"),
        Task::Summary => locale.text("summaries"),
        Task::Search => locale.text("model-library-search"),
    };
    let inference = if result.task == Task::Search {
        format!("{} ms", result.inference_ms)
    } else {
        format!("{:.1} s", result.inference_ms as f64 / 1000.0)
    };
    let backend = result.backend.to_ascii_uppercase();
    let mut text = format!("{task}, {backend}, {inference}");
    if let Some(load) = result.load_ms {
        let seconds = load as f64 / 1000.0;
        text.push_str(&locale.message("s", &[("seconds", format!("{:.1}", seconds))]));
    }
    if let Some(ram) = result.peak_process_bytes {
        let size = size_label(ram, locale);
        text.push_str(&locale.message("calibration-value", &[("size", (size).to_string())]));
    }
    if let Some(peak) = result.peak_gpu_bytes {
        text.push_str(&format!(", GPU {}", size_label(peak, locale)));
    } else if let Some(buffers) = result.gpu_buffer_bytes {
        let size = size_label(buffers, locale);
        text.push_str(&locale.message("calibration-value-2", &[("size", (size).to_string())]));
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{preferences::Preferences, runtime_setup::GIB};

    #[test]
    fn measured_order_uses_the_matching_workload_and_engine() {
        use AssistantModel::{Gemma12B, Qwen4B};
        let mut tests = Benchmarks::default();
        for (model, signature, seconds) in [(Qwen4B, "a", 8_000), (Gemma12B, "c", 1_000)] {
            tests.targets.push(Target {
                engine: Compute::Vulkan,
                model: BenchmarkModel::Generation(model),
                signature: signature.into(),
            });
            tests.profiles.push(Profile {
                signature: signature.into(),
                measurement: Measurement {
                    backend: if model == Gemma12B { "cpu" } else { "vulkan" }.into(),
                    task: Task::Question,
                    load_ms: None,
                    inference_ms: seconds,
                    peak_process_bytes: None,
                    peak_gpu_bytes: None,
                    gpu_buffer_bytes: None,
                },
            });
        }
        let initial = [Qwen4B, Gemma12B];
        let mut order = initial;
        order_measured(&mut order, |model| {
            tests.generation_ms(Compute::Vulkan, model, AssistantTask::Summary, u64::MAX)
        });
        assert_eq!(order, initial);
        order_measured(&mut order, |model| {
            tests.generation_ms(Compute::Vulkan, model, AssistantTask::Question, u64::MAX)
        });
        assert_eq!(order, [Qwen4B, Gemma12B]);
    }

    #[test]
    fn automatic_guard_skips_retries_and_stops_after_a_bounded_session_budget() {
        let mut state = State::default();
        for index in 0..MAX_AUTOMATIC_TRIALS {
            let signature = format!("signature-{index}");
            assert!(state.reserve_automatic_signature(&signature));
            assert!(!state.reserve_automatic_signature(&signature));
        }
        assert_eq!(state.automatic_attempts.len(), MAX_AUTOMATIC_TRIALS);
        assert!(!state.reserve_automatic_signature("another-signature"));
    }

    #[test]
    fn known_measurements_are_skipped_only_for_the_exact_signature_and_backend() {
        let mut tests = Benchmarks::default();
        let model = AssistantModel::Qwen4B;
        tests.targets.push(Target {
            engine: Compute::Vulkan,
            model: BenchmarkModel::Generation(model),
            signature: "current".into(),
        });
        for task in Task::GENERATION {
            tests.profiles.push(Profile {
                signature: "current".into(),
                measurement: Measurement {
                    backend: "vulkan".into(),
                    task,
                    load_ms: None,
                    inference_ms: 1,
                    peak_process_bytes: None,
                    peak_gpu_bytes: None,
                    gpu_buffer_bytes: None,
                },
            });
        }
        assert!(tests.generation_complete(Compute::Vulkan, model, "current"));
        assert!(!tests.generation_complete(Compute::Vulkan, model, "changed-driver"));
        tests.profiles[0].measurement.backend = "cpu".into();
        assert!(!tests.generation_complete(Compute::Vulkan, model, "current"));
    }

    #[test]
    fn automatic_calibration_uses_explicit_model_before_recommendations() {
        let mut setup = LocalSetup::from_preferences(&Preferences::default());
        setup.model = Some(AssistantModel::Gemma12B);
        assert_eq!(
            automatic_calibration_model(&setup),
            Some(AssistantModel::Gemma12B)
        );
        setup.model = None;
        assert_eq!(
            automatic_calibration_model(&setup),
            Some(AssistantModel::Qwen4B)
        );
    }

    #[test]
    fn automatic_calibration_does_not_override_manual_or_incomplete_setup() {
        let fixture = tempfile::tempdir().unwrap();
        let mut setup = LocalSetup::from_preferences(&Preferences::default());
        assert!(automatic_backend_calibration_allowed(&setup));
        setup.compute = Compute::Vulkan;
        assert!(!automatic_backend_calibration_allowed(&setup));
        setup.compute = Compute::Automatic;
        let custom = fixture.path().join("custom-engine");
        fs::write(&custom, b"fixture").unwrap();
        setup.custom.executable = Some(custom);
        assert!(!automatic_backend_calibration_allowed(&setup));
        setup.custom.executable = None;
        setup.onboarding_active = true;
        assert!(!automatic_backend_calibration_allowed(&setup));
    }

    #[test]
    fn automatic_routes_reserve_cpu_within_workload_and_memory_budgets() {
        let fixture = tempfile::tempdir().unwrap();
        let mut setup = LocalSetup::from_preferences(&Preferences::default());
        let model = AssistantModel::Qwen4B;
        setup.model = Some(model);
        setup.inventory.available_ram = 32 * GIB;
        setup.inventory.acceleration = vec![(Compute::Cuda, 16 * GIB), (Compute::Vulkan, 16 * GIB)];
        for engine in [Compute::Cuda, Compute::Vulkan, Compute::Cpu] {
            let path = fixture.path().join(engine.as_str());
            fs::write(&path, b"fixture").unwrap();
            setup.inventory.assistant_engines.push((engine, path));
            setup.inventory.benchmarks.targets.push(Target {
                engine,
                model: BenchmarkModel::Generation(model),
                signature: engine.as_str().into(),
            });
        }
        let weights = fixture.path().join("model.gguf");
        fs::write(&weights, b"fixture").unwrap();
        setup.inventory.models.push((model, weights.clone()));

        for (engine, task, signature, load, inference, memory) in [
            (Compute::Cuda, Task::Question, "cuda", 500, 3000, 5),
            (Compute::Vulkan, Task::Question, "vulkan", 500, 1000, 5),
            (Compute::Cpu, Task::Question, "cpu", 3000, 100, 5),
            (Compute::Cuda, Task::Summary, "cuda", 100, 100, 17),
            (Compute::Vulkan, Task::Summary, "vulkan", 500, 3000, 5),
            (Compute::Cpu, Task::Summary, "cpu", 500, 2000, 5),
            (Compute::Cpu, Task::Question, "stale-cpu", 1, 1, 5),
        ] {
            setup.inventory.benchmarks.profiles.push(Profile {
                signature: signature.into(),
                measurement: Measurement {
                    backend: engine.as_str().into(),
                    task,
                    load_ms: Some(load),
                    inference_ms: inference,
                    peak_process_bytes: (engine == Compute::Cpu).then_some(memory * GIB),
                    peak_gpu_bytes: (engine != Compute::Cpu).then_some(memory * GIB),
                    gpu_buffer_bytes: None,
                },
            });
        }

        let route = |setup: &LocalSetup, task| {
            let default = setup.engine().unwrap();
            let route = setup
                .assistant_route(default, setup.model().unwrap(), task, false)
                .unwrap();
            (
                route.primary.0,
                route.fallbacks.first().map(|(engine, _)| *engine),
            )
        };
        assert_eq!(
            route(&setup, AssistantTask::Question),
            (Compute::Vulkan, Some(Compute::Cuda))
        );
        assert_eq!(
            route(&setup, AssistantTask::Summary),
            (Compute::Vulkan, Some(Compute::Cpu))
        );
        let local = setup.assistant(AssistantTask::Summary).unwrap();
        assert_eq!(local.model, weights);
        assert_ne!(local.runtime.gpu_layers, Some(0));
        let during_capture = |setup: &LocalSetup| {
            setup
                .assistant_route(
                    setup.engine().unwrap(),
                    setup.model().unwrap(),
                    AssistantTask::Summary,
                    true,
                )
                .unwrap()
                .primary
                .0
        };
        assert_eq!(during_capture(&setup), Compute::Vulkan);
        let slow_vulkan = setup
            .inventory
            .benchmarks
            .profiles
            .iter_mut()
            .find(|profile| {
                profile.signature == "vulkan" && profile.measurement.task == Task::Summary
            })
            .unwrap();
        slow_vulkan.measurement.inference_ms = 25_000;
        assert_eq!(during_capture(&setup), Compute::Cpu);
        assert_eq!(
            route(&setup, AssistantTask::Summary),
            (Compute::Vulkan, Some(Compute::Cpu))
        );

        setup.compute = Compute::Cuda;
        assert_eq!(route(&setup, AssistantTask::Summary), (Compute::Cuda, None));
        setup.compute = Compute::Automatic;
        setup.custom.executable = Some(fixture.path().join("cpu"));
        assert_eq!(
            route(&setup, AssistantTask::Question),
            (Compute::Automatic, None)
        );
    }

    #[test]
    fn qualified_npu_precedes_faster_gpu_for_live_and_final_tasks() {
        let fixture = tempfile::tempdir().unwrap();
        let mut setup = LocalSetup::from_preferences(&Preferences::default());
        setup.inventory.available_ram = 24 * GIB;
        setup.inventory.total_ram = 32 * GIB;
        let small = AssistantModel::Qwen4B;
        let large = AssistantModel::Gemma12B;
        for model in [small, large] {
            let path = fixture.path().join(model.sha256());
            fs::write(&path, b"fixture").unwrap();
            setup.inventory.models.push((model, path));
        }
        for backend in [Compute::Hexagon, Compute::Vulkan, Compute::Cpu] {
            let path = fixture.path().join(backend.as_str());
            fs::write(&path, b"fixture").unwrap();
            setup.inventory.assistant_engines.push((backend, path));
            if backend != Compute::Cpu {
                setup.inventory.acceleration.push((backend, 16 * GIB));
            }
            for model in [small, large] {
                let signature = format!("{}-{}", backend.as_str(), model.sha256());
                setup.inventory.benchmarks.targets.push(Target {
                    engine: backend,
                    model: BenchmarkModel::Generation(model),
                    signature: signature.clone(),
                });
                for task in Task::GENERATION {
                    let inference_ms = match (backend, model) {
                        (Compute::Cpu, _) => 5,
                        (Compute::Hexagon, AssistantModel::Qwen4B) => 500,
                        (Compute::Vulkan, AssistantModel::Gemma12B) => 2500,
                        _ => 4000,
                    };
                    setup.inventory.benchmarks.profiles.push(Profile {
                        signature: signature.clone(),
                        measurement: Measurement {
                            task,
                            backend: backend.as_str().into(),
                            load_ms: None,
                            inference_ms,
                            peak_process_bytes: None,
                            peak_gpu_bytes: None,
                            gpu_buffer_bytes: None,
                        },
                    });
                }
            }
        }
        let route = |live| {
            let (route, model, _) = setup
                .routed_assistant(AssistantTask::Summary, live)
                .unwrap();
            (route.primary.0, model.unwrap())
        };
        assert_eq!(route(true), (Compute::Hexagon, small));
        assert_eq!(route(false), (Compute::Hexagon, large));
        setup
            .inventory
            .benchmarks
            .profiles
            .retain(|p| p.measurement.backend != Compute::Hexagon.as_str());
        let (live, _, _) = setup
            .routed_assistant(AssistantTask::Summary, true)
            .unwrap();
        // Losing a timing measurement does not invalidate a qualified device.
        assert_eq!(live.primary.0, Compute::Hexagon);
        assert_eq!(live.fallbacks[0].0, Compute::Vulkan);
        assert_eq!(live.fallbacks[1].0, Compute::Cpu);
    }

    #[test]
    fn automatic_generation_prefers_the_measured_gpu_over_a_faster_cpu() {
        let measured = Benchmarks::default();
        let cpu = (Compute::Cpu, Path::new("cpu"));
        let metal = (Compute::Metal, Path::new("metal"));
        let cuda = (Compute::Cuda, Path::new("cuda"));
        assert_eq!(
            measured.preferred_engine([cuda, metal, cpu].into_iter(), |engine| match engine {
                Compute::Metal => Some(1_300),
                Compute::Cpu => Some(1_000),
                _ => None,
            }),
            Some((metal, 1_300))
        );
        assert_eq!(
            measured.preferred_engine([cuda, metal, cpu].into_iter(), |engine| match engine {
                Compute::Metal => Some(2_001),
                Compute::Cpu => Some(1_000),
                _ => None,
            }),
            Some((metal, 2_001))
        );
    }

    #[test]
    fn warm_search_also_prefers_a_qualified_gpu() {
        let measured = Benchmarks::default();
        let cpu = (Compute::Cpu, Path::new("cpu"));
        let metal = (Compute::Metal, Path::new("metal"));
        for (cpu_ms, metal_ms) in [(8, 22), (140, 251), (300, 301)] {
            let selected = measured.preferred_engine([metal, cpu].into_iter(), |engine| {
                Some(if engine == Compute::Cpu {
                    cpu_ms
                } else {
                    metal_ms
                })
            });
            assert_eq!(selected, Some((metal, metal_ms)));
        }
    }

    #[test]
    fn automatic_generation_tries_small_model_after_a_measured_peak_overrun() {
        let fixture = tempfile::tempdir().unwrap();
        let mut setup = LocalSetup::from_preferences(&Preferences::default());
        setup.priority = sonafolio_speech::catalog::Priority::Detail;
        setup.inventory.available_ram = 16 * GIB;
        let path = |name| {
            let path = fixture.path().join(name);
            fs::write(&path, b"fixture").unwrap();
            path
        };
        let large = AssistantModel::Gemma12B;
        let small = path("qwen-4b.gguf");
        setup.inventory.assistant_engines = vec![(Compute::Cpu, path("llama-server"))];
        setup.inventory.models = vec![
            (large, path("gemma-12b.gguf")),
            (AssistantModel::Qwen4B, small.clone()),
        ];
        setup.inventory.benchmarks.targets.push(Target {
            engine: Compute::Cpu,
            model: BenchmarkModel::Generation(large),
            signature: "cpu-large".into(),
        });
        setup.inventory.benchmarks.profiles.push(Profile {
            signature: "cpu-large".into(),
            measurement: Measurement {
                backend: "cpu".into(),
                task: Task::Question,
                load_ms: Some(100),
                inference_ms: 100,
                peak_process_bytes: Some(19 * GIB),
                peak_gpu_bytes: None,
                gpu_buffer_bytes: None,
            },
        });
        assert_eq!(
            setup.assistant(AssistantTask::Question).unwrap().model,
            small
        );
        setup.inventory.available_ram = GIB;
        assert!(!setup.ready());
    }

    #[test]
    fn search_profiles_apply_only_to_the_measured_backend() {
        let mut benchmarks = Benchmarks::default();
        let model = BenchmarkModel::Search(EmbeddingModel::Qwen3);
        benchmarks.targets.push(Target {
            engine: Compute::Metal,
            model,
            signature: "metal".into(),
        });
        benchmarks.profiles.push(Profile {
            signature: "metal".into(),
            measurement: Measurement {
                backend: "metal".into(),
                task: Task::Search,
                load_ms: Some(5_000),
                inference_ms: 60,
                peak_process_bytes: None,
                peak_gpu_bytes: None,
                gpu_buffer_bytes: None,
            },
        });
        assert_eq!(
            benchmarks.search_ms(Compute::Metal, EmbeddingModel::Qwen3),
            Some(60)
        );
        assert_eq!(
            benchmarks.search_ms(Compute::Cpu, EmbeddingModel::Qwen3),
            None
        );
    }

    #[test]
    fn automatic_preserves_cpu_mode_when_the_gpu_cannot_fit_the_model() {
        let fixture = tempfile::tempdir().unwrap();
        let executable = fixture.path().join("llama-server");
        let weights = fixture.path().join("model.gguf");
        for path in [&executable, &weights] {
            fs::write(path, b"fixture").unwrap();
        }
        let mut setup = LocalSetup::from_preferences(&Preferences::default());
        setup.model = Some(AssistantModel::Gemma12B);
        setup.inventory.models = vec![(AssistantModel::Gemma12B, weights)];
        setup.inventory.acceleration = vec![(Compute::Metal, 4 * GIB)];
        setup.inventory.available_ram = 16 * GIB;
        setup.inventory.assistant_engines = vec![
            (Compute::Metal, executable.clone()),
            (Compute::Cpu, executable.clone()),
        ];
        let assistant = setup.assistant(AssistantTask::Question).unwrap();
        assert_eq!(assistant.runtime.executable, executable);
        assert_eq!(assistant.runtime.gpu_layers, Some(0));

        setup.compute = Compute::Metal;
        let manual = setup.assistant(AssistantTask::Question).unwrap();
        assert_eq!(manual.runtime.executable, executable);
        assert_eq!(manual.runtime.gpu_layers, None);
    }
}
