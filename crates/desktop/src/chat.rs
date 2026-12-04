use super::{
    Reader,
    assistant::{assistant_error, interrupted_for_recording},
    assistant_queue::JobHandle,
    button,
    runtime_setup::AssistantTask,
    text_entry::TextEntry,
    timestamp,
};
use crate::appearance::{Language, colors, language};
use gpui::{
    ClipboardItem, Context, Entity, Focusable, FontWeight, Role, ScrollHandle, Window, div,
    prelude::*,
};
use localscribe_assistant::{
    SummaryError, calibration,
    chat_store::{
        AnswerLine, ChatLog, ChatStore, ChatThread, ChatTurn, CitationChip, EvidenceReference,
    },
    evidence::{EvidenceSource, current_annotation_sources, resolve_evidence},
    question::{
        FollowUpHints, QuestionPhase, QuestionProgress, QuestionRequest, RetrievalCoverage,
        answer_with_retrieval_coverage,
    },
};
use localscribe_library_index::{LibraryIndex, RankedPassage};
use localscribe_notebook::{
    Notebook, NotebookListing, action_owner_key, matters, personal_action_owner,
};
use std::{
    collections::BTreeSet,
    io,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::Duration,
};
use time::{OffsetDateTime, format_description::well_known::Rfc3339};
use uuid::Uuid;

mod collection;

#[derive(Clone)]
enum ChatScope {
    Meeting {
        path: PathBuf,
        version: String,
        readonly: bool,
    },
    Matter {
        library: PathBuf,
        id: String,
    },
    Library {
        library: PathBuf,
    },
}

impl ChatScope {
    fn folder(&self) -> PathBuf {
        match self {
            Self::Meeting { path, .. } => path.clone(),
            Self::Matter { library, id } => library.join("matters").join(id),
            Self::Library { library } => library.clone(),
        }
    }

    fn writable(&self) -> bool {
        !matches!(self, Self::Meeting { readonly: true, .. })
    }

    fn includes(&self, book: &Notebook) -> bool {
        match self {
            Self::Matter { id, .. } => book.matter_ids.contains(id),
            Self::Meeting { .. } | Self::Library { .. } => true,
        }
    }

    fn notebooks(
        &self,
        locale: Language,
        recent_pair: bool,
    ) -> io::Result<(Vec<Notebook>, Vec<String>, Vec<PathBuf>)> {
        match self {
            Self::Meeting { path, version, .. } => Ok((
                vec![Notebook::open_version(path, version)?],
                Vec::new(),
                vec![path.clone()],
            )),
            Self::Matter { library, id } => {
                let mut matter = matters::open_with_sessions(library, id)?.ok_or_else(|| {
                    io::Error::other(locale.pick(
                        "This collection could not be opened.",
                        "Impossible d’ouvrir cette collection.",
                    ))
                })?;
                if recent_pair {
                    matter.sessions.sort_by_cached_key(|s| {
                        std::cmp::Reverse(
                            s.started_at_utc
                                .as_deref()
                                .and_then(|v| chrono::DateTime::parse_from_rfc3339(v).ok()),
                        )
                    });
                    if matter.sessions.len() < 2 {
                        return Err(io::Error::other(locale.pick(
                            "This comparison needs two meetings.",
                            "Cette comparaison nécessite deux réunions.",
                        )));
                    }
                    matter.sessions.truncate(2);
                }
                let mut notebooks = Vec::new();
                let mut unavailable = Vec::new();
                let mut paths = Vec::new();
                for listing in matter.sessions {
                    paths.push(listing.path.clone());
                    match Notebook::open(&listing.path) {
                        Ok(notebook) => notebooks.push(notebook),
                        Err(_) => unavailable.push(
                            listing
                                .path
                                .file_name()
                                .unwrap_or_default()
                                .to_string_lossy()
                                .into_owned(),
                        ),
                    }
                }
                Ok((notebooks, unavailable, paths))
            }
            Self::Library { library } => {
                let mut listings = Notebook::discover(library)?;
                listings.sort_by(|left, right| right.started_at_utc.cmp(&left.started_at_utc));
                let mut notebooks = Vec::new();
                let mut unavailable = Vec::new();
                let mut paths = Vec::new();
                for listing in listings {
                    paths.push(listing.path.clone());
                    match Notebook::open(&listing.path) {
                        Ok(notebook) => notebooks.push(notebook),
                        Err(_) => unavailable.push(listing.id),
                    }
                }
                Ok((notebooks, unavailable, paths))
            }
        }
    }

    fn listings(&self) -> io::Result<(PathBuf, Vec<NotebookListing>)> {
        let (root, matter_id) = match self {
            Self::Meeting { path, .. } => {
                let root = path
                    .parent()
                    .and_then(Path::parent)
                    .unwrap_or_else(|| Path::new(""));
                (root.to_owned(), None)
            }
            Self::Matter { library, id } => (library.clone(), Some(id.as_str())),
            Self::Library { library } => (library.clone(), None),
        };
        let listings = Notebook::discover(&root)?
            .into_iter()
            .filter(|listing| {
                matter_id.is_none_or(|id| listing.matter_ids.iter().any(|tag| tag == id))
            })
            .collect();
        Ok((root, listings))
    }

    fn open_evidence(
        &self,
        evidence: &EvidenceReference,
        locale: Language,
    ) -> io::Result<EvidencePreview> {
        let unavailable = || {
            io::Error::other(locale.pick(
                "The cited recording is no longer available in this scope.",
                "L’enregistrement cité n’est plus disponible dans cet espace.",
            ))
        };
        match self {
            Self::Meeting {
                path,
                version,
                readonly,
            } => {
                if version != &evidence.version_id {
                    return Err(unavailable());
                }
                evidence_at(path, *readonly, evidence, locale)
            }
            Self::Matter { library, id } => {
                let matter = matters::open_with_sessions(library, id)?.ok_or_else(unavailable)?;
                let mut matches = matter
                    .sessions
                    .into_iter()
                    .filter(|item| item.id == evidence.session_id);
                let item = matches.next().ok_or_else(unavailable)?;
                if matches.next().is_some() {
                    return Err(unavailable());
                }
                let book = Notebook::open(&item.path)?;
                if book.id != evidence.session_id
                    || book.active_version != evidence.version_id
                    || !book.matter_ids.iter().any(|matter_id| matter_id == id)
                {
                    return Err(unavailable());
                }
                checked_preview(item.path, false, book, evidence, locale)
            }
            Self::Library { library } => {
                let mut matches = Notebook::discover(library)?
                    .into_iter()
                    .filter(|listing| listing.id == evidence.session_id);
                let item = matches.next().ok_or_else(unavailable)?;
                if matches.next().is_some() {
                    return Err(unavailable());
                }
                let book = Notebook::open(&item.path)?;
                if book.id != evidence.session_id || book.active_version != evidence.version_id {
                    return Err(unavailable());
                }
                checked_preview(item.path, false, book, evidence, locale)
            }
        }
    }
}

fn evidence_at(
    path: &Path,
    readonly: bool,
    reference: &EvidenceReference,
    locale: Language,
) -> io::Result<EvidencePreview> {
    let notebook = Notebook::open_version(path, &reference.version_id)?;
    checked_preview(path.to_owned(), readonly, notebook, reference, locale)
}

fn checked_preview(
    path: PathBuf,
    readonly: bool,
    book: Notebook,
    reference: &EvidenceReference,
    locale: Language,
) -> io::Result<EvidencePreview> {
    let unavailable = || {
        io::Error::other(locale.pick(
            "The cited source has changed. Ask again for a current source.",
            "La source citée a changé. Reposez la question pour obtenir une source à jour.",
        ))
    };
    let (index, source_text, source_label) = if reference.source_kind.is_empty() {
        let index = resolve_evidence(&book, reference).ok_or_else(unavailable)?;
        (
            index,
            book.transcript[index].text.clone(),
            book.transcript[index].source.clone(),
        )
    } else {
        if book.id != reference.session_id || book.active_version != reference.version_id {
            return Err(unavailable());
        }
        let annotations = Notebook::read_annotations(&path).map_err(|_| unavailable())?;
        let current = current_annotation_sources(&book, &annotations)
            .into_iter()
            .filter(|source| {
                source.source_kind == reference.source_kind
                    && source.source_id == reference.source_id
                    && source.fingerprint == reference.text_fingerprint
                    && source.snapshot_fingerprint == reference.source_fingerprint
                    && source.source_offset == reference.source_offset
                    && source.source_length == reference.source_length
            })
            .collect::<Vec<_>>();
        if current.len() != 1 {
            return Err(unavailable());
        }
        let source = &current[0];
        let index = source.start_ms.map_or(0, |time| {
            book.transcript
                .iter()
                .position(|row| row.start_ms >= time)
                .unwrap_or_else(|| book.transcript.len().saturating_sub(1))
        });
        (index, source.text.clone(), source.label.clone())
    };
    Ok(EvidencePreview {
        path,
        readonly,
        book,
        index,
        reference: reference.clone(),
        source_text,
        source_label,
    })
}

struct EvidencePreview {
    path: PathBuf,
    readonly: bool,
    book: Notebook,
    index: usize,
    reference: EvidenceReference,
    source_text: String,
    source_label: String,
}

fn is_open_actions_intent(question: &str) -> bool {
    let normalized = question
        .chars()
        .flat_map(char::to_lowercase)
        .map(|character| {
            let character = match character {
                'à' | 'á' | 'â' | 'ä' => 'a',
                'ç' => 'c',
                'è' | 'é' | 'ê' | 'ë' => 'e',
                'ì' | 'í' | 'î' | 'ï' => 'i',
                'ò' | 'ó' | 'ô' | 'ö' => 'o',
                'ù' | 'ú' | 'û' | 'ü' => 'u',
                _ => character,
            };
            if character.is_alphanumeric() {
                character
            } else {
                ' '
            }
        })
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    let tokens = normalized.split_whitespace().collect::<Vec<_>>();
    let negated = tokens.iter().any(|token| {
        matches!(
            *token,
            "no" | "not" | "never" | "without" | "dont" | "do_not" | "non" | "sans" | "jamais"
        )
    }) || normalized.contains(" ne pas ")
        || tokens
            .windows(4)
            .any(|window| window[0] == "ne" && window.iter().skip(1).any(|token| *token == "pas"))
        || normalized.contains(" n ai pas ")
        || normalized.contains(" n a pas ")
        || normalized.contains(" ne veux pas ")
        || normalized.contains("don t ")
        || normalized.contains(" do not ");
    if negated {
        return false;
    }
    [
        "my open actions",
        "open actions assigned to me",
        "list my open actions",
        "show my open actions",
        "what are my open actions",
        "mes actions ouvertes",
        "quelles sont mes actions ouvertes",
        "actions ouvertes qui me restent",
        "mes actions en cours",
        "actions a faire pour moi",
    ]
    .iter()
    .any(|phrase| normalized.contains(phrase))
}

