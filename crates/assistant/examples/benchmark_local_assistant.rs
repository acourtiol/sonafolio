//! Qualify one curated assistant or library embedding model through production APIs.
//!
//! Run once per model so an unavailable/corrupt candidate does not hide other results:
//! `benchmark_local_assistant BACKEND LLAMA_SERVER assistant MODEL_KEY MODEL_GGUF`
//! `benchmark_local_assistant BACKEND LLAMA_SERVER embedding MODEL_KEY MODEL_GGUF`
use sonafolio_assistant::{
    SummaryRuntime,
    calibration::{self, Task},
    embeddings::{self, Flavor, InputKind},
};
use sonafolio_speech::{
    catalog::{AssistantModel, EmbeddingModel},
    managed_runtime::Compute,
};
use std::{
    env,
    path::{Path, PathBuf},
    sync::atomic::AtomicBool,
};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args = env::args_os().skip(1).collect::<Vec<_>>();
    let [backend, executable, kind, key, model] = args.as_slice() else {
        return Err("Usage: benchmark_local_assistant BACKEND LLAMA_SERVER (assistant|embedding) MODEL_KEY MODEL_GGUF".into());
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
    let model = PathBuf::from(model).canonicalize()?;
    let kind = kind.to_str().ok_or("Model kind must be UTF-8")?;
    let key = key.to_str().ok_or("Model key must be UTF-8")?;
    let cancelled = AtomicBool::new(false);
    let mut runtime = SummaryRuntime::new(&executable);
    runtime.gpu_layers = (backend == Compute::Cpu).then_some(0);
    runtime = runtime.expecting_backend(backend.as_str());
    if backend == Compute::Cuda {
        runtime = runtime.with_cuda_preference();
    }

    let (candidate, measurements, retrieval_result) = match kind {
        "assistant" => {
            let choice = match key {
                "qwen4b" => AssistantModel::Qwen4B,
                "gemmae4b" => AssistantModel::GemmaE4B,
                "qwen35" => AssistantModel::Qwen35,
                "gemma12b" => AssistantModel::Gemma12B,
                _ => {
                    return Err(
                        "Unknown assistant MODEL_KEY (qwen4b|gemmae4b|qwen35|gemma12b)".into(),
                    );
                }
            };
            calibration::verify_model(&runtime, &model, choice.sha256(), &cancelled)?;
            let mut rows = Vec::new();
            for task in [
                Task::Question,
                Task::Summary,
                Task::FrenchQuestion,
                Task::MixedQuestion,
            ] {
                let result = calibration::measure(&runtime, &model, task, &cancelled)?;
                if backend.as_str() != result.backend {
                    return Err(format!(
                        "Requested {}, received {}",
                        backend.as_str(),
                        result.backend
                    )
                    .into());
                }
                rows.push(result);
            }
            (choice.label(), rows, None)
        }
        "embedding" => {
            let choice = match key {
                "gemma" => EmbeddingModel::Gemma,
                "qwen3" => EmbeddingModel::Qwen3,
                "bgem3" => EmbeddingModel::BgeM3,
                _ => return Err("Unknown embedding MODEL_KEY (gemma|qwen3|bgem3)".into()),
            };
            let row = calibration::measure_search_on_backend(
                &executable,
                &model,
                choice,
                backend,
                &cancelled,
            )?;
            let retrieval = embedding_retrieval(&executable, &model, choice, backend, &cancelled)?;
            (choice.label(), vec![row], Some(retrieval))
        }
        _ => return Err("Model kind must be assistant or embedding".into()),
    };
    println!(
        "{}",
        serde_json::to_string_pretty(&serde_json::json!({
            "candidate": candidate,
            "kind": kind,
            "backend": backend.as_str(),
            "measurements": measurements,
            "embeddingRetrieval": retrieval_result,
        }))?
    );
    Ok(())
}

fn embedding_retrieval(
    executable: &Path,
    model: &Path,
    choice: EmbeddingModel,
    backend: Compute,
    cancelled: &AtomicBool,
) -> Result<serde_json::Value, Box<dyn std::error::Error>> {
    let mut session = if backend == Compute::Cpu {
        embeddings::Session::start(
            executable,
            model,
            Flavor::from(choice),
            choice.dimensions(),
            cancelled,
        )?
    } else {
        embeddings::Session::start_with_gpu_offload(
            executable,
            model,
            Flavor::from(choice),
            choice.dimensions(),
            backend,
            cancelled,
        )?
    };
    if backend != Compute::Cpu && !session.reports_gpu_backend(backend) {
        return Err(
            "The local embedding server did not confirm the requested graphics backend.".into(),
        );
    }

    // Public, bilingual fixture with deliberately distinct fact-bearing passages.
    let passages = [
        "The team confirmed June 19 for the Atlas pilot; it replaces the proposed June 12 date.",
        "Idriss will send the Atlas quote on June 16. The rollout has no assigned owner.",
        "The proposed Atlas budget is 18,000 euros, and approval is still pending.",
    ];
    let passage_vectors = session.embed(InputKind::Passage, &passages, cancelled)?;
    if passage_vectors.len() != passages.len() {
        return Err("The embedding model returned an incomplete passage batch.".into());
    }
    let cases = [
        ("What date did the team confirm for the Atlas pilot?", 0),
        ("Quelle date Idriss enverra-t-il le devis ?", 1),
        ("Le budget proposé de l'Atlas est-il approuvé ?", 2),
    ];
    let mut results = Vec::new();
    for (query, expected) in cases {
        let query_vectors = session.embed(InputKind::Query, &[query], cancelled)?;
        let query_vector = query_vectors
            .first()
            .ok_or("The embedding model returned no query vector")?;
        if query_vector.iter().any(|value| !value.is_finite()) {
            return Err("The embedding model returned a non-finite query vector.".into());
        }
        let top = passage_vectors
            .iter()
            .enumerate()
            .map(|(index, passage)| {
                let score = passage
                    .iter()
                    .zip(query_vector)
                    .map(|(a, b)| a * b)
                    .sum::<f32>();
                (index, score)
            })
            .max_by(|left, right| left.1.total_cmp(&right.1))
            .ok_or("The embedding model returned no passages")?;
        if !top.1.is_finite() {
            return Err("The embedding model returned a non-finite retrieval score.".into());
        }
        results.push(serde_json::json!({
            "expectedPassage": expected,
            "topPassage": top.0,
            "topScore": top.1,
            "hit": top.0 == expected,
        }));
    }
    let hits = results.iter().filter(|row| row["hit"] == true).count();
    Ok(serde_json::json!({
        "topOneHits": hits,
        "qualityPass": hits == cases.len(),
        "queries": results
    }))
}
