use super::{
    AudioRetention, Line, LineKind, LineSource, SAMPLE_RATE, SealedFile, SessionWriter,
    SilenceSpan, SpeechOutcome, TRACK_FILES, millis, publish, recorded_app, retained_audio, utc,
    write_json, write_manifest, write_notebook, write_transcript,
};
use crate::{recovery_legacy::recover_legacy_session, recovery_wav::repair_stage_wav};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Value, json};
use sonafolio_notebook::{Notebook, NotebookMoment, RichNotes, matters, verify_integrity};
use std::{
    fs::{self, File, OpenOptions, TryLockError},
    io::{self, BufRead, BufReader, BufWriter, Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    time::Duration,
};
use time::{OffsetDateTime, format_description::well_known::Rfc3339};
use uuid::Uuid;

const CHECKPOINT: &str = "recovery.json";
const CAPTIONS: &str = "recovery-captions.jsonl";
const WAVS: [&str; 2] = ["local.wav", "remote.wav"];

pub struct RecoveryIssue {
    pub path: PathBuf,
    pub error: io::Error,
}

#[derive(Default)]
pub struct RecoveryReport {
    pub recovered: Vec<PathBuf>,
    pub recovered_legacy: bool,
    pub issues: Vec<RecoveryIssue>,
}

enum StageRecovery {
    Skipped,
    Published { warnings: Vec<io::Error> },
}

impl RecoveryReport {
    fn issue(&mut self, path: &Path, error: io::Error) {
        self.issues.push(RecoveryIssue {
            path: path.to_owned(),
            error,
        });
    }

    fn record(&mut self, library: &Path, path: PathBuf) {
        let refresh = (|| {
            let metadata: Meta = read_optional_json(&path.join("meta.json"))?.unwrap_or_default();
            matters::refresh_session_counts(library, &metadata.matter_ids)
        })();
        if let Err(error) = refresh {
            self.issue(&path, error);
        }
        self.recovered.push(path);
    }
}

/// Recover interrupted recordings in a local library. A damaged or active recording
/// does not prevent recovery of the other entries.
pub fn recover_library(root: &Path) -> io::Result<RecoveryReport> {
    let mut report = RecoveryReport::default();
    let library = match root.canonicalize() {
        Ok(library) if local_library(&library)? => library,
        Ok(_) => return Ok(report),
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(report),
        Err(error) => return Err(error),
    };
    let staging = library.join("recording-staging");
    let sessions = library.join("sessions");
    if directory_exists(&sessions)? {
        for path in child_directories(&sessions)? {
            match recover_legacy_session(&path) {
                Ok(true) => {
                    report.recovered_legacy = true;
                    report.record(&library, path);
                }
                Ok(false) => {}
                Err(error) => report.issue(&path, error),
            }
        }
    }
    if !directory_exists(&staging)? {
        return Ok(report);
    }
    for path in child_directories(&staging)? {
        let Some(id) = path.file_name().and_then(|name| name.to_str()) else {
            continue;
        };
        let Some(started) = stage_start(id) else {
            continue;
        };
        let destination = sessions.join(id);
        match recover_staged(&staging, &path, &destination, id, started) {
            Ok(StageRecovery::Published { warnings }) => {
                report.record(&library, destination);
                for error in warnings {
                    report.issue(&path, error);
                }
            }
            Ok(StageRecovery::Skipped) => {}
            Err(error) => report.issue(&path, error),
        }
    }
    Ok(report)
}

pub(super) fn local_library(root: &Path) -> io::Result<bool> {
    Ok(!root.join("library-id").try_exists()?
        && !root.components().any(|part| {
            let name = part.as_os_str().to_string_lossy().to_ascii_lowercase();
            name == "google drive"
                || name.starts_with("googledrive")
                || name.starts_with("onedrive")
                || name == "dropbox"
        }))
}

pub(super) struct StageLease {
    guard: File,
    path: PathBuf,
}

impl StageLease {
    pub fn try_acquire(staging: &Path, id: &str) -> io::Result<Option<Self>> {
        // The lock lives beside the stage so Windows can rename the directory
        // after closing the WAV writers without relinquishing ownership.
        let locks = staging.join(".locks");
        fs::create_dir_all(&locks)?;
        let path = locks.join(id);
        let guard = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&path)?;
        match guard.try_lock() {
            Ok(()) => Ok(Some(Self { guard, path })),
            Err(TryLockError::WouldBlock) => Ok(None),
            Err(TryLockError::Error(error)) => Err(error),
        }
    }

    /// Call only after the stage is removed or published. Its identifier is never reused.
    pub fn discard(self) {
        let _ = fs::remove_file(&self.path);
    }
}

impl Drop for StageLease {
    fn drop(&mut self) {
        // On Unix a child being spawned can briefly inherit the open file
        // description. Release the lock even if that copy has yet to close.
        let _ = self.guard.unlock();
    }
}

#[derive(Default)]
pub(super) struct CheckpointWriter {
    caption_cursor: [usize; 2],
    caption_bytes: u64,
}