fn answer_open_actions(
    scope: &ChatScope,
    question: &str,
    configured_identity: &str,
    thread_id: Option<&str>,
    expected_last: Option<&str>,
    cancelled: &std::sync::atomic::AtomicBool,
    locale: Language,
) -> Result<(ChatLog, String), SummaryError> {
    let named = collection::for_question(scope, question);
    let search_scope = named.as_ref().map_or(scope, |(selected, _)| selected);
    let (library, listings) = search_scope
        .listings()
        .map_err(|error| SummaryError::Invalid(error.to_string()))?;
    let index = LibraryIndex::open_read_only(&library).ok();
    let mut books = Vec::new();
    let mut sources = Vec::new();
    let mut actions = Vec::new();
    let mut unavailable = Vec::new();
    let mut reviewed = BTreeSet::new();
    let mut unresolved_owner = false;
    for listing in &listings {
        if cancelled.load(std::sync::atomic::Ordering::Relaxed) {
            return Err(SummaryError::Cancelled);
        }
        let current = index
            .as_ref()
            .and_then(|index| index.current_actions(listing).ok().flatten());
        let (participants, entries) = match current {
            Some(current) => current,
            None => {
                let annotations = match Notebook::read_annotations(&listing.path) {
                    Ok(annotations) => annotations,
                    Err(_) => {
                        unavailable.push(listing.id.clone());
                        continue;
                    }
                };
                let book = match Notebook::open_transcript(&listing.path) {
                    Ok(book) if book.id == listing.id && search_scope.includes(&book) => book,
                    _ => {
                        unavailable.push(listing.id.clone());
                        continue;
                    }
                };
                (book.participants, annotations.entries)
            }
        };
        reviewed.insert(listing.id.clone());
        let open = entries
            .iter()
            .filter(|moment| {
                moment.kind == "Action" && !moment.completed() && moment.owner().is_some()
            })
            .collect::<Vec<_>>();
        if open.is_empty() {
            continue;
        }
        let Some(owner) = personal_action_owner(&participants, configured_identity) else {
            unresolved_owner = true;
            continue;
        };
        let mut unique_ids = BTreeSet::new();
        let duplicate_ids = open
            .iter()
            .filter(|moment| moment.id.trim().is_empty() || !unique_ids.insert(moment.id.as_str()))
            .map(|moment| moment.id.as_str())
            .collect::<BTreeSet<_>>();
        let owned = open
            .into_iter()
            .filter(|moment| {
                !duplicate_ids.contains(moment.id.as_str())
                    && moment
                        .owner()
                        .is_some_and(|name| action_owner_key(name) == owner)
            })
            .map(|moment| moment.id.clone())
            .collect::<BTreeSet<_>>();
        if owned.is_empty() {
            continue;
        }
        let book = match Notebook::open(&listing.path) {
            Ok(book) if book.id == listing.id && search_scope.includes(&book) => book,
            _ => {
                unavailable.push(listing.id.clone());
                continue;
            }
        };
        let annotations = match Notebook::read_annotations(&listing.path) {
            Ok(annotations) => annotations,
            Err(_) => {
                unavailable.push(listing.id.clone());
                continue;
            }
        };
        let current_sources = current_annotation_sources(&book, &annotations);
        for id in owned {
            if let Some(source) = current_sources
                .iter()
                .find(|source| source.source_kind == "moment" && source.source_id == id)
            {
                let moment = annotations.entries.iter().find(|moment| moment.id == id);
                if let Some(moment) = moment {
                    actions.push((book.id.clone(), listing.title.clone(), moment.clone()));
                    sources.push(source.clone());
                }
            }
        }
        books.push(book);
    }
    if unresolved_owner && books.is_empty() && actions.is_empty() {
        return Err(SummaryError::Invalid(locale.pick(
            "Set your meeting identity in Settings to list actions assigned to you.",
            "Définissez votre identité de réunion dans les réglages pour afficher vos actions.",
        ).into()));
    }
    let evidence = localscribe_assistant::evidence::build_sources_context(
        "open action",
        &books,
        &sources,
        48_000,
    );
    let mut lines = Vec::new();
    let mut answer_parts = Vec::new();
    let mut included = BTreeSet::new();
    for (session_id, title, action) in &actions {
        let Some((_, reference)) = evidence.reference_for_source(session_id, "moment", &action.id)
        else {
            continue;
        };
        let stamp = format!(
            "{:02}:{:02}:{:02}",
            reference.start_ms / 3_600_000,
            (reference.start_ms / 60_000) % 60,
            (reference.start_ms / 1_000) % 60,
        );
        lines.push(AnswerLine {
            text: format!("- {} — {}", title, action.text),
            chips: vec![CitationChip {
                stamp,
                verified: true,
                session_id: Some(session_id.clone()),
                seq: -1,
                evidence: Some(reference),
                ..Default::default()
            }],
            is_claim: true,
            ..Default::default()
        });
        included.insert(session_id.clone());
        answer_parts.push(format!("- {} — {}", title, action.text));
    }
    let mut omitted = listings
        .iter()
        .filter(|listing| !reviewed.contains(&listing.id))
        .map(|listing| listing.id.clone())
        .collect::<BTreeSet<_>>();
    omitted.extend(
        actions
            .iter()
            .filter(|(session_id, _, action)| {
                evidence
                    .reference_for_source(session_id, "moment", &action.id)
                    .is_none()
            })
            .map(|(session_id, _, _)| session_id.clone()),
    );
    if lines.is_empty() {
        let text = if unresolved_owner {
            locale.pick(
                "I could not identify your actions in every meeting. Set your meeting identity in Settings to resolve the owners.",
                "Je n’ai pas pu identifier vos actions dans toutes les réunions. Définissez votre identité de réunion dans les réglages pour résoudre les responsables.",
            )
        } else {
            locale.pick(
                "No open actions assigned to you were found in the available meetings.",
                "Aucune action ouverte ne vous est attribuée dans les réunions disponibles.",
            )
        };
        lines.push(AnswerLine {
            text: text.into(),
            is_claim: false,
            ..Default::default()
        });
        answer_parts.push(text.into());
    }
    omitted.extend(unavailable.iter().cloned());
    let incomplete = !omitted.is_empty() || unresolved_owner;
    let disclosure = incomplete.then(|| {
        locale.pick(
                format!("Checked {} open action(s) in {} meeting(s). Some meeting actions could not be checked.", actions.len(), reviewed.len()),
            format!("{} action(s) ouverte(s) vérifiée(s) dans {} réunion(s). Certaines actions n’ont pas pu être vérifiées.", actions.len(), reviewed.len()),
        )
    });
    let answer_markdown = answer_parts.join("\n");
    let asked_at_utc = OffsetDateTime::now_utc()
        .format(&Rfc3339)
        .map_err(|error| SummaryError::Invalid(error.to_string()))?;
    let turn = ChatTurn {
        id: Uuid::new_v4().simple().to_string(),
        asked_at_utc,
        question: question.to_owned(),
        answer_markdown,
        lines,
        model: "Sonafolio structured actions".into(),
        backend: "Local index".into(),
        searched_collection: named.map(|(_, name)| name),
        prompt_version: "structured-actions-1".into(),
        excerpt_mode: incomplete,
        disclosure,
        included_session_ids: included.into_iter().collect(),
        omitted_session_ids: omitted.into_iter().collect(),
        searched_session_ids: listings.iter().map(|listing| listing.id.clone()).collect(),
        ..Default::default()
    };
    ChatStore::append_turn(
        scope.folder().as_path(),
        thread_id,
        expected_last,
        turn,
        None,
        cancelled,
    )
    .map_err(|error| SummaryError::Invalid(error.to_string()))
}

struct PreparedQuestionContext {
    notebooks: Vec<Notebook>,
    unavailable: Vec<String>,
    sources: Vec<EvidenceSource>,
    ranked: Vec<RankedPassage>,
    query: String,
    searched_session_ids: Vec<String>,
    omitted_session_ids: Vec<String>,
}

