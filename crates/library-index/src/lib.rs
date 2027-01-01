//! Rebuildable, private search index for one Sonafolio library.
//!
//! Notebook files remain authoritative. This database contains a searchable projection and can
//! always be reconstructed by calling [`LibraryIndex::reconcile`].

mod derived;
pub use derived::{DerivedKey, EmbeddingKey};

use rusqlite::{Connection, OpenFlags, OptionalExtension, params, params_from_iter, types::Value};
use sha2::{Digest, Sha256};
use sonafolio_notebook::{
    Notebook, NotebookListing, NotebookMoment, Participant,
    search::{SearchQuery, SearchSession},
};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::{self, ErrorKind},
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
    time::UNIX_EPOCH,
};

const SCHEMA_VERSION: i64 = 5;
const DERIVED_SCHEMA_VERSION: i64 = 4;
const MAX_INDEXED_TEXT: usize = 2_000_000;
const MAX_RESULTS: usize = 500;
const SCOPE_BATCH: usize = 500;

/// Kind of original notebook item represented by a retrieved passage.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PassageSource {
    Transcript,
    Slide,
    Note,
    Moment,
}

impl PassageSource {
    fn parse(value: &str) -> Option<Self> {
        match value {
            "transcript" => Some(Self::Transcript),
            "slide" => Some(Self::Slide),
            "note" => Some(Self::Note),
            "moment" => Some(Self::Moment),
            _ => None,
        }
    }
}

/// A bounded text passage and its stable link back to the notebook that supplied it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RankedPassage {
    pub session_id: String,
    pub version_id: String,
    pub source: PassageSource,
    pub text: String,
    pub start_ms: Option<u64>,
    pub fingerprint: String,
    pub seq: Option<i64>,
    pub part_index: Option<u32>,
    pub insertion_id: Option<String>,
    pub slide_id: Option<String>,
    pub slide_sha256: Option<String>,
    pub moment_id: Option<String>,
    pub paragraph_index: Option<u32>,
    pub offset: Option<usize>,
}

/// Reconciliation coverage. Failures are isolated to the affected meeting.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct IndexCoverage {
    pub total: usize,
    pub indexed: usize,
    pub failed: usize,
    pub cancelled: bool,
}

/// An open, rebuildable local library index.
pub struct LibraryIndex {
    connection: Connection,
    root: PathBuf,
    writable: bool,
    freshness: BTreeMap<String, String>,
}

fn disabled_index_marker(root: &Path) -> io::Result<PathBuf> {
    let directory = sonafolio_notebook::vocabulary::store::user_settings_dir()
        .ok_or_else(|| io::Error::other("The per-user search index settings are unavailable."))?;
    let key = Sha256::digest(root.as_os_str().as_encoded_bytes());
    Ok(directory
        .join("search-index")
        .join(hex::encode(key))
        .join("disabled"))
}

fn marker_enabled(marker: &Path) -> io::Result<bool> {
    match fs::symlink_metadata(marker) {
        Ok(_) => Ok(false),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(true),
        Err(error) => Err(error),
    }
}

pub fn indexing_enabled(root: &Path) -> io::Result<bool> {
    marker_enabled(&disabled_index_marker(&canonical_library(root)?)?)
}

/// Serialize background indexing and user-requested clearing for the same library.
pub struct IndexSettings {
    marker: PathBuf,
    _lease: fs::File,
}

impl IndexSettings {
    pub fn lock(root: &Path) -> io::Result<Self> {
        let marker = disabled_index_marker(&canonical_library(root)?)?;
        let directory = marker.parent().expect("settings marker has a parent");
        fs::create_dir_all(directory)?;
        let _lease = sonafolio_notebook::lock_session(directory)?;
        Ok(Self { marker, _lease })
    }

    pub fn enabled(&self) -> io::Result<bool> {
        marker_enabled(&self.marker)
    }

    pub fn disable(&self) -> io::Result<()> {
        match fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&self.marker)
        {
            Ok(marker) => marker.sync_all(),
            Err(error) if error.kind() == ErrorKind::AlreadyExists => Ok(()),
            Err(error) => Err(error),
        }
    }

    pub fn clear(&self, root: &Path) -> io::Result<()> {
        let root = canonical_library(root)?;
        if self.marker != disabled_index_marker(&root)? {
            return Err(invalid_data(
                "Search index settings do not belong to this library.",
            ));
        }
        if root.join(".sonafolio-index").exists() {
            LibraryIndex::open_inner(root)?.clear()?;
        }
        Ok(())
    }

    pub fn enable(&self) -> io::Result<()> {
        match fs::remove_file(&self.marker) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == ErrorKind::NotFound => Ok(()),
            Err(error) => Err(error),
        }
    }
}

impl LibraryIndex {
    /// Open a writable index on the local library volume, outside all session folders.
    pub fn open(root: &Path) -> io::Result<Self> {
        let root = canonical_library(root)?;
        if !marker_enabled(&disabled_index_marker(&root)?)? {
            return Err(io::Error::new(
                ErrorKind::NotFound,
                "The search index is disabled.",
            ));
        }
        Self::open_inner(root)
    }

