//! Read-only semantic search over consent-filtered notebook projections.
//!
//! The desktop owns index creation and maintenance. MCP can load the same vector sidecars, but it
//! never creates the namespace, embeds passages, or prunes entries.

use localscribe_assistant::{
    SummaryError,
    embeddings::{Flavor, InputKind, Session},
};
use localscribe_notebook::{
    search::SearchSession,
    semantic_search::{self, Chunk, ScoredHit, VectorCache},
};
use localscribe_speech::{catalog::EmbeddingModel, verify_embedding_model};
use serde_json::{Value, json};
use std::{
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
};
use time::{OffsetDateTime, format_description::well_known::Rfc3339};

const CONTRACT_VERSION: u32 = 1;
const MAX_HITS: usize = 40;
const MAX_SNIPPET_CHARS: usize = 160;
const MAX_QUERY_BYTES: usize = 1800;

/// Local runtime and model selected by the desktop. Model integrity is rechecked before a query
/// embedding is generated; the cache method includes the catalog's pinned model hash.
#[derive(Clone)]
pub struct SemanticConfig {
    pub executable: PathBuf,
    pub weights: PathBuf,
    pub cache_root: PathBuf,
    pub model: EmbeddingModel,
}

/// One session already admitted by the caller's consent and facet filters.
#[derive(Clone)]
pub(crate) struct Candidate {
    pub path: PathBuf,
    pub search: SearchSession,
    pub date_local: String,
}

struct CachedCandidate {
    candidate: Candidate,
    chunks: Vec<Chunk>,
    vectors: Vec<Vec<f32>>,
}

/// Search eligible candidates using only existing desktop passage vectors. Returns the response
/// envelope, session identifiers represented in the results, and the number of hits.
pub(crate) fn search(
    config: Option<&SemanticConfig>,
    library: &Path,
    query: &str,
    limit: usize,
    candidates: Vec<Candidate>,
    unreadable: usize,
    cancelled: &AtomicBool,
) -> Result<(Value, Vec<String>, usize), String> {
    check_cancelled(cancelled)?;
    if query.trim().is_empty() {
        return Err("query must be non-empty".into());
    }

    let eligible = candidates.len();
    let mut covered = 0usize;
    let mut stale = 0usize;
    let mut cached = Vec::new();
    if let Some(config) = config {
        let dimensions = config.model.dimensions();
        let method = format!(
            "llama-retrieval-v1-{}-{}-{dimensions}",
            config.model.component_id(),
            config.model.sha256()
        );
        if let Ok(cache) =
            VectorCache::open_read_only(&config.cache_root, library, &method, dimensions)
        {
            for candidate in candidates {
                check_cancelled(cancelled)?;
                let chunks = semantic_search::chunks(&candidate.search);
                let (present, vectors) = match cache.load_with_presence_cancellable(
                    &candidate.path,
                    &chunks,
                    Some(cancelled),
                ) {
                    Ok(status) => status,
                    Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {
                        return Err("request cancelled".into());
                    }
                    Err(_) => (true, None),
                };
                if present {
                    covered += 1;
                    if vectors.is_none() {
                        stale += 1;
                    }
                }
                if let Some(vectors) = vectors {
                    cached.push(CachedCandidate {
                        candidate,
                        chunks,
                        vectors,
                    });
                }
            }
        }
    }

    // Missing local assets or an empty/stale index should report coverage without starting a
    // heavyweight helper. Query embeddings are only needed once there is something comparable.
    let hits = match (config, cached.is_empty()) {
        (_, true) | (None, false) => Vec::new(),
        (Some(config), false) => {
            if !config.executable.is_file() || !config.weights.is_file() {
                Vec::new()
            } else {
                check_cancelled(cancelled)?;
                verify_embedding_model(config.model, &config.weights, cancelled).map_err(
                    |error| {
                        if error.kind() == std::io::ErrorKind::Interrupted {
                            "request cancelled".to_owned()
                        } else {
                            "semantic unavailable: local embedding model could not be verified"
                                .to_owned()
                        }
                    },
                )?;
                let flavor = flavor(config.model);
                let mut session = Session::start(
                    &config.executable,
                    &config.weights,
                    flavor,
                    config.model.dimensions(),
                    cancelled,
                )
                .map_err(sanitize_embedding_error)?;
                let query = truncate_utf8(query.trim(), MAX_QUERY_BYTES);
                let query_vector = session
                    .embed(InputKind::Query, &[query], cancelled)
                    .map_err(sanitize_embedding_error)?
                    .pop()
                    .ok_or_else(|| {
                        "semantic unavailable: local query embedding was empty".to_owned()
                    })?;
                rank(&query_vector, cached)
            }
        }
    };

    check_cancelled(cancelled)?;
    let limit = limit.clamp(1, MAX_HITS);
    let hits: Vec<_> = hits.into_iter().take(limit).collect();
    let session_ids = distinct_session_ids(&hits);
    let count = hits.len();
    let dto_hits: Vec<_> = hits
        .iter()
        .map(|(session, hit)| {
            json!({
                "session_id": session.search.session_id,
                "title": session.search.title,
                "date_local": session.date_local,
                "app": session.search.app,
                // MCP's caller has already consent-filtered these matter IDs. The shared
                // SearchSession projection does not carry the display-name index.
                "matters": session.search.matter_ids,
                "start_seq": hit.hit.seq,
                "start_part_index": hit.hit.part_index,
                "start_ms": hit.hit.start_ms,
                "score": hit.score,
                "snippet": snippet(&hit.hit.snippet),
            })
        })
        .collect();
    let index_as_of_utc = OffsetDateTime::now_utc()
        .format(&Rfc3339)
        .unwrap_or_else(|_| "1970-01-01T00:00:00Z".to_owned());
    let response = json!({
        "contract_version": CONTRACT_VERSION,
        "index_as_of_utc": index_as_of_utc,
        "coverage": {
            "sessions_eligible": eligible,
            "sessions_covered": covered,
            "stale_count": stale,
            "unreadable_sessions": unreadable,
        },
        "hits": dto_hits,
    });
    Ok((response, session_ids, count))
}