fn prepare_question_context(
    scope: &ChatScope,
    follow_up: &FollowUpHints,
    recent_pair: bool,
    semantic_config: Option<&super::semantic_search::Configuration>,
    remote: bool,
    cancelled: &std::sync::atomic::AtomicBool,
    locale: Language,
) -> io::Result<PreparedQuestionContext> {
    if matches!(scope, ChatScope::Meeting { .. }) {
        let (books, mut unavailable, paths) = scope.notebooks(locale, false)?;
        let mut sources = Vec::new();
        let mut ranked = Vec::new();
        let mut query = follow_up.query.clone();
        let mut searched = BTreeSet::new();
        searched.extend(books.iter().map(|book| book.id.clone()));
        if !remote {
            for (book, path) in books.iter().zip(&paths) {
                if let Ok(annotations) = Notebook::read_annotations(path) {
                    sources.extend(current_annotation_sources(book, &annotations));
                } else {
                    unavailable.push(book.id.clone());
                }
            }
            for reference in &follow_up.references {
                let mut matching = books.iter().filter(|book| {
                    book.id == reference.session_id && book.active_version == reference.version_id
                });
                if let Some(book) = matching.next()
                    && matching.next().is_none()
                    && let Some(text) = resolve_followup_reference(book, reference, &sources, false)
                {
                    append_followup_query(&mut query, &text);
                }
            }
            if let (Some(book), Some(path), Ok((library, listings))) =
                (books.first(), paths.first(), scope.listings())
            {
                let scoped = listings
                    .into_iter()
                    .filter(|listing| listing.id == book.id && &listing.path == path)
                    .collect::<Vec<_>>();
                if let Ok(index) = LibraryIndex::open_read_only(&library) {
                    let fresh = scoped.first().is_some_and(|listing| {
                        index
                            .source_state(listing)
                            .ok()
                            .flatten()
                            .is_some_and(|(version, _)| version == book.active_version)
                    });
                    if fresh {
                        ranked = index
                            .ranked(&query, &scoped, false, 80)
                            .unwrap_or_default()
                            .into_iter()
                            .filter(|passage| passage.version_id == book.active_version)
                            .collect();
                    }
                    if fresh
                        && let Some(config) = semantic_config
                        && let Ok(semantic) = super::semantic_search::ask_ranks(
                            config, &library, &scoped, &query, cancelled,
                        )
                    {
                        let semantic = semantic
                            .into_iter()
                            .filter(|passage| passage.version_id == book.active_version)
                            .collect();
                        ranked = super::semantic_search::fuse_ask(ranked, semantic, 80);
                    }
                }
            }
        }
        let supplied = books
            .iter()
            .map(|book| book.id.as_str())
            .collect::<BTreeSet<_>>();
        let unavailable_set = unavailable
            .iter()
            .map(String::as_str)
            .collect::<BTreeSet<_>>();
        let omitted_session_ids = searched
            .iter()
            .filter(|id| !supplied.contains(id.as_str()) && !unavailable_set.contains(id.as_str()))
            .cloned()
            .collect();
        return Ok(PreparedQuestionContext {
            notebooks: books,
            unavailable,
            sources,
            ranked,
            query,
            searched_session_ids: searched.into_iter().collect(),
            omitted_session_ids,
        });
    }

    let (library, mut listings) = scope.listings()?;
    listings.sort_by(|left, right| right.started_at_utc.cmp(&left.started_at_utc));
    if recent_pair {
        listings.truncate(2);
    }
    let mut query = follow_up.query.clone();
    let mut unavailable = BTreeSet::new();
    let mut searched = BTreeSet::new();
    let mut pinned_followups = Vec::new();
    for reference in &follow_up.references {
        if cancelled.load(std::sync::atomic::Ordering::Relaxed) {
            return Err(io::Error::new(
                io::ErrorKind::Interrupted,
                "Question cancelled.",
            ));
        }
        let mut matching = listings
            .iter()
            .filter(|listing| listing.id == reference.session_id);
        let Some(listing) = matching.next() else {
            continue;
        };
        if matching.next().is_some()
            || pinned_followups
                .iter()
                .any(|item: &NotebookListing| item.id == listing.id)
        {
            continue;
        }
        let book = if remote {
            Notebook::open_transcript(&listing.path)
        } else {
            Notebook::open(&listing.path)
        };
        let Ok(book) = book else {
            continue;
        };
        let sources = if remote {
            Vec::new()
        } else {
            let Ok(annotations) = Notebook::read_annotations(&listing.path) else {
                continue;
            };
            current_annotation_sources(&book, &annotations)
        };
        if let Some(text) = resolve_followup_reference(&book, reference, &sources, remote) {
            append_followup_query(&mut query, &text);
            searched.insert(listing.id.clone());
            pinned_followups.push(listing.clone());
        }
    }
    let mut current_versions = std::collections::BTreeMap::new();
    let mut ranked = Vec::new();
    let index = LibraryIndex::open_read_only(&library).ok();
    let mut index_query_succeeded = false;
    if let Some(index) = &index {
        for listing in &listings {
            if cancelled.load(std::sync::atomic::Ordering::Relaxed) {
                return Err(io::Error::new(
                    io::ErrorKind::Interrupted,
                    "Question cancelled.",
                ));
            }
            if let Ok(Some((version, _))) = index.source_state(listing) {
                current_versions.insert(listing.id.clone(), version);
            }
        }
        if let Ok(passages) = index.ranked(&query, &listings, remote, 80) {
            index_query_succeeded = true;
            for listing in &listings {
                if current_versions.contains_key(&listing.id) {
                    searched.insert(listing.id.clone());
                }
            }
            ranked = passages
                .into_iter()
                .filter(|passage| {
                    current_versions.get(&passage.session_id) == Some(&passage.version_id)
                })
                .collect();
        }
    }
    if !remote
        && let Some(config) = semantic_config
        && let Ok(semantic) =
            super::semantic_search::ask_ranks(config, &library, &listings, &query, cancelled)
    {
        ranked = super::semantic_search::fuse_ask(
            ranked,
            semantic
                .into_iter()
                .filter(|passage| {
                    current_versions.get(&passage.session_id) == Some(&passage.version_id)
                })
                .collect(),
            80,
        );
    }

    // A cold or stale source cannot be represented in the index ranking. Scan one current
    // notebook at a time, keeping only its best lexical score; failed reads are not reported
    // as searched. This lets old meetings compete without retaining a corpus in memory.
    let cold_listings = listings
        .iter()
        .filter(|listing| !index_query_succeeded || !searched.contains(&listing.id))
        .cloned()
        .collect::<Vec<_>>();
    let mut cold_matches = Vec::new();
    for listing in cold_listings {
        if cancelled.load(std::sync::atomic::Ordering::Relaxed) {
            return Err(io::Error::new(
                io::ErrorKind::Interrupted,
                "Question cancelled.",
            ));
        }
        match score_cold_notebook(&listing, &query, remote, scope, cancelled) {
            Ok(score) => {
                searched.insert(listing.id.clone());
                if score > 0.0 {
                    cold_matches.push((score, listing));
                }
            }
            Err(error) if error.kind() == io::ErrorKind::Interrupted => return Err(error),
            Err(_) => {
                unavailable.insert(listing.id);
            }
        }
    }
    cold_matches.sort_by(|(left_score, left), (right_score, right)| {
        right_score
            .total_cmp(left_score)
            .then_with(|| right.started_at_utc.cmp(&left.started_at_utc))
            .then_with(|| left.id.cmp(&right.id))
    });

    // Reserve four slots for cold-source matches so even a library full of indexed hits cannot
    // crowd out an exact match in a stale or newly added notebook.
    let mut selected = pinned_followups;
    let mut selected_ids = selected
        .iter()
        .map(|listing| listing.id.clone())
        .collect::<BTreeSet<_>>();
    let indexed_slots = 8usize.saturating_sub(selected.len());
    let title_query = (!remote && !recent_pair && matches!(scope, ChatScope::Library { .. }))
        .then_some(follow_up.query.as_str());
    for listing in
        localscribe_assistant::retrieval::ranked_notebooks(&listings, &ranked, title_query)
            .into_iter()
            .filter(|listing| selected_ids.insert(listing.id.clone()))
            .take(indexed_slots)
    {
        selected.push(listing);
    }
    let cold_limit = 12usize
        .saturating_sub(selected.len())
        .min(if selected.is_empty() { 12 } else { 4 });
    let cold_target = selected.len() + cold_limit;
    for (_, listing) in cold_matches {
        if selected.len() >= cold_target {
            break;
        }
        if selected_ids.insert(listing.id.clone()) {
            selected.push(listing);
        }
    }
    let fallback_limit = 12usize.saturating_sub(selected.len());
    let selected_target = selected.len() + fallback_limit;
    for listing in &listings {
        if selected.len() >= selected_target {
            break;
        }
        if selected_ids.insert(listing.id.clone()) {
            selected.push(listing.clone());
        }
    }

    let mut books = Vec::new();
    let mut paths = Vec::new();
    for listing in &selected {
        if cancelled.load(std::sync::atomic::Ordering::Relaxed) {
            return Err(io::Error::new(
                io::ErrorKind::Interrupted,
                "Question cancelled.",
            ));
        }
        let opened = if remote {
            Notebook::open_transcript(&listing.path)
        } else {
            Notebook::open(&listing.path)
        };
        match opened {
            Ok(book) if book.id == listing.id && scope.includes(&book) => {
                paths.push(listing.path.clone());
                books.push(book);
            }
            _ => {
                unavailable.insert(listing.id.clone());
            }
        }
    }

    let mut sources = Vec::new();
    if !remote {
        for (book, path) in books.iter().zip(paths) {
            match Notebook::read_annotations(&path) {
                Ok(annotations) => sources.extend(current_annotation_sources(book, &annotations)),
                Err(_) => {
                    unavailable.insert(book.id.clone());
                }
            }
        }
    }
    let books_by_id = books
        .iter()
        .map(|book| book.id.as_str())
        .collect::<std::collections::BTreeSet<_>>();
    ranked.retain(|passage| books_by_id.contains(passage.session_id.as_str()));
    let unavailable = unavailable.into_iter().collect::<Vec<_>>();
    let supplied = books
        .iter()
        .map(|book| book.id.as_str())
        .collect::<BTreeSet<_>>();
    let omitted_session_ids = searched
        .iter()
        .filter(|id| !supplied.contains(id.as_str()) && !unavailable.contains(id))
        .cloned()
        .collect();
    Ok(PreparedQuestionContext {
        notebooks: books,
        unavailable,
        sources,
        ranked,
        query,
        searched_session_ids: searched.into_iter().collect(),
        omitted_session_ids,
    })
}

fn resolve_followup_reference(
    book: &Notebook,
    reference: &EvidenceReference,
    sources: &[EvidenceSource],
    remote: bool,
) -> Option<String> {
    if book.id != reference.session_id || book.active_version != reference.version_id {
        return None;
    }
    if reference.source_kind.is_empty() {
        let index = resolve_evidence(book, reference)?;
        return Some(book.transcript[index].text.clone());
    }
    if remote {
        return None;
    }
    let mut matching = sources.iter().filter(|source| {
        source.session_id == reference.session_id
            && source.version_id == reference.version_id
            && source.source_kind == reference.source_kind
            && source.source_id == reference.source_id
            && source.fingerprint == reference.text_fingerprint
            && source.snapshot_fingerprint == reference.source_fingerprint
            && source.source_offset == reference.source_offset
            && source.source_length == reference.source_length
    });
    let source = matching.next()?;
    (matching.next().is_none()).then(|| source.text.clone())
}

fn append_followup_query(query: &mut String, text: &str) {
    if query.len() < 2400 {
        query.push(' ');
        query.push_str(truncate_query(text, (2400 - query.len()).min(400)));
    }
}

fn truncate_query(text: &str, bytes: usize) -> &str {
    if text.len() <= bytes {
        return text;
    }
    let mut end = bytes;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    text[..end].trim_end()
}

fn score_cold_notebook(
    listing: &NotebookListing,
    question: &str,
    transcript_only: bool,
    scope: &ChatScope,
    cancelled: &std::sync::atomic::AtomicBool,
) -> io::Result<f64> {
    let book = if transcript_only {
        Notebook::open_transcript(&listing.path)?
    } else {
        Notebook::open(&listing.path)?
    };
    if book.id != listing.id
        || matches!(scope, ChatScope::Matter { id, .. } if !book.matter_ids.iter().any(|matter_id| matter_id == id))
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "Notebook scope changed.",
        ));
    }
    let mut best = 0.0f64;
    for row in &book.transcript {
        if cancelled.load(std::sync::atomic::Ordering::Relaxed) {
            return Err(io::Error::new(
                io::ErrorKind::Interrupted,
                "Question cancelled.",
            ));
        }
        best = best.max(localscribe_assistant::evidence::lexical_relevance(
            question, &row.text,
        ));
    }
    if !transcript_only {
        let annotations = Notebook::read_annotations(&listing.path)?;
        for source in current_annotation_sources(&book, &annotations) {
            if cancelled.load(std::sync::atomic::Ordering::Relaxed) {
                return Err(io::Error::new(
                    io::ErrorKind::Interrupted,
                    "Question cancelled.",
                ));
            }
            best = best.max(localscribe_assistant::evidence::lexical_relevance(
                question,
                &source.text,
            ));
        }
    }
    Ok(best)
}

#[derive(Default)]
struct AskText {
    phase: String,
    preview: String,
}

struct AskJob {
    question: String,
    handle: JobHandle,
    text: Arc<Mutex<AskText>>,
}

