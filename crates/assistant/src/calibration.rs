//! Local assistant measurements. The prompts contain fixture text only.

use crate::{SummaryError, SummaryRuntime, embeddings, inference, sha256_file};
use serde::{Deserialize, Serialize};
use sonafolio_speech::{
    calibration::ProcessUsage, catalog::EmbeddingModel, managed_runtime::Compute,
    verify_embedding_model,
};
use std::{io, path::Path, process::Child, sync::atomic::AtomicBool, time::Instant};

pub const CONTEXT: u32 = 8192;
pub const SEARCH_CONTEXT: usize = embeddings::CONTEXT_TOKENS;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum Task {
    Question,
    Summary,
    FrenchQuestion,
    MixedQuestion,
    Search,
}

impl Task {
    pub const GENERATION: [Self; 2] = [Self::Question, Self::Summary];

    fn prompt(self) -> &'static str {
        match self {
            Self::Question => {
                "Meeting notes: Alice said the release is Friday. Bob will finish testing by Wednesday. Answer in one sentence: who will finish testing and when?"
            }
            Self::Summary => {
                "Summarize these meeting notes in three brief bullets. Include the release decision and the owner and deadline of the remaining action. Alice confirmed the release for Friday. Bob will finish testing by Wednesday. The team accepted a smaller first release, and no budget change was agreed."
            }
            Self::FrenchQuestion => {
                "Notes de réunion : Alice a confirmé la livraison vendredi. Bob terminera les tests mercredi. Répondez en français en une phrase : qui terminera les tests et quand ?"
            }
            Self::MixedQuestion => {
                "Notes de réunion (français et English): Alice confirmed the release for Friday. Bob terminera les tests mercredi. Répondez en English en une phrase : who will finish testing and when?"
            }
            Self::Search => "Find the decision about the project delivery date.",
        }
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Measurement {
    pub task: Task,
    pub backend: String,
    pub load_ms: Option<u64>,
    pub inference_ms: u64,
    pub peak_process_bytes: Option<u64>,
    pub peak_gpu_bytes: Option<u64>,
    pub gpu_buffer_bytes: Option<u64>,
}

pub fn verify_model(
    runtime: &SummaryRuntime,
    model: &Path,
    expected_sha256: &str,
    cancelled: &AtomicBool,
) -> Result<(), SummaryError> {
    let actual = sha256_file(model, cancelled, Instant::now(), runtime.job_timeout)?;
    if !expected_sha256.eq_ignore_ascii_case(&actual) {
        return Err(SummaryError::Invalid(
            "The selected model file changed after it was verified. Recheck the model before testing it.".into(),
        ));
    }
    Ok(())
}

pub fn measure(
    runtime: &SummaryRuntime,
    model: &Path,
    task: Task,
    cancelled: &AtomicBool,
) -> Result<Measurement, SummaryError> {
    if task == Task::Search {
        return Err(SummaryError::Invalid(
            "Model tests use a local engine.".into(),
        ));
    }
    let mut observation = Observation::new(runtime.gpu_layers != Some(0));
    let response = inference::run_observed(
        runtime,
        inference::Prompt {
            model,
            text: task.prompt(),
            context: runtime
                .expected_backend
                .and_then(crate::litert::capacity)
                .unwrap_or(CONTEXT)
                .min(CONTEXT) as usize,
            output_tokens: 128,
            temperature: Some(0.0),
            preview: None,
        },
        cancelled,
        Instant::now(),
        |_| {},
        Some(&mut observation),
    )?;
    if !preserves_fixture_facts(task, &response.transcript) {
        return Err(SummaryError::Invalid(
            "The local model omitted required facts from the test response.".into(),
        ));
    }
    let load_ms = observation.load_ms;
    let inference_ms = observation.total_ms.saturating_sub(load_ms.unwrap_or(0));
    Ok(Measurement {
        task,
        backend: response.backend.to_owned(),
        load_ms,
        inference_ms: inference_ms.max(1),
        peak_process_bytes: observation.process.peak_ram(),
        peak_gpu_bytes: observation.process.peak_gpu(),
        gpu_buffer_bytes: observation.gpu_buffer_bytes,
    })
}

fn preserves_fixture_facts(task: Task, response: &str) -> bool {
    let response = response.to_ascii_lowercase();
    let words = response.split(|character: char| !character.is_alphanumeric());
    let required: &[&str] = match task {
        Task::Question => &["bob", "wednesday"],
        Task::Summary => &["friday", "bob", "wednesday"],
        Task::FrenchQuestion => &["bob", "mercredi"],
        Task::MixedQuestion => &["bob", "wednesday"],
        Task::Search => return false,
    };
    required
        .iter()
        .all(|fact| words.clone().any(|word| word == *fact))
}

pub fn measure_search(
    executable: &Path,
    model: &Path,
    choice: EmbeddingModel,
    cancelled: &AtomicBool,
) -> Result<Measurement, SummaryError> {
    measure_search_on_backend(executable, model, choice, Compute::Cpu, cancelled)
}

pub fn measure_search_on_backend(
    executable: &Path,
    model: &Path,
    choice: EmbeddingModel,
    backend: Compute,
    cancelled: &AtomicBool,
) -> Result<Measurement, SummaryError> {
    measure_search_with_cpu_reference(executable, executable, model, choice, backend, cancelled)
}

pub fn measure_search_with_cpu_reference(
    executable: &Path,
    cpu_executable: &Path,
    model: &Path,
    choice: EmbeddingModel,
    backend: Compute,
    cancelled: &AtomicBool,
) -> Result<Measurement, SummaryError> {
    verify_embedding_model(choice, model, cancelled).map_err(|error| {
        if error.kind() == io::ErrorKind::Interrupted {
            SummaryError::Cancelled
        } else {
            SummaryError::from(error)
        }
    })?;
    let started = Instant::now();
    let mut session = if backend == Compute::Cpu {
        embeddings::Session::start(
            executable,
            model,
            choice.into(),
            choice.dimensions(),
            cancelled,
        )?
    } else {
        embeddings::Session::start_with_gpu_offload(
            executable,
            model,
            choice.into(),
            choice.dimensions(),
            backend,
            cancelled,
        )?
    };
    let load_ms = elapsed_ms(started);
    if backend != Compute::Cpu {
        if !session.reports_gpu_backend(backend) {
            return Err(SummaryError::Generation(
                "The local embedding server did not confirm the requested graphics backend.".into(),
            ));
        }
        session.verify_gpu_parity(cpu_executable, model, cancelled)?;
    }
    let started = Instant::now();
    let vectors = session.embed(
        embeddings::InputKind::Query,
        &[Task::Search.prompt()],
        cancelled,
    )?;
    let inference_ms = elapsed_ms(started);
    if vectors.len() != 1 {
        return Err(SummaryError::Invalid(
            "The local model did not return a usable search vector.".into(),
        ));
    }
    let mut process = ProcessUsage::new(backend != Compute::Cpu);
    session.sample_usage(&mut process);
    Ok(Measurement {
        task: Task::Search,
        backend: backend.as_str().into(),
        load_ms: Some(load_ms),
        inference_ms: inference_ms.max(1),
        peak_process_bytes: process.peak_ram(),
        peak_gpu_bytes: process.peak_gpu(),
        gpu_buffer_bytes: None,
    })
}

pub(super) struct Observation {
    process: ProcessUsage,
    load_ms: Option<u64>,
    total_ms: u64,
    gpu_buffer_bytes: Option<u64>,
}

impl Observation {
    fn new(track_gpu: bool) -> Self {
        Self {
            process: ProcessUsage::new(track_gpu),
            load_ms: None,
            total_ms: 0,
            gpu_buffer_bytes: None,
        }
    }

