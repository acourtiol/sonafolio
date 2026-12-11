//! Local related-passage search. A worker owns the warm model and serializes requests.
pub(super) use sonafolio_assistant::retrieval::fuse_ask;
use sonafolio_assistant::{
    SummaryError,
    embeddings::{InputKind, Session},
};
use sonafolio_library_index::{LibraryIndex, RankedPassage};
use sonafolio_notebook::{
    NotebookListing,
    search::{SearchHit, SearchQuery},
    semantic_search::{self, Chunk, ScoredHit, VectorCache},
};
use sonafolio_speech::managed_runtime::Compute;
use sonafolio_speech::{
    calibration::local_engine_signature, catalog::EmbeddingModel, verify_embedding_model,
};
use std::{
    collections::HashMap,
    fs, io,
    path::{Path, PathBuf},
    sync::{
        Arc, Condvar, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering::Relaxed},
        mpsc::{self, Receiver, SyncSender},
    },
    thread,
    time::{Duration, SystemTime},
};

const IDLE_RELEASE: Duration = Duration::from_secs(90);
pub(super) const RESULT_LIMIT: usize = 40;
const MAX_QUERY_BYTES: usize = 1800;

#[derive(Clone, PartialEq, Eq)]
pub(super) struct Configuration {
    pub accelerators: Vec<(Compute, PathBuf)>,
    pub cpu_executable: PathBuf,
    pub weights: PathBuf,
    pub model: EmbeddingModel,
    pub device: String,
}

#[derive(PartialEq, Eq)]
struct ParityAttestation {
    configuration: Configuration,
    signature: String,
    devices: Vec<String>,
}

// Keep only the most recent successful test in memory. Idle release still shuts down
// the model process and nothing from a private transcript enters this cache.
static PARITY_ATTESTATION: Mutex<Option<ParityAttestation>> = Mutex::new(None);

pub(super) struct Material {
    pub library: PathBuf,
    pub known_paths: Vec<PathBuf>,
    pub sessions: Vec<NotebookListing>,
    pub query: SearchQuery,
    pub exact: HashMap<String, Vec<SearchHit>>,
}

pub(super) struct RelatedResult {
    pub title: String,
    pub path: PathBuf,
    pub hits: Vec<SearchHit>,
}

pub(super) struct Output {
    pub results: Vec<RelatedResult>,
    pub indexed: usize,
    pub total: usize,
}

pub(super) struct Progress {
    completed: AtomicUsize,
    pub total: usize,
}

impl Progress {
    pub fn completed(&self) -> usize {
        self.completed.load(Relaxed)
    }
}

pub(super) struct Ticket {
    pub progress: Arc<Progress>,
    pub result: Receiver<Result<Output, SummaryError>>,
}

struct Work {
    config: Configuration,
    cache_root: PathBuf,
    material: Material,
    progress: Arc<Progress>,
    cancel: Arc<AtomicBool>,
    reply: SyncSender<Result<Output, SummaryError>>,
}

#[derive(Default)]
struct Waiting {
    work: Option<Work>,
    cancel: Option<Arc<AtomicBool>>,
    closed: bool,
}

type Mailbox = (Mutex<Waiting>, Condvar);

pub(super) struct Worker(Arc<Mailbox>);

impl Worker {
    pub fn start() -> io::Result<Self> {
        let mailbox = Arc::new(Mailbox::default());
        let incoming = Arc::clone(&mailbox);
        thread::Builder::new()
            .name("sonafolio-related-search".into())
            .spawn(move || run_worker(&incoming))?;
        Ok(Self(mailbox))
    }

