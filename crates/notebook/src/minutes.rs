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
    /// Explicit, zero-based line choices from a single private draft.
    pub recap: Option<(String, Vec<usize>)>,
    pub private_notes: bool,
    pub moments: Vec<String>,
    pub slides: Vec<String>,
    pub transcript_quotes: Vec<String>,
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

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct TranscriptQuote {
    pub id: String,
    pub elapsed_ms: u64,
    pub speaker: String,
    pub text: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReviewedRecap {
    pub draft_id: String,
    pub text: String,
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recap: Option<ReviewedRecap>,
    pub selected_notes: String,
    #[serde(default)]
    pub transcript_quotes: Vec<TranscriptQuote>,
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
            recap: None,
            selected_notes: String::new(),
            transcript_quotes: Vec::new(),
            items: Vec::new(),
        };
        minutes.select(book, annotations, transcript_summary, selection);
        minutes
    }

    pub fn select(
        &mut self,
        book: &Notebook,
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
        let allowed_quotes: Vec<_> = book
            .transcript
            .iter()
            .filter(|row| !row.marker && !row.text.trim().is_empty())
            .map(|row| TranscriptQuote {
                id: quote_id(row),
                elapsed_ms: row.start_ms,
                speaker: row.label.clone(),
                text: row.text.clone(),
            })
            .collect();
        self.transcript_quotes = allowed_quotes
            .into_iter()
            .filter(|quote| selection.transcript_quotes.contains(&quote.id))
            .collect();
        self.revision = Uuid::new_v4();
        self.summary = if selection.summary {
            transcript_summary.trim().to_owned()
        } else {
            String::new()
        };
        self.recap = selection.recap.as_ref().and_then(|(id, lines)| {
            if id.is_empty() || lines.is_empty() {
                return None;
            }
            let mut matching = annotations
                .drafts
                .iter()
                .filter(|d| d.id == *id && d.version_id == book.active_version);
            let draft = matching.next()?;
            if matching.next().is_some() {
                return None;
            }
            let selected: std::collections::BTreeSet<_> = lines.iter().copied().collect();
            let text = draft
                .text
                .lines()
                .enumerate()
                .filter(|(i, line)| selected.contains(i) && !line.trim().is_empty())
                .map(|(_, line)| line)
                .collect::<Vec<_>>()
                .join("\n");
            (!text.is_empty()).then(|| ReviewedRecap {
                draft_id: id.clone(),
                text,
            })
        });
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
            && self.transcript_quotes
                == book
                    .transcript
                    .iter()
                    .filter(|row| !row.marker && !row.text.trim().is_empty())
                    .map(|row| TranscriptQuote {
                        id: quote_id(row),
                        elapsed_ms: row.start_ms,
                        speaker: row.label.clone(),
                        text: row.text.clone(),
                    })
                    .filter(|quote| {
                        self.transcript_quotes
                            .iter()
                            .any(|selected| selected.id == quote.id)
                    })
                    .collect::<Vec<_>>()
    }

    pub fn has_content(&self) -> bool {
        !(self.summary.trim().is_empty()
            && self.recap.is_none()
            && self.selected_notes.trim().is_empty()
            && self.transcript_quotes.is_empty()
            && self.items.is_empty())
    }

    /// The preview and clipboard use precisely this representation.
    pub fn text(&self, french: bool) -> String {
        let mut blocks = vec![self.title.clone()];
        for part in [
            self.summary.as_str(),
            self.recap.as_ref().map_or("", |r| r.text.as_str()),
            self.selected_notes.as_str(),
        ] {
            if !part.trim().is_empty() {
                blocks.push(part.to_owned());
            }
        }
        for quote in &self.transcript_quotes {
            let speaker = if quote.speaker.trim().is_empty() {
                String::new()
            } else {
                format!(" · {}", quote.speaker)
            };
            let heading = if french {
                "Citation de la transcription"
            } else {
                "Transcript quote"
            };
            blocks.push(format!(
                "{} · {heading}{speaker}\n“{}”",
                crate::exports::elapsed_stamp(quote.elapsed_ms),
                quote.text
            ));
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

pub fn quote_id(row: &crate::TranscriptRow) -> String {
    format!("{}:{}", row.seq, row.part_index)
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

#[cfg(test)]
mod tests {
    use super::*;

    fn row(seq: u64, text: &str, marker: bool) -> crate::TranscriptRow {
        crate::TranscriptRow {
            timing_unavailable: false,
            seq,
            part_index: 0,
            insertion_id: None,
            speaker_participant_id: None,
            cluster_key: None,
            machine_cluster_key: None,
            pinned: false,
            original_text: None,
            start_ms: seq * 1000,
            end_ms: seq * 1000 + 500,
            source: "Local".into(),
            label: "Alex".into(),
            text: text.into(),
            marker,
            split: false,
        }
    }

    fn book() -> Notebook {
        Notebook {
            id: "meeting".into(),
            title: "Planning".into(),
            active_version: "v2".into(),
            default_version: "v1".into(),
            versions: vec!["v1".into(), "v2".into()],
            app: String::new(),
            language: String::new(),
            backend: String::new(),
            started_at_utc: None,
            utc_offset_minutes: 0,
            duration_ms: 5000,
            archived: false,
            recovered: false,
            matter_ids: Vec::new(),
            participants: Vec::new(),
            notes: "PRIVATE: do not share by default".into(),
            notes_rich: None,
            transcript: vec![
                row(1, "We will ship on Friday.", false),
                row(2, "private marker", true),
            ],
            audio: Vec::new(),
            voice_ranges: Default::default(),
            speaker_hints: Vec::new(),
            meeting_cues: Default::default(),
            slides: Vec::new(),
        }
    }

    #[test]
    fn recap_is_opt_in_version_bound_and_frozen() {
        let book = book();
        let mut a = NotebookAnnotations {
            notes: "PRIVATE".into(),
            ..Default::default()
        };
        a.drafts.push(crate::NotebookDraft {
            id: "d".into(),
            version_id: book.active_version.clone(),
            text: "Thursday?\nFriday.\nPRIVATE".into(),
            ..Default::default()
        });
        let mut s = Selection::default();
        assert!(!Minutes::prepare(&book, &a, "", &s).has_content());
        s.recap = Some(("d".into(), vec![1, 1]));
        let m = Minutes::prepare(&book, &a, "", &s);
        a.drafts[0].version_id = "earlier".into();
        a.drafts[0].text = "Monday".into();
        assert!(!Minutes::prepare(&book, &a, "", &s).has_content());
        assert_eq!(m.recap.as_ref().unwrap().text, "Friday.");
        assert!(!m.text(false).contains("PRIVATE"));
        s.private_notes = true;
        assert!(
            Minutes::prepare(&book, &a, "", &s)
                .text(true)
                .contains("PRIVATE")
        );
    }

    #[test]
    fn transcript_quotes_are_opt_in_cited_and_exclude_private_notes() {
        let book = book();
        let annotations = NotebookAnnotations {
            notes: "PRIVATE: do not share by default".into(),
            ..NotebookAnnotations::default()
        };
        let empty = Minutes::prepare(&book, &annotations, "", &Selection::default());
        assert!(empty.transcript_quotes.is_empty());
        assert!(!empty.has_content());

        let selected_id = quote_id(&book.transcript[0]);
        let selected = Minutes::prepare(
            &book,
            &annotations,
            "",
            &Selection {
                transcript_quotes: vec![selected_id, quote_id(&book.transcript[1])],
                ..Selection::default()
            },
        );
        assert!(selected.matches_transcript(&book));
        assert_eq!(selected.transcript_quotes.len(), 1);
        let text = selected.text(false);
        assert!(text.contains("00:00:01 · Transcript quote · Alex"));
        assert!(text.contains("“We will ship on Friday.”"));
        assert!(!text.contains("private marker"));
        assert!(!text.contains("PRIVATE: do not share by default"));

        let mut tampered = selected.clone();
        tampered.transcript_quotes[0].text = "Words absent from the source".into();
        assert!(!tampered.matches_transcript(&book));
    }
}
