//! Durable, .NET-compatible assistant chat history for a notebook or matter scope.
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    fs, io,
    path::Path,
    sync::atomic::{AtomicBool, Ordering},
};
use time::{OffsetDateTime, format_description::well_known::Rfc3339};
use uuid::Uuid;

pub const CHAT_LOG_VERSION: u32 = 2;
pub const MIGRATED_THREAD_NAME: &str = "Chat 1";
const CHAT_FILE: &str = "assistant/chats.json";

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct ChatLog {
    pub schema_version: u32,
    pub chats: Vec<ChatThread>,
    #[serde(flatten)]
    pub extra: BTreeMap<String, Value>,
}

impl ChatLog {
    pub fn new() -> Self {
        Self {
            schema_version: CHAT_LOG_VERSION,
            ..Self::default()
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct ChatThread {
    pub id: String,
    pub name: String,
    pub created_at: String,
    pub archived: bool,
    pub recap: Option<String>,
    pub recap_through_turn_id: Option<String>,
    pub turns: Vec<ChatTurn>,
    #[serde(flatten)]
    pub extra: BTreeMap<String, Value>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct ChatTurn {
    pub id: String,
    pub asked_at_utc: String,
    pub question: String,
    pub answer_markdown: String,
    pub lines: Vec<AnswerLine>,
    pub model: String,
    pub backend: String,
    pub prompt_version: String,
    pub excerpt_mode: bool,
    pub disclosure: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub transcript_coverage: Option<TranscriptCoverage>,
    pub included_session_ids: Vec<String>,
    pub omitted_session_ids: Vec<String>,
    /// Notebook IDs searched by a scoped retrieval pass, including results not supplied to the model.
    pub searched_session_ids: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub searched_collection: Option<String>,
    pub missing_summary_session_ids: Vec<String>,
    pub unverifiable_claims: u32,
    pub cuda_fell_to_cpu: bool,
    #[serde(flatten)]
    pub extra: BTreeMap<String, Value>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct TranscriptCoverage {
    pub reviewed_lines: usize,
    pub available_lines: usize,
    pub unavailable_recordings: usize,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct AnswerLine {
    pub text: String,
    pub chips: Vec<CitationChip>,
    pub is_claim: bool,
    pub unverifiable: bool,
    pub reason: Option<String>,
    #[serde(flatten)]
    pub extra: BTreeMap<String, Value>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct CitationChip {
    pub stamp: String,
    pub verified: bool,
    pub session_id: Option<String>,
    /// -1 is the user-authored insertion sentinel used by the .NET client.
    pub seq: i32,
    pub nav_term: String,
    pub evidence: Option<EvidenceReference>,
    #[serde(flatten)]
    pub extra: BTreeMap<String, Value>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct EvidenceReference {
    pub session_id: String,
    pub version_id: String,
    /// -1 denotes a user-authored insertion.
    pub seq: i32,
    pub part_index: u32,
    pub insertion_id: Option<String>,
    pub timing_unavailable: bool,
    pub start_ms: u64,
    pub end_ms: u64,
    pub text_fingerprint: String,
    /// Primary source family. Empty values in older chats denote transcript rows.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub source_kind: String,
    /// Stable source identifier for notes, moments, or slides.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub source_id: String,
    /// Fingerprint of the current primary source text or slide snapshot.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub source_fingerprint: String,
    /// UTF-8 byte range for a note passage. All boundaries are validated when opened.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source_offset: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source_length: Option<usize>,
    #[serde(flatten)]
    pub extra: BTreeMap<String, Value>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RecapUpdate {
    pub recap: String,
    pub through_turn_id: String,
}

/// File-backed chat history. Mutations serialize on the same per-scope lock as notebook writes.
pub struct ChatStore;

impl ChatStore {
    /// Load current chat history, migrating a v1 flat turn list in memory only.
    pub fn load(scope: &Path) -> io::Result<ChatLog> {
        load_unlocked(scope)
    }

    pub fn create_thread(scope: &Path, name: &str) -> io::Result<(ChatLog, String)> {
        validate_name(name)?;
        let _guard = scope_lock(scope)?;
        let mut log = load_unlocked(scope)?;
        let created_at = now_rfc3339()?;
        let id = Uuid::new_v4().simple().to_string();
        log.chats.push(ChatThread {
            id: id.clone(),
            name: name.trim().to_owned(),
            created_at,
            ..ChatThread::default()
        });
        save_unlocked(scope, &log)?;
        Ok((log, id))
    }

    pub fn rename_thread(scope: &Path, id: &str, name: &str) -> io::Result<ChatLog> {
        validate_name(name)?;
        let _guard = scope_lock(scope)?;
        let mut log = load_unlocked(scope)?;
        let thread = find_thread_mut(&mut log, id)?;
        thread.name = name.trim().to_owned();
        save_unlocked(scope, &log)?;
        Ok(log)
    }

    pub fn set_archived(scope: &Path, id: &str, archived: bool) -> io::Result<ChatLog> {
        let _guard = scope_lock(scope)?;
        let mut log = load_unlocked(scope)?;
        find_thread_mut(&mut log, id)?.archived = archived;
        save_unlocked(scope, &log)?;
        Ok(log)
    }

    /// Append a turn only if the selected thread still has the expected tail. A missing target
    /// thread is created in memory and becomes durable only with the successful turn append.
    pub fn append_turn(
        scope: &Path,
        thread_id: Option<&str>,
        expected_last_turn_id: Option<&str>,
        turn: ChatTurn,
        recap: Option<RecapUpdate>,
        cancelled: &AtomicBool,
    ) -> io::Result<(ChatLog, String)> {
        check_cancelled(cancelled)?;
        validate_turn(&turn)?;
        let _guard = scope_lock(scope)?;
        check_cancelled(cancelled)?;
        let mut log = load_unlocked(scope)?;
        let chosen_id = if let Some(id) = thread_id {
            id.to_owned()
        } else if let Some(thread) = log.chats.iter().find(|thread| !thread.archived) {
            thread.id.clone()
        } else {
            // Deliberately not persisted until the append below succeeds.
            let id = Uuid::new_v4().simple().to_string();
            log.chats.push(ChatThread {
                id: id.clone(),
                name: MIGRATED_THREAD_NAME.to_owned(),
                created_at: turn.asked_at_utc.clone(),
                ..ChatThread::default()
            });
            id
        };
        let thread = log
            .chats
            .iter_mut()
            .find(|thread| thread.id == chosen_id)
            .ok_or_else(|| invalid("Chat thread was not found"))?;
        if thread.archived {
            return Err(invalid("Archived chats cannot receive new turns"));
        }
        let actual_tail = thread.turns.last().map(|turn| turn.id.as_str());
        if actual_tail != expected_last_turn_id {
            return Err(io::Error::new(
                io::ErrorKind::WouldBlock,
                "Chat history changed while answering.",
            ));
        }
        if let Some(recap) = recap {
            if !thread
                .turns
                .iter()
                .any(|turn| turn.id == recap.through_turn_id)
            {
                return Err(invalid("Chat recap points to an unknown turn"));
            }
            thread.recap = Some(recap.recap);
            thread.recap_through_turn_id = Some(recap.through_turn_id);
        }
        thread.turns.push(turn);
        check_cancelled(cancelled)?;
        save_unlocked(scope, &log)?;
        Ok((log, chosen_id))
    }
}

fn load_unlocked(scope: &Path) -> io::Result<ChatLog> {
    let path = scope.join(CHAT_FILE);
    let bytes = match fs::read(&path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(ChatLog::new()),
        Err(error) => return Err(error),
    };
    let mut value: Value = serde_json::from_slice(&bytes).map_err(io::Error::other)?;
    let object = value
        .as_object_mut()
        .ok_or_else(|| invalid("Invalid chats.json"))?;
    let version = object
        .get("schemaVersion")
        .and_then(Value::as_u64)
        .unwrap_or(1);
    if version > u64::from(CHAT_LOG_VERSION) {
        return Err(invalid("Unsupported chats.json version"));
    }
    if version == 1 {
        let turns = object.remove("turns").unwrap_or_else(|| json!([]));
        let turns: Vec<ChatTurn> = serde_json::from_value(turns).map_err(io::Error::other)?;
        let created_at = turns.first().map_or_else(
            || "0001-01-01T00:00:00+00:00".to_owned(),
            |turn| turn.asked_at_utc.clone(),
        );
        let id = "legacy-chat-1".to_owned();
        object.insert("schemaVersion".into(), json!(CHAT_LOG_VERSION));
        object.insert(
            "chats".into(),
            json!([{
                "id": id,
                "name": MIGRATED_THREAD_NAME,
                "createdAt": created_at,
                "archived": false,
                "recap": null,
                "recapThroughTurnId": null,
                "turns": turns,
            }]),
        );
    }
    let mut log: ChatLog = serde_json::from_value(value).map_err(io::Error::other)?;
    if log.schema_version != CHAT_LOG_VERSION {
        log.schema_version = CHAT_LOG_VERSION;
    }
    for chat in &log.chats {
        if !chat.created_at.is_empty() {
            validate_date(&chat.created_at)?;
        }
        for turn in &chat.turns {
            validate_date(&turn.asked_at_utc)?;
        }
    }
    Ok(log)
}

fn save_unlocked(scope: &Path, log: &ChatLog) -> io::Result<()> {
    let path = scope.join(CHAT_FILE);
    let parent = path
        .parent()
        .ok_or_else(|| invalid("Missing assistant folder"))?;
    fs::create_dir_all(parent)?;
    let mut staged = tempfile::NamedTempFile::new_in(parent)?;
    let mut saved = log.clone();
    saved.schema_version = CHAT_LOG_VERSION;
    serde_json::to_writer_pretty(&mut staged, &saved).map_err(io::Error::other)?;
    use std::io::Write;
    staged.write_all(b"\n")?;
    staged.as_file().sync_all()?;
    staged.persist(path).map_err(|error| error.error)?;
    Ok(())
}

fn scope_lock(scope: &Path) -> io::Result<fs::File> {
    fs::create_dir_all(scope)?;
    localscribe_notebook::lock_session(scope)
}

fn find_thread_mut<'a>(log: &'a mut ChatLog, id: &str) -> io::Result<&'a mut ChatThread> {
    log.chats
        .iter_mut()
        .find(|thread| thread.id == id)
        .ok_or_else(|| invalid("Chat thread was not found"))
}

fn validate_turn(turn: &ChatTurn) -> io::Result<()> {
    validate_date(&turn.asked_at_utc)?;
    if turn.id.is_empty()
        || turn.question.trim().is_empty()
        || turn.answer_markdown.trim().is_empty()
    {
        return Err(invalid("Chat turn is incomplete"));
    }
    for line in &turn.lines {
        for chip in &line.chips {
            if let Some(evidence) = &chip.evidence
                && (evidence.seq < -1 || chip.seq < -1)
            {
                return Err(invalid("Invalid assistant citation sequence"));
            }
        }
    }
    Ok(())
}

fn validate_name(name: &str) -> io::Result<()> {
    let name = name.trim();
    if name.is_empty() || name.chars().count() > 120 || name.chars().any(char::is_control) {
        return Err(invalid(
            "Chat name must contain 1 to 120 printable characters",
        ));
    }
    Ok(())
}

fn validate_date(value: &str) -> io::Result<()> {
    OffsetDateTime::parse(value, &Rfc3339)
        .map(|_| ())
        .map_err(|_| invalid("Chat timestamp must be RFC3339"))
}

fn now_rfc3339() -> io::Result<String> {
    OffsetDateTime::now_utc()
        .format(&Rfc3339)
        .map_err(io::Error::other)
}

fn check_cancelled(cancelled: &AtomicBool) -> io::Result<()> {
    if cancelled.load(Ordering::Relaxed) {
        Err(io::Error::new(
            io::ErrorKind::Interrupted,
            "Chat save cancelled",
        ))
    } else {
        Ok(())
    }
}

fn invalid(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn turn(id: &str) -> ChatTurn {
        ChatTurn {
            id: id.into(),
            asked_at_utc: "2026-12-01T12:30:00Z".into(),
            question: "Why?".into(),
            answer_markdown: "Because [00:01:00].".into(),
            ..ChatTurn::default()
        }
    }

    #[test]
    fn migrates_v1_in_memory_then_persists_v2_on_append_with_stable_legacy_id() {
        let scope = tempfile::tempdir().unwrap();
        let assistant = scope.path().join("assistant");
        fs::create_dir(&assistant).unwrap();
        let legacy = r#"{"schemaVersion":1,"turns":[{"id":"turn-1","askedAtUtc":"2026-12-01T12:30:00Z","question":"Why?","answerMarkdown":"Because.","lines":[],"model":"model","backend":"cpu","promptVersion":"p1","excerptMode":false,"disclosure":null,"includedSessionIds":[],"omittedSessionIds":[],"missingSummarySessionIds":[],"unverifiableClaims":0}],"legacyExtension":"retain"}"#;
        fs::write(assistant.join("chats.json"), legacy).unwrap();
        let loaded = ChatStore::load(scope.path()).unwrap();
        assert_eq!(loaded.chats[0].id, "legacy-chat-1");
        assert_eq!(loaded.chats[0].name, "Chat 1");
        assert_eq!(
            fs::read_to_string(assistant.join("chats.json")).unwrap(),
            legacy
        );

        let appended = turn("turn-2");
        ChatStore::append_turn(
            scope.path(),
            Some("legacy-chat-1"),
            Some("turn-1"),
            appended,
            None,
            &AtomicBool::new(false),
        )
        .unwrap();
        let saved: Value =
            serde_json::from_slice(&fs::read(assistant.join("chats.json")).unwrap()).unwrap();
        assert_eq!(saved["schemaVersion"], 2);
        assert_eq!(saved["legacyExtension"], "retain");
        assert_eq!(saved["chats"][0]["turns"].as_array().unwrap().len(), 2);
    }

    #[test]
    fn append_uses_fresh_tail_and_rejects_stale_or_archived_thread() {
        let scope = tempfile::tempdir().unwrap();
        let (log, thread_id) = ChatStore::create_thread(scope.path(), "Notes").unwrap();
        assert!(!log.chats.is_empty());
        ChatStore::append_turn(
            scope.path(),
            Some(&thread_id),
            None,
            turn("first"),
            None,
            &AtomicBool::new(false),
        )
        .unwrap();
        // A second writer that observed the fresh tail succeeds.
        ChatStore::append_turn(
            scope.path(),
            Some(&thread_id),
            Some("first"),
            turn("second"),
            None,
            &AtomicBool::new(false),
        )
        .unwrap();
        // The first writer's stale snapshot cannot overwrite the newer turn.
        assert_eq!(
            ChatStore::append_turn(
                scope.path(),
                Some(&thread_id),
                Some("first"),
                turn("stale"),
                None,
                &AtomicBool::new(false),
            )
            .err()
            .unwrap()
            .kind(),
            io::ErrorKind::WouldBlock
        );
        ChatStore::set_archived(scope.path(), &thread_id, true).unwrap();
        assert_eq!(
            ChatStore::append_turn(
                scope.path(),
                Some(&thread_id),
                Some("second"),
                turn("third"),
                None,
                &AtomicBool::new(false),
            )
            .err()
            .unwrap()
            .kind(),
            io::ErrorKind::InvalidData
        );
    }

    #[test]
    fn cancelled_append_persists_no_empty_thread() {
        let scope = tempfile::tempdir().unwrap();
        let cancelled = AtomicBool::new(true);
        assert_eq!(
            ChatStore::append_turn(scope.path(), None, None, turn("turn"), None, &cancelled,)
                .err()
                .unwrap()
                .kind(),
            io::ErrorKind::Interrupted
        );
        assert!(!scope.path().join(CHAT_FILE).exists());
    }

    #[test]
    fn citation_wire_keeps_signed_insertion_sentinel_and_unknown_fields() {
        let mut chip = CitationChip {
            seq: -1,
            ..CitationChip::default()
        };
        chip.extra.insert("futureChipProperty".into(), json!(true));
        let line = AnswerLine {
            chips: vec![chip],
            ..AnswerLine::default()
        };
        let bytes = serde_json::to_vec(&line).unwrap();
        let restored: AnswerLine = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(restored.chips[0].seq, -1);
        assert_eq!(restored.chips[0].extra["futureChipProperty"], true);
    }
}