    fn open_inner(root: PathBuf) -> io::Result<Self> {
        if remote_mount(&root) {
            return Err(io::Error::new(
                ErrorKind::Unsupported,
                "A writable search index requires a local notebook library.",
            ));
        }
        let directory = root.join(".sonafolio-index");
        if let Ok(metadata) = fs::symlink_metadata(&directory)
            && (!metadata.file_type().is_dir() || metadata.file_type().is_symlink())
        {
            return Err(invalid_data(
                "The private search index directory must be a real directory.",
            ));
        }
        fs::create_dir_all(&directory)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&directory, fs::Permissions::from_mode(0o700))?;
        }
        let directory = directory.canonicalize()?;
        if directory.parent() != Some(root.as_path()) {
            return Err(invalid_data(
                "The search index directory is outside this library.",
            ));
        }
        let database = directory.join("index.sqlite3");
        reject_database_symlink(&database)?;
        reject_database_symlink(&directory.join("index.sqlite3-wal"))?;
        reject_database_symlink(&directory.join("index.sqlite3-shm"))?;
        let mut connection = Connection::open(&database).map_err(sql_error)?;
        let setup = configure_index(&mut connection);
        if setup.as_ref().is_err_and(is_corruption_error) {
            drop(connection);
            quarantine_corrupt_index(&directory)?;
            connection = Connection::open(&database).map_err(sql_error)?;
            configure_index(&mut connection)?;
        } else {
            setup?;
        }
        Ok(Self {
            connection,
            root,
            writable: true,
            freshness: BTreeMap::new(),
        })
    }

    /// Open an existing cache without creating or changing any index data.
    pub fn open_read_only(root: &Path) -> io::Result<Self> {
        let root = canonical_library(root)?;
        if !marker_enabled(&disabled_index_marker(&root)?)? {
            return Err(io::Error::new(
                ErrorKind::NotFound,
                "The search index is disabled.",
            ));
        }
        if remote_mount(&root) {
            return Err(io::Error::new(
                ErrorKind::Unsupported,
                "A search index requires a local notebook library.",
            ));
        }
        let directory = root.join(".sonafolio-index");
        if fs::symlink_metadata(&directory).is_ok_and(|metadata| {
            !metadata.file_type().is_dir() || metadata.file_type().is_symlink()
        }) {
            return Err(invalid_data(
                "The private search index directory must be a real directory.",
            ));
        }
        reject_database_symlink(&directory.join("index.sqlite3-wal"))?;
        reject_database_symlink(&directory.join("index.sqlite3-shm"))?;
        ensure_private_directory(&directory)?;
        if !directory
            .canonicalize()
            .is_ok_and(|directory| directory.parent() == Some(root.as_path()))
        {
            return Err(io::Error::new(
                ErrorKind::NotFound,
                "The local search index is unavailable.",
            ));
        }
        let database = directory.join("index.sqlite3");
        reject_database_symlink(&database)?;
        let connection = Connection::open_with_flags(
            &database,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )
        .map_err(sql_error)?;
        check_schema(&connection)?;
        Ok(Self {
            connection,
            root,
            writable: false,
            freshness: BTreeMap::new(),
        })
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn is_writable(&self) -> bool {
        self.writable
    }

    /// Return the indexed version and source stamp only when the listing is still current.
    pub fn source_state(&self, listing: &NotebookListing) -> io::Result<Option<(String, String)>> {
        if !self.is_current(listing)? {
            return Ok(None);
        }
        self.connection
            .query_row(
                "SELECT active_version,source_stamp FROM sessions WHERE id=?1",
                [&listing.id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()
            .map_err(sql_error)
    }

    /// Rebuild changed projections and remove deleted meetings in bounded transactions.
    pub fn reconcile(
        &mut self,
        listings: &[NotebookListing],
        cancelled: &AtomicBool,
    ) -> io::Result<IndexCoverage> {
        self.require_writable()?;
        let mut coverage = IndexCoverage {
            total: listings.len(),
            ..IndexCoverage::default()
        };
        let mut present = BTreeSet::new();
        let mut listed = BTreeMap::<&str, usize>::new();
        for listing in listings {
            *listed.entry(&listing.id).or_default() += 1;
        }
        for listing in listings {
            if cancelled.load(Ordering::Relaxed) {
                coverage.cancelled = true;
                break;
            }
            if listed[listing.id.as_str()] > 1 {
                coverage.failed += 1;
                continue;
            }
            let path = match listing_directory(&self.root, listing) {
                Ok(path) => path,
                Err(error) => {
                    if retryable_read(&error)
                        && self.has_cached_session(&listing.id, &path_hash(&listing.path), None)?
                    {
                        present.insert(listing.id.clone());
                    }
                    coverage.failed += 1;
                    continue;
                }
            };
            let folder = path_hash(&path);
            let version = match validate_listing_files(&path, &listing.id) {
                Ok(version) => version,
                Err(error) => {
                    if (retryable_read(&error) || error.kind() == ErrorKind::NotFound)
                        && self.has_cached_session(&listing.id, &folder, None)?
                    {
                        present.insert(listing.id.clone());
                    }
                    coverage.failed += 1;
                    continue;
                }
            };
            let before = quick_source_stamp(&path);
            let cached = before.as_ref().ok().and_then(|stamp| {
                self.connection
                    .query_row(
                        "SELECT source_stamp,path_hash FROM sessions WHERE id=?1",
                        [&listing.id],
                        |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
                    )
                    .optional()
                    .ok()
                    .flatten()
                    .map(|(stored, stored_path)| stored == *stamp && stored_path == folder)
            });
            if cached == Some(true) {
                self.freshness
                    .insert(listing.id.clone(), before.unwrap_or_default());
                present.insert(listing.id.clone());
                coverage.indexed += 1;
                continue;
            }
            let result = Notebook::open(&path).and_then(|book| {
                if book.id != listing.id || book.active_version.trim().is_empty() {
                    return Err(invalid_data("Notebook identity changed while indexing."));
                }
                let signature = before?;
                if signature != source_signature(&path, &book.active_version)? {
                    return Err(io::Error::new(
                        ErrorKind::WouldBlock,
                        "Notebook changed while it was being indexed.",
                    ));
                }
                self.replace_session(&book, &path, &signature, cancelled)?;
                self.freshness.insert(book.id.clone(), signature);
                Ok(())
            });
            match result {
                Err(error)
                    if error.kind() == ErrorKind::Interrupted
                        && cancelled.load(Ordering::Acquire) =>
                {
                    coverage.cancelled = true;
                    break;
                }
                Ok(()) => {
                    present.insert(listing.id.clone());
                    coverage.indexed += 1;
                }
                Err(error) => {
                    if error.kind() != ErrorKind::PermissionDenied
                        && self.has_cached_session(&listing.id, &folder, Some(&version))?
                    {
                        present.insert(listing.id.clone());
                    }
                    coverage.failed += 1;
                }
            }
        }
        if !coverage.cancelled {
            self.prune(&present, &listed)?;
        }
        Ok(coverage)
    }

    /// Find meetings that may match the existing literal, case-folded substring search.
    ///
    /// This deliberately includes an indexed meeting whose cheap freshness check has changed,
    /// so callers can verify it from canonical notebook files instead of missing an edit.
    pub fn exact_candidates(
        &self,
        query: &SearchQuery,
        scope: &[NotebookListing],
        transcript_only: bool,
    ) -> io::Result<Vec<String>> {
        let terms = terms(&query.text);
        if terms.is_empty() {
            return Ok(Vec::new());
        }
        let candidates = self.search_terms(&terms, scope, transcript_only)?;
        let fresh = self.current_map(scope)?;
        let mut result = BTreeSet::new();
        for listing in scope {
            if !sonafolio_notebook::search::listing_passes_facets(listing, query) {
                continue;
            }
            if !fresh.get(&listing.id).copied().unwrap_or(false) || candidates.contains(&listing.id)
            {
                result.insert(listing.id.clone());
            }
        }
        Ok(result.into_iter().collect())
    }

    /// Path-scoped transcript search for a permission-filtered caller such as MCP.
    /// Every permitted path without a matching, current index entry is conservatively returned.
    pub fn exact_transcript_candidates(
        &self,
        query: &str,
        permitted: &[(&str, &Path)],
    ) -> io::Result<Vec<String>> {
        let terms = terms(query);
        if terms.is_empty() || permitted.is_empty() {
            return Ok(Vec::new());
        }
        let permitted_ids = permitted
            .iter()
            .map(|(id, _)| (*id).to_owned())
            .collect::<BTreeSet<_>>();
        let indexed = self.indexed_states(&permitted_ids)?;
        let mut current = BTreeSet::new();
        let mut stale = BTreeSet::new();
        for (id, path) in permitted {
            if !safe_permitted_path(&self.root, path) {
                stale.insert((*id).to_owned());
                continue;
            }
            let stamp = quick_source_stamp(path)?;
            if indexed
                .get(*id)
                .is_some_and(|(_, indexed_stamp, indexed_path)| {
                    indexed_stamp == &stamp && indexed_path == &path_hash(path)
                })
            {
                current.insert((*id).to_owned());
            } else {
                stale.insert((*id).to_owned());
            }
        }
        let mut matching: Option<BTreeSet<String>> = None;
        for term in &terms {
            let mut ids = self.matching_session_ids(term, &current, true)?;
            match &mut matching {
                Some(all) => all.retain(|id| ids.contains(id)),
                None => matching = Some(std::mem::take(&mut ids)),
            }
        }
        let mut result = matching.unwrap_or_default();
        result.extend(stale);
        Ok(result.into_iter().collect())
    }

    /// Find ranked text passages for local AI context. Only listings in `scope` are considered.
    pub fn ranked(
        &self,
        question: &str,
        scope: &[NotebookListing],
        transcript_only: bool,
        limit: usize,
    ) -> io::Result<Vec<RankedPassage>> {
        let terms = terms(question);
        if terms.is_empty() || limit == 0 {
            return Ok(Vec::new());
        }
        let session_ids = scope
            .iter()
            .map(|listing| listing.id.clone())
            .collect::<BTreeSet<_>>();
        if session_ids.is_empty() {
            return Ok(Vec::new());
        }
        let fresh = self.current_map(scope)?;
        let fresh_ids = scope
            .iter()
            .filter(|listing| fresh.get(&listing.id).copied().unwrap_or(false))
            .map(|listing| listing.id.clone())
            .collect::<BTreeSet<_>>();
        if fresh_ids.is_empty() {
            return Ok(Vec::new());
        }
        let mut scores = BTreeMap::<i64, f64>::new();
        for term in &terms {
            for (id, score) in self.rank_term(term, &fresh_ids, transcript_only, limit)? {
                scores
                    .entry(id)
                    .and_modify(|previous| *previous += score)
                    .or_insert(score);
            }
        }
        let mut row_ids = scores.into_iter().collect::<Vec<_>>();
        row_ids.sort_by(|(left_id, left), (right_id, right)| {
            left.total_cmp(right).then_with(|| left_id.cmp(right_id))
        });
        row_ids.truncate(limit.min(MAX_RESULTS));
        let mut result = Vec::with_capacity(row_ids.len());
        for (id, _) in row_ids {
            if let Some(passage) = self.passage(id)?
                && session_ids.contains(&passage.session_id)
            {
                result.push(passage);
            }
        }
        Ok(result)
    }

    /// Return the indexed projected speech and slide text for semantic reranking.
    pub fn projected_session(
        &self,
        listing: &NotebookListing,
    ) -> io::Result<Option<SearchSession>> {
        if !self.is_current(listing)? {
            return Ok(None);
        }
        let session = self
            .connection
            .query_row(
                "SELECT id, title, started_at_utc, app FROM sessions WHERE id = ?1",
                [&listing.id],
                |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, Option<String>>(2)?,
                        row.get::<_, String>(3)?,
                    ))
                },
            )
            .optional()
            .map_err(sql_error)?;
        let Some((session_id, title, started_at_utc, app)) = session else {
            return Ok(None);
        };
        let matter_ids = self.normalized_matters(&session_id)?;
        let mut transcript = self.connection.prepare(
                "SELECT seq, part_index, insertion_id, start_ms, body, original_text, speaker \
             FROM passages WHERE session_id = ?1 AND source = 'transcript' ORDER BY offset, seq, part_index",
        ).map_err(sql_error)?;
        let mut lines = Vec::new();
        let mut rows = transcript.query([&session_id]).map_err(sql_error)?;
        while let Some(row) = rows.next().map_err(sql_error)? {
            lines.push(sonafolio_notebook::search::SearchLine {
                seq: row.get(0).map_err(sql_error)?,
                part_index: row.get(1).map_err(sql_error)?,
                insertion_id: row.get(2).map_err(sql_error)?,
                start_ms: row
                    .get::<_, Option<i64>>(3)
                    .map_err(sql_error)?
                    .map(|value| value.max(0) as u64),
                text: row.get(4).map_err(sql_error)?,
                original_text: row.get(5).map_err(sql_error)?,
                speaker: row.get(6).map_err(sql_error)?,
            });
        }
        let mut slide_query = self
            .connection
            .prepare(
                "SELECT slide_id, source_hash, start_ms, body FROM passages \
             WHERE session_id = ?1 AND source = 'slide' ORDER BY start_ms, id",
            )
            .map_err(sql_error)?;
        let mut slide_rows = slide_query.query([&session_id]).map_err(sql_error)?;
        let mut slides = Vec::new();
        while let Some(row) = slide_rows.next().map_err(sql_error)? {
            slides.push(sonafolio_notebook::search::SearchSlide {
                id: row.get(0).map_err(sql_error)?,
                sha256: row.get(1).map_err(sql_error)?,
                start_ms: row
                    .get::<_, Option<i64>>(2)
                    .map_err(sql_error)?
                    .unwrap_or_default()
                    .max(0) as u64,
                ocr_text: row.get(3).map_err(sql_error)?,
            });
        }
        let participants = self
            .normalized_participants(&session_id)?
            .into_iter()
            .map(|participant| participant.name)
            .collect();
        Ok(Some(SearchSession {
            session_id,
            title,
            matter_ids,
            started_at_utc,
            app,
            participants,
            lines,
            slides,
        }))
    }

    /// Return all indexed source passages for one current meeting.
    pub fn passages(
        &self,
        listing: &NotebookListing,
        transcript_only: bool,
    ) -> io::Result<Option<Vec<RankedPassage>>> {
        if !self.is_current(listing)? {
            return Ok(None);
        }
        let source_filter = if transcript_only {
            "source='transcript'"
        } else {
            "source IN ('transcript','slide','note','moment')"
        };
        let sql = format!(
            "SELECT id FROM passages WHERE session_id=?1 AND {source_filter} ORDER BY CASE source WHEN 'transcript' THEN 0 WHEN 'slide' THEN 1 WHEN 'moment' THEN 2 ELSE 3 END,start_ms,seq,part_index,paragraph_index,offset,id"
        );
        let mut statement = self.connection.prepare(&sql).map_err(sql_error)?;
        let rows = statement
            .query_map([&listing.id], |row| row.get::<_, i64>(0))
            .map_err(sql_error)?;
        let ids = rows.collect::<Result<Vec<_>, _>>().map_err(sql_error)?;
        ids.into_iter().map(|id| self.passage(id)).collect()
    }

    pub(crate) fn connection(&self) -> &Connection {
        &self.connection
    }

    fn normalized_matters(&self, session_id: &str) -> io::Result<Vec<String>> {
        let mut statement = self
            .connection
            .prepare("SELECT matter_id FROM session_matters WHERE session_id=?1 ORDER BY ordinal")
            .map_err(sql_error)?;
        let rows = statement
            .query_map([session_id], |row| row.get::<_, String>(0))
            .map_err(sql_error)?;
        rows.collect::<Result<Vec<_>, _>>().map_err(sql_error)
    }

    fn normalized_participants(&self, session_id: &str) -> io::Result<Vec<Participant>> {
        let mut statement = self
            .connection
            .prepare("SELECT data FROM session_participants WHERE session_id=?1 ORDER BY ordinal")
            .map_err(sql_error)?;
        let rows = statement
            .query_map([session_id], |row| row.get::<_, String>(0))
            .map_err(sql_error)?;
        let mut participants = Vec::new();
        for row in rows {
            let data = row.map_err(sql_error)?;
            participants.push(serde_json::from_str(&data).map_err(io::Error::other)?);
        }
        Ok(participants)
    }

    /// Return current participants and action rows for the Today commitments workflow.
    pub fn current_actions(
        &self,
        listing: &NotebookListing,
    ) -> io::Result<Option<(Vec<Participant>, Vec<NotebookMoment>)>> {
        if !self.is_current(listing)? {
            return Ok(None);
        }
        let exists = self
            .connection
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM sessions WHERE id=?1)",
                [&listing.id],
                |row| row.get::<_, bool>(0),
            )
            .map_err(sql_error)?;
        if !exists {
            return Ok(None);
        }
        let participants = self.normalized_participants(&listing.id)?;
        let mut statement = self
            .connection
            .prepare(
                "SELECT moment_id,start_ms,body,owner,completed FROM passages \
             WHERE session_id=?1 AND source='moment' AND moment_kind='Action' ORDER BY start_ms,id",
            )
            .map_err(sql_error)?;
        let rows = statement
            .query_map([&listing.id], |row| {
                let id: String = row.get(0)?;
                let elapsed_ms: i64 = row.get::<_, Option<i64>>(1)?.unwrap_or_default();
                let text: String = row.get(2)?;
                let owner: Option<String> = row.get(3)?;
                let completed: bool = row.get::<_, Option<bool>>(4)?.unwrap_or_default();
                let mut extra = BTreeMap::new();
                if let Some(owner) = owner {
                    extra.insert("owner".to_owned(), serde_json::Value::String(owner));
                }
                extra.insert("completed".to_owned(), serde_json::Value::Bool(completed));
                Ok(NotebookMoment {
                    id,
                    elapsed_ms: elapsed_ms.max(0) as u64,
                    kind: "Action".to_owned(),
                    text,
                    extra,
                })
            })
            .map_err(sql_error)?;
        Ok(Some((
            participants,
            rows.collect::<Result<Vec<_>, _>>().map_err(sql_error)?,
        )))
    }

    /// Rebuild the complete index from canonical notebook files.
    pub fn rebuild(
        &mut self,
        listings: &[NotebookListing],
        cancelled: &AtomicBool,
    ) -> io::Result<IndexCoverage> {
        self.require_writable()?;
        self.connection
            .execute("DELETE FROM passages", [])
            .map_err(sql_error)?;
        self.connection
            .execute("DELETE FROM sessions", [])
            .map_err(sql_error)?;
        self.connection
            .execute("DELETE FROM working_notes", [])
            .map_err(sql_error)?;
        self.connection
            .execute("DELETE FROM passage_vectors", [])
            .map_err(sql_error)?;
        self.connection
            .execute("DELETE FROM passage_vectors_256", [])
            .map_err(sql_error)?;
        self.connection
            .execute("DELETE FROM vector_manifests", [])
            .map_err(sql_error)?;
        self.connection
            .execute("DELETE FROM passages_fts", [])
            .map_err(sql_error)?;
        self.connection
            .execute("DELETE FROM passages_fts_tokens", [])
            .map_err(sql_error)?;
        self.freshness.clear();
        self.reconcile(listings, cancelled)
    }

    /// Remove all indexed notebook content and return an empty index.
    pub fn clear(&mut self) -> io::Result<()> {
        self.require_writable()?;
        let transaction = self.connection.transaction().map_err(sql_error)?;
        transaction
            .execute("DELETE FROM passages_fts", [])
            .map_err(sql_error)?;
        transaction
            .execute("DELETE FROM passages_fts_tokens", [])
            .map_err(sql_error)?;
        transaction
            .execute("DELETE FROM passages", [])
            .map_err(sql_error)?;
        transaction
            .execute("DELETE FROM sessions", [])
            .map_err(sql_error)?;
        transaction
            .execute("DELETE FROM working_notes", [])
            .map_err(sql_error)?;
        transaction
            .execute("DELETE FROM passage_vectors", [])
            .map_err(sql_error)?;
        transaction
            .execute("DELETE FROM passage_vectors_256", [])
            .map_err(sql_error)?;
        transaction
            .execute("DELETE FROM vector_manifests", [])
            .map_err(sql_error)?;
        transaction.commit().map_err(sql_error)?;
        self.freshness.clear();
        self.connection.execute_batch("VACUUM").map_err(sql_error)?;
        let busy: i64 = self
            .connection
            .query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |row| row.get(0))
            .map_err(sql_error)?;
        if busy != 0 {
            return Err(io::Error::new(
                ErrorKind::WouldBlock,
                "The search index is in use. Try clearing it again.",
            ));
        }

        let directory = self.root.join(".sonafolio-index");
        if let Ok(entries) = fs::read_dir(directory) {
            for entry in entries.flatten() {
                if entry
                    .file_name()
                    .to_string_lossy()
                    .starts_with("index.sqlite3.corrupt-")
                {
                    match fs::remove_file(entry.path()) {
                        Ok(()) => {}
                        Err(error) if error.kind() == ErrorKind::NotFound => {}
                        Err(error) => return Err(error),
                    }
                }
            }
        }
        Ok(())
    }

    pub fn counts(&self) -> io::Result<(usize, usize)> {
        let sessions = self
            .connection
            .query_row("SELECT count(*) FROM sessions", [], |row| {
                row.get::<_, i64>(0)
            })
            .map_err(sql_error)?;
        let passages = self
            .connection
            .query_row("SELECT count(*) FROM passages", [], |row| {
                row.get::<_, i64>(0)
            })
            .map_err(sql_error)?;
        Ok((sessions as usize, passages as usize))
    }

    fn require_writable(&self) -> io::Result<()> {
        if self.writable {
            Ok(())
        } else {
            Err(io::Error::new(
                ErrorKind::PermissionDenied,
                "The search index is read only.",
            ))
        }
    }

    fn is_current(&self, listing: &NotebookListing) -> io::Result<bool> {
        let path = match validate_listing(&self.root, listing) {
            Ok(path) => path,
            Err(_) => return Ok(false),
        };
        let indexed = self
            .connection
            .query_row(
                "SELECT source_stamp FROM sessions WHERE id = ?1 AND path_hash = ?2",
                params![listing.id, path_hash(&path)],
                |row| row.get::<_, String>(0),
            )
            .optional()
            .map_err(sql_error)?;
        let Some(indexed) = indexed else {
            return Ok(false);
        };
        let Some(memory) = self.freshness.get(&listing.id) else {
            // Read-only callers do not have a mutable in-memory freshness map. Source stamps in
            // SQLite are checked against the small set of current notebook file metadata.
            return Ok(indexed == quick_source_stamp(&path)?);
        };
        if indexed != *memory {
            return Ok(false);
        }
        Ok(indexed == quick_source_stamp(&path)?)
    }

    fn indexed_states(
        &self,
        ids: &BTreeSet<String>,
    ) -> io::Result<BTreeMap<String, (String, String, String)>> {
        let all_ids = ids.iter().collect::<Vec<_>>();
        let mut states = BTreeMap::new();
        for batch in all_ids.chunks(SCOPE_BATCH) {
            if batch.is_empty() {
                continue;
            }
            let sql = format!(
                "SELECT id,active_version,source_stamp,path_hash FROM sessions WHERE id IN ({})",
                placeholders(batch.len(), 1)
            );
            let mut statement = self.connection.prepare(&sql).map_err(sql_error)?;
            let params = batch
                .iter()
                .map(|id| Value::Text((*id).clone()))
                .collect::<Vec<_>>();
            let rows = statement
                .query_map(params_from_iter(params), |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, String>(2)?,
                        row.get::<_, String>(3)?,
                    ))
                })
                .map_err(sql_error)?;
            for row in rows {
                let (id, version, stamp, path) = row.map_err(sql_error)?;
                states.insert(id, (version, stamp, path));
            }
        }
        Ok(states)
    }

    fn current_map(&self, listings: &[NotebookListing]) -> io::Result<BTreeMap<String, bool>> {
        let ids = listings
            .iter()
            .map(|listing| listing.id.clone())
            .collect::<BTreeSet<_>>();
        let indexed = self.indexed_states(&ids)?;
        let mut current = BTreeMap::new();
        for listing in listings {
            let fresh = validate_listing(&self.root, listing)
                .ok()
                .is_some_and(|path| {
                    indexed
                        .get(&listing.id)
                        .is_some_and(|(_, stamp, stored_path)| {
                            stored_path == &path_hash(&path)
                                && quick_source_stamp(&path)
                                    .is_ok_and(|stamp_now| stamp_now == *stamp)
                        })
                });
            current.insert(listing.id.clone(), fresh);
        }
        Ok(current)
    }

    fn replace_session(
        &mut self,
        book: &Notebook,
        path: &Path,
        source_stamp: &str,
        cancelled: &AtomicBool,
    ) -> io::Result<()> {
        let check = || {
            if cancelled.load(Ordering::Acquire) {
                Err(io::Error::new(
                    ErrorKind::Interrupted,
                    "Library indexing paused",
                ))
            } else {
                Ok(())
            }
        };
        check()?;
        let transaction = self.connection.transaction().map_err(sql_error)?;
        let previous = transaction
            .query_row(
                "SELECT active_version,path_hash FROM sessions WHERE id=?1",
                [&book.id],
                |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
            )
            .optional()
            .map_err(sql_error)?;
        if previous.as_ref().is_some_and(|(version, previous_path)| {
            version != &book.active_version || previous_path != &path_hash(path)
        }) {
            transaction
                .execute("DELETE FROM working_notes WHERE session_id=?1", [&book.id])
                .map_err(sql_error)?;
            transaction
                .execute(
                    "DELETE FROM passage_vectors WHERE session_id=?1",
                    [&book.id],
                )
                .map_err(sql_error)?;
            transaction
                .execute(
                    "DELETE FROM passage_vectors_256 WHERE session_id=?1",
                    [&book.id],
                )
                .map_err(sql_error)?;
            transaction
                .execute(
                    "DELETE FROM vector_manifests WHERE session_id=?1",
                    [&book.id],
                )
                .map_err(sql_error)?;
        }
        transaction
            .execute("DELETE FROM passages_fts WHERE session_id = ?1", [&book.id])
            .map_err(sql_error)?;
        transaction
            .execute(
                "DELETE FROM passages_fts_tokens WHERE session_id=?1",
                [&book.id],
            )
            .map_err(sql_error)?;
        transaction
            .execute("DELETE FROM passages WHERE session_id = ?1", [&book.id])
            .map_err(sql_error)?;
        transaction.execute(
            "INSERT INTO sessions(id,title,matter_ids,started_at_utc,app,active_version,path_hash,source_stamp,participants)\
             VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9)\
             ON CONFLICT(id) DO UPDATE SET title=excluded.title,matter_ids=excluded.matter_ids,started_at_utc=excluded.started_at_utc,app=excluded.app,active_version=excluded.active_version,path_hash=excluded.path_hash,source_stamp=excluded.source_stamp,participants=excluded.participants",
            params![book.id, book.title, serde_json::to_string(&book.matter_ids).unwrap_or_default(), book.started_at_utc, book.app, book.active_version, path_hash(path), source_stamp, serde_json::to_string(&book.participants).unwrap_or_default()],
        ).map_err(sql_error)?;
        replace_members(&transaction, &book.id, &book.matter_ids, &book.participants)?;
        for (row_index, row) in book
            .transcript
            .iter()
            .enumerate()
            .filter(|(_, row)| !row.marker)
        {
            check()?;
            insert_passage(
                &transaction,
                PassageInsert {
                    session_id: &book.id,
                    version_id: &book.active_version,
                    source: "transcript",
                    body: &row.text,
                    original_text: row.original_text.as_deref(),
                    speaker: &row.label,
                    start_ms: (!row.timing_unavailable).then_some(row.start_ms),
                    seq: Some(i64::try_from(row.seq).unwrap_or(i64::MAX)),
                    part_index: Some(row.part_index),
                    insertion_id: row.insertion_id.as_deref(),
                    slide_id: None,
                    slide_sha256: None,
                    moment_id: None,
                    moment_kind: None,
                    owner: None,
                    completed: None,
                    paragraph_index: None,
                    offset: Some(row_index),
                },
            )?;
        }
        for (index, slide) in book.slides.iter().enumerate() {
            if let Some(body) = slide
                .ocr_text
                .as_deref()
                .filter(|text| !text.trim().is_empty())
            {
                check()?;
                insert_passage(
                    &transaction,
                    PassageInsert {
                        session_id: &book.id,
                        version_id: &book.active_version,
                        source: "slide",
                        body,
                        original_text: None,
                        speaker: "",
                        start_ms: Some(slide.elapsed_ms),
                        seq: None,
                        part_index: None,
                        insertion_id: None,
                        slide_id: Some(&slide.id),
                        slide_sha256: Some(&slide.sha256),
                        moment_id: None,
                        moment_kind: None,
                        owner: None,
                        completed: None,
                        paragraph_index: None,
                        offset: Some(index),
                    },
                )?;
            }
        }
        for paragraph in paragraphs(&book.notes) {
            check()?;
            insert_passage(
                &transaction,
                PassageInsert {
                    session_id: &book.id,
                    version_id: &book.active_version,
                    source: "note",
                    body: paragraph.text,
                    original_text: None,
                    speaker: "",
                    start_ms: None,
                    seq: None,
                    part_index: None,
                    insertion_id: None,
                    slide_id: None,
                    slide_sha256: None,
                    moment_id: None,
                    moment_kind: None,
                    owner: None,
                    completed: None,
                    paragraph_index: Some(u32::try_from(paragraph.index).unwrap_or(u32::MAX)),
                    offset: Some(paragraph.offset),
                },
            )?;
        }
        let annotations = Notebook::read_annotations(path)?;
        for moment in annotations
            .entries
            .iter()
            .filter(|moment| !moment.text.trim().is_empty())
        {
            check()?;
            insert_passage(
                &transaction,
                PassageInsert {
                    session_id: &book.id,
                    version_id: &book.active_version,
                    source: "moment",
                    body: &moment.text,
                    original_text: None,
                    speaker: "",
                    start_ms: Some(moment.elapsed_ms),
                    seq: None,
                    part_index: None,
                    insertion_id: None,
                    slide_id: None,
                    slide_sha256: None,
                    moment_id: Some(&moment.id),
                    paragraph_index: None,
                    offset: None,
                    moment_kind: Some(&moment.kind),
                    owner: moment.owner(),
                    completed: Some(moment.completed()),
                },
            )?;
        }
        let mut speaker_labels = BTreeMap::<String, String>::new();
        for label in book
            .participants
            .iter()
            .map(|participant| participant.name.as_str())
            .chain(
                book.transcript
                    .iter()
                    .filter(|row| !row.marker)
                    .map(|row| row.label.as_str()),
            )
        {
            let label = label.trim();
            if !label.is_empty() {
                speaker_labels
                    .entry(label.to_lowercase())
                    .or_insert_with(|| label.to_owned());
            }
        }
        for label in speaker_labels.values() {
            insert_metadata(&transaction, &book.id, "speaker", label)?;
        }
        check()?;
        transaction.commit().map_err(sql_error)
    }

    // Retain a failed refresh only for the same folder and, when readable,
    // the same active version. Reads independently check freshness.
    fn has_cached_session(
        &self,
        id: &str,
        folder: &str,
        version: Option<&str>,
    ) -> io::Result<bool> {
        self.connection
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM sessions WHERE id=?1 AND path_hash=?2
             AND (?3 IS NULL OR active_version=?3))",
                params![id, folder, version],
                |row| row.get(0),
            )
            .map_err(sql_error)
    }

    fn prune(
        &mut self,
        present: &BTreeSet<String>,
        listed: &BTreeMap<&str, usize>,
    ) -> io::Result<()> {
        let mut statement = self
            .connection
            .prepare("SELECT id, path_hash, active_version FROM sessions")
            .map_err(sql_error)?;
        let rows = statement
            .query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                ))
            })
            .map_err(sql_error)?;
        let mut remove = BTreeSet::new();
        let mut omitted = BTreeMap::new();
        for row in rows {
            let (id, folder, version) = row.map_err(sql_error)?;
            if !present.contains(&id) {
                if !listed.contains_key(id.as_str()) {
                    omitted.insert(folder, (id.clone(), version));
                }
                remove.insert(id);
            }
        }
        drop(statement);
        // Discovery skips interrupted JSON writes. Only inspect omitted folders
        // that match a cached path. Never rescue a rejected or moved listing.
        if !omitted.is_empty()
            && let Ok(entries) = fs::read_dir(self.root.join("sessions"))
        {
            for entry in entries.flatten() {
                if let Some((id, version)) = omitted.get(&path_hash(&entry.path()))
                    && entry.file_type().is_ok_and(|kind| kind.is_dir())
                    && can_retain_omitted(&entry.path(), id, version)
                {
                    remove.remove(id);
                }
            }
        }
        if remove.is_empty() {
            return Ok(());
        }
        let transaction = self.connection.transaction().map_err(sql_error)?;
        for id in remove {
            transaction
                .execute("DELETE FROM passages_fts WHERE session_id = ?1", [&id])
                .map_err(sql_error)?;
            transaction
                .execute("DELETE FROM passages_fts_tokens WHERE session_id=?1", [&id])
                .map_err(sql_error)?;
            transaction
                .execute("DELETE FROM passages WHERE session_id = ?1", [&id])
                .map_err(sql_error)?;
            transaction
                .execute("DELETE FROM sessions WHERE id = ?1", [&id])
                .map_err(sql_error)?;
            self.freshness.remove(&id);
        }
        transaction.commit().map_err(sql_error)
    }

    fn search_terms(
        &self,
        terms: &[String],
        scope: &[NotebookListing],
        transcript_only: bool,
    ) -> io::Result<BTreeSet<String>> {
        if scope.is_empty() {
            return Ok(BTreeSet::new());
        }
        let scope_ids = scope
            .iter()
            .map(|listing| listing.id.clone())
            .collect::<BTreeSet<_>>();
        let mut matching: Option<BTreeSet<String>> = None;
        for term in terms {
            let mut ids = self.matching_session_ids(term, &scope_ids, transcript_only)?;
            match &mut matching {
                Some(all) => all.retain(|id| ids.contains(id)),
                None => matching = Some(std::mem::take(&mut ids)),
            }
        }
        Ok(matching.unwrap_or_default())
    }

    fn matching_session_ids(
        &self,
        term: &str,
        scope: &BTreeSet<String>,
        transcript_only: bool,
    ) -> io::Result<BTreeSet<String>> {
        if scope.is_empty() {
            return Ok(BTreeSet::new());
        }
        let normalized = normalize_exact(term);
        let short = normalized.chars().count() < 3;
        let all_ids = scope.iter().collect::<Vec<_>>();
        let mut result = BTreeSet::new();
        for batch in all_ids.chunks(SCOPE_BATCH) {
            let batch_scope = batch
                .iter()
                .map(|id| (*id).clone())
                .collect::<BTreeSet<_>>();
            let select = if short {
                "SELECT DISTINCT session_id FROM passages_fts WHERE instr(body,?1)>0"
            } else {
                "SELECT DISTINCT session_id FROM passages_fts WHERE passages_fts MATCH ?1"
            };
            let (sql, params) = scope_statement(&batch_scope, transcript_only, select, 2);
            let mut statement = self.connection.prepare(&sql).map_err(sql_error)?;
            let parameter = if short {
                normalized.clone()
            } else {
                fts_term(&normalized)
            };
            let values = std::iter::once(Value::Text(parameter)).chain(params);
            let rows = statement
                .query_map(params_from_iter(values), |row| row.get::<_, String>(0))
                .map_err(sql_error)?;
            result.extend(rows.collect::<Result<Vec<_>, _>>().map_err(sql_error)?);
        }
        Ok(result)
    }

    fn rank_term(
        &self,
        term: &str,
        scope: &BTreeSet<String>,
        transcript_only: bool,
        limit: usize,
    ) -> io::Result<Vec<(i64, f64)>> {
        if scope.is_empty() {
            return Ok(Vec::new());
        }
        let all_ids = scope.iter().collect::<Vec<_>>();
        let mut result = Vec::new();
        for batch in all_ids.chunks(SCOPE_BATCH) {
            let batch_scope = batch
                .iter()
                .map(|id| (*id).clone())
                .collect::<BTreeSet<_>>();
            let sql = format!(
                "SELECT p.id, bm25(passages_fts_tokens) FROM passages_fts_tokens JOIN passages p ON p.id=passages_fts_tokens.rowid \
             WHERE passages_fts_tokens MATCH ?1 AND p.session_id IN ({}) AND p.source IN ({}) \
             ORDER BY bm25(passages_fts_tokens), p.id LIMIT ?{}",
                placeholders(batch_scope.len(), 2),
                if transcript_only {
                    "'transcript'"
                } else {
                    "'transcript','slide','note','moment'"
                },
                batch_scope.len() + 2
            );
            let mut statement = self.connection.prepare(&sql).map_err(sql_error)?;
            let mut values = vec![Value::Text(fts_term(term))];
            values.extend(batch_scope.iter().cloned().map(Value::Text));
            values.push(Value::Integer(limit.min(MAX_RESULTS) as i64));
            let rows = statement
                .query_map(params_from_iter(values), |row| {
                    Ok((row.get::<_, i64>(0)?, row.get::<_, f64>(1)?))
                })
                .map_err(sql_error)?;
            result.extend(rows.collect::<Result<Vec<_>, _>>().map_err(sql_error)?);
        }
        result.sort_by(|(_, left), (_, right)| left.total_cmp(right));
        result.truncate(limit.min(MAX_RESULTS));
        Ok(result)
    }

    fn passage(&self, id: i64) -> io::Result<Option<RankedPassage>> {
        let row = self.connection.query_row(
                "SELECT session_id,version_id,source,CASE WHEN body='' THEN COALESCE(original_text,'') ELSE body END,start_ms,seq,part_index,insertion_id,slide_id,source_hash,moment_id,paragraph_index,offset,fingerprint \
             FROM passages WHERE id = ?1",
            [id],
            |row| Ok(RankedPassage {
                session_id: row.get(0)?, version_id: row.get(1)?,
                source: PassageSource::parse(&row.get::<_, String>(2)?).unwrap_or(PassageSource::Transcript),
                text: row.get(3)?, start_ms: row.get::<_, Option<i64>>(4)?.map(|value| value.max(0) as u64), seq: row.get(5)?, part_index: row.get(6)?,
                insertion_id: row.get(7)?, slide_id: row.get(8)?, slide_sha256: row.get(9)?,
                moment_id: row.get(10)?, paragraph_index: row.get(11)?, offset: row.get::<_, Option<i64>>(12)?.map(|value| value.max(0) as usize), fingerprint: row.get(13)?,
            }),
        ).optional().map_err(sql_error)?;
        Ok(row)
    }
}

