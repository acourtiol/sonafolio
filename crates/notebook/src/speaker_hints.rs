//! Bounded persistence and conservative matching for provisional visible-speaker observations.
//! These hints are review aids only; they never assign a transcript speaker automatically.

use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeSet,
    fs::{self, File, Metadata},
    io::{self, Read, Write},
    path::Path,
};
use tempfile::NamedTempFile;

const MAX_FILE_BYTES: u64 = 4 * 1024 * 1024;
const MAX_HINTS: usize = 20_000;
const MAX_NAME_UTF16: usize = 160;

/// A time-bounded observation of a visible meeting-app speaking label.
/// The name remains provisional until a person explicitly applies it in speaker review.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SpeakerHint {
    pub name: String,
    pub source: String,
    pub process_id: u32,
    pub window_handle: i64,
    pub start_ms: u64,
    pub end_ms: u64,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct SpeakerHintsDocument<'a> {
    schema_version: u32,
    hints: &'a [SpeakerHint],
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ReadDocument {
    #[serde(default = "schema_one")]
    schema_version: u32,
    #[serde(default)]
    hints: Vec<SpeakerHint>,
}

/// Load valid observations from `<session>/speaker-hints.json`.
/// Missing, malformed, or unsupported documents match the .NET store's empty default.
pub fn load(session: &Path) -> io::Result<Vec<SpeakerHint>> {
    let session = session.canonicalize()?;
    if !session.is_dir() {
        return Err(invalid("The session folder is unavailable."));
    }
    let path = session.join("speaker-hints.json");
    let metadata = match fs::symlink_metadata(&path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error),
    };
    validate_file_metadata(&metadata)?;
    let file = File::open(&path)?;
    let opened = file.metadata()?;
    validate_file_metadata(&opened)?;
    if opened.len() > MAX_FILE_BYTES {
        return Err(invalid("Speaker hints exceed the supported file size."));
    }
    let mut bytes = Vec::with_capacity(opened.len() as usize);
    file.take(MAX_FILE_BYTES + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_FILE_BYTES {
        return Err(invalid("Speaker hints exceed the supported file size."));
    }
    let document: ReadDocument = match serde_json::from_slice(&bytes) {
        Ok(document) => document,
        Err(_) => return Ok(Vec::new()),
    };
    if document.schema_version != 1 || document.hints.len() > MAX_HINTS {
        return Ok(Vec::new());
    }
    Ok(document.hints.into_iter().filter(is_valid).collect())
}

/// Atomically replace `<session>/speaker-hints.json`, dropping invalid observations as the .NET
/// store does. The file is local derived metadata and remains outside notebook share exports.
pub fn save(session: &Path, hints: &[SpeakerHint]) -> io::Result<()> {
    if hints.len() > MAX_HINTS {
        return Err(invalid("Too many speaker hints."));
    }
    let session = session.canonicalize()?;
    if !session.is_dir() {
        return Err(invalid("The session folder is unavailable."));
    }
    let path = session.join("speaker-hints.json");
    validate_existing_file(&path)?;

    let _lock = crate::lock_session(&session)?;
    // Recheck after taking the shared session lock so a concurrent writer cannot swap in a link.
    validate_existing_file(&path)?;
    let valid = hints
        .iter()
        .filter(|hint| is_valid(hint))
        .cloned()
        .collect::<Vec<_>>();
    let mut temporary = NamedTempFile::new_in(&session)?;
    serde_json::to_writer_pretty(
        &mut temporary,
        &SpeakerHintsDocument {
            schema_version: 1,
            hints: &valid,
        },
    )
    .map_err(io::Error::other)?;
    temporary.write_all(b"\n")?;
    if temporary.as_file().metadata()?.len() > MAX_FILE_BYTES {
        return Err(invalid("Speaker hints exceed the supported file size."));
    }
    temporary.as_file().sync_all()?;
    temporary.persist(path).map_err(|error| error.error)?;
    Ok(())
}

/// Return a provisional name only when one exact name covers at least half the union of the
/// requested speech ranges. Overlapping ranges/hints count once; any competing name suppresses it.
pub fn match_ranges(
    ranges: impl IntoIterator<Item = (u64, u64)>,
    hints: &[SpeakerHint],
) -> Option<&str> {
    let ranges = union_intervals(
        ranges
            .into_iter()
            .filter_map(|(start, end)| (end > start).then_some((start, end))),
    );
    if ranges.is_empty() {
        return None;
    }

    let matching = hints
        .iter()
        .filter(|hint| is_valid(hint))
        .filter(|hint| {
            ranges
                .iter()
                .any(|&(start, end)| hint.start_ms < end && hint.end_ms > start)
        })
        .collect::<Vec<_>>();
    let names = matching
        .iter()
        .map(|hint| hint.name.as_str())
        .collect::<BTreeSet<_>>();
    let name = *names.iter().next()?;
    if names.len() != 1 {
        return None;
    }

    let matching_intervals = matching.iter().map(|hint| (hint.start_ms, hint.end_ms));
    let mut covered = 0u128;
    for (range_start, range_end) in &ranges {
        let clipped = matching_intervals.clone().filter_map(|(start, end)| {
            let start = start.max(*range_start);
            let end = end.min(*range_end);
            (end > start).then_some((start, end))
        });
        covered += interval_total(union_intervals(clipped));
    }
    let requested = interval_total(ranges);
    (covered.saturating_mul(2) >= requested).then_some(name)
}

fn is_valid(hint: &SpeakerHint) -> bool {
    !hint.name.trim().is_empty()
        && hint.name.encode_utf16().count() <= MAX_NAME_UTF16
        && !hint.name.chars().any(char::is_control)
        && !hint.source.trim().is_empty()
        && hint.end_ms > hint.start_ms
}

