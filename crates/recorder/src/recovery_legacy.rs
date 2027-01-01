//! Recovery for unfinished sessions in the original session format.
//!
//! This deliberately lives beside the Rust recorder rather than changing the notebook reader:
//! recovery is a one-way startup operation over the legacy session format. The original JSONL
//! bytes are retained and recovery markers are appended, so retries can finish projections and
//! seals without rewriting transcript evidence.

use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File, OpenOptions},
    io::{self, Read, Seek, Write},
    path::{Path, PathBuf},
};
use time::{OffsetDateTime, UtcOffset, format_description::well_known::Rfc3339};

const RECOVERED: &str = "recovered session";
const MALFORMED_TAIL: &str =
    "recovered session: {count} malformed transcript line(s) were preserved";
const MAX_AUDIO_TAIL: &str = "recovered session: retained audio runs to {audio} but the transcript stops at {transcript} - the remainder was never transcribed; use Re-transcribe to recover it";

/// Recover a single direct child of a normal `sessions` directory.
///
/// `Ok(false)` means the session is not an eligible recovery candidate or a concurrent writer
/// owns it. Malformed candidates return `InvalidData`; callers should continue scanning siblings.
pub(crate) fn recover_legacy_session(session_dir: &Path) -> io::Result<bool> {
    let session_dir = match normal_session_dir(session_dir) {
        Ok(path) => path,
        Err(error) if error.kind() == io::ErrorKind::InvalidInput => return Ok(false),
        Err(error) => return Err(error),
    };

    let session_path = session_dir.join("session.json");
    let original_session = match fs::read(&session_path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(error),
    };
    let mut session: Value = serde_json::from_slice(&original_session)
        .map_err(|error| invalid(&format!("Invalid session metadata: {error}")))?;
    if !(1..=4).contains(&session["schemaVersion"].as_u64().unwrap_or(0)) {
        return Err(invalid("Unsupported session schema."));
    }
    let id = string(&session, "id")?.to_owned();
    if !portable_component(&id)
        || session_dir.file_name().and_then(|value| value.to_str()) != Some(id.as_str())
        || session["endedAtUtc"]
            .as_str()
            .is_some_and(|value| !value.is_empty())
    {
        return Ok(false);
    }
    let lease = match sonafolio_notebook::try_lock_session(&session_dir) {
        Ok(lease) => lease,
        Err(error) if error.kind() == io::ErrorKind::WouldBlock => return Ok(false),
        Err(error) => return Err(error),
    };
    // Recheck the descriptor after taking the Rust edit lease. This also handles a finalize racing
    // the initial read without creating a second end state.
    if fs::read(&session_path)? != original_session {
        return Ok(false);
    }
    let started = session["startedAtUtc"]
        .as_str()
        .and_then(|value| OffsetDateTime::parse(value, &Rfc3339).ok())
        .ok_or_else(|| invalid("Unfinished session has no valid start time."))?;
    let active_version = session["activeVersion"].as_str().unwrap_or("v1").to_owned();
    if !portable_component(&active_version) {
        return Err(invalid("Invalid active transcript version."));
    }

    // On Windows a no-write read handle conflicts with the .NET Flake/WAV capture handle even
    // while capture is paused, while still allowing our own read-only probes. Transcript append handles are short lived, so when no retained
    // files exist also check the known app process. This protects retention=never sessions.
    let audio_files = audio_candidates(&session_dir)?;
    let audio_stamps = audio_files
        .iter()
        .map(|(_, path)| file_stamp(path))
        .collect::<io::Result<Vec<_>>>()?;
    #[cfg(windows)]
    let _capture_handles = match exclusive_capture_handles(&audio_files) {
        Ok(handles) => handles,
        Err(error) if error.kind() == io::ErrorKind::WouldBlock => return Ok(false),
        Err(error) => return Err(error),
    };
    #[cfg(windows)]
    if audio_files.is_empty()
        && windows_process_running("sonafolio-desktop.exe", Some(std::process::id()))?
    {
        return Ok(false);
    }
    #[cfg(windows)]
    let audio_durations = audio_files
        .iter()
        .zip(&_capture_handles)
        .map(|((_, path), handle)| duration_ms_from_file(path, handle.try_clone().ok()?))
        .collect::<Vec<_>>();

    let transcript_path = session_dir.join("transcript.jsonl");
    let transcript_before = match fs::read(&transcript_path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == io::ErrorKind::NotFound => Vec::new(),
        Err(error) => return Err(error),
    };
    let (parsed, malformed_before) = parse_lines(&transcript_before);
    let last_end_ms = parsed.iter().map(|line| line.end_ms).max().unwrap_or(0);
    let next_seq = if parsed.is_empty() {
        0
    } else {
        parsed
            .iter()
            .map(|line| line.seq)
            .max()
            .unwrap_or(0)
            .checked_add(1)
            .filter(|value| *value <= i32::MAX as u64)
            .ok_or_else(|| invalid("Transcript sequence is out of range."))?
    };

    // Per-source duration is sample based; both legs share the same session clock, so use MAX,
    // never SUM. A bad/truncated leg contributes unknown duration but remains retained if present.
    let mut audio_ms = 0u64;
    let mut retained = string_array(&session["retainedAudioSources"]);
    for (index, (source, path)) in audio_files.iter().enumerate() {
        #[cfg(not(windows))]
        let _ = index;
        #[cfg(windows)]
        let _ = path;
        if !retained.iter().any(|existing| existing == source) {
            retained.push((*source).to_owned());
        }
        #[cfg(windows)]
        let duration = audio_durations[index];
        #[cfg(not(windows))]
        let duration = duration_ms(path);
        if let Some(duration) = duration {
            audio_ms = audio_ms.max(duration);
        }
    }
    let duration_ms = last_end_ms.max(audio_ms);
    let audio_tail = audio_ms > last_end_ms;
    let tail_marker = audio_tail.then(|| {
        MAX_AUDIO_TAIL
            .replace("{audio}", &hms(audio_ms))
            .replace("{transcript}", &hms(last_end_ms))
    });

    // Avoid duplicate markers after a crash between JSONL append and the remaining recovery
    // writes. Existing bytes (including unknown fields and a torn tail) are never rewritten.
    let mut additions = Vec::new();
    if !parsed
        .iter()
        .any(|line| line.kind == "marker" && line.text == RECOVERED)
    {
        additions.push(marker(next_seq, last_end_ms, RECOVERED));
    }
    if malformed_before > 0 {
        let text = MALFORMED_TAIL.replace("{count}", &malformed_before.to_string());
        if !parsed
            .iter()
            .any(|line| line.kind == "marker" && line.text == text)
        {
            additions.push(marker(
                next_seq
                    .checked_add(additions.len() as u64)
                    .filter(|value| *value <= i32::MAX as u64)
                    .ok_or_else(|| invalid("Transcript sequence is out of range."))?,
                last_end_ms,
                &text,
            ));
        }
    }
    let already_has_tail = tail_marker.as_ref().is_some_and(|text| {
        parsed
            .iter()
            .any(|line| line.kind == "marker" && &line.text == text)
    });
    if let Some(text) = &tail_marker
        && !already_has_tail
    {
        additions.push(marker(
            next_seq
                .checked_add(additions.len() as u64)
                .filter(|value| *value <= i32::MAX as u64)
                .ok_or_else(|| invalid("Transcript sequence is out of range."))?,
            last_end_ms,
            text,
        ));
    }

    // Cross-check the legacy writer before touching anything. Rust leases coordinate Rust
    // editors; this snapshot check catches an active .NET transcript writer on Unix-like mounts.
    ensure_unchanged(&session_path, &original_session)?;
    ensure_unchanged(&transcript_path, &transcript_before)?;
    if !additions.is_empty() {
        let mut output = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&transcript_path)?;
        if !transcript_before.is_empty() && !transcript_before.ends_with(b"\n") {
            output.write_all(b"\n")?;
        }
        for line in additions {
            serde_json::to_writer(&mut output, &line).map_err(io::Error::other)?;
            output.write_all(b"\n")?;
        }
        output.sync_all()?;
    }
    let recovered_transcript = fs::read(&transcript_path)?;

    let (lines, _) = parse_lines(&recovered_transcript);
    let segment_count = lines.iter().filter(|line| line.kind == "segment").count();
    let marker_count = lines.iter().filter(|line| line.kind == "marker").count();
    session["recovered"] = json!(true);
    session["durationMs"] = json!(duration_ms);
    let duration_i64 =
        i64::try_from(duration_ms).map_err(|_| invalid("Recovered duration is out of range."))?;
    // Preserve the familiar .NET RFC3339 representation instead of serializing OffsetDateTime's
    // debug/display form; the instant is UTC because startedAtUtc is an RFC3339 instant.
    let ended = started
        .checked_add(time::Duration::milliseconds(duration_i64))
        .ok_or_else(|| invalid("Recovered end time is out of range."))?;
    session["endedAtUtc"] = json!(ended.format(&Rfc3339).map_err(io::Error::other)?);
    session["segmentCount"] = json!(segment_count);
    session["markerCount"] = json!(marker_count);
    // .NET's enum list has a canonical Local-then-Remote order. Ignore unknown values from a
    // future writer rather than inventing enum members in a recovery update.
    let has_local = retained.iter().any(|source| source == "Local")
        || audio_files.iter().any(|(source, _)| *source == "Local");
    let has_remote = retained.iter().any(|source| source == "Remote")
        || audio_files.iter().any(|(source, _)| *source == "Remote");
    session["retainedAudioSources"] = json!(
        [has_local.then_some("Local"), has_remote.then_some("Remote")]
            .into_iter()
            .flatten()
            .collect::<Vec<_>>()
    );

    let updated_session = serde_json::to_vec_pretty(&session).map_err(io::Error::other)?;

    // Prepare all cached projections before the ended flag is committed. A failed operation can
    // safely be retried: the transcript markers are detected above and output files are replaced.
    let book = sonafolio_notebook::Notebook::project_pending_session(
        &session_dir,
        &active_version,
        &updated_session,
    )?;
    let staged_projections = stage_projections(&session_dir, &active_version, &book, &session)?;
    for projection in staged_projections {
        projection
            .temporary
            .persist(projection.path)
            .map_err(|error| error.error)?;
    }

    let staged_session = stage_bytes(&session_path, &updated_session)?;
    let session_modified = modified_utc(&staged_session.as_file().metadata()?)?;

    // Rebuild every existing version seal while the descriptor still says unfinished. Existing
    // audio claims remain untouched; only previously-unsealed readable legs are hashed here.
    refresh_legacy_manifests(
        &session_dir,
        &id,
        &session,
        &updated_session,
        &session_modified,
    )?;

    ensure_unchanged(&session_path, &original_session)?;
    ensure_unchanged(&transcript_path, &recovered_transcript)?;
    for (index, (_, path)) in audio_files.iter().enumerate() {
        if file_stamp(path)? != audio_stamps[index] {
            return Err(io::Error::new(
                io::ErrorKind::WouldBlock,
                "Retained audio changed during recovery.",
            ));
        }
    }
    staged_session
        .persist(&session_path)
        .map_err(|error| error.error)?;
    drop(lease);
    Ok(true)
}

