use super::{Notebook, Session, invalid, lock_session, read_json, stage_json};
use crate::rich_notes::RichNotes;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    fs::{self, File},
    io::{self, Read},
    path::Path,
};
use time::{OffsetDateTime, UtcOffset, format_description::well_known::Rfc3339};
use uuid::Uuid;

const MAX_MOMENT_TEXT_UTF16: usize = 4096;
const MAX_DRAFT_TEXT_UTF16: usize = 100_000;
const MAX_DRAFT_TOTAL: usize = 100_000;
const MAX_SLIDE_TEXT_UTF16: usize = 32_768;
const MAX_SLIDE_TEXT_UTF8: usize = 128 * 1024;
const MAX_SLIDE_IMAGE_BYTES: u64 = 4_194_304;

/// Supported kinds for newly recorded moments. Existing values are read as strings so
/// a newer writer's moment kind survives a read and a subsequent append unchanged.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub enum MomentKind {
    Decision,
    Action,
    Question,
    Bookmark,
}

impl std::fmt::Display for MomentKind {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(match self {
            Self::Decision => "Decision",
            Self::Action => "Action",
            Self::Question => "Question",
            Self::Bookmark => "Bookmark",
        })
    }
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default, rename_all = "camelCase")]
pub struct NotebookMoment {
    pub id: String,
    pub elapsed_ms: u64,
    pub kind: String,
    pub text: String,
    #[serde(flatten)]
    pub extra: BTreeMap<String, Value>,
}

/// An action owner is matched by its normalized name in the source meeting.
pub fn action_owner_key(name: &str) -> String {
    name.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

/// Resolve the local person only when the meeting identity is unambiguous.
pub fn personal_action_owner(
    participants: &[super::Participant],
    configured: &str,
) -> Option<String> {
    let own: Vec<_> = participants
        .iter()
        .filter(|p| p.is_self && !p.name.trim().is_empty())
        .collect();
    if own.len() > 1 {
        return None;
    }
    let name = own
        .first()
        .map(|p| p.name.as_str())
        .unwrap_or(configured)
        .trim();
    if name.is_empty() {
        return None;
    }
    let key = action_owner_key(name);
    let matching: Vec<_> = participants
        .iter()
        .filter(|p| action_owner_key(&p.name) == key)
        .collect();
    if matching.len() > 1
        || (own.is_empty()
            && matching
                .first()
                .is_some_and(|p| !p.side.eq_ignore_ascii_case("Local")))
    {
        return None;
    }
    Some(key)
}

impl NotebookMoment {
    pub fn owner(&self) -> Option<&str> {
        self.extra
            .get("owner")?
            .as_str()
            .filter(|name| !name.is_empty())
    }

    pub fn completed(&self) -> bool {
        self.extra
            .get("completed")
            .and_then(Value::as_bool)
            .unwrap_or(false)
    }

    pub fn due_date(&self) -> Option<chrono::NaiveDate> {
        let value = self.extra.get("dueDate")?.as_str()?;
        value
            .parse()
            .ok()
            .filter(|date: &chrono::NaiveDate| value.len() == 10 && date.to_string() == value)
    }

    pub fn due_wording(&self) -> Option<&str> {
        self.extra.get("dueWording")?.as_str().filter(|value| {
            value.len() <= 120 && !value.is_empty() && !value.chars().any(char::is_control)
        })
    }

    fn set_due_date(
        &mut self,
        date: Option<chrono::NaiveDate>,
        original: Option<&str>,
    ) -> io::Result<()> {
        if let Some(date) = date {
            let value = date.to_string();
            if value.len() != 10 {
                return Err(invalid("Enter a date between 0000 and 9999."));
            }
            if let Some(words) = original
                && (words.len() > 120 || words.chars().any(char::is_control))
            {
                return Err(invalid(
                    "The deadline wording is too long or contains an unsupported character.",
                ));
            }
            self.extra.insert("dueDate".into(), Value::String(value));
            if let Some(words) = original.filter(|words| !words.is_empty()) {
                self.extra
                    .insert("dueWording".into(), Value::String(words.to_owned()));
                return Ok(());
            }
        } else {
            self.extra.remove("dueDate");
        }
        self.extra.remove("dueWording");
        Ok(())
    }

    fn set_action(&mut self, owner: Option<&str>, completed: bool) -> io::Result<()> {
        match owner.map(str::trim).filter(|name| !name.is_empty()) {
            Some(name) if name.chars().count() > 160 || name.chars().any(char::is_control) => {
                return Err(invalid("Choose an action owner of at most 160 characters."));
            }
            Some(name) => {
                self.extra.insert("owner".into(), Value::from(name));
            }
            None => {
                self.extra.remove("owner");
            }
        }
        self.extra
            .insert("completed".into(), Value::from(completed));
        Ok(())
    }

    pub fn new(elapsed_ms: u64, kind: MomentKind, text: &str) -> io::Result<Self> {
        let trimmed = text.trim();
        if text.encode_utf16().count() > MAX_MOMENT_TEXT_UTF16
            || (kind != MomentKind::Bookmark && trimmed.is_empty())
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "Enter text for the marked moment.",
            ));
        }
        Ok(Self {
            id: Uuid::new_v4().to_string(),
            elapsed_ms,
            kind: kind.to_string(),
            text: trimmed.to_owned(),
            ..Self::default()
        })
    }
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default, rename_all = "camelCase")]
pub struct NotebookSlide {
    pub id: String,
    pub elapsed_ms: u64,
    pub provider: String,
    pub pinned: bool,
    pub file_name: String,
    pub sha256: String,
    pub ocr_text: Option<String>,
    #[serde(flatten)]
    pub extra: BTreeMap<String, Value>,
}

