use crate::{
    Consent,
    audit::{self, AuditEntry},
    catalog::{Catalog, Entry, check_cancelled, read_json},
    ensure_child_dir,
    protocol::ToolProvider,
    semantic::{self, Candidate, SemanticConfig},
};
use localscribe_assistant::{SummariesFile, SummaryVersion};
use localscribe_notebook::{
    Notebook, TranscriptRow,
    matters::MatterIndex,
    search::{SearchQuery, SearchSession, passes_facets, search},
};
use serde::{Deserialize, de::DeserializeOwned};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    ops::Range,
    path::PathBuf,
    sync::atomic::{AtomicBool, Ordering as AtomicOrdering},
};
use time::{Duration, OffsetDateTime, format_description::well_known::Rfc3339};

const CONTRACT: usize = 1;
const MAX_READ_CHARS: usize = 15_000;
const MAX_READ_ROWS: usize = 300;
const MAX_SUMMARY_BYTES: u64 = 16 * 1024 * 1024;
const NOT_ENABLED: &str = "MCP access not enabled in LocalScribe Settings";
const NOT_VISIBLE: &str = "not found or not exposed";
const UNAVAILABLE: &str = "Could not read the selected LocalScribe library.";
const INVALID_CURSOR: &str = "Cursor invalid or the transcript changed. Restart the read.";

/// Read-only access to the authorized part of one local recording library.
pub struct Corpus {
    root: PathBuf,
    semantic: Option<SemanticConfig>,
}

type Payload = (Value, Vec<String>, usize);
type Reply = Result<Payload, String>;

impl Corpus {
    pub fn new(root: PathBuf, semantic: Option<SemanticConfig>) -> Self {
        Self { root, semantic }
    }

    fn call_authorized(
        &self,
        name: &str,
        arguments: Value,
        consent: &Consent,
        cancelled: &AtomicBool,
    ) -> Reply {
        match name {
            "search_transcripts" | "search_transcripts_semantic" => {
                let arguments: QueryArgs = parse_args(arguments)?;
                let query = arguments.filters.query(arguments.query)?;
                if query.text.trim().is_empty() {
                    return Err("query must be non-empty".into());
                }
                let limit = arguments.limit.clamp(1, 50) as usize;
                let catalog = Catalog::scan(&self.root, consent, cancelled)
                    .map_err(|_| UNAVAILABLE.to_owned())?;
                let labels = self.labels(consent);
                if name == "search_transcripts" {
                    Self::lexical(catalog, &query, limit, &labels, cancelled)
                } else {
                    let (candidates, unreadable) = semantic_candidates(catalog, &query, cancelled)?;
                    let (mut value, ids, count) = semantic::search(
                        self.semantic.as_ref(),
                        &self.root,
                        &query.text,
                        limit,
                        candidates,
                        unreadable,
                        cancelled,
                    )?;
                    if let Some(hits) = value.get_mut("hits").and_then(Value::as_array_mut) {
                        for hit in hits {
                            if let Some(ids) = hit.get("matters").and_then(Value::as_array) {
                                let names = ids
                                    .iter()
                                    .filter_map(Value::as_str)
                                    .map(|id| labels.get(id).map_or(id, String::as_str))
                                    .collect::<Vec<_>>();
                                hit["matters"] = json!(names);
                            }
                        }
                    }
                    Ok((value, ids, count))
                }
            }
            "list_sessions" => {
                let arguments: ListArgs = parse_args(arguments)?;
                let query = arguments.filters.query(String::new())?;
                let catalog = Catalog::scan(&self.root, consent, cancelled)
                    .map_err(|_| UNAVAILABLE.to_owned())?;
                Self::list_sessions(catalog, &query, arguments, &self.labels(consent), cancelled)
            }
            "list_matters" => self.list_collections(consent, cancelled),
            "read_transcript" => {
                let arguments: ReadArgs = parse_args(arguments)?;
                let entry = self.one(&arguments.session_id, consent)?;
                let book = entry.transcript().map_err(|_| UNAVAILABLE.to_owned())?;
                Self::read_transcript(&book, &arguments)
            }
            "get_summary" => {
                let arguments: SessionArgs = parse_args(arguments)?;
                let entry = self.one(&arguments.session_id, consent)?;
                Self::get_summary(&entry)
            }
            _ => Err("Unknown LocalScribe tool.".into()),
        }
    }