pub(super) struct ChatPanel {
    scope: ChatScope,
    title: String,
    log: ChatLog,
    selected: Option<String>,
    question: Entity<TextEntry>,
    renaming: Option<Entity<TextEntry>>,
    archived_visible: bool,
    focus_input: bool,
    recent_pair: bool,
    evidence: Option<EvidencePreview>,
    showing_transcript: bool,
    previous_tools: Option<super::library_tools::LibraryTools>,
    conversation_scroll: ScrollHandle,
    job: Option<AskJob>,
}

impl ChatPanel {
    pub fn visible(&self) -> bool {
        !self.showing_transcript
    }

    pub fn working(&self) -> bool {
        self.job.is_some()
    }

    fn selected_thread(&self) -> Option<&ChatThread> {
        let id = self.selected.as_deref()?;
        self.log.chats.iter().find(|thread| thread.id == id)
    }

    fn can_ask(&self) -> bool {
        self.scope.writable()
            && self.selected_thread().is_none_or(|thread| !thread.archived)
            && !self.working()
    }

    pub fn render(
        &self,
        assistant_enabled: bool,
        setup: &super::runtime_setup::LocalSetup,
        remote: &super::remote_inference::Route,
        cx: &mut Context<Reader>,
    ) -> impl IntoElement {
        let heading = div().flex().flex_wrap().gap_3().items_center().child(
            div()
                .id("questions-heading")
                .role(Role::Heading)
                .aria_level(2)
                .text_2xl()
                .child({
                    let title = &self.title;
                    language(cx).pick(
                        format!("Ask about {title}"),
                        format!("Questions sur {title}"),
                    )
                }),
        );
        let mut panel =
            div()
                .flex()
                .flex_col()
                .min_h_0()
                .flex_1()
                .gap_3()
                .child(if self.working() {
                    heading.child(button(
                        "chat-stop",
                        language(cx)
                            .pick("Cancel answer", "Annuler la réponse")
                            .into(),
                        Reader::stop_answer,
                        cx,
                    ))
                } else {
                    heading.child(button(
                        "chat-close",
                        language(cx).pick("Back", "Retour").into(),
                        Reader::close_chat,
                        cx,
                    ))
                });

        if let Some(evidence) = &self.evidence {
            let location = if evidence.reference.source_kind.is_empty() {
                evidence.book.transcript.get(evidence.index).map(|row| {
                    if row.timing_unavailable {
                        format!("#{}", row.seq.saturating_add(1))
                    } else {
                        timestamp(row.start_ms)
                    }
                })
            } else {
                (evidence.reference.source_kind != "note")
                    .then(|| timestamp(evidence.reference.start_ms))
            };
            return panel.child(
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .rounded_md()
                    .p_3()
                    .bg(colors(cx).surface)
                    .child(div().text_lg().child(evidence.book.title.clone()))
                    .child(div().text_sm().child(format!(
                        "{}{} · {}",
                        evidence.source_label,
                        location.map_or_else(String::new, |time| format!(" · {time}")),
                        super::notebook_actions::version_label(
                            &evidence.book.active_version,
                            language(cx)
                        )
                    )))
                    .child(evidence.source_text.clone())
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .gap_2()
                            .child(button(
                                "chat-open-cited-line",
                                language(cx)
                                    .pick("Open cited source", "Ouvrir la source citée")
                                    .into(),
                                Reader::open_cited_transcript,
                                cx,
                            ))
                            .child(button(
                                "chat-close-cited-line",
                                language(cx)
                                    .pick("Back to conversation", "Retour à la conversation")
                                    .into(),
                                Reader::dismiss_evidence,
                                cx,
                            )),
                    ),
            );
        }

        if !self.working() {
            panel = panel.child(self.thread_controls(cx));
        }
        let mut history = div()
            .id("chat-history")
            .flex()
            .flex_col()
            .gap_3()
            .min_h_0()
            .flex_1()
            .overflow_y_scroll()
            .track_scroll(&self.conversation_scroll);
        if let Some(thread) = self.selected_thread() {
            for turn in &thread.turns {
                history = history.child(render_turn(turn, cx));
            }
        }
        if let Some(job) = &self.job {
            let state = job.text.lock().unwrap_or_else(|error| error.into_inner());
            let phase = if job.handle.is_cancelled() {
                language(cx).pick("Cancelling answer…", "Annulation de la réponse…")
            } else {
                &state.phase
            };
            history = history.child(
                div()
                    .rounded_md()
                    .p_3()
                    .bg(colors(cx).surface)
                    .child(
                        div()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(job.question.clone()),
                    )
                    .child(
                        div()
                            .id("chat-progress")
                            .role(Role::Status)
                            .aria_label(phase.to_owned())
                            .text_sm()
                            .child(phase.to_owned()),
                    )
                    .when(!state.preview.is_empty(), |turn| {
                        turn.child(div().text_sm().text_color(colors(cx).muted).child(
                            language(cx).pick(
                                "Draft · sources will be checked when complete",
                                "Brouillon · les sources seront vérifiées à la fin",
                            ),
                        ))
                        .child(state.preview.clone())
                    }),
            );
        }
        panel = panel.child(history);
        if self.can_ask() && self.renaming.is_none() {
            if !assistant_enabled {
                return panel.child(super::assistant::disabled_notice(cx));
            }
            if (!remote.enabled && !setup.ready(AssistantTask::Question)) || setup.installing() {
                return panel.child(setup.render_assistant(
                    AssistantTask::Question,
                    false,
                    false,
                    cx,
                ));
            }
            if remote.enabled {
                panel = panel.child(super::remote_inference::assistant_notice(
                    remote,
                    ("your question, conversation history and relevant transcript excerpts", "votre question, l’historique de la conversation et des extraits de transcription pertinents"),
                    cx,
                ));
            }
            let l = language(cx);
            let mut recipes = div().flex().flex_wrap().gap_2();
            for (i,(label,prompt)) in [
                (l.pick("Decisions","Décisions"),l.pick("What decisions were made? Cite each decision and its reasoning.", "Quelles décisions ont été prises ? Citez chaque décision et sa justification.")),
                (l.pick("Action items","Actions à suivre"),l.pick("List the next actions, owners and deadlines that were explicitly mentioned. Cite each source.", "Liste les actions, responsables et échéances explicitement mentionnés. Cite chaque source.")),
                (l.pick("Open questions","Questions ouvertes"),l.pick("Which questions remained unanswered? Cite where each one was raised.", "Quelles questions restent ouvertes ? Cite le passage où chacune a été posée.")),
            ].into_iter().enumerate() {
                recipes = recipes.child(button(("chat-recipe",i),label.into(),move |r,cx|r.choose_chat_recipe(prompt,false,cx),cx));
            }
            if matches!(self.scope, ChatScope::Matter { .. }) {
                recipes=recipes.child(button("chat-recipe-delta",l.pick("What changed since last time?","Qu’est-ce qui a changé ?").into(),
                    move |r,cx|r.choose_chat_recipe(l.pick("Compare the two most recent meetings. Which decisions, owners or dates changed, what stayed open, and which meeting supports each claim? Cite both meetings.", "Compare les deux dernières réunions. Quelles décisions, attributions ou dates ont changé, et quelles questions restent ouvertes ? Cite les deux réunions."),true,cx),cx));
                if self.recent_pair {
                    recipes = recipes.child(button(
                        "chat-all-meetings",
                        l.pick(
                            "Search all meetings again",
                            "Rechercher dans toutes les réunions",
                        )
                        .into(),
                        |r, cx| {
                            if let Some(panel) = r.chat.as_mut() {
                                panel.recent_pair = false;
                                panel.selected = None;
                            }
                            cx.notify();
                        },
                        cx,
                    ));
                    panel = panel.child(l.pick(
                        "Sources for this question · last two meetings",
                        "Sources pour cette question · deux dernières réunions",
                    ));
                }
            }
            panel = panel.child(recipes);
            panel = panel.child(
                div()
                    .flex()
                    .gap_2()
                    .items_center()
                    .child(self.question.clone())
                    .child(button(
                        "ask-transcript",
                        language(cx).pick("Ask", "Envoyer").into(),
                        Reader::submit_chat,
                        cx,
                    )),
            );
        } else if self.selected_thread().is_some_and(|thread| thread.archived) {
            panel = panel.child(div().text_sm().child(language(cx).pick(
                "Restore this conversation to continue it.",
                "Restaurez cette conversation pour la poursuivre.",
            )));
        } else if !self.scope.writable() {
            panel = panel.child(div().text_sm().child(language(cx).pick(
                "Open a local working copy to ask a question.",
                "Ouvrez une copie de travail locale pour poser une question.",
            )));
        }
        panel
    }

    fn thread_controls(&self, cx: &mut Context<Reader>) -> impl IntoElement {
        let mut row = div().flex().flex_col().gap_2();
        if let Some(input) = &self.renaming {
            return row.child(
                div()
                    .flex()
                    .gap_2()
                    .items_center()
                    .child(input.clone())
                    .child(button(
                        "chat-save-name",
                        language(cx).pick("Save name", "Enregistrer le nom").into(),
                        Reader::submit_chat,
                        cx,
                    ))
                    .child(button(
                        "chat-cancel-name",
                        language(cx).pick("Cancel", "Annuler").into(),
                        Reader::cancel_chat_rename,
                        cx,
                    )),
            );
        }
        let mut choices = div().flex().flex_wrap().gap_2().items_center();
        let has_archived = self.log.chats.iter().any(|thread| thread.archived);
        for (index, thread) in self.log.chats.iter().enumerate() {
            if thread.archived && !self.archived_visible {
                continue;
            }
            let title = if thread.archived {
                {
                    let name = &thread.name;
                    language(cx).pick(format!("{name} · Archived"), format!("{name} · Archivée"))
                }
            } else {
                thread.name.clone()
            };
            if self.selected.as_deref() == Some(&thread.id) {
                choices = choices.child(
                    div()
                        .px_3()
                        .py_2()
                        .rounded_md()
                        .bg(colors(cx).selected)
                        .child(title),
                );
            } else {
                let selected = thread.id.clone();
                choices = choices.child(button(
                    ("chat-thread", index),
                    title,
                    move |reader, cx| reader.select_chat_thread(&selected, cx),
                    cx,
                ));
            }
        }
        if self.scope.writable() {
            choices = choices.child(button(
                "chat-new",
                language(cx)
                    .pick("New conversation", "Nouvelle conversation")
                    .into(),
                Reader::new_chat_thread,
                cx,
            ));
            if let Some(thread) = self.selected_thread() {
                choices = choices
                    .child(button(
                        "chat-rename",
                        language(cx).pick("Rename", "Renommer").into(),
                        Reader::rename_chat_thread,
                        cx,
                    ))
                    .child(button(
                        "chat-archive",
                        if thread.archived {
                            language(cx).pick("Restore", "Restaurer")
                        } else {
                            language(cx).pick("Archive", "Archiver")
                        }
                        .into(),
                        Reader::archive_chat_thread,
                        cx,
                    ));
            }
        }
        if has_archived {
            choices = choices.child(button(
                "chat-show-archived",
                if self.archived_visible {
                    language(cx).pick("Hide archived", "Masquer les archives")
                } else {
                    language(cx).pick("Show archived", "Afficher les archives")
                }
                .into(),
                Reader::toggle_archived_chats,
                cx,
            ));
        }
        row = row.child(choices);
        row
    }
}