struct PassageInsert<'a> {
    session_id: &'a str,
    version_id: &'a str,
    source: &'a str,
    body: &'a str,
    original_text: Option<&'a str>,
    speaker: &'a str,
    start_ms: Option<u64>,
    seq: Option<i64>,
    part_index: Option<u32>,
    insertion_id: Option<&'a str>,
    slide_id: Option<&'a str>,
    slide_sha256: Option<&'a str>,
    moment_id: Option<&'a str>,
    moment_kind: Option<&'a str>,
    owner: Option<&'a str>,
    completed: Option<bool>,
    paragraph_index: Option<u32>,
    offset: Option<usize>,
}

fn insert_passage(
    transaction: &rusqlite::Transaction<'_>,
    passage: PassageInsert<'_>,
) -> io::Result<()> {
    let text = passage.body.trim();
    if text.len() > MAX_INDEXED_TEXT
        || passage
            .original_text
            .is_some_and(|original| original.len() > MAX_INDEXED_TEXT)
        || passage.speaker.len() > MAX_INDEXED_TEXT
    {
        return Err(invalid_data(
            "A notebook passage exceeds the local index size limit.",
        ));
    }
    let fingerprint_text = if text.is_empty() {
        passage.original_text.unwrap_or("").trim()
    } else {
        text
    };
    let fingerprint = sha256(fingerprint_text.as_bytes());
    let inserted = transaction.query_row(
        "INSERT INTO passages(session_id,version_id,source,body,original_text,speaker,start_ms,seq,part_index,insertion_id,slide_id,source_hash,moment_id,moment_kind,owner,completed,paragraph_index,offset,fingerprint)\
         VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17,?18,?19) RETURNING id",
        params![passage.session_id,passage.version_id,passage.source,text,passage.original_text,passage.speaker,passage.start_ms.map(|v| i64::try_from(v).unwrap_or(i64::MAX)),passage.seq,passage.part_index,passage.insertion_id,passage.slide_id,passage.slide_sha256,passage.moment_id,passage.moment_kind,passage.owner,passage.completed,passage.paragraph_index,passage.offset.map(|v| i64::try_from(v).unwrap_or(i64::MAX)),fingerprint],
        |row| row.get::<_, i64>(0),
    ).map_err(sql_error)?;
    let searchable = match passage.source {
        "transcript" => format!(
            "{} {} {}",
            text,
            passage.original_text.unwrap_or(""),
            passage.speaker
        ),
        _ => text.to_owned(),
    };
    transaction
        .execute(
            "INSERT INTO passages_fts(rowid,session_id,source,body) VALUES(?1,?2,?3,?4)",
            params![
                inserted,
                passage.session_id,
                passage.source,
                normalize_exact(&searchable)
            ],
        )
        .map_err(sql_error)?;
    transaction
        .execute(
            "INSERT INTO passages_fts_tokens(rowid,session_id,source,body) VALUES(?1,?2,?3,?4)",
            params![inserted, passage.session_id, passage.source, searchable],
        )
        .map_err(sql_error)?;
    Ok(())
}