#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct Meta {
    title: String,
    matter_ids: Vec<String>,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct AudioCheckpoint {
    samples: u64,
    fabricated: Vec<SilenceSpan>,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct Checkpoint {
    schema_version: u32,
    started_at_utc: String,
    #[serde(default)]
    utc_offset_minutes: i32,
    time_zone_id: Option<String>,
    calendar_series_id: Option<String>,
    elapsed_ms: u64,
    remote_mode: String,
    remote_app: Option<String>,
    #[serde(default)]
    remote_fell_back_to_system_mix: bool,
    #[serde(default)]
    remote_source_changes: Vec<super::RemoteSourceChange>,
    microphone: Option<Value>,
    markers: Vec<Line>,
    #[serde(default)]
    notes: String,
    #[serde(default)]
    notes_rich: Option<RichNotes>,
    moments: Vec<NotebookMoment>,
    slides: Vec<Value>,
    audio: [Option<AudioCheckpoint>; 2],
    caption_bytes: u64,
    backend: String,
    weights_file: Option<String>,
    model: String,
    language: Option<String>,
    #[serde(default)]
    microphone_muted: bool,
    #[serde(default)]
    microphone_mute_spans: Vec<super::MicrophoneMuteSpan>,
    // Older staged recordings were always WAV, irrespective of the new app default.
    retention: Option<AudioRetention>,
}

impl CheckpointWriter {
    pub fn save(&mut self, writer: &SessionWriter, elapsed: Duration) -> io::Result<()> {
        let mut next = self.caption_cursor;
        let mut lines = Vec::new();
        let mut speech = SpeechOutcome::default();
        if let Some(live) = &writer.live {
            let mut duration_ms = millis(elapsed);
            for (index, track) in live.checkpoint(self.caption_cursor).into_iter().enumerate() {
                next[index] += track.captions.len();
                if let Some(retained) = [Some(&writer.local), writer.remote.as_ref()][index] {
                    duration_ms =
                        duration_ms.max(retained.samples * 1_000 / u64::from(SAMPLE_RATE));
                }
                let source = [LineSource::Local, LineSource::Remote][index];
                speech.keep_live(track, source, duration_ms, &mut lines);
            }
        }
        let caption_bytes = if lines.is_empty() {
            self.caption_bytes
        } else {
            append_captions(&writer.stage.join(CAPTIONS), self.caption_bytes, &lines)?
        };
        let checkpoint = Checkpoint {
            schema_version: 1,
            started_at_utc: utc(writer.started)?,
            utc_offset_minutes: i32::from(writer.clock.offset.whole_minutes()),
            time_zone_id: writer.clock.zone_id.clone(),
            calendar_series_id: writer.calendar_series_id.clone(),
            elapsed_ms: millis(elapsed),
            remote_mode: writer.remote_mode.to_owned(),
            remote_app: writer.remote_app.clone(),
            remote_fell_back_to_system_mix: writer.remote_fell_back_to_system_mix,
            remote_source_changes: writer.remote_source_changes.clone(),
            microphone: writer.microphone.clone(),
            markers: writer.lines.clone(),
            notes: writer.notes.clone(),
            notes_rich: writer.notes_rich.clone(),
            moments: writer.moments.clone(),
            slides: writer.slides.clone(),
            audio: [Some(&writer.local), writer.remote.as_ref()].map(|track| {
                track.map(|track| AudioCheckpoint {
                    samples: track.samples,
                    fabricated: track.fabricated.clone(),
                })
            }),
            caption_bytes,
            backend: speech.backend,
            weights_file: speech.weights_file,
            model: speech.model,
            language: speech.language,
            microphone_muted: writer.microphone_muted,
            microphone_mute_spans: writer.microphone_mute_spans.clone(),
            retention: Some(writer.retention),
        };
        write_json(&writer.stage.join(CHECKPOINT), &checkpoint)?;
        self.caption_cursor = next;
        self.caption_bytes = caption_bytes;
        Ok(())
    }
}

fn append_captions(path: &Path, committed: u64, lines: &[Line]) -> io::Result<u64> {
    let mut file = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .open(path)?;
    if file.metadata()?.len() < committed {
        return Err(invalid("The live caption checkpoint is incomplete."));
    }
    // Drop a partially written batch from a failed checkpoint before retrying it.
    file.set_len(committed)?;
    file.seek(SeekFrom::Start(committed))?;
    let mut output = BufWriter::new(file);
    for line in lines {
        serde_json::to_writer(&mut output, line).map_err(io::Error::other)?;
        writeln!(output)?;
    }
    output.flush()?;
    output.get_ref().sync_all()?;
    output.stream_position()
}

pub(super) fn discard_checkpoint(stage: &Path) -> io::Result<()> {
    for name in [CHECKPOINT, CAPTIONS] {
        match fs::remove_file(stage.join(name)) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
    }
    Ok(())
}

fn recover_staged(
    staging: &Path,
    stage: &Path,
    destination: &Path,
    id: &str,
    started: OffsetDateTime,
) -> io::Result<StageRecovery> {
    if !directory_exists(stage)? || path_exists(destination)? {
        return Ok(StageRecovery::Skipped);
    }
    let lease = match StageLease::try_acquire(staging, id) {
        Ok(Some(lease)) => lease,
        Ok(None) => return Ok(StageRecovery::Skipped),
        Err(_) if !directory_exists(stage)? || path_exists(destination)? => {
            return Ok(StageRecovery::Skipped);
        }
        Err(error) => return Err(error),
    };
    if path_exists(destination)? {
        return Ok(StageRecovery::Skipped);
    }
    if !directory_exists(stage)? {
        lease.discard();
        return Ok(StageRecovery::Skipped);
    }
    let checkpoint: Option<Checkpoint> = read_optional_json(&stage.join(CHECKPOINT))?;
    let guards = if checkpoint.is_none() {
        // Older previews close their WAVs before doing the final transcription.
        // A running copy can still own the directory while no WAV handle is held.
        if other_preview_running()? {
            return Ok(StageRecovery::Skipped);
        }
        let Some(guards) = idle_legacy_stage(stage)? else {
            return Ok(StageRecovery::Skipped);
        };
        guards
    } else {
        Vec::new()
    };
    let sessions = destination.parent().expect("destination inside sessions");
    fs::create_dir_all(sessions)?;
    if let Some(manifest) = read_optional_json(&stage.join("manifest.json"))? {
        verify_sealed_stage(stage, id, &manifest)?;
        drop(guards);
        discard_converted_pcm(stage, &manifest)?;
        discard_checkpoint(stage)?;
        publish(stage, destination)?;
        lease.discard();
        return Ok(StageRecovery::Published {
            warnings: Vec::new(),
        });
    }
    if path_exists(&stage.join("source"))? {
        // An import without a finished seal may contain only part of the selected input.
        return Ok(StageRecovery::Skipped);
    }
    let working = tempfile::Builder::new()
        .prefix(".recovering-")
        .tempdir_in(staging)?;
    let Some((keep_source, mut warnings)) =
        rebuild_stage(stage, working.path(), destination, id, started, checkpoint)?
    else {
        return Ok(StageRecovery::Skipped);
    };
    publish(working.path(), destination)?;
    drop(guards);
    if keep_source {
        warnings.push(io::Error::other(
            "Additional files from the interrupted recording were kept in its recovery folder.",
        ));
    } else if let Err(error) = fs::remove_dir_all(stage) {
        warnings.push(error);
    }
    if !path_exists(stage).unwrap_or(true) {
        lease.discard();
    }
    Ok(StageRecovery::Published { warnings })
}

fn verify_sealed_stage(stage: &Path, id: &str, manifest: &Value) -> io::Result<()> {
    let book = Notebook::open(stage)?;
    let files = manifest["files"]
        .as_array()
        .ok_or_else(|| invalid("The finished recording seal has no entries."))?;
    let names = files
        .iter()
        .filter_map(|file| file["name"].as_str())
        .collect::<Vec<_>>();
    for (wav, flac) in TRACK_FILES {
        if (!names.contains(&wav)
            && !names.contains(&flac)
            && regular_file_exists(&stage.join(wav))?)
            || (!names.contains(&flac) && regular_file_exists(&stage.join(flac))?)
        {
            return Err(invalid(
                "The interrupted recording contains audio outside its integrity seal.",
            ));
        }
    }
    if book.id != id
        || book.active_version != "v1"
        || !["session.json", "meta.json", "transcript.jsonl"]
            .into_iter()
            .all(|name| names.contains(&name))
        || !book.audio.iter().all(|path| {
            path.file_name()
                .and_then(|file| file.to_str())
                .is_some_and(|name| names.contains(&name))
        })
        || !verify_integrity(stage, id, "v1")?
            .is_some_and(|report| report.changed.is_empty() && report.missing.is_empty())
    {
        return Err(invalid(
            "The interrupted recording seal could not be verified.",
        ));
    }
    Ok(())
}

fn discard_converted_pcm(stage: &Path, manifest: &Value) -> io::Result<()> {
    let Some(files) = manifest["files"].as_array() else {
        return Ok(());
    };
    let sealed = |name| {
        files
            .iter()
            .any(|entry| entry["name"].as_str() == Some(name))
    };
    for (wav, flac) in TRACK_FILES {
        // Finalization removes a staged WAV only after sealing its lossless replacement.
        if sealed(flac) && !sealed(wav) && regular_file_exists(&stage.join(wav))? {
            fs::remove_file(stage.join(wav))?;
        }
    }
    Ok(())
}

fn rebuild_stage(
    stage: &Path,
    working: &Path,
    destination: &Path,
    id: &str,
    started_from_id: OffsetDateTime,
    checkpoint: Option<Checkpoint>,
) -> io::Result<Option<(bool, Vec<io::Error>)>> {
    if checkpoint
        .as_ref()
        .is_some_and(|data| data.schema_version != 1)
    {
        return Err(invalid("Unsupported recording checkpoint version."));
    }
    let retention = checkpoint
        .as_ref()
        .and_then(|data| data.retention)
        .unwrap_or(AudioRetention::Wav);
    let transcript_only = retention == AudioRetention::TranscriptOnly;
    let mut keep_source = fs::read_dir(stage)?.try_fold(false, |found, entry| {
        let entry = entry?;
        let name = entry.file_name();
        if retention == AudioRetention::Flac {
            if name
                .to_str()
                .is_some_and(|name| name.starts_with(crate::flac::TEMP_FILE_PREFIX))
                && entry.file_type()?.is_file()
            {
                return Ok(found);
            }
            if let Some((wav, _)) = TRACK_FILES.iter().find(|(_, flac)| name == *flac) {
                return Ok(found || !regular_file_exists(&stage.join(wav))?);
            }
        }
        Ok::<_, io::Error>(
            found
                || transcript_only && WAVS.iter().any(|wav| name == *wav)
                || !matches!(
                    name.to_str(),
                    Some(
                        "local.wav"
                            | "remote.wav"
                            | "meta.json"
                            | "session.json"
                            | "notebook"
                            | "speaker-hints.json"
                            | ".sonafolio-session.lock"
                            | "transcript.jsonl"
                            | "transcript.txt"
                            | "transcript.md"
                            | "session.txt"
                            | CHECKPOINT
                            | CAPTIONS
                    )
                ),
        )
    })?;
    let mut files = Vec::new();
    let mut warnings = Vec::new();
    let mut retained_sources = Vec::new();
    let mut audio_ms = 0;
    for (index, names @ (name, _)) in TRACK_FILES.into_iter().enumerate() {
        let path = stage.join(name);
        if transcript_only || !regular_file_exists(&path)? {
            continue;
        }
        let target = working.join(name);
        let frames = match repair_stage_wav(&path, &target) {
            Ok(frames) => frames,
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::InvalidData | io::ErrorKind::UnexpectedEof
                ) =>
            {
                keep_source = true;
                continue;
            }
            Err(error) => return Err(error),
        };
        if frames == 0 {
            fs::remove_file(target)?;
            continue;
        }
        audio_ms = audio_ms.max(frames * 1_000 / u64::from(SAMPLE_RATE));
        retained_sources.push([LineSource::Local, LineSource::Remote][index].name());
        let audio = checkpoint
            .as_ref()
            .and_then(|data| data.audio[index].as_ref());
        let spans = audio.map(|data| {
            data.fabricated
                .iter()
                .filter(|span| span.start_sample < span.end_sample && span.end_sample <= frames)
                .cloned()
                .collect()
        });
        let (retained, warning) = retained_audio(working, names, retention);
        warnings.extend(warning);
        let mut seal = SealedFile::for_path(&working.join(retained), retained, spans)?;
        if retained != name {
            fs::remove_file(target)?;
        }
        seal.sample_rate = SAMPLE_RATE;
        seal.fabricated_silence_known = audio.is_some_and(|data| data.samples == frames);
        files.push(seal);
    }
    let transcript = stage.join("transcript.jsonl");
    let (mut lines, transcript_torn) = read_lines(&transcript, None)?;
    keep_source |= transcript_torn;
    let preserved_final_transcript = !transcript_torn && path_exists(&transcript)?;
    if let Some(data) = &checkpoint {
        if lines.is_empty() {
            lines.clone_from(&data.markers);
        }
        if !preserved_final_transcript && data.caption_bytes != 0 {
            let (saved, torn) = read_lines(&stage.join(CAPTIONS), Some(data.caption_bytes))?;
            keep_source |= torn;
            let finalized_through = [LineSource::Local, LineSource::Remote].map(|source| {
                lines
                    .iter()
                    .filter(|line| line.kind == LineKind::Segment && line.source == source)
                    .map(|line| line.end_ms)
                    .max()
            });
            lines.extend(saved.into_iter().filter(|line| {
                let through = match line.source {
                    LineSource::Local => finalized_through[0],
                    LineSource::Remote => finalized_through[1],
                    LineSource::System => None,
                };
                through.is_none_or(|end| line.start_ms >= end)
            }));
        }
    }
    let has_moments = checkpoint.as_ref().is_some_and(|data| {
        !data.notes.is_empty()
            || data.notes_rich.is_some()
            || !data.moments.is_empty()
            || !data.slides.is_empty()
    });
    let elapsed = checkpoint.as_ref().map_or(0, |data| data.elapsed_ms);
    if (retained_sources.is_empty() && (!transcript_only || elapsed == 0))
        && !has_moments
        && lines.iter().all(|line| line.kind == LineKind::Marker)
    {
        return if keep_source {
            Err(invalid(
                "No playable recording audio or transcript could be recovered.",
            ))
        } else {
            Ok(None)
        };
    }

    let start = checkpoint
        .as_ref()
        .map(|data| OffsetDateTime::parse(&data.started_at_utc, &Rfc3339))
        .transpose()
        .map_err(io::Error::other)?
        .unwrap_or(started_from_id);
    let last_event = lines.iter().map(|line| line.end_ms).max().unwrap_or(0);
    let last_caption = lines
        .iter()
        .filter(|line| line.kind == LineKind::Segment)
        .map(|line| line.end_ms)
        .max()
        .unwrap_or(0);
    let duration_ms = audio_ms.max(last_event).max(elapsed);
    let duration = i64::try_from(duration_ms).map_err(io::Error::other)?;
    let end = start
        .checked_add(time::Duration::milliseconds(duration))
        .ok_or_else(|| invalid("The recording end time is invalid."))?;
    lines.push(Line::marker(
        last_caption,
        "Recording recovered after an interruption.",
    ));
    if transcript_only {
        lines.push(Line::marker(
            last_caption,
            "The completed transcript was recovered. This recording did not retain audio.",
        ));
    } else if audio_ms > last_caption {
        lines.push(Line::marker(
            last_caption,
            "Audio extends beyond the recovered transcript. Re-transcribe to check for missing speech.",
        ));
    }

    let source_meta = stage.join("meta.json");
    let metadata: Value = read_optional_json(&source_meta)?.unwrap_or_else(|| {
        json!({"schemaVersion":2,"title":format!("Recording {} {:02}:{:02} UTC", start.date(), start.hour(), start.minute()),"medium":"Other","matterIds":[]})
    });
    let meta: Meta = serde_json::from_value(metadata.clone()).map_err(io::Error::other)?;
    let title = if meta.title.is_empty() {
        id
    } else {
        &meta.title
    };
    write_json(&working.join("meta.json"), &metadata)?;
    let notebook = stage.join("notebook");
    if directory_exists(&notebook)? {
        copy_directory(&notebook, &working.join("notebook"))?;
    }
    let speaker_hints = stage.join("speaker-hints.json");
    if path_exists(&speaker_hints)? {
        let copied = sonafolio_notebook::speaker_hints::load(stage)
            .and_then(|_| fs::copy(&speaker_hints, working.join("speaker-hints.json")).map(|_| ()));
        if let Err(error) = copied {
            keep_source = true;
            warnings.push(error);
        }
    }
    if let Some(data) = &checkpoint
        && has_moments
        && !path_exists(&working.join("notebook/notebook.json"))?
    {
        write_notebook(
            working,
            &data.notes,
            data.notes_rich.as_ref(),
            &data.moments,
            &data.slides,
        )?;
    }
    let (segment_count, marker_count) =
        write_transcript(working, destination, title, &meta.matter_ids, &mut lines)?;
    let previous: Option<Value> = read_optional_json(&stage.join("session.json"))?;
    let sources = checkpoint.as_ref().map_or_else(
        || retained_sources.clone(),
        |data| {
            data.audio
                .iter()
                .zip([LineSource::Local, LineSource::Remote])
                .filter_map(|(audio, source)| audio.as_ref().map(|_| source.name()))
                .collect()
        },
    );
    let remote_mode = checkpoint.as_ref().map_or_else(
        || {
            if sources.contains(&"Remote") {
                "systemMix"
            } else {
                "auto"
            }
        },
        |data| data.remote_mode.as_str(),
    );
    let remote_app = checkpoint
        .as_ref()
        .and_then(|data| data.remote_app.as_deref());
    let remote_fell_back_to_system_mix = checkpoint
        .as_ref()
        .is_some_and(|data| data.remote_fell_back_to_system_mix);
    let started_at = utc(start)?;
    let mut session = previous.filter(Value::is_object).unwrap_or_else(|| json!({
        "schemaVersion":4, "id":id, "app":recorded_app(remote_mode, remote_app, remote_fell_back_to_system_mix),
        "origin":"recorded", "startedAtUtc":started_at,
        "utcOffsetMinutes":checkpoint.as_ref().map_or(0, |data| data.utc_offset_minutes),
        "timeZoneId":checkpoint.as_ref().and_then(|data| data.time_zone_id.as_deref()),
        "sources":sources, "activeVersion":"v1",
        "model":checkpoint.as_ref().map(|data| data.model.as_str()).unwrap_or_default(),
        "weightsFile":checkpoint.as_ref().and_then(|data| data.weights_file.as_deref()),
        "backend":checkpoint.as_ref().map(|data| data.backend.as_str()).unwrap_or_default(),
        "language":checkpoint.as_ref().and_then(|data| data.language.as_deref()).unwrap_or_default(),
        "appVersion":concat!("rust-preview-", env!("CARGO_PKG_VERSION")),
        "devices":{
            "mic":checkpoint.as_ref().and_then(|data| data.microphone.clone()).unwrap_or_else(|| json!({"mode":"followDefault"})),
            "remote":{"mode":remote_mode,"app":remote_app,"fellBackToSystemMix":remote_fell_back_to_system_mix},
        },
    }));
    if session["id"] != id || session["activeVersion"] != "v1" {
        return Err(invalid(
            "The interrupted recording identifier or version is invalid.",
        ));
    }
    if let Some(series) = checkpoint
        .as_ref()
        .and_then(|data| data.calendar_series_id.as_deref())
    {
        session["calendarSeriesId"] = json!(series);
    }
    session["retainedAudioSources"] = json!(retained_sources);
    session["endedAtUtc"] = json!(utc(end)?);
    session["durationMs"] = json!(duration_ms);
    session["segmentCount"] = json!(segment_count);
    session["markerCount"] = json!(marker_count);
    session["recovered"] = json!(true);
    if let Some(data) = &checkpoint
        && !data.remote_source_changes.is_empty()
    {
        session["remoteSourceChanges"] = json!(data.remote_source_changes);
    }
    if checkpoint
        .as_ref()
        .is_some_and(|data| data.microphone_muted)
    {
        session["microphoneMutedAtInterruption"] = json!(true);
    }
    let mute_spans = checkpoint
        .as_ref()
        .map(|data| &data.microphone_mute_spans)
        .into_iter()
        .flatten()
        .filter_map(|span| {
            let end = span.end_sample.min(
                checkpoint
                    .as_ref()
                    .and_then(|data| data.audio[0].as_ref())
                    .map_or(0, |audio| audio.samples),
            );
            (span.start_sample < end).then_some(json!({
                "startSample": span.start_sample,
                "endSample": end,
            }))
        })
        .collect::<Vec<_>>();
    session["microphoneMuteIntervals"] = json!(mute_spans);
    write_json(&working.join("session.json"), &session)?;
    write_manifest(working, id, files)?;
    // Verify the ordinary notebook reader can select the saved media and transcript.
    Notebook::open(working)?;
    Ok(Some((keep_source, warnings)))
}