    pub fn submit(&self, config: Configuration, cache_root: PathBuf, material: Material) -> Ticket {
        let (reply, result) = mpsc::sync_channel(1);
        let progress = Arc::new(Progress {
            completed: AtomicUsize::new(0),
            total: material.sessions.len(),
        });
        let cancel = Arc::new(AtomicBool::new(false));
        let (waiting, wake) = self.0.as_ref();
        let mut waiting = waiting.lock().unwrap_or_else(|error| error.into_inner());
        if let Some(previous) = waiting.cancel.replace(Arc::clone(&cancel)) {
            previous.store(true, Relaxed);
        }
        waiting.work = Some(Work {
            config,
            cache_root,
            material,
            progress: Arc::clone(&progress),
            cancel,
            reply,
        });
        wake.notify_one();
        Ticket { progress, result }
    }

    pub fn cancel(&self) {
        let (waiting, _) = self.0.as_ref();
        let mut waiting = waiting.lock().unwrap_or_else(|error| error.into_inner());
        if let Some(cancel) = waiting.cancel.take() {
            cancel.store(true, Relaxed);
        }
        waiting.work = None;
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        self.cancel();
        let (waiting, wake) = self.0.as_ref();
        waiting
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .closed = true;
        wake.notify_one();
    }
}

struct Loaded {
    configuration: Configuration,
    stamp: Vec<Option<SystemTime>>,
    session: Session,
    accelerator: Option<usize>,
}

fn run_worker(mailbox: &Mailbox) {
    let mut loaded = None;
    loop {
        let (waiting, wake) = mailbox;
        let waiting = waiting.lock().unwrap_or_else(|error| error.into_inner());
        let ready = |waiting: &mut Waiting| !waiting.closed && waiting.work.is_none();
        let mut waiting = if loaded.is_some() {
            wake.wait_timeout_while(waiting, IDLE_RELEASE, ready)
                .unwrap_or_else(|error| error.into_inner())
                .0
        } else {
            wake.wait_while(waiting, ready)
                .unwrap_or_else(|error| error.into_inner())
        };
        if waiting.closed {
            return;
        }
        let work = waiting.work.take();
        drop(waiting);
        if let Some(work) = work {
            let result = run(&mut loaded, &work);
            if result.is_err() {
                loaded = None;
            }
            let _ = work.reply.try_send(result);
        } else {
            loaded = None;
        }
    }
}

fn run(loaded: &mut Option<Loaded>, work: &Work) -> Result<Output, SummaryError> {
    check(&work.cancel)?;
    let total = work.material.sessions.len();
    let model = work.config.model;
    let dimensions = model.dimensions();
    let method = format!(
        "llama-retrieval-v1-{}-{}-{dimensions}",
        model.component_id(),
        model.sha256()
    );
    let cache = VectorCache::new(
        &work.cache_root,
        &work.material.library,
        &method,
        dimensions,
    )
    .ok();
    if let Some(cache) = &cache {
        let _ = cache.prune(&work.material.known_paths);
    }
    if total == 0 {
        return Ok(Output {
            results: Vec::new(),
            indexed: 0,
            total,
        });
    }
    let query = &work.material.query.text;
    let query = &query[..query.floor_char_boundary(MAX_QUERY_BYTES)];
    let query_vector = embed(
        loaded,
        &work.config,
        InputKind::Query,
        &[query],
        &work.cancel,
    )?
    .pop()
    .ok_or_else(|| {
        SummaryError::Generation("The local search model did not return a query vector.".into())
    })?;
    let mut ranked = Vec::<(usize, ScoredHit)>::new();
    let mut indexed = 0;
    let mut rebuild_failed = false;
    let catalog =
        sonafolio_library_index::LibraryIndex::open_read_only(&work.material.library).ok();
    for (index, candidate) in work.material.sessions.iter().enumerate() {
        check(&work.cancel)?;
        let Ok(search) = crate::library_catalog::projected(catalog.as_ref(), candidate) else {
            work.progress.completed.store(index + 1, Relaxed);
            continue;
        };
        let chunks = semantic_search::chunks(&search);
        if chunks.is_empty() {
            indexed += 1;
        } else {
            let vectors = match cache
                .as_ref()
                .and_then(|cache| cache.load(&candidate.path, &chunks).ok().flatten())
            {
                Some(saved) => Some(saved),
                None if rebuild_failed => None,
                None => match embed_passages(loaded, work, catalog.as_ref(), candidate, &chunks) {
                    Ok(vectors) => {
                        if let Some(cache) = &cache {
                            let _ = cache.save(&candidate.path, &chunks, &vectors);
                        }
                        Some(vectors)
                    }
                    Err(SummaryError::Cancelled) => return Err(SummaryError::Cancelled),
                    Err(_) => {
                        *loaded = None;
                        rebuild_failed = true;
                        None
                    }
                },
            };
            if let Some(vectors) = vectors {
                let exact = work
                    .material
                    .exact
                    .get(&search.session_id)
                    .map_or(&[][..], Vec::as_slice);
                ranked.extend(
                    semantic_search::related(&query_vector, &search, &chunks, &vectors, exact)
                        .into_iter()
                        .map(|hit| (index, hit)),
                );
                if ranked.len() > RESULT_LIMIT * 2 {
                    keep_best(&mut ranked);
                }
                indexed += 1;
            }
        }
        work.progress.completed.store(index + 1, Relaxed);
    }
    keep_best(&mut ranked);
    let mut groups = Vec::<RelatedResult>::new();
    let mut positions = HashMap::<usize, usize>::new();
    for (index, hit) in ranked {
        let position = *positions.entry(index).or_insert_with(|| {
            let candidate = &work.material.sessions[index];
            let position = groups.len();
            groups.push(RelatedResult {
                title: candidate.title.clone(),
                path: candidate.path.clone(),
                hits: Vec::new(),
            });
            position
        });
        groups[position].hits.push(hit.hit);
    }
    Ok(Output {
        results: groups,
        indexed,
        total,
    })
}

