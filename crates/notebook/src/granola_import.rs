//! Parser for Granola's machine-readable notes CSV export.
use serde::Serialize;
use sha2::Digest;
use std::{io, path::Path};

use serde_json::json;

use crate::{Notebook, transcript_import::import_transcript_row};

const MAX_FILE_BYTES: usize = 25 * 1024 * 1024;
const MAX_ROWS: usize = 5_000;
const MAX_COLUMNS: usize = 200;

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct GranolaRow {
    pub row_number: usize,
    pub title: String,
    pub summary: String,
    pub transcript: String,
    pub date: String,
    pub participants: String,
    pub source_id: String,
}

impl GranolaRow {
    pub fn private_notes(&self) -> String {
        let mut sections = Vec::new();
        if !self.date.trim().is_empty() {
            sections.push(format!("Meeting date: {}", self.date.trim()));
        }
        if !self.participants.trim().is_empty() {
            sections.push(format!("Participants: {}", self.participants.trim()));
        }
        if !self.summary.trim().is_empty() {
            sections.push(format!("Summary\n{}", self.summary.trim()));
        }
        sections.join("\n\n")
    }
}

/// Parse RFC 4180 CSV and recognize common Granola export header variants.
pub fn parse_granola_csv(bytes: &[u8]) -> io::Result<Vec<GranolaRow>> {
    if bytes.len() > MAX_FILE_BYTES {
        return Err(invalid("The CSV exceeds the 25 MB import limit."));
    }
    let rows = parse_csv(bytes)?;
    let Some(header) = rows.first() else {
        return Err(invalid("The CSV has no header row."));
    };
    if header.len() > MAX_COLUMNS {
        return Err(invalid("The CSV contains too many columns."));
    }
    let normalized = header
        .iter()
        .map(|value| normalize_header(value))
        .collect::<Vec<_>>();
    let title_col = find_column(&normalized, &["title", "notetitle", "meetingtitle"]);
    let summary_col = find_column(
        &normalized,
        &["summary", "notesummary", "enhancednotes", "notes"],
    );
    let transcript_col = find_column(
        &normalized,
        &[
            "transcript",
            "fulltranscript",
            "transcripttext",
            "meetingtranscript",
        ],
    );
    if title_col.is_none() && summary_col.is_none() && transcript_col.is_none() {
        return Err(invalid(
            "This CSV does not contain recognizable Granola title, summary, or transcript columns.",
        ));
    }
    let date_col = find_column(
        &normalized,
        &[
            "date",
            "datetime",
            "meetingdate",
            "starttime",
            "startdate",
            "createdat",
            "created",
        ],
    );
    let participants_col = find_column(
        &normalized,
        &[
            "attendees",
            "participants",
            "people",
            "attendeesnames",
            "participantnames",
        ],
    );
    let id_col = find_column(&normalized, &["id", "noteid", "uid", "noteuuid"]);
    let mut output = Vec::new();
    for (index, row) in rows.iter().enumerate().skip(1) {
        if row.len() > MAX_COLUMNS {
            return Err(invalid("A CSV row contains too many columns."));
        }
        if row.iter().all(|cell| cell.trim().is_empty()) {
            continue;
        }
        let value = |column: Option<usize>| {
            column
                .and_then(|column| row.get(column))
                .map(String::as_str)
                .unwrap_or("")
                .trim()
        };
        let mut item = GranolaRow {
            row_number: index + 1,
            title: value(title_col).to_owned(),
            summary: value(summary_col).to_owned(),
            transcript: value(transcript_col).to_owned(),
            date: value(date_col).to_owned(),
            participants: value(participants_col).to_owned(),
            source_id: value(id_col).to_owned(),
        };
        if item.summary.is_empty() && item.transcript.is_empty() {
            continue;
        }
        if item.title.is_empty() {
            item.title = format!("Imported Granola note {}", item.row_number - 1);
        }
        output.push(item);
        if output.len() > MAX_ROWS {
            return Err(invalid("The CSV contains more than 5,000 meeting rows."));
        }
    }
    if output.is_empty() {
        return Err(invalid("The CSV contains no non-empty meeting rows."));
    }
    Ok(output)
}

pub fn import_granola_row(
    library_root: &Path,
    source_name: &str,
    row: &GranolaRow,
) -> io::Result<(std::path::PathBuf, Notebook)> {
    let provenance = json!({
        "sourceFormat": "Granola CSV",
        "sourceRow": row.row_number,
        "sourceId": row.source_id,
        "rowSha256": hex::encode(sha2::Sha256::digest(serde_json::to_vec(row).map_err(io::Error::other)?))
    });
    let started_at_utc = parse_source_datetime(&row.date);
    let row_notes = row.private_notes();
    import_transcript_row(
        library_root,
        Some(&row.title),
        source_name,
        &row.transcript,
        &row_notes,
        provenance,
        started_at_utc.as_deref(),
    )
}

fn parse_source_datetime(value: &str) -> Option<String> {
    use chrono::DateTime;
    let value = value.trim();
    DateTime::parse_from_rfc3339(value)
        .ok()
        .map(|date| date.with_timezone(&chrono::Utc).to_rfc3339())
}

