//! Model-independent retrieval. Ranked candidates are hints; the answer path resolves each source.
use crate::SummaryError;
use localscribe_library_index::{
    DerivedKey, EmbeddingKey, LibraryIndex, PassageSource, RankedPassage,
};
use localscribe_notebook::{
    NotebookListing,
    search::SearchSession,
    semantic_search::{self, Chunk, VectorCache},
};
use sha2::{Digest, Sha256};
use std::{
    collections::{HashMap, HashSet},
    path::Path,
    sync::atomic::{AtomicBool, Ordering},
};

const EXTRA_BYTES: usize = 1_600;
const BATCH: usize = 8;
const MIN_SIMILARITY: f32 = 0.55;

pub struct EmbeddingRecipe {
    name: String,
    dimensions: usize,
}

impl EmbeddingRecipe {
    fn key<'a>(&'a self, session_id: &'a str, version: &'a str) -> EmbeddingKey<'a> {
        EmbeddingKey {
            scope: DerivedKey {
                session_id,
                version,
                recipe: &self.name,
            },
            dimensions: self.dimensions,
        }
    }
}

pub fn embedding_recipe(model_hash: &str, dimensions: usize) -> EmbeddingRecipe {
    EmbeddingRecipe {
        name: format!("local-passages-v1-{model_hash}-{dimensions}"),
        dimensions,
    }
}

struct Window {
    text: String,
    hash: String,
    origins: Vec<usize>,
}

impl Window {
    fn new(text: String, origins: Vec<usize>) -> Self {
        let hash = hex::encode(Sha256::digest(text.as_bytes()));
        Self {
            text,
            hash,
            origins,
        }
    }
}

fn windows(search: &SearchSession, passages: &[RankedPassage]) -> (Vec<Window>, Vec<Chunk>) {
    let chunks = semantic_search::chunks(search);
    let lookup: HashMap<_, _> = passages
        .iter()
        .enumerate()
        .filter(|(_, p)| p.source == PassageSource::Transcript)
        .map(|(i, p)| ((p.seq, p.part_index, p.insertion_id.as_deref()), i))
        .collect();
    let mut result = Vec::new();
    for chunk in &chunks {
        let origins = search.lines[chunk.first_line..=chunk.last_line]
            .iter()
            .filter_map(|line| {
                let seq = if line.insertion_id.is_some() {
                    -1
                } else {
                    line.seq
                };
                lookup
                    .get(&(
                        Some(seq),
                        Some(line.part_index),
                        line.insertion_id.as_deref(),
                    ))
                    .copied()
            })
            .collect();
        result.push(Window::new(chunk.text.clone(), origins));
    }
    for (i, p) in passages
        .iter()
        .enumerate()
        .filter(|(_, p)| p.source != PassageSource::Transcript)
    {
        let mut text = p.text.trim();
        while !text.is_empty() {
            let mut end = text.floor_char_boundary(text.len().min(EXTRA_BYTES));
            if end < text.len()
                && let Some(boundary) = text[..end].rfind(char::is_whitespace)
                && boundary > end / 2
            {
                end = boundary;
            }
            result.push(Window::new(text[..end].to_owned(), vec![i]));
            text = text[end..].trim_start();
        }
    }
    (result, chunks)
}

fn check(cancel: &AtomicBool) -> Result<(), SummaryError> {
    if cancel.load(Ordering::Acquire) {
        Err(SummaryError::Cancelled)
    } else {
        Ok(())
    }
}

/// Reuse prepared windows after a transcript edit, preserving the existing related-search cache.
pub fn transcript_vectors(
    index: Option<&LibraryIndex>,
    listing: &NotebookListing,
    recipe: &EmbeddingRecipe,
    chunks: &[Chunk],
    cancel: &AtomicBool,
    mut embed: impl FnMut(&[&str]) -> Result<Vec<Vec<f32>>, SummaryError>,
) -> Result<Vec<Vec<f32>>, SummaryError> {
    let mut saved = index
        .and_then(|catalog| {
            let (version, _) = catalog.source_state(listing).ok()??;
            catalog
                .passage_vectors(recipe.key(&listing.id, &version))
                .ok()
        })
        .unwrap_or_default();
    let hashes: Vec<_> = chunks
        .iter()
        .map(|chunk| hex::encode(Sha256::digest(chunk.text.as_bytes())))
        .collect();
    let mut seen: HashSet<_> = saved.keys().cloned().collect();
    let missing: Vec<_> = hashes
        .iter()
        .zip(chunks)
        .filter(|(hash, _)| seen.insert((*hash).clone()))
        .collect();
    for batch in missing.chunks(BATCH) {
        check(cancel)?;
        let texts: Vec<_> = batch.iter().map(|(_, chunk)| chunk.text.as_str()).collect();
        let vectors = embed(&texts)?;
        if vectors.len() != batch.len() {
            return Err(SummaryError::Invalid(
                "Incomplete passage embedding batch.".into(),
            ));
        }
        for ((hash, _), v) in batch.iter().zip(vectors) {
            saved.insert((*hash).clone(), v);
        }
    }
    check(cancel)?;
    hashes
        .iter()
        .map(|hash| {
            saved
                .get(hash)
                .cloned()
                .ok_or_else(|| SummaryError::Invalid("Missing passage embedding.".into()))
        })
        .collect()
}