fn read_lines(path: &Path, length: Option<u64>) -> io::Result<(Vec<Line>, bool)> {
    if !regular_file_exists(path)? {
        return Ok((Vec::new(), length.is_some()));
    }
    let file = File::open(path)?;
    let actual = file.metadata()?.len();
    let length = length.unwrap_or(actual);
    let mut input = BufReader::new(file.take(length));
    let mut lines = Vec::new();
    let mut row = Vec::new();
    let mut torn = actual < length;
    while input.read_until(b'\n', &mut row)? != 0 {
        match serde_json::from_slice(&row) {
            Ok(line) => lines.push(line),
            Err(_) if !row.ends_with(b"\n") => torn = true,
            Err(error) => {
                return Err(invalid(&format!(
                    "Unreadable recording transcript. {error}"
                )));
            }
        }
        row.clear();
    }
    Ok((lines, torn))
}

fn stage_start(id: &str) -> Option<OffsetDateTime> {
    let (prefix, token) = id.split_once("_Manual_recording-")?;
    Uuid::parse_str(token).ok()?;
    let (day, time) = prefix.split_once('_')?;
    if time.len() != 4 || !time.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    OffsetDateTime::parse(
        &format!("{day}T{}:{}:00Z", &time[..2], &time[2..]),
        &Rfc3339,
    )
    .ok()
}