/// The .NET meeting recap record, using the same camelCase JSON field names.
#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default, rename_all = "camelCase")]
pub struct NotebookDraft {
    pub id: String,
    pub created_utc: String,
    pub version_id: String,
    pub input_hash: String,
    pub model: String,
    pub backend: String,
    pub text: String,
    pub included: usize,
    pub total: usize,
    pub excerpted: bool,
    pub requested_language: Option<String>,
    pub source_language: Option<String>,
    #[serde(flatten)]
    pub extra: BTreeMap<String, Value>,
}

/// User-authored annotations stored in `<session>/notebook/notebook.json`.
/// Unknown fields are retained at the document and item level during appends.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(default, rename_all = "camelCase")]
pub struct NotebookAnnotations {
    #[serde(default = "schema_one")]
    pub schema_version: u32,
    pub notes: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub notes_rich: Option<RichNotes>,
    pub entries: Vec<NotebookMoment>,
    pub slides: Vec<NotebookSlide>,
    pub drafts: Vec<NotebookDraft>,
    #[serde(flatten)]
    pub extra: BTreeMap<String, Value>,
}

impl Default for NotebookAnnotations {
    fn default() -> Self {
        Self {
            schema_version: 1,
            notes: String::new(),
            notes_rich: None,
            entries: Vec::new(),
            slides: Vec::new(),
            drafts: Vec::new(),
            extra: BTreeMap::new(),
        }
    }
}

fn schema_one() -> u32 {
    1
}

