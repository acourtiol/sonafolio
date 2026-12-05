use crate::{Notebook, NotebookListing, NotebookMoment, invalid, vocabulary::session_library};
use chrono::DateTime;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    io,
    path::{Path, PathBuf},
};

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DecisionReference {
    pub notebook_id: String,
    pub moment_id: String,
    fingerprint: String,
}

#[derive(Clone)]
pub struct EarlierDecision {
    pub reference: DecisionReference,
    pub title: String,
    pub path: PathBuf,
    pub moment: NotebookMoment,
}

impl NotebookMoment {
    pub fn supersedes(&self) -> Option<DecisionReference> {
        (self.kind == "Decision").then_some(())?;
        serde_json::from_value(self.extra.get("supersedes")?.clone()).ok()
    }
}

fn history(session: &Path) -> io::Result<(Vec<NotebookListing>, NotebookListing)> {
    let path = session.canonicalize()?;
    let root =
        session_library(&path).ok_or_else(|| invalid("Open a meeting in your local library."))?;
    let listings = Notebook::discover(root)?;
    let current = listings
        .iter()
        .find(|notebook| notebook.path == path && !notebook.archived)
        .cloned()
        .ok_or_else(|| invalid("The current notebook is unavailable."))?;
    Ok((listings, current))
}

fn eligible(current: &NotebookListing, earlier: &NotebookListing) -> bool {
    let start = |listing: &NotebookListing| {
        listing
            .started_at_utc
            .as_deref()
            .and_then(|date| DateTime::parse_from_rfc3339(date).ok())
    };
    !earlier.archived
        && current.id != earlier.id
        && start(earlier)
            .zip(start(current))
            .is_some_and(|(earlier, current)| earlier < current)
        && (current
            .calendar_series_id
            .as_ref()
            .is_some_and(|id| earlier.calendar_series_id.as_ref() == Some(id))
            || current
                .matter_ids
                .iter()
                .any(|id| earlier.matter_ids.contains(id)))
}

fn reference(notebook: &NotebookListing, moment: &NotebookMoment) -> DecisionReference {
    let fingerprint = Sha256::new()
        .chain_update(moment.elapsed_ms.to_le_bytes())
        .chain_update(moment.text.as_bytes())
        .finalize();
    DecisionReference {
        notebook_id: notebook.id.clone(),
        moment_id: moment.id.clone(),
        fingerprint: hex::encode(fingerprint),
    }
}

pub fn earlier_decisions(session: &Path) -> io::Result<Vec<EarlierDecision>> {
    let (listings, current) = history(session)?;
    let mut results = Vec::new();
    for earlier in listings
        .iter()
        .filter(|earlier| eligible(&current, earlier))
        .take(20)
    {
        let Ok(notes) = Notebook::read_annotations(&earlier.path) else {
            continue;
        };
        for moment in notes
            .entries
            .iter()
            .rev()
            .filter(|m| m.kind == "Decision" && !m.id.is_empty())
        {
            if results.len() == 24 {
                return Ok(results);
            }
            results.push(EarlierDecision {
                reference: reference(earlier, moment),
                title: earlier.title.clone(),
                path: earlier.path.clone(),
                moment: moment.clone(),
            });
        }
    }
    Ok(results)
}

pub fn resolve_earlier_decision(
    session: &Path,
    link: &DecisionReference,
) -> io::Result<EarlierDecision> {
    let (listings, current) = history(session)?;
    let mut notebooks = listings
        .iter()
        .filter(|earlier| earlier.id == link.notebook_id);
    let earlier = notebooks
        .next()
        .filter(|earlier| eligible(&current, earlier))
        .ok_or_else(|| invalid("The earlier decision is unavailable."))?;
    if notebooks.next().is_some() {
        return Err(invalid(
            "More than one notebook has the earlier decision’s identity.",
        ));
    }
    let notes = Notebook::read_annotations(&earlier.path)?;
    let mut entries = notes
        .entries
        .into_iter()
        .filter(|moment| moment.id == link.moment_id);
    let moment = entries
        .next()
        .filter(|m| m.kind == "Decision" && reference(earlier, m) == *link)
        .ok_or_else(|| invalid("The earlier decision changed or was removed."))?;
    if entries.next().is_some() {
        return Err(invalid(
            "More than one moment has the earlier decision’s identity.",
        ));
    }
    Ok(EarlierDecision {
        reference: link.clone(),
        title: earlier.title.clone(),
        path: earlier.path.clone(),
        moment,
    })
}

impl Notebook {
    pub fn link_superseded_decision(
        session: &Path,
        expected: &NotebookMoment,
        old: Option<&DecisionReference>,
    ) -> io::Result<()> {
        if let Some(old) = old {
            resolve_earlier_decision(session, old)?;
        }
        Self::edit_moment(session, expected, "Decision", |moment| {
            if moment.extra.get("supersedes") != expected.extra.get("supersedes") {
                return Err(io::Error::new(
                    io::ErrorKind::WouldBlock,
                    "The decision link changed. Reopen this notebook before saving.",
                ));
            }
            if let Some(old) = old {
                moment
                    .extra
                    .insert("supersedes".into(), serde_json::to_value(old)?);
            } else {
                moment.extra.remove("supersedes");
            }
            Ok(())
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::MomentKind;
    use std::fs;

    fn session(root: &Path, id: &str, day: u8, series: &str) -> PathBuf {
        let path = root.join("sessions").join(id);
        fs::create_dir_all(&path).unwrap();
        fs::write(
            path.join("session.json"),
            serde_json::to_vec(&serde_json::json!({
                "schemaVersion": 4,
                "id": id,
                "startedAtUtc": format!("2026-12-{day:02}T10:00:00Z"),
                "endedAtUtc": format!("2026-12-{day:02}T11:00:00Z"),
                "calendarSeriesId": series,
            }))
            .unwrap(),
        )
        .unwrap();
        Notebook::add_moment(&path, 1200, MomentKind::Decision, id).unwrap();
        path
    }

    #[test]
    fn links_only_to_earlier_in_scope_and_rechecks_the_source_on_open() {
        let root = tempfile::tempdir().unwrap();
        let same = "ab".repeat(32);
        let older = session(root.path(), "older", 1, &same);
        let newer = session(root.path(), "newer", 2, &same);
        session(root.path(), "later", 3, &same);
        session(root.path(), "unrelated", 1, &"cd".repeat(32));
        let choices = earlier_decisions(&newer).unwrap();
        assert_eq!(choices.len(), 1);
        assert_eq!(choices[0].moment.text, "older");
        assert_eq!(choices[0].path, older.canonicalize().unwrap());

        let current = Notebook::read_annotations(&newer)
            .unwrap()
            .entries
            .remove(0);
        let link = &choices[0].reference;
        Notebook::link_superseded_decision(&newer, &current, Some(link)).unwrap();
        assert_eq!(
            Notebook::link_superseded_decision(&newer, &current, None)
                .unwrap_err()
                .kind(),
            io::ErrorKind::WouldBlock
        );
        let updated = Notebook::read_annotations(&newer)
            .unwrap()
            .entries
            .remove(0);
        assert_eq!(updated.supersedes().as_ref(), Some(link));
        assert_eq!(
            resolve_earlier_decision(&newer, link)
                .unwrap()
                .moment
                .elapsed_ms,
            1200
        );

        Notebook::edit_moment(&older, &choices[0].moment, "Decision", |moment| {
            moment.text.push_str(" edited");
            Ok(())
        })
        .unwrap();
        assert!(resolve_earlier_decision(&newer, link).is_err());
        Notebook::link_superseded_decision(&newer, &updated, None).unwrap();
    }
}