#[derive(Clone)]
struct ParsedLine {
    seq: u64,
    kind: String,
    end_ms: u64,
    text: String,
}

fn parse_lines(bytes: &[u8]) -> (Vec<ParsedLine>, usize) {
    let mut result = Vec::new();
    let mut malformed = 0;
    for raw in bytes
        .split(|byte| *byte == b'\n')
        .map(|line| line.strip_suffix(b"\r").unwrap_or(line))
    {
        if raw.iter().all(u8::is_ascii_whitespace) {
            continue;
        }
        let Ok(value) = serde_json::from_slice::<Value>(raw) else {
            malformed += 1;
            continue;
        };
        let Some(seq) = value["seq"]
            .as_u64()
            .filter(|value| *value <= i32::MAX as u64)
        else {
            malformed += 1;
            continue;
        };
        let Some(start) = value["startMs"]
            .as_u64()
            .filter(|value| *value <= i64::MAX as u64)
        else {
            malformed += 1;
            continue;
        };
        let end = match value.get("endMs") {
            None | Some(Value::Null) => start,
            Some(value) => match value.as_u64().filter(|value| *value <= i64::MAX as u64) {
                Some(end) => end,
                None => {
                    malformed += 1;
                    continue;
                }
            },
        };
        let kind = value["kind"].as_str().unwrap_or("segment").to_owned();
        result.push(ParsedLine {
            seq,
            kind,
            end_ms: end.max(start),
            text: value["text"].as_str().unwrap_or_default().to_owned(),
        });
    }
    (result, malformed)
}