impl Notebook {
    /// Read annotation data without opening or projecting the transcript.
    pub fn read_annotations(session_path: &Path) -> io::Result<NotebookAnnotations> {
        let file = session_path.join("notebook/notebook.json");
        let annotations = match fs::read(file) {
            Ok(bytes) => {
                serde_json::from_slice(&bytes).map_err(|error| invalid(&error.to_string()))?
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => NotebookAnnotations::default(),
            Err(error) => return Err(error),
        };
        validate_schema(&annotations)?;
        Ok(annotations)
    }

    /// Append a Decision, Action, or Bookmark without overwriting concurrent edits.
    pub fn add_moment(
        session_path: &Path,
        elapsed_ms: u64,
        kind: MomentKind,
        text: &str,
    ) -> io::Result<()> {
        let moment = NotebookMoment::new(elapsed_ms, kind, text)?;
        update_annotations(session_path, |annotations| {
            annotations.entries.push(moment);
            Ok(())
        })
    }

    pub fn add_action(
        session: &Path,
        elapsed_ms: u64,
        text: &str,
        owner: Option<&str>,
    ) -> io::Result<()> {
        Self::add_dated_action(session, elapsed_ms, text, owner, None, None)
    }

    pub fn add_dated_action(
        session: &Path,
        elapsed_ms: u64,
        text: &str,
        owner: Option<&str>,
        due: Option<chrono::NaiveDate>,
        original: Option<&str>,
    ) -> io::Result<()> {
        let mut moment = NotebookMoment::new(elapsed_ms, MomentKind::Action, text)?;
        moment.set_action(owner, false)?;
        moment.set_due_date(due, original)?;
        update_annotations(session, |annotations| {
            annotations.entries.push(moment);
            Ok(())
        })
    }

    pub fn update_action(
        session: &Path,
        expected: &NotebookMoment,
        owner: Option<&str>,
        completed: bool,
    ) -> io::Result<()> {
        Self::edit_moment(session, expected, "Action", |action| {
            action.set_action(owner, completed)
        })
    }

    pub fn update_action_deadline(
        session: &Path,
        expected: &NotebookMoment,
        due: Option<chrono::NaiveDate>,
        original: Option<&str>,
    ) -> io::Result<()> {
        Self::edit_moment(session, expected, "Action", |action| {
            if action.extra.get("dueDate") != expected.extra.get("dueDate")
                || action.extra.get("dueWording") != expected.extra.get("dueWording")
            {
                return Err(io::Error::new(
                    io::ErrorKind::WouldBlock,
                    "The due date changed. Reopen the action before saving.",
                ));
            }
            action.set_due_date(due, original)
        })
    }

    pub fn set_question_resolved(
        session: &Path,
        expected: &NotebookMoment,
        resolved: bool,
    ) -> io::Result<()> {
        Self::edit_moment(session, expected, "Question", |entry| {
            entry
                .extra
                .insert("completed".into(), Value::from(resolved));
            Ok(())
        })
    }

    pub(crate) fn edit_moment(
        session: &Path,
        expected: &NotebookMoment,
        kind: &str,
        edit: impl FnOnce(&mut NotebookMoment) -> io::Result<()>,
    ) -> io::Result<()> {
        if expected.kind != kind {
            return Err(invalid("This marked moment has a different type."));
        }
        update_annotations(session, |annotations| {
            let mut matching = annotations
                .entries
                .iter_mut()
                .filter(|item| item.id == expected.id && item.kind == kind);
            let item = matching
                .next()
                .ok_or_else(|| invalid("This marked moment is no longer available."))?;
            if expected.id.trim().is_empty() || matching.next().is_some() {
                return Err(invalid("This marked moment has an ambiguous identity."));
            }
            if item.owner() != expected.owner()
                || item.completed() != expected.completed()
                || item.text != expected.text
                || item.elapsed_ms != expected.elapsed_ms
            {
                return Err(io::Error::new(
                    io::ErrorKind::WouldBlock,
                    "This marked moment changed. Reopen it before saving.",
                ));
            }
            edit(item)
        })
    }

    /// Append one generated recap draft while preserving all current notes and annotations.
    pub fn append_draft(session_path: &Path, draft: &NotebookDraft) -> io::Result<()> {
        validate_draft(draft)?;
        update_annotations(session_path, |annotations| {
            annotations.drafts.push(draft.clone());
            Ok(())
        })
    }

    /// Append an automatic recap only when no recap exists for its source transcript version.
    pub fn append_automatic_draft_if_absent(
        session_path: &Path,
        draft: &NotebookDraft,
        version_id: &str,
    ) -> io::Result<bool> {
        validate_draft(draft)?;
        let mut appended = false;
        update_annotations(session_path, |annotations| {
            if draft.version_id != version_id
                || Notebook::read_default_version(session_path)? != version_id
            {
                return Err(io::Error::new(
                    io::ErrorKind::WouldBlock,
                    "The transcript changed while preparing the recap.",
                ));
            }
            let exists = annotations.drafts.iter().any(|existing| {
                existing
                    .extra
                    .get("sonafolioAutomaticVersion")
                    .and_then(serde_json::Value::as_str)
                    == Some(version_id)
            });
            if exists {
                return Ok(());
            }
            annotations.drafts.push(draft.clone());
            appended = true;
            Ok(())
        })?;
        Ok(appended)
    }

    /// Save recognized text for the exact slide projection that was sent for OCR.
    /// Returns true only when a new annotation was committed. Empty output and an existing
    /// successful result without `replace` are no-ops; errors never clear prior text.
    pub fn save_slide_text(
        session_path: &Path,
        slide: &super::Slide,
        text: &str,
        replace: bool,
    ) -> io::Result<bool> {
        let text = text.trim();
        if text.is_empty() {
            return Ok(false);
        }
        if text.len() > MAX_SLIDE_TEXT_UTF8 || text.encode_utf16().count() > MAX_SLIDE_TEXT_UTF16 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "Recognized slide text exceeds the supported limit.",
            ));
        }

        let id =
            Uuid::parse_str(&slide.id).map_err(|_| invalid("The slide identity is invalid."))?;
        let file_name = format!("{}.jpg", id.simple());
        let expected_path = session_path.join("notebook/slides").join(&file_name);
        if slide.path != expected_path {
            return Err(invalid("The slide no longer belongs to this session."));
        }
        if !is_sha256(&slide.sha256) {
            return Err(invalid("The slide image has no valid integrity snapshot."));
        }

        // Do not create a lock or annotation directory for a removed session.
        if !session_path.is_dir() {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                "The session was removed.",
            ));
        }
        let _lock = lock_session(session_path)?;
        let session: Session = read_json(&session_path.join("session.json"))?;
        if !(1..=4).contains(&session.schema_version)
            || session.id.is_empty()
            || session.ended_at_utc.is_none()
        {
            return Err(invalid("A completed, supported session is required."));
        }

        let image_hash = slide_snapshot_hash(&expected_path)?;
        if !image_hash.eq_ignore_ascii_case(&slide.sha256) {
            return Err(invalid("The slide image changed after it was opened."));
        }

        let file = session_path.join("notebook/notebook.json");
        let previous = fs::read(&file)?;
        let mut annotations: NotebookAnnotations =
            serde_json::from_slice(&previous).map_err(|error| invalid(&error.to_string()))?;
        validate_schema(&annotations)?;
        if annotations
            .slides
            .iter()
            .filter(|stored| stored.id == slide.id)
            .count()
            != 1
        {
            return Err(invalid(
                "The slide is missing or its identity is ambiguous.",
            ));
        }
        let stored = annotations
            .slides
            .iter_mut()
            .find(|stored| stored.id == slide.id)
            .expect("one matching slide was checked");
        if stored.file_name != file_name {
            return Err(invalid("The slide image reference changed."));
        }
        if !stored.sha256.is_empty()
            && (!is_sha256(&stored.sha256) || !stored.sha256.eq_ignore_ascii_case(&slide.sha256))
        {
            return Err(invalid("The slide integrity record changed."));
        }

        let has_valid_text = stored.ocr_text.as_deref().is_some_and(|existing| {
            let existing = existing.trim();
            !existing.is_empty()
                && existing.len() <= MAX_SLIDE_TEXT_UTF8
                && existing.encode_utf16().count() <= MAX_SLIDE_TEXT_UTF16
        });
        if has_valid_text && !replace {
            return Ok(false);
        }
        if stored.ocr_text.as_deref() == Some(text) && stored.sha256 == slide.sha256 {
            return Ok(false);
        }
        stored.ocr_text = Some(text.to_owned());
        if stored.sha256.is_empty() {
            // Older .NET records may not have saved a hash. The projected Slide carries a
            // bounded image snapshot computed on open, which we verified again above.
            stored.sha256 = slide.sha256.clone();
        }

        let value = serde_json::to_value(&annotations).map_err(io::Error::other)?;
        let staged = stage_json(&file, &value)?;
        if fs::read(&file)? != previous {
            return Err(io::Error::new(
                io::ErrorKind::WouldBlock,
                "Notebook annotations changed while slide text was being saved.",
            ));
        }
        if !slide_snapshot_hash(&expected_path)?.eq_ignore_ascii_case(&slide.sha256) {
            return Err(invalid(
                "The slide image changed while text was being saved.",
            ));
        }
        staged.persist(file).map_err(|error| error.error)?;
        Ok(true)
    }
}