fn embed_passages(
    loaded: &mut Option<Loaded>,
    work: &Work,
    catalog: Option<&LibraryIndex>,
    listing: &NotebookListing,
    chunks: &[Chunk],
) -> Result<Vec<Vec<f32>>, SummaryError> {
    let dimensions = work.config.model.dimensions();
    let recipe =
        sonafolio_assistant::retrieval::embedding_recipe(work.config.model.sha256(), dimensions);
    sonafolio_assistant::retrieval::transcript_vectors(
        catalog,
        listing,
        &recipe,
        chunks,
        &work.cancel,
        |texts| {
            embed(
                loaded,
                &work.config,
                InputKind::Passage,
                texts,
                &work.cancel,
            )
        },
    )
}

fn keep_best(ranked: &mut Vec<(usize, ScoredHit)>) {
    ranked.sort_by(|(ai, a), (bi, b)| {
        b.score
            .total_cmp(&a.score)
            .then_with(|| ai.cmp(bi))
            .then_with(|| a.hit.start_ms.cmp(&b.hit.start_ms))
    });
    ranked.truncate(RESULT_LIMIT);
}

fn connection<'a>(
    loaded: &'a mut Option<Loaded>,
    config: &Configuration,
    cancel: &AtomicBool,
) -> Result<&'a mut Session, SummaryError> {
    let stamp: Vec<_> = config
        .accelerators
        .iter()
        .map(|(_, path)| modified(path))
        .chain([modified(&config.cpu_executable), modified(&config.weights)])
        .collect();
    if !loaded.as_ref().is_some_and(|loaded| {
        loaded.configuration == *config
            && loaded.stamp == stamp
            && stamp.iter().all(Option::is_some)
    }) {
        *loaded = None;
        verify_embedding_model(config.model, &config.weights, cancel).map_err(|error| {
            if error.kind() == io::ErrorKind::Interrupted {
                SummaryError::Cancelled
            } else {
                SummaryError::Generation("The local search model could not be verified.".into())
            }
        })?;
        let (session, accelerator) = next_session(config, 0, cancel)?;
        *loaded = Some(Loaded {
            configuration: config.clone(),
            stamp,
            session,
            accelerator,
        });
    }
    Ok(&mut loaded.as_mut().expect("the local model is ready").session)
}

