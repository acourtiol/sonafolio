//! Import transcript text into a normal, transcript-only session.
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, OpenOptions},
    io::{self, Write},
    path::{Path, PathBuf},
};
use tempfile::Builder;
use time::{OffsetDateTime, format_description::well_known::Rfc3339};
use uuid::Uuid;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ImportedLine {
    pub start_ms: Option<u64>,
    pub end_ms: Option<u64>,
    pub speaker: Option<String>,
    pub text: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParsedTranscript {
    pub title: Option<String>,
    pub lines: Vec<ImportedLine>,
}

#[derive(Default)]
struct ImportContext {
    notes: String,
    provenance: Value,
    source_copy: Option<String>,
    started_at_utc: Option<String>,
    ended_at_utc: Option<String>,
}

/// Parse common caption formats and timestamped or plain transcript text.
pub fn parse_transcript(text: &str) -> io::Result<ParsedTranscript> {
    if text.trim().is_empty() {
        return Err(invalid("The transcript is empty."));
    }
    if text.len() > 25 * 1024 * 1024 {
        return Err(invalid("The transcript exceeds the 25 MB import limit."));
    }
    if text
        .chars()
        .any(|ch| ch == '\0' || (ch.is_control() && !matches!(ch, '\n' | '\r' | '\t')))
    {
        return Err(invalid(
            "The transcript contains unsupported control characters.",
        ));
    }
    if let Ok(value) = serde_json::from_str::<Value>(text) {
        if let Some(lines) = parse_structured(&value).filter(|lines| !lines.is_empty()) {
            return Ok(ParsedTranscript {
                title: structured_title(&value),
                lines,
            });
        }
        return Err(invalid(
            "The JSON file does not contain a recognized transcript envelope.",
        ));
    }
    let rows = text.lines().collect::<Vec<_>>();
    let mut cues = Vec::new();
    let mut current: Option<(u64, u64, Vec<String>)> = None;
    let mut title = None;
    let mut pending = Vec::new();
    for (row_index, raw) in rows.iter().enumerate() {
        let line = raw.trim().trim_start_matches('\u{feff}').trim();
        if line.is_empty() {
            if let Some((start, end, content)) = current.take() {
                push_cue(&mut cues, Some(start), Some(end), content.join(" "));
            }
            continue;
        }
        if let Some((start, end)) = parse_cue_range(line) {
            if let Some((old_start, old_end, content)) = current.take() {
                push_cue(&mut cues, Some(old_start), Some(old_end), content.join(" "));
            }
            current = Some((start, end, Vec::new()));
            continue;
        }
        if current.is_none()
            && rows
                .get(row_index + 1)
                .is_some_and(|next| parse_cue_range(next.trim()).is_some())
        {
            // WebVTT cue identifiers can be arbitrary strings.
            continue;
        }
        if line == "WEBVTT"
            || line.starts_with("NOTE ")
            || line.starts_with("STYLE")
            || line.starts_with("REGION")
        {
            continue;
        }
        if current.is_some() && (line.parse::<u64>().is_ok() || line.starts_with("Kind:")) {
            continue;
        }
        if current.is_none() && line.parse::<u64>().is_ok() {
            // SRT cue identifiers are not transcript content.
            continue;
        }
        if let Some((time, rest)) = take_leading_timestamp(line) {
            if let Some((old_start, old_end, content)) = current.take() {
                push_cue(&mut cues, Some(old_start), Some(old_end), content.join(" "));
            }
            if !rest.is_empty() {
                push_cue(&mut cues, Some(time), None, rest.to_owned());
            } else {
                pending.push((Some(time), None, Vec::<String>::new()));
            }
            continue;
        }
        if let Some((start, _, _)) = current.as_mut() {
            // Text inside a cue can continue across lines. Do not lose the caption.
            let _ = start;
            current.as_mut().unwrap().2.push(line.to_owned());
        } else if let Some((Some(_), _, content)) = pending.last_mut() {
            content.push(line.to_owned());
        } else if let Some(markdown_title) = line.strip_prefix("# ") {
            if title.is_none() {
                title = Some(markdown_title.trim().to_owned());
            }
        } else if !line.starts_with("## ") && !line.starts_with("---") {
            cues.push(parse_plain_line(line));
        }
    }
    if let Some((start, end, content)) = current {
        push_cue(&mut cues, Some(start), Some(end), content.join(" "));
    }
    for (start, end, content) in pending {
        if !content.is_empty() {
            push_cue(&mut cues, start, end, content.join(" "));
        }
    }
    cues.retain(|line| !line.text.trim().is_empty());
    if cues.is_empty() {
        return Err(invalid("No transcript lines were found in this file."));
    }
    Ok(ParsedTranscript { title, lines: cues })
}

/// Create and open a completed imported session. The source bytes are retained verbatim.
pub fn import_transcript(
    library_root: &Path,
    title: Option<&str>,
    source_name: &str,
    content: &str,
) -> io::Result<(PathBuf, super::Notebook)> {
    let parsed = parse_transcript(content)?;
    import_parsed_transcript(
        library_root,
        title,
        source_name,
        content,
        &parsed,
        ImportContext {
            provenance: json!({}),
            source_copy: Some(content.to_owned()),
            ..ImportContext::default()
        },
    )
}

/// Import one selected Granola export row; only its own row provenance is retained.
pub fn import_transcript_row(
    library_root: &Path,
    title: Option<&str>,
    source_name: &str,
    transcript: &str,
    notes: &str,
    provenance: Value,
    started_at_utc: Option<&str>,
) -> io::Result<(PathBuf, super::Notebook)> {
    if notes.len() > 5 * 1024 * 1024 {
        return Err(invalid("The imported notes exceed the 5 MB limit."));
    }
    let parsed = if transcript.trim().is_empty() {
        ParsedTranscript {
            title: None,
            lines: Vec::new(),
        }
    } else {
        parse_transcript(transcript)?
    };
    import_parsed_transcript(
        library_root,
        title,
        source_name,
        transcript,
        &parsed,
        ImportContext {
            notes: notes.to_owned(),
            provenance,
            source_copy: None,
            started_at_utc: started_at_utc.map(str::to_owned),
            ..ImportContext::default()
        },
    )
}

/// Save one selected local calendar event as a note-only context notebook.
pub fn import_note_context(
    library_root: &Path,
    title: &str,
    source_name: &str,
    notes: &str,
    provenance: Value,
    started_at_utc: Option<&str>,
    ended_at_utc: Option<&str>,
) -> io::Result<(PathBuf, super::Notebook)> {
    if title.trim().is_empty() || title.len() > 1000 || notes.len() > 5 * 1024 * 1024 {
        return Err(invalid(
            "The calendar event title or notes are empty or too large.",
        ));
    }
    let parsed = ParsedTranscript {
        title: Some(title.to_owned()),
        lines: Vec::new(),
    };
    import_parsed_transcript(
        library_root,
        Some(title),
        source_name,
        "",
        &parsed,
        ImportContext {
            notes: notes.to_owned(),
            provenance,
            source_copy: None,
            started_at_utc: started_at_utc.map(str::to_owned),
            ended_at_utc: ended_at_utc.map(str::to_owned),
        },
    )
}

fn import_parsed_transcript(
    library_root: &Path,
    title: Option<&str>,
    source_name: &str,
    content: &str,
    parsed: &ParsedTranscript,
    context: ImportContext,
) -> io::Result<(PathBuf, super::Notebook)> {
    let root = prepare_library_root(library_root)?;
    let sessions = root.join("sessions");
    ensure_real_dir(
        &sessions,
        "The recordings sessions path is not a real directory.",
    )?;
    let id = Uuid::new_v4().simple().to_string();
    let staging = Builder::new()
        .prefix(".transcript-import-")
        .tempdir_in(&root)?;
    let staged = staging.path().join(&id);
    write_import(
        &staged,
        &id,
        title.or(parsed.title.as_deref()),
        source_name,
        content,
        parsed,
        &context,
    )?;
    // Validate the completed staged session before its atomic publication.
    super::Notebook::open(&staged)?;
    let destination = sessions.join(&id);
    crate::rename_noclobber(&staged, &destination)?;
    let notebook = super::Notebook::open(&destination)?;
    Ok((destination, notebook))
}

fn write_import(
    path: &Path,
    id: &str,
    title: Option<&str>,
    source_name: &str,
    content: &str,
    parsed: &ParsedTranscript,
    context: &ImportContext,
) -> io::Result<()> {
    fs::create_dir(path)?;
    fs::create_dir(path.join("notebook"))?;
    let name = title
        .filter(|value| !value.trim().is_empty())
        .unwrap_or_else(|| {
            Path::new(source_name)
                .file_stem()
                .and_then(|value| value.to_str())
                .unwrap_or("Imported transcript")
        });
    let title = sanitize_title(name);
    let now = OffsetDateTime::now_utc()
        .format(&Rfc3339)
        .map_err(io::Error::other)?;
    let duration_ms = parsed
        .lines
        .iter()
        .filter_map(|line| line.end_ms.or(line.start_ms))
        .max()
        .unwrap_or(0);
    let session = json!({
        "schemaVersion": 4, "id": id, "app": "Manual", "origin": "transcript-import",
        "startedAtUtc": context.started_at_utc.as_deref().unwrap_or(&now),
        "endedAtUtc": context.ended_at_utc.as_deref().unwrap_or(&now), "utcOffsetMinutes": 0,
        "durationMs": duration_ms, "sources": [], "retainedAudioSources": [],
        "activeVersion": "v1", "versions": [], "language": "", "backend": "Imported transcript",
        "segmentCount": parsed.lines.len(), "recovered": false, "diarised": false
    });
    let metadata = json!({
        "schemaVersion": 2, "title": title, "description": format!("Imported from {}", Path::new(source_name).file_name().and_then(|name| name.to_str()).unwrap_or("pasted transcript")),
        "participants": [], "matterIds": [], "archived": false, "edited": false
    });
    write_new_json(&path.join("session.json"), &session)?;
    write_new_json(&path.join("meta.json"), &metadata)?;
    let mut transcript = String::new();
    for (seq, line) in parsed.lines.iter().enumerate() {
        let has_time = line.start_ms.is_some();
        let start = line.start_ms.unwrap_or(0);
        let end = line.end_ms.unwrap_or(start).max(start);
        let row = json!({"seq":seq,"kind":"Segment","source":"Imported","startMs":start,"endMs":end,
            "timingUnavailable":!has_time,"text":line.text,"speakerLabel":line.speaker});
        let mut bytes = serde_json::to_vec(&row).map_err(io::Error::other)?;
        bytes.push(b'\n');
        transcript.push_str(std::str::from_utf8(&bytes).map_err(io::Error::other)?);
    }
    write_new(&path.join("transcript.jsonl"), transcript.as_bytes())?;
    write_new_json(
        &path.join("notebook/notebook.json"),
        &json!({"schemaVersion":1,"notes":context.notes,"entries":[],"slides":[],"drafts":[]}),
    )?;
    let extension = Path::new(source_name)
        .extension()
        .and_then(|ext| ext.to_str())
        .filter(|ext| ext.len() <= 12 && ext.chars().all(|c| c.is_ascii_alphanumeric()))
        .unwrap_or("txt");
    let original_rel = context
        .source_copy
        .as_ref()
        .map(|_| format!("notebook/imported-source.{extension}"));
    if let (Some(original_rel), Some(source_copy)) = (&original_rel, &context.source_copy) {
        write_new(&path.join(original_rel), source_copy.as_bytes())?;
    }
    let mut provenance = context.provenance.clone();
    if !provenance.is_object() {
        return Err(invalid("Invalid import provenance."));
    }
    provenance["schemaVersion"] = json!(1);
    provenance["sourceName"] = json!(
        Path::new(source_name)
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("pasted transcript")
    );
    if let Some(original_rel) = &original_rel {
        provenance["sourceFile"] = json!(original_rel);
        provenance["sha256"] = json!(hex::encode(Sha256::digest(content.as_bytes())));
        provenance["format"] = json!(extension);
    }
    write_new_json(&path.join("notebook/import-provenance.json"), &provenance)?;
    let mut sealed_names = vec![
        "session.json",
        "meta.json",
        "transcript.jsonl",
        "notebook/import-provenance.json",
    ];
    if let Some(original_rel) = &original_rel {
        sealed_names.push(original_rel);
    }
    let files = sealed_names
        .iter()
        .map(|name| seal_entry(path, name))
        .collect::<io::Result<Vec<_>>>()?;
    write_new_json(
        &path.join("manifest.json"),
        &json!({"schemaVersion":1,"sessionId":id,"versionId":"v1","writtenAtUtc":now,"files":files}),
    )?;
    Ok(())
}

fn parse_structured(value: &Value) -> Option<Vec<ImportedLine>> {
    let mut found = Vec::new();
    fn collect_envelopes(value: &Value, out: &mut Vec<ImportedLine>) {
        match value {
            Value::Object(object) => {
                for (key, child) in object {
                    if matches!(
                        key.to_ascii_lowercase().as_str(),
                        "transcript" | "transcription" | "segments" | "utterances" | "captions"
                    ) {
                        collect_envelope(child, out);
                    } else if !matches!(
                        key.to_ascii_lowercase().as_str(),
                        "notes"
                            | "summary"
                            | "private_notes"
                            | "privatenotes"
                            | "enhanced_notes"
                            | "enhancednotes"
                    ) {
                        // Only inspect nested containers to locate explicitly named transcript envelopes.
                        if child.is_object() {
                            collect_envelopes(child, out);
                        }
                    }
                }
            }
            Value::Array(values) => {
                for value in values {
                    collect_envelopes(value, out);
                }
            }
            _ => {}
        }
    }

    fn collect_envelope(value: &Value, out: &mut Vec<ImportedLine>) {
        match value {
            Value::Array(values) => {
                for value in values {
                    collect_envelope(value, out);
                }
            }
            Value::Object(object) => {
                let text = [
                    "text",
                    "content",
                    "utterance",
                    "transcriptText",
                    "transcript_text",
                ]
                .iter()
                .find_map(|key| object.get(*key).and_then(Value::as_str));
                if let Some(text) = text.filter(|text| !text.trim().is_empty()) {
                    let start = number_field(
                        object,
                        &["startMs", "start_ms", "start", "startTime", "start_time"],
                    );
                    let end =
                        number_field(object, &["endMs", "end_ms", "end", "endTime", "end_time"]);
                    let speaker = [
                        "speakerName",
                        "speaker_name",
                        "speakerLabel",
                        "speaker_label",
                        "speaker",
                    ]
                    .iter()
                    .find_map(|key| object.get(*key).and_then(Value::as_str))
                    .filter(|value| !value.trim().is_empty())
                    .map(str::to_owned);
                    out.push(ImportedLine {
                        start_ms: start,
                        end_ms: end,
                        speaker,
                        text: text.to_owned(),
                    });
                } else {
                    for (key, child) in object {
                        if matches!(
                            key.to_ascii_lowercase().as_str(),
                            "segments" | "utterances" | "captions" | "items"
                        ) {
                            collect_envelope(child, out);
                        }
                    }
                }
            }
            Value::String(text) if !text.trim().is_empty() => out.push(ImportedLine {
                start_ms: None,
                end_ms: None,
                speaker: None,
                text: text.to_owned(),
            }),
            _ => {}
        }
    }

    collect_envelopes(value, &mut found);
    (!found.is_empty()).then_some(found)
}

fn structured_title(value: &Value) -> Option<String> {
    ["title", "name", "meeting_title"].iter().find_map(|key| {
        value
            .get(*key)
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty())
            .map(str::to_owned)
    })
}