    pub fn memory(&mut self, child: &Child) {
        self.process.sample(child);
    }

    pub fn loaded(&mut self, started: Instant) {
        self.load_ms = Some(elapsed_ms(started));
    }

    pub fn finish(&mut self, started: Instant, diagnostic: &str) {
        self.total_ms = elapsed_ms(started);
        self.gpu_buffer_bytes = gpu_buffers(diagnostic);
    }
}

fn elapsed_ms(started: Instant) -> u64 {
    u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX)
}

fn gpu_buffers(diagnostic: &str) -> Option<u64> {
    let mut bytes = 0u64;
    for line in diagnostic.lines() {
        let Some((device, size)) = line.split_once(" buffer size") else {
            continue;
        };
        let device = device.to_ascii_lowercase();
        if device.contains("host")
            || device.contains("cpu")
            || !["htp", "opencl", "vulkan", "cuda", "rocm", "hip", "metal"]
                .iter()
                .any(|name| device.contains(name))
        {
            continue;
        }
        let Some((_, size)) = size.split_once('=') else {
            continue;
        };
        let Some(size) = size.trim().strip_suffix(" MiB") else {
            continue;
        };
        if let Ok(size) = size.parse::<f64>()
            && size.is_finite()
            && size > 0.0
        {
            bytes = bytes.saturating_add((size * 1_048_576.0).round() as u64);
        }
    }
    (bytes > 0).then_some(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "requires a local llama-server and a GGUF model"]
    fn measure_local_server_tasks() {
        let runtime = SummaryRuntime::new(std::env::var_os("SONAFOLIO_TEST_SERVER").unwrap());
        let model = std::path::PathBuf::from(std::env::var_os("SONAFOLIO_TEST_GGUF").unwrap());
        for task in Task::GENERATION {
            let result = measure(&runtime, &model, task, &AtomicBool::new(false)).unwrap();
            println!("{result:?}");
        }
    }

    #[test]
    fn device_buffer_estimate_excludes_cpu_and_pinned_host_memory() {
        let log = "load_tensors: Vulkan0 model buffer size = 511.50 MiB\n\
            load_tensors: CPU_Mapped model buffer size = 40.00 MiB\n\
            llama_context: Vulkan_Host compute buffer size = 1.50 MiB\n\
            llama_context: Vulkan0 compute buffer size = 0.50 MiB";
        assert_eq!(gpu_buffers(log), Some(512 * 1_048_576));
        assert_eq!(gpu_buffers("CPU buffer size = 100.00 MiB"), None);
        assert_eq!(gpu_buffers("Metal buffer size = inf MiB"), None);
    }

    #[test]
    fn generation_measurement_requires_the_requested_fixture_facts() {
        assert!(preserves_fixture_facts(
            Task::Question,
            "Bob will finish on Wednesday."
        ));
        assert!(!preserves_fixture_facts(
            Task::Question,
            "I did not find the details."
        ));
        assert!(!preserves_fixture_facts(
            Task::Question,
            "Bobbette will test on Wednesday."
        ));
        assert!(!preserves_fixture_facts(
            Task::Summary,
            "Bob will test on Wednesday."
        ));
        assert!(preserves_fixture_facts(
            Task::Summary,
            "The release is Friday. Bob will finish testing on Wednesday."
        ));
        assert!(preserves_fixture_facts(
            Task::FrenchQuestion,
            "Bob terminera les tests mercredi."
        ));
        assert!(!preserves_fixture_facts(
            Task::FrenchQuestion,
            "Bob will finish the tests on Wednesday."
        ));
        assert!(preserves_fixture_facts(
            Task::MixedQuestion,
            "Bob will finish testing on Wednesday."
        ));
    }
}