fn schema_one() -> u32 {
    1
}

fn union_intervals(mut intervals: impl Iterator<Item = (u64, u64)>) -> Vec<(u64, u64)> {
    let mut intervals = intervals.by_ref().collect::<Vec<_>>();
    intervals.sort_unstable();
    let mut union: Vec<(u64, u64)> = Vec::with_capacity(intervals.len());
    for (start, end) in intervals {
        if let Some(last) = union.last_mut()
            && start <= last.1
        {
            last.1 = last.1.max(end);
        } else {
            union.push((start, end));
        }
    }
    union
}

fn interval_total(intervals: impl IntoIterator<Item = (u64, u64)>) -> u128 {
    intervals
        .into_iter()
        .map(|(start, end)| u128::from(end - start))
        .sum()
}

fn validate_file_metadata(metadata: &Metadata) -> io::Result<()> {
    if metadata.file_type().is_symlink() || is_windows_reparse_point(metadata) {
        return Err(invalid("Speaker hint files cannot be symbolic links."));
    }
    if !metadata.file_type().is_file() || metadata.len() > MAX_FILE_BYTES {
        return Err(invalid("Speaker hints have an invalid file type or size."));
    }
    Ok(())
}

fn validate_existing_file(path: &Path) -> io::Result<()> {
    match fs::symlink_metadata(path) {
        Ok(metadata) => validate_file_metadata(&metadata),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error),
    }
}

#[cfg(windows)]
fn is_windows_reparse_point(metadata: &Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    metadata.file_attributes() & 0x400 != 0
}

#[cfg(not(windows))]
fn is_windows_reparse_point(_: &Metadata) -> bool {
    false
}

fn invalid(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hint(name: &str, start_ms: u64, end_ms: u64) -> SpeakerHint {
        SpeakerHint {
            name: name.to_owned(),
            source: "Teams".to_owned(),
            process_id: 42,
            window_handle: 1234,
            start_ms,
            end_ms,
        }
    }

    #[test]
    fn file_roundtrip_uses_dotnet_camel_case_and_filters_invalid_hints() {
        let root = tempfile::tempdir().unwrap();
        let hints = [
            hint("Alex", 100, 800),
            SpeakerHint {
                name: "\ninvalid".to_owned(),
                ..hint("placeholder", 0, 100)
            },
            SpeakerHint {
                name: "too long".to_owned(),
                start_ms: 10,
                end_ms: 10,
                ..hint("placeholder", 0, 100)
            },
        ];
        save(root.path(), &hints).unwrap();
        let json = fs::read_to_string(root.path().join("speaker-hints.json")).unwrap();
        assert!(json.contains("\"schemaVersion\": 1"));
        for field in [
            "\"name\"",
            "\"source\"",
            "\"processId\"",
            "\"windowHandle\"",
            "\"startMs\"",
            "\"endMs\"",
        ] {
            assert!(json.contains(field), "missing {field}");
        }
        let loaded = load(root.path()).unwrap();
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded[0].name, "Alex");
        assert_eq!(loaded[0].process_id, 42);
    }

    #[test]
    fn missing_corrupt_and_unsupported_documents_use_empty_default() {
        let root = tempfile::tempdir().unwrap();
        assert!(load(root.path()).unwrap().is_empty());
        let path = root.path().join("speaker-hints.json");
        fs::write(&path, "{").unwrap();
        assert!(load(root.path()).unwrap().is_empty());
        fs::write(&path, r#"{"schemaVersion":2,"hints":[{"name":"Alex"}]}"#).unwrap();
        assert!(load(root.path()).unwrap().is_empty());
    }

    #[test]
    fn oversized_atomic_save_preserves_the_previous_document() {
        let root = tempfile::tempdir().unwrap();
        save(root.path(), &[hint("Alex", 0, 100)]).unwrap();
        let path = root.path().join("speaker-hints.json");
        let before = fs::read(&path).unwrap();
        let oversized = SpeakerHint {
            source: "x".repeat(MAX_FILE_BYTES as usize),
            ..hint("Alex", 0, 100)
        };
        assert_eq!(
            save(root.path(), &[oversized]).unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );
        assert_eq!(fs::read(path).unwrap(), before);
    }

    #[test]
    fn matching_unions_duplicate_ranges_and_hints_and_rejects_competing_names() {
        let hints = [hint("Alex", 0, 300), hint("Alex", 100, 500)];
        assert_eq!(match_ranges([(0, 500), (0, 500)], &hints), Some("Alex"));
        assert_eq!(match_ranges([(0, 1000)], &hints), Some("Alex"));
        assert_eq!(match_ranges([(0, 1000), (0, 1000)], &hints), Some("Alex"));

        let conflict = [hint("Alex", 0, 600), hint("Blair", 600, 700)];
        assert_eq!(match_ranges([(0, 1000)], &conflict), None);
        assert_eq!(match_ranges([(700, 1000)], &conflict), None);
        assert_eq!(match_ranges([(4, 4)], &hints), None);
    }

    #[cfg(unix)]
    #[test]
    fn refuses_linked_hint_file_for_load_and_save() {
        use std::os::unix::fs::symlink;
        let root = tempfile::tempdir().unwrap();
        let target = root.path().join("other.json");
        fs::write(&target, r#"{"schemaVersion":1,"hints":[]}"#).unwrap();
        symlink(&target, root.path().join("speaker-hints.json")).unwrap();
        assert_eq!(
            load(root.path()).unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );
        assert_eq!(
            save(root.path(), &[]).unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );
        assert_eq!(
            fs::read_to_string(target).unwrap(),
            r#"{"schemaVersion":1,"hints":[]}"#
        );
    }
}