fn number_field(object: &serde_json::Map<String, Value>, keys: &[&str]) -> Option<u64> {
    let (key, value) = keys
        .iter()
        .find_map(|key| object.get(*key).map(|value| (*key, value)))?;
    let number = match value {
        Value::Number(number) => number.as_f64()?,
        Value::String(text) => parse_timestamp(text).or_else(|| text.trim().parse::<f64>().ok())?,
        _ => return None,
    };
    // Explicit millisecond keys are literal; unqualified numbers in exports are seconds.
    let is_ms = key.to_ascii_lowercase().ends_with("ms");
    let has_clock_syntax = matches!(value, Value::String(text) if text.contains(':'));
    let result = if is_ms && !has_clock_syntax {
        number
    } else {
        number * 1000.0
    };
    (result.is_finite() && result >= 0.0 && result <= u64::MAX as f64)
        .then_some(result.round() as u64)
}

fn parse_cue_range(line: &str) -> Option<(u64, u64)> {
    let (left, right) = line.split_once("-->")?;
    Some((
        (parse_timestamp(left.trim())? * 1000.0).round() as u64,
        (parse_timestamp(right.split_whitespace().next()?)? * 1000.0).round() as u64,
    ))
}

fn take_leading_timestamp(line: &str) -> Option<(u64, &str)> {
    let candidate = line
        .trim_start_matches('[')
        .split_once(']')
        .map(|(time, rest)| (time, rest.trim()))
        .or_else(|| {
            let end = line.find(char::is_whitespace)?;
            let (time, rest) = line.split_at(end);
            Some((time, rest.trim()))
        })?;
    Some((
        (parse_timestamp(candidate.0)? * 1000.0).round() as u64,
        candidate.1.trim_start_matches([':', '-', ' ', '\t']),
    ))
}