fn insert_metadata(
    transaction: &rusqlite::Transaction<'_>,
    session_id: &str,
    source: &str,
    body: &str,
) -> io::Result<()> {
    let body = body.trim();
    if body.is_empty() {
        return Ok(());
    }
    if body.len() > MAX_INDEXED_TEXT {
        return Err(invalid_data(
            "A notebook label exceeds the local index size limit.",
        ));
    }
    let fingerprint = sha256(body.as_bytes());
    let id = transaction.query_row(
        "INSERT INTO passages(session_id,version_id,source,body,original_text,speaker,start_ms,seq,part_index,insertion_id,slide_id,source_hash,moment_id,paragraph_index,offset,fingerprint)\
         SELECT ?1,active_version,?2,?3,NULL,'',NULL,NULL,NULL,NULL,NULL,NULL,NULL,NULL,NULL,?4 FROM sessions WHERE id=?1 RETURNING id",
        params![session_id, source, body, fingerprint], |row| row.get::<_,i64>(0),
    ).map_err(sql_error)?;
    transaction
        .execute(
            "INSERT INTO passages_fts(rowid,session_id,source,body) VALUES(?1,?2,?3,?4)",
            params![id, session_id, source, normalize_exact(body)],
        )
        .map_err(sql_error)?;
    transaction
        .execute(
            "INSERT INTO passages_fts_tokens(rowid,session_id,source,body) VALUES(?1,?2,?3,?4)",
            params![id, session_id, source, body],
        )
        .map_err(sql_error)?;
    Ok(())
}

fn replace_members(
    transaction: &rusqlite::Transaction<'_>,
    session_id: &str,
    matter_ids: &[String],
    participants: &[Participant],
) -> io::Result<()> {
    transaction
        .execute(
            "DELETE FROM session_matters WHERE session_id=?1",
            [session_id],
        )
        .map_err(sql_error)?;
    transaction
        .execute(
            "DELETE FROM session_participants WHERE session_id=?1",
            [session_id],
        )
        .map_err(sql_error)?;
    for (ordinal, matter_id) in matter_ids.iter().enumerate() {
        transaction
            .execute(
                "INSERT INTO session_matters(session_id,matter_id,ordinal) VALUES(?1,?2,?3)",
                params![
                    session_id,
                    matter_id,
                    i64::try_from(ordinal).unwrap_or(i64::MAX)
                ],
            )
            .map_err(sql_error)?;
    }
    for (ordinal, participant) in participants.iter().enumerate() {
        let data = serde_json::to_string(participant).map_err(io::Error::other)?;
        transaction.execute(
            "INSERT INTO session_participants(session_id,participant_id,ordinal,name,side,role,is_self,cluster_key,person_id,data) VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10)",
            params![session_id,participant.id,i64::try_from(ordinal).unwrap_or(i64::MAX),participant.name,participant.side,participant.role,participant.is_self,participant.assigned_voice_cluster(),participant.saved_person_id(),data],
        ).map_err(sql_error)?;
    }
    Ok(())
}

fn backfill_members(transaction: &rusqlite::Transaction<'_>) -> io::Result<()> {
    let mut statement = transaction
        .prepare("SELECT id,matter_ids,participants FROM sessions ORDER BY id")
        .map_err(sql_error)?;
    let rows = statement
        .query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
            ))
        })
        .map_err(sql_error)?;
    let sessions = rows.collect::<Result<Vec<_>, _>>().map_err(sql_error)?;
    drop(statement);
    for (session_id, matter_json, participant_json) in sessions {
        let matter_ids = serde_json::from_str::<Vec<String>>(&matter_json).unwrap_or_default();
        let participants =
            serde_json::from_str::<Vec<Participant>>(&participant_json).unwrap_or_default();
        replace_members(transaction, &session_id, &matter_ids, &participants)?;
    }
    Ok(())
}

fn normalize_exact(text: &str) -> String {
    text.chars().flat_map(char::to_lowercase).collect()
}

fn rebuild_exact_index(transaction: &rusqlite::Transaction<'_>) -> io::Result<()> {
    let mut statement = transaction
        .prepare("SELECT id,session_id,source,body,original_text,speaker FROM passages ORDER BY id")
        .map_err(sql_error)?;
    let rows = statement
        .query_map([], |row| {
            Ok((
                row.get::<_, i64>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, String>(3)?,
                row.get::<_, Option<String>>(4)?,
                row.get::<_, String>(5)?,
            ))
        })
        .map_err(sql_error)?;
    let passages = rows.collect::<Result<Vec<_>, _>>().map_err(sql_error)?;
    drop(statement);
    transaction
        .execute("DELETE FROM passages_fts", [])
        .map_err(sql_error)?;
    for (id, session_id, source, text, original, speaker) in passages {
        let body = if source == "transcript" {
            format!("{} {} {}", text, original.unwrap_or_default(), speaker)
        } else {
            text
        };
        transaction
            .execute(
                "INSERT INTO passages_fts(rowid,session_id,source,body) VALUES(?1,?2,?3,?4)",
                params![id, session_id, source, normalize_exact(&body)],
            )
            .map_err(sql_error)?;
    }
    Ok(())
}

fn initialize(
    connection: &rusqlite::Transaction<'_>,
    previous_version: Option<i64>,
) -> io::Result<()> {
    let had_exact_index = connection
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name='passages_fts')",
            [],
            |row| row.get::<_, bool>(0),
        )
        .map_err(sql_error)?;
    let had_token_index = connection.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='passages_fts_tokens')",
        [], |row| row.get::<_, bool>(0),
    ).map_err(sql_error)?;
    let had_member_tables = connection.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='session_matters') AND EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='session_participants')",
        [], |row| row.get::<_, bool>(0),
    ).map_err(sql_error)?;
    if previous_version.is_some_and(|version| version < DERIVED_SCHEMA_VERSION) {
        connection
            .execute_batch("DROP TABLE IF EXISTS passages_fts;")
            .map_err(sql_error)?;
    }
    connection.execute_batch(
        "CREATE TABLE IF NOT EXISTS metadata (key TEXT PRIMARY KEY,value TEXT NOT NULL);\
         CREATE TABLE IF NOT EXISTS sessions (id TEXT PRIMARY KEY,title TEXT NOT NULL,matter_ids TEXT NOT NULL,started_at_utc TEXT,app TEXT NOT NULL,active_version TEXT NOT NULL,path_hash TEXT NOT NULL,source_stamp TEXT NOT NULL,participants TEXT NOT NULL DEFAULT '[]');\
         CREATE TABLE IF NOT EXISTS passages (id INTEGER PRIMARY KEY,session_id TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,version_id TEXT NOT NULL,source TEXT NOT NULL,body TEXT NOT NULL,original_text TEXT,speaker TEXT NOT NULL,start_ms INTEGER,seq INTEGER,part_index INTEGER,insertion_id TEXT,slide_id TEXT,source_hash TEXT,moment_id TEXT,moment_kind TEXT,owner TEXT,completed INTEGER,paragraph_index INTEGER,offset INTEGER,fingerprint TEXT NOT NULL);\
         CREATE TABLE IF NOT EXISTS session_matters (session_id TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,matter_id TEXT NOT NULL,ordinal INTEGER NOT NULL,PRIMARY KEY(session_id,ordinal)) WITHOUT ROWID;\
         CREATE INDEX IF NOT EXISTS session_matters_by_matter ON session_matters(matter_id,session_id);\
         CREATE TABLE IF NOT EXISTS session_participants (session_id TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,participant_id TEXT NOT NULL,ordinal INTEGER NOT NULL,name TEXT NOT NULL,side TEXT NOT NULL,role TEXT,is_self INTEGER NOT NULL,cluster_key TEXT,person_id TEXT,data TEXT NOT NULL,PRIMARY KEY(session_id,ordinal)) WITHOUT ROWID;\
         CREATE INDEX IF NOT EXISTS session_participants_by_name ON session_participants(name,session_id);\
         CREATE VIRTUAL TABLE IF NOT EXISTS passages_fts USING fts5(session_id UNINDEXED,source UNINDEXED,body,tokenize='trigram case_sensitive 1');\
         CREATE INDEX IF NOT EXISTS passages_session_source ON passages(session_id,source,start_ms,seq,part_index);\
         CREATE INDEX IF NOT EXISTS passages_action_lookup ON passages(session_id,start_ms,id) WHERE source='moment' AND moment_kind='Action';"
    ).map_err(sql_error)?;
    connection
        .execute_batch(derived::SCHEMA)
        .map_err(sql_error)?;
    connection.execute_batch(
        "CREATE VIRTUAL TABLE IF NOT EXISTS passages_fts_tokens USING fts5(session_id UNINDEXED,source UNINDEXED,body,tokenize='unicode61 remove_diacritics 2');"
    ).map_err(sql_error)?;
    if previous_version.is_none_or(|version| version < DERIVED_SCHEMA_VERSION) || !had_token_index {
        connection.execute(
            "INSERT OR REPLACE INTO passages_fts_tokens(rowid,session_id,source,body) SELECT id,session_id,source,CASE WHEN source='transcript' THEN body || ' ' || COALESCE(original_text,'') || ' ' || speaker ELSE body END FROM passages",
            [],
        ).map_err(sql_error)?;
    }
    if !had_exact_index || previous_version.is_some_and(|version| version < DERIVED_SCHEMA_VERSION)
    {
        rebuild_exact_index(connection)?;
    }
    if previous_version.is_none_or(|version| version < DERIVED_SCHEMA_VERSION) || !had_member_tables
    {
        backfill_members(connection)?;
    }
    if previous_version != Some(SCHEMA_VERSION) {
        // Publish the new version in the same transaction as the copy and removal.
        connection.execute(
            "INSERT INTO passage_vectors_256(session_id,version,recipe,dimensions,input_hash,vector)
             SELECT v.session_id,v.version,v.recipe,v.dimensions,v.input_hash,v.vector FROM passage_vectors v
             JOIN sessions s ON s.id=v.session_id WHERE v.dimensions=256",
            [],
        ).map_err(sql_error)?;
        let moved = connection
            .execute("DELETE FROM passage_vectors WHERE dimensions=256", [])
            .map_err(sql_error)?;
        if moved > 0 {
            connection.execute("INSERT OR REPLACE INTO metadata(key,value) VALUES('vectors_256_reclaim','pending')", []).map_err(sql_error)?;
        }
        connection
            .execute(
                "INSERT OR REPLACE INTO metadata(key,value) VALUES('schema_version',?1)",
                [SCHEMA_VERSION.to_string()],
            )
            .map_err(sql_error)?;
    }
    Ok(())
}