fn copy_directory(source: &Path, destination: &Path) -> io::Result<()> {
    fs::create_dir(destination)?;
    for entry in fs::read_dir(source)? {
        let entry = entry?;
        let kind = entry.file_type()?;
        let target = destination.join(entry.file_name());
        if kind.is_dir() {
            copy_directory(&entry.path(), &target)?;
        } else if kind.is_file() {
            let mut output = File::create(target)?;
            io::copy(&mut File::open(entry.path())?, &mut output)?;
            output.sync_all()?;
        } else {
            return Err(invalid(
                "An interrupted recording contains an unsupported notebook file.",
            ));
        }
    }
    Ok(())
}

fn child_directories(root: &Path) -> io::Result<Vec<PathBuf>> {
    let mut paths = Vec::new();
    for entry in fs::read_dir(root)? {
        let entry = entry?;
        let kind = match entry.file_type() {
            Ok(kind) => kind,
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            Err(error) => return Err(error),
        };
        if kind.is_dir() && !entry.file_name().to_string_lossy().starts_with('.') {
            paths.push(entry.path());
        }
    }
    paths.sort_unstable();
    Ok(paths)
}

fn read_optional_json<T: DeserializeOwned>(path: &Path) -> io::Result<Option<T>> {
    if !regular_file_exists(path)? {
        return Ok(None);
    }
    serde_json::from_reader(BufReader::new(File::open(path)?))
        .map(Some)
        .map_err(io::Error::other)
}