/// Runs only on the local indexing worker. Existing whole-session transcript vectors are reusable
/// when their method and source fingerprint agree. New vectors are stored per distinct text block.
pub fn prepare_vectors(
    index: &LibraryIndex,
    listings: &[NotebookListing],
    recipe: &EmbeddingRecipe,
    legacy: Option<&VectorCache>,
    cancel: &AtomicBool,
    mut embed: impl FnMut(&[&str]) -> Result<Vec<Vec<f32>>, SummaryError>,
) -> Result<(), SummaryError> {
    for listing in listings {
        check(cancel)?;
        let Some((version, stamp)) = index.source_state(listing)? else {
            continue;
        };
        let key = recipe.key(&listing.id, &version);
        if index.vector_manifest(key, &stamp)?.is_some() {
            continue;
        }
        let Some(passages) = index.passages(listing, false)? else {
            continue;
        };
        let Some(search) = index.projected_session(listing)? else {
            continue;
        };
        let (windows, chunks) = windows(&search, &passages);
        let saved = index.passage_vectors(key)?;
        let current: HashSet<_> = windows.iter().map(|w| w.hash.as_str()).collect();
        let stale: Vec<_> = saved
            .keys()
            .filter(|hash| !current.contains(hash.as_str()))
            .cloned()
            .collect();
        index.forget_passage_vectors(key, &stale)?;
        let mut seen: HashSet<_> = saved.keys().map(String::as_str).collect();
        let reused = if windows
            .iter()
            .take(chunks.len())
            .any(|w| !seen.contains(w.hash.as_str()))
        {
            legacy.and_then(|cache| {
                cache
                    .load_with_presence_cancellable(&listing.path, &chunks, Some(cancel))
                    .ok()?
                    .1
            })
        } else {
            None
        };
        if let Some(reused) = reused {
            for (window_batch, vector_batch) in windows[..chunks.len()]
                .chunks(BATCH)
                .zip(reused.chunks(BATCH))
            {
                check(cancel)?;
                let rows: Vec<_> = window_batch
                    .iter()
                    .zip(vector_batch)
                    .filter(|(w, _)| seen.insert(&w.hash))
                    .map(|(w, v)| (w.hash.clone(), v.clone()))
                    .collect();
                if !rows.is_empty() {
                    index.put_passage_vectors(key, &rows)?;
                }
            }
        }
        let missing: Vec<_> = windows
            .iter()
            .filter(|w| !w.origins.is_empty() && seen.insert(&w.hash))
            .collect();
        for batch in missing.chunks(BATCH) {
            check(cancel)?;
            let texts: Vec<_> = batch.iter().map(|w| w.text.as_str()).collect();
            let vectors = embed(&texts)?;
            if vectors.len() != batch.len() {
                return Err(SummaryError::Invalid(
                    "Incomplete passage embedding batch.".into(),
                ));
            }
            let rows: Vec<_> = batch
                .iter()
                .zip(vectors)
                .map(|(w, v)| (w.hash.clone(), v))
                .collect();
            index.put_passage_vectors(key, &rows)?;
        }
        check(cancel)?;
        let manifest: Vec<_> = windows
            .into_iter()
            .enumerate()
            .filter(|(_, window)| !window.origins.is_empty())
            .map(|(i, window)| Origins {
                hash: window.hash,
                passages: window.origins,
                transcript: i < chunks.len(),
            })
            .collect();
        index.save_vector_manifest(
            key,
            &stamp,
            &serde_json::to_string(&manifest).map_err(std::io::Error::other)?,
        )?;
    }
    Ok(())
}

#[derive(serde::Serialize, serde::Deserialize)]
struct Origins {
    hash: String,
    passages: Vec<usize>,
    transcript: bool,
}