/// Retry reclamation until it succeeds. VACUUM's own SQLite lock serializes concurrent writers;
/// simultaneous first opens may redundantly request it, but a completed VACUUM leaves no free
/// pages and the durable marker prevents steady-state work.
fn reclaim_migrated_vectors(connection: &mut Connection) {
    let pending = connection
        .query_row(
            "SELECT value='pending' FROM metadata WHERE key='vectors_256_reclaim'",
            [],
            |row| row.get::<_, bool>(0),
        )
        .optional()
        .ok()
        .flatten()
        .unwrap_or(false);
    if !pending {
        return;
    }
    let free_pages = connection
        .query_row("PRAGMA freelist_count", [], |row| row.get::<_, i64>(0))
        .ok();
    if free_pages == Some(0)
        || (free_pages.is_some_and(|pages| pages > 0) && connection.execute_batch("VACUUM").is_ok())
    {
        let _ = connection.execute("DELETE FROM metadata WHERE key='vectors_256_reclaim'", []);
    }
}

fn configure_index(connection: &mut Connection) -> io::Result<()> {
    connection
        .busy_timeout(std::time::Duration::from_secs(5))
        .map_err(sql_error)?;
    // Reject a newer catalog before changing any of its settings.
    let previous_version = check_existing_schema(connection)?;
    connection
        .pragma_update(None, "journal_mode", "WAL")
        .map_err(sql_error)?;
    connection
        .pragma_update(None, "synchronous", "NORMAL")
        .map_err(sql_error)?;
    connection
        .pragma_update(None, "foreign_keys", true)
        .map_err(sql_error)?;
    let ready = previous_version == Some(SCHEMA_VERSION) && connection.query_row(
        "SELECT count(*)=14 FROM sqlite_schema WHERE name IN
         ('sessions','passages','session_matters','session_participants','passages_fts','passages_fts_tokens',
          'working_notes','passage_vectors','passage_vectors_256','vector_manifests',
          'session_matters_by_matter','session_participants_by_name','passages_session_source','passages_action_lookup')",
        [], |row| row.get::<_, bool>(0),
    ).map_err(sql_error)?;
    if !ready {
        let transaction = connection
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .map_err(sql_error)?;
        // A second process may have upgraded the catalog while this opener waited.
        let previous_version = check_existing_schema(&transaction)?;
        initialize(&transaction, previous_version)?;
        transaction.commit().map_err(sql_error)?;
    }
    reclaim_migrated_vectors(connection);
    Ok(())
}

fn is_corruption_error(error: &io::Error) -> bool {
    let Some(rusqlite::Error::SqliteFailure(code, _)) = error
        .get_ref()
        .and_then(|e| e.downcast_ref::<rusqlite::Error>())
    else {
        return false;
    };
    matches!(
        code.code,
        rusqlite::ErrorCode::DatabaseCorrupt | rusqlite::ErrorCode::NotADatabase
    )
}

/// Move only the private index database and its SQLite sidecars aside. Source data is never
/// touched, and unsupported schema versions are not classified as corruption.
fn quarantine_corrupt_index(directory: &Path) -> io::Result<()> {
    let suffix = std::time::SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    for ending in ["", "-wal", "-shm"] {
        let source = directory.join(format!("index.sqlite3{ending}"));
        if fs::symlink_metadata(&source).is_ok() {
            let target = directory.join(format!("index.sqlite3.corrupt-{suffix}{ending}"));
            fs::rename(source, target)?;
        }
    }
    Ok(())
}

fn check_existing_schema(connection: &Connection) -> io::Result<Option<i64>> {
    let has_metadata = connection
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='metadata')",
            [],
            |row| row.get::<_, bool>(0),
        )
        .map_err(sql_error)?;
    if !has_metadata {
        return Ok(None);
    }
    let version = connection
        .query_row(
            "SELECT value FROM metadata WHERE key='schema_version'",
            [],
            |row| row.get::<_, String>(0),
        )
        .optional()
        .map_err(sql_error)?
        .and_then(|value| value.parse::<i64>().ok());
    match version {
        Some(1 | 2 | 3 | 4 | SCHEMA_VERSION) => Ok(version),
        _ => Err(io::Error::new(
            ErrorKind::InvalidData,
            "Unsupported local search index format.",
        )),
    }
}

fn check_schema(connection: &Connection) -> io::Result<()> {
    let version = connection
        .query_row(
            "SELECT value FROM metadata WHERE key='schema_version'",
            [],
            |row| row.get::<_, String>(0),
        )
        .map_err(sql_error)?;
    if version.parse::<i64>().ok() != Some(SCHEMA_VERSION) {
        return Err(io::Error::new(
            ErrorKind::InvalidData,
            "Unsupported local search index format.",
        ));
    }
    Ok(())
}

fn scope_statement(
    scope: &BTreeSet<String>,
    transcript_only: bool,
    select: &str,
    first_scope_param: usize,
) -> (String, Vec<Value>) {
    let types = if transcript_only {
        "'transcript','speaker'"
    } else {
        "'transcript','slide','note','moment','speaker'"
    };
    let sql = format!(
        "{select} AND session_id IN ({}) AND source IN ({types})",
        placeholders(scope.len(), first_scope_param)
    );
    (sql, scope.iter().cloned().map(Value::Text).collect())
}

fn placeholders(count: usize, first: usize) -> String {
    (0..count)
        .map(|offset| format!("?{}", first + offset))
        .collect::<Vec<_>>()
        .join(",")
}

fn fts_term(term: &str) -> String {
    format!("\"{}\"", term.replace('"', "\"\""))
}

fn terms(query: &str) -> Vec<String> {
    let mut seen = BTreeSet::new();
    query
        .split_whitespace()
        .map(str::to_lowercase)
        .filter(|term| seen.insert(term.clone()))
        .collect()
}

#[derive(Clone, Copy)]
struct Paragraph<'a> {
    text: &'a str,
    offset: usize,
    index: usize,
}

fn paragraphs(text: &str) -> Vec<Paragraph<'_>> {
    let mut result = Vec::new();
    let mut offset = 0usize;
    for (index, line) in text.split('\n').enumerate() {
        let left_trimmed = line.trim_start();
        let body = left_trimmed.trim_end();
        if !body.is_empty() {
            let leading_bytes = line.len() - left_trimmed.len();
            result.push(Paragraph {
                text: body,
                offset: offset + leading_bytes,
                index,
            });
        }
        offset += line.len() + 1;
    }
    result
}

fn source_signature(path: &Path, version: &str) -> io::Result<String> {
    let version_dir = if version == "v1" {
        path.to_owned()
    } else {
        path.join("versions").join(version)
    };
    let library = path.parent().and_then(Path::parent).unwrap_or(path);
    let mut files = vec![
        path.join("session.json"),
        path.join("meta.json"),
        version_dir.join("transcript.jsonl"),
        version_dir.join("edits.json"),
        version_dir.join("speakers.json"),
        path.join("notebook/notebook.json"),
        library.join("matters/matters.json"),
    ];
    if let Some(settings) = sonafolio_notebook::vocabulary::store::user_settings_dir() {
        files.push(settings.join("vocabulary.json"));
    }
    let annotations = Notebook::read_annotations(path)?;
    for slide in annotations.slides {
        if slide.file_name.is_empty() || Path::new(&slide.file_name).components().count() != 1 {
            return Err(invalid_data("Invalid slide image path."));
        }
        files.push(path.join("notebook/slides").join(slide.file_name));
    }
    if let Ok(meta) = fs::read(path.join("meta.json"))
        && let Ok(value) = serde_json::from_slice::<serde_json::Value>(&meta)
        && let Some(ids) = value.get("matterIds").and_then(serde_json::Value::as_array)
    {
        for id in ids.iter().filter_map(serde_json::Value::as_str) {
            if safe_component(id) {
                files.push(library.join("matters").join(id).join("matter.json"));
            }
        }
    }
    quick_stamp_files(&mut files)
}

fn quick_source_stamp(path: &Path) -> io::Result<String> {
    let session = fs::read(path.join("session.json"))?;
    let active_version = serde_json::from_slice::<serde_json::Value>(&session)
        .ok()
        .and_then(|value| {
            value
                .get("activeVersion")
                .and_then(serde_json::Value::as_str)
                .map(str::to_owned)
        })
        .unwrap_or_else(|| "v1".to_owned());
    source_signature(path, &active_version)
}

#[cfg(windows)]
fn stamp_windows_file(path: &Path, digest: &mut Sha256) -> io::Result<()> {
    use std::os::windows::{fs::OpenOptionsExt, io::AsRawHandle};
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_BASIC_INFO, FILE_ID_INFO, FILE_READ_ATTRIBUTES, FileBasicInfo, FileIdInfo,
        GetFileInformationByHandleEx,
    };
    let file = fs::OpenOptions::new()
        .access_mode(FILE_READ_ATTRIBUTES)
        .open(path)?;
    let mut basic = FILE_BASIC_INFO::default();
    let mut identity = FILE_ID_INFO::default();
    // SAFETY: file owns the live handle and both output buffers have the matching Windows layout.
    unsafe {
        if GetFileInformationByHandleEx(
            file.as_raw_handle(),
            FileBasicInfo,
            (&raw mut basic).cast(),
            size_of::<FILE_BASIC_INFO>() as u32,
        ) == 0
        {
            return Err(io::Error::last_os_error());
        }
        digest.update(basic.ChangeTime.to_le_bytes());
        digest.update(basic.CreationTime.to_le_bytes());
        if GetFileInformationByHandleEx(
            file.as_raw_handle(),
            FileIdInfo,
            (&raw mut identity).cast(),
            size_of::<FILE_ID_INFO>() as u32,
        ) != 0
        {
            digest.update(identity.VolumeSerialNumber.to_le_bytes());
            digest.update(identity.FileId.Identifier);
        }
    }
    Ok(())
}

fn quick_stamp_files(files: &mut [PathBuf]) -> io::Result<String> {
    files.sort();
    let mut digest = Sha256::new();
    let mut previous: Option<&Path> = None;
    for path in files.iter() {
        if previous == Some(path.as_path()) {
            continue;
        }
        previous = Some(path);
        digest.update(path.as_os_str().to_string_lossy().as_bytes());
        digest.update(
            path.file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .as_bytes(),
        );
        match fs::symlink_metadata(path) {
            Ok(metadata) if metadata.file_type().is_file() => {
                digest.update(b"file");
                digest.update(metadata.len().to_le_bytes());
                #[cfg(unix)]
                {
                    use std::os::unix::fs::MetadataExt;
                    digest.update(metadata.ino().to_le_bytes());
                    digest.update(metadata.ctime().to_le_bytes());
                    digest.update(metadata.ctime_nsec().to_le_bytes());
                }
                #[cfg(windows)]
                stamp_windows_file(path, &mut digest)?;
                let modified = metadata
                    .modified()
                    .ok()
                    .and_then(|value| value.duration_since(UNIX_EPOCH).ok())
                    .unwrap_or_default();
                digest.update(modified.as_secs().to_le_bytes());
                digest.update(modified.subsec_nanos().to_le_bytes());
            }
            Ok(metadata) if metadata.file_type().is_dir() => {
                digest.update(b"directory");
            }
            Ok(_) => {
                digest.update(b"other");
            }
            Err(error) if error.kind() == ErrorKind::NotFound => {
                digest.update(b"missing");
            }
            Err(error) => return Err(error),
        }
    }
    Ok(hex::encode(digest.finalize()))
}

fn validate_listing(root: &Path, listing: &NotebookListing) -> io::Result<PathBuf> {
    let path = listing_directory(root, listing)?;
    validate_listing_files(&path, &listing.id)?;
    Ok(path)
}

fn listing_directory(root: &Path, listing: &NotebookListing) -> io::Result<PathBuf> {
    let sessions = root.join("sessions").canonicalize()?;
    let metadata = fs::symlink_metadata(&listing.path)?;
    if !metadata.file_type().is_dir() {
        return Err(invalid_data("Notebook folder is not a real directory."));
    }
    let path = listing.path.canonicalize()?;
    if path.parent() != Some(sessions.as_path()) {
        return Err(invalid_data("Notebook folder is outside the library."));
    }
    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or_default();
    if name.is_empty() || name.starts_with('.') || listing.id.is_empty() {
        return Err(invalid_data("Invalid notebook identity."));
    }
    Ok(path)
}

fn can_retain_omitted(folder: &Path, id: &str, version: &str) -> bool {
    // A save may finish between discovery and pruning. In that case the
    // canonical files must still describe the cached meeting and version.
    match validate_listing_files(folder, id) {
        Ok(current) if current != version => return false,
        Err(error) => return retryable_read(&error),
        Ok(_) => {}
    }
    match fs::read(folder.join("meta.json")) {
        Ok(bytes) => serde_json::from_slice::<serde_json::Value>(&bytes)
            .map_or_else(|error| error.is_eof(), |meta| meta.is_object()),
        Err(error) => error.kind() == ErrorKind::NotFound || retryable_read(&error),
    }
}

fn retryable_read(error: &io::Error) -> bool {
    // Sharing and lock violations during a Windows save are transient.
    #[cfg(windows)]
    if matches!(error.raw_os_error(), Some(32 | 33)) {
        return true;
    }
    // A partial session.json can be observed while a notebook is being saved.
    error.get_ref().is_some_and(|e| e.is::<serde_json::Error>())
        || matches!(
            error.kind(),
            ErrorKind::WouldBlock | ErrorKind::Interrupted | ErrorKind::UnexpectedEof
        )
}

fn validate_listing_files(path: &Path, id: &str) -> io::Result<String> {
    let session_file = path.join("session.json");
    reject_symlink(&session_file)?;
    reject_symlink(&path.join("meta.json"))?;
    reject_symlink(&path.join("notebook"))?;
    reject_symlink(&path.join("notebook/notebook.json"))?;
    let session: serde_json::Value = serde_json::from_slice(&fs::read(session_file)?)
        .map_err(|error| io::Error::new(ErrorKind::InvalidData, error))?;
    if session.get("id").and_then(serde_json::Value::as_str) != Some(id) {
        return Err(invalid_data("Notebook identity changed while indexing."));
    }
    let version = session
        .get("activeVersion")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("v1");
    if !safe_component(version) {
        return Err(invalid_data("Invalid active transcript version."));
    }
    let version_dir = if version == "v1" {
        path.to_owned()
    } else {
        reject_symlink(&path.join("versions"))?;
        let version_dir = path.join("versions").join(version);
        reject_symlink(&version_dir)?;
        version_dir
    };
    for source in ["transcript.jsonl", "edits.json", "speakers.json"] {
        reject_symlink(&version_dir.join(source))?;
    }
    reject_symlink(&path.join("notebook/slides"))?;
    if let Ok(annotations) = Notebook::read_annotations(path) {
        for slide in annotations.slides {
            if slide.file_name.is_empty() || Path::new(&slide.file_name).components().count() != 1 {
                return Err(invalid_data("Invalid slide image path."));
            }
            reject_symlink(&path.join("notebook/slides").join(slide.file_name))?;
        }
    }
    Ok(version.to_owned())
}