    fn one(&self, id: &str, consent: &Consent) -> Result<Entry, String> {
        Catalog::one(&self.root, id, consent)
            .ok()
            .flatten()
            .ok_or_else(|| NOT_VISIBLE.to_owned())
    }

    fn collection_index(&self) -> MatterIndex {
        let index = || {
            let root = crate::canonical_root(&self.root)?;
            let matters = ensure_child_dir(&root, "matters", false)?;
            read_json::<MatterIndex>(&matters.join("matters.json"), 4 * 1024 * 1024)
        };
        index().unwrap_or_default()
    }

    fn labels(&self, consent: &Consent) -> BTreeMap<String, String> {
        self.collection_index()
            .matters
            .into_iter()
            .filter(|collection| consent.allowed_matter_ids.contains(&collection.id))
            .map(|collection| {
                let reference = collection.reference.filter(|value| !value.is_empty());
                let label = match reference {
                    Some(reference) => format!("{}-{reference} {}", collection.id, collection.name),
                    None => format!("{} {}", collection.id, collection.name),
                };
                (collection.id, label)
            })
            .collect()
    }

    fn lexical(
        catalog: Catalog,
        query: &SearchQuery,
        limit: usize,
        labels: &BTreeMap<String, String>,
        cancelled: &AtomicBool,
    ) -> Reply {
        let mut unreadable = catalog.unreadable;
        let mut total = 0usize;
        let mut ranked = Vec::<RankedHit>::new();
        for entry in catalog.entries {
            check_cancelled(cancelled).map_err(|error| error.to_string())?;
            let Ok(book) = entry.transcript() else {
                unreadable += usize::from(entry.attributable());
                continue;
            };
            let session = SearchSession::from(&book);
            let Some(result) = search(std::slice::from_ref(&session), query).pop() else {
                continue;
            };
            let matches = result.hits.len();
            total = total.saturating_add(matches);
            let matters = collection_labels(&session.matter_ids, labels);
            let date = entry.date(session.started_at_utc.as_deref());
            for hit in result.hits.into_iter().take(limit) {
                ranked.push(RankedHit {
                    matches,
                    start: session.started_at_utc.clone(),
                    session_id: session.session_id.clone(),
                    output: json!({
                        "session_id": session.session_id, "title": session.title,
                        "date_local": date, "app": session.app, "matters": matters,
                        "speaker": hit.speaker, "seq": hit.seq,
                        "part_index": hit.part_index, "start_ms": hit.start_ms,
                        "snippet": hit.snippet, "matches_original_only": hit.matches_original_only,
                        "is_speaker_name_match": hit.is_speaker_name_match
                    }),
                });
            }
            if ranked.len() > limit * 2 {
                rank_hits(&mut ranked, limit);
            }
        }
        rank_hits(&mut ranked, limit);
        let ids = ranked
            .iter()
            .map(|hit| hit.session_id.clone())
            .collect::<BTreeSet<_>>();
        let hits = ranked.into_iter().map(|hit| hit.output).collect::<Vec<_>>();
        let count = hits.len();
        Ok((
            json!({
                "contract_version": CONTRACT, "index_as_of_utc": now(),
                "total_hits": total, "unreadable_sessions": unreadable, "hits": hits
            }),
            ids.into_iter().collect(),
            count,
        ))
    }

    fn list_sessions(
        catalog: Catalog,
        query: &SearchQuery,
        args: ListArgs,
        labels: &BTreeMap<String, String>,
        cancelled: &AtomicBool,
    ) -> Reply {
        let mut candidates = Vec::new();
        let mut unreadable = catalog.unreadable;
        for entry in catalog.entries {
            check_cancelled(cancelled).map_err(|error| error.to_string())?;
            let Ok(book) = entry.transcript() else {
                unreadable += usize::from(entry.attributable());
                continue;
            };
            let session = SearchSession::from(&book);
            if passes_facets(&session, query) {
                let stored_start = session
                    .started_at_utc
                    .as_deref()
                    .and_then(|date| OffsetDateTime::parse(date, &Rfc3339).ok());
                candidates.push((stored_start, session.session_id.clone(), json!({
                    "session_id": session.session_id, "title": session.title,
                    "date_local": entry.date(session.started_at_utc.as_deref()), "app": session.app,
                    "matters": collection_labels(&session.matter_ids, labels),
                    "approx_duration_ms": (book.duration_ms > 0).then_some(book.duration_ms),
                    "has_summary": summary(&entry).is_some()
                })));
            }
        }
        candidates.sort_by(|(astart, aid, _), (bstart, bid, _)| {
            bstart.cmp(astart).then_with(|| aid.cmp(bid))
        });
        let total = candidates.len();
        let (ids, page): (Vec<_>, Vec<_>) = candidates
            .into_iter()
            .skip(args.offset.max(0) as usize)
            .take(args.limit.clamp(1, 100) as usize)
            .map(|(_, id, record)| (id, record))
            .unzip();
        let count = page.len();
        Ok((
            json!({
                "contract_version": CONTRACT, "index_as_of_utc": now(),
                "total": total, "unreadable_sessions": unreadable, "sessions": page
            }),
            ids,
            count,
        ))
    }