fn directory_exists(path: &Path) -> io::Result<bool> {
    exists_as(path, |kind| kind.is_dir())
}

fn regular_file_exists(path: &Path) -> io::Result<bool> {
    exists_as(path, |kind| kind.is_file())
}

fn path_exists(path: &Path) -> io::Result<bool> {
    exists_as(path, |_| true)
}

fn exists_as(path: &Path, valid: impl FnOnce(fs::FileType) -> bool) -> io::Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if valid(metadata.file_type()) => Ok(true),
        Ok(_) => Err(invalid(
            "An interrupted recording has an unexpected file type.",
        )),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error),
    }
}

#[cfg(windows)]
fn other_preview_running() -> io::Result<bool> {
    crate::recovery_legacy::windows_process_running(
        "sonafolio-desktop.exe",
        Some(std::process::id()),
    )
}

#[cfg(target_os = "macos")]
fn other_preview_running() -> io::Result<bool> {
    let output = std::process::Command::new("/bin/ps")
        .args(["-ax", "-o", "pid=,comm="])
        .output()?;
    if !output.status.success() {
        return Err(io::Error::other(
            "Could not check for another running Sonafolio preview.",
        ));
    }
    let current = std::process::id();
    Ok(String::from_utf8_lossy(&output.stdout).lines().any(|line| {
        line.trim_start()
            .split_once(char::is_whitespace)
            .is_some_and(|(pid, executable)| {
                pid.parse::<u32>().is_ok_and(|pid| pid != current)
                    && Path::new(executable.trim())
                        .file_name()
                        .is_some_and(|name| name == "sonafolio-desktop")
            })
    }))
}

#[cfg(target_os = "linux")]
fn other_preview_running() -> io::Result<bool> {
    let current = std::process::id();
    Ok(fs::read_dir("/proc")?.filter_map(Result::ok).any(|entry| {
        entry
            .file_name()
            .to_str()
            .and_then(|name| name.parse::<u32>().ok())
            .is_some_and(|pid| {
                pid != current
                    && fs::read_link(entry.path().join("exe"))
                        .ok()
                        .is_some_and(|exe| {
                            exe.file_name()
                                .and_then(|name| name.to_str())
                                .is_some_and(|name| {
                                    name == "sonafolio-desktop"
                                        || name == "sonafolio-desktop (deleted)"
                                })
                        })
            })
    }))
}