fn parse_timestamp(value: &str) -> Option<f64> {
    let value = value.trim().trim_end_matches([']', ',']);
    let normalized = value.replace(',', ".");
    let parts: Vec<_> = normalized.split(':').collect();
    if !(2..=3).contains(&parts.len()) {
        return None;
    }
    let seconds = parts.last()?.parse::<f64>().ok()?;
    let minutes = parts.get(parts.len() - 2)?.parse::<f64>().ok()?;
    let hours = if parts.len() == 3 {
        parts[0].parse::<f64>().ok()?
    } else {
        0.0
    };
    if seconds >= 60.0 || minutes >= 60.0 || hours < 0.0 {
        return None;
    }
    Some(hours * 3600.0 + minutes * 60.0 + seconds)
}

fn parse_plain_line(line: &str) -> ImportedLine {
    if let Some((time, rest)) = take_leading_timestamp(line) {
        let (speaker, text) = split_speaker(rest);
        ImportedLine {
            start_ms: Some(time),
            end_ms: None,
            speaker,
            text,
        }
    } else {
        let (speaker, text) = split_speaker(line);
        ImportedLine {
            start_ms: None,
            end_ms: None,
            speaker,
            text,
        }
    }
}

fn push_cue(out: &mut Vec<ImportedLine>, start: Option<u64>, end: Option<u64>, text: String) {
    let (speaker, text) = split_speaker(text.trim());
    out.push(ImportedLine {
        start_ms: start,
        end_ms: end,
        speaker,
        text,
    });
}