fn render_turn(turn: &ChatTurn, cx: &mut Context<Reader>) -> impl IntoElement {
    let mut entry = div()
        .flex()
        .flex_col()
        .gap_2()
        .p_3()
        .rounded_md()
        .bg(colors(cx).surface)
        .child(
            div()
                .font_weight(FontWeight::SEMIBOLD)
                .child(turn.question.clone()),
        );
    let locale = language(cx);
    if let Some(name) = &turn.searched_collection {
        let detail = locale.pick(
            format!("Searched the “{name}” collection."),
            format!("Recherche dans la collection « {name} »."),
        );
        entry = entry.child(div().text_sm().text_color(colors(cx).muted).child(detail));
    }
    if let Some(coverage) = &turn.transcript_coverage {
        let reviewed = coverage.reviewed_lines;
        let available = coverage.available_lines;
        let missing = coverage.unavailable_recordings;
        let mut detail = locale.pick(
            format!("Used {reviewed} of {available} source passages in the opened notebooks."),
            format!(
                "{reviewed} passages sources utilisés sur {available} dans les carnets ouverts."
            ),
        );
        if !turn.searched_session_ids.is_empty() {
            let searched = turn.searched_session_ids.len();
            let supplied = turn.included_session_ids.len();
            detail.push_str(&locale.pick(
                format!(" Searched {searched} meeting(s). {supplied} contributed evidence."),
                format!(
                    " Recherche dans {searched} réunion(s). {supplied} ont fourni des passages."
                ),
            ));
        }
        let omitted = turn.omitted_session_ids.len();
        if omitted > 0 {
            detail.push_str(&locale.pick(
                format!(" {omitted} meeting(s) supplied no passages."),
                format!(" Aucun passage fourni pour {omitted} réunion(s)."),
            ));
        }
        if missing > 0 {
            detail.push_str(&locale.pick(
                format!(" Some sources were unavailable in {missing} meeting(s)."),
                format!(" Certaines sources étaient indisponibles dans {missing} réunion(s)."),
            ));
        }
        entry = entry.child(div().text_sm().child(detail));
    } else if let Some(disclosure) = &turn.disclosure {
        entry = entry.child(div().text_sm().child(disclosure.clone()));
    }
    for (index, line) in turn.lines.iter().enumerate() {
        entry = entry.child(render_line(line, format!("{}-{index}", turn.id), cx));
    }
    if turn.lines.is_empty() {
        entry = entry.child(turn.answer_markdown.clone());
    }
    let markdown = turn.answer_markdown.clone();
    entry.child(div().flex().gap_2().child(button(
        gpui::SharedString::from(format!("chat-copy-{}", turn.id)),
        language(cx).pick("Copy answer", "Copier la réponse").into(),
        move |reader, cx| {
            cx.write_to_clipboard(ClipboardItem::new_string(markdown.clone()));
            reader.status = language(cx)
                .pick("Answer copied.", "Réponse copiée.")
                .into();
            cx.notify();
        },
        cx,
    )))
}

fn render_line(line: &AnswerLine, key: String, cx: &mut Context<Reader>) -> impl IntoElement {
    let mut view = div().flex().flex_col().gap_1();
    if !line.text.trim().is_empty() {
        let text = line.text.trim();
        let stripped = text.strip_prefix("- ").or_else(|| text.strip_prefix("* "));
        let heading = text.trim_start_matches('#').trim();
        if heading.len() != text.len() && text.starts_with('#') {
            view = view.child(
                div()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(heading.to_owned()),
            );
        } else {
            view = view.child(stripped.map_or_else(|| text.to_owned(), |body| format!("• {body}")));
        }
    }
    let mut citations = div().flex().flex_wrap().items_center().gap_2();
    for (index, chip) in line.chips.iter().enumerate() {
        if let Some(reference) = chip
            .evidence
            .clone()
            .filter(|reference| chip.verified && !reference.version_id.is_empty())
        {
            let location = if reference.timing_unavailable {
                chip.stamp.clone()
            } else {
                timestamp(reference.start_ms)
            };
            let time = format!("Source · {location}");
            citations = citations.child(button(
                gpui::SharedString::from(format!("chat-evidence-{key}-{index}")),
                time,
                move |reader, cx| reader.show_chat_evidence(reference.clone(), cx),
                cx,
            ));
        } else {
            citations = citations.child(div().text_sm().text_color(colors(cx).warning).child({
                let stamp = &chip.stamp;
                language(cx).pick(
                    format!("Unresolved · {stamp}"),
                    format!("Non vérifiée · {stamp}"),
                )
            }));
        }
    }
    if line.unverifiable {
        citations = citations.child(
            div()
                .text_sm()
                .text_color(colors(cx).warning)
                .child(match line.reason.as_deref() {
                    Some("no evidence citation") => language(cx)
                        .pick("No source citation", "Aucune source citée")
                        .to_owned(),
                    Some("citation_wrong_project") => language(cx)
                        .pick(
                            "Source outside the requested collection",
                            "Source extérieure à la collection demandée",
                        )
                        .to_owned(),
                    Some("requested_source_missing") => language(cx)
                        .pick(
                            "The requested source was not cited",
                            "La source demandée n’est pas citée",
                        )
                        .to_owned(),
                    Some(reason)
                        if reason.starts_with("unsupported_identifier:")
                            || reason.starts_with("unsupported_date:") =>
                    {
                        let value = reason.split_once(':').map_or("", |(_, value)| value);
                        language(cx).pick(
                            format!("The quote does not support {value}"),
                            format!("La citation ne confirme pas {value}"),
                        )
                    }
                    _ => language(cx)
                        .pick("No matching quote", "Aucune citation correspondante")
                        .to_owned(),
                }),
        );
    }
    view.child(citations)
}

impl Reader {
    pub(super) fn chat_visible(&self) -> bool {
        self.chat.as_ref().is_some_and(ChatPanel::visible)
    }

    pub(super) fn chat_working(&self) -> bool {
        self.chat.as_ref().is_some_and(ChatPanel::working)
    }

    pub(super) fn has_chat_return(&self) -> bool {
        self.chat
            .as_ref()
            .is_some_and(|panel| panel.showing_transcript)
    }

    pub(super) fn focus_chat(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(panel) = &mut self.chat
            && panel.visible()
            && panel.focus_input
        {
            panel.focus_input = false;
            let input = panel.renaming.as_ref().unwrap_or(&panel.question);
            if panel.renaming.is_some()
                || (self.assistant.enabled
                    && panel.can_ask()
                    && !self.local_setup.installing()
                    && (self.remote_inference.assistant.enabled
                        || self.local_setup.ready(AssistantTask::Question)))
            {
                window.focus(&input.focus_handle(cx), cx);
            }
        }
    }

    pub(super) fn show_meeting_chat(&mut self, cx: &mut Context<Self>) {
        let Some(book) = &self.notebook else { return };
        let path = self
            .local_path
            .clone()
            .map(|path| (path, false))
            .or_else(|| {
                self.snapshot
                    .as_ref()
                    .map(|directory| (directory.path().join("notebook"), true))
            });
        let Some((path, readonly)) = path else { return };
        let scope = ChatScope::Meeting {
            path,
            version: book.active_version.clone(),
            readonly,
        };
        self.open_chat(scope, book.title.clone(), cx);
    }

    pub(super) fn show_matter_chat(
        &mut self,
        library: PathBuf,
        id: String,
        title: String,
        cx: &mut Context<Self>,
    ) {
        self.open_chat(ChatScope::Matter { library, id }, title, cx);
    }

    /// Open an assistant conversation scoped to every meeting in the current local library.
    pub(super) fn ask_library(&mut self, cx: &mut Context<Self>) {
        let Some(library) = self
            .local_library
            .as_ref()
            .map(|library| library.root().to_owned())
        else {
            return;
        };
        self.open_chat(
            ChatScope::Library { library },
            language(cx)
                .pick("your library", "votre bibliothèque")
                .into(),
            cx,
        );
    }