fn marker(seq: u64, at_ms: u64, text: &str) -> Value {
    json!({"seq":seq,"kind":"marker","source":"System","startMs":at_ms,"endMs":at_ms,"text":text})
}

fn audio_candidates(session: &Path) -> io::Result<Vec<(&'static str, PathBuf)>> {
    let mut paths = Vec::new();
    for (name, stem) in [("Local", "local"), ("Remote", "remote")] {
        for extension in ["flac", "wav"] {
            let path = session.join(format!("{stem}.{extension}"));
            match fs::symlink_metadata(&path) {
                Ok(metadata) if metadata.file_type().is_file() => {
                    paths.push((name, path));
                    break;
                }
                Ok(_) => return Err(invalid("Retained audio path is not a regular file.")),
                Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
                Err(error) => return Err(error),
            }
        }
    }
    Ok(paths)
}

fn duration_ms(path: &Path) -> Option<u64> {
    duration_ms_from_file(path, shared_read(path).ok()?)
}

fn duration_ms_from_file(path: &Path, file: File) -> Option<u64> {
    match path.extension()?.to_str()?.to_ascii_lowercase().as_str() {
        "wav" => {
            let reader = hound::WavReader::new(file).ok()?;
            let spec = reader.spec();
            if spec.channels != 1 || spec.sample_rate != 16_000 {
                return None;
            }
            Some(u64::from(reader.duration()) * 1_000 / u64::from(spec.sample_rate))
        }
        "flac" => flac_duration_ms(file),
        _ => None,
    }
}

// Read only bounded FLAC metadata. Do not initialize a decoder on a crash-truncated file: older
// .NET FlakeReader versions can spin forever on two incomplete metadata-block shapes.
fn flac_duration_ms(mut input: File) -> Option<u64> {
    let length = input.metadata().ok()?.len();
    if length < 42 {
        return None;
    }
    let mut magic = [0; 4];
    input.read_exact(&mut magic).ok()?;
    if &magic != b"fLaC" {
        return None;
    }
    let mut position = 4u64;
    let mut stream = None;
    loop {
        if position.saturating_add(4) > length {
            return None;
        }
        input.seek(std::io::SeekFrom::Start(position)).ok()?;
        let mut header = [0; 4];
        input.read_exact(&mut header).ok()?;
        let last = header[0] & 0x80 != 0;
        let block_type = header[0] & 0x7f;
        let size =
            (u64::from(header[1]) << 16) | (u64::from(header[2]) << 8) | u64::from(header[3]);
        let body = position + 4;
        let end = body.checked_add(size)?;
        if block_type == 0 {
            if size != 34 || end > length {
                return None;
            }
            input.seek(std::io::SeekFrom::Start(body)).ok()?;
            let mut info = [0; 34];
            input.read_exact(&mut info).ok()?;
            let packed = u64::from_be_bytes(info[10..18].try_into().ok()?);
            let rate = packed >> 44;
            let channels = ((packed >> 41) & 7) + 1;
            let bits = ((packed >> 36) & 31) + 1;
            let samples = packed & ((1u64 << 36) - 1);
            if rate != 16_000 || channels != 1 || bits != 16 || samples == 0 {
                return None;
            }
            stream = Some((samples, rate));
        }
        if last {
            break;
        }
        if end == length {
            return None;
        }
        // A body truncated after the STREAMINFO block is safe: STREAMINFO carries total samples.
        if end > length {
            break;
        }
        position = end;
    }
    let (samples, rate) = stream?;
    Some(samples.saturating_mul(1_000) / rate)
}