fn split_speaker(text: &str) -> (Option<String>, String) {
    if let Some(after) = text.strip_prefix("<v ")
        && let Some((speaker, rest)) = after.split_once('>')
        && let Some(rest) = rest.strip_suffix("</v>")
    {
        return (Some(speaker.trim().to_owned()), rest.trim().to_owned());
    }
    let Some((candidate, rest)) = text.split_once(':') else {
        return (None, text.to_owned());
    };
    let candidate = candidate.trim().trim_matches('*').trim();
    if candidate.is_empty()
        || candidate.len() > 80
        || candidate.contains(['.', '/', '\\'])
        || candidate.split_whitespace().count() > 8
    {
        return (None, text.to_owned());
    }
    (Some(candidate.to_owned()), rest.trim().to_owned())
}

fn prepare_library_root(root: &Path) -> io::Result<PathBuf> {
    fs::create_dir_all(root)?;
    let metadata = fs::symlink_metadata(root)?;
    if !metadata.file_type().is_dir() {
        return Err(invalid(
            "The destination must be a local recordings library.",
        ));
    }
    let root = root.canonicalize()?;
    if entry_exists(&root.join("library-id"))? || entry_exists(&root.join("session.json"))? {
        return Err(invalid(
            "The destination must be a local recordings library folder.",
        ));
    }
    Ok(root)
}

