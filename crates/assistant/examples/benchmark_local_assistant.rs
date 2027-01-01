//! Qualify one curated assistant or library embedding model through production APIs.
//!
//! Run once per model so an unavailable/corrupt candidate does not hide other results:
//! `benchmark_local_assistant BACKEND LLAMA_SERVER assistant MODEL_KEY MODEL_GGUF`
//! `benchmark_local_assistant BACKEND LLAMA_SERVER embedding MODEL_KEY MODEL_GGUF`
use sonafolio_assistant::{
    SummaryRuntime,
    calibration::{self, Task},
    embeddings::{self, InputKind},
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
                "gemma12b" => AssistantModel::Gemma12B,
                _ => {
                    return Err("Unknown assistant MODEL_KEY (qwen4b|gemma12b)".into());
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
                "qwen3" => EmbeddingModel::Qwen3,
                _ => return Err("Unknown embedding MODEL_KEY (qwen3)".into()),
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
        embeddings::Session::start(executable, model, choice.dimensions(), cancelled)?
    } else {
        embeddings::Session::start_with_gpu_offload(
            executable,
            model,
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
    let cases = [
        ("What date did the team confirm for the Atlas pilot?", 0),
        ("Quelle date Idriss enverra-t-il le devis ?", 1),
        ("Le budget proposé de l'Atlas est-il approuvé ?", 2),
    ];
    let mut result = score_retrieval(&mut session, &passages, &cases, cancelled)?;
    // Similar projects, recurring dates and revised decisions exercise French meeting search.
    let french = [
        (
            "Pour Atlas, la mise en production passe du 12 au 19 juin.",
            "Quand Atlas sera-t-il déployé ?",
        ),
        (
            "La mise en production de Boréal reste fixée au 12 juin.",
            "Quelle date de déploiement est maintenue pour Boréal ?",
        ),
        (
            "Mélanie transmettra le devis Atlas au service achats lundi.",
            "Qui envoie le chiffrage Atlas aux acheteurs ?",
        ),
        (
            "Idriss demandera vendredi un devis pour Boréal.",
            "Qui doit demander le prix de Boréal ?",
        ),
        (
            "Les achats refusent le surcoût de huit mille euros pour Atlas.",
            "Quelle dépense supplémentaire a été rejetée sur Atlas ?",
        ),
        (
            "La direction valide une enveloppe de dix-huit mille euros pour Boréal.",
            "Quel budget a été accepté pour Boréal ?",
        ),
        (
            "Sur Atlas, le responsable de la migration reste à désigner.",
            "A-t-on nommé quelqu’un pour piloter la migration Atlas ?",
        ),
        (
            "Élodie prendra en charge la migration de Boréal après les congés.",
            "À qui confie-t-on le transfert de Boréal ?",
        ),
        (
            "Les essais Atlas sont suspendus en attendant les accès au VPN.",
            "Qu’est-ce qui bloque les tests Atlas ?",
        ),
        (
            "L’équipe réseau a rétabli les accès au VPN pour Boréal.",
            "Pour quel projet la connexion au réseau privé fonctionne-t-elle de nouveau ?",
        ),
        (
            "Le comité sécurité exige le chiffrement des sauvegardes avant le lancement.",
            "Quelle condition de sécurité concerne les copies de secours ?",
        ),
        (
            "Le comité juridique attend la signature de l’avenant avant tout lancement.",
            "Quel document manque encore aux juristes ?",
        ),
        (
            "Le prochain atelier avec les utilisateurs aura lieu à Lyon mardi matin.",
            "Où les utilisateurs se retrouvent-ils pour la prochaine séance ?",
        ),
        (
            "L’atelier technique de mardi est remplacé par une visioconférence jeudi.",
            "À quand est reportée la réunion des techniciens ?",
        ),
        (
            "Après le pilote, le support de nuit sera assuré par l’équipe de Montréal.",
            "Qui répondra aux incidents nocturnes après l’expérimentation ?",
        ),
    ];
    let passages = french.map(|(passage, _)| passage);
    let cases = french
        .iter()
        .enumerate()
        .map(|(i, (_, query))| (*query, i))
        .collect::<Vec<_>>();
    result["frenchMeetings"] = score_retrieval(&mut session, &passages, &cases, cancelled)?;
    Ok(result)
}

fn score_retrieval(
    session: &mut embeddings::Session,
    passages: &[&str],
    cases: &[(&str, usize)],
    cancelled: &AtomicBool,
) -> Result<serde_json::Value, Box<dyn std::error::Error>> {
    let mut passage_vectors = Vec::with_capacity(passages.len());
    for batch in passages.chunks(8) {
        passage_vectors.extend(session.embed(InputKind::Passage, batch, cancelled)?);
    }
    if passage_vectors.len() != passages.len() {
        return Err("The embedding model returned an incomplete passage batch.".into());
    }
    let mut results = Vec::new();
    for &(query, expected) in cases {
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