/// A bounded SHA-256 snapshot used both for legacy slides without a stored hash and for
/// validating a projected slide immediately before committing OCR text.
pub(crate) fn slide_snapshot_hash(path: &Path) -> io::Result<String> {
    let metadata = fs::symlink_metadata(path)?;
    if !metadata.file_type().is_file()
        || metadata.len() == 0
        || metadata.len() > MAX_SLIDE_IMAGE_BYTES
    {
        return Err(invalid(
            "The slide image is missing or has an invalid size.",
        ));
    }
    let mut image = File::open(path)?;
    let opened = image.metadata()?;
    if !opened.is_file() || opened.len() == 0 || opened.len() > MAX_SLIDE_IMAGE_BYTES {
        return Err(invalid(
            "The slide image is missing or has an invalid size.",
        ));
    }
    let mut hasher = Sha256::new();
    let mut buffer = [0_u8; 16 * 1024];
    let mut total = 0_u64;
    loop {
        let count = image.read(&mut buffer)?;
        if count == 0 {
            break;
        }
        total = total
            .checked_add(count as u64)
            .ok_or_else(|| invalid("The slide image is too large."))?;
        if total > MAX_SLIDE_IMAGE_BYTES {
            return Err(invalid("The slide image is too large."));
        }
        hasher.update(&buffer[..count]);
    }
    Ok(hex::encode(hasher.finalize()))
}