fn reject_symlink(path: &Path) -> io::Result<()> {
    if let Ok(metadata) = fs::symlink_metadata(path)
        && metadata.file_type().is_symlink()
    {
        return Err(invalid_data("Symbolic links are not indexed."));
    }
    Ok(())
}

fn canonical_library(root: &Path) -> io::Result<PathBuf> {
    let root = root.canonicalize()?;
    if !root.is_dir() {
        return Err(invalid_data("Library root must be a directory."));
    }
    if fs::symlink_metadata(root.join("library-id")).is_ok()
        || fs::symlink_metadata(root.join("session.json")).is_ok()
    {
        return Err(invalid_data(
            "Choose a Sonafolio library folder, not a shared marker or session folder.",
        ));
    }
    let sessions = root.join("sessions");
    match fs::symlink_metadata(&sessions) {
        Ok(_) => {
            let canonical_sessions = sessions.canonicalize()?;
            if canonical_sessions.parent() != Some(root.as_path()) || !canonical_sessions.is_dir() {
                return Err(invalid_data(
                    "The sessions directory must remain inside this library.",
                ));
            }
        }
        Err(error) if error.kind() == ErrorKind::NotFound => {}
        Err(error) => return Err(error),
    }
    Ok(root)
}

fn path_hash(path: &Path) -> String {
    hex::encode(Sha256::digest(
        path.as_os_str().to_string_lossy().as_bytes(),
    ))
}

fn safe_component(id: &str) -> bool {
    !id.is_empty()
        && id != "."
        && id != ".."
        && id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
}

fn safe_permitted_path(root: &Path, path: &Path) -> bool {
    let Ok(sessions) = root.join("sessions").canonicalize() else {
        return false;
    };
    let Ok(metadata) = fs::symlink_metadata(path) else {
        return false;
    };
    if !metadata.file_type().is_dir() {
        return false;
    }
    path.canonicalize()
        .is_ok_and(|canonical| canonical.parent() == Some(sessions.as_path()))
}

fn reject_database_symlink(database: &Path) -> io::Result<()> {
    if let Ok(metadata) = fs::symlink_metadata(database)
        && (metadata.file_type().is_symlink() || !metadata.file_type().is_file())
    {
        return Err(invalid_data("Search index path is not a regular file."));
    }
    Ok(())
}

fn ensure_private_directory(directory: &Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = fs::metadata(directory)?.permissions().mode();
        if mode & 0o077 != 0 {
            return Err(io::Error::new(
                ErrorKind::PermissionDenied,
                "The local search index directory is not private.",
            ));
        }
    }
    #[cfg(not(unix))]
    let _ = directory;
    Ok(())
}

fn remote_mount(root: &Path) -> bool {
    #[cfg(target_os = "linux")]
    {
        if let Ok(mounts) = fs::read_to_string("/proc/self/mountinfo") {
            let mut best = (0, false);
            for line in mounts.lines() {
                let Some((left, right)) = line.split_once(" - ") else {
                    continue;
                };
                let mut left = left.split_whitespace();
                let _ = left.next();
                let _ = left.next();
                let _ = left.next();
                let _ = left.next();
                let Some(mount) = left.next() else {
                    continue;
                };
                let mount = mount.replace("\\040", " ");
                let mount_path = Path::new(&mount);
                if root.starts_with(mount_path) && mount.len() >= best.0 {
                    let filesystem = right.split_whitespace().next().unwrap_or("");
                    best = (
                        mount.len(),
                        matches!(
                            filesystem,
                            "nfs"
                                | "nfs4"
                                | "cifs"
                                | "smb3"
                                | "sshfs"
                                | "9p"
                                | "ceph"
                                | "fuse.sshfs"
                        ),
                    );
                }
            }
            return best.1;
        }
    }
    #[cfg(target_os = "macos")]
    {
        if let Ok(output) = std::process::Command::new("/sbin/mount").output()
            && let Ok(text) = String::from_utf8(output.stdout)
        {
            let mut best = (0usize, false);
            for line in text.lines() {
                let Some((_, rest)) = line.split_once(" on ") else {
                    continue;
                };
                let Some((mount, details)) = rest.rsplit_once(" (") else {
                    continue;
                };
                let mount_path = Path::new(mount);
                if root.starts_with(mount_path) && mount.len() >= best.0 {
                    let kind = details.split([',', ')']).next().unwrap_or("");
                    best = (
                        mount.len(),
                        matches!(kind, "nfs" | "smbfs" | "afpfs" | "webdav" | "fuse"),
                    );
                }
            }
            return best.1;
        }
    }
    #[cfg(target_os = "windows")]
    {
        use std::path::{Component, Prefix};
        let Some(Component::Prefix(prefix)) = root.components().next() else {
            return true;
        };
        let drive = match prefix.kind() {
            Prefix::Disk(letter) | Prefix::VerbatimDisk(letter) => {
                [u16::from(letter), u16::from(b':'), u16::from(b'\\'), 0]
            }
            _ => return true,
        };
        // canonicalize returns a verbatim drive path on Windows, including for a normal NTFS folder.
        // SAFETY: drive is a NUL-terminated UTF-16 drive root and lives for the duration of the call.
        unsafe { windows_sys::Win32::Storage::FileSystem::GetDriveTypeW(drive.as_ptr()) == 4 }
    }
    #[cfg(not(windows))]
    {
        false
    }
}