fn shared_read(path: &Path) -> io::Result<File> {
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        options.share_mode(0x0000_0001 | 0x0000_0002 | 0x0000_0004);
    }
    options.open(path)
}

#[cfg(windows)]
fn exclusive_capture_handles(paths: &[(&str, PathBuf)]) -> io::Result<Vec<File>> {
    use std::os::windows::fs::OpenOptionsExt;
    let mut handles = Vec::with_capacity(paths.len());
    for (_, path) in paths {
        // Permit our nested readers and deletion, but do not share writes. A .NET recorder's
        // continuous write handle therefore prevents recovery even while its capture is paused.
        match OpenOptions::new()
            .read(true)
            .share_mode(0x0000_0001 | 0x0000_0004)
            .open(path)
        {
            Ok(file) => handles.push(file),
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::PermissionDenied | io::ErrorKind::WouldBlock
                ) || matches!(error.raw_os_error(), Some(32 | 33)) =>
            {
                return Err(io::Error::new(
                    io::ErrorKind::WouldBlock,
                    "A legacy recording is still open.",
                ));
            }
            Err(error) => return Err(error),
        }
    }
    Ok(handles)
}

#[cfg(windows)]
pub(crate) fn windows_process_running(
    executable: &str,
    except_pid: Option<u32>,
) -> io::Result<bool> {
    use std::os::windows::process::CommandExt;
    if executable.is_empty()
        || executable
            .chars()
            .any(|value| matches!(value, '/' | '\\' | '"' | ',' | '\n' | '\r'))
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Invalid process image name.",
        ));
    }
    let output = std::process::Command::new("tasklist")
        .args([
            "/FI",
            &format!("IMAGENAME eq {executable}"),
            "/FO",
            "CSV",
            "/NH",
        ])
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .creation_flags(0x0800_0000)
        .output()?;
    if !output.status.success() {
        return Err(io::Error::new(
            io::ErrorKind::WouldBlock,
            "Could not check for a running legacy recorder.",
        ));
    }
    let listing = String::from_utf8_lossy(&output.stdout);
    Ok(listing.lines().any(|line| {
        let mut fields = line.split(',');
        let image = fields.next().unwrap_or_default().trim().trim_matches('"');
        let pid = fields
            .next()
            .unwrap_or_default()
            .trim()
            .trim_matches('"')
            .parse::<u32>()
            .ok();
        image.eq_ignore_ascii_case(executable)
            && except_pid.is_none_or(|except| pid != Some(except))
    }))
}

fn normal_session_dir(path: &Path) -> io::Result<PathBuf> {
    let canonical = path.canonicalize()?;
    if canonical.file_name().is_none_or(|name| {
        let name = name.to_string_lossy();
        name.starts_with('.') || !portable_component(&name)
    }) || canonical
        .parent()
        .and_then(Path::file_name)
        .and_then(|name| name.to_str())
        != Some("sessions")
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Not a direct session folder.",
        ));
    }
    Ok(canonical)
}

fn ensure_unchanged(path: &Path, before: &[u8]) -> io::Result<()> {
    match fs::read(path) {
        Ok(after) if after == before => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::NotFound && before.is_empty() => Ok(()),
        Ok(_) => Err(io::Error::new(
            io::ErrorKind::WouldBlock,
            "The session changed during recovery.",
        )),
        Err(error) => Err(error),
    }
}

fn file_stamp(path: &Path) -> io::Result<(u64, std::time::SystemTime)> {
    let metadata = fs::metadata(path)?;
    Ok((metadata.len(), metadata.modified()?))
}

fn stage_bytes(path: &Path, bytes: &[u8]) -> io::Result<tempfile::NamedTempFile> {
    let parent = path
        .parent()
        .ok_or_else(|| invalid("Missing session folder."))?;
    let mut temp = tempfile::NamedTempFile::new_in(parent)?;
    temp.write_all(bytes)?;
    temp.as_file().sync_all()?;
    Ok(temp)
}

struct StagedProjection {
    path: PathBuf,
    temporary: tempfile::NamedTempFile,
}