fn cpu_session(config: &Configuration, cancel: &AtomicBool) -> Result<Session, SummaryError> {
    Session::start(
        &config.cpu_executable,
        &config.weights,
        config.model.into(),
        config.model.dimensions(),
        cancel,
    )
}

fn next_session(
    config: &Configuration,
    start: usize,
    cancel: &AtomicBool,
) -> Result<(Session, Option<usize>), SummaryError> {
    for (index, (backend, executable)) in config.accelerators.iter().enumerate().skip(start) {
        check(cancel)?;
        match accelerated_session(config, *backend, executable, cancel) {
            Ok(session) => return Ok((session, Some(index))),
            Err(SummaryError::Cancelled) => return Err(SummaryError::Cancelled),
            Err(_) => {}
        }
    }
    check(cancel)?;
    cpu_session(config, cancel).map(|session| (session, None))
}

fn accelerated_session(
    config: &Configuration,
    backend: Compute,
    executable: &Path,
    cancel: &AtomicBool,
) -> Result<Session, SummaryError> {
    let signature = parity_signature(config, backend, executable);
    let mut session = Session::start_with_gpu_offload(
        executable,
        &config.weights,
        config.model.into(),
        config.model.dimensions(),
        backend,
        cancel,
    )?;
    if !session.reports_gpu_backend(backend) {
        return Err(SummaryError::Generation(
            "The local embedding server did not confirm the requested graphics backend.".into(),
        ));
    }
    let attestation = signature.map(|signature| ParityAttestation {
        configuration: config.clone(),
        signature,
        devices: session.gpu_devices().to_vec(),
    });
    if !attestation.as_ref().is_some_and(parity_cached) {
        session.verify_gpu_parity(&config.cpu_executable, &config.weights, cancel)?;
        if let Some(attestation) = attestation
            && parity_signature(config, backend, executable).as_ref()
                == Some(&attestation.signature)
        {
            *PARITY_ATTESTATION
                .lock()
                .unwrap_or_else(|error| error.into_inner()) = Some(attestation);
        }
    }
    Ok(session)
}

fn embed(
    loaded: &mut Option<Loaded>,
    config: &Configuration,
    kind: InputKind,
    texts: &[&str],
    cancel: &AtomicBool,
) -> Result<Vec<Vec<f32>>, SummaryError> {
    connection(loaded, config, cancel)?;
    loop {
        let active = loaded.as_mut().expect("the local model is ready");
        let result = active.session.embed(kind, texts, cancel);
        let Some(index) = active.accelerator.filter(|_| {
            result
                .as_ref()
                .is_err_and(|error| !matches!(error, SummaryError::Cancelled))
        }) else {
            return result;
        };
        let stamp = std::mem::take(&mut active.stamp);
        *loaded = None;
        let mut attestation = PARITY_ATTESTATION
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if attestation
            .as_ref()
            .is_some_and(|entry| entry.configuration == *config)
        {
            *attestation = None;
        }
        drop(attestation);
        let (session, accelerator) = next_session(config, index + 1, cancel)?;
        *loaded = Some(Loaded {
            configuration: config.clone(),
            stamp,
            session,
            accelerator,
        });
    }
}

fn parity_cached(attestation: &ParityAttestation) -> bool {
    PARITY_ATTESTATION
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .as_ref()
        == Some(attestation)
}

fn parity_signature(config: &Configuration, backend: Compute, executable: &Path) -> Option<String> {
    let identity = format!(
        "embedding-parity-v1|{}|{}|{}|{}",
        backend.as_str(),
        config.model.sha256(),
        config.model.dimensions(),
        config.device,
    );
    let cpu = local_engine_signature(&config.cpu_executable, &config.weights, &identity).ok()?;
    local_engine_signature(executable, &config.weights, &cpu).ok()
}