#[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
fn other_preview_running() -> io::Result<bool> {
    Ok(false)
}

#[cfg(windows)]
fn idle_legacy_stage(stage: &Path) -> io::Result<Option<Vec<File>>> {
    use std::os::windows::fs::OpenOptionsExt;
    let mut guards = Vec::new();
    for name in WAVS {
        let path = stage.join(name);
        if regular_file_exists(&path)? {
            // FILE_SHARE_READ | FILE_SHARE_DELETE. Any open recording writer
            // excludes this reservation, even while the recording is paused.
            match OpenOptions::new().read(true).share_mode(1 | 4).open(path) {
                Ok(guard) => guards.push(guard),
                Err(error) if matches!(error.raw_os_error(), Some(32 | 33)) => return Ok(None),
                Err(error) => return Err(error),
            }
        }
    }
    Ok(Some(guards))
}

#[cfg(unix)]
fn idle_legacy_stage(stage: &Path) -> io::Result<Option<Vec<File>>> {
    let mut audio = Vec::new();
    for name in WAVS {
        let path = stage.join(name);
        if regular_file_exists(&path)? {
            audio.push(path);
        }
    }
    if audio.is_empty() {
        return Ok(Some(Vec::new()));
    }
    let tool = if cfg!(target_os = "macos") {
        "/usr/sbin/lsof"
    } else {
        "lsof"
    };
    let result = std::process::Command::new(tool)
        .args(["-nP", "-t", "--"])
        .args(audio)
        .output()?;
    match result.status.code() {
        Some(0) => Ok(None),
        Some(1) if result.stderr.is_empty() => Ok(Some(Vec::new())),
        _ => Err(io::Error::other(
            "Could not check whether the older recording is still open.",
        )),
    }
}

