//! One low-priority index writer for the local library currently open in the desktop app.
use crate::{Reader, appearance::language, button};
use gpui::{Context, Role, div, prelude::*};
use notify::{Config, EventKind, RecommendedWatcher, RecursiveMode, Watcher};
use sonafolio_library_index::LibraryIndex;
use sonafolio_notebook::{
    Notebook, NotebookListing,
    search::{SearchQuery, SearchSession},
};
use std::{
    collections::HashSet,
    io,
    path::{Path, PathBuf},
    sync::{
        Arc, Condvar, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    thread,
    time::Duration,
};

pub(super) fn candidates(
    index: Option<&LibraryIndex>,
    listings: &[NotebookListing],
    query: &SearchQuery,
    transcript_only: bool,
) -> Option<HashSet<String>> {
    Some(
        index?
            .exact_candidates(query, listings, transcript_only)
            .ok()?
            .into_iter()
            .collect(),
    )
}

pub(super) fn projected(
    index: Option<&LibraryIndex>,
    listing: &NotebookListing,
) -> io::Result<SearchSession> {
    if let Some(session) =
        index.and_then(|catalog| catalog.projected_session(listing).ok().flatten())
    {
        return Ok(session);
    }
    Ok(SearchSession::from(&Notebook::open(&listing.path)?))
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Operation {
    Refresh,
    Rebuild,
    Clear,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Status {
    Pending,
    Working,
    Ready(usize, usize),
    Cleared,
    ClearFailed,
    Unavailable,
}

struct State {
    pending: Option<Operation>,
    enabled: bool,
    paused: bool,
    stopped: bool,
    status: Status,
    embedding: Option<crate::semantic_search::Configuration>,
}

struct Signal {
    state: Mutex<State>,
    wake: Condvar,
    cancel: AtomicBool,
    revision: AtomicU64,
}

impl Signal {
    fn request(&self, op: Operation) {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if op == Operation::Refresh {
            if !state.enabled || state.pending.is_some() {
                return;
            }
        } else {
            state.enabled = op == Operation::Rebuild;
            self.cancel.store(true, Ordering::Release);
        }
        state.pending = Some(op);
        self.wake.notify_one();
    }

    fn set_status(&self, status: Status) {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if state.status != status {
            state.status = status;
            self.revision.fetch_add(1, Ordering::Relaxed);
        }
    }

    fn next(&self) -> Option<Operation> {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            if state.stopped {
                return None;
            }
            if !state.paused && state.pending == Some(Operation::Refresh) {
                state = self
                    .wake
                    .wait_timeout(state, Duration::from_millis(250))
                    .unwrap_or_else(|e| e.into_inner())
                    .0;
                if state.stopped || state.paused {
                    continue;
                }
            }
            if !state.paused
                && let Some(op) = state.pending.take()
            {
                self.cancel.store(false, Ordering::Release);
                return Some(op);
            }
            let (s, wait) = self
                .wake
                .wait_timeout(state, Duration::from_secs(300))
                .unwrap_or_else(|e| e.into_inner());
            state = s;
            if wait.timed_out() && state.enabled && state.pending.is_none() {
                state.pending = Some(Operation::Refresh);
            }
        }
    }
}

pub(super) struct Monitor {
    root: PathBuf,
    signal: Arc<Signal>,
}

impl Monitor {
    fn start(
        root: PathBuf,
        paused: bool,
        embedding: Option<crate::semantic_search::Configuration>,
    ) -> Self {
        let policy = sonafolio_library_index::indexing_enabled(&root);
        let enabled = matches!(policy, Ok(true));
        let signal = Arc::new(Signal {
            state: Mutex::new(State {
                pending: enabled.then_some(Operation::Refresh),
                enabled,
                paused,
                stopped: false,
                status: match policy {
                    Ok(true) => Status::Pending,
                    Ok(false) => Status::Cleared,
                    Err(_) => Status::Unavailable,
                },
                embedding,
            }),
            wake: Condvar::new(),
            cancel: AtomicBool::new(false),
            revision: AtomicU64::new(0),
        });
        let worker = signal.clone();
        let folder = root.clone();
        if thread::Builder::new()
            .name("sonafolio-library-index".into())
            .spawn(move || {
                let mut watcher = None;
                while let Some(op) = worker.next() {
                    worker.set_status(Status::Working);
                    let result = (|| -> io::Result<Status> {
                        let policy = sonafolio_library_index::IndexSettings::lock(&folder)?;
                        if op == Operation::Clear {
                            watcher = None;
                            policy.disable()?;
                            policy.clear(&folder)?;
                            return Ok(Status::Cleared);
                        }
                        if op == Operation::Refresh && !policy.enabled()? {
                            watcher = None;
                            return Ok(Status::Cleared);
                        }
                        if op == Operation::Rebuild {
                            policy.disable()?;
                            policy.clear(&folder)?;
                            policy.enable()?;
                        }
                        let mut index = LibraryIndex::open(&folder)?;
                        if watcher.is_none() {
                            watcher = watch(&folder, &worker);
                        }
                        let listings = Notebook::discover(&folder)?;
                        let coverage = index.reconcile(&listings, &worker.cancel)?;
                        let config = worker
                            .state
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .embedding
                            .clone();
                        if let Some(config) = config
                            && !coverage.cancelled
                        {
                            worker.set_status(Status::Ready(coverage.indexed, listings.len()));
                            let _ = crate::semantic_search::prepare_catalog_embeddings(
                                &config,
                                &index,
                                &listings,
                                &worker.cancel,
                            );
                        }
                        Ok(Status::Ready(coverage.indexed, listings.len()))
                    })();
                    if op == Operation::Clear || !worker.cancel.load(Ordering::Acquire) {
                        worker.set_status(result.unwrap_or(if op == Operation::Clear {
                            Status::ClearFailed
                        } else {
                            Status::Unavailable
                        }));
                    }
                }
            })
            .is_err()
        {
            signal.set_status(Status::Unavailable);
        }
        Self { root, signal }
    }

    fn configure(&self, paused: bool, embedding: Option<crate::semantic_search::Configuration>) {
        let mut state = self.signal.state.lock().unwrap_or_else(|e| e.into_inner());
        if embedding != state.embedding {
            state.embedding = embedding;
            self.signal.cancel.store(true, Ordering::Release);
            if state.enabled && state.pending.is_none() {
                state.pending = Some(Operation::Refresh);
            }
            self.signal.wake.notify_one();
        }
        if paused == state.paused {
            return;
        }
        state.paused = paused;
        if paused {
            self.signal.cancel.store(true, Ordering::Release);
            if state.enabled && state.pending.is_none() {
                state.pending = Some(Operation::Refresh);
            }
        }
        self.signal.wake.notify_one();
    }
}

impl Drop for Monitor {
    fn drop(&mut self) {
        self.signal
            .state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .stopped = true;
        self.signal.cancel.store(true, Ordering::Release);
        self.signal.wake.notify_one();
    }
}

fn source_changed(root: &Path, path: &Path) -> bool {
    if path.file_name().is_some_and(|f| f == "vocabulary.json") {
        return true;
    }
    let Ok(relative) = path.strip_prefix(root) else {
        return false;
    };
    let mut parts = relative.components();
    let Some(top) = parts.next() else {
        return true;
    };
    if top.as_os_str() == "matters" {
        return parts.count() <= 1 || path.file_name().is_some_and(|f| f == "matter.json");
    }
    if top.as_os_str() != "sessions" {
        return false;
    }
    if parts.count() <= 1 {
        return true;
    }
    matches!(
        path.file_name().and_then(|f| f.to_str()),
        Some(
            "session.json"
                | "meta.json"
                | "transcript.jsonl"
                | "edits.json"
                | "speakers.json"
                | "notebook.json"
                | "minutes.json"
        )
    ) || path
        .parent()
        .and_then(Path::file_name)
        .is_some_and(|f| f == "slides")
}

fn watch(root: &Path, signal: &Arc<Signal>) -> Option<RecommendedWatcher> {
    let events = Arc::clone(signal);
    let folder = root.to_path_buf();
    let mut watcher = RecommendedWatcher::new(
        move |result: notify::Result<notify::Event>| {
            let changed = result.map_or(true, |e| {
                e.need_rescan()
                    || (!matches!(e.kind, EventKind::Access(_))
                        && e.paths.iter().any(|p| source_changed(&folder, p)))
            });
            if changed {
                events.request(Operation::Refresh);
            }
        },
        Config::default().with_follow_symlinks(false),
    )
    .ok()?;
    watcher.watch(root, RecursiveMode::Recursive).ok()?;
    if let Some(settings) = sonafolio_notebook::vocabulary::store::user_settings_dir() {
        let _ = watcher.watch(&settings, RecursiveMode::NonRecursive);
    }
    Some(watcher)
}

impl Reader {
    pub(super) fn sync_library_catalog(&mut self, cx: &mut Context<Self>) {
        let root = self
            .local_recordings_path()
            .filter(|_| self.snapshot.is_none() && self.library.is_none());
        let paused = self.recording.busy_with_audio()
            || self.assistant_queue.has_work()
            || self.speaker_detection_running()
            || self.related_search_working();
        let embedding = self
            .local_setup
            .semantic_enabled()
            .then(|| self.local_setup.semantic_configuration())
            .flatten();
        if self.catalog_monitor.as_ref().map(|m| &m.root) == root.as_ref() {
            if let Some(monitor) = &self.catalog_monitor {
                monitor.configure(paused, embedding);
            }
            return;
        }
        self.catalog_monitor = root.map(|root| Monitor::start(root, paused, embedding));
        let Some(monitor) = &self.catalog_monitor else {
            return;
        };
        let observed = monitor.signal.clone();
        cx.spawn(async move |reader, cx| {
            let mut previous = 0;
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(700))
                    .await;
                let revision = observed.revision.load(Ordering::Relaxed);
                if reader
                    .update(cx, |reader, cx| {
                        let current = reader
                            .catalog_monitor
                            .as_ref()
                            .is_some_and(|m| Arc::ptr_eq(&m.signal, &observed));
                        if current && previous != revision && reader.settings_open {
                            cx.notify();
                        }
                        current
                    })
                    .ok()
                    != Some(true)
                {
                    break;
                }
                previous = revision;
            }
        })
        .detach();
    }

    pub(super) fn render_library_catalog(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let locale = language(cx);
        let mut panel = div().flex().flex_col().gap_2();
        let Some(monitor) = &self.catalog_monitor else {
            return panel;
        };
        let state = monitor
            .signal
            .state
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let message = match state.status {
            Status::Pending | Status::Working if state.paused => {
                locale.text("indexing-paused").to_owned()
            }
            Status::Pending | Status::Working => locale.text("updating-the-search-index").into(),
            Status::Ready(count, total) => locale.message(
                "search-index-of-meetings",
                &[
                    ("count", (count).to_string()),
                    ("total", (total).to_string()),
                ],
            ),
            Status::Cleared => locale
                .text("search-index-cleared-search-reads-the-notebooks")
                .into(),
            Status::ClearFailed => locale.text("could-not-clear-the-search-index-close").into(),
            Status::Unavailable => locale
                .text("search-is-reading-the-notebooks-directly")
                .into(),
        };
        drop(state);
        panel = panel.child(div().id("catalog-status").role(Role::Status).child(message));
        for (id, label, action) in [
            (
                "catalog-rebuild",
                locale.text("rebuild-search-index"),
                Operation::Rebuild,
            ),
            (
                "catalog-clear",
                locale.text("clear-search-index"),
                Operation::Clear,
            ),
        ] {
            panel = panel.child(button(
                id,
                label.into(),
                move |r, c| {
                    if let Some(monitor) = &r.catalog_monitor {
                        monitor.signal.request(action);
                    }
                    c.notify();
                },
                cx,
            ));
        }
        panel
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn notebook_write_requests_a_catalog_refresh() {
        let directory = tempfile::tempdir().unwrap();
        let session = directory.path().join("sessions/meeting");
        std::fs::create_dir_all(&session).unwrap();
        let transcript = session.join("transcript.jsonl");
        std::fs::write(&transcript, "").unwrap();

        let signal = Arc::new(Signal {
            state: Mutex::new(State {
                pending: None,
                enabled: true,
                paused: false,
                stopped: false,
                status: Status::Pending,
                embedding: None,
            }),
            wake: Condvar::new(),
            cancel: AtomicBool::new(false),
            revision: AtomicU64::new(0),
        });
        let _watcher = watch(directory.path(), &signal).expect("watch local notebook library");
        std::fs::write(&transcript, "updated").unwrap();
        let state = signal.state.lock().unwrap();
        let (state, _) = signal
            .wake
            .wait_timeout_while(state, Duration::from_secs(10), |state| {
                state.pending.is_none()
            })
            .unwrap();
        assert!(
            state.pending == Some(Operation::Refresh),
            "a transcript write should refresh the search catalog"
        );
    }
}