fn modified(path: &Path) -> Option<SystemTime> {
    fs::metadata(path).ok()?.modified().ok()
}

fn check(cancel: &AtomicBool) -> Result<(), SummaryError> {
    if cancel.load(Relaxed) {
        Err(SummaryError::Cancelled)
    } else {
        Ok(())
    }
}

pub(super) fn ask_ranks(
    config: &Configuration,
    library: &Path,
    listings: &[NotebookListing],
    question: &str,
    cancel: &AtomicBool,
) -> Result<Vec<RankedPassage>, SummaryError> {
    let Ok(catalog) = LibraryIndex::open_read_only(library) else {
        return Ok(Vec::new());
    };
    let dimensions = config.model.dimensions();
    let recipe =
        sonafolio_assistant::retrieval::embedding_recipe(config.model.sha256(), dimensions);
    let mut loaded = None;
    let query = &question[..question.floor_char_boundary(MAX_QUERY_BYTES)];
    sonafolio_assistant::retrieval::semantic_ranks(
        &catalog,
        listings,
        false,
        &recipe,
        cancel,
        RESULT_LIMIT,
        || {
            embed(&mut loaded, config, InputKind::Query, &[query], cancel)?
                .pop()
                .ok_or_else(|| {
                    SummaryError::Generation(
                        "The local search model did not return a query vector.".into(),
                    )
                })
        },
    )
}

pub(super) fn prepare_catalog_embeddings(
    config: &Configuration,
    catalog: &LibraryIndex,
    listings: &[NotebookListing],
    cancel: &AtomicBool,
) -> Result<(), SummaryError> {
    let dimensions = config.model.dimensions();
    let recipe =
        sonafolio_assistant::retrieval::embedding_recipe(config.model.sha256(), dimensions);
    let legacy = crate::preferences::preference_file().and_then(|path| {
        sonafolio_assistant::retrieval::cache_for_existing_transcript_vectors(
            &path.parent()?.join("semantic-search"),
            catalog.root(),
            config.model.component_id(),
            config.model.sha256(),
            dimensions,
        )
    });
    let mut loaded = None;
    sonafolio_assistant::retrieval::prepare_vectors(
        catalog,
        listings,
        &recipe,
        legacy.as_ref(),
        cancel,
        |texts| embed(&mut loaded, config, InputKind::Passage, texts, cancel),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn embedding_attestation_changes_with_driver_backend_or_model_file() {
        let temporary = tempfile::tempdir().unwrap();
        let accelerator = temporary.path().join("llama-server");
        let config = Configuration {
            accelerators: vec![(Compute::Cuda, accelerator.clone())],
            cpu_executable: temporary.path().join("cpu/llama-server"),
            weights: temporary.path().join("weights.gguf"),
            model: EmbeddingModel::Qwen3,
            device: "GPU A, driver 1".into(),
        };
        fs::write(&accelerator, b"runtime").unwrap();
        fs::create_dir(config.cpu_executable.parent().unwrap()).unwrap();
        fs::write(&config.cpu_executable, b"CPU runtime").unwrap();
        fs::write(&config.weights, b"model").unwrap();
        let original = parity_signature(&config, Compute::Cuda, &accelerator).unwrap();
        assert_ne!(
            parity_signature(&config, Compute::Vulkan, &accelerator).unwrap(),
            original
        );

        let mut changed = config.clone();
        changed.device = "GPU A, driver 2".into();
        assert_ne!(
            parity_signature(&changed, Compute::Cuda, &accelerator).unwrap(),
            original
        );

        fs::write(&config.weights, b"new model").unwrap();
        let new_model = parity_signature(&config, Compute::Cuda, &accelerator).unwrap();
        assert_ne!(new_model, original);
        fs::write(&config.cpu_executable, b"new CPU runtime").unwrap();
        assert_ne!(
            parity_signature(&config, Compute::Cuda, &accelerator).unwrap(),
            new_model
        );
    }
}