fn ensure_real_dir(path: &Path, message: &str) -> io::Result<()> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.file_type().is_dir() => Ok(()),
        Ok(_) => Err(invalid(message)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => fs::create_dir(path),
        Err(error) => Err(error),
    }
}

fn sanitize_title(title: &str) -> String {
    let clean = title
        .chars()
        .filter(|ch| !ch.is_control())
        .collect::<String>()
        .trim()
        .to_owned();
    clean
        .chars()
        .take(180)
        .collect::<String>()
        .trim()
        .to_owned()
        .if_empty("Imported transcript")
}

trait EmptyFallback {
    fn if_empty(self, fallback: &str) -> String;
}
impl EmptyFallback for String {
    fn if_empty(self, fallback: &str) -> String {
        if self.is_empty() {
            fallback.to_owned()
        } else {
            self
        }
    }
}

fn write_new_json(path: &Path, value: &Value) -> io::Result<()> {
    let bytes = serde_json::to_vec_pretty(value).map_err(io::Error::other)?;
    write_new(path, &bytes)
}
fn write_new(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let mut file = OpenOptions::new().write(true).create_new(true).open(path)?;
    file.write_all(bytes)?;
    file.sync_all()
}
fn seal_entry(root: &Path, name: &str) -> io::Result<Value> {
    let bytes = fs::read(root.join(name))?;
    Ok(json!({"name":name,"sha256":hex::encode(Sha256::digest(&bytes)),"sizeBytes":bytes.len()}))
}