fn sha256(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}
fn invalid_data(message: &str) -> io::Error {
    io::Error::new(ErrorKind::InvalidData, message)
}
fn sql_error(error: rusqlite::Error) -> io::Error {
    io::Error::other(error)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn meeting(
        root: &Path,
        directory: &str,
        id: &str,
        transcript: &str,
        slide: Option<&str>,
        notes: &str,
    ) -> PathBuf {
        let session = root.join("sessions").join(directory);
        fs::create_dir_all(&session).unwrap();
        fs::write(session.join("session.json"), format!(
            r#"{{"schemaVersion":4,"id":"{id}","startedAtUtc":"2026-12-01T10:00:00Z","endedAtUtc":"2026-12-01T11:00:00Z","activeVersion":"v1","app":"Meet"}}"#
        )).unwrap();
        fs::write(
            session.join("meta.json"),
            r#"{"schemaVersion":2,"title":"Review","matterIds":["case"],"participants":[{"id":"p-1","name":"Morgan","side":"Remote","role":"Owner","isSelf":true,"personId":"person-1","clusterKey":"Remote:0"},{"id":"p-2","name":"Élodie","side":"Local","role":"Observer"}]}"#,
        )
        .unwrap();
        fs::write(session.join("transcript.jsonl"), format!(
            "{{\"seq\":1,\"kind\":\"segment\",\"source\":\"Local\",\"startMs\":1000,\"endMs\":2000,\"text\":{}}}\n",
            serde_json::to_string(transcript).unwrap()
        )).unwrap();
        fs::create_dir_all(session.join("notebook/slides")).unwrap();
        let slide_data = slide.map(|text| {
            let id = "00000000-0000-0000-0000-000000000022";
            let file = "00000000000000000000000000000022.jpg";
            fs::write(session.join("notebook/slides").join(file), b"slide image").unwrap();
            serde_json::json!({"id":id,"elapsedMs":2500,"provider":"screen","pinned":false,"fileName":file,"sha256":sha256(b"slide image"),"ocrText":text})
        });
        let slide_rows = slide_data.into_iter().collect::<Vec<_>>();
        fs::write(session.join("notebook/notebook.json"), serde_json::to_vec(&serde_json::json!({
            "schemaVersion":1,"notes":notes,"entries":[{"id":"action-1","elapsedMs":3000,"kind":"Action","text":"Send approved budget","owner":"Morgan","completed":false}],"slides":slide_rows,"drafts":[]
        })).unwrap()).unwrap();
        session
    }

    fn open_index(root: &Path) -> (LibraryIndex, Vec<NotebookListing>) {
        let listings = Notebook::discover(root).unwrap();
        let mut index = LibraryIndex::open(root).unwrap();
        let report = index.reconcile(&listings, &AtomicBool::new(false)).unwrap();
        assert_eq!(report.failed, 0);
        (index, listings)
    }

    #[test]
    fn disabled_index_is_respected_by_new_readers_and_writers() {
        let root = tempfile::tempdir().unwrap();
        let other = tempfile::tempdir().unwrap();
        let policy = IndexSettings::lock(root.path()).unwrap();
        let marker = policy.marker.clone();
        let mut index = LibraryIndex::open(root.path()).unwrap();
        index.clear().unwrap();
        drop(index);
        policy.disable().unwrap();
        drop(policy);
        assert!(LibraryIndex::open(root.path()).is_err());
        assert!(LibraryIndex::open_read_only(root.path()).is_err());
        assert!(LibraryIndex::open(other.path()).is_ok());
        let policy = IndexSettings::lock(root.path()).unwrap();
        policy.enable().unwrap();
        drop(policy);
        assert!(LibraryIndex::open(root.path()).is_ok());
        fs::remove_dir_all(marker.parent().unwrap()).unwrap();
    }

    #[test]
    fn clear_reclaims_private_text_from_database_and_wal() {
        let directory = tempfile::tempdir().unwrap();
        let private = "synthetic note for the index clear regression";
        meeting(
            directory.path(),
            "meeting",
            "meeting",
            "Sample transcript",
            None,
            private,
        );
        let (mut index, _) = open_index(directory.path());
        index.clear().unwrap();
        assert_eq!(index.counts().unwrap(), (0, 0));
        drop(index);

        let cache = directory.path().join(".sonafolio-index");
        let text = private.as_bytes();
        for name in ["index.sqlite3", "index.sqlite3-wal"] {
            match fs::read(cache.join(name)) {
                Ok(bytes) => assert!(!bytes.windows(text.len()).any(|part| part == text)),
                Err(error) if name.ends_with("-wal") && error.kind() == ErrorKind::NotFound => {}
                Err(error) => panic!("Could not read {name}: {error}"),
            }
        }
    }

    #[test]
    fn exact_search_combines_sources_but_obeys_transcript_scope() {
        let directory = tempfile::tempdir().unwrap();
        meeting(
            directory.path(),
            "legacy-folder-name",
            "meeting-1",
            "Confirm the livraison date",
            Some("Plafond budgétaire: 40 000"),
            "Ask about revised forecast.",
        );
        meeting(
            directory.path(),
            "speech-only",
            "meeting-2",
            "livraison plafond remains open",
            None,
            "",
        );
        let (index, listings) = open_index(directory.path());
        let query = SearchQuery {
            text: "livraison plafond".to_owned(),
            ..Default::default()
        };
        let all = index.exact_candidates(&query, &listings, false).unwrap();
        assert_eq!(all, vec!["meeting-1", "meeting-2"]);
        let speech = index.exact_candidates(&query, &listings, true).unwrap();
        assert_eq!(speech, vec!["meeting-2"]);
        let ranked = index
            .ranked("livraison plafond", &listings, false, 20)
            .unwrap();
        assert!(!ranked.is_empty());
        assert!(ranked.iter().all(|passage| {
            listings
                .iter()
                .any(|listing| listing.id == passage.session_id)
        }));
        let projected = index.projected_session(&listings[0]).unwrap().unwrap();
        assert_eq!(projected.session_id, listings[0].id);
        assert!(!projected.lines.is_empty());
        let passages = index.passages(&listings[0], false).unwrap().unwrap();
        assert!(
            passages
                .iter()
                .any(|passage| passage.source == PassageSource::Slide)
        );
        assert!(
            passages
                .iter()
                .any(|passage| passage.source == PassageSource::Note)
        );
        assert!(
            passages
                .iter()
                .any(|passage| passage.source == PassageSource::Moment)
        );
        assert_eq!(
            passages
                .iter()
                .find(|passage| passage.source == PassageSource::Slide)
                .unwrap()
                .slide_id
                .as_deref(),
            Some("00000000-0000-0000-0000-000000000022")
        );
        assert_eq!(
            index
                .current_actions(&listings[0])
                .unwrap()
                .unwrap()
                .1
                .len(),
            1
        );
        let current_participants = index.current_actions(&listings[0]).unwrap().unwrap().0;
        assert_eq!(
            current_participants
                .iter()
                .map(|participant| participant.id.as_str())
                .collect::<Vec<_>>(),
            vec!["p-1", "p-2"]
        );
        assert_eq!(current_participants[0].saved_person_id(), Some("person-1"));
        assert!(current_participants[0].is_self);
        assert_eq!(
            index
                .projected_session(&listings[0])
                .unwrap()
                .unwrap()
                .participants,
            vec!["Morgan", "Élodie"]
        );
    }

    #[test]
    fn quote_search_stays_parameterized_and_short_unicode_matches_indexed_text() {
        let directory = tempfile::tempdir().unwrap();
        meeting(
            directory.path(),
            "one",
            "one",
            "D'accord, \"l'été confirmé\" with a brief note",
            None,
            "",
        );
        let (index, listings) = open_index(directory.path());
        let quote = SearchQuery {
            text: "été".to_owned(),
            ..Default::default()
        };
        assert_eq!(
            index.exact_candidates(&quote, &listings, true).unwrap(),
            vec!["one"]
        );
        let short = SearchQuery {
            text: "é".to_owned(),
            ..Default::default()
        };
        assert_eq!(
            index.exact_candidates(&short, &listings, true).unwrap(),
            vec!["one"]
        );
        let short_ascii = SearchQuery {
            text: "a".to_owned(),
            ..Default::default()
        };
        assert_eq!(
            index
                .exact_candidates(&short_ascii, &listings, true)
                .unwrap(),
            vec!["one"]
        );
        assert!(!index.ranked("a", &listings, true, 10).unwrap().is_empty());
    }

    #[test]
    fn normalized_exact_search_is_precise_for_accents_punctuation_and_short_originals() {
        let directory = tempfile::tempdir().unwrap();
        meeting(
            directory.path(),
            "accented",
            "accented",
            "L'été confirmé",
            None,
            "",
        );
        meeting(
            directory.path(),
            "hyphen",
            "hyphen",
            "well-known process",
            None,
            "",
        );
        meeting(
            directory.path(),
            "spaced",
            "spaced",
            "well known process",
            None,
            "",
        );
        let original_only = meeting(directory.path(), "original", "original", "İ", None, "");
        fs::write(
            original_only.join("edits.json"),
            r#"{"schemaVersion":2,"corrections":{"1":{"text":""}}}"#,
        )
        .unwrap();
        for id in ["accented", "hyphen", "spaced", "original"] {
            fs::write(
                directory.path().join("sessions").join(id).join("meta.json"),
                r#"{"schemaVersion":2,"title":"Review","matterIds":["case"],"participants":[]}"#,
            )
            .unwrap();
        }
        let (index, listings) = open_index(directory.path());
        let candidates = |text: &str| {
            index
                .exact_candidates(
                    &SearchQuery {
                        text: text.to_owned(),
                        ..Default::default()
                    },
                    &listings,
                    true,
                )
                .unwrap()
        };
        assert_eq!(candidates("ÉTÉ"), vec!["accented"]);
        assert_eq!(candidates("well-known"), vec!["hyphen"]);
        assert_eq!(candidates("İ"), vec!["original"]);
    }

    #[test]
    fn original_only_rows_timing_and_insert_identity_survive_projection() {
        let directory = tempfile::tempdir().unwrap();
        let session = meeting(
            directory.path(),
            "projection",
            "projection",
            "Original wording",
            None,
            "",
        );
        fs::write(session.join("edits.json"), r#"{"schemaVersion":2,"corrections":{"1":{"text":""}},"insertions":{"insert-1":{"text":"Inserted context","startMs":3000,"speakerParticipantId":"p-1"}}}"#).unwrap();
        let listings = Notebook::discover(directory.path()).unwrap();
        let mut index = LibraryIndex::open(directory.path()).unwrap();
        let report = index.reconcile(&listings, &AtomicBool::new(false)).unwrap();
        assert_eq!(report.failed, 0);
        assert_eq!(
            index
                .exact_candidates(
                    &SearchQuery {
                        text: "Original wording".into(),
                        ..Default::default()
                    },
                    &listings,
                    true
                )
                .unwrap(),
            vec!["projection"]
        );
        let projected = index.projected_session(&listings[0]).unwrap().unwrap();
        assert_eq!(projected.lines[0].text, "");
        assert_eq!(
            projected.lines[0].original_text.as_deref(),
            Some("Original wording")
        );
        assert_eq!(projected.lines[0].start_ms, Some(1000));
        assert_eq!(projected.lines[1].insertion_id.as_deref(), Some("insert-1"));
        assert_eq!(projected.lines[1].start_ms, Some(3000));

        let raw = r#"{"seq":1,"kind":"segment","source":"Local","startMs":1000,"timingUnavailable":true,"text":"Original wording"}"#;
        fs::write(session.join("transcript.jsonl"), raw).unwrap();
        fs::write(session.join("edits.json"), r#"{"schemaVersion":2}"#).unwrap();
        let refreshed = Notebook::discover(directory.path()).unwrap();
        index
            .reconcile(&refreshed, &AtomicBool::new(false))
            .unwrap();
        assert_eq!(
            index
                .projected_session(&refreshed[0])
                .unwrap()
                .unwrap()
                .lines[0]
                .start_ms,
            None
        );
    }

    #[test]
    fn oversized_passage_is_marked_stale_for_canonical_fallback() {
        let directory = tempfile::tempdir().unwrap();
        let text = format!("overflowneedle {}", "x".repeat(MAX_INDEXED_TEXT));
        meeting(directory.path(), "large", "large", &text, None, "");
        let listings = Notebook::discover(directory.path()).unwrap();
        let mut index = LibraryIndex::open(directory.path()).unwrap();
        let report = index.reconcile(&listings, &AtomicBool::new(false)).unwrap();
        assert_eq!(report.failed, 1);
        assert_eq!(
            index
                .exact_candidates(
                    &SearchQuery {
                        text: "overflowneedle".into(),
                        ..Default::default()
                    },
                    &listings,
                    true
                )
                .unwrap(),
            vec!["large"]
        );
        assert_eq!(index.counts().unwrap().0, 0);
    }

    #[test]
    fn transcript_speaker_labels_are_indexed_once_even_without_participants() {
        let directory = tempfile::tempdir().unwrap();
        let session = meeting(
            directory.path(),
            "speaker-label",
            "speaker-label",
            "Budget confirmed",
            None,
            "",
        );
        fs::write(
            session.join("meta.json"),
            r#"{"schemaVersion":2,"title":"Review","matterIds":["case"],"participants":[]}"#,
        )
        .unwrap();
        fs::write(session.join("transcript.jsonl"), "{\"seq\":1,\"kind\":\"segment\",\"source\":\"Local\",\"startMs\":1000,\"text\":\"Budget confirmed\",\"speakerLabel\":\"Spoken only\"}\n{\"seq\":2,\"kind\":\"segment\",\"source\":\"Local\",\"startMs\":2000,\"text\":\"Still confirmed\",\"speakerLabel\":\"Spoken only\"}\n").unwrap();
        let (index, listings) = open_index(directory.path());
        assert_eq!(
            index
                .exact_candidates(
                    &SearchQuery {
                        text: "Spoken only".into(),
                        ..Default::default()
                    },
                    &listings,
                    true
                )
                .unwrap(),
            vec!["speaker-label"]
        );
        assert_eq!(index.connection.query_row("SELECT count(*) FROM passages WHERE session_id='speaker-label' AND source='speaker'", [], |row| row.get::<_,i64>(0)).unwrap(), 1);
    }

    #[cfg(unix)]
    #[test]
    fn freshness_detects_same_size_same_mtime_file_replacement() {
        let directory = tempfile::tempdir().unwrap();
        let session = meeting(
            directory.path(),
            "replace",
            "replace",
            "Confirm delivery",
            None,
            "",
        );
        let (index, listings) = open_index(directory.path());
        let transcript = session.join("transcript.jsonl");
        let modified = fs::metadata(&transcript).unwrap().modified().unwrap();
        let replacement = session.join("replacement.jsonl");
        let mut bytes = fs::read(&transcript).unwrap();
        let text = b"Confirm delivery";
        let at = bytes
            .windows(text.len())
            .position(|window| window == text)
            .unwrap();
        bytes[at..at + text.len()].copy_from_slice(b"Revised delivery");
        fs::write(&replacement, bytes).unwrap();
        std::fs::OpenOptions::new()
            .write(true)
            .open(&replacement)
            .unwrap()
            .set_times(std::fs::FileTimes::new().set_modified(modified))
            .unwrap();
        fs::rename(&replacement, &transcript).unwrap();
        assert!(index.source_state(&listings[0]).unwrap().is_none());
    }

    #[test]
    fn slide_freshness_uses_validated_file_name_from_annotations() {
        let directory = tempfile::tempdir().unwrap();
        let session = meeting(
            directory.path(),
            "slide-name",
            "slide-name",
            "Review deck",
            Some("budget"),
            "",
        );
        let old_image = session.join("notebook/slides/00000000000000000000000000000022.jpg");
        let id = "a0000000-0000-0000-0000-000000000022";
        let image_name = "a00000000000000000000000000000022.jpg";
        let image = session.join("notebook/slides").join(image_name);
        fs::rename(old_image, &image).unwrap();
        let annotation_path = session.join("notebook/notebook.json");
        let mut annotations: serde_json::Value =
            serde_json::from_slice(&fs::read(&annotation_path).unwrap()).unwrap();
        annotations["slides"][0]["id"] = serde_json::Value::String(id.to_ascii_uppercase());
        annotations["slides"][0]["fileName"] = serde_json::Value::String(image_name.to_owned());
        fs::write(&annotation_path, serde_json::to_vec(&annotations).unwrap()).unwrap();
        let (index, listings) = open_index(directory.path());
        let modified = fs::metadata(&image).unwrap().modified().unwrap();
        let replacement = image.with_extension("replacement");
        fs::write(&replacement, b"other image").unwrap();
        std::fs::OpenOptions::new()
            .write(true)
            .open(&replacement)
            .unwrap()
            .set_times(std::fs::FileTimes::new().set_modified(modified))
            .unwrap();
        fs::rename(replacement, &image).unwrap();
        assert!(index.source_state(&listings[0]).unwrap().is_none());
    }

    #[test]
    fn facets_compare_instants_with_offsets_and_large_scopes_are_batched() {
        let directory = tempfile::tempdir().unwrap();
        meeting(directory.path(), "one", "one", "Confirm delivery", None, "");
        let (index, listings) = open_index(directory.path());
        let after = SearchQuery {
            text: "Confirm".to_owned(),
            from_utc: Some("2026-12-01T09:00:00-02:00".to_owned()),
            ..Default::default()
        };
        assert!(
            index
                .exact_candidates(&after, &listings, true)
                .unwrap()
                .is_empty()
        );
        let mut broad_scope = listings.clone();
        for i in 0..1100 {
            let mut item = listings[0].clone();
            item.id = format!("missing-{i}");
            item.path = directory.path().join("sessions").join(&item.id);
            broad_scope.push(item);
        }
        assert_eq!(
            index
                .exact_candidates(
                    &SearchQuery {
                        text: "delivery".into(),
                        ..Default::default()
                    },
                    &broad_scope,
                    true
                )
                .unwrap()
                .len(),
            1101
        );
    }

    #[test]
    fn ranking_uses_unique_terms_and_unicode_token_index_and_v1_migrates() {
        let directory = tempfile::tempdir().unwrap();
        meeting(
            directory.path(),
            "rare",
            "rare",
            "Quasar forecast quasar, Élodie prévoit ça",
            None,
            "",
        );
        meeting(
            directory.path(),
            "common",
            "common",
            "Forecast report due today",
            None,
            "",
        );
        let (index, listings) = open_index(directory.path());
        let ranked = index
            .ranked("forecast quasar forecast forecast", &listings, true, 10)
            .unwrap();
        assert_eq!(
            ranked.first().map(|passage| passage.session_id.as_str()),
            Some("rare")
        );
        assert!(
            index
                .ranked("Élodie, prévoit?", &listings, true, 10)
                .unwrap()
                .iter()
                .any(|passage| passage.session_id == "rare")
        );
        index.connection.execute_batch("DROP TABLE passages_fts_tokens; UPDATE metadata SET value='1' WHERE key='schema_version';").unwrap();
        drop(index);
        let migrated = LibraryIndex::open(directory.path()).unwrap();
        assert!(
            !migrated
                .ranked("Quasar", &listings, true, 10)
                .unwrap()
                .is_empty()
        );
        assert_eq!(
            migrated
                .connection
                .query_row(
                    "SELECT value FROM metadata WHERE key='schema_version'",
                    [],
                    |row| row.get::<_, String>(0)
                )
                .unwrap(),
            "5"
        );
        migrated.connection.execute_batch("DROP TABLE session_matters; DROP TABLE session_participants; UPDATE metadata SET value='2' WHERE key='schema_version';").unwrap();
        drop(migrated);
        let migrated_v2 = LibraryIndex::open(directory.path()).unwrap();
        assert_eq!(
            migrated_v2
                .projected_session(&listings[0])
                .unwrap()
                .unwrap()
                .participants,
            vec!["Morgan", "Élodie"]
        );
    }

    #[test]
    fn warm_reconcile_preserves_passages_and_source_changes_are_conservative() {
        let directory = tempfile::tempdir().unwrap();
        let session = meeting(
            directory.path(),
            "alias",
            "stable-id",
            "Original delivery",
            None,
            "",
        );
        let (mut index, listings) = open_index(directory.path());
        index.connection.execute("INSERT INTO working_notes(session_id,version,recipe,input_hash,body) VALUES('stable-id','v1','recipe','hash','cached')", []).unwrap();
        index.connection.execute("INSERT INTO passage_vectors(session_id,version,recipe,dimensions,input_hash,vector) VALUES('stable-id','v1','recipe',1,'hash',X'00000000')", []).unwrap();
        index.connection.execute("INSERT INTO vector_manifests(session_id,version,recipe,dimensions,source_stamp,origins) VALUES('stable-id','v1','recipe',1,'stamp','[]')", []).unwrap();
        let before = index
            .connection
            .query_row(
                "SELECT id,fingerprint FROM passages WHERE source='transcript'",
                [],
                |row| Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?)),
            )
            .unwrap();
        let warm = index.reconcile(&listings, &AtomicBool::new(false)).unwrap();
        assert_eq!(warm.indexed, 1);
        assert_eq!(
            index
                .connection
                .query_row(
                    "SELECT id,fingerprint FROM passages WHERE source='transcript'",
                    [],
                    |row| Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?))
                )
                .unwrap(),
            before
        );
        fs::write(session.join("transcript.jsonl"), r#"{"seq":1,"kind":"segment","source":"Local","startMs":1000,"endMs":2000,"text":"Updated delivery"}"#).unwrap();
        assert_eq!(
            index
                .exact_transcript_candidates("updated", &[("stable-id", session.as_path())])
                .unwrap(),
            vec!["stable-id"]
        );
        let changed = index
            .reconcile(
                &Notebook::discover(directory.path()).unwrap(),
                &AtomicBool::new(false),
            )
            .unwrap();
        assert_eq!(changed.failed, 0, "{changed:?}");
        assert_ne!(
            index
                .connection
                .query_row(
                    "SELECT fingerprint FROM passages WHERE source='transcript'",
                    [],
                    |row| row.get::<_, String>(0)
                )
                .unwrap(),
            before.1
        );
        assert_eq!(
            index
                .connection
                .query_row(
                    "SELECT count(*) FROM working_notes WHERE session_id='stable-id'",
                    [],
                    |row| row.get::<_, i64>(0)
                )
                .unwrap(),
            1
        );
        assert_eq!(
            index
                .connection
                .query_row(
                    "SELECT count(*) FROM passage_vectors WHERE session_id='stable-id'",
                    [],
                    |row| row.get::<_, i64>(0)
                )
                .unwrap(),
            1
        );
        assert_eq!(
            index
                .connection
                .query_row(
                    "SELECT count(*) FROM vector_manifests WHERE session_id='stable-id'",
                    [],
                    |row| row.get::<_, i64>(0)
                )
                .unwrap(),
            1
        );
        fs::create_dir_all(session.join("versions/v2-review")).unwrap();
        fs::write(session.join("versions/v2-review/transcript.jsonl"), r#"{"seq":2,"kind":"segment","source":"Local","startMs":1000,"text":"Reviewed delivery"}"#).unwrap();
        let session_json = fs::read_to_string(session.join("session.json"))
            .unwrap()
            .replace(
                "\"activeVersion\":\"v1\"",
                "\"activeVersion\":\"v2-review\"",
            );
        fs::write(session.join("session.json"), session_json).unwrap();
        index
            .reconcile(
                &Notebook::discover(directory.path()).unwrap(),
                &AtomicBool::new(false),
            )
            .unwrap();
        assert_eq!(
            index
                .connection
                .query_row(
                    "SELECT count(*) FROM working_notes WHERE session_id='stable-id'",
                    [],
                    |row| row.get::<_, i64>(0)
                )
                .unwrap(),
            0
        );
        assert_eq!(
            index
                .connection
                .query_row(
                    "SELECT count(*) FROM passage_vectors WHERE session_id='stable-id'",
                    [],
                    |row| row.get::<_, i64>(0)
                )
                .unwrap(),
            0
        );
        assert_eq!(
            index
                .connection
                .query_row(
                    "SELECT count(*) FROM vector_manifests WHERE session_id='stable-id'",
                    [],
                    |row| row.get::<_, i64>(0)
                )
                .unwrap(),
            0
        );
    }

    #[test]
    fn schema_five_moves_only_256d_vectors_and_preserves_derived_state() {
        let directory = tempfile::tempdir().unwrap();
        meeting(
            directory.path(),
            "vector-meeting",
            "vector-meeting",
            "Current transcript",
            None,
            "",
        );
        let (index, listings) = open_index(directory.path());
        let make_vectors = |dimensions: usize| vec![("a".repeat(64), vec![0.25; dimensions])];
        let source_stamp: String = index
            .connection
            .query_row(
                "SELECT source_stamp FROM sessions WHERE id='vector-meeting'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        for dimensions in [256, 512] {
            let key = EmbeddingKey {
                scope: DerivedKey {
                    session_id: "vector-meeting",
                    version: "v1",
                    recipe: "recipe",
                },
                dimensions,
            };
            index
                .put_passage_vectors(key, &make_vectors(dimensions))
                .unwrap();
            index
                .save_vector_manifest(key, &source_stamp, "[0]")
                .unwrap();
        }
        index
            .replace_working_notes(
                DerivedKey {
                    session_id: "vector-meeting",
                    version: "v1",
                    recipe: "summary",
                },
                &[("b".repeat(64), "cached note".to_owned())],
            )
            .unwrap();
        // Make the legacy FTS contents observably different so a v4 -> v5 open proves it did
        // not rebuild either FTS table while applying the storage-only migration.
        index
            .connection
            .execute(
                "DELETE FROM passages_fts WHERE rowid=(SELECT id FROM passages WHERE source='transcript' LIMIT 1)",
                [],
            )
            .unwrap();
        let fts_count: i64 = index
            .connection
            .query_row("SELECT count(*) FROM passages_fts", [], |row| row.get(0))
            .unwrap();

        // Emulate the shipped v4 layout with both widths in the composite table.
        index.connection.execute_batch(
            "INSERT OR REPLACE INTO passage_vectors(session_id,version,recipe,dimensions,input_hash,vector) SELECT session_id,version,recipe,dimensions,input_hash,vector FROM passage_vectors_256;\
             DROP TABLE passage_vectors_256;\
             DELETE FROM metadata WHERE key='vectors_256_reclaim';\
             UPDATE metadata SET value='4' WHERE key='schema_version';\
             CREATE TRIGGER interrupt_migration BEFORE DELETE ON passage_vectors BEGIN SELECT RAISE(ABORT,'interrupted'); END;",
        ).unwrap();

        assert!(LibraryIndex::open(directory.path()).is_err());
        assert_eq!(check_existing_schema(&index.connection).unwrap(), Some(4));
        let rolled_back: (i64, bool) = index.connection.query_row(
            "SELECT count(*), EXISTS(SELECT 1 FROM sqlite_schema WHERE name='passage_vectors_256') FROM passage_vectors",
            [], |row| Ok((row.get(0)?, row.get(1)?)),
        ).unwrap();
        assert_eq!(rolled_back, (2, false));
        index
            .connection
            .execute_batch("DROP TRIGGER interrupt_migration")
            .unwrap();
        drop(index);

        let migrated = LibraryIndex::open(directory.path()).unwrap();
        assert_eq!(
            migrated
                .connection
                .query_row(
                    "SELECT value FROM metadata WHERE key='schema_version'",
                    [],
                    |row| row.get::<_, String>(0)
                )
                .unwrap(),
            "5"
        );
        assert_eq!(
            migrated
                .connection
                .query_row("SELECT count(*) FROM passage_vectors_256", [], |row| row
                    .get::<_, i64>(0))
                .unwrap(),
            1
        );
        assert_eq!(
            migrated
                .connection
                .query_row("SELECT count(*) FROM passage_vectors", [], |row| row
                    .get::<_, i64>(0))
                .unwrap(),
            1
        );
        assert_eq!(
            migrated
                .connection
                .query_row("SELECT dimensions FROM passage_vectors", [], |row| row
                    .get::<_, i64>(0))
                .unwrap(),
            512
        );
        assert_eq!(
            migrated
                .connection
                .query_row(
                    "SELECT count(*) FROM metadata WHERE key='vectors_256_reclaim'",
                    [],
                    |row| row.get::<_, i64>(0)
                )
                .unwrap(),
            0
        );
        assert_eq!(
            migrated
                .connection
                .query_row("PRAGMA freelist_count", [], |row| row.get::<_, i64>(0))
                .unwrap(),
            0
        );
        assert_eq!(
            migrated
                .connection
                .query_row("SELECT count(*) FROM passages_fts", [], |row| row
                    .get::<_, i64>(0))
                .unwrap(),
            fts_count
        );
        assert_eq!(
            migrated
                .working_notes(DerivedKey {
                    session_id: "vector-meeting",
                    version: "v1",
                    recipe: "summary"
                })
                .unwrap()
                .get(&"b".repeat(64))
                .map(String::as_str),
            Some("cached note")
        );
        for dimensions in [256, 512] {
            let key = EmbeddingKey {
                scope: DerivedKey {
                    session_id: "vector-meeting",
                    version: "v1",
                    recipe: "recipe",
                },
                dimensions,
            };
            assert_eq!(
                migrated
                    .passage_vectors(key)
                    .unwrap()
                    .get(&"a".repeat(64))
                    .unwrap(),
                &vec![0.25; dimensions]
            );
            assert_eq!(
                migrated
                    .vector_manifest(key, &source_stamp)
                    .unwrap()
                    .as_deref(),
                Some("[0]")
            );
        }
        // A stale active-version write is rejected by the source SELECT for both layouts.
        let stale_key = EmbeddingKey {
            scope: DerivedKey {
                session_id: "vector-meeting",
                version: "v0",
                recipe: "recipe",
            },
            dimensions: 256,
        };
        migrated
            .put_passage_vectors(stale_key, &make_vectors(256))
            .unwrap();
        assert!(migrated.passage_vectors(stale_key).unwrap().is_empty());
        migrated
            .forget_passage_vectors(
                EmbeddingKey {
                    scope: DerivedKey {
                        session_id: "vector-meeting",
                        version: "v1",
                        recipe: "recipe",
                    },
                    dimensions: 256,
                },
                &["a".repeat(64)],
            )
            .unwrap();
        assert!(
            migrated
                .passage_vectors(EmbeddingKey {
                    scope: DerivedKey {
                        session_id: "vector-meeting",
                        version: "v1",
                        recipe: "recipe"
                    },
                    dimensions: 256
                })
                .unwrap()
                .is_empty()
        );

        migrated
            .connection
            .execute("DELETE FROM sessions WHERE id='vector-meeting'", [])
            .unwrap();
        assert_eq!(
            migrated
                .connection
                .query_row("SELECT count(*) FROM passage_vectors_256", [], |row| row
                    .get::<_, i64>(0))
                .unwrap(),
            0
        );
        assert_eq!(
            migrated
                .connection
                .query_row("SELECT count(*) FROM passage_vectors", [], |row| row
                    .get::<_, i64>(0))
                .unwrap(),
            0
        );
        assert_eq!(migrated.counts().unwrap().0, 0);
        assert_eq!(listings.len(), 1);
    }

    #[test]
    fn temporary_read_failure_keeps_vectors_but_never_serves_a_stale_meeting() {
        let directory = tempfile::tempdir().unwrap();
        let session = meeting(directory.path(), "one", "one", "Budget", None, "");
        let (mut index, listings) = open_index(directory.path());
        let key = EmbeddingKey {
            scope: DerivedKey {
                session_id: "one",
                version: "v1",
                recipe: "test",
            },
            dimensions: 2,
        };
        let vector = ("a".repeat(64), vec![0.25, 0.75]);
        index
            .put_passage_vectors(key, std::slice::from_ref(&vector))
            .unwrap();
        let path = session.join("session.json");
        let original = fs::read(&path).unwrap();
        assert!(
            !index
                .ranked("budget", &listings, false, 10)
                .unwrap()
                .is_empty()
        );
        fs::write(&path, b"{").unwrap();
        let cancel = AtomicBool::new(false);
        assert_eq!(index.reconcile(&listings, &cancel).unwrap().failed, 1);
        assert_eq!(index.counts().unwrap().0, 1);
        assert!(index.source_state(&listings[0]).unwrap().is_none());
        assert!(
            index
                .ranked("budget", &listings, false, 10)
                .unwrap()
                .is_empty()
        );
        assert!(index.projected_session(&listings[0]).unwrap().is_none());
        assert_eq!(index.passage_vectors(key).unwrap()[&vector.0], vector.1);
        let rediscovered = Notebook::discover(directory.path()).unwrap();
        assert!(rediscovered.is_empty());
        index.reconcile(&rediscovered, &cancel).unwrap();
        assert_eq!(index.passage_vectors(key).unwrap()[&vector.0], vector.1);
        fs::write(&path, original).unwrap();
        // The metadata write can finish after discovery but before pruning.
        index.reconcile(&rediscovered, &cancel).unwrap();
        assert_eq!(index.passage_vectors(key).unwrap()[&vector.0], vector.1);
        assert_eq!(index.reconcile(&listings, &cancel).unwrap().indexed, 1);
        assert!(index.source_state(&listings[0]).unwrap().is_some());
        assert!(
            !index
                .ranked("budget", &listings, false, 10)
                .unwrap()
                .is_empty()
        );
        assert_eq!(index.passage_vectors(key).unwrap()[&vector.0], vector.1);
        fs::remove_dir_all(session).unwrap();
        index.reconcile(&[], &cancel).unwrap();
        assert!(index.passage_vectors(key).unwrap().is_empty());
    }

    #[test]
    fn failed_replacement_at_a_different_path_does_not_retain_old_content() {
        let directory = tempfile::tempdir().unwrap();
        let session = meeting(directory.path(), "one", "one", "Budget", None, "");
        let (mut index, mut listings) = open_index(directory.path());
        let moved = session.with_file_name("other");
        fs::rename(&session, &moved).unwrap();
        fs::write(moved.join("session.json"), b"{").unwrap();
        listings[0].path = moved;
        assert_eq!(
            index
                .reconcile(&listings, &AtomicBool::new(false))
                .unwrap()
                .failed,
            1
        );
        assert_eq!(index.counts().unwrap().0, 0);
    }

    #[test]
    fn removed_meetings_are_pruned_and_future_schema_is_left_untouched() {
        let directory = tempfile::tempdir().unwrap();
        let session = meeting(directory.path(), "one", "one", "Budget", None, "");
        let (mut index, _) = open_index(directory.path());
        assert_eq!(index.counts().unwrap().0, 1);
        fs::remove_dir_all(session).unwrap();
        index.reconcile(&[], &AtomicBool::new(false)).unwrap();
        assert_eq!(index.counts().unwrap(), (0, 0));
        index
            .connection
            .execute(
                "UPDATE metadata SET value='99' WHERE key='schema_version'",
                [],
            )
            .unwrap();
        drop(index);
        assert!(LibraryIndex::open(directory.path()).is_err());
        let verify =
            Connection::open(directory.path().join(".sonafolio-index/index.sqlite3")).unwrap();
        assert_eq!(
            verify
                .query_row(
                    "SELECT value FROM metadata WHERE key='schema_version'",
                    [],
                    |row| row.get::<_, String>(0)
                )
                .unwrap(),
            "99"
        );
    }

    #[test]
    fn corrupt_catalog_recovers_only_inside_private_index_directory() {
        let directory = tempfile::tempdir().unwrap();
        let private = directory.path().join(".sonafolio-index");
        fs::create_dir_all(&private).unwrap();
        fs::write(private.join("index.sqlite3"), b"not a sqlite database").unwrap();
        let index = LibraryIndex::open(directory.path()).unwrap();
        assert_eq!(index.counts().unwrap(), (0, 0));
        assert!(fs::read_dir(private).unwrap().any(|entry| {
            entry
                .unwrap()
                .file_name()
                .to_string_lossy()
                .contains("corrupt-")
        }));
    }

    #[test]
    fn public_open_rejects_marker_and_individual_session_roots() {
        let marker_root = tempfile::tempdir().unwrap();
        fs::write(
            marker_root.path().join("library-id"),
            b"shared-library-marker",
        )
        .unwrap();
        assert!(LibraryIndex::open(marker_root.path()).is_err());
        let session_root = tempfile::tempdir().unwrap();
        fs::write(session_root.path().join("session.json"), b"{}").unwrap();
        assert!(LibraryIndex::open(session_root.path()).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn public_open_rejects_sessions_symlink_outside_library() {
        use std::os::unix::fs::symlink;
        let library = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        symlink(outside.path(), library.path().join("sessions")).unwrap();
        assert!(LibraryIndex::open(library.path()).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn symlinked_transcripts_are_not_indexed() {
        use std::os::unix::fs::symlink;
        let directory = tempfile::tempdir().unwrap();
        let session = meeting(
            directory.path(),
            "linked",
            "linked",
            "unsafe source",
            None,
            "",
        );
        let elsewhere = directory.path().join("outside.jsonl");
        fs::write(&elsewhere, "{}").unwrap();
        fs::remove_file(session.join("transcript.jsonl")).unwrap();
        symlink(elsewhere, session.join("transcript.jsonl")).unwrap();
        let listings = Notebook::discover(directory.path()).unwrap();
        let mut index = LibraryIndex::open(directory.path()).unwrap();
        let report = index.reconcile(&listings, &AtomicBool::new(false)).unwrap();
        assert_eq!(report.failed, 1);
        assert_eq!(index.counts().unwrap().0, 0);
    }
}
