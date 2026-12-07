//! Measure local generation and library embeddings through their production entry points.

use sonafolio_assistant::{
    SummaryRuntime,
    calibration::{self, Task},
};
use sonafolio_speech::{catalog::EmbeddingModel, managed_runtime::Compute};
use std::env;
use std::path::PathBuf;
use std::sync::atomic::AtomicBool;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args = env::args_os().skip(1).collect::<Vec<_>>();
    let [backend, executable, chat_model, embedding_model] = args.as_slice() else {
        return Err(
            "Usage: benchmark_local_assistant BACKEND LLAMA_SERVER CHAT_GGUF QWEN3_EMBEDDING_GGUF"
                .into(),
        );
    };
    let backend = match backend.to_str() {
        Some("cpu") => Compute::Cpu,
        Some("cuda") => Compute::Cuda,
        Some("vulkan") => Compute::Vulkan,
        Some("rocm") => Compute::Rocm,
        Some("metal") => Compute::Metal,
        _ => return Err("Unsupported backend".into()),
    };
    let executable = PathBuf::from(executable).canonicalize()?;
    let chat_model = PathBuf::from(chat_model).canonicalize()?;
    let embedding_model = PathBuf::from(embedding_model).canonicalize()?;
    let mut runtime = SummaryRuntime::new(&executable);
    runtime.gpu_layers = (backend == Compute::Cpu).then_some(0);
    if backend == Compute::Cuda {
        runtime = runtime.with_cuda_preference();
    }
    let cancelled = AtomicBool::new(false);
    let mut results = Vec::new();
    for _ in 0..3 {
        for task in Task::GENERATION {
            let result = calibration::measure(&runtime, &chat_model, task, &cancelled)?;
            if backend.as_str() != result.backend {
                return Err(format!(
                    "Requested {}, received {}",
                    backend.as_str(),
                    result.backend
                )
                .into());
            }
            results.push(result);
        }
        results.push(calibration::measure_search_on_backend(
            &executable,
            &embedding_model,
            EmbeddingModel::Qwen3,
            backend,
            &cancelled,
        )?);
    }
    println!("{}", serde_json::to_string_pretty(&results)?);
    Ok(())
}