fn invalid(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{LocalIdentity, store::spoken_line};
    use sonafolio_capture::{AudioSource, CapturePacket};
    use sonafolio_notebook::MomentKind;
    use std::{sync::atomic::AtomicBool, thread};

    #[test]
    fn recovery_preserves_the_calendar_series_zone_and_offset() {
        let root = tempfile::tempdir().unwrap();
        let mut writer = SessionWriter::new(root.path(), false, Vec::new()).unwrap();
        writer.clock.offset = time::UtcOffset::from_hms(5, 45, 0).unwrap();
        writer.clock.zone_id = Some("Asia/Kathmandu".into());
        let series = "ab".repeat(32);
        writer.calendar_series_id = Some(series.clone());
        add_audio(&mut writer, AudioSource::Microphone, 1600);
        writer.checkpoint(Duration::from_millis(100)).unwrap();
        drop(writer);
        let recovered = recover_library(root.path()).unwrap();
        assert_eq!(recovered.recovered.len(), 1);
        let descriptor: Value =
            serde_json::from_slice(&fs::read(recovered.recovered[0].join("session.json")).unwrap())
                .unwrap();
        assert_eq!(descriptor["timeZoneId"], "Asia/Kathmandu");
        assert_eq!(descriptor["utcOffsetMinutes"], 345);
        assert_eq!(descriptor["calendarSeriesId"], series);
    }

    fn add_audio(writer: &mut SessionWriter, source: AudioSource, samples: usize) {
        writer
            .append(
                CapturePacket {
                    source,
                    elapsed: Duration::ZERO,
                    sample_rate: SAMPLE_RATE,
                    samples: vec![0.4; samples],
                },
                Duration::ZERO,
            )
            .unwrap();
    }

    #[test]
    #[cfg(unix)]
    fn dropping_the_writer_releases_the_lease_while_an_inherited_handle_is_open() {
        let staging = tempfile::tempdir().unwrap();
        let lease = StageLease::try_acquire(staging.path(), "session")
            .unwrap()
            .unwrap();
        let inherited = lease.guard.try_clone().unwrap();
        assert!(
            StageLease::try_acquire(staging.path(), "session")
                .unwrap()
                .is_none()
        );

        drop(lease);

        assert!(
            StageLease::try_acquire(staging.path(), "session")
                .unwrap()
                .is_some()
        );
        drop(inherited);
    }

    #[test]
    fn recovery_preserves_the_actual_automatic_fallback_and_app() {
        let root = tempfile::tempdir().unwrap();
        let mut writer = SessionWriter::new(root.path(), true, Vec::new()).unwrap();
        writer.set_remote(
            sonafolio_capture::RemoteTarget::System,
            Some("Teams".into()),
            true,
        );
        add_audio(&mut writer, AudioSource::Microphone, 1_600);
        add_audio(&mut writer, AudioSource::System, 1_600);
        writer.checkpoint(Duration::from_millis(100)).unwrap();
        drop(writer);

        let report = recover_library(root.path()).unwrap();
        assert!(
            report.issues.is_empty(),
            "{:?}",
            report
                .issues
                .iter()
                .map(|issue| &issue.error)
                .collect::<Vec<_>>()
        );
        let [path] = report.recovered.as_slice() else {
            panic!(
                "expected one recovered recording, got {:?}",
                report.recovered
            );
        };
        let session: Value = read_optional_json(&path.join("session.json"))
            .unwrap()
            .unwrap();
        assert_eq!(session["app"], "Teams");
        assert_eq!(
            session["devices"]["remote"],
            json!({"mode":"systemMix","app":"Teams","fellBackToSystemMix":true}),
        );
    }

    #[test]
    fn recovery_preserves_a_meeting_source_added_after_a_microphone_only_start() {
        let root = tempfile::tempdir().unwrap();
        let mut writer = SessionWriter::new(root.path(), false, Vec::new()).unwrap();
        add_audio(&mut writer, AudioSource::Microphone, 3_200);
        writer
            .prepare_remote_track(crate::RemoteTarget::Browser)
            .unwrap();
        writer.record_remote_change(
            Duration::from_millis(125),
            &crate::RemoteAudio {
                target: crate::RemoteTarget::Browser,
                ..crate::RemoteAudio::default()
            },
        );
        writer
            .append(
                CapturePacket {
                    source: AudioSource::System,
                    elapsed: Duration::from_millis(125),
                    sample_rate: SAMPLE_RATE,
                    samples: vec![0.4; 1_200],
                },
                Duration::ZERO,
            )
            .unwrap();
        writer.checkpoint(Duration::from_millis(200)).unwrap();
        drop(writer);

        let report = recover_library(root.path()).unwrap();
        let [path] = report.recovered.as_slice() else {
            panic!("expected one recovered recording")
        };
        let session: Value = read_optional_json(&path.join("session.json"))
            .unwrap()
            .unwrap();
        assert_eq!(session["devices"]["remote"]["mode"], "auto");
        assert_eq!(session["sources"], json!(["Local", "Remote"]));
        assert_eq!(
            session["remoteSourceChanges"],
            json!([
                {"atMs":125,"mode":"browserTab","app":null,"fellBackToSystemMix":false}
            ])
        );
        let mut audio = hound::WavReader::open(path.join("remote.wav")).unwrap();
        let samples = audio
            .samples::<i16>()
            .collect::<Result<Vec<_>, _>>()
            .unwrap();
        assert!(samples[..2_000].iter().all(|&sample| sample == 0));
        assert!(samples[2_000..].iter().any(|&sample| sample > 0));
    }

    #[test]
    fn writer_lease_preserves_active_capture_then_scanners_recover_it_once() {
        let root = tempfile::tempdir().unwrap();
        let mut writer = SessionWriter::new(root.path(), true, Vec::new()).unwrap();
        writer.marker(Duration::ZERO, "Recording started.");
        writer.notes = "Mon agenda\nPrivate reflection".into();
        writer.notes_rich = Some(RichNotes {
            spans: vec![sonafolio_notebook::NoteSpan {
                start: 0,
                end: "Mon agenda".len(),
                style: sonafolio_notebook::NoteInlineStyle::Bold,
            }],
            ..RichNotes::default()
        });
        writer.mark_moment(NotebookMoment::new(25, MomentKind::Action, "Send the draft").unwrap());
        add_audio(&mut writer, AudioSource::Microphone, 1_600);
        add_audio(&mut writer, AudioSource::System, 480);
        assert!(
            writer
                .checkpoint(Duration::from_millis(100))
                .unwrap()
                .is_none()
        );
        let stage = writer.stage.clone();
        let id = writer.session_id().to_owned();
        let expected_rich_notes = writer.notes_rich.clone();
        sonafolio_notebook::speaker_hints::save(
            &stage,
            &[sonafolio_notebook::speaker_hints::SpeakerHint {
                name: "Morgan".into(),
                source: "Teams".into(),
                process_id: 17,
                window_handle: 21,
                start_ms: 10,
                end_ms: 70,
            }],
        )
        .unwrap();
        let mut data: Checkpoint = read_optional_json(&stage.join(CHECKPOINT))
            .unwrap()
            .unwrap();
        let caption = spoken_line(
            LineSource::Local,
            5,
            65,
            100,
            "Recovered live words",
            Some("en".into()),
        )
        .unwrap();
        data.caption_bytes = append_captions(&stage.join(CAPTIONS), 0, &[caption]).unwrap();
        let mut legacy_checkpoint = serde_json::to_value(&data).unwrap();
        legacy_checkpoint
            .as_object_mut()
            .unwrap()
            .remove("retention");
        write_json(&stage.join(CHECKPOINT), &legacy_checkpoint).unwrap();
        // A crash before publishing a later checkpoint leaves uncommitted caption bytes.
        OpenOptions::new()
            .append(true)
            .open(stage.join(CAPTIONS))
            .unwrap()
            .write_all(b"{\"uncommitted\":")
            .unwrap();
        let active = recover_library(root.path()).unwrap();
        assert!(active.recovered.is_empty() && active.issues.is_empty());
        assert!(stage.is_dir());
        drop(writer);

        OpenOptions::new()
            .append(true)
            .open(stage.join("local.wav"))
            .unwrap()
            .write_all(&[0x01, 0x02].repeat(640))
            .unwrap();
        let barrier = std::sync::Barrier::new(2);
        let results = thread::scope(|scope| {
            let scan = || {
                barrier.wait();
                recover_library(root.path()).unwrap()
            };
            let first = scope.spawn(scan);
            let second = scope.spawn(scan);
            [first.join().unwrap(), second.join().unwrap()]
        });
        assert_eq!(
            results
                .iter()
                .map(|report| report.recovered.len())
                .sum::<usize>(),
            1
        );
        assert!(results.iter().all(|report| report.issues.is_empty()));
        assert!(!stage.exists());
        let session = root.path().join("sessions").join(&id);
        let book = Notebook::open(&session).unwrap();
        assert!(book.recovered);
        assert_eq!(book.duration_ms, 140);
        assert_eq!(book.audio.len(), 2);
        assert!(
            book.transcript
                .iter()
                .any(|row| row.text == "Recovered live words")
        );
        assert!(
            book.transcript
                .iter()
                .any(|row| row.text.contains("Re-transcribe"))
        );
        assert_eq!(
            hound::WavReader::open(session.join("local.wav"))
                .unwrap()
                .duration(),
            2_240
        );
        let annotations = Notebook::read_annotations(&session).unwrap();
        assert_eq!(annotations.entries[0].text, "Send the draft");
        assert_eq!(annotations.notes, "Mon agenda\nPrivate reflection");
        assert_eq!(annotations.notes_rich, expected_rich_notes);
        let hints = sonafolio_notebook::speaker_hints::load(&session).unwrap();
        assert_eq!(hints.len(), 1);
        assert_eq!(hints[0].name, "Morgan");
        let seal = verify_integrity(&session, &id, "v1").unwrap().unwrap();
        assert_eq!(seal.checked, 5);
        assert!(seal.changed.is_empty() && seal.missing.is_empty());
        assert!(recover_library(root.path()).unwrap().recovered.is_empty());
    }

    #[test]
    fn recovers_good_audio_while_preserving_corrupt_original_and_other_folders() {
        let root = tempfile::tempdir().unwrap();
        let mut writer = SessionWriter::new(root.path(), true, Vec::new()).unwrap();
        add_audio(&mut writer, AudioSource::Microphone, 320);
        writer.checkpoint(Duration::from_millis(20)).unwrap();
        let stage = writer.stage.clone();
        drop(writer);
        fs::write(stage.join("remote.wav"), b"broken header").unwrap();

        let mut other = SessionWriter::new(root.path(), false, Vec::new()).unwrap();
        add_audio(&mut other, AudioSource::Microphone, 480);
        other.checkpoint(Duration::from_millis(30)).unwrap();
        let conflicting_stage = other.stage.clone();
        let existing = other.destination.clone();
        drop(other);
        fs::create_dir(&existing).unwrap();
        fs::write(existing.join("keep.txt"), b"external notebook").unwrap();

        let result = recover_library(root.path()).unwrap();
        assert_eq!(result.recovered.len(), 1);
        assert!(
            result
                .issues
                .iter()
                .any(|issue| issue.path.ends_with(stage.file_name().unwrap()))
        );
        assert_eq!(Notebook::open(&result.recovered[0]).unwrap().audio.len(), 1);
        assert_eq!(
            fs::read(stage.join("remote.wav")).unwrap(),
            b"broken header"
        );
        assert!(conflicting_stage.is_dir());
        assert_eq!(
            fs::read(existing.join("keep.txt")).unwrap(),
            b"external notebook"
        );
    }

    #[test]
    fn publishes_previously_sealed_recording_without_rewriting_the_transcript() {
        let root = tempfile::tempdir().unwrap();
        let mut writer = SessionWriter::new(root.path(), false, Vec::new()).unwrap();
        add_audio(&mut writer, AudioSource::Microphone, 1_600);
        writer.checkpoint(Duration::from_millis(100)).unwrap();
        let stage = writer.stage.clone();
        let checkpoint = fs::read(stage.join(CHECKPOINT)).unwrap();
        let finished = writer
            .finish(
                Duration::from_millis(100),
                None,
                &AtomicBool::new(false),
                || {},
            )
            .unwrap()
            .path;
        let transcript = fs::read(finished.join("transcript.jsonl")).unwrap();
        let seal = fs::read(finished.join("manifest.json")).unwrap();
        fs::rename(&finished, &stage).unwrap();
        fs::write(stage.join(CHECKPOINT), checkpoint).unwrap();
        let result = recover_library(root.path()).unwrap();
        assert_eq!(result.recovered.len(), 1);
        assert!(result.issues.is_empty());
        assert_eq!(
            fs::read(finished.join("transcript.jsonl")).unwrap(),
            transcript
        );
        assert_eq!(fs::read(finished.join("manifest.json")).unwrap(), seal);
        assert!(!finished.join(CHECKPOINT).exists());
        assert!(!stage.exists());
    }

    #[test]
    fn recovers_interrupted_flac_and_prunes_a_sealed_stages_redundant_wav() {
        let root = tempfile::tempdir().unwrap();
        let mut writer = SessionWriter::new_with_retention(
            root.path(),
            false,
            Vec::new(),
            AudioRetention::Flac,
            None,
            LocalIdentity::default(),
        )
        .unwrap();
        add_audio(&mut writer, AudioSource::Microphone, 1_600);
        writer.checkpoint(Duration::from_millis(100)).unwrap();
        let stage = writer.stage.clone();
        let id = writer.session_id().to_owned();
        let original_pcm = fs::read(stage.join("local.wav")).unwrap();
        let checkpoint = fs::read(stage.join(CHECKPOINT)).unwrap();
        drop(writer);
        // A crash during encoding can leave an incomplete, unpublished output beside the WAV.
        let unfinished = stage.join(format!("{}torn", crate::flac::TEMP_FILE_PREFIX));
        fs::write(unfinished, b"fLaC\x80").unwrap();

        let report = recover_library(root.path()).unwrap();
        assert!(report.issues.is_empty());
        let sealed = &report.recovered[0];
        assert!(sealed.join("local.flac").is_file());
        assert!(!sealed.join("local.wav").exists());
        assert!(!stage.exists());
        let notebook = Notebook::open(sealed).unwrap();
        assert_eq!(notebook.audio, [sealed.join("local.flac")]);
        let integrity = verify_integrity(sealed, &id, "v1").unwrap().unwrap();
        assert_eq!(integrity.checked, 4);
        assert!(integrity.changed.is_empty() && integrity.missing.is_empty());

        // Model termination after writing the seal but before removing the encoding input.
        fs::rename(sealed, &stage).unwrap();
        fs::write(stage.join("local.wav"), original_pcm).unwrap();
        fs::write(stage.join(CHECKPOINT), checkpoint).unwrap();
        let finalized = recover_library(root.path()).unwrap();
        assert_eq!(finalized.recovered.as_slice(), std::slice::from_ref(sealed));
        assert!(finalized.issues.is_empty());
        assert!(!sealed.join("local.wav").exists());
    }

    #[test]
    fn transcript_only_recovery_restores_words_without_an_audio_file() {
        let root = tempfile::tempdir().unwrap();
        let mut writer = SessionWriter::new_with_retention(
            root.path(),
            true,
            Vec::new(),
            AudioRetention::TranscriptOnly,
            None,
            LocalIdentity::default(),
        )
        .unwrap();
        add_audio(&mut writer, AudioSource::Microphone, 1_600);
        add_audio(&mut writer, AudioSource::System, 1_600);
        writer.checkpoint(Duration::from_millis(100)).unwrap();
        let stage = writer.stage.clone();
        assert!(!stage.join("local.wav").exists());
        assert!(!stage.join("remote.wav").exists());
        let mut checkpoint: Checkpoint = read_optional_json(&stage.join(CHECKPOINT))
            .unwrap()
            .unwrap();
        let caption = spoken_line(
            LineSource::Remote,
            8,
            92,
            100,
            "Keep this meeting text",
            Some("en".into()),
        )
        .unwrap();
        checkpoint.caption_bytes = append_captions(&stage.join(CAPTIONS), 0, &[caption]).unwrap();
        write_json(&stage.join(CHECKPOINT), &checkpoint).unwrap();
        drop(writer);

        let report = recover_library(root.path()).unwrap();
        assert!(report.issues.is_empty());
        let recovered = &report.recovered[0];
        let book = Notebook::open(recovered).unwrap();
        assert!(book.audio.is_empty());
        assert!(
            book.transcript
                .iter()
                .any(|row| row.text == "Keep this meeting text")
        );
        let session: Value = read_optional_json(&recovered.join("session.json"))
            .unwrap()
            .unwrap();
        assert_eq!(session["sources"], json!(["Local", "Remote"]));
        assert_eq!(session["retainedAudioSources"], json!([]));
    }
}