fn stage_projections(
    session: &Path,
    version: &str,
    book: &sonafolio_notebook::Notebook,
    candidate_session: &Value,
) -> io::Result<Vec<StagedProjection>> {
    let mut result = Vec::new();
    let projection_dir = if version == "v1" {
        session.to_owned()
    } else {
        session.join("versions").join(version)
    };
    fs::create_dir_all(&projection_dir)?;
    let scratch = tempfile::tempdir()?;
    for (name, format) in [
        ("transcript.md", sonafolio_notebook::ExportFormat::Markdown),
        ("transcript.txt", sonafolio_notebook::ExportFormat::Text),
    ] {
        let exported = scratch.path().join(name);
        book.export(&exported, format)?;
        let temporary = stage_bytes(&projection_dir.join(name), &fs::read(exported)?)?;
        result.push(StagedProjection {
            path: projection_dir.join(name),
            temporary,
        });
    }
    let metadata: Value =
        serde_json::from_slice(&fs::read(session.join("meta.json"))?).map_err(io::Error::other)?;
    let mut session_text = tempfile::NamedTempFile::new_in(session)?;
    let matters = if book.matter_ids.is_empty() {
        "(none)".to_owned()
    } else {
        book.matter_ids.join(", ")
    };
    let participants = if book.participants.is_empty() {
        "(none)".to_owned()
    } else {
        book.participants
            .iter()
            .map(|person| {
                if person.name.trim().is_empty() {
                    format!("{} ({})", person.side, person.id)
                } else {
                    person.name.clone()
                }
            })
            .collect::<Vec<_>>()
            .join(", ")
    };
    writeln!(session_text, "{}\n", book.title)?;
    writeln!(session_text, "Matter(s): {matters}")?;
    writeln!(session_text, "Participants: {participants}")?;
    writeln!(
        session_text,
        "Date: {}",
        date_line(
            candidate_session,
            candidate_session["durationMs"]
                .as_u64()
                .unwrap_or(book.duration_ms),
        )
    )?;
    writeln!(
        session_text,
        "Medium: {}",
        metadata["medium"].as_str().unwrap_or("Other")
    )?;
    writeln!(
        session_text,
        "Description: {}",
        if metadata["description"]
            .as_str()
            .unwrap_or_default()
            .is_empty()
        {
            "(none)"
        } else {
            metadata["description"].as_str().unwrap_or_default()
        }
    )?;
    writeln!(session_text, "Summary: (none)")?;
    session_text.as_file().sync_all()?;
    result.push(StagedProjection {
        path: session.join("session.txt"),
        temporary: session_text,
    });
    Ok(result)
}

fn date_line(session: &Value, duration_ms: u64) -> String {
    let started = session["startedAtUtc"]
        .as_str()
        .and_then(|value| OffsetDateTime::parse(value, &Rfc3339).ok());
    let minutes_offset = session["utcOffsetMinutes"].as_i64().unwrap_or(0);
    let offset = i32::try_from(minutes_offset)
        .ok()
        .and_then(|value| value.checked_mul(60))
        .and_then(|seconds| UtcOffset::from_whole_seconds(seconds).ok())
        .unwrap_or(UtcOffset::UTC);
    let Some(started) = started.map(|value| value.to_offset(offset)) else {
        return "(unknown)".into();
    };
    let start = format!(
        "{:04}-{:02}-{:02} {:02}:{:02}",
        started.year(),
        started.month() as u8,
        started.day(),
        started.hour(),
        started.minute()
    );
    let rounded = (duration_ms.saturating_add(30_000)) / 60_000;
    let ended = session["endedAtUtc"]
        .as_str()
        .and_then(|value| OffsetDateTime::parse(value, &Rfc3339).ok())
        .map(|value| value.to_offset(offset));
    ended
        .map(|end| {
            format!(
                "{start} - {:02}:{:02} ({rounded} min)",
                end.hour(),
                end.minute()
            )
        })
        .unwrap_or_else(|| format!("{start} ({rounded} min)"))
}