/// Limit to caller-admitted meetings and content before scoring. A cold library falls back to
/// lexical results without starting a model. Never build passage vectors on a question request.
pub fn semantic_ranks(
    index: &LibraryIndex,
    listings: &[NotebookListing],
    transcript_only: bool,
    recipe: &EmbeddingRecipe,
    cancel: &AtomicBool,
    limit: usize,
    mut embed_query: impl FnMut() -> Result<Vec<f32>, SummaryError>,
) -> Result<Vec<RankedPassage>, SummaryError> {
    if limit == 0 {
        return Ok(Vec::new());
    }
    let mut top = Vec::new();
    let mut query = None;
    for (number, listing) in listings.iter().enumerate() {
        check(cancel)?;
        let Some((version, stamp)) = index.source_state(listing)? else {
            continue;
        };
        let key = recipe.key(&listing.id, &version);
        let Some(manifest) = index.vector_manifest(key, &stamp)? else {
            continue;
        };
        let origins: Vec<Origins> =
            serde_json::from_str(&manifest).map_err(std::io::Error::other)?;
        if origins.is_empty() {
            continue;
        }
        let saved = index.passage_vectors(key)?;
        let mut scores = HashMap::<usize, f32>::new();
        for window in origins.iter().filter(|w| !transcript_only || w.transcript) {
            check(cancel)?;
            let Some(v) = saved.get(&window.hash) else {
                continue;
            };
            if query.is_none() {
                let v = embed_query()?;
                if v.len() != recipe.dimensions || !v.iter().all(|n| n.is_finite()) {
                    return Err(SummaryError::Invalid("Invalid query embedding.".into()));
                }
                query = Some(v);
            }
            let score: f32 = v
                .iter()
                .zip(query.as_ref().unwrap())
                .map(|(a, b)| a * b)
                .sum();
            if score >= MIN_SIMILARITY {
                for &i in &window.passages {
                    scores
                        .entry(i)
                        .and_modify(|old| *old = old.max(score))
                        .or_insert(score);
                }
            }
        }
        top.extend(
            scores
                .into_iter()
                .map(|(i, score)| (number, i, score, stamp.clone())),
        );
        top.sort_by(|a, b| {
            b.2.total_cmp(&a.2)
                .then_with(|| (a.0, a.1).cmp(&(b.0, b.1)))
        });
        top.truncate(limit);
    }
    // Read text only for winning notebooks; reject a projection replaced after scoring.
    let mut selected = HashMap::new();
    for (n, _, _, stamp) in &top {
        if selected.contains_key(n) {
            continue;
        }
        let listing = &listings[*n];
        if let Some(passages) = index.passages(listing, false)?
            && index
                .source_state(listing)?
                .is_some_and(|(_, current)| current == *stamp)
        {
            selected.insert(*n, passages);
        }
    }
    Ok(top
        .into_iter()
        .filter_map(|(n, i, _, _)| selected.get(&n)?.get(i).cloned())
        .filter(|p| !transcript_only || p.source == PassageSource::Transcript)
        .collect())
}

/// Reserve four of the twelve context notebooks for fallback and comparison.
pub fn ranked_notebooks(
    scope: &[NotebookListing],
    ranked: &[RankedPassage],
    title_query: Option<&str>,
) -> Vec<NotebookListing> {
    let by_id: HashMap<_, _> = scope
        .iter()
        .map(|listing| (listing.id.as_str(), listing))
        .collect();
    let ranked = ranked
        .iter()
        .filter_map(|passage| by_id.get(passage.session_id.as_str()).copied());
    let mut seen = HashSet::new();
    let titles = title_query
        .map(|query| {
            crate::evidence::matching_titles(
                query,
                scope
                    .iter()
                    .map(|listing| (listing.id.as_str(), listing.title.as_str())),
            )
        })
        .unwrap_or_default();
    // Keep a small number of matching titles eligible even if their best
    // passages lost the global ranking to meetings with repetitive content.
    let preferred = ranked
        .clone()
        .chain(scope)
        .filter(|listing| titles.contains(listing.id.as_str()) && seen.insert(&listing.id))
        .take(3)
        .collect::<Vec<_>>();
    preferred
        .into_iter()
        .chain(ranked.filter(|listing| seen.insert(&listing.id)))
        .take(8)
        .cloned()
        .collect()
}

/// Combine independently selected lexical and semantic evidence with reciprocal rank fusion.
pub fn fuse_ask(
    lexical: Vec<RankedPassage>,
    semantic: Vec<RankedPassage>,
    limit: usize,
) -> Vec<RankedPassage> {
    let mut merged: Vec<(RankedPassage, f64)> = Vec::new();
    for list in [lexical, semantic] {
        for (rank, passage) in list.into_iter().enumerate() {
            let weight = 1.0 / (61 + rank) as f64;
            if let Some((_, score)) = merged.iter_mut().find(|(other, _)| *other == passage) {
                *score += weight;
            } else {
                merged.push((passage, weight));
            }
        }
    }
    merged.sort_by(|(_, a), (_, b)| b.total_cmp(a));
    merged.into_iter().take(limit).map(|(p, _)| p).collect()
}