    fn list_collections(&self, consent: &Consent, cancelled: &AtomicBool) -> Reply {
        let catalog =
            Catalog::scan(&self.root, consent, cancelled).map_err(|_| UNAVAILABLE.to_owned())?;
        let mut counts = BTreeMap::<String, usize>::new();
        for entry in catalog.entries {
            check_cancelled(cancelled).map_err(|error| error.to_string())?;
            if entry.transcript().is_ok() {
                for id in entry.collections().iter().collect::<BTreeSet<_>>() {
                    *counts.entry(id.clone()).or_default() += 1;
                }
            }
        }
        let collections = self
            .collection_index()
            .matters
            .into_iter()
            .filter(|collection| consent.allowed_matter_ids.contains(&collection.id))
            .map(|collection| {
                json!({
                    "id": collection.id, "name": collection.name, "reference": collection.reference,
                    "session_count": counts.get(&collection.id).copied().unwrap_or_default()
                })
            })
            .collect::<Vec<_>>();
        let count = collections.len();
        Ok((
            json!({"contract_version": CONTRACT, "matters": collections}),
            Vec::new(),
            count,
        ))
    }

    fn read_transcript(book: &Notebook, args: &ReadArgs) -> Reply {
        let mut span = selected_span(&book.transcript, args)?;
        let scope = cursor_scope(book, &span);
        if let Some(cursor) = &args.cursor {
            let (sig, position) = cursor.split_once(':').ok_or(INVALID_CURSOR)?;
            let position = position.parse::<usize>().map_err(|_| INVALID_CURSOR)?;
            if sig != scope || position < span.start || position >= span.end {
                return Err(INVALID_CURSOR.into());
            }
            span.start = position;
        }
        let mut rows = Vec::new();
        let mut chars = 0usize;
        let mut at = span.start;
        while at < span.end && rows.len() < MAX_READ_ROWS {
            let row = &book.transcript[at];
            let count = row.text.chars().count();
            if !rows.is_empty() && chars.saturating_add(count) > MAX_READ_CHARS {
                break;
            }
            if count > MAX_READ_CHARS {
                return Err("One transcript row exceeds the read limit.".into());
            }
            chars += count;
            let anchored = !row.marker && row.insertion_id.is_none();
            rows.push(json!({
                "kind": if row.marker { "marker" } else { "speech" },
                "seq": anchored.then_some(row.seq), "part_index": anchored.then_some(row.part_index),
                "start_ms": row.start_ms, "end_ms": row.end_ms,
                "speaker": (!row.marker).then_some(&row.label), "text": row.text,
                "insertion_id": row.insertion_id
            }));
            at += 1;
        }
        let count = rows.len();
        let next = (at < span.end).then(|| format!("{scope}:{at}"));
        Ok((
            json!({
                "contract_version": CONTRACT, "session_id": book.id,
                "version_id": book.active_version, "rows": rows, "next_cursor": next
            }),
            vec![book.id.clone()],
            count,
        ))
    }

    fn get_summary(entry: &Entry) -> Reply {
        let version = summary(entry).ok_or("no summary for this session")?;
        if version.content_markdown.len() > 84 * 1024 {
            return Err("The summary exceeds the read limit.".into());
        }
        let value = json!({
            "contract_version": CONTRACT, "session_id": entry.id(),
            "content_markdown": version.content_markdown, "created_at": version.created_at,
            "model_file": version.model.file, "backend": version.model.backend,
            "cuda_fell_to_cpu": version.cuda_fell_to_cpu, "stale": version.stale,
            "source_transcript_version": version.source_transcript_version
        });
        Ok((value, vec![entry.id().to_owned()], 1))
    }
}