fn parse_csv(bytes: &[u8]) -> io::Result<Vec<Vec<String>>> {
    let mut rows = Vec::new();
    let mut row = Vec::new();
    let mut field = Vec::new();
    let mut index = 0;
    while index < bytes.len() {
        match bytes[index] {
            b'"' if field.is_empty() => {
                index += 1;
                let mut closed = false;
                while index < bytes.len() {
                    match bytes[index] {
                        b'"' if bytes.get(index + 1) == Some(&b'"') => {
                            field.push(b'"');
                            index += 2;
                        }
                        b'"' => {
                            index += 1;
                            closed = true;
                            break;
                        }
                        byte => {
                            field.push(byte);
                            index += 1;
                        }
                    }
                }
                if !closed {
                    return Err(invalid("The CSV contains an unterminated quoted field."));
                }
                while matches!(bytes.get(index), Some(b' ' | b'\t')) {
                    index += 1;
                }
                if !matches!(bytes.get(index), None | Some(b',' | b'\r' | b'\n')) {
                    return Err(invalid("The CSV contains data after a closing quote."));
                }
            }
            b'"' => {
                return Err(invalid(
                    "The CSV contains a quote inside an unquoted field.",
                ));
            }
            b',' => {
                row.push(decode_field(std::mem::take(&mut field))?);
                index += 1;
            }
            b'\r' | b'\n' => {
                row.push(decode_field(std::mem::take(&mut field))?);
                rows.push(std::mem::take(&mut row));
                if bytes[index] == b'\r' && bytes.get(index + 1) == Some(&b'\n') {
                    index += 2;
                } else {
                    index += 1;
                }
                if rows.len() > MAX_ROWS + 1 {
                    return Err(invalid("The CSV contains more than 5,000 meeting rows."));
                }
            }
            byte => {
                field.push(byte);
                index += 1;
            }
        }
    }
    if !field.is_empty() || !row.is_empty() {
        row.push(decode_field(field)?);
        rows.push(row);
    }
    Ok(rows)
}

fn decode_field(field: Vec<u8>) -> io::Result<String> {
    String::from_utf8(field).map_err(|_| invalid("The CSV is not valid UTF-8."))
}

fn normalize_header(value: &str) -> String {
    value
        .trim_start_matches('\u{feff}')
        .chars()
        .filter(|ch| ch.is_ascii_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}

fn find_column(headers: &[String], aliases: &[&str]) -> Option<usize> {
    headers
        .iter()
        .position(|header| aliases.contains(&header.as_str()))
}

fn invalid(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Notebook, integrity::verify_integrity};
    use std::fs;

    #[test]
    fn csv_quoted_commas_newlines_and_doubled_quotes_are_preserved() {
        let csv = b"Title,Summary,Transcript,Date,Attendees\r\n\"Design, review\",\"Summary line 1\nsummary, \"\"quoted\"\"\",\"Ada: Hello, team.\nLin: Let's ship.\",2026-02-03T10:00:00+01:00,\"Ada; Lin\"\r\n";
        let rows = parse_granola_csv(csv).unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].title, "Design, review");
        assert_eq!(rows[0].summary, "Summary line 1\nsummary, \"quoted\"");
        assert!(rows[0].transcript.contains("Hello, team."));
        assert!(rows[0].private_notes().contains("Summary line 1"));
        assert!(rows[0].private_notes().contains("Ada; Lin"));
    }

    #[test]
    fn missing_fields_empty_rows_and_unknown_exports_fail_safely() {
        assert_eq!(
            parse_granola_csv(b"title,transcript\nOne,\n\nTwo,Hello\n")
                .unwrap()
                .len(),
            1
        );
        assert!(parse_granola_csv(b"title,summary,transcript\n,,\n").is_err());
        assert!(parse_granola_csv(b"alpha,beta\none,two\n").is_err());
        assert!(parse_granola_csv(b"title,transcript\n\"unterminated,x\n").is_err());
    }

    #[test]
    fn importing_a_selected_row_keeps_summary_private_and_does_not_copy_other_rows() {
        let csv = b"Title,Summary,Transcript,Date,Attendees\nFirst,Only first summary,For first,2026-02-03T10:00:00+01:00,Ada\nSecond,SECRET unrelated summary,SECRET unrelated transcript,2026-02-04T10:00:00+01:00,Lin\n";
        let rows = parse_granola_csv(csv).unwrap();
        let temp = tempfile::tempdir().unwrap();
        let (path, book) = import_granola_row(temp.path(), "export.csv", &rows[0]).unwrap();
        assert_eq!(book.transcript.len(), 1);
        assert_eq!(book.transcript[0].text, "For first");
        assert!(!book.transcript[0].text.contains("Only first summary"));
        assert!(book.notes.contains("Only first summary"));
        assert!(!book.notes.contains("SECRET"));
        assert!(!path.join("notebook/imported-source.csv").exists());
        let provenance: serde_json::Value = serde_json::from_slice(
            &fs::read(path.join("notebook/import-provenance.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(provenance["sourceRow"], 2);
        assert_eq!(
            book.started_at_utc.as_deref(),
            Some("2026-02-03T09:00:00+00:00")
        );
        assert!(book.audio.is_empty());
        let seal = verify_integrity(&path, &book.id, "v1").unwrap().unwrap();
        assert!(seal.changed.is_empty() && seal.missing.is_empty());
        assert_eq!(Notebook::discover(temp.path()).unwrap().len(), 1);
    }
}