    fn open_chat(&mut self, scope: ChatScope, title: String, cx: &mut Context<Self>) {
        if self.loading || self.editing_notebook() || self.chat_working() {
            return;
        }
        let folder = scope.folder();
        self.refresh_local_setup(cx);
        self.playback = None;
        self.loading = true;
        self.status.clear();
        cx.notify();
        cx.spawn(async move |reader, cx| {
            let result = cx
                .background_spawn(async move { ChatStore::load(&folder) })
                .await;
            _ = reader.update(cx, |reader, cx| {
                reader.loading = false;
                match result {
                    Ok(log) => {
                        let selected = log
                            .chats
                            .iter()
                            .find(|thread| !thread.archived)
                            .map(|thread| thread.id.clone());
                        let scroll = ScrollHandle::new();
                        scroll.scroll_to_bottom();
                        reader.chat = Some(ChatPanel {
                            scope,
                            title,
                            log,
                            selected,
                            question: new_question(cx),
                            renaming: None,
                            archived_visible: false,
                            focus_input: true,
                            recent_pair: false,
                            evidence: None,
                            showing_transcript: false,
                            previous_tools: None,
                            conversation_scroll: scroll,
                            job: None,
                        });
                    }
                    Err(error) => {
                        reader.status = language(cx).pick(
                            format!("Could not open the conversations. {error}"),
                            format!("Impossible d’ouvrir les conversations. {error}"),
                        )
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn close_chat(&mut self, cx: &mut Context<Self>) {
        if self.chat_working() || self.loading || self.local_setup.installing() {
            return;
        }
        if let Some(panel) = self.chat.take()
            && panel.previous_tools.is_some()
        {
            self.tools = panel.previous_tools;
        }
        self.status.clear();
        cx.notify();
    }

    pub(super) fn return_to_chat(&mut self, cx: &mut Context<Self>) {
        if let Some(panel) = &mut self.chat {
            panel.showing_transcript = false;
            self.playback = None;
            self.status.clear();
            cx.notify();
        }
    }

    fn select_chat_thread(&mut self, id: &str, cx: &mut Context<Self>) {
        if let Some(panel) = &mut self.chat
            && !panel.working()
            && !self.loading
        {
            panel.selected = Some(id.to_owned());
            panel.renaming = None;
            panel.conversation_scroll.scroll_to_bottom();
            cx.notify();
        }
    }

    fn toggle_archived_chats(&mut self, cx: &mut Context<Self>) {
        if let Some(panel) = &mut self.chat
            && !self.loading
        {
            panel.archived_visible = !panel.archived_visible;
            if !panel.archived_visible
                && panel
                    .selected_thread()
                    .is_some_and(|thread| thread.archived)
            {
                panel.selected = panel
                    .log
                    .chats
                    .iter()
                    .find(|thread| !thread.archived)
                    .map(|thread| thread.id.clone());
            }
            cx.notify();
        }
    }

    fn rename_chat_thread(&mut self, cx: &mut Context<Self>) {
        let Some(panel) = &mut self.chat else { return };
        let Some(thread) = panel.selected_thread() else {
            return;
        };
        let name = thread.name.clone();
        panel.renaming = Some(cx.new(|cx| {
            TextEntry::with_value(
                cx.focus_handle(),
                language(cx).pick("Conversation name", "Nom de la conversation"),
                name,
            )
        }));
        panel.focus_input = true;
        cx.notify();
    }

    fn cancel_chat_rename(&mut self, cx: &mut Context<Self>) {
        if let Some(panel) = &mut self.chat
            && !self.loading
        {
            panel.renaming = None;
            cx.notify();
        }
    }

    fn new_chat_thread(&mut self, cx: &mut Context<Self>) {
        let Some(panel) = &self.chat else { return };
        let mut ordinal = panel.log.chats.len() + 1;
        while panel
            .log
            .chats
            .iter()
            .any(|thread| thread.name == format!("Chat {ordinal}"))
        {
            ordinal += 1;
        }
        self.change_chat(
            move |folder| {
                let (log, id) = ChatStore::create_thread(folder, &format!("Chat {ordinal}"))?;
                Ok((log, Some(id)))
            },
            cx,
        );
    }

    fn archive_chat_thread(&mut self, cx: &mut Context<Self>) {
        let Some(thread) = self.chat.as_ref().and_then(ChatPanel::selected_thread) else {
            return;
        };
        let id = thread.id.clone();
        let archived = !thread.archived;
        self.change_chat(
            move |folder| {
                let log = ChatStore::set_archived(folder, &id, archived)?;
                Ok((log, Some(id)))
            },
            cx,
        );
    }

    fn change_chat(
        &mut self,
        mutation: impl FnOnce(&Path) -> io::Result<(ChatLog, Option<String>)> + Send + 'static,
        cx: &mut Context<Self>,
    ) {
        let Some(panel) = &self.chat else { return };
        if self.loading || panel.working() || !panel.scope.writable() {
            return;
        }
        let folder = panel.scope.folder();
        self.loading = true;
        self.status.clear();
        cx.notify();
        cx.spawn(async move |reader, cx| {
            let result = cx.background_spawn(async move { mutation(&folder) }).await;
            _ = reader.update(cx, |reader, cx| {
                reader.loading = false;
                match result {
                    Ok((log, id)) => {
                        if let Some(panel) = &mut reader.chat {
                            panel.log = log;
                            panel.selected = id;
                            panel.archived_visible |= panel
                                .selected_thread()
                                .is_some_and(|thread| thread.archived);
                            panel.renaming = None;
                            panel.focus_input = true;
                            panel.conversation_scroll.scroll_to_bottom();
                        }
                    }
                    Err(error) => {
                        reader.status = language(cx).pick(
                            format!("Could not save the conversation. {error}"),
                            format!("Impossible d’enregistrer la conversation. {error}"),
                        )
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn choose_chat_recipe(&mut self, prompt: &str, recent_pair: bool, cx: &mut Context<Self>) {
        if let Some(panel) = &mut self.chat {
            if panel.recent_pair != recent_pair {
                panel.selected = None;
            }
            panel.recent_pair = recent_pair;
            panel
                .question
                .update(cx, |input, cx| input.set_value(prompt, cx));
            panel.focus_input = true;
            cx.notify();
        }
    }

    pub(super) fn submit_chat(&mut self, cx: &mut Context<Self>) {
        let Some(panel) = &self.chat else { return };
        if let Some(input) = &panel.renaming {
            let Some(id) = panel.selected.clone() else {
                return;
            };
            let name = input.read(cx).value().trim().to_owned();
            self.change_chat(
                move |folder| {
                    let log = ChatStore::rename_thread(folder, &id, &name)?;
                    Ok((log, Some(id)))
                },
                cx,
            );
        } else {
            self.ask_transcript(cx);
        }
    }

    fn ask_transcript(&mut self, cx: &mut Context<Self>) {
        let target = self.assistant_target(AssistantTask::Question, language(cx));
        let Some(panel) = &mut self.chat else { return };
        if !panel.can_ask() || self.loading || self.local_setup.installing() {
            return;
        }
        let question = panel.question.read(cx).value().trim().to_owned();
        if question.is_empty() {
            return;
        }
        let recent_pair = panel.recent_pair;
        let scope = panel.scope.clone();
        let semantic_config = self.local_setup.semantic_configuration();
        let configured_identity = self.local_identity.name.clone();
        let thread_id = panel.selected.clone();
        let expected_last = panel
            .selected_thread()
            .and_then(|thread| thread.turns.last())
            .map(|turn| turn.id.clone());
        let locale = language(cx);
        let (handle, ticket) = self.assistant_queue.request();
        let flag = handle.flag();
        let starting = locale.pick("Opening the transcript…", "Ouverture de la transcription…");
        let progress = Arc::new(Mutex::new(AskText {
            phase: starting.into(),
            ..Default::default()
        }));
        panel.job = Some(AskJob {
            question: question.clone(),
            handle,
            text: Arc::clone(&progress),
        });
        panel.conversation_scroll.scroll_to_bottom();
        self.status.clear();
        cx.notify();
        cx.spawn(async move |reader, cx| {
            let waiting_status = Arc::clone(&progress);
            let result = ticket
                .run(
                    &reader,
                    cx,
                    move |waiting| {
                        waiting_status
                            .lock()
                            .unwrap_or_else(|error| error.into_inner())
                            .phase = waiting
                            .map_or(starting, |reason| reason.label(locale))
                            .into();
                    },
                    move |cancelled| {
                        if is_open_actions_intent(&question) {
                            return answer_open_actions(
                                &scope,
                                &question,
                                &configured_identity,
                                thread_id.as_deref(),
                                expected_last.as_deref(),
                                &cancelled,
                                locale,
                            );
                        }
                        let remote = matches!(
                            &target,
                            Ok(super::remote_inference::AssistantTarget::Remote(_))
                        );
                        let target =
                            target.map_err(|error| SummaryError::Invalid(error.to_owned()))?;
                        let prior_log = ChatStore::load(&scope.folder())?;
                        let prior_thread = match thread_id.as_deref() {
                            Some(id) => prior_log.chats.iter().find(|thread| thread.id == id),
                            None => prior_log.chats.iter().find(|thread| !thread.archived),
                        };
                        let follow_up = localscribe_assistant::question::follow_up_hints(
                            &question,
                            prior_thread,
                        );
                        let named = collection::for_question(&scope, &question);
                        let PreparedQuestionContext {
                            notebooks,
                            unavailable,
                            sources,
                            ranked,
                            query,
                            searched_session_ids,
                            omitted_session_ids,
                        } = prepare_question_context(
                            named.as_ref().map_or(&scope, |(selected, _)| selected),
                            &follow_up,
                            recent_pair,
                            semantic_config.as_ref(),
                            remote,
                            &cancelled,
                            locale,
                        )?;
                        let assistant = target.prepare(locale)?;
                        let (answer_sources, answer_ranked) = if remote {
                            // Remote inference receives only the explicitly scoped current
                            // transcript projection; notes, actions, and OCR stay local.
                            (
                                Vec::new(),
                                ranked
                                    .iter()
                                    .filter(|passage| {
                                        passage.source
                                            == localscribe_library_index::PassageSource::Transcript
                                    })
                                    .cloned()
                                    .collect::<Vec<_>>(),
                            )
                        } else {
                            (sources, ranked)
                        };
                        answer_with_retrieval_coverage(
                            QuestionRequest {
                                scope_dir: &scope.folder(),
                                notebooks: &notebooks,
                                unavailable_session_ids: &unavailable,
                                thread_id: thread_id.as_deref(),
                                question: &question,
                                model_path: &assistant.model,
                                model_sha256: assistant.sha256,
                                model_context: calibration::CONTEXT,
                            },
                            &answer_sources,
                            &answer_ranked,
                            RetrievalCoverage {
                                omitted_session_ids: &omitted_session_ids,
                                searched_session_ids: &searched_session_ids,
                                prepared_query: Some(&query),
                                searched_collection: named.as_ref().map(|(_, name)| name.as_str()),
                            },
                            &assistant.runtime,
                            &cancelled,
                            |update| {
                                let mut state =
                                    progress.lock().unwrap_or_else(|error| error.into_inner());
                                match update {
                                    QuestionProgress::Phase(phase) => {
                                        state.phase = question_phase(phase, locale).into();
                                        state.preview.clear();
                                    }
                                    QuestionProgress::Preview(text) => {
                                        state.preview = text.to_owned()
                                    }
                                }
                            },
                        )
                    },
                )
                .await;
            _ = reader.update(cx, |reader, cx| {
                reader.continue_speaker_detection(cx);
                if let Some(panel) = &mut reader.chat {
                    let Some(job) = &panel.job else { return };
                    if !job.handle.matches(&flag) {
                        return;
                    }
                    let was_interrupted = job.handle.interrupted_by_recording();
                    panel.job = None;
                    match result {
                        Ok((log, thread_id)) => {
                            panel.log = log;
                            panel.selected = Some(thread_id);
                            panel.question = new_question(cx);
                            panel.focus_input = true;
                            panel.conversation_scroll.scroll_to_bottom();
                        }
                        Err(SummaryError::Cancelled) if was_interrupted => {
                            reader.status = interrupted_for_recording(locale).into();
                        }
                        Err(SummaryError::Cancelled) => {
                            reader.status = language(cx)
                                .pick("Answer cancelled.", "Réponse annulée.")
                                .into()
                        }
                        Err(error) => {
                            let error = assistant_error(&error, locale);
                            reader.status = locale.pick(
                                format!("Could not answer. {error}"),
                                format!("Impossible de répondre. {error}"),
                            );
                        }
                    }
                }
                cx.notify();
            });
        })
        .detach();
        cx.spawn(async move |reader, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(170))
                    .await;
                if !reader
                    .update(cx, |reader, cx| {
                        if let Some(panel) = &reader.chat
                            && panel.working()
                        {
                            panel.conversation_scroll.scroll_to_bottom();
                            cx.notify();
                            true
                        } else {
                            false
                        }
                    })
                    .unwrap_or(false)
                {
                    break;
                }
            }
        })
        .detach();
    }

    pub(super) fn stop_answer(&mut self, cx: &mut Context<Self>) {
        if let Some(job) = self.chat.as_ref().and_then(|panel| panel.job.as_ref()) {
            job.handle.cancel();
            cx.notify();
        }
    }

    fn show_chat_evidence(&mut self, reference: EvidenceReference, cx: &mut Context<Self>) {
        let Some(panel) = &self.chat else { return };
        if self.loading || panel.working() {
            return;
        }
        let scope = panel.scope.clone();
        let locale = language(cx);
        self.loading = true;
        self.status.clear();
        cx.notify();
        cx.spawn(async move |reader, cx| {
            let result = cx
                .background_spawn(async move { scope.open_evidence(&reference, locale) })
                .await;
            _ = reader.update(cx, |reader, cx| {
                reader.loading = false;
                match result {
                    Ok(evidence) => {
                        if let Some(panel) = &mut reader.chat {
                            panel.evidence = Some(evidence);
                        }
                    }
                    Err(error) => reader.status = error.to_string(),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn dismiss_evidence(&mut self, cx: &mut Context<Self>) {
        if let Some(panel) = &mut self.chat
            && !self.loading
        {
            panel.evidence = None;
            self.status.clear();
            cx.notify();
        }
    }

    fn open_cited_transcript(&mut self, cx: &mut Context<Self>) {
        if self.loading {
            return;
        }
        let Some(evidence) = self.chat.as_ref().and_then(|panel| panel.evidence.as_ref()) else {
            return;
        };
        let path = evidence.path.clone();
        let readonly = evidence.readonly;
        let reference = evidence.reference.clone();
        let locale = language(cx);
        self.loading = true;
        self.status.clear();
        cx.notify();
        cx.spawn(async move |reader, cx| {
            let result = cx
                .background_spawn(async move { evidence_at(&path, readonly, &reference, locale) })
                .await;
            _ = reader.update(cx, |reader, cx| {
                reader.loading = false;
                if let Some(panel) = &mut reader.chat {
                    panel.evidence = None;
                    match result {
                        Ok(evidence) => {
                            let source_kind = evidence.reference.source_kind.clone();
                            let source_index = evidence.index;
                            panel.showing_transcript = true;
                            if reader.tools.is_some() {
                                panel.previous_tools = reader.tools.take();
                            }
                            reader.show_notebook(evidence.book);
                            if !evidence.readonly {
                                reader.local_path = Some(evidence.path);
                                reader.snapshot = None;
                                reader.shared_revision = None;
                            }
                            if source_kind == "note" {
                                reader.open_notes_editor(cx);
                            } else if source_kind == "moment" {
                                reader.show_notebook_moments(cx);
                            } else if reader
                                .notebook
                                .as_ref()
                                .is_some_and(|book| book.transcript.get(source_index).is_some())
                            {
                                reader.focus_transcript_row(source_index, cx);
                            }
                        }
                        Err(error) => reader.status = error.to_string(),
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }
}

fn new_question(cx: &mut Context<Reader>) -> Entity<TextEntry> {
    cx.new(|cx| {
        TextEntry::localized(
            cx.focus_handle(),
            "Ask a question about the transcript",
            "Posez une question sur la transcription",
        )
    })
}

fn question_phase(phase: QuestionPhase, locale: Language) -> &'static str {
    match phase {
        QuestionPhase::FindingEvidence => locale.pick(
            "Finding meeting evidence…",
            "Recherche dans les sources de réunion…",
        ),
        QuestionPhase::CheckingModel => locale.pick(
            "Checking the selected model…",
            "Vérification du modèle sélectionné…",
        ),
        QuestionPhase::Answering => locale.pick(
            "Answering from meeting sources…",
            "Génération d’une réponse à partir des sources de réunion…",
        ),
        QuestionPhase::SwitchingEngine => super::assistant::switching_engine(locale),
        QuestionPhase::Retrying => locale.pick(
            "Rechecking the answer against its sources…",
            "Vérification de la réponse et de ses sources…",
        ),
        QuestionPhase::CheckingQuotes => {
            locale.pick("Checking quoted sources…", "Vérification des citations…")
        }
    }
}

#[cfg(test)]
mod evidence_scope_tests {
    use super::*;
    use localscribe_assistant::evidence::build_context;
    use std::fs;

    fn session(root: &Path, folder: &str, id: &str, collections: &[&str]) -> Notebook {
        let path = root.join("sessions").join(folder);
        fs::create_dir_all(&path).unwrap();
        fs::write(
            path.join("session.json"),
            serde_json::json!({
                "schemaVersion": 4, "id": id, "endedAtUtc": "2026-10-10T09:00:20Z",
                "activeVersion": "v1", "durationMs": 20_000
            })
            .to_string(),
        )
        .unwrap();
        fs::write(
            path.join("meta.json"),
            serde_json::json!({"schemaVersion": 2, "title": id, "matterIds": collections})
                .to_string(),
        )
        .unwrap();
        fs::write(path.join("transcript.jsonl"),
            r#"{"seq":0,"kind":"segment","source":"Remote","startMs":3000,"endMs":5500,"text":"The budget was 5000 euros."}"#,
        ).unwrap();
        Notebook::open(&path).unwrap()
    }

    fn citation(book: &Notebook) -> EvidenceReference {
        let evidence = build_context("budget", std::slice::from_ref(book), 4096);
        let (lines, unresolved) = evidence.validate(r#""The budget was 5000 euros." [E1]"#);
        assert_eq!(unresolved, 0);
        lines[0].chips[0].evidence.clone().unwrap()
    }

    #[test]
    fn collection_citations_open_only_current_unique_linked_meetings() {
        let root = tempfile::tempdir().unwrap();
        let matter = root.path().join("matters").join("alpha");
        fs::create_dir_all(&matter).unwrap();
        fs::write(
            matter.join("matter.json"),
            r#"{"schemaVersion":2,"id":"alpha","name":"Alpha"}"#,
        )
        .unwrap();
        let included = session(root.path(), "other-folder", "included", &["alpha"]);
        let outsider = session(root.path(), "outsider", "outsider", &[]);
        let scope = ChatScope::Matter {
            library: root.path().to_owned(),
            id: "alpha".into(),
        };
        let own = citation(&included);
        assert!(scope.open_evidence(&own, Language::English).is_ok());
        assert!(
            scope
                .open_evidence(&citation(&outsider), Language::English)
                .is_err()
        );

        let path = root.path().join("sessions/other-folder/meta.json");
        fs::write(
            &path,
            r#"{"schemaVersion":2,"title":"included","matterIds":[]}"#,
        )
        .unwrap();
        assert!(scope.open_evidence(&own, Language::English).is_err());
        fs::write(
            &path,
            r#"{"schemaVersion":2,"title":"included","matterIds":["alpha"]}"#,
        )
        .unwrap();
        session(root.path(), "duplicate-folder", "included", &["alpha"]);
        assert!(scope.open_evidence(&own, Language::English).is_err());
    }

    #[test]
    fn library_question_uses_named_collection_members_and_checks_for_renames() {
        let root = tempfile::tempdir().unwrap();
        let scope = ChatScope::Library {
            library: root.path().to_owned(),
        };
        let folder = root.path().join("matters/alpha");
        fs::create_dir_all(&folder).unwrap();
        let save_name = |name| {
            fs::write(
                folder.join("matter.json"),
                serde_json::json!({"schemaVersion":2,"id":"alpha","name":name}).to_string(),
            )
            .unwrap()
        };
        save_name("Atlas");
        session(root.path(), "first", "first", &["alpha"]);
        session(root.path(), "other", "other", &["beta"]);
        matters::rebuild_index(root.path()).unwrap();
        let question = "Which loading bay was approved for Atlas?";
        let (search_scope, name) = collection::for_question(&scope, question).unwrap();
        assert_eq!(name, "Atlas");
        let prepared = prepare_question_context(
            &search_scope,
            &localscribe_assistant::question::follow_up_hints(question, None),
            false,
            None,
            false,
            &std::sync::atomic::AtomicBool::new(false),
            Language::English,
        )
        .unwrap();
        assert_eq!(prepared.searched_session_ids, ["first"]);
        assert!(prepared.notebooks.iter().all(|book| book.id == "first"));
        save_name("Renamed");
        assert!(collection::for_question(&scope, question).is_none());
    }

    #[test]
    fn library_question_keeps_a_distinctive_title_in_the_bounded_shortlist() {
        use std::sync::atomic::AtomicBool;

        let root = tempfile::tempdir().unwrap();
        for i in 0..14 {
            let id = format!("other-{i:02}");
            session(root.path(), &id, &id, &[]);
        }
        session(root.path(), "z-target", "z-target", &[]);
        let target = root.path().join("sessions/z-target");
        fs::write(
            target.join("meta.json"),
            r#"{"schemaVersion":2,"title":"Atlas incident review","matterIds":[]}"#,
        )
        .unwrap();
        fs::write(target.join("transcript.jsonl"), r#"{"seq":1,"kind":"segment","source":"Local","startMs":3000,"endMs":5000,"text":"The handover is at East Gate."}"#).unwrap();
        let scope = ChatScope::Library {
            library: root.path().to_owned(),
        };
        let (_, listings) = scope.listings().unwrap();
        let cancelled = AtomicBool::new(false);
        let mut index = LibraryIndex::open(root.path()).unwrap();
        index.reconcile(&listings, &cancelled).unwrap();
        let question = "What was the Atlas budget?";
        assert!(collection::for_question(&scope, question).is_none());
        let follow_up = localscribe_assistant::question::follow_up_hints(question, None);
        let prepared = prepare_question_context(
            &scope,
            &follow_up,
            false,
            None,
            false,
            &cancelled,
            Language::English,
        )
        .unwrap();
        assert_eq!(prepared.searched_session_ids.len(), 15);
        assert_eq!(prepared.notebooks.len(), 12);
        assert!(prepared.notebooks.iter().any(|book| book.id == "z-target"));
    }

    #[test]
    fn single_meeting_citation_cannot_change_the_selected_version() {
        let root = tempfile::tempdir().unwrap();
        let book = session(root.path(), "meeting", "one", &[]);
        let scope = ChatScope::Meeting {
            path: root.path().join("sessions/meeting"),
            version: "v2".into(),
            readonly: false,
        };
        assert!(
            scope
                .open_evidence(&citation(&book), Language::French)
                .is_err()
        );
    }

    #[test]
    fn structured_open_action_intent_is_explicit_in_english_and_french() {
        assert!(is_open_actions_intent("What are my open actions?"));
        assert!(is_open_actions_intent(
            "Quelles sont mes actions ouvertes ?"
        ));
        assert!(is_open_actions_intent("Mes actions à faire pour moi"));
        assert!(!is_open_actions_intent("What actions did we discuss?"));
        assert!(!is_open_actions_intent("List all actions"));
        assert!(!is_open_actions_intent("Don't show my open actions"));
        assert!(!is_open_actions_intent(
            "Ne montre pas mes actions ouvertes"
        ));
        assert!(!is_open_actions_intent("What tasks should I do next?"));
    }

    #[test]
    fn open_actions_query_uses_local_index_owner_rules_and_typed_citations() {
        use std::sync::atomic::AtomicBool;

        let root = tempfile::tempdir().unwrap();
        session(root.path(), "first", "first", &[]);
        session(root.path(), "second", "second", &[]);
        let first_path = root.path().join("sessions/first");
        let second_path = root.path().join("sessions/second");
        fs::write(
            first_path.join("meta.json"),
            serde_json::json!({
                "schemaVersion": 2,
                "title": "First meeting",
                "participants": [{"id":"self","name":"Alex","side":"Local","isSelf":true}]
            })
            .to_string(),
        )
        .unwrap();
        fs::write(
            second_path.join("meta.json"),
            serde_json::json!({
                "schemaVersion": 2,
                "title": "Ambiguous meeting",
                "participants": [
                    {"id":"self","name":"Alex","side":"Local","isSelf":true},
                    {"id":"duplicate","name":"Alex","side":"Local"}
                ]
            })
            .to_string(),
        )
        .unwrap();
        for (path, entries) in [
            (
                first_path,
                serde_json::json!([
                    {"id":"open-owned","elapsedMs":4000,"kind":"Action","text":"Send the launch brief","owner":"Alex","completed":false},
                    {"id":"done-owned","elapsedMs":7000,"kind":"Action","text":"Already sent the pricing sheet","owner":"Alex","completed":true},
                    {"id":"other-owner","elapsedMs":9000,"kind":"Action","text":"Review the legal draft","owner":"Morgan","completed":false}
                ]),
            ),
            (
                second_path,
                serde_json::json!([
                    {"id":"ambiguous-owned","elapsedMs":5000,"kind":"Action","text":"Confirm the venue","owner":"Alex","completed":false}
                ]),
            ),
        ] {
            fs::create_dir_all(path.join("notebook")).unwrap();
            fs::write(
                path.join("notebook/notebook.json"),
                serde_json::json!({"schemaVersion":1,"entries":entries,"slides":[]}).to_string(),
            )
            .unwrap();
        }
        let listings = Notebook::discover(root.path()).unwrap();
        assert_eq!(listings.len(), 2);
        let mut index = LibraryIndex::open(root.path()).unwrap();
        index.rebuild(&listings, &AtomicBool::new(false)).unwrap();

        let scope = ChatScope::Library {
            library: root.path().to_owned(),
        };
        let (log, _) = answer_open_actions(
            &scope,
            "List my open actions",
            "Alex",
            None,
            None,
            &AtomicBool::new(false),
            Language::English,
        )
        .unwrap();
        let turn = &log.chats.last().unwrap().turns[0];
        assert!(turn.answer_markdown.contains("Send the launch brief"));
        assert!(
            !turn
                .answer_markdown
                .contains("Already sent the pricing sheet")
        );
        assert!(!turn.answer_markdown.contains("Review the legal draft"));
        assert!(!turn.answer_markdown.contains("Confirm the venue"));
        assert_eq!(turn.searched_session_ids.len(), 2);
        assert!(turn.excerpt_mode);
        assert!(
            turn.disclosure
                .as_deref()
                .unwrap()
                .contains("Some meeting actions could not be checked")
        );
        assert_eq!(turn.lines.len(), 1);
        let citation = turn.lines[0].chips[0].evidence.as_ref().unwrap();
        assert!(turn.lines[0].chips[0].verified);
        assert_eq!(citation.source_kind, "moment");
        assert_eq!(citation.source_id, "open-owned");
    }

    #[test]
    fn stale_older_notebook_is_fallback_searched_for_a_distinctive_current_term() {
        use std::sync::atomic::AtomicBool;

        let root = tempfile::tempdir().unwrap();
        for index in 0..50 {
            let id = format!("session-{index:02}");
            session(root.path(), &id, &id, &[]);
        }
        let older_path = root.path().join("sessions/session-40");
        let listings = Notebook::discover(root.path()).unwrap();
        assert_eq!(listings.len(), 50);
        // A brand-new library has no index yet; only one cold source matches.
        fs::write(
            older_path.join("transcript.jsonl"),
            r#"{"seq":0,"kind":"segment","source":"Local","startMs":3000,"endMs":5500,"text":"The antique observatory used a distinctive pneumonoultramicroscopicsilicovolcanoconiosis astrolabe."}"#,
        )
        .unwrap();

        let scope = ChatScope::Library {
            library: root.path().to_owned(),
        };
        let prepared = prepare_question_context(
            &scope,
            &FollowUpHints {
                query: "pneumonoultramicroscopicsilicovolcanoconiosis astrolabe".into(),
                ..Default::default()
            },
            false,
            None,
            false,
            &AtomicBool::new(false),
            Language::English,
        )
        .unwrap();
        assert!(
            prepared
                .notebooks
                .iter()
                .any(|book| book.id == "session-40")
        );
        assert!(prepared.searched_session_ids.contains(&"session-40".into()));
        let context = localscribe_assistant::evidence::build_context_with_sources(
            "pneumonoultramicroscopicsilicovolcanoconiosis astrolabe",
            &prepared.notebooks,
            &prepared.sources,
            &prepared.ranked,
            4096,
        );
        assert!(
            context
                .body
                .contains("pneumonoultramicroscopicsilicovolcanoconiosis")
        );
    }

    #[test]
    fn stale_exact_match_gets_reserved_space_alongside_indexed_hits() {
        use std::sync::atomic::AtomicBool;

        let root = tempfile::tempdir().unwrap();
        for index in 0..16 {
            let id = format!("meeting-{index:02}");
            session(root.path(), &id, &id, &[]);
            fs::write(
                root.path().join("sessions").join(&id).join("transcript.jsonl"),
                r#"{"seq":0,"kind":"segment","source":"Local","startMs":3000,"endMs":5500,"text":"We discussed the astrolabe during planning."}"#,
            )
            .unwrap();
        }
        let stale_path = root.path().join("sessions/meeting-15");
        let listings = Notebook::discover(root.path()).unwrap();
        let mut index = LibraryIndex::open(root.path()).unwrap();
        index.rebuild(&listings, &AtomicBool::new(false)).unwrap();
        fs::write(
            stale_path.join("transcript.jsonl"),
            r#"{"seq":0,"kind":"segment","source":"Local","startMs":3000,"endMs":5500,"text":"The quasar astrolabe was our distinctive finding."}"#,
        )
        .unwrap();

        let scope = ChatScope::Library {
            library: root.path().to_owned(),
        };
        let prepared = prepare_question_context(
            &scope,
            &FollowUpHints {
                query: "quasar astrolabe".into(),
                ..Default::default()
            },
            false,
            None,
            false,
            &AtomicBool::new(false),
            Language::English,
        )
        .unwrap();
        assert!(
            prepared
                .notebooks
                .iter()
                .any(|book| book.id == "meeting-15")
        );
        let context = localscribe_assistant::evidence::build_context_with_sources(
            "quasar astrolabe",
            &prepared.notebooks,
            &prepared.sources,
            &prepared.ranked,
            4096,
        );
        assert!(context.body.contains("quasar astrolabe"));
        assert!(prepared.searched_session_ids.contains(&"meeting-15".into()));
    }

    #[test]
    fn follow_up_revalidates_old_scoped_note_before_shortlisting_and_rejects_stale_or_denied_refs()
    {
        use std::sync::atomic::AtomicBool;

        let root = tempfile::tempdir().unwrap();
        for index in 0..50 {
            let id = format!("session-{index:02}");
            session(root.path(), &id, &id, &[]);
        }
        let old_path = root.path().join("sessions/session-40");
        fs::write(
            old_path.join("session.json"),
            serde_json::json!({
                "schemaVersion": 4, "id": "session-40", "endedAtUtc": "2020-01-01T09:00:20Z",
                "activeVersion": "v1", "durationMs": 20_000
            })
            .to_string(),
        )
        .unwrap();
        let notebook_path = old_path.join("notebook/notebook.json");
        let note = "Argiope launch handoff date is August 17.";
        let annotations = localscribe_notebook::NotebookAnnotations {
            notes: note.into(),
            ..Default::default()
        };
        fs::create_dir_all(notebook_path.parent().unwrap()).unwrap();
        fs::write(&notebook_path, serde_json::to_vec(&annotations).unwrap()).unwrap();
        let listings = Notebook::discover(root.path()).unwrap();
        let mut index = LibraryIndex::open(root.path()).unwrap();
        index.rebuild(&listings, &AtomicBool::new(false)).unwrap();

        let book = Notebook::open(&old_path).unwrap();
        let sources =
            current_annotation_sources(&book, &Notebook::read_annotations(&old_path).unwrap());
        let books = [book];
        let evidence = localscribe_assistant::evidence::build_sources_context(
            "Argiope launch handoff",
            &books,
            &sources,
            4096,
        );
        let (lines, unresolved) = evidence.validate(&format!("\"{note}\" [E1]"));
        assert_eq!(unresolved, 0);
        let thread = ChatThread {
            turns: vec![ChatTurn {
                question: "Who should I ask?".into(),
                answer_markdown: "Generated answer must not become a search hint.".into(),
                lines,
                ..Default::default()
            }],
            ..Default::default()
        };
        let hints = localscribe_assistant::question::follow_up_hints("What next?", Some(&thread));
        assert_eq!(hints.references.len(), 1);
        assert_eq!(hints.references[0].source_kind, "note");

        let library_scope = ChatScope::Library {
            library: root.path().to_owned(),
        };
        let prepared = prepare_question_context(
            &library_scope,
            &hints,
            false,
            None,
            false,
            &AtomicBool::new(false),
            Language::English,
        )
        .unwrap();
        assert!(
            prepared
                .notebooks
                .iter()
                .any(|book| book.id == "session-40")
        );
        assert!(prepared.query.contains("Argiope launch handoff date"));
        assert!(!prepared.query.contains("Generated answer"));
        assert!(prepared.searched_session_ids.contains(&"session-40".into()));

        let mut changed_annotations = Notebook::read_annotations(&old_path).unwrap();
        changed_annotations.notes = "A different deadline is now recorded.".into();
        fs::write(
            &notebook_path,
            serde_json::to_vec(&changed_annotations).unwrap(),
        )
        .unwrap();
        let changed = prepare_question_context(
            &library_scope,
            &hints,
            false,
            None,
            false,
            &AtomicBool::new(false),
            Language::English,
        )
        .unwrap();
        assert!(!changed.query.contains("Argiope"));
        assert!(changed.searched_session_ids.contains(&"session-40".into()));
        assert!(!changed.notebooks.iter().any(|book| book.id == "session-40"));

        let denied_scope = ChatScope::Matter {
            library: root.path().to_owned(),
            id: "unrelated-matter".into(),
        };
        let denied = prepare_question_context(
            &denied_scope,
            &hints,
            false,
            None,
            false,
            &AtomicBool::new(false),
            Language::English,
        )
        .unwrap();
        assert!(!denied.query.contains("Argiope"));
        assert!(!denied.searched_session_ids.contains(&"session-40".into()));
    }
}