impl ToolProvider for Corpus {
    fn tools(&self) -> Vec<Value> {
        crate::tools::definitions()
    }

    fn call(&self, name: &str, args: Value, cancelled: &AtomicBool) -> Result<Value, String> {
        let consent = Consent::load(&self.root);
        let mut audit = AuditEntry {
            tool: name.to_owned(),
            args_json: args.to_string(),
            matter_ids: args
                .get("matter_id")
                .and_then(Value::as_str)
                .map(str::to_owned)
                .into_iter()
                .collect(),
            session_ids: Vec::new(),
            result_count: 0,
            result_chars: 0,
            outcome: "denied".into(),
        };
        let outcome = if !consent.enabled {
            Err(NOT_ENABLED.into())
        } else {
            self.call_authorized(name, args, &consent, cancelled)
        };
        let outcome = match outcome {
            Ok((value, ids, count)) if !cancelled.load(AtomicOrdering::Acquire) => {
                let current = Consent::load(&self.root);
                if current.enabled != consent.enabled
                    || current.allow_unassigned != consent.allow_unassigned
                    || current.allowed_matter_ids != consent.allowed_matter_ids
                {
                    Err("Notebook access changed. Run the request again.".into())
                } else {
                    audit.session_ids = ids;
                    audit.result_count = count;
                    audit.result_chars = value.to_string().chars().count();
                    audit.outcome = "ok".into();
                    Ok(value)
                }
            }
            Ok(_) => Err("Request cancelled.".into()),
            Err(error) => {
                if error != NOT_ENABLED && error != NOT_VISIBLE {
                    audit.outcome = "error".into();
                }
                Err(error)
            }
        };
        let saved = audit::append(&self.root, &audit);
        if saved.is_err() && outcome.is_ok() {
            return Err("Could not write the LocalScribe access log.".into());
        }
        outcome
    }
}

struct RankedHit {
    matches: usize,
    start: Option<String>,
    session_id: String,
    output: Value,
}

fn rank_hits(hits: &mut Vec<RankedHit>, limit: usize) {
    hits.sort_by(|first, second| {
        second
            .matches
            .cmp(&first.matches)
            .then_with(|| second.start.cmp(&first.start))
            .then_with(|| first.session_id.cmp(&second.session_id))
    });
    hits.truncate(limit);
}

fn semantic_candidates(
    catalog: Catalog,
    query: &SearchQuery,
    cancelled: &AtomicBool,
) -> Result<(Vec<Candidate>, usize), String> {
    let mut unreadable = catalog.unreadable;
    let mut candidates = Vec::new();
    for entry in catalog.entries {
        check_cancelled(cancelled).map_err(|error| error.to_string())?;
        let Ok(book) = entry.transcript() else {
            unreadable += usize::from(entry.attributable());
            continue;
        };
        let search = SearchSession::from(&book);
        if passes_facets(&search, query) {
            candidates.push(Candidate {
                date_local: entry.date(search.started_at_utc.as_deref()),
                path: entry.path,
                search,
            });
        }
    }
    Ok((candidates, unreadable))
}

fn summary(entry: &Entry) -> Option<SummaryVersion> {
    let dir = ensure_child_dir(&entry.path, "assistant", false).ok()?;
    let file: SummariesFile = read_json(&dir.join("summaries.json"), MAX_SUMMARY_BYTES).ok()?;
    if file.schema_version > 1 {
        return None;
    }
    file.versions
        .into_iter()
        .max_by_key(|version| OffsetDateTime::parse(&version.created_at, &Rfc3339).ok())
}

fn collection_labels<'a>(ids: &'a [String], labels: &'a BTreeMap<String, String>) -> Vec<&'a str> {
    ids.iter()
        .map(|id| labels.get(id).unwrap_or(id).as_str())
        .collect()
}

