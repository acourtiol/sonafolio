use sonafolio_notebook::{Notebook, NotebookListing, minutes::Minutes};
use std::{fs, path::Path};

const REVIEW_SCAN_LIMIT: usize = 100;
const MAX_ANNOTATIONS_BYTES: u64 = 256 * 1024;

#[derive(Clone, Debug)]
pub(super) struct ReviewItem {
    pub listing_index: usize,
    pub reason: ReviewReason,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ReviewReason {
    Speakers(usize),
    TranscriptUpdated,
    Minutes,
}

/// Checks a bounded set of recent notebook metadata files; never opens audio or transcripts.
pub(super) fn collect(sessions: &[NotebookListing]) -> Vec<ReviewItem> {
    let mut items = Vec::new();
    for (index, listing) in sessions.iter().take(REVIEW_SCAN_LIMIT).enumerate() {
        if listing.unassigned_speakers > 0 {
            items.push(ReviewItem {
                listing_index: index,
                reason: ReviewReason::Speakers(listing.unassigned_speakers),
            });
        }
        if listing.edited {
            items.push(ReviewItem {
                listing_index: index,
                reason: ReviewReason::TranscriptUpdated,
            });
        }
        if needs_minutes_review(&listing.path) {
            items.push(ReviewItem {
                listing_index: index,
                reason: ReviewReason::Minutes,
            });
        }
    }
    items
}

fn needs_minutes_review(session: &Path) -> bool {
    let annotations_path = session.join("notebook/notebook.json");
    if !fs::metadata(&annotations_path)
        .is_ok_and(|metadata| metadata.is_file() && metadata.len() <= MAX_ANNOTATIONS_BYTES)
    {
        return false;
    }
    let Ok(annotations) = Notebook::read_annotations(session) else {
        return false;
    };
    if annotations.notes.trim().is_empty()
        && annotations.entries.is_empty()
        && annotations.slides.is_empty()
    {
        return false;
    }
    let Ok(approved) = Minutes::read(session) else {
        return true;
    };
    let Ok(active_version) = Notebook::read_default_version(session) else {
        return true;
    };
    approved.is_none_or(|minutes| minutes.transcript_version != active_version)
}

#[cfg(test)]
mod tests {
    use super::*;
    use sonafolio_notebook::{NotebookListing, minutes::Minutes};
    use std::{fs, path::PathBuf};
    use uuid::Uuid;

    fn listing(path: PathBuf) -> NotebookListing {
        NotebookListing {
            id: "meeting".into(),
            calendar_series_id: None,
            path,
            title: "Meeting".into(),
            started_at_utc: None,
            utc_offset_minutes: None,
            duration_ms: 0,
            app: String::new(),
            imported_format: None,
            system_audio: false,
            matter_ids: Vec::new(),
            tags: Vec::new(),
            unassigned_speakers: 0,
            archived: false,
            recovered: false,
            edited: false,
            diarised: false,
        }
    }

    #[test]
    fn review_queue_includes_unassigned_speakers_and_updated_transcripts() {
        let mut meeting = listing(PathBuf::from("unused"));
        meeting.unassigned_speakers = 2;
        meeting.edited = true;
        let queue = collect(&[meeting]);
        assert_eq!(queue.len(), 2);
        assert_eq!(queue[0].reason, ReviewReason::Speakers(2));
        assert_eq!(queue[1].reason, ReviewReason::TranscriptUpdated);
    }

    #[test]
    fn queue_only_offers_minutes_review_for_notes_without_a_current_approval() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path();
        fs::create_dir_all(path.join("notebook")).unwrap();
        fs::write(
            path.join("session.json"),
            r#"{"schemaVersion":4,"id":"meeting","activeVersion":"v2"}"#,
        )
        .unwrap();
        fs::write(
            path.join("notebook/notebook.json"),
            r#"{"entries":[{"id":"m1","kind":"Action","text":"Follow up"}]}"#,
        )
        .unwrap();
        assert!(needs_minutes_review(path));
        let minutes = Minutes {
            schema_version: 1,
            revision: Uuid::new_v4(),
            session_id: "meeting".into(),
            transcript_version: "v2".into(),
            transcript_digest: String::new(),
            title: "Meeting".into(),
            summary: String::new(),
            recap: None,
            selected_notes: String::new(),
            transcript_quotes: Vec::new(),
            items: Vec::new(),
        };
        fs::write(
            path.join("notebook/minutes.json"),
            serde_json::to_vec(&minutes).unwrap(),
        )
        .unwrap();
        assert!(!needs_minutes_review(path));
    }
}