pub(crate) fn is_sha256(value: &str) -> bool {
    value.len() == 64 && value.bytes().all(|byte| byte.is_ascii_hexdigit())
}

fn update_annotations(
    session_path: &Path,
    update: impl FnOnce(&mut NotebookAnnotations) -> io::Result<()>,
) -> io::Result<()> {
    let _lock = lock_session(session_path)?;
    let session: Session = read_json(&session_path.join("session.json"))?;
    if !(1..=4).contains(&session.schema_version)
        || session.id.is_empty()
        || session.ended_at_utc.is_none()
    {
        return Err(invalid("A completed, supported session is required."));
    }

    let mut annotations = Notebook::read_annotations(session_path)?;
    update(&mut annotations)?;
    let file = session_path.join("notebook/notebook.json");
    fs::create_dir_all(file.parent().expect("notebook path has a parent"))?;
    let value = serde_json::to_value(&annotations).map_err(io::Error::other)?;
    stage_json(&file, &value)?
        .persist(file)
        .map_err(|error| error.error)?;
    Ok(())
}

fn validate_schema(annotations: &NotebookAnnotations) -> io::Result<()> {
    if annotations.schema_version != 1 {
        return Err(invalid("Unsupported notebook format"));
    }
    if let Some(notes) = &annotations.notes_rich {
        notes.validate(&annotations.notes)?;
    }
    Ok(())
}