fn entry_exists(path: &Path) -> io::Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error),
    }
}
fn invalid(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Notebook;

    #[test]
    fn parses_srt_and_preserves_cue_times_and_speakers() {
        let parsed=parse_transcript("1\n00:00:01,250 --> 00:00:02,500\nAlice: Hello there.\n\n2\n00:00:03,000 --> 00:00:04,000\nBob: Hi.\n").unwrap();
        assert_eq!(
            parsed.lines,
            vec![
                ImportedLine {
                    start_ms: Some(1250),
                    end_ms: Some(2500),
                    speaker: Some("Alice".into()),
                    text: "Hello there.".into()
                },
                ImportedLine {
                    start_ms: Some(3000),
                    end_ms: Some(4000),
                    speaker: Some("Bob".into()),
                    text: "Hi.".into()
                }
            ]
        );
    }

    #[test]
    fn parses_vtt_and_unstructured_lines_without_fabricating_times() {
        let parsed = parse_transcript(
            "WEBVTT\n\n00:00:02.125 --> 00:00:03.500\n<v Alice>Hello</v>\n\nBob: no time\n",
        )
        .unwrap();
        assert_eq!(parsed.lines[0].start_ms, Some(2125));
        assert_eq!(parsed.lines[1].start_ms, None);
        assert_eq!(parsed.lines[1].speaker.as_deref(), Some("Bob"));
    }

    #[test]
    fn parses_markdown_export_title_and_timestamped_transcript() {
        let parsed = parse_transcript(
            "# Product sync\n\n## Transcript\n\n[00:02:03] Ada: We agreed to ship Friday.\n",
        )
        .unwrap();
        assert_eq!(parsed.title.as_deref(), Some("Product sync"));
        assert_eq!(parsed.lines[0].start_ms, Some(123_000));
        assert_eq!(parsed.lines[0].speaker.as_deref(), Some("Ada"));
    }

    #[test]
    fn accepts_structured_segments_and_keeps_source_copy() {
        let temp = tempfile::tempdir().unwrap();
        let source = r#"{"title":"Imported sync","transcript":[{"start":1.25,"end":2.0,"speaker":"Ada","text":"Hello"},{"speaker":"Lin","text":"Un-timed"}]}"#;
        let parsed = parse_transcript(source).unwrap();
        assert_eq!(parsed.lines[0].start_ms, Some(1250));
        assert_eq!(parsed.lines[1].speaker.as_deref(), Some("Lin"));
        let (path, book) = import_transcript(temp.path(), None, "granola.json", source).unwrap();
        assert_eq!(book.transcript.len(), 2);
        assert_eq!(
            book.transcript
                .iter()
                .find(|row| row.text == "Hello")
                .unwrap()
                .label,
            "Ada"
        );
        let untimed = book
            .transcript
            .iter()
            .find(|row| row.timing_unavailable)
            .unwrap();
        assert!(!untimed.marker);
        assert_eq!(untimed.label, "Lin");
        assert!(untimed.text.contains("Un-timed"));
        let searchable = super::super::search::SearchSession::from(&book);
        assert!(super::super::search::first_hit(&searchable, "Un-timed").is_some());
        assert_eq!(
            fs::read(path.join("notebook/imported-source.json")).unwrap(),
            source.as_bytes()
        );
        assert!(book.audio.is_empty());
        assert_eq!(Notebook::discover(temp.path()).unwrap().len(), 1);
        let seal = super::super::verify_integrity(&path, &book.id, "v1")
            .unwrap()
            .unwrap();
        assert!(seal.changed.is_empty());
        assert!(seal.missing.is_empty());
    }

    #[test]
    fn edited_import_notes_can_be_backed_up_with_a_legacy_seal() {
        let temp = tempfile::tempdir().unwrap();
        let (path, _) =
            import_transcript(temp.path(), None, "review.txt", "Synthetic notes.").unwrap();
        let manifest_path = path.join("manifest.json");
        let mut manifest: Value = crate::read_json(&manifest_path).unwrap();
        let entries = manifest["files"].as_array_mut().unwrap();
        assert!(
            entries
                .iter()
                .all(|entry| entry["name"] != "notebook/notebook.json")
        );
        entries.push(seal_entry(&path, "notebook/notebook.json").unwrap());
        fs::write(manifest_path, serde_json::to_vec(&manifest).unwrap()).unwrap();

        Notebook::save_notes(&path, "", "Reviewed this import.").unwrap();
        crate::backup::export_backup(&path, &temp.path().join("notes.zip")).unwrap();
        fs::write(path.join("notebook/imported-source.txt"), "altered source").unwrap();
        assert!(crate::backup::export_backup(&path, &temp.path().join("altered.zip")).is_err());
    }

    #[test]
    fn structured_import_reads_transcript_envelopes_and_rejects_unknown_json() {
        let value = r#"{"title":"Call","summary":{"text":"private summary"},"notes":{"text":"private notes"},"transcript":{"segments":[{"text":"public utterance","startMs":900}]}}"#;
        let parsed = parse_transcript(value).unwrap();
        assert_eq!(parsed.lines.len(), 1);
        assert_eq!(parsed.lines[0].text, "public utterance");
        assert!(parse_transcript(r#"{"title":"Call","notes":{"text":"private notes"}}"#).is_err());
    }

    #[test]
    fn malformed_input_and_existing_publish_targets_are_left_untouched() {
        let temp = tempfile::tempdir().unwrap();
        assert!(parse_transcript(" \n").is_err());
        let root = temp.path();
        fs::create_dir_all(root.join("sessions")).unwrap();
        assert!(import_transcript(root, None, "x.srt", "\0").is_err());
        assert!(Notebook::discover(root).unwrap().is_empty());

        let stage = root.join("stage");
        let target = root.join("target");
        fs::create_dir(&stage).unwrap();
        fs::write(stage.join("payload"), b"new").unwrap();
        fs::create_dir(&target).unwrap();
        fs::write(target.join("payload"), b"existing").unwrap();
        assert_eq!(
            crate::rename_noclobber(&stage, &target).unwrap_err().kind(),
            io::ErrorKind::AlreadyExists
        );
        assert_eq!(fs::read(target.join("payload")).unwrap(), b"existing");
        assert_eq!(fs::read(stage.join("payload")).unwrap(), b"new");

        let before = Notebook::discover(root).unwrap().len();
        assert!(import_transcript(root, None, "x.srt", "\0").is_err());
        assert_eq!(Notebook::discover(root).unwrap().len(), before);
    }
}