pub fn cache_for_existing_transcript_vectors(
    cache_root: &Path,
    library: &Path,
    model_id: &str,
    model_hash: &str,
    dimensions: usize,
) -> Option<VectorCache> {
    let method = format!("llama-retrieval-v1-{model_id}-{model_hash}-{dimensions}");
    VectorCache::open_read_only(cache_root, library, &method, dimensions).ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use localscribe_notebook::Notebook;
    use serde_json::json;
    use std::{cell::Cell, fs};

    #[test]
    fn warm_and_incremental_vectors_preserve_permission_and_source_scope() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let notes = |id: &str, text: &str| {
            fs::write(
                root.join("sessions")
                    .join(id)
                    .join("notebook/notebook.json"),
                json!({"schemaVersion":1,"notes":text}).to_string(),
            )
            .unwrap()
        };
        for (id, note) in [
            ("alpha", "Le budget initial est approuvé."),
            ("hidden", "Le budget confidentiel est confirmé."),
        ] {
            let dir = root.join("sessions").join(id);
            fs::create_dir_all(dir.join("notebook")).unwrap();
            fs::write(
                dir.join("session.json"),
                json!({"schemaVersion":4,"id":id,"endedAtUtc":"2026-07-14T10:00:00Z"}).to_string(),
            )
            .unwrap();
            fs::write(dir.join("transcript.jsonl"),json!({"kind":"segment","source":"Local","seq":1,"startMs":100,"endMs":300,"text":"The team approved a June delivery."}).to_string()).unwrap();
            notes(id, note);
        }
        let all = Notebook::discover(root).unwrap();
        let scope = vec![all.iter().find(|l| l.id == "alpha").unwrap().clone()];
        let cancel = AtomicBool::new(false);
        let mut ix = LibraryIndex::open(root).unwrap();
        assert_eq!(ix.reconcile(&all, &cancel).unwrap().indexed, 2);
        let recipe = embedding_recipe("test", 2);
        let generated = Cell::new(0);
        let queries = Cell::new(0);
        let embed = |texts: &[&str]| {
            generated.set(generated.get() + texts.len());
            Ok(texts
                .iter()
                .map(|t| {
                    if t.contains("budget") {
                        vec![1., 0.]
                    } else {
                        vec![0., 1.]
                    }
                })
                .collect())
        };
        let ranks = |ix: &LibraryIndex, scope: &[NotebookListing], speech| {
            semantic_ranks(ix, scope, speech, &recipe, &cancel, 10, || {
                queries.set(queries.get() + 1);
                Ok(vec![1., 0.])
            })
            .unwrap()
        };
        assert!(ranks(&ix, &scope, false).is_empty());
        assert_eq!(queries.get(), 0);
        prepare_vectors(&ix, &all, &recipe, None, &cancel, embed).unwrap();
        assert_eq!(generated.get(), 4);
        prepare_vectors(&ix, &all, &recipe, None, &cancel, embed).unwrap();
        assert_eq!(generated.get(), 4);
        let semantic = ranks(&ix, &scope, false);
        assert_eq!(semantic.len(), 1);
        assert_eq!(semantic[0].source, PassageSource::Note);
        assert_eq!(semantic[0].session_id, "alpha");
        assert!(ranks(&ix, &scope, true).is_empty());
        let lex = ix.ranked("budget", &scope, false, 10).unwrap();
        assert_eq!(fuse_ask(lex, semantic, 10).len(), 1);
        let old = ranks(&ix, &scope, false);
        notes("alpha", "Le nouveau budget est en attente.");
        assert!(ranks(&ix, &scope, false).is_empty());
        assert_eq!(ix.reconcile(&all, &cancel).unwrap().indexed, 2);
        prepare_vectors(&ix, &all, &recipe, None, &cancel, embed).unwrap();
        assert_eq!(generated.get(), 5);
        let new = ranks(&ix, &scope, false);
        assert_ne!(old[0].fingerprint, new[0].fingerprint);
        assert!(new.iter().all(|p| p.session_id == "alpha"));
        let projected = ix.projected_session(&scope[0]).unwrap().unwrap();
        let chunks = semantic_search::chunks(&projected);
        assert_eq!(
            transcript_vectors(Some(&ix), &scope[0], &recipe, &chunks, &cancel, embed).unwrap(),
            [vec![0., 1.]]
        );
        assert_eq!(generated.get(), 5);
        let stopped = AtomicBool::new(true);
        assert!(matches!(
            prepare_vectors(
                &ix,
                &scope,
                &embedding_recipe("other", 2),
                None,
                &stopped,
                embed
            ),
            Err(SummaryError::Cancelled)
        ));
        assert!(
            semantic_ranks(
                &ix,
                &scope,
                false,
                &embedding_recipe("other", 2),
                &cancel,
                10,
                || panic!("cold query started an engine")
            )
            .unwrap()
            .is_empty()
        );
    }
}
