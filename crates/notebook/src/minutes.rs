//! A reviewed copy of exactly the material the user selected for other people or tools.
use crate::{Notebook, NotebookAnnotations, invalid, lock_session, stage_json};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{fs, io, io::Read, path::Path};
use uuid::Uuid;

pub const MAX_BYTES: u64 = 512 * 1024;
pub const FILE_NAME: &str = "minutes.json";

#[derive(Clone, Debug, Default)]
pub struct Selection {
    pub summary: bool,
    pub private_notes: bool,
    pub moments: Vec<String>,
    pub slides: Vec<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct MinuteItem {
    pub id: String,
    pub kind: String,
    pub elapsed_ms: u64,
    pub text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner: Option<String>,
    #[serde(default)]
    pub completed: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Minutes {
    pub schema_version: u32,
    pub revision: Uuid,
    pub session_id: String,
    pub transcript_version: String,
    pub transcript_digest: String,
    pub title: String,
    pub summary: String,
    pub selected_notes: String,
    pub items: Vec<MinuteItem>,
}

impl Minutes {
    pub fn prepare(
        book: &Notebook,
        annotations: &NotebookAnnotations,
        transcript_summary: &str,
        selection: &Selection,
    ) -> Self {
        let mut minutes = Self {
            schema_version: 1,
            revision: Uuid::new_v4(),
            session_id: book.id.clone(),
            transcript_version: book.active_version.clone(),
            transcript_digest: digest(book),
            title: book.title.clone(),
            summary: String::new(),
            selected_notes: String::new(),
            items: Vec::new(),
        };
        minutes.select(annotations, transcript_summary, selection);
        minutes
    }

    pub fn select(
        &mut self,
        annotations: &NotebookAnnotations,
        transcript_summary: &str,
        selection: &Selection,
    ) {
        let mut items: Vec<_> = annotations
            .entries
            .iter()
            .filter(|m| selection.moments.contains(&m.id))
            .map(|m| MinuteItem {
                id: m.id.clone(),
                kind: m.kind.clone(),
                elapsed_ms: m.elapsed_ms,
                text: m.text.clone(),
                owner: m.owner().map(str::to_owned),
                completed: m.completed(),
            })
            .collect();
        items.extend(
            annotations
                .slides
                .iter()
                .filter(|s| selection.slides.contains(&s.id))
                .filter_map(|s| {
                    Some(MinuteItem {
                        id: s.id.clone(),
                        kind: "Slide".into(),
                        elapsed_ms: s.elapsed_ms,
                        text: s.ocr_text.as_deref()?.trim().to_owned(),
                        owner: None,
                        completed: false,
                    })
                })
                .filter(|s| !s.text.is_empty()),
        );
        items.sort_by_key(|item| item.elapsed_ms);
        self.revision = Uuid::new_v4();
        self.summary = if selection.summary {
            transcript_summary.trim().to_owned()
        } else {
            String::new()
        };
        self.selected_notes = if selection.private_notes {
            annotations.notes.clone()
        } else {
            String::new()
        };
        self.items = items;
    }

    pub fn matches_transcript(&self, book: &Notebook) -> bool {
        self.schema_version == 1
            && self.session_id == book.id
            && self.transcript_version == book.active_version
            && self.transcript_digest == digest(book)
    }

    pub fn has_content(&self) -> bool {
        !(self.summary.trim().is_empty()
            && self.selected_notes.trim().is_empty()
            && self.items.is_empty())
    }

    /// The preview and clipboard use precisely this representation.
    pub fn text(&self, french: bool) -> String {
        let mut blocks = vec![self.title.clone()];
        for part in [&self.summary, &self.selected_notes] {
            if !part.trim().is_empty() {
                blocks.push(part.clone());
            }
        }
        for item in &self.items {
            let kind = match (item.kind.as_str(), french) {
                ("Decision", true) => "Décision",
                ("Slide", true) => "Diapositive",
                ("Bookmark", true) => "Repère",
                (kind, _) => kind,
            };
            let owner = item
                .owner
                .as_deref()
                .filter(|s| !s.is_empty())
                .map(|name| format!(" · {name}"))
                .unwrap_or_default();
            let done = if item.completed { " ✓" } else { "" };
            blocks.push(format!(
                "{} · {kind}{owner}{done}\n{}",
                crate::exports::elapsed_stamp(item.elapsed_ms),
                item.text
            ));
        }
        blocks.join("\n\n")
    }

    pub fn read(session: &Path) -> io::Result<Option<Self>> {
        let root = session.canonicalize()?;
        let path = root.join("notebook").join(FILE_NAME);
        crate::exports::validate_optional_file(&root, &path, MAX_BYTES)?;
        let file = match fs::File::open(&path) {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error),
        };
        let mut bytes = Vec::new();
        file.take(MAX_BYTES + 1).read_to_end(&mut bytes)?;
        if bytes.len() as u64 > MAX_BYTES {
            return Err(invalid("Reviewed minutes exceed the size limit."));
        }
        let minutes: Self = serde_json::from_slice(&bytes).map_err(io::Error::other)?;
        if minutes.schema_version != 1 {
            return Err(invalid("Unsupported reviewed minutes format."));
        }
        Ok(Some(minutes))
    }

    /// Publish or withdraw a snapshot under the notebook's normal writer lock.
    pub fn replace(session: &Path, previous: Option<Uuid>, next: Option<&Self>) -> io::Result<()> {
        let _lock = lock_session(session)?;
        if Self::read(session)?.map(|m| m.revision) != previous {
            return Err(io::Error::new(
                io::ErrorKind::WouldBlock,
                "Reviewed minutes changed. Reopen the preview.",
            ));
        }
        let dir = session.join("notebook");
        let path = dir.join(FILE_NAME);
        if let Some(minutes) = next {
            let book = Notebook::open_transcript(session)?;
            if !minutes.matches_transcript(&book) || !minutes.has_content() {
                return Err(invalid(
                    "The current transcript must match the minutes preview. Reopen the current transcript and review its minutes.",
                ));
            }
            if Some(minutes.revision) == previous {
                return Err(invalid("This copy is already approved."));
            }
            fs::create_dir_all(&dir)?;
            let value = serde_json::to_value(minutes).map_err(io::Error::other)?;
            let temp = stage_json(&path, &value)?;
            if temp.as_file().metadata()?.len() > MAX_BYTES {
                return Err(invalid("Reviewed minutes exceed the size limit."));
            }
            temp.persist(path).map_err(|error| error.error)?;
        } else if previous.is_some() {
            fs::remove_file(path)?;
        }
        Ok(())
    }
}

/// Includes the projected words and attribution so an edit to an existing version also expires the grant.
fn digest(book: &Notebook) -> String {
    let mut hash = Sha256::new();
    for row in &book.transcript {
        hash.update(row.seq.to_le_bytes());
        hash.update(row.part_index.to_le_bytes());
        hash.update(row.start_ms.to_le_bytes());
        hash.update(row.end_ms.to_le_bytes());
        hash.update([u8::from(row.marker), u8::from(row.timing_unavailable)]);
        for value in [&row.source, &row.label, &row.text] {
            hash.update((value.len() as u64).to_le_bytes());
            hash.update(value.as_bytes());
        }
    }
    hex::encode(hash.finalize())
}