fn validate_draft(draft: &NotebookDraft) -> io::Result<()> {
    let invalid_draft = || io::Error::new(io::ErrorKind::InvalidInput, "Invalid notebook draft.");
    if Uuid::parse_str(&draft.id).is_err()
        || draft.version_id.trim().is_empty()
        || draft.input_hash.len() != 64
        || !draft
            .input_hash
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit())
        || draft.model.trim().is_empty()
        || draft.backend.trim().is_empty()
        || draft.text.trim().is_empty()
        || draft.text.encode_utf16().count() > MAX_DRAFT_TEXT_UTF16
        || draft.included > draft.total
        || draft.total > MAX_DRAFT_TOTAL
    {
        return Err(invalid_draft());
    }
    let created =
        OffsetDateTime::parse(&draft.created_utc, &Rfc3339).map_err(|_| invalid_draft())?;
    if created.offset() != UtcOffset::UTC {
        return Err(invalid_draft());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn completed_session(path: &Path) {
        fs::write(
            path.join("session.json"),
            r#"{"schemaVersion":4,"id":"meeting","endedAtUtc":"2026-12-01T10:00:00Z"}"#,
        )
        .unwrap();
    }

    #[test]
    fn action_deadline_round_trips_and_protects_concurrent_date_edits() {
        let dir = tempfile::tempdir().unwrap();
        completed_session(dir.path());
        Notebook::add_action(dir.path(), 42, "Send the draft", Some("Alice")).unwrap();
        let original = Notebook::read_annotations(dir.path())
            .unwrap()
            .entries
            .remove(0);
        assert!(original.due_date().is_none());

        let date = "2028-02-29".parse().unwrap();
        Notebook::update_action_deadline(dir.path(), &original, Some(date), Some("tomorrow"))
            .unwrap();
        assert_eq!(
            Notebook::update_action_deadline(dir.path(), &original, None, None)
                .unwrap_err()
                .kind(),
            io::ErrorKind::WouldBlock
        );
        Notebook::update_action(dir.path(), &original, Some("Alice"), true).unwrap();
        let completed = Notebook::read_annotations(dir.path())
            .unwrap()
            .entries
            .remove(0);
        assert_eq!(completed.id, original.id);
        assert_eq!(completed.due_date(), Some(date));
        assert_eq!(completed.due_wording(), Some("tomorrow"));
        assert!(completed.completed());

        Notebook::update_action_deadline(dir.path(), &completed, None, None).unwrap();
        let cleared = Notebook::read_annotations(dir.path())
            .unwrap()
            .entries
            .remove(0);
        assert!(cleared.due_date().is_none());
        assert!(cleared.completed());
    }

    #[test]
    fn reads_dotnet_moments_slides_and_drafts_with_unknown_values() {
        let dir = tempfile::tempdir().unwrap();
        completed_session(dir.path());
        fs::create_dir(dir.path().join("notebook")).unwrap();
        fs::write(
            dir.path().join("notebook/notebook.json"),
            r#"{"schemaVersion":1,"notes":"Notes","entries":[{"id":"00000000-0000-0000-0000-000000000001","elapsedMs":250,"kind":"FutureKind","text":"Keep me","futureEntry":7}],"slides":[{"id":"00000000-0000-0000-0000-000000000002","elapsedMs":300,"provider":"ocr","pinned":false,"fileName":"slide.jpg","sha256":"abcd","ocrText":"Visible slide text","futureSlide":true}],"drafts":[{"id":"00000000-0000-0000-0000-000000000003","createdUtc":"2026-12-01T10:00:00Z","versionId":"v1","inputHash":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa","model":"gemma","backend":"cpu","text":"Recap","included":2,"total":3,"excerpted":true,"futureDraft":"preserve"}],"futureRoot":{"kept":true}}"#,
        )
        .unwrap();

        let annotations = Notebook::read_annotations(dir.path()).unwrap();
        assert_eq!(annotations.notes, "Notes");
        assert_eq!(annotations.entries[0].kind, "FutureKind");
        assert_eq!(annotations.entries[0].extra["futureEntry"], 7);
        assert_eq!(
            annotations.slides[0].ocr_text.as_deref(),
            Some("Visible slide text")
        );
        assert_eq!(annotations.drafts[0].extra["futureDraft"], "preserve");
        assert_eq!(annotations.extra["futureRoot"]["kept"], true);
    }

    #[test]
    fn appends_moment_and_draft_without_losing_unknown_data() {
        let dir = tempfile::tempdir().unwrap();
        completed_session(dir.path());
        fs::create_dir(dir.path().join("notebook")).unwrap();
        let file = dir.path().join("notebook/notebook.json");
        fs::write(
            &file,
            r#"{"schemaVersion":1,"notes":"Keep these notes","entries":[{"id":"legacy","elapsedMs":7,"kind":"FutureKind","text":"older","other":1}],"slides":[],"drafts":[],"other":"keep"}"#,
        )
        .unwrap();
        Notebook::add_moment(dir.path(), 42, MomentKind::Decision, "  Agree  ").unwrap();
        let draft = NotebookDraft {
            id: "00000000-0000-0000-0000-000000000004".into(),
            created_utc: "2026-12-01T10:00:00Z".into(),
            version_id: "v1".into(),
            input_hash: "b".repeat(64),
            model: "gemma".into(),
            backend: "cpu".into(),
            text: "Generated recap".into(),
            included: 1,
            total: 1,
            excerpted: false,
            ..Default::default()
        };
        Notebook::append_draft(dir.path(), &draft).unwrap();

        let stored: Value = serde_json::from_slice(&fs::read(file).unwrap()).unwrap();
        assert_eq!(stored["notes"], "Keep these notes");
        assert_eq!(stored["other"], "keep");
        assert_eq!(stored["entries"][0]["kind"], "FutureKind");
        assert_eq!(stored["entries"][0]["other"], 1);
        assert_eq!(stored["entries"][1]["kind"], "Decision");
        assert_eq!(stored["entries"][1]["text"], "Agree");
        assert_eq!(stored["drafts"][0]["createdUtc"], "2026-12-01T10:00:00Z");
        assert_eq!(stored["drafts"][0]["included"], 1);
    }

    #[test]
    fn automatic_draft_is_deduplicated_by_source_version() {
        let dir = tempfile::tempdir().unwrap();
        completed_session(dir.path());
        fs::create_dir(dir.path().join("notebook")).unwrap();
        fs::write(
            dir.path().join("notebook/notebook.json"),
            r#"{"schemaVersion":1,"notes":"","entries":[],"slides":[],"drafts":[]}"#,
        )
        .unwrap();
        let mut draft = NotebookDraft {
            id: "00000000-0000-0000-0000-000000000004".into(),
            created_utc: "2026-12-01T10:00:00Z".into(),
            version_id: "v1".into(),
            input_hash: "b".repeat(64),
            model: "gemma".into(),
            backend: "cpu".into(),
            text: "Generated recap".into(),
            ..Default::default()
        };
        draft.extra.insert(
            "sonafolioAutomaticVersion".into(),
            serde_json::Value::String("v1".into()),
        );
        assert!(Notebook::append_automatic_draft_if_absent(dir.path(), &draft, "v1").unwrap());
        assert!(!Notebook::append_automatic_draft_if_absent(dir.path(), &draft, "v1").unwrap());
        assert_eq!(
            Notebook::read_annotations(dir.path()).unwrap().drafts.len(),
            1
        );
        fs::write(
            dir.path().join("session.json"),
            r#"{"schemaVersion":4,"id":"meeting","endedAtUtc":"2026-12-01T10:00:00Z","activeVersion":"v2"}"#,
        )
        .unwrap();
        assert_eq!(
            Notebook::append_automatic_draft_if_absent(dir.path(), &draft, "v1")
                .unwrap_err()
                .kind(),
            io::ErrorKind::WouldBlock
        );
    }

    #[test]
    fn saves_slide_text_only_for_its_image_snapshot_and_preserves_annotations() {
        let dir = tempfile::tempdir().unwrap();
        let session = dir.path();
        completed_session(session);
        let slides = session.join("notebook/slides");
        fs::create_dir_all(&slides).unwrap();
        let id = Uuid::parse_str("00000000-0000-0000-0000-000000000022").unwrap();
        let file_name = format!("{}.jpg", id.simple());
        let image = slides.join(&file_name);
        fs::write(&image, b"stable slide image").unwrap();
        let snapshot = slide_snapshot_hash(&image).unwrap();
        let slide = super::super::Slide {
            id: id.to_string(),
            path: image.clone(),
            sha256: snapshot.clone(),
            elapsed_ms: 125,
            provider: "ocr".into(),
            pinned: false,
            ocr_text: None,
        };
        let file = session.join("notebook/notebook.json");
        fs::write(
            &file,
            format!(
                r#"{{"schemaVersion":1,"notes":"Keep notes","entries":[],"slides":[{{"id":"{id}","elapsedMs":125,"provider":"ocr","pinned":false,"fileName":"{file_name}","ocrText":"Previous recognized text","futureSlide":{{"keep":true}}}}],"drafts":[{{"id":"draft","text":"Keep draft","futureDraft":true}}],"futureRoot":{{"keep":true}}}}"#
            ),
        )
        .unwrap();

        assert!(!Notebook::save_slide_text(session, &slide, "New text", false).unwrap());
        assert!(!Notebook::save_slide_text(session, &slide, "  \r\n  ", true).unwrap());
        // The empty result did not erase the existing successful text.
        let unchanged: Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
        assert_eq!(
            unchanged["slides"][0]["ocrText"],
            "Previous recognized text"
        );

        assert!(
            Notebook::save_slide_text(session, &slide, "  New\nrecognized text  ", true).unwrap()
        );
        let saved: Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
        assert_eq!(saved["notes"], "Keep notes");
        assert_eq!(saved["slides"][0]["ocrText"], "New\nrecognized text");
        assert_eq!(saved["slides"][0]["sha256"], snapshot);
        assert_eq!(saved["slides"][0]["futureSlide"]["keep"], true);
        assert_eq!(saved["drafts"][0]["futureDraft"], true);
        assert_eq!(saved["futureRoot"]["keep"], true);

        fs::write(&image, b"replacement slide image").unwrap();
        assert_eq!(
            Notebook::save_slide_text(session, &slide, "Stale OCR", true)
                .unwrap_err()
                .kind(),
            io::ErrorKind::InvalidData
        );
        let after_stale: Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
        assert_eq!(after_stale["slides"][0]["ocrText"], "New\nrecognized text");
    }

    #[test]
    fn slide_text_is_bounded_and_wrong_session_identity_is_rejected() {
        let dir = tempfile::tempdir().unwrap();
        let session = dir.path().join("session");
        fs::create_dir(&session).unwrap();
        completed_session(&session);
        let slides = session.join("notebook/slides");
        fs::create_dir_all(&slides).unwrap();
        let id = Uuid::parse_str("00000000-0000-0000-0000-000000000023").unwrap();
        let image = slides.join(format!("{}.jpg", id.simple()));
        fs::write(&image, b"slide").unwrap();
        let slide = super::super::Slide {
            id: id.to_string(),
            path: image,
            sha256: slide_snapshot_hash(&slides.join(format!("{}.jpg", id.simple()))).unwrap(),
            elapsed_ms: 0,
            provider: "ocr".into(),
            pinned: false,
            ocr_text: None,
        };
        let other_session = dir.path().join("other");
        fs::create_dir(&other_session).unwrap();
        completed_session(&other_session);
        assert_eq!(
            Notebook::save_slide_text(&other_session, &slide, "text", false)
                .unwrap_err()
                .kind(),
            io::ErrorKind::InvalidData
        );
        assert_eq!(
            Notebook::save_slide_text(&session, &slide, &"🙂".repeat(16_385), true)
                .unwrap_err()
                .kind(),
            io::ErrorKind::InvalidInput
        );
    }

    #[test]
    fn completion_refuses_an_action_changed_since_the_snapshot() {
        let root = tempfile::tempdir().unwrap();
        completed_session(root.path());
        Notebook::add_action(root.path(), 500, "Draft proposal", Some("Alice")).unwrap();
        let stale = Notebook::read_annotations(root.path())
            .unwrap()
            .entries
            .remove(0);
        let file = root.path().join("notebook/notebook.json");
        let mut current: Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
        current["entries"][0]["text"] = Value::from("Different proposal");
        fs::write(&file, serde_json::to_vec(&current).unwrap()).unwrap();
        assert_eq!(
            Notebook::update_action(root.path(), &stale, Some("Alice"), true)
                .unwrap_err()
                .kind(),
            io::ErrorKind::WouldBlock
        );
        assert!(!Notebook::read_annotations(root.path()).unwrap().entries[0].completed());
    }

    #[test]
    fn annotation_writes_validate_and_do_not_recreate_removed_sessions() {
        let dir = tempfile::tempdir().unwrap();
        completed_session(dir.path());
        assert!(Notebook::add_moment(dir.path(), 0, MomentKind::Action, "  ").is_err());
        assert!(Notebook::add_moment(dir.path(), 0, MomentKind::Bookmark, "").is_ok());

        let removed = dir.path().join("removed");
        fs::create_dir(&removed).unwrap();
        let lock = removed.join(".sonafolio-session.lock");
        let session = removed.join("session.json");
        fs::write(
            &session,
            r#"{"schemaVersion":4,"id":"removed","endedAtUtc":"x"}"#,
        )
        .unwrap();
        fs::remove_file(session).unwrap();
        assert!(Notebook::add_moment(&removed, 0, MomentKind::Bookmark, "").is_err());
        assert!(!removed.join("notebook/notebook.json").exists());
        assert!(lock.exists());
    }
}