fn refresh_legacy_manifests(
    session_dir: &Path,
    id: &str,
    session: &Value,
    updated_session: &[u8],
    session_modified: &str,
) -> io::Result<()> {
    let mut versions = vec!["v1".to_owned()];
    if let Some(entries) = session["versions"].as_array() {
        for item in entries {
            if let Some(version) = item["id"]
                .as_str()
                .filter(|value| portable_component(value))
                && !versions.iter().any(|existing| existing == version)
            {
                versions.push(version.to_owned());
            }
        }
    }
    let mut root_manifest = read_manifest(session_dir, "v1")?;
    for version in versions {
        let path = manifest_path(session_dir, &version);
        let previous = read_manifest(session_dir, &version)?;
        let inherited_audio = {
            let source_root = if version == "v1" {
                previous.as_ref()
            } else {
                root_manifest.as_ref()
            };
            source_root
                .and_then(|root| root["files"].as_array())
                .into_iter()
                .flatten()
                .filter_map(|entry| {
                    let name = entry["name"].as_str()?;
                    if matches!(
                        name,
                        "local.flac" | "local.wav" | "remote.flac" | "remote.wav"
                    ) {
                        Some((name.to_owned(), entry.clone()))
                    } else {
                        None
                    }
                })
                .collect::<Vec<_>>()
        };
        let mut manifest = previous.unwrap_or_else(|| json!({"schemaVersion":1,"sessionId":id,"versionId":version,"files":[],"insertedLines":[]}));
        if manifest["schemaVersion"] != 1
            || manifest["sessionId"].as_str() != Some(id)
            || manifest["versionId"].as_str() != Some(version.as_str())
            || !manifest["files"].is_array()
        {
            return Err(invalid("Invalid session integrity seal."));
        }
        manifest["insertedLines"] = inserted_lines(session_dir, &version)?;
        let version_dir = if version == "v1" {
            PathBuf::new()
        } else {
            PathBuf::from("versions").join(&version)
        };
        let targets = vec![
            PathBuf::from("session.json"),
            PathBuf::from("meta.json"),
            version_dir.join("transcript.jsonl"),
            version_dir.join("edits.json"),
            version_dir.join("speakers.json"),
        ];
        let files = manifest["files"].as_array_mut().expect("validated above");
        for (name, entry) in inherited_audio {
            if !files
                .iter()
                .any(|existing| existing["name"].as_str() == Some(name.as_str()))
            {
                files.push(entry);
            }
        }
        for relative in targets {
            let absolute = session_dir.join(&relative);
            if !absolute.is_file() {
                continue;
            }
            let bytes = if relative == Path::new("session.json") {
                updated_session.to_vec()
            } else {
                fs::read(&absolute)?
            };
            let metadata = fs::metadata(&absolute)?;
            let name = relative.to_string_lossy().replace('\\', "/");
            let modified = if relative == Path::new("session.json") {
                session_modified.to_owned()
            } else {
                modified_utc(&metadata)?
            };
            if let Some(old) = files
                .iter_mut()
                .find(|item| item["name"].as_str() == Some(name.as_str()))
            {
                old["sha256"] = json!(hex::encode(Sha256::digest(&bytes)));
                old["sizeBytes"] = json!(bytes.len());
                old["modifiedUtc"] = json!(modified);
            } else {
                files.push(json!({"name":name,"sha256":hex::encode(Sha256::digest(&bytes)),"sizeBytes":bytes.len(),"modifiedUtc":modified}));
            }
        }
        // An old seal remains authoritative even when current audio differs: keep its claim so
        // integrity reports disclose the change. Only unsealed, readable retained legs receive a
        // new hash; fabrication remains explicitly unknown for a recovered capture.
        for (_, audio_path) in audio_candidates(session_dir)? {
            let name = audio_path
                .file_name()
                .and_then(|value| value.to_str())
                .ok_or_else(|| invalid("Invalid retained audio filename."))?;
            if files
                .iter()
                .any(|entry| entry["name"].as_str() == Some(name))
                || duration_ms(&audio_path).is_none()
            {
                continue;
            }
            let metadata = fs::metadata(&audio_path)?;
            let mut input = shared_read(&audio_path)?;
            let mut digest = Sha256::new();
            let mut buffer = [0; 64 * 1024];
            loop {
                let count = input.read(&mut buffer)?;
                if count == 0 {
                    break;
                }
                digest.update(&buffer[..count]);
            }
            files.push(json!({
                "name": name,
                "sha256": hex::encode(digest.finalize()),
                "sizeBytes": metadata.len(),
                "modifiedUtc": modified_utc(&metadata)?,
                "sampleRate": 16_000,
                "fabricatedSilenceKnown": false,
                "fabricatedSilence": []
            }));
        }
        files.sort_by(|left, right| left["name"].as_str().cmp(&right["name"].as_str()));
        manifest["writtenAtUtc"] = json!(
            OffsetDateTime::now_utc()
                .format(&Rfc3339)
                .map_err(io::Error::other)?
        );
        let bytes = serde_json::to_vec_pretty(&manifest).map_err(io::Error::other)?;
        stage_bytes(&path, &bytes)?
            .persist(path)
            .map_err(|error| error.error)?;
        if version == "v1" {
            root_manifest = read_manifest(session_dir, "v1")?;
        }
    }
    Ok(())
}

fn read_manifest(session: &Path, version: &str) -> io::Result<Option<Value>> {
    let path = manifest_path(session, version);
    match fs::read(path) {
        Ok(bytes) => serde_json::from_slice(&bytes)
            .map(Some)
            .map_err(io::Error::other),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

fn inserted_lines(session: &Path, version: &str) -> io::Result<Value> {
    let edits = if version == "v1" {
        session.join("edits.json")
    } else {
        session.join("versions").join(version).join("edits.json")
    };
    let bytes = match fs::read(edits) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(json!([])),
        Err(error) => return Err(error),
    };
    let edits: Value = serde_json::from_slice(&bytes).map_err(io::Error::other)?;
    let mut inserted = edits["insertions"]
        .as_object()
        .into_iter()
        .flatten()
        .map(|(id, line)| {
            json!({
                "id": id,
                "startMs": line["startMs"].as_u64().unwrap_or(0),
                "addedAtUtc": line["addedAtUtc"].as_str().unwrap_or("0001-01-01T00:00:00Z")
            })
        })
        .collect::<Vec<_>>();
    inserted.sort_by(|left, right| left["id"].as_str().cmp(&right["id"].as_str()));
    Ok(json!(inserted))
}

fn manifest_path(session: &Path, version: &str) -> PathBuf {
    if version == "v1" {
        session.join("manifest.json")
    } else {
        session.join("versions").join(version).join("manifest.json")
    }
}

fn modified_utc(metadata: &fs::Metadata) -> io::Result<String> {
    OffsetDateTime::from(metadata.modified()?)
        .format(&Rfc3339)
        .map_err(io::Error::other)
}

fn hms(ms: u64) -> String {
    let seconds = ms / 1_000;
    format!(
        "{:02}:{:02}:{:02}",
        seconds / 3_600,
        seconds / 60 % 60,
        seconds % 60
    )
}

fn string<'a>(value: &'a Value, key: &str) -> io::Result<&'a str> {
    value[key]
        .as_str()
        .ok_or_else(|| invalid(&format!("Invalid session {key}.")))
}