fn rank(query: &[f32], candidates: Vec<CachedCandidate>) -> Vec<(Candidate, ScoredHit)> {
    let mut all = Vec::new();
    for cached in candidates {
        let related = semantic_search::related(
            query,
            &cached.candidate.search,
            &cached.chunks,
            &cached.vectors,
            &[],
        );
        all.extend(
            related
                .into_iter()
                .map(|hit| (cached.candidate.clone(), hit)),
        );
    }
    all.sort_by(|(left_session, left), (right_session, right)| {
        right
            .score
            .total_cmp(&left.score)
            .then_with(|| {
                left_session
                    .search
                    .session_id
                    .cmp(&right_session.search.session_id)
            })
            .then_with(|| left.hit.seq.cmp(&right.hit.seq))
            .then_with(|| left.hit.part_index.cmp(&right.hit.part_index))
    });
    all.truncate(MAX_HITS);
    all
}

fn distinct_session_ids(hits: &[(Candidate, ScoredHit)]) -> Vec<String> {
    let mut ids = Vec::new();
    for (candidate, _) in hits {
        if !ids.contains(&candidate.search.session_id) {
            ids.push(candidate.search.session_id.clone());
        }
    }
    ids
}

fn flavor(model: EmbeddingModel) -> Flavor {
    match model {
        EmbeddingModel::Gemma => Flavor::EmbeddingGemma,
        EmbeddingModel::Qwen3 => Flavor::Qwen3,
        EmbeddingModel::BgeM3 => Flavor::BgeM3,
    }
}

fn sanitize_embedding_error(error: SummaryError) -> String {
    match error {
        SummaryError::Cancelled => "request cancelled".into(),
        _ => "semantic unavailable: local query embedding failed".into(),
    }
}

fn check_cancelled(cancelled: &AtomicBool) -> Result<(), String> {
    if cancelled.load(Ordering::Acquire) {
        Err("request cancelled".into())
    } else {
        Ok(())
    }
}

fn truncate_utf8(value: &str, max_bytes: usize) -> &str {
    &value[..value.floor_char_boundary(max_bytes)]
}