fn selected_span(rows: &[TranscriptRow], args: &ReadArgs) -> Result<Range<usize>, String> {
    let anchored = |row: &TranscriptRow| !row.marker && row.insertion_id.is_none();
    if let Some(seq) = args.around_seq {
        let center = rows.iter().position(|row| {
            anchored(row)
                && row.seq == seq
                && args
                    .around_part_index
                    .is_none_or(|part| row.part_index == part)
        });
        let Some(center) = center else {
            return Err("The requested transcript position was not found.".into());
        };
        let context = args.context.clamp(0, 100) as usize;
        return Ok(center.saturating_sub(context)..(center + context + 1).min(rows.len()));
    }
    if args.from_seq.is_none() && args.to_seq.is_none() {
        return Ok(0..rows.len());
    }
    let mut matching = rows
        .iter()
        .enumerate()
        .filter(|(_, row)| {
            anchored(row)
                && args.from_seq.is_none_or(|from| row.seq >= from)
                && args.to_seq.is_none_or(|to| row.seq <= to)
        })
        .map(|(index, _)| index);
    let Some(start) = matching.next() else {
        return Ok(0..0);
    };
    Ok(start..matching.next_back().unwrap_or(start) + 1)
}

fn cursor_scope(book: &Notebook, span: &Range<usize>) -> String {
    let mut digest = Sha256::new();
    for value in [book.id.as_str(), book.active_version.as_str()] {
        digest.update((value.len() as u64).to_le_bytes());
        digest.update(value.as_bytes());
    }
    digest.update((span.start as u64).to_le_bytes());
    digest.update((span.end as u64).to_le_bytes());
    for row in &book.transcript[span.clone()] {
        for value in [&row.label, &row.text] {
            digest.update((value.len() as u64).to_le_bytes());
            digest.update(value.as_bytes());
        }
        digest.update(row.seq.to_le_bytes());
        digest.update(row.part_index.to_le_bytes());
        digest.update(row.start_ms.to_le_bytes());
        digest.update(row.end_ms.to_le_bytes());
        digest.update([u8::from(row.marker)]);
        if let Some(id) = &row.insertion_id {
            digest.update(id.as_bytes());
        }
        digest.update([0]);
    }
    format!("{:x}", digest.finalize())
}

fn parse_args<T: DeserializeOwned>(args: Value) -> Result<T, String> {
    serde_json::from_value(args).map_err(|_| "Invalid LocalScribe tool arguments.".into())
}

fn now() -> String {
    OffsetDateTime::now_utc()
        .format(&Rfc3339)
        .unwrap_or_default()
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Facets {
    matter_id: Option<String>,
    from_date: Option<String>,
    to_date: Option<String>,
    app: Option<String>,
}

impl Facets {
    fn query(&self, text: String) -> Result<SearchQuery, String> {
        let date = |value: &str, upper: bool| {
            let start = (value.len() == 10)
                .then(|| format!("{value}T00:00:00Z"))
                .and_then(|raw| OffsetDateTime::parse(&raw, &Rfc3339).ok())
                .ok_or("Expected calendar dates in yyyy-MM-dd format.")?;
            start
                .checked_add(Duration::days(i64::from(upper)))
                .and_then(|value| value.format(&Rfc3339).ok())
                .ok_or("Expected calendar dates in yyyy-MM-dd format.")
        };
        Ok(SearchQuery {
            text,
            matter_id: self.matter_id.clone(),
            from_utc: self
                .from_date
                .as_deref()
                .map(|value| date(value, false))
                .transpose()?,
            to_utc: self
                .to_date
                .as_deref()
                .map(|value| date(value, true))
                .transpose()?,
            app: self.app.clone(),
        })
    }
}

#[derive(Deserialize)]
struct QueryArgs {
    query: String,
    #[serde(flatten)]
    filters: Facets,
    #[serde(default = "ten")]
    limit: i32,
}

#[derive(Deserialize)]
struct ListArgs {
    #[serde(flatten)]
    filters: Facets,
    #[serde(default)]
    offset: i32,
    #[serde(default = "twenty")]
    limit: i32,
}

#[derive(Deserialize)]
struct ReadArgs {
    session_id: String,
    from_seq: Option<u64>,
    to_seq: Option<u64>,
    around_seq: Option<u64>,
    around_part_index: Option<u32>,
    #[serde(default = "ten")]
    context: i32,
    cursor: Option<String>,
}

#[derive(Deserialize)]
struct SessionArgs {
    session_id: String,
}

const fn ten() -> i32 {
    10
}
const fn twenty() -> i32 {
    20
}