fn string_array(value: &Value) -> Vec<String> {
    value
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(str::to_owned)
        .collect()
}

fn portable_component(value: &str) -> bool {
    !value.is_empty()
        && value != "."
        && value != ".."
        && value
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
}

fn invalid(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn seed(root: &Path) -> PathBuf {
        let session = root.join("sessions/meeting");
        fs::create_dir_all(&session).unwrap();
        fs::write(
            session.join("session.json"),
            br#"{"schemaVersion":4,"id":"meeting","startedAtUtc":"2026-12-01T10:00:00Z","durationMs":0,"retainedAudioSources":[],"activeVersion":"v1","futureSession":{"keep":true}}"#,
        )
        .unwrap();
        fs::write(
            session.join("meta.json"),
            br#"{"schemaVersion":2,"title":"Planning","medium":"Other","matterIds":[],"futureMeta":"keep"}"#,
        )
        .unwrap();
        fs::write(
            session.join("transcript.jsonl"),
            br#"{"seq":7,"kind":"segment","source":"Local","startMs":100,"endMs":500,"text":"Bonjour","futureLine":{"keep":true}}"#,
        )
        .unwrap();
        session
    }

    fn write_wav(path: &Path, samples: usize) {
        let mut writer = hound::WavWriter::create(
            path,
            hound::WavSpec {
                channels: 1,
                sample_rate: 16_000,
                bits_per_sample: 16,
                sample_format: hound::SampleFormat::Int,
            },
        )
        .unwrap();
        for _ in 0..samples {
            writer.write_sample(0i16).unwrap();
        }
        writer.finalize().unwrap();
    }

    #[test]
    fn legacy_recovery_notice_only_follows_actual_recovery() {
        let root = tempfile::tempdir().unwrap();
        let session = seed(root.path());
        write_wav(&session.join("local.wav"), 16_000);
        assert!(
            crate::recover_library(root.path())
                .unwrap()
                .recovered_legacy
        );
        assert!(
            !crate::recover_library(root.path())
                .unwrap()
                .recovered_legacy
        );
    }

    #[test]
    fn recovers_max_sample_duration_preserves_jsonl_and_is_idempotent() {
        let root = tempfile::tempdir().unwrap();
        let session = seed(root.path());
        let original_line = fs::read(session.join("transcript.jsonl")).unwrap();
        write_wav(&session.join("local.wav"), 16_000);

        assert!(recover_legacy_session(&session).unwrap());
        let value: Value =
            serde_json::from_slice(&fs::read(session.join("session.json")).unwrap()).unwrap();
        assert_eq!(value["recovered"], true);
        assert_eq!(value["durationMs"], 1_000);
        assert_eq!(value["retainedAudioSources"], json!(["Local"]));
        assert_eq!(value["futureSession"]["keep"], true);

        let transcript = fs::read(session.join("transcript.jsonl")).unwrap();
        assert!(transcript.starts_with(&original_line));
        let (lines, malformed) = parse_lines(&transcript);
        assert_eq!(malformed, 0);
        assert_eq!(lines[0].seq, 7);
        assert_eq!(lines[1].text, RECOVERED);
        assert!(lines[2].text.contains("retained audio runs to 00:00:01"));
        let first = sonafolio_notebook::verify_integrity(&session, "meeting", "v1")
            .unwrap()
            .unwrap();
        assert!(first.changed.is_empty());
        assert!(first.missing.is_empty());
        let seal: Value =
            serde_json::from_slice(&fs::read(session.join("manifest.json")).unwrap()).unwrap();
        let audio_entry = seal["files"]
            .as_array()
            .unwrap()
            .iter()
            .find(|entry| entry["name"] == "local.wav")
            .unwrap();
        assert_eq!(audio_entry["fabricatedSilenceKnown"], false);
        assert!(
            audio_entry["sha256"]
                .as_str()
                .is_some_and(|hash| hash.len() == 64)
        );
        assert!(session.join("transcript.md").is_file());
        assert!(session.join("transcript.txt").is_file());
        assert!(session.join("session.txt").is_file());
        assert!(!recover_legacy_session(&session).unwrap());
        assert_eq!(
            fs::read(session.join("transcript.jsonl")).unwrap(),
            transcript
        );
    }

    #[test]
    fn recovery_uses_max_of_legs_not_sum_and_preserves_existing_retained_sources() {
        let root = tempfile::tempdir().unwrap();
        let session = seed(root.path());
        let path = session.join("session.json");
        let mut value: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        value["retainedAudioSources"] = json!(["Remote"]);
        fs::write(&path, serde_json::to_vec(&value).unwrap()).unwrap();
        write_wav(&session.join("local.wav"), 32_000);
        write_wav(&session.join("remote.wav"), 16_000);
        assert!(recover_legacy_session(&session).unwrap());
        let value: Value = serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
        assert_eq!(value["durationMs"], 2_000);
        assert_eq!(value["retainedAudioSources"], json!(["Local", "Remote"]));
    }

    #[test]
    fn malformed_transcript_rows_are_preserved_and_reported_in_the_recovered_projection() {
        let root = tempfile::tempdir().unwrap();
        let session = seed(root.path());
        // A retained track makes this an unambiguous recovery candidate even when the legacy app is open.
        write_wav(&session.join("local.wav"), 1_600);
        let transcript_path = session.join("transcript.jsonl");
        let mut original = fs::read(&transcript_path).unwrap();
        original.extend_from_slice(b"\nnot json\n");
        fs::write(&transcript_path, &original).unwrap();

        assert!(recover_legacy_session(&session).unwrap());
        let recovered = fs::read(&transcript_path).unwrap();
        assert!(recovered.starts_with(&original));
        let (lines, malformed) = parse_lines(&recovered);
        assert_eq!(malformed, 1);
        assert!(lines.iter().any(|line| line.text == RECOVERED));
        assert!(
            lines
                .iter()
                .any(|line| line.text.contains("1 malformed transcript line"))
        );
        assert!(sonafolio_notebook::Notebook::open(&session).is_ok());
    }

    #[test]
    fn malformed_session_descriptor_is_left_unmodified() {
        let root = tempfile::tempdir().unwrap();
        let session = seed(root.path());
        fs::write(session.join("session.json"), b"not json").unwrap();
        let before = fs::read(session.join("session.json")).unwrap();
        assert_eq!(
            recover_legacy_session(&session).unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );
        assert_eq!(fs::read(session.join("session.json")).unwrap(), before);
        assert!(!session.join(".sonafolio-session.lock").exists());
    }

    #[test]
    fn retry_after_markers_were_appended_does_not_append_them_again() {
        let root = tempfile::tempdir().unwrap();
        let session = seed(root.path());
        write_wav(&session.join("local.wav"), 16_000);
        let transcript = session.join("transcript.jsonl");
        let mut file = OpenOptions::new().append(true).open(&transcript).unwrap();
        file.write_all(b"\n").unwrap();
        serde_json::to_writer(&mut file, &marker(8, 500, RECOVERED)).unwrap();
        file.write_all(b"\n").unwrap();
        let tail = MAX_AUDIO_TAIL
            .replace("{audio}", "00:00:01")
            .replace("{transcript}", "00:00:00");
        serde_json::to_writer(&mut file, &marker(9, 500, &tail)).unwrap();
        file.write_all(b"\n").unwrap();
        file.sync_all().unwrap();
        let before = fs::read(&transcript).unwrap();

        assert!(recover_legacy_session(&session).unwrap());
        let after = fs::read(&transcript).unwrap();
        assert_eq!(before, after);
        assert_eq!(parse_lines(&after).0.len(), 3);
    }

    #[test]
    fn keeps_an_existing_mismatched_audio_claim_for_integrity_to_report() {
        let root = tempfile::tempdir().unwrap();
        let session = seed(root.path());
        write_wav(&session.join("local.wav"), 16_000);
        fs::write(
            session.join("manifest.json"),
            br#"{"schemaVersion":1,"sessionId":"meeting","versionId":"v1","files":[{"name":"local.wav","sha256":"0000000000000000000000000000000000000000000000000000000000000000","sizeBytes":1,"modifiedUtc":"2026-01-01T00:00:00Z","fabricatedSilenceKnown":false,"futureSealField":"preserve"}],"insertedLines":[]}"#,
        )
        .unwrap();

        assert!(recover_legacy_session(&session).unwrap());
        let report = sonafolio_notebook::verify_integrity(&session, "meeting", "v1")
            .unwrap()
            .unwrap();
        assert!(report.changed.iter().any(|name| name == "local.wav"));
        let manifest: Value =
            serde_json::from_slice(&fs::read(session.join("manifest.json")).unwrap()).unwrap();
        assert_eq!(manifest["files"][0]["futureSealField"], "preserve");
    }

    #[test]
    fn skips_a_nonblocking_rust_edit_lease_and_non_session_paths() {
        let root = tempfile::tempdir().unwrap();
        let session = seed(root.path());
        let _guard = sonafolio_notebook::lock_session(&session).unwrap();
        assert!(!recover_legacy_session(&session).unwrap());
        assert!(!recover_legacy_session(root.path()).unwrap());
    }

    #[cfg(windows)]
    #[test]
    fn windows_exclusive_capture_handle_prevents_recovery() {
        use std::os::windows::fs::OpenOptionsExt;
        let root = tempfile::tempdir().unwrap();
        let session = seed(root.path());
        write_wav(&session.join("local.wav"), 16_000);
        let active = OpenOptions::new()
            .write(true)
            .share_mode(0x0000_0001 | 0x0000_0004)
            .open(session.join("local.wav"))
            .unwrap();
        assert!(!recover_legacy_session(&session).unwrap());
        drop(active);
    }
}