fn snippet(value: &str) -> String {
    let flat = value.replace('\n', " ");
    if flat.chars().count() <= MAX_SNIPPET_CHARS {
        flat
    } else {
        let mut shortened: String = flat.chars().take(MAX_SNIPPET_CHARS).collect();
        shortened.push('…');
        shortened
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use localscribe_notebook::{
        search::{SearchLine, SearchSession},
        semantic_search::VectorCache,
    };
    use std::fs;

    fn candidate(path: PathBuf) -> Candidate {
        Candidate {
            path,
            search: SearchSession {
                session_id: "session-1".into(),
                title: "Planning".into(),
                matter_ids: vec!["matter-1".into()],
                started_at_utc: None,
                app: "Teams".into(),
                participants: Vec::new(),
                lines: vec![SearchLine {
                    seq: 4,
                    part_index: 0,
                    insertion_id: None,
                    start_ms: Some(1250),
                    text: "A cached passage".into(),
                    original_text: None,
                    speaker: "Alex".into(),
                }],
                slides: Vec::new(),
            },
            date_local: "2026-12-02".into(),
        }
    }

    #[test]
    fn missing_cache_returns_truthful_coverage_without_creating_or_launching_runtime() {
        let directory = tempfile::tempdir().unwrap();
        let library = directory.path().join("library");
        let cache_root = directory.path().join("cache");
        fs::create_dir_all(&library).unwrap();
        let session_path = library.join("session.json");
        fs::write(&session_path, b"session").unwrap();
        let config = SemanticConfig {
            executable: directory.path().join("missing-llama-server"),
            weights: directory.path().join("missing-model.gguf"),
            cache_root: cache_root.clone(),
            model: EmbeddingModel::Gemma,
        };
        let cancelled = AtomicBool::new(false);

        let (response, ids, count) = search(
            Some(&config),
            &library,
            "cached passage",
            10,
            vec![candidate(session_path)],
            3,
            &cancelled,
        )
        .unwrap();

        assert!(ids.is_empty());
        assert_eq!(count, 0);
        assert_eq!(response["coverage"]["sessions_eligible"], 1);
        assert_eq!(response["coverage"]["sessions_covered"], 0);
        assert_eq!(response["coverage"]["stale_count"], 0);
        assert_eq!(response["coverage"]["unreadable_sessions"], 3);
        assert!(response["hits"].as_array().unwrap().is_empty());
        assert!(
            !cache_root.exists(),
            "MCP must not create its cache namespace"
        );
    }

    #[test]
    fn stale_existing_cache_counts_as_covered_and_never_launches_missing_local_model() {
        let directory = tempfile::tempdir().unwrap();
        let library = directory.path().join("library");
        let cache_root = directory.path().join("cache");
        fs::create_dir_all(&library).unwrap();
        let session_path = library.join("session.json");
        fs::write(&session_path, b"session").unwrap();
        let projection = candidate(session_path.clone());
        let chunks = semantic_search::chunks(&projection.search);
        let model = EmbeddingModel::Gemma;
        let expected_method = format!(
            "llama-retrieval-v1-{}-{}-{}",
            model.component_id(),
            model.sha256(),
            model.dimensions()
        );
        let old_cache =
            VectorCache::new(&cache_root, &library, "previous-method", model.dimensions()).unwrap();
        let mut vector = vec![0.0; model.dimensions()];
        vector[0] = 1.0;
        old_cache.save(&session_path, &chunks, &[vector]).unwrap();
        assert_ne!(expected_method, "previous-method");
        let config = SemanticConfig {
            executable: directory.path().join("missing-llama-server"),
            weights: directory.path().join("missing-model.gguf"),
            cache_root,
            model,
        };

        let (response, ids, count) = search(
            Some(&config),
            &library,
            "cached passage",
            10,
            vec![projection],
            0,
            &AtomicBool::new(false),
        )
        .unwrap();

        assert!(ids.is_empty());
        assert_eq!(count, 0);
        assert_eq!(response["coverage"]["sessions_eligible"], 1);
        assert_eq!(response["coverage"]["sessions_covered"], 1);
        assert_eq!(response["coverage"]["stale_count"], 1);
    }

    #[test]
    fn missing_local_configuration_returns_empty_hits() {
        let directory = tempfile::tempdir().unwrap();
        let candidate_path = directory.path().join("notebook");
        fs::create_dir(&candidate_path).unwrap();
        let (response, ids, count) = search(
            None,
            directory.path(),
            "a query",
            0,
            vec![candidate(candidate_path)],
            0,
            &AtomicBool::new(false),
        )
        .unwrap();
        assert!(ids.is_empty());
        assert_eq!(count, 0);
        assert_eq!(response["coverage"]["sessions_eligible"], 1);
        assert_eq!(response["hits"].as_array().unwrap().len(), 0);
    }

    #[test]
    fn snippet_is_bounded_by_unicode_characters() {
        let value = "é".repeat(MAX_SNIPPET_CHARS + 4);
        let shortened = snippet(&value);
        assert_eq!(shortened.chars().count(), MAX_SNIPPET_CHARS + 1);
        assert!(shortened.ends_with('…'));
    }

    #[test]
    fn ranking_uses_projected_chunk_anchor_and_orders_by_score() {
        let directory = tempfile::tempdir().unwrap();
        let low = candidate(directory.path().join("low"));
        let mut high = candidate(directory.path().join("high"));
        high.search.session_id = "session-2".into();
        high.search.lines[0].seq = 8;
        let low_chunks = semantic_search::chunks(&low.search);
        let high_chunks = semantic_search::chunks(&high.search);
        let ranked = rank(
            &[1.0, 0.0],
            vec![
                CachedCandidate {
                    candidate: low,
                    chunks: low_chunks,
                    vectors: vec![vec![0.8, 0.6]],
                },
                CachedCandidate {
                    candidate: high,
                    chunks: high_chunks,
                    vectors: vec![vec![1.0, 0.0]],
                },
            ],
        );
        assert_eq!(ranked.len(), 2);
        assert_eq!(ranked[0].0.search.session_id, "session-2");
        assert_eq!(ranked[0].1.hit.seq, 8);
        assert_eq!(ranked[1].0.search.session_id, "session-1");
        assert!(ranked[0].1.score > ranked[1].1.score);
    }
}
