//! Creates a new, immutable transcript version from audio retained in a finalized session.
//!
//! The version directory is staged beside its final destination. It is published before the
//! session record is atomically updated, and is removed on every pre-commit failure. Existing
//! audio and transcript versions are never rewritten.

use hound::{SampleFormat, WavSpec, WavWriter};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sonafolio_notebook::{
    Notebook, SpeakerSpan, TimedWord, build_timed_lines, stage_current_session_text, vocabulary,
};
use sonafolio_speech::{Configuration, Runtime, Segment, Transcriber, Transcript};
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    fs::{self, File},
    io::{self, BufWriter, Read, Write},
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
    time::SystemTime,
};
use symphonia::{
    core::{
        codecs::audio::AudioDecoderOptions,
        errors::Error as SymphoniaError,
        formats::{FormatOptions, probe::Hint},
        io::MediaSourceStream,
        meta::MetadataOptions,
    },
    default::{get_codecs, get_probe},
};
use time::{OffsetDateTime, UtcOffset, format_description::well_known::Rfc3339};

const SAMPLE_RATE: u32 = 16_000;

#[derive(Debug)]
pub struct Retranscribed {
    pub version: String,
    pub warning: Option<String>,
    pub used_whisper_fallback: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ProgressPhase {
    Preparing,
    Transcribing,
    Saving,
    Complete,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Progress {
    pub phase: ProgressPhase,
    pub percent: Option<u8>,
}

enum Update {
    Source(&'static str),
    Progress(Progress),
}

fn report_progress(mut report: impl FnMut(Progress)) -> impl FnMut(Update) {
    let mut previous = None;
    move |update| {
        if let Update::Progress(progress) = update
            && previous != Some(progress)
        {
            previous = Some(progress);
            report(progress);
        }
    }
}

/// Progress is emitted once before each retained source is decoded and transcribed.
/// `session_dir` must be a finalized session directory containing session.json.
pub fn retranscribe(
    session_dir: &Path,
    config: &Configuration,
    cancelled: &AtomicBool,
    mut progress: impl FnMut(&str),
) -> io::Result<Retranscribed> {
    retranscribe_inner(
        session_dir,
        config,
        cancelled,
        &mut |update| {
            if let Update::Source(source) = update {
                progress(source);
            }
        },
        None,
    )
}

pub fn retranscribe_with_progress(
    session_dir: &Path,
    config: &Configuration,
    cancelled: &AtomicBool,
    progress: impl FnMut(Progress),
) -> io::Result<Retranscribed> {
    retranscribe_inner(
        session_dir,
        config,
        cancelled,
        &mut report_progress(progress),
        None,
    )
}

/// Re-transcribes a freshly captured session only while its original transcript is still the
/// sole, unedited version. Returns `Ok(None)` when there is no retained audio, the selected model
/// already decoded the retained audio offline, or a user choice already exists.
pub fn retranscribe_automatically(
    session_dir: &Path,
    config: &Configuration,
    cancelled: &AtomicBool,
) -> io::Result<Option<Retranscribed>> {
    retranscribe_automatically_with_progress(session_dir, config, cancelled, |_| {})
}

pub fn retranscribe_automatically_with_progress(
    session_dir: &Path,
    config: &Configuration,
    cancelled: &AtomicBool,
    progress: impl FnMut(Progress),
) -> io::Result<Option<Retranscribed>> {
    retranscribe_after_capture(session_dir, config, cancelled, &[], progress)
}

/// Use only the just-finished meeting's remote voice windows when breaking
/// timed lines. The saved version never inherits live identity suggestions.
pub fn retranscribe_after_capture(
    session_dir: &Path,
    config: &Configuration,
    cancelled: &AtomicBool,
    remote_voices: &[crate::LiveSpeakerSpan],
    progress: impl FnMut(Progress),
) -> io::Result<Option<Retranscribed>> {
    if !automatic_refinement_needed(session_dir, config)? {
        return Ok(None);
    }
    let result = retranscribe_inner(
        session_dir,
        config,
        cancelled,
        &mut report_progress(progress),
        Some(remote_voices),
    );
    result.map(Some)
}

/// Whether this session is safe and useful for automatic post-recording refinement.
pub fn automatic_refinement_needed(session_dir: &Path, config: &Configuration) -> io::Result<bool> {
    let session_dir = session_dir.canonicalize()?;
    let session: Value = serde_json::from_slice(&fs::read(session_dir.join("session.json"))?)
        .map_err(invalid_json)?;
    automatic_refinement_safe(&session_dir, &session, config)
}

/// A separate marker survives an app restart without changing sealed notebook metadata.
pub fn mark_automatic_refinement_pending(session_dir: &Path) -> io::Result<()> {
    use std::fs::OpenOptions;
    use std::io::ErrorKind;

    let marker = session_dir.join(".sonafolio-refinement-pending");
    match OpenOptions::new().write(true).create_new(true).open(marker) {
        Ok(file) => file.sync_all(),
        Err(error) if error.kind() == ErrorKind::AlreadyExists => Ok(()),
        Err(error) => Err(error),
    }
}

pub fn automatic_refinement_pending(session_dir: &Path) -> bool {
    session_dir.join(".sonafolio-refinement-pending").is_file()
}

pub fn clear_automatic_refinement_pending(session_dir: &Path) -> io::Result<()> {
    match fs::remove_file(session_dir.join(".sonafolio-refinement-pending")) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error),
    }
}

pub const DEFERRED_TRANSCRIPTION: &str = ".sonafolio-transcription-pending";

/// A permanent input problem specific to automatic or manual refinement.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RefinementInputError {
    InvalidVersions,
    InvalidSources,
    MissingTrack(&'static str),
}

impl std::fmt::Display for RefinementInputError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InvalidVersions => write!(f, "Session transcript versions are invalid"),
            Self::InvalidSources => write!(f, "Session retained audio sources are invalid"),
            Self::MissingTrack(source) => write!(
                f,
                "Retained {source} audio is missing; the original transcript was preserved."
            ),
        }
    }
}

impl std::error::Error for RefinementInputError {}

// A missing legacy versions field is equivalent to an empty history. A present
// field must be an array, so publication never replaces malformed metadata.
fn version_history(session: &Value) -> io::Result<&[Value]> {
    match session.get("versions") {
        None => Ok(&[]),
        Some(Value::Array(versions)) => Ok(versions),
        Some(_) => Err(io::Error::new(
            io::ErrorKind::InvalidData,
            RefinementInputError::InvalidVersions,
        )),
    }
}

// A missing source list predates retainedAudioSources. Explicit source lists
// are authoritative, including intentionally empty and single-track sessions.
fn retained_audio_paths(
    session_dir: &Path,
    session: &Value,
) -> io::Result<Vec<(&'static str, PathBuf)>> {
    let sources = match session.get("retainedAudioSources") {
        None | Some(Value::Null) => None,
        Some(Value::Array(sources)) => {
            if sources
                .iter()
                .any(|source| !matches!(source.as_str(), Some("Local" | "Remote")))
            {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    RefinementInputError::InvalidSources,
                ));
            }
            Some(sources)
        }
        Some(_) => {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                RefinementInputError::InvalidSources,
            ));
        }
    };
    let mut tracks = Vec::new();
    for source in ["Local", "Remote"] {
        let declared = sources
            .is_some_and(|sources| sources.iter().any(|entry| entry.as_str() == Some(source)));
        if sources.is_some() && !declared {
            continue;
        }
        let stem = source.to_ascii_lowercase();
        let mut path = None;
        for extension in ["flac", "wav"] {
            let candidate = session_dir.join(format!("{stem}.{extension}"));
            match fs::metadata(&candidate) {
                Ok(metadata) if metadata.is_file() => {
                    path = Some(candidate);
                    break;
                }
                Ok(_) => {}
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(error) => return Err(error),
            }
        }
        if let Some(path) = path {
            tracks.push((source, path));
        } else if declared {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                RefinementInputError::MissingTrack(source),
            ));
        }
    }
    Ok(tracks)
}

fn automatic_refinement_safe(
    session_dir: &Path,
    session: &Value,
    config: &Configuration,
) -> io::Result<bool> {
    let versions = version_history(session)?;
    if session.get("endedAtUtc").is_none_or(Value::is_null)
        || session
            .get("activeVersion")
            .and_then(Value::as_str)
            .is_some_and(|version| version != "v1")
        || !versions.is_empty()
    {
        return Ok(false);
    }
    if session
        .get("retainedAudioSources")
        .is_none_or(Value::is_null)
    {
        return Ok(false);
    }
    let retained_audio = retained_audio_paths(session_dir, session)?;
    if retained_audio.is_empty() {
        return Ok(false);
    }

    let current_weights = session["weightsFile"].as_str().unwrap_or_default();
    let current_model = session["model"].as_str().unwrap_or_default();
    let current_backend = session["backend"].as_str().unwrap_or_default();
    let chosen_model = config.model.file_name().map(|name| name.to_string_lossy());
    let already_used = match config.runtime {
        // The managed FastFlowLM route currently has one pinned model.
        Runtime::FastFlowLmWhisper { .. } => {
            (current_backend.is_empty() || current_backend == "npu")
                && (current_model.is_empty() || current_model == "whisper-v3:turbo")
                && current_weights == "model.q4nx"
        }
        _ => chosen_model.as_deref() == Some(current_weights),
    };
    let missing_transcript = session["segmentCount"].as_u64() == Some(0)
        && session_dir.join(DEFERRED_TRANSCRIPTION).is_file();
    // A final pass can improve a live decode with the same weights. Recorded
    // sessions with unknown provenance or only offline text keep their v1.
    let live_whisper = session["origin"] == "recorded"
        && session["segmentCount"]
            .as_u64()
            .is_some_and(|count| count > 0)
        && session["liveTranscriptSources"]
            .as_array()
            .is_some_and(|sources| {
                sources.iter().any(|source| {
                    source.as_str().is_some_and(|name| {
                        retained_audio.iter().any(|(source, _)| *source == name)
                    })
                })
            })
        && !session_dir.join(DEFERRED_TRANSCRIPTION).exists()
        && matches!(
            config.runtime,
            Runtime::WhisperCpp { .. } | Runtime::WhisperCppCoreMl
        );
    if already_used && !missing_transcript && !live_whisper {
        return Ok(false);
    }

    // Root edits and speaker assignments are user-visible choices. A fresh recording has neither;
    // any content here is enough to leave the active transcript untouched.
    for path in [
        session_dir.join("edits.json"),
        session_dir.join("speakers.json"),
    ] {
        if path.exists() {
            let bytes = fs::read(path)?;
            if !bytes.is_empty() {
                return Ok(false);
            }
        }
    }
    Ok(true)
}

// A session's segment count includes unlabeled speech. Confirm the same
// language in v1 on every retained track before overriding Detect.
fn live_meeting_language(session: &Value, path: &Path, sources: &[&str]) -> Option<String> {
    use sonafolio_speech::catalog::LanguagePreference;
    use std::io::{BufRead, BufReader};
    let language: LanguagePreference =
        serde_json::from_value(session.get("language")?.clone()).ok()?;
    let code = language.code()?;
    let mut counts = vec![0; sources.len()];
    let file = File::open(path).ok()?;
    for row in BufReader::new(file).lines() {
        let row: Value = serde_json::from_str(&row.ok()?).ok()?;
        if row["kind"] != "segment" {
            continue;
        }
        let Some(index) = sources.iter().position(|source| row["source"] == *source) else {
            continue;
        };
        if row["lang"].is_null() {
            continue;
        }
        let observed: LanguagePreference = serde_json::from_value(row["lang"].clone()).ok()?;
        if observed.code() != Some(code) {
            return None;
        }
        counts[index] += 1;
    }
    (!counts.is_empty() && counts.iter().all(|count| *count >= 3)).then(|| code.to_owned())
}

fn retranscribe_inner(
    session_dir: &Path,
    config: &Configuration,
    cancelled: &AtomicBool,
    progress: &mut impl FnMut(Update),
    capture: Option<&[crate::LiveSpeakerSpan]>,
) -> io::Result<Retranscribed> {
    let automatic = capture.is_some();
    let session_dir = session_dir.canonicalize()?;
    let session_path = session_dir.join("session.json");
    let initial_bytes = fs::read(&session_path)?;
    let session: Value = serde_json::from_slice(&initial_bytes).map_err(invalid_json)?;
    let session_id = string(&session, "id")?;
    if !portable_component(session_id) {
        return Err(invalid("Invalid session id"));
    }
    if session.get("endedAtUtc").is_none_or(Value::is_null) {
        return Err(invalid("This recording has not finished"));
    }

    let previous_versions = version_history(&session)?.to_vec();
    let legs = retained_audio_paths(&session_dir, &session)?;
    let expected_legs = legs.clone();
    if legs.is_empty() {
        return Err(invalid("No retained audio found for this session"));
    }

    check_cancelled(cancelled)?;
    let version_number = next_version_number(&session, &session_dir)?;
    let model_slug = model_slug(&config.model);
    let version_id = format!("v{version_number}-{model_slug}-{}", local_date());
    if !portable_component(&version_id) {
        return Err(invalid("Invalid transcript version id"));
    }
    let versions_dir = session_dir.join("versions");
    fs::create_dir_all(&versions_dir)?;
    let version_dir = versions_dir.join(&version_id);
    if version_dir.exists() {
        return Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            "Transcript version already exists",
        ));
    }
    let stage_dir = tempfile::Builder::new()
        .prefix(".retranscribe-")
        .tempdir_in(&versions_dir)?;
    let stage = stage_dir.path();
    let meta_path = session_dir.join("meta.json");
    let meta_before = fs::read(&meta_path).ok();
    let collections = match (
        vocabulary::session_library(&session_dir),
        meta_before
            .as_deref()
            .and_then(|bytes| serde_json::from_slice::<Value>(bytes).ok()),
    ) {
        (Some(library), Some(meta)) => {
            let ids = meta["matterIds"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect::<Vec<_>>();
            vocabulary::collections(library, &ids)
        }
        _ => Vec::new(),
    };
    let global = vocabulary::local_vocabulary();
    let mut local_config = config.clone();
    // Manual Detect must be able to correct a wrongly labelled original.
    // Cohere needs a confirmed language, so manual Detect goes to Whisper.
    if automatic
        && local_config.language.is_none()
        && matches!(
            local_config.runtime,
            Runtime::WhisperCpp { .. } | Runtime::WhisperCppCoreMl | Runtime::Cohere { .. }
        )
    {
        let sources: Vec<_> = legs.iter().map(|(source, _)| *source).collect();
        local_config.language =
            live_meeting_language(&session, &session_dir.join("transcript.jsonl"), &sources);
    }
    crate::apply_vocabulary_prompt(&mut local_config, &global, &collections);
    let vocabulary_applied = config.prompt.is_none() && local_config.prompt.is_some();
    let corrections = vocabulary::Corrections::with_global(Some(&global), &collections);
    let root_manifest_path = session_dir.join("manifest.json");
    let root_manifest_before = fs::read(&root_manifest_path).ok();
    let mut cohere_failed = false;
    let mut cohere_fallback = match &local_config.runtime {
        Runtime::Cohere { fallback, .. } => {
            let mut fallback = (**fallback).clone();
            fallback.language = local_config.language.clone();
            Some(fallback)
        }
        _ => None,
    };

    let result = (|| {
        progress(Update::Progress(Progress {
            phase: ProgressPhase::Preparing,
            percent: None,
        }));
        let scratch = tempfile::tempdir()?;
        let mut prepared = Vec::new();
        let mut total_duration = 0u64;
        for (source, audio_path) in legs {
            check_cancelled(cancelled)?;
            let cohere = matches!(local_config.runtime, Runtime::Cohere { .. });
            let wav_path = if audio_path
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("wav"))
            {
                let wav = match hound::WavReader::open(&audio_path) {
                    Ok(wav) => wav,
                    Err(error) => {
                        if cohere {
                            cohere_failed = true;
                        }
                        return Err(io::Error::other(error));
                    }
                };
                let spec = wav.spec();
                if !cohere
                    || (spec.sample_rate == SAMPLE_RATE
                        && spec.channels == 1
                        && spec.bits_per_sample == 16
                        && spec.sample_format == SampleFormat::Int)
                {
                    audio_path
                } else {
                    let path = scratch.path().join(format!("{source}.wav"));
                    if let Err(error) = decode_audio(&audio_path, &path, cancelled) {
                        if cohere {
                            cohere_failed = true;
                        }
                        return Err(error);
                    }
                    path
                }
            } else {
                let path = scratch.path().join(format!("{source}.wav"));
                if let Err(error) = decode_audio(&audio_path, &path, cancelled) {
                    if cohere {
                        cohere_failed = true;
                    }
                    return Err(error);
                }
                path
            };
            let wav = match hound::WavReader::open(&wav_path) {
                Ok(wav) => wav,
                Err(error) => {
                    if cohere {
                        cohere_failed = true;
                    }
                    return Err(io::Error::other(error));
                }
            };
            let duration = u64::from(wav.duration())
                .saturating_mul(1000)
                .checked_div(u64::from(wav.spec().sample_rate))
                .unwrap_or_default();
            prepared.push((source, wav_path, duration));
            total_duration = total_duration.saturating_add(duration);
        }
        let reference = Notebook::open_version(&session_dir, "v1").ok();
        let mut done = 0u64;
        let mut lines = Vec::new();
        let mut detected_languages = Vec::new();
        let mut actual_model = String::new();
        let mut weights_file = Value::Null;
        let mut backend = String::new();
        let mut transcriber = Transcriber::new(&local_config);
        let mut cohere_session = match &local_config.runtime {
            Runtime::Cohere { .. } => {
                if !local_config
                    .language
                    .as_deref()
                    .is_some_and(sonafolio_speech::cohere::supports_language)
                {
                    cohere_failed = true;
                    return Err(invalid(
                        "Cohere needs a supported, reliably identified meeting language.",
                    ));
                }
                match sonafolio_speech::cohere::Session::start(&local_config, cancelled) {
                    Ok(session) => Some(session),
                    Err(error) => {
                        cohere_failed = true;
                        return Err(error);
                    }
                }
            }
            _ => None,
        };
        let mut generated_assignments: BTreeMap<String, BTreeMap<String, Value>> = BTreeMap::new();
        for (source, wav_path, duration) in prepared {
            check_cancelled(cancelled)?;
            progress(Update::Source(source));
            progress(Update::Progress(Progress {
                phase: ProgressPhase::Transcribing,
                percent: None,
            }));
            let mut last = done;
            let mut report = |at: u64| {
                let processed = done.saturating_add(at.min(duration));
                if processed >= last && total_duration > 0 {
                    last = processed;
                    let percent = processed
                        .saturating_mul(100)
                        .checked_div(total_duration)
                        .unwrap_or_default()
                        .min(99) as u8;
                    progress(Update::Progress(Progress {
                        phase: ProgressPhase::Transcribing,
                        percent: Some(percent),
                    }));
                }
            };
            let cohere_output = if let Some(session) = cohere_session.as_mut() {
                match session.transcribe(&wav_path, cancelled, &mut |percent| {
                    report(duration.saturating_mul(u64::from(percent)) / 100)
                }) {
                    Ok(output) => Some(output),
                    Err(error) => {
                        cohere_failed = true;
                        return Err(error);
                    }
                }
            } else {
                None
            };
            let mut transcript = if cohere_output.is_none() {
                Some(transcriber.transcribe_offline_file(
                    &wav_path,
                    cancelled,
                    false,
                    &mut |percent| report(duration.saturating_mul(u64::from(percent)) / 100),
                )?)
            } else {
                None
            };
            if let Some(transcript) = transcript.as_mut() {
                repair_suspect_output(
                    &mut transcriber,
                    transcript,
                    source,
                    &wav_path,
                    duration,
                    reference.as_ref(),
                    cancelled,
                )?;
            }
            let cohere_language = if cohere_output.is_some() {
                local_config.language.clone()
            } else {
                None
            };
            let transcript_language = transcript
                .as_ref()
                .and_then(|t| t.language.clone())
                .or(cohere_language);
            let segments: Vec<Segment> = if let Some(output) = cohere_output.as_ref() {
                output
                    .words
                    .iter()
                    .map(|word| Segment {
                        text: word.text.clone(),
                        start_ms: word.start_ms,
                        end_ms: word.end_ms,
                    })
                    .collect()
            } else {
                transcript
                    .as_ref()
                    .unwrap()
                    .segments
                    .iter()
                    .map(|segment| Segment {
                        text: segment.text.clone(),
                        start_ms: segment.start_ms,
                        end_ms: segment.end_ms,
                    })
                    .collect()
            };
            if automatic
                && let Some(reference) = reference.as_ref()
                && let Some(audio) = AudioPresence::scan(&wav_path, cancelled)?
                && significant_missing_intervals(
                    &segments,
                    &reference.transcript,
                    source,
                    duration,
                    &audio,
                )
            {
                if cohere_output.is_some() {
                    cohere_failed = true;
                }
                return Err(invalid(&format!(
                    "{source} audio is missing substantial previously transcribed speech; the original transcript was preserved."
                )));
            }
            if let Some(language) = transcript_language.as_ref()
                && !detected_languages.contains(language)
            {
                detected_languages.push(language.clone());
            }
            if let Some(output) = cohere_output {
                if let Runtime::Cohere { nano, .. } = config.runtime {
                    actual_model = if nano {
                        "cohere-transcribe-2-nano"
                    } else {
                        "cohere-transcribe-2-standard"
                    }
                    .into();
                }
                weights_file = Value::String(
                    config
                        .model
                        .file_name()
                        .unwrap_or_default()
                        .to_string_lossy()
                        .into_owned(),
                );
                let device = cohere_session.as_ref().map_or_else(
                    || "unknown".to_owned(),
                    |session| session.device().to_owned(),
                );
                crate::record_backend(&mut backend, &device);
                let live_turns = capture.filter(|voices| source == "Remote" && !voices.is_empty());
                let spans = if let Some(voices) = live_turns {
                    anonymous_turns(voices)
                } else if automatic {
                    reference
                        .as_ref()
                        .map_or_else(Vec::new, |book| speaker_spans(book, source))
                } else {
                    Vec::new()
                };
                match cohere_lines(
                    &output,
                    source,
                    duration,
                    transcript_language.as_deref(),
                    &spans,
                    live_turns.is_none(),
                ) {
                    Ok(rows) => lines.extend(rows),
                    Err(error) => {
                        cohere_failed = true;
                        return Err(error);
                    }
                }
            } else if let Some(transcript) = transcript {
                actual_model = transcript.model.clone();
                weights_file = Value::String(transcript.weights_file.clone());
                crate::record_backend(&mut backend, &transcript.backend);
                for segment in transcript.segments {
                    push_line(
                        &mut lines,
                        source,
                        segment.start_ms,
                        segment.end_ms,
                        &segment.text,
                        transcript.language.as_deref().filter(|l| *l != "mixed"),
                    );
                }
            }
            report(duration);
            done = done.saturating_add(duration);
        }
        check_cancelled(cancelled)?;
        progress(Update::Progress(Progress {
            phase: ProgressPhase::Saving,
            percent: None,
        }));
        if lines.is_empty() {
            return Err(invalid(
                "No speech was transcribed. The previous version was preserved.",
            ));
        }
        lines.sort_by(|a, b| {
            a["startMs"]
                .as_u64()
                .cmp(&b["startMs"].as_u64())
                .then_with(|| {
                    source_rank(a["source"].as_str()).cmp(&source_rank(b["source"].as_str()))
                })
        });
        generated_assignments.clear();
        for (index, line) in lines.iter_mut().enumerate() {
            line["seq"] = json!(index + 1);
            if let Some(cluster) = line["speakerClusterKey"].as_str()
                && let Some(source) = line["source"].as_str()
            {
                generated_assignments
                    .entry(source.to_owned())
                    .or_default()
                    .insert((index + 1).to_string(), json!(cluster));
            }
        }
        write_jsonl(&stage.join("transcript.jsonl"), &lines)?;
        if !generated_assignments.is_empty() {
            write_json(
                &stage.join("speakers.json"),
                &json!({
                    "schemaVersion":1,
                    "assignments":generated_assignments,
                    "pinned":{},"names":{},
                    "diarisedSources":generated_assignments.keys().collect::<Vec<_>>(),
                    "method":"inherited-live-turns",
                }),
            )?;
        }
        write_json(
            &stage.join("edits.json"),
            &json!({"schemaVersion":1,"corrections":{},"splits":{},"insertions":{}}),
        )?;
        let plain = lines
            .iter()
            .map(|line| {
                format!(
                    "[{}] {}: {}\n",
                    format_ms(line["startMs"].as_u64().unwrap_or(0)),
                    line["source"].as_str().unwrap_or("System"),
                    corrections.apply(line["text"].as_str().unwrap_or(""))
                )
            })
            .collect::<String>();
        write_synced(&stage.join("transcript.txt"), plain.as_bytes())?;
        write_synced(
            &stage.join("transcript.md"),
            format!("# Transcript\n\n{plain}").as_bytes(),
        )?;
        let mut current = session.clone();
        let default_language = string(&session, "language").unwrap_or("");
        let language = if detected_languages.len() > 1 {
            "mixed".to_owned()
        } else {
            detected_languages
                .first()
                .cloned()
                .unwrap_or_else(|| default_language.to_owned())
        };
        let mut entry = json!({
            "id":version_id,
            "model":if actual_model.is_empty() {
                config.model.display().to_string()
            } else { actual_model },
            "weightsFile":weights_file,
            "backend":backend,
            "language":language,
            "createdAtUtc":utc_now()?,
            "vocabularyApplied":vocabulary_applied,
        });
        if matches!(config.runtime, Runtime::Cohere { .. }) {
            entry["engine"] = json!("transcribe.cpp");
            entry["quantization"] = json!("Q8_0");
        }
        let mut updated_versions = previous_versions;
        updated_versions.push(entry);
        current["versions"] = json!(updated_versions);
        current["activeVersion"] = json!(version_id);
        let pending_session_bytes = json_bytes(&current)?;
        let seal_time = utc_now()?;
        let mut sealed = Vec::new();
        sealed.push(seal_bytes(
            "session.json",
            &pending_session_bytes,
            &seal_time,
        ));
        if meta_path.is_file() {
            sealed.push(seal_file_named("meta.json", &meta_path)?);
        }
        for name in [
            "transcript.jsonl",
            "edits.json",
            "transcript.md",
            "transcript.txt",
        ] {
            let path = stage.join(name);
            sealed.push(seal_file_named(
                &format!("versions/{version_id}/{name}"),
                &path,
            )?);
        }
        if stage.join("speakers.json").is_file() {
            sealed.push(seal_file_named(
                &format!("versions/{version_id}/speakers.json"),
                &stage.join("speakers.json"),
            )?);
        }
        // Retained audio is carried forward from the root seal. This preserves the .NET cost gate
        // and avoids rescanning large audio files for every transcript version.
        if let Some(root_manifest) = root_manifest_before
            .as_deref()
            .and_then(|bytes| serde_json::from_slice::<Value>(bytes).ok())
            && let Some(root_files) = root_manifest.get("files").and_then(Value::as_array)
        {
            for file in root_files {
                let Some(name) = file.get("name").and_then(Value::as_str) else {
                    continue;
                };
                if matches!(
                    name,
                    "local.flac" | "local.wav" | "remote.flac" | "remote.wav"
                ) && session_dir.join(name).is_file()
                {
                    sealed.push(file.clone());
                }
            }
        }
        sealed.sort_by(|left, right| left["name"].as_str().cmp(&right["name"].as_str()));
        let manifest = json!({
            "schemaVersion":1,
            "sessionId":session_id,
            "versionId":version_id,
            "writtenAtUtc":seal_time,
            "files":sealed,
        });
        write_json(&stage.join("manifest.json"), &manifest)?;

        let warning = publish_version(Publication {
            session_dir: &session_dir,
            session_path: &session_path,
            meta_path: &meta_path,
            root_manifest_path: &root_manifest_path,
            initial_bytes: &initial_bytes,
            meta_before: meta_before.as_deref(),
            root_manifest_before: root_manifest_before.as_deref(),
            session: &session,
            expected_legs: &expected_legs,
            config,
            automatic,
            cancelled,
            stage,
            version_dir: &version_dir,
            version_id: &version_id,
            pending_session_bytes: &pending_session_bytes,
            updated_versions: &updated_versions,
        })?;
        Ok(Retranscribed {
            version: version_id.clone(),
            warning,
            used_whisper_fallback: false,
        })
    })();

    match result {
        Ok(result) => {
            progress(Update::Progress(Progress {
                phase: ProgressPhase::Complete,
                percent: Some(100),
            }));
            Ok(result)
        }
        Err(error) => {
            if cohere_failed
                && error.kind() != io::ErrorKind::Interrupted
                && let Some(fallback) = cohere_fallback.take()
                && !matches!(fallback.runtime, Runtime::Cohere { .. })
            {
                return match retranscribe_inner(
                    &session_dir,
                    &fallback,
                    cancelled,
                    progress,
                    capture,
                ) {
                    Ok(mut result) => {
                        // Retain publication warnings, especially seal failures.
                        result.used_whisper_fallback = true;
                        Ok(result)
                    }
                    Err(fallback_error) => Err(io::Error::new(
                        fallback_error.kind(),
                        format!(
                            "Cohere failed: {error}; the configured fallback also failed: {fallback_error}"
                        ),
                    )),
                };
            }
            Err(error)
        }
    }
}

struct Publication<'a> {
    session_dir: &'a Path,
    session_path: &'a Path,
    meta_path: &'a Path,
    root_manifest_path: &'a Path,
    initial_bytes: &'a [u8],
    meta_before: Option<&'a [u8]>,
    root_manifest_before: Option<&'a [u8]>,
    session: &'a Value,
    expected_legs: &'a [(&'static str, PathBuf)],
    config: &'a Configuration,
    automatic: bool,
    cancelled: &'a AtomicBool,
    stage: &'a Path,
    version_dir: &'a Path,
    version_id: &'a str,
    pending_session_bytes: &'a [u8],
    updated_versions: &'a [Value],
}

// Own the publication state and its rollback together. A published directory
// survives an ambiguous pointer write so a competing writer cannot lose data.
fn publish_version(input: Publication<'_>) -> io::Result<Option<String>> {
    let Publication {
        session_dir,
        session_path,
        meta_path,
        root_manifest_path,
        initial_bytes,
        meta_before,
        root_manifest_before,
        session,
        expected_legs,
        config,
        automatic,
        cancelled,
        stage,
        version_dir,
        version_id,
        pending_session_bytes,
        updated_versions,
    } = input;
    let mut published = false;
    let mut committed = false;
    let mut preserve_published = false;
    let mut warning = None;
    let result: io::Result<()> = (|| {
        // Caller-visible lock lets Rust correction and activation writes serialize through the
        // same stable sibling lock. Byte snapshots also detect external .NET writers.
        let _lock = sonafolio_notebook::lock_session(session_dir)?;
        if fs::read(session_path)? != initial_bytes
            || fs::read(meta_path).ok().as_deref() != meta_before
            || fs::read(root_manifest_path).ok().as_deref() != root_manifest_before
        {
            return Err(io::Error::new(
                io::ErrorKind::WouldBlock,
                "Session metadata changed during re-transcription; retry to avoid overwriting it",
            ));
        }
        if automatic && !automatic_refinement_safe(session_dir, session, config)? {
            return Err(io::Error::new(
                io::ErrorKind::WouldBlock,
                "A user choice changed during automatic refinement; the active transcript was preserved",
            ));
        }
        // Ensure the selected file paths still resolve to the inputs that were transcribed.
        if retained_audio_paths(session_dir, session)? != expected_legs {
            return Err(io::Error::new(
                io::ErrorKind::WouldBlock,
                "The selected retained audio files changed during re-transcription; the original transcript was preserved",
            ));
        }
        check_cancelled(cancelled)?;

        // The folder is complete before session.json points at it. If pointer replacement fails,
        // remove it only when a read confirms no competing writer changed the pointer.
        fs::rename(stage, version_dir)?;
        published = true;
        // session.txt is a session-level document and can contain a saved
        // summary from .NET. Generate it only when the notebook has no copy.
        let session_text = session_dir.join("session.txt");
        let projection = match fs::symlink_metadata(&session_text) {
            Ok(_) => None,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                let notebook = Notebook::project_pending_session(
                    session_dir,
                    version_id,
                    pending_session_bytes,
                )?;
                Some(stage_current_session_text(session_dir, &notebook)?)
            }
            Err(error) => return Err(error),
        };
        check_cancelled(cancelled)?;
        match atomic_write_bytes(session_path, pending_session_bytes) {
            Ok(()) => committed = true,
            Err(error) => match fs::read(session_path) {
                Ok(bytes) if bytes == pending_session_bytes => committed = true,
                Ok(bytes) if bytes == initial_bytes => {
                    let _ = fs::remove_dir_all(version_dir);
                    published = false;
                    return Err(error);
                }
                _ => {
                    preserve_published = true;
                    return Err(error);
                }
            },
        }

        // Session metadata is now committed. Refresh only hashes matching the exact pre-commit
        // bytes in other seals; a mismatching prior hash remains a tamper finding.
        let mut version_ids = vec!["v1".to_owned()];
        version_ids.extend(
            updated_versions
                .iter()
                .filter_map(|v| v.get("id")?.as_str().map(str::to_owned)),
        );
        if let Err(error) = sonafolio_notebook::refresh_seals(
            session_dir,
            &version_ids,
            Path::new("session.json"),
            Some(initial_bytes),
        ) {
            warning = Some(format!(
                "Prior integrity seals could not be refreshed: {error}"
            ));
        }
        if let Some(projection) = projection {
            let result = match projection.persist_noclobber(&session_text) {
                Ok(_) => sonafolio_notebook::refresh_seals(
                    session_dir,
                    &version_ids,
                    Path::new("session.txt"),
                    None,
                ),
                Err(error) if error.error.kind() == io::ErrorKind::AlreadyExists => Ok(()),
                Err(error) => Err(error.error),
            };
            if let Err(error) = result {
                warning.get_or_insert_with(|| format!("Session text could not be saved: {error}"));
            }
        }
        if let Err(error) = sync_directory(session_dir) {
            warning.get_or_insert_with(|| format!("Session directory sync failed: {error}"));
        }
        Ok(())
    })();
    if result.is_err()
        && published
        && !committed
        && !preserve_published
        && version_dir.exists()
        && fs::read(session_path).ok().as_deref() == Some(initial_bytes)
    {
        let _ = fs::remove_dir_all(version_dir);
    }
    result.map(|()| warning)
}

fn normalized_words(text: &str) -> String {
    text.split(|character: char| !character.is_alphanumeric())
        .filter(|word| !word.is_empty())
        .map(str::to_lowercase)
        .collect::<Vec<_>>()
        .join(" ")
}

fn suspect_repetition(segments: &[Segment]) -> Option<(u64, u64)> {
    let mut phrases: HashMap<String, (usize, u64, u64)> = HashMap::new();
    let mut run: Option<(String, usize, u64)> = None;
    for segment in segments {
        let phrase = normalized_words(&segment.text);
        if phrase.split_whitespace().count() < 4 {
            run = None;
            continue;
        }
        let count = phrases
            .entry(phrase.clone())
            .or_insert((0, segment.start_ms, segment.end_ms));
        count.0 += 1;
        count.2 = count.2.max(segment.end_ms);
        match &mut run {
            Some((previous, count, _)) if previous == &phrase => *count += 1,
            _ => run = Some((phrase, 1, segment.start_ms)),
        }
        if let Some((_, count, start)) = &run
            && *count >= 8
            && segment.end_ms.saturating_sub(*start) >= 20_000
        {
            // A run can continue much further than the first segment that crosses the threshold.
            let end = segments
                .iter()
                .rev()
                .find(|later| normalized_words(&later.text) == normalized_words(&segment.text))
                .map_or(segment.end_ms, |later| later.end_ms);
            return Some((*start, end));
        }
    }
    phrases
        .into_values()
        .filter(|(count, start, end)| {
            *count >= 12
                && count.saturating_mul(3) >= segments.len().saturating_mul(2)
                && end.saturating_sub(*start) >= 30_000
        })
        .max_by_key(|(count, _, _)| *count)
        .map(|(_, start, end)| (start, end))
}

fn remove_unvoiced_segments(segments: &mut Vec<Segment>, audio: Option<&AudioPresence>) {
    if let Some(audio) = audio {
        // A short word such as “Merci” is valid speech. Discard it only when its
        // timing has no corroborating acoustic energy, with a small context margin.
        segments.retain(|segment| audio.near(segment.start_ms, segment.end_ms));
    }
}

const SIGNAL_BIN_MS: u64 = 100;

struct AudioPresence(Vec<bool>);

impl AudioPresence {
    fn scan(wav: &Path, cancelled: &AtomicBool) -> io::Result<Option<Self>> {
        let mut reader = hound::WavReader::open(wav).map_err(io::Error::other)?;
        let spec = reader.spec();
        if spec.sample_format != SampleFormat::Int
            || spec.bits_per_sample != 16
            || spec.channels != 1
            || spec.sample_rate != SAMPLE_RATE
        {
            return Ok(None);
        }
        let bin_size = (u64::from(SAMPLE_RATE) * SIGNAL_BIN_MS / 1000) as usize;
        let mut bins = Vec::new();
        for (index, sample) in reader.samples::<i16>().enumerate() {
            if index % bin_size == 0 {
                check_cancelled(cancelled)?;
                bins.push(false);
            }
            // Check for near-digital silence only. This must not substitute for a VAD.
            if sample.map_err(io::Error::other)?.unsigned_abs() >= 16
                && let Some(bin) = bins.last_mut()
            {
                *bin = true;
            }
        }
        Ok(Some(Self(bins)))
    }

    fn near(&self, start_ms: u64, end_ms: u64) -> bool {
        let start = (start_ms.saturating_sub(250) / SIGNAL_BIN_MS) as usize;
        let end = (end_ms.saturating_add(250).div_ceil(SIGNAL_BIN_MS) as usize).min(self.0.len());
        self.0
            .get(start..end)
            .is_some_and(|bins| bins.contains(&true))
    }
}

fn suspect_speech_gap(
    segments: &[Segment],
    rows: &[sonafolio_notebook::TranscriptRow],
    source: &str,
    duration: u64,
    audio: &AudioPresence,
) -> Option<(u64, u64)> {
    const WINDOW_MS: u64 = 45_000;
    let mut prior = BTreeMap::<u64, HashSet<String>>::new();
    for row in rows
        .iter()
        .filter(|row| row.source == source && !row.marker && !row.timing_unavailable)
    {
        if row.start_ms < duration && audio.near(row.start_ms, row.end_ms) {
            let words = normalized_words(row.original_text.as_deref().unwrap_or(&row.text));
            if words.split_whitespace().count() >= 4 {
                prior
                    .entry(row.start_ms / WINDOW_MS)
                    .or_default()
                    .insert(words);
            }
        }
    }
    let mut gaps = prior.into_iter().filter_map(|(window, phrases)| {
        let start = window.saturating_mul(WINDOW_MS);
        let end = start.saturating_add(WINDOW_MS).min(duration);
        (phrases.len() >= 5
            && !segments.iter().any(|segment| {
                segment.start_ms < end && segment.end_ms > start && !segment.text.trim().is_empty()
            }))
        .then_some((start, end))
    });
    let (start, end) = gaps.next()?;
    Some((start, gaps.next_back().map_or(end, |(_, end)| end)))
}

// Compare distinct previously voiced intervals, rather than individual rows, because a
// later decoder may split or join captions differently. A short timing allowance also
// accommodates differences in the models' estimated word boundaries.
fn significant_missing_intervals(
    segments: &[Segment],
    rows: &[sonafolio_notebook::TranscriptRow],
    source: &str,
    duration: u64,
    audio: &AudioPresence,
) -> bool {
    const TIMING_ALLOWANCE_MS: u64 = 1_000;
    const MIN_MISSING: usize = 5;
    const MIN_INTERVALS: usize = 10;

    let mut previous: Vec<(u64, u64)> = rows
        .iter()
        .filter(|row| row.source == source && !row.marker && !row.timing_unavailable)
        .filter(|row| row.start_ms < row.end_ms && row.start_ms < duration)
        .filter(|row| audio.near(row.start_ms, row.end_ms.min(duration)))
        .filter(|row| {
            normalized_words(row.original_text.as_deref().unwrap_or(&row.text))
                .split_whitespace()
                .count()
                >= 4
        })
        .map(|row| (row.start_ms, row.end_ms.min(duration)))
        .collect();
    previous.sort_unstable();
    let mut distinct: Vec<(u64, u64)> = Vec::new();
    for (start, end) in previous {
        if let Some(last) = distinct.last_mut()
            && start <= last.1
        {
            last.1 = last.1.max(end);
        } else {
            distinct.push((start, end));
        }
    }

    let mut candidate: Vec<_> = segments
        .iter()
        .filter(|segment| segment.start_ms < segment.end_ms && !segment.text.trim().is_empty())
        .map(|segment| (segment.start_ms, segment.end_ms))
        .collect();
    candidate.sort_unstable();
    let mut covered_until: Option<u64> = None;
    let mut next = 0;
    let mut missing = 0;
    for &(start, end) in &distinct {
        while let Some(&(candidate_start, candidate_end)) = candidate.get(next) {
            if candidate_start > end.saturating_add(TIMING_ALLOWANCE_MS) {
                break;
            }
            covered_until = Some(covered_until.unwrap_or_default().max(candidate_end));
            next += 1;
        }
        if covered_until.is_none_or(|end| end.saturating_add(TIMING_ALLOWANCE_MS) <= start) {
            missing += 1;
        }
    }
    distinct.len() >= MIN_INTERVALS
        && missing >= MIN_MISSING
        && missing.saturating_mul(5) >= distinct.len()
}

pub(crate) fn repair_suspect_output(
    transcriber: &mut Transcriber<'_>,
    transcript: &mut Transcript,
    source: &str,
    wav: &Path,
    duration: u64,
    reference: Option<&Notebook>,
    cancelled: &AtomicBool,
) -> io::Result<()> {
    let audio = AudioPresence::scan(wav, cancelled)?;
    let remove_silence = |segments: &mut Vec<Segment>| {
        remove_unvoiced_segments(segments, audio.as_ref());
    };
    let suspect = |segments: &[Segment]| {
        let repetition = suspect_repetition(segments);
        let gap = audio.as_ref().zip(reference).and_then(|(audio, book)| {
            suspect_speech_gap(segments, &book.transcript, source, duration, audio)
        });
        match (repetition, gap) {
            (Some((a, b)), Some((c, d))) => Some((a.min(c), b.max(d))),
            (a, b) => a.or(b),
        }
    };
    remove_silence(&mut transcript.segments);
    if let Some((from, to)) = suspect(&transcript.segments) {
        let start = from.saturating_sub(1000);
        let end = to.saturating_add(1000).min(duration);
        let retry = tempfile::Builder::new().suffix(".wav").tempfile()?;
        write_wav_range(wav, retry.path(), start, end, cancelled)?;
        let mut fresh =
            transcriber.transcribe_offline_file(retry.path(), cancelled, true, &mut |_| {})?;
        if fresh.model != transcript.model || fresh.weights_file != transcript.weights_file {
            return Err(io::Error::other(format!(
                "{source} audio used a different model during the retry.",
            )));
        }
        if fresh.backend != transcript.backend {
            crate::record_backend(&mut transcript.backend, &fresh.backend);
        }
        for segment in &mut fresh.segments {
            segment.start_ms = segment.start_ms.saturating_add(start);
            segment.end_ms = segment.end_ms.saturating_add(start);
        }
        transcript.segments.retain(|old| {
            // Keep the preceding and following speech, including natural repetitions.
            old.end_ms <= from || old.start_ms >= to
        });
        transcript
            .segments
            .extend(fresh.segments.into_iter().filter(|segment| {
                // Padding supplies acoustic context. Keep only segments intersecting the repair.
                segment.start_ms < to && segment.end_ms > from
            }));
        transcript.segments.sort_by_key(|segment| segment.start_ms);
        remove_silence(&mut transcript.segments);
        if let Some((start, end)) = suspect(&transcript.segments) {
            return Err(invalid(&format!(
                "{source} audio still has repetitive or missing speech between {} and {} after retrying.",
                format_ms(start),
                format_ms(end),
            )));
        }
    }
    Ok(())
}

fn write_wav_range(
    original: &Path,
    target: &Path,
    start_ms: u64,
    end_ms: u64,
    cancelled: &AtomicBool,
) -> io::Result<()> {
    let mut reader = hound::WavReader::open(original).map_err(io::Error::other)?;
    let spec = reader.spec();
    let frame = |ms: u64| {
        (ms.saturating_mul(u64::from(spec.sample_rate)) / 1000).min(u64::from(reader.duration()))
            as u32
    };
    let start = frame(start_ms);
    let end = frame(end_ms);
    reader.seek(start).map_err(io::Error::other)?;
    let mut writer = WavWriter::create(target, spec).map_err(io::Error::other)?;
    let count = u64::from(end.saturating_sub(start)) * u64::from(spec.channels);
    let copy = |index: usize| {
        if index.is_multiple_of(SAMPLE_RATE as usize) {
            check_cancelled(cancelled)
        } else {
            Ok(())
        }
    };
    match spec.sample_format {
        SampleFormat::Int => {
            for (index, sample) in reader.samples::<i32>().take(count as usize).enumerate() {
                copy(index)?;
                writer
                    .write_sample(sample.map_err(io::Error::other)?)
                    .map_err(io::Error::other)?;
            }
        }
        SampleFormat::Float => {
            for (index, sample) in reader.samples::<f32>().take(count as usize).enumerate() {
                copy(index)?;
                writer
                    .write_sample(sample.map_err(io::Error::other)?)
                    .map_err(io::Error::other)?;
            }
        }
    }
    writer.finalize().map_err(io::Error::other)
}

fn decode_audio(source: &Path, target: &Path, cancelled: &AtomicBool) -> io::Result<()> {
    let source_file = File::open(source)?;
    let mss = MediaSourceStream::new(Box::new(source_file), Default::default());
    let mut hint = Hint::new();
    hint.with_extension(
        source
            .extension()
            .and_then(|value| value.to_str())
            .unwrap_or("flac"),
    );
    let mut format = get_probe()
        .probe(
            &hint,
            mss,
            FormatOptions::default(),
            MetadataOptions::default(),
        )
        .map_err(|error| invalid(&format!("Could not decode retained FLAC: {error}")))?;
    let track = format
        .default_track(symphonia::core::formats::TrackType::Audio)
        .ok_or_else(|| invalid("Retained audio has no audio track"))?;
    let track_id = track.id;
    let codec_params = track
        .codec_params
        .as_ref()
        .and_then(|params| params.audio())
        .ok_or_else(|| invalid("Retained audio has no audio codec parameters"))?;
    let mut decoder = get_codecs()
        .make_audio_decoder(codec_params, &AudioDecoderOptions::default())
        .map_err(|error| invalid(&format!("Could not decode retained FLAC: {error}")))?;
    let mut output = WavWriter::create(
        target,
        WavSpec {
            channels: 1,
            sample_rate: SAMPLE_RATE,
            bits_per_sample: 16,
            sample_format: SampleFormat::Int,
        },
    )
    .map_err(io::Error::other)?;
    let mut input_rate = 0u32;
    let mut resampler: Option<StreamingResampler> = None;
    loop {
        check_cancelled(cancelled)?;
        let packet = match format.next_packet() {
            Ok(Some(packet)) => packet,
            Ok(None) => break,
            Err(SymphoniaError::IoError(error)) if error.kind() == io::ErrorKind::UnexpectedEof => {
                break;
            }
            Err(SymphoniaError::ResetRequired) => {
                return Err(invalid(
                    "Retained audio requires an unsupported decoder reset",
                ));
            }
            Err(error) => return Err(invalid(&format!("Could not read retained FLAC: {error}"))),
        };
        if packet.track_id != track_id {
            continue;
        }
        let decoded = decoder
            .decode(&packet)
            .map_err(|error| invalid(&format!("Could not decode retained FLAC: {error}")))?;
        let rate = decoded.spec().rate();
        if input_rate != 0 && rate != input_rate {
            return Err(invalid("Retained audio changes sample rate mid-stream"));
        }
        input_rate = rate;
        let channels = decoded.spec().channels().count();
        let mut samples = vec![0.0_f32; decoded.samples_interleaved()];
        decoded.copy_to_slice_interleaved(&mut samples);
        let resampler = resampler.get_or_insert_with(|| StreamingResampler::new(rate));
        for frame in samples.chunks(channels) {
            let mono = frame.iter().copied().sum::<f32>() / channels as f32;
            resampler.push(mono, &mut output)?;
        }
    }
    if input_rate == 0 {
        return Err(invalid("Retained audio contains no decoded audio"));
    }
    if input_rate == 0 {
        return Err(invalid("Retained audio contains no decoded audio"));
    }
    if resampler.is_none() {
        return Err(invalid("Retained audio contains no decoded audio"));
    }
    output.finalize().map_err(io::Error::other)
}

fn cohere_lines(
    output: &sonafolio_speech::cohere::Output,
    source: &str,
    duration_ms: u64,
    language: Option<&str>,
    speakers: &[SpeakerSpan],
    retain_clusters: bool,
) -> io::Result<Vec<Value>> {
    let words = output
        .words
        .iter()
        .map(|word| TimedWord {
            text: word.text.clone(),
            start_ms: word.start_ms,
            end_ms: word.end_ms,
        })
        .collect::<Vec<_>>();
    build_timed_lines(&output.text, &words, duration_ms, speakers).map(|timed| {
        timed
            .into_iter()
            .map(|line| {
                let mut row = json!({
                    "seq":0, "kind":"segment", "source":source,
                    "startMs":line.start_ms, "endMs":line.end_ms,
                    "text":line.text, "lang":language, "words":line.words,
                });
                if retain_clusters && let Some(cluster) = line.speaker_cluster {
                    row["speakerClusterKey"] = json!(format!("{source}:{cluster}"));
                }
                row
            })
            .collect()
    })
}

fn anonymous_turns(voices: &[crate::LiveSpeakerSpan]) -> Vec<SpeakerSpan> {
    let mut cluster = 0;
    let mut previous = None;
    voices
        .iter()
        .map(|voice| {
            if previous != Some(&voice.speaker) {
                cluster += 1;
                previous = Some(&voice.speaker);
            }
            SpeakerSpan {
                start_ms: voice.start_ms,
                end_ms: voice.end_ms,
                cluster,
            }
        })
        .collect()
}

fn speaker_spans(book: &Notebook, source: &str) -> Vec<SpeakerSpan> {
    book.transcript
        .iter()
        .filter_map(|row| {
            if row.source != source {
                return None;
            }
            let key = row
                .machine_cluster_key
                .as_deref()
                .or(row.cluster_key.as_deref())?;
            let (key_source, cluster) = key.split_once(':')?;
            if key_source != source {
                return None;
            }
            Some(SpeakerSpan {
                start_ms: row.start_ms,
                end_ms: row.end_ms,
                cluster: cluster.parse().ok()?,
            })
        })
        .collect()
}

fn push_line(
    lines: &mut Vec<Value>,
    source: &str,
    start_ms: u64,
    end_ms: u64,
    text: &str,
    language: Option<&str>,
) {
    let text = text.trim();
    if text.is_empty() || start_ms >= end_ms {
        return;
    }
    lines.push(json!({
        "seq":0, "kind":"segment", "source":source,
        "startMs":start_ms, "endMs":end_ms, "text":text, "lang":language,
    }));
}

struct StreamingResampler {
    ratio: f64,
    input_index: u64,
    output_index: u64,
    previous: Option<f32>,
}
impl StreamingResampler {
    fn new(input_rate: u32) -> Self {
        Self {
            ratio: f64::from(input_rate) / f64::from(SAMPLE_RATE),
            input_index: 0,
            output_index: 0,
            previous: None,
        }
    }
    fn push(&mut self, current: f32, output: &mut WavWriter<BufWriter<File>>) -> io::Result<()> {
        let index = self.input_index;
        if let Some(previous) = self.previous {
            loop {
                let position = self.output_index as f64 * self.ratio;
                if position > index as f64 {
                    break;
                }
                let fraction = (position - index.saturating_sub(1) as f64).clamp(0.0, 1.0) as f32;
                let sample = previous + (current - previous) * fraction;
                output
                    .write_sample((sample.clamp(-1.0, 1.0) * i16::MAX as f32).round() as i16)
                    .map_err(io::Error::other)?;
                self.output_index += 1;
            }
        } else {
            output
                .write_sample((current.clamp(-1.0, 1.0) * i16::MAX as f32).round() as i16)
                .map_err(io::Error::other)?;
            self.output_index = 1;
        }
        self.previous = Some(current);
        self.input_index += 1;
        Ok(())
    }
}

fn write_jsonl(path: &Path, rows: &[Value]) -> io::Result<()> {
    let mut writer = BufWriter::new(File::create(path)?);
    for row in rows {
        serde_json::to_writer(&mut writer, row).map_err(io::Error::other)?;
        writer.write_all(b"\n")?;
    }
    writer.flush()?;
    writer.get_ref().sync_all()
}
fn write_json(path: &Path, value: &Value) -> io::Result<()> {
    let mut writer = BufWriter::new(File::create(path)?);
    serde_json::to_writer_pretty(&mut writer, value).map_err(io::Error::other)?;
    writer.write_all(b"\n")?;
    writer.flush()?;
    writer.get_ref().sync_all()
}
fn json_bytes(value: &Value) -> io::Result<Vec<u8>> {
    let mut bytes = serde_json::to_vec_pretty(value).map_err(io::Error::other)?;
    bytes.push(b'\n');
    Ok(bytes)
}
fn atomic_write_bytes(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let parent = path
        .parent()
        .ok_or_else(|| invalid("Session path has no parent"))?;
    let mut temp = tempfile::NamedTempFile::new_in(parent)?;
    temp.write_all(bytes)?;
    temp.as_file().sync_all()?;
    temp.persist(path).map_err(|error| error.error)?;
    Ok(())
}
#[cfg(unix)]
fn sync_directory(path: &Path) -> io::Result<()> {
    File::open(path)?.sync_all()
}
#[cfg(not(unix))]
fn sync_directory(_path: &Path) -> io::Result<()> {
    Ok(())
}
fn write_synced(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let mut file = File::create(path)?;
    file.write_all(bytes)?;
    file.sync_all()
}
fn seal_file_named(name: &str, path: &Path) -> io::Result<Value> {
    let mut file = File::open(path)?;
    let metadata = file.metadata()?;
    let mut hash = Sha256::new();
    let mut buffer = [0; 65536];
    loop {
        let count = file.read(&mut buffer)?;
        if count == 0 {
            break;
        }
        hash.update(&buffer[..count]);
    }
    let modified = metadata.modified().unwrap_or(SystemTime::UNIX_EPOCH);
    let modified_utc = OffsetDateTime::from(modified)
        .format(&Rfc3339)
        .map_err(io::Error::other)?;
    Ok(json!({"name":name,
        "sha256":hex::encode(hash.finalize()),"sizeBytes":metadata.len(),"modifiedUtc":modified_utc,
        "sampleRate":0,"fabricatedSilenceKnown":false,"fabricatedSilence":[]}))
}
fn seal_bytes(name: &str, bytes: &[u8], modified_utc: &str) -> Value {
    json!({"name":name,"sha256":hex::encode(Sha256::digest(bytes)),
        "sizeBytes":bytes.len(),"modifiedUtc":modified_utc,
        "sampleRate":0,"fabricatedSilenceKnown":false,"fabricatedSilence":[]})
}
fn next_version_number(session: &Value, root: &Path) -> io::Result<u64> {
    let mut maximum = 1u64;
    if let Some(versions) = session.get("versions").and_then(Value::as_array) {
        for version in versions {
            if let Some(id) = version.get("id").and_then(Value::as_str) {
                maximum = maximum.max(version_number(id));
            }
        }
    }
    if let Ok(entries) = fs::read_dir(root.join("versions")) {
        for entry in entries.flatten() {
            maximum = maximum.max(version_number(&entry.file_name().to_string_lossy()));
        }
    }
    maximum
        .checked_add(1)
        .ok_or_else(|| invalid("Transcript version number overflow"))
}
fn version_number(id: &str) -> u64 {
    id.split('-')
        .next()
        .and_then(|s| s.strip_prefix('v'))
        .and_then(|s| s.parse().ok())
        .unwrap_or(1)
}
fn model_slug(path: &Path) -> String {
    let selected = path.file_name().and_then(|s| s.to_str()).unwrap_or("model");
    let stem = selected.strip_suffix(".bin").unwrap_or(selected);
    let model = stem.strip_prefix("ggml-").unwrap_or(stem);
    let model = ["-q8_0", "-q5_1", "-q5_0", "-q4_1", "-q4_0"]
        .iter()
        .find_map(|suffix| model.strip_suffix(suffix))
        .unwrap_or(model);
    let slug = model
        .trim()
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') {
                c
            } else {
                '-'
            }
        })
        .collect::<String>()
        .trim_matches(['.', '-'])
        .to_owned();
    if slug.is_empty() {
        "model".into()
    } else {
        slug
    }
}
fn local_date() -> String {
    let now = OffsetDateTime::now_utc();
    let date = UtcOffset::current_local_offset()
        .map(|offset| now.to_offset(offset).date())
        .unwrap_or_else(|_| now.date());
    let (year, month, day) = date.to_calendar_date();
    format!("{year:04}-{:02}-{day:02}", u8::from(month))
}
fn utc_now() -> io::Result<String> {
    OffsetDateTime::now_utc()
        .format(&Rfc3339)
        .map_err(io::Error::other)
}
fn format_ms(value: u64) -> String {
    let seconds = value / 1000;
    format!(
        "{:02}:{:02}:{:02}",
        seconds / 3600,
        seconds / 60 % 60,
        seconds % 60
    )
}
fn source_rank(source: Option<&str>) -> u8 {
    match source {
        Some("Local") => 0,
        Some("Remote") => 1,
        _ => 2,
    }
}
fn string<'a>(value: &'a Value, key: &str) -> io::Result<&'a str> {
    value
        .get(key)
        .and_then(Value::as_str)
        .ok_or_else(|| invalid("Invalid session metadata"))
}
fn portable_component(value: &str) -> bool {
    !value.is_empty() && !value.contains(['/', '\\', ':']) && value != "." && value != ".."
}
fn invalid(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}
fn invalid_json(error: serde_json::Error) -> io::Error {
    invalid(&format!("Invalid session metadata: {error}"))
}
fn check_cancelled(cancelled: &AtomicBool) -> io::Result<()> {
    if cancelled.load(Ordering::Relaxed) {
        Err(io::Error::new(
            io::ErrorKind::Interrupted,
            "Transcription cancelled",
        ))
    } else {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn live_voice_boundaries_split_continuous_speech_without_persisting_names() {
        let voices = ["Alice", "Alice", "Bob"]
            .into_iter()
            .enumerate()
            .map(|(i, name)| crate::LiveSpeakerSpan {
                start_ms: i as u64 * 100,
                end_ms: (i as u64 + 1) * 100,
                speaker: crate::LiveSpeaker::Known(name.into()),
            })
            .collect::<Vec<_>>();
        let output = sonafolio_speech::cohere::Output {
            text: "bonjour à vous".into(),
            words: ["bonjour", "à", "vous"]
                .into_iter()
                .enumerate()
                .map(|(i, text)| sonafolio_speech::cohere::Word {
                    text: text.into(),
                    start_ms: i as u64 * 100,
                    end_ms: (i as u64 + 1) * 100,
                })
                .collect(),
        };
        let rows = cohere_lines(
            &output,
            "Remote",
            300,
            Some("fr"),
            &anonymous_turns(&voices),
            false,
        )
        .unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0]["text"], "bonjour à");
        assert_eq!(rows[1]["text"], "vous");
        assert!(
            rows.iter()
                .all(|row| row.get("speakerClusterKey").is_none())
        );
        assert!(!serde_json::to_string(&rows).unwrap().contains("Alice"));
    }

    #[test]
    fn cohere_words_are_saved_in_speaker_bounded_lines() {
        let output = sonafolio_speech::cohere::Output {
            text: "Bonjour équipe. Merci pour votre aide.".into(),
            words: [
                ("Bonjour", 0, 100),
                ("équipe.", 101, 250),
                ("Merci", 1_000, 1_100),
                ("pour", 1_101, 1_200),
                ("votre", 1_201, 1_300),
                ("aide.", 1_301, 1_500),
            ]
            .into_iter()
            .map(|(text, start_ms, end_ms)| sonafolio_speech::cohere::Word {
                text: text.into(),
                start_ms,
                end_ms,
            })
            .collect(),
        };
        let rows = cohere_lines(
            &output,
            "Remote",
            2_000,
            Some("fr"),
            &[
                SpeakerSpan {
                    start_ms: 0,
                    end_ms: 500,
                    cluster: 2,
                },
                SpeakerSpan {
                    start_ms: 900,
                    end_ms: 2_000,
                    cluster: 7,
                },
            ],
            true,
        )
        .unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0]["text"], "Bonjour équipe.");
        assert_eq!(rows[1]["text"], "Merci pour votre aide.");
        assert_eq!(rows[0]["speakerClusterKey"], "Remote:2");
        assert_eq!(rows[1]["speakerClusterKey"], "Remote:7");
        assert_eq!(rows[0]["words"].as_array().unwrap().len(), 2);
        assert_eq!(rows[1]["lang"], "fr");
    }

    #[test]
    fn cohere_timing_mismatch_fails_before_publication() {
        let output = sonafolio_speech::cohere::Output {
            text: "Bonjour équipe".into(),
            words: vec![sonafolio_speech::cohere::Word {
                text: "Bonjour".into(),
                start_ms: 0,
                end_ms: 100,
            }],
        };
        assert_eq!(
            cohere_lines(&output, "Remote", 1_000, Some("fr"), &[], false)
                .unwrap_err()
                .kind(),
            io::ErrorKind::InvalidData
        );
    }
    use std::path::PathBuf;
    use std::{process::Command, time::Duration};

    #[test]
    fn one_language_for_both_tracks_requires_consistent_live_evidence() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("transcript.jsonl");
        let infer = |lang: &str, sources: &[&str]| {
            live_meeting_language(&json!({"language":lang, "segmentCount":12}), &path, sources)
        };
        let line = |source: &str, lang: &str| {
            format!(
                "{}\n",
                json!({
                    "kind":"segment", "source":source, "lang":lang
                })
            )
        };
        let both = &["Local", "Remote"];
        assert_eq!(infer("fr", both), None);
        let local = line("Local", "fr").repeat(3);
        fs::write(&path, &local).unwrap();
        assert_eq!(infer("french", &["Local"]).as_deref(), Some("fr"));
        assert_eq!(infer("fr", both), None);
        let rows = local + &line("Remote", "fr").repeat(3);
        fs::write(&path, &rows).unwrap();
        assert_eq!(infer("fr", both).as_deref(), Some("fr"));
        for code in ["en", "unknown", "mixed", ""] {
            assert_eq!(infer(code, both), None);
        }
        fs::write(&path, rows + &line("Remote", "en")).unwrap();
        assert_eq!(infer("fr", both), None);
    }

    fn automatic_fixture(root: &Path) -> Configuration {
        fs::write(
            root.join("session.json"),
            r#"{"id":"meeting","endedAtUtc":"2026-01-01T00:01:00Z","retainedAudioSources":["Local"],"activeVersion":"v1","weightsFile":"small.bin"}"#,
        )
        .unwrap();
        fs::write(root.join("local.flac"), b"audio").unwrap();
        Configuration {
            executable: PathBuf::from("whisper-cli"),
            model: PathBuf::from("large-v3.bin"),
            language: Some("en".into()),
            prompt: None,
            runtime: Runtime::WhisperCpp { cpu_only: true },
            fallbacks: Vec::new(),
            timeout: std::time::Duration::from_secs(1),
        }
    }

    #[test]
    fn automatic_refinement_requires_retained_audio_and_no_existing_choices() {
        let root = tempfile::tempdir().unwrap();
        let config = automatic_fixture(root.path());
        assert!(automatic_refinement_needed(root.path(), &config).unwrap());

        fs::write(
            root.path().join("session.json"),
            r#"{"id":"meeting","endedAtUtc":"2026-01-01T00:01:00Z","retainedAudioSources":[],"activeVersion":"v1","weightsFile":"small.bin"}"#,
        )
        .unwrap();
        assert!(!automatic_refinement_needed(root.path(), &config).unwrap());

        fs::write(
            root.path().join("session.json"),
            r#"{"id":"meeting","endedAtUtc":"2026-01-01T00:01:00Z","retainedAudioSources":["Local"],"activeVersion":"v2","weightsFile":"small.bin"}"#,
        )
        .unwrap();
        assert!(!automatic_refinement_needed(root.path(), &config).unwrap());
    }

    #[test]
    fn deferred_empty_recording_can_retry_the_same_model() {
        let root = tempfile::tempdir().unwrap();
        let mut config = automatic_fixture(root.path());
        config.model = PathBuf::from("small.bin");
        let path = root.path().join("session.json");
        let mut session: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        session["segmentCount"] = 0.into();
        fs::write(&path, session.to_string()).unwrap();
        assert!(!automatic_refinement_needed(root.path(), &config).unwrap());
        fs::write(root.path().join(DEFERRED_TRANSCRIPTION), b"").unwrap();
        assert!(automatic_refinement_needed(root.path(), &config).unwrap());
        session["segmentCount"] = 1.into();
        fs::write(&path, session.to_string()).unwrap();
        assert!(!automatic_refinement_needed(root.path(), &config).unwrap());
    }

    #[test]
    fn same_whisper_weights_can_refine_live_chunks_only() {
        let root = tempfile::tempdir().unwrap();
        let mut config = automatic_fixture(root.path());
        config.model = PathBuf::from("small.bin");
        let path = root.path().join("session.json");
        let mut session: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        session["segmentCount"] = 10.into();
        session["origin"] = "recorded".into();
        fs::write(&path, session.to_string()).unwrap();
        assert!(!automatic_refinement_needed(root.path(), &config).unwrap());
        for (origin, sources, expected) in [
            ("imported", json!(["Local"]), false),
            ("recorded", json!([]), false),
            ("recorded", json!(["Remote"]), false),
            ("recorded", json!({"Local":"live"}), false),
            ("recorded", json!(["Local"]), true),
        ] {
            session["origin"] = origin.into();
            session["liveTranscriptSources"] = sources;
            fs::write(&path, session.to_string()).unwrap();
            assert_eq!(
                automatic_refinement_needed(root.path(), &config).unwrap(),
                expected
            );
        }
        fs::write(root.path().join("edits.json"), b"{}").unwrap();
        assert!(!automatic_refinement_needed(root.path(), &config).unwrap());
    }

    #[test]
    fn automatic_refinement_skips_the_same_model_and_preserves_edits() {
        let root = tempfile::tempdir().unwrap();
        let mut config = automatic_fixture(root.path());
        config.model = PathBuf::from("small.bin");
        assert!(!automatic_refinement_needed(root.path(), &config).unwrap());

        config.model = PathBuf::from("large-v3.bin");
        fs::write(
            root.path().join("edits.json"),
            br#"{"corrections":{"1":"edited"}}"#,
        )
        .unwrap();
        assert!(!automatic_refinement_needed(root.path(), &config).unwrap());
    }

    #[test]
    fn automatic_refinement_marker_survives_until_cleared() {
        let root = tempfile::tempdir().unwrap();
        assert!(!automatic_refinement_pending(root.path()));
        mark_automatic_refinement_pending(root.path()).unwrap();
        mark_automatic_refinement_pending(root.path()).unwrap();
        assert!(automatic_refinement_pending(root.path()));
        clear_automatic_refinement_pending(root.path()).unwrap();
        assert!(!automatic_refinement_pending(root.path()));
    }

    #[cfg(unix)]
    fn write_session_with_audio(session: &Path, sources: &[&str], seconds: u32) {
        for source in sources {
            let path = session.join(format!("{}.wav", source.to_ascii_lowercase()));
            let mut writer = WavWriter::create(
                &path,
                WavSpec {
                    channels: 1,
                    sample_rate: SAMPLE_RATE,
                    bits_per_sample: 16,
                    sample_format: SampleFormat::Int,
                },
            )
            .unwrap();
            for frame in 0..SAMPLE_RATE * seconds {
                let sample = if (SAMPLE_RATE..SAMPLE_RATE * (seconds - 1)).contains(&frame) {
                    500i16
                } else {
                    0i16
                };
                writer.write_sample(sample).unwrap();
            }
            writer.finalize().unwrap();
        }
        let retained = sources
            .iter()
            .map(|source| Value::String((*source).to_owned()))
            .collect::<Vec<_>>();
        fs::write(session.join("session.json"), json!({
            "schemaVersion":4, "id":"meeting", "endedAtUtc":"2026-01-01T00:01:00Z",
            "language":"en", "retainedAudioSources":retained, "versions":[], "activeVersion":"v1"
        }).to_string()).unwrap();
    }

    #[cfg(unix)]
    fn write_whisper_fixture(session: &Path) -> PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let executable = session.join("whisper-fixture");
        fs::write(&executable, r#"#!/bin/sh
while [ "$1" != "-of" ]; do shift; done
printf '%s' '{"transcription":[{"text":"Recorded words","offsets":{"from":1000,"to":2000}}]}' > "$2.json"
"#).unwrap();
        fs::set_permissions(&executable, fs::Permissions::from_mode(0o700)).unwrap();
        executable
    }

    fn config() -> Configuration {
        Configuration {
            executable: Path::new("missing-whisper").to_owned(),
            model: Path::new("missing-model").to_owned(),
            language: None,
            prompt: None,
            runtime: sonafolio_speech::Runtime::WhisperCpp { cpu_only: true },
            fallbacks: Vec::new(),
            timeout: Duration::from_secs(1),
        }
    }

    #[test]
    #[cfg(unix)]
    fn cohere_failure_retries_both_tracks_or_preserves_the_prior_version() {
        use std::os::unix::fs::PermissionsExt;
        for usable in [false, true] {
            let temp = tempfile::tempdir().unwrap();
            let root = temp.path();
            write_session_with_audio(root, &["Local", "Remote"], 3);
            let original = fs::read(root.join("session.json")).unwrap();
            let backup = root.join("whisper-backup");
            if usable {
                fs::write(
                    &backup,
                    r#"#!/bin/sh
while [ "$1" != "-of" ]; do shift; done
printf '%s' '{"transcription":[{"text":"Merci","offsets":{"from":1000,"to":2000}}]}' > "$2.json"
"#,
                )
                .unwrap();
                fs::set_permissions(&backup, fs::Permissions::from_mode(0o700)).unwrap();
            }
            let mut candidate = config();
            candidate.executable = root.join("missing-cohere");
            candidate.model = root.join("cohere.gguf");
            candidate.language = Some("fr".into());
            candidate.runtime = Runtime::Cohere {
                library: root.join("library"),
                nano: false,
                device: "metal".into(),
                fallback: Box::new(Configuration {
                    executable: backup,
                    ..config()
                }),
            };
            let result = retranscribe(root, &candidate, &AtomicBool::new(false), |_| {});
            if usable {
                let published = result.unwrap();
                assert!(published.used_whisper_fallback);
                let text = fs::read_to_string(
                    root.join("versions")
                        .join(published.version)
                        .join("transcript.jsonl"),
                )
                .unwrap();
                assert!(text.contains("Local") && text.contains("Remote"));
            } else {
                assert!(result.err().unwrap().to_string().contains("fallback"));
                assert_eq!(fs::read(root.join("session.json")).unwrap(), original);
                assert_eq!(fs::read_dir(root.join("versions")).unwrap().count(), 0);
            }
        }
    }

    #[test]
    #[cfg(unix)]
    fn local_retranscription_preserves_prior_version_metadata_and_both_tracks() {
        let temp = tempfile::tempdir().unwrap();
        let session = temp.path();
        write_session_with_audio(session, &["Local", "Remote"], 3);
        let descriptor_path = session.join("session.json");
        let mut descriptor: Value =
            serde_json::from_slice(&fs::read(&descriptor_path).unwrap()).unwrap();
        let historical = json!({
            "id": "v2-server-model",
            "model": "server-model",
            "backend": "REMOTE",
            "remoteEndpoint": "https://example.invalid"
        });
        descriptor["versions"] = json!([historical]);
        write_json(&descriptor_path, &descriptor).unwrap();
        let executable = write_whisper_fixture(session);
        let mut updates = Vec::new();
        let result = retranscribe_with_progress(
            session,
            &Configuration {
                executable,
                ..config()
            },
            &AtomicBool::new(false),
            |update| updates.push(update),
        )
        .unwrap();
        let saved: Value = serde_json::from_slice(&fs::read(descriptor_path).unwrap()).unwrap();
        assert_eq!(saved["versions"][0], historical);
        assert!(saved["versions"][1].get("remoteEndpoint").is_none());
        assert_eq!(saved["activeVersion"], result.version);
        let lines = fs::read_to_string(
            session
                .join("versions")
                .join(&result.version)
                .join("transcript.jsonl"),
        )
        .unwrap();
        assert!(lines.contains("\"source\":\"Local\""));
        assert!(lines.contains("\"source\":\"Remote\""));
        assert_eq!(updates.first().unwrap().phase, ProgressPhase::Preparing);
        assert_eq!(updates.last().unwrap().percent, Some(100));
        let seal = sonafolio_notebook::verify_integrity(session, "meeting", &result.version)
            .unwrap()
            .unwrap();
        assert!(seal.changed.is_empty());
        assert!(seal.missing.is_empty());
    }

    #[test]
    fn repetition_guard_keeps_short_repetitions_and_detects_a_long_loop() {
        let rows = |count| {
            (0..count)
                .map(|index| Segment {
                    text: "Repeat these four words.".into(),
                    start_ms: index * 3_000,
                    end_ms: (index + 1) * 3_000,
                })
                .collect::<Vec<_>>()
        };
        assert_eq!(suspect_repetition(&rows(3)), None);
        assert_eq!(suspect_repetition(&rows(16)), Some((0, 48_000)));
    }

    #[test]
    fn silent_repeated_short_words_are_removed_but_a_spoken_thanks_is_kept() {
        let mut segments = vec![
            Segment {
                text: "Merci.".into(),
                start_ms: 1_000,
                end_ms: 1_300,
            },
            Segment {
                text: "Merci.".into(),
                start_ms: 2_000,
                end_ms: 2_300,
            },
            Segment {
                text: "Merci.".into(),
                start_ms: 3_000,
                end_ms: 3_300,
            },
            Segment {
                text: "Merci.".into(),
                start_ms: 5_000,
                end_ms: 5_300,
            },
        ];
        let mut bins = vec![false; 100];
        bins[50] = true;
        remove_unvoiced_segments(&mut segments, Some(&AudioPresence(bins)));
        assert_eq!(segments.len(), 1);
        assert_eq!(segments[0].text, "Merci.");
        assert_eq!(segments[0].start_ms, 5_000);
    }

    #[test]
    fn missing_interval_guard_tolerates_merged_rows_drift_and_silent_phantoms() {
        let row = |index: u64| sonafolio_notebook::TranscriptRow {
            timing_unavailable: false,
            seq: index,
            part_index: 0,
            insertion_id: None,
            speaker_participant_id: None,
            cluster_key: None,
            machine_cluster_key: None,
            pinned: false,
            original_text: None,
            start_ms: index * 5_000,
            end_ms: index * 5_000 + 1_000,
            source: "Local".into(),
            label: String::new(),
            text: "Four clear spoken words".into(),
            marker: false,
            split: false,
        };
        let rows = (0..20).map(row).collect::<Vec<_>>();
        let segments = |indexes: &[u64]| {
            indexes
                .iter()
                .map(|&index| Segment {
                    text: "Recognized spoken words".into(),
                    start_ms: index * 5_000 + 800,
                    end_ms: index * 5_000 + 1_800,
                })
                .collect::<Vec<_>>()
        };
        let voiced = AudioPresence(vec![true; 1_000]);
        let alternate = (0..20).filter(|index| index % 4 != 0).collect::<Vec<_>>();
        assert!(significant_missing_intervals(
            &segments(&alternate),
            &rows,
            "Local",
            100_000,
            &voiced
        ));
        let merged = (0..10)
            .map(|index| Segment {
                text: "Several joined spoken words".into(),
                start_ms: index * 10_000 + 800,
                end_ms: index * 10_000 + 6_800,
            })
            .collect::<Vec<_>>();
        assert!(!significant_missing_intervals(
            &merged, &rows, "Local", 100_000, &voiced
        ));
        let silent = AudioPresence(vec![false; 1_000]);
        assert!(!significant_missing_intervals(
            &[],
            &rows,
            "Local",
            100_000,
            &silent
        ));
        assert!(!significant_missing_intervals(
            &segments(&alternate),
            &rows[..9],
            "Local",
            100_000,
            &voiced
        ));
        let many_rows = (0..30).map(row).collect::<Vec<_>>();
        let few_missing = (0..30).filter(|index| index % 6 != 0).collect::<Vec<_>>();
        let longer_audio = AudioPresence(vec![true; 1_500]);
        assert!(!significant_missing_intervals(
            &segments(&few_missing),
            &many_rows,
            "Local",
            150_000,
            &longer_audio
        ));
    }

    #[test]
    #[cfg(unix)]
    fn automatic_refinement_preserves_original_when_scattered_intervals_are_missing() {
        use std::os::unix::fs::PermissionsExt;

        let temp = tempfile::tempdir().unwrap();
        let session = temp.path();
        write_session_with_audio(session, &["Local"], 1);
        fs::write(
            session.join("session.json"),
            r#"{"schemaVersion":4,"id":"meeting","endedAtUtc":"2026-01-01T00:02:00Z","retainedAudioSources":["Local"],"activeVersion":"v1","weightsFile":"small.bin","versions":[]}"#,
        )
        .unwrap();
        let mut writer = WavWriter::create(
            session.join("local.wav"),
            WavSpec {
                channels: 1,
                sample_rate: SAMPLE_RATE,
                bits_per_sample: 16,
                sample_format: SampleFormat::Int,
            },
        )
        .unwrap();
        for _ in 0..SAMPLE_RATE * 100 {
            writer.write_sample(500i16).unwrap();
        }
        writer.finalize().unwrap();
        let reference = (0..20)
            .map(|index| {
                json!({
                    "seq":index,"kind":"segment","source":"Local",
                    "startMs":index*5000,"endMs":index*5000+1000,
                    "text":"Four clear spoken words"
                })
                .to_string()
            })
            .collect::<Vec<_>>()
            .join("\n");
        fs::write(session.join("transcript.jsonl"), reference).unwrap();
        let output = json!({
            "transcription": (0..20).filter(|index| index % 4 != 0).map(|index| json!({
                "text":format!("Different recognized spoken words {index}"),
                "offsets":{"from":index*5000, "to":index*5000+1000}
            })).collect::<Vec<_>>(),
            "result":{"language":"mixed"}
        });
        let executable = session.join("whisper-fixture");
        fs::write(
            &executable,
            format!("#!/bin/sh\nwhile [ \"$1\" != \"-of\" ]; do shift; done\nprintf '%s' '{output}' > \"$2.json\"\n"),
        )
        .unwrap();
        fs::set_permissions(&executable, fs::Permissions::from_mode(0o700)).unwrap();
        let config = Configuration {
            executable,
            model: PathBuf::from("large-v3.bin"),
            language: Some("en".into()),
            ..config()
        };
        let before = fs::read(session.join("session.json")).unwrap();
        let error =
            retranscribe_automatically(session, &config, &AtomicBool::new(false)).unwrap_err();
        assert!(error.to_string().contains("missing substantial"));
        assert_eq!(fs::read(session.join("session.json")).unwrap(), before);
        assert_eq!(fs::read_dir(session.join("versions")).unwrap().count(), 0);

        let result = retranscribe(session, &config, &AtomicBool::new(false), |_| {}).unwrap();
        assert_ne!(result.version, "v1");
        let version_lines = fs::read_to_string(
            session
                .join("versions")
                .join(result.version)
                .join("transcript.jsonl"),
        )
        .unwrap();
        let first: Value = serde_json::from_str(version_lines.lines().next().unwrap()).unwrap();
        assert!(first["lang"].is_null());
    }

    #[test]
    #[cfg(unix)]
    fn repeated_retry_does_not_replace_the_active_transcript() {
        use std::os::unix::fs::PermissionsExt;

        let temp = tempfile::tempdir().unwrap();
        let session = temp.path();
        write_session_with_audio(session, &["Local"], 27);
        let descriptor = session.join("session.json");
        let initial = fs::read(&descriptor).unwrap();
        let output = json!({
            "transcription": (0..8).map(|index| json!({
                "text":"Phantom words from nowhere",
                "offsets":{"from":index*3000, "to":(index+1)*3000}
            })).collect::<Vec<_>>()
        });
        let executable = session.join("whisper-fixture");
        fs::write(
            &executable,
            format!("#!/bin/sh\nwhile [ \"$1\" != \"-of\" ]; do shift; done\nprintf '%s' '{output}' > \"$2.json\"\n"),
        ).unwrap();
        fs::set_permissions(&executable, fs::Permissions::from_mode(0o700)).unwrap();
        let error = retranscribe_with_progress(
            session,
            &Configuration {
                executable,
                // Exercise both decode attempts even on a busy CI runner.
                timeout: Duration::from_secs(10),
                ..config()
            },
            &AtomicBool::new(false),
            |progress| assert_ne!(progress.phase, ProgressPhase::Complete),
        )
        .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
        assert!(
            error
                .to_string()
                .contains("Local audio still has repetitive or missing speech")
        );
        assert_eq!(fs::read(&descriptor).unwrap(), initial);
        assert_eq!(fs::read_dir(session.join("versions")).unwrap().count(), 0);
    }

    #[test]
    #[cfg(unix)]
    fn unreadable_source_metadata_is_not_reported_as_a_missing_track() {
        use std::os::unix::fs::symlink;
        let root = tempfile::tempdir().unwrap();
        symlink("local.flac", root.path().join("local.flac")).unwrap();
        let error = retained_audio_paths(root.path(), &json!({"retainedAudioSources":["Local"]}))
            .unwrap_err();
        assert_ne!(error.kind(), io::ErrorKind::NotFound);
        assert!(
            error
                .get_ref()
                .and_then(|cause| cause.downcast_ref::<RefinementInputError>())
                .is_none()
        );
    }

    #[test]
    #[cfg(unix)]
    fn missing_declared_track_preserves_active_version_for_manual_and_automatic() {
        for missing in ["Local", "Remote"] {
            for automatic in [false, true] {
                let root = tempfile::tempdir().unwrap();
                write_session_with_audio(root.path(), &["Local", "Remote"], 3);
                let path = root
                    .path()
                    .join(format!("{}.wav", missing.to_ascii_lowercase()));
                fs::remove_file(path).unwrap();
                let descriptor = root.path().join("session.json");
                let before = fs::read(&descriptor).unwrap();
                let cancelled = AtomicBool::new(false);
                let error = if automatic {
                    retranscribe_automatically(root.path(), &config(), &cancelled).unwrap_err()
                } else {
                    retranscribe(root.path(), &config(), &cancelled, |_| {}).unwrap_err()
                };
                assert_eq!(error.kind(), io::ErrorKind::NotFound);
                assert!(error.to_string().contains(missing));
                assert_eq!(fs::read(descriptor).unwrap(), before);
                assert!(!root.path().join("versions").exists());
            }
        }
    }

    #[test]
    #[cfg(unix)]
    fn invalid_version_history_never_replaces_session_for_manual_or_automatic() {
        for malformed in [json!({"v3": "existing"}), json!(null), json!("v3")] {
            for automatic in [false, true] {
                let root = tempfile::tempdir().unwrap();
                write_session_with_audio(root.path(), &["Local", "Remote"], 3);
                let descriptor = root.path().join("session.json");
                let mut session: Value =
                    serde_json::from_slice(&fs::read(&descriptor).unwrap()).unwrap();
                session["versions"] = malformed.clone();
                fs::write(&descriptor, session.to_string()).unwrap();
                let before = fs::read(&descriptor).unwrap();
                let cancelled = AtomicBool::new(false);
                let error = if automatic {
                    retranscribe_automatically(root.path(), &config(), &cancelled).unwrap_err()
                } else {
                    retranscribe(root.path(), &config(), &cancelled, |_| {}).unwrap_err()
                };
                assert_eq!(error.kind(), io::ErrorKind::InvalidData);
                assert!(error.to_string().contains("versions"));
                assert_eq!(fs::read(descriptor).unwrap(), before);
                assert!(!root.path().join("versions").exists());
            }
        }
    }

    #[test]
    #[cfg(unix)]
    fn invalid_retained_sources_return_typed_error_before_inference() {
        for malformed in [
            json!({"Local": true}),
            json!(["Local", "Unknown"]),
            json!([42]),
        ] {
            for automatic in [false, true] {
                let root = tempfile::tempdir().unwrap();
                write_session_with_audio(root.path(), &["Local"], 3);
                let descriptor = root.path().join("session.json");
                let mut session: Value =
                    serde_json::from_slice(&fs::read(&descriptor).unwrap()).unwrap();
                session["retainedAudioSources"] = malformed.clone();
                fs::write(&descriptor, session.to_string()).unwrap();
                let original = fs::read(&descriptor).unwrap();
                let error = if automatic {
                    retranscribe_automatically(root.path(), &config(), &AtomicBool::new(false))
                        .unwrap_err()
                } else {
                    retranscribe(root.path(), &config(), &AtomicBool::new(false), |_| {})
                        .unwrap_err()
                };
                assert_eq!(error.kind(), io::ErrorKind::InvalidData);
                assert_eq!(
                    error
                        .get_ref()
                        .and_then(|cause| cause.downcast_ref::<RefinementInputError>()),
                    Some(&RefinementInputError::InvalidSources)
                );
                assert_eq!(fs::read(&descriptor).unwrap(), original);
                assert!(!root.path().join("versions").exists());
            }
        }
    }

    #[test]
    fn legacy_missing_version_history_and_intentional_single_track_are_valid() {
        let root = tempfile::tempdir().unwrap();
        let session = json!({"retainedAudioSources": ["Local"]});
        fs::write(root.path().join("local.wav"), b"audio").unwrap();
        assert!(version_history(&session).unwrap().is_empty());
        let tracks = retained_audio_paths(root.path(), &session).unwrap();
        assert_eq!(tracks.len(), 1);
        assert_eq!(tracks[0].0, "Local");
    }

    #[test]
    #[cfg(unix)]
    fn cancellation_during_saving_preserves_previous_version() {
        let root = tempfile::tempdir().unwrap();
        write_session_with_audio(root.path(), &["Local"], 3);
        let executable = write_whisper_fixture(root.path());
        let descriptor = root.path().join("session.json");
        let before = fs::read(&descriptor).unwrap();
        let cancelled = AtomicBool::new(false);
        let error = retranscribe_with_progress(
            root.path(),
            &Configuration {
                executable,
                ..config()
            },
            &cancelled,
            |update| {
                if update.phase == ProgressPhase::Saving {
                    cancelled.store(true, Ordering::Relaxed);
                }
            },
        )
        .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::Interrupted);
        assert_eq!(fs::read(descriptor).unwrap(), before);
        assert_eq!(
            fs::read_dir(root.path().join("versions")).unwrap().count(),
            0
        );
    }

    #[test]
    #[cfg(unix)]
    fn missing_audio_during_saving_preserves_previous_version() {
        let root = tempfile::tempdir().unwrap();
        write_session_with_audio(root.path(), &["Local", "Remote"], 3);
        let executable = write_whisper_fixture(root.path());
        let descriptor = root.path().join("session.json");
        let before = fs::read(&descriptor).unwrap();
        let cancelled = AtomicBool::new(false);
        let error = retranscribe_with_progress(
            root.path(),
            &Configuration {
                executable,
                ..config()
            },
            &cancelled,
            |update| {
                if update.phase == ProgressPhase::Saving {
                    fs::remove_file(root.path().join("remote.wav")).unwrap();
                }
            },
        )
        .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::NotFound);
        assert!(error.to_string().contains("Remote"));
        assert_eq!(fs::read(descriptor).unwrap(), before);
        assert_eq!(
            fs::read_dir(root.path().join("versions")).unwrap().count(),
            0
        );
    }

    #[test]
    #[cfg(unix)]
    fn changed_audio_selection_during_saving_preserves_previous_version() {
        let root = tempfile::tempdir().unwrap();
        write_session_with_audio(root.path(), &["Local"], 3);
        let executable = write_whisper_fixture(root.path());
        let descriptor = root.path().join("session.json");
        let before = fs::read(&descriptor).unwrap();
        let error = retranscribe_with_progress(
            root.path(),
            &Configuration {
                executable,
                ..config()
            },
            &AtomicBool::new(false),
            |update| {
                if update.phase == ProgressPhase::Saving {
                    fs::write(root.path().join("local.flac"), b"new file").unwrap();
                }
            },
        )
        .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::WouldBlock);
        assert!(
            error
                .to_string()
                .contains("selected retained audio files changed")
        );
        assert_eq!(fs::read(descriptor).unwrap(), before);
        assert_eq!(
            fs::read_dir(root.path().join("versions")).unwrap().count(),
            0
        );
    }

    #[test]
    fn publication_failure_after_rename_removes_uncommitted_version() {
        let root = tempfile::tempdir().unwrap();
        let stage = root.path().join("stage");
        let target = root.path().join("v2");
        fs::create_dir(&stage).unwrap();
        fs::write(stage.join("transcript.jsonl"), b"content").unwrap();
        fs::write(root.path().join("local.wav"), b"audio").unwrap();
        let session = json!({"id":"meeting", "retainedAudioSources":["Local"]});
        let bytes = serde_json::to_vec(&session).unwrap();
        let descriptor = root.path().join("session.json");
        fs::write(&descriptor, &bytes).unwrap();
        let result = publish_version(Publication {
            session_dir: root.path(),
            session_path: &descriptor,
            meta_path: &root.path().join("meta.json"),
            root_manifest_path: &root.path().join("manifest.json"),
            initial_bytes: &bytes,
            meta_before: None,
            root_manifest_before: None,
            session: &session,
            expected_legs: &[("Local", root.path().join("local.wav"))],
            config: &config(),
            automatic: false,
            cancelled: &AtomicBool::new(false),
            stage: &stage,
            version_dir: &target,
            version_id: "v2",
            pending_session_bytes: b"invalid json",
            updated_versions: &[],
        });
        assert!(result.is_err());
        assert!(!target.exists());
        assert_eq!(fs::read(descriptor).unwrap(), bytes);
    }

    #[test]
    fn refuses_unfinalized_session_without_touching_original_files() {
        let temp = tempfile::tempdir().unwrap();
        let session = temp.path();
        fs::write(
            session.join("session.json"),
            r#"{"schemaVersion":4,"id":"meeting","endedAtUtc":null,"retainedAudioSources":["Local"]}"#,
        ).unwrap();
        fs::write(session.join("local.wav"), b"original audio").unwrap();
        let error = retranscribe(session, &config(), &AtomicBool::new(false), |_| {}).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
        assert_eq!(
            fs::read(session.join("local.wav")).unwrap(),
            b"original audio"
        );
        assert!(!session.join("versions").exists());
    }

    #[test]
    fn cancellation_before_staging_leaves_session_and_audio_untouched() {
        let temp = tempfile::tempdir().unwrap();
        let session = temp.path();
        let original = br#"{"schemaVersion":4,"id":"meeting","endedAtUtc":"2026-01-01T00:00:00Z","retainedAudioSources":["Local"]}"#;
        fs::write(session.join("session.json"), original).unwrap();
        fs::write(session.join("local.wav"), b"original audio").unwrap();
        let cancelled = AtomicBool::new(true);
        let error = retranscribe(session, &config(), &cancelled, |_| {}).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::Interrupted);
        assert_eq!(fs::read(session.join("session.json")).unwrap(), original);
        assert_eq!(
            fs::read(session.join("local.wav")).unwrap(),
            b"original audio"
        );
        assert!(!session.join("versions").exists());
    }

    #[test]
    fn real_whisper_audio_roundtrip_opens_and_verifies_as_a_notebook() {
        let (executable, model, input) = match (
            std::env::var_os("SONAFOLIO_TEST_WHISPER"),
            std::env::var_os("SONAFOLIO_TEST_WHISPER_MODEL"),
            std::env::var_os("SONAFOLIO_TEST_AUDIO"),
        ) {
            (Some(executable), Some(model), Some(input)) => (
                Path::new(&executable).to_owned(),
                Path::new(&model).to_owned(),
                Path::new(&input).to_owned(),
            ),
            _ => return,
        };
        let temp = tempfile::tempdir().unwrap();
        let session = temp.path();
        let audio = session.join("local.wav");
        fs::copy(&input, &audio).unwrap();
        fs::write(
            session.join("session.json"),
            br#"{
            "schemaVersion":4,"id":"meeting","app":"Manual",
            "startedAtUtc":"2026-01-01T10:00:00Z","endedAtUtc":"2026-01-01T10:01:00Z",
            "durationMs":60000,"language":"fr","model":"base","backend":"cpu",
            "retainedAudioSources":["Local"],"activeVersion":"v1","versions":[]
        }"#,
        )
        .unwrap();
        let config = Configuration {
            executable,
            model,
            language: Some("fr".into()),
            prompt: None,
            runtime: sonafolio_speech::Runtime::WhisperCpp { cpu_only: true },
            fallbacks: Vec::new(),
            timeout: Duration::from_secs(300),
        };
        let version = retranscribe(session, &config, &AtomicBool::new(false), |_| {}).unwrap();
        let first_version = version.version.clone();
        let notebook =
            sonafolio_notebook::Notebook::open_version(session, &version.version).unwrap();
        assert!(!notebook.transcript.is_empty());
        let report = sonafolio_notebook::verify_integrity(session, "meeting", &version.version)
            .unwrap()
            .expect("version integrity seal");
        assert!(
            report.changed.is_empty(),
            "changed files: {:?}",
            report.changed
        );
        assert!(
            report.missing.is_empty(),
            "missing files: {:?}",
            report.missing
        );

        // Verify the self-contained FLAC path with the same real speech runtime where FFmpeg
        // is installed. This changes only the temporary test fixture.
        if Command::new("ffmpeg")
            .arg("-version")
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .is_ok()
        {
            let flac = session.join("local.flac");
            fs::remove_file(&audio).unwrap();
            let status = Command::new("ffmpeg")
                .args(["-nostdin", "-loglevel", "error", "-y", "-i"])
                .arg(&input)
                .args(["-c:a", "flac"])
                .arg(&flac)
                .status()
                .unwrap();
            assert!(status.success());
            let original_session = fs::read(session.join("session.json")).unwrap();
            let version = retranscribe(session, &config, &AtomicBool::new(false), |_| {}).unwrap();
            assert_ne!(version.version, "v1");
            assert_ne!(
                fs::read(session.join("session.json")).unwrap(),
                original_session
            );
            let notebook =
                sonafolio_notebook::Notebook::open_version(session, &version.version).unwrap();
            assert!(!notebook.transcript.is_empty());
            let report = sonafolio_notebook::verify_integrity(session, "meeting", &version.version)
                .unwrap()
                .expect("FLAC version integrity seal");
            assert!(
                report.changed.is_empty(),
                "changed files: {:?}",
                report.changed
            );
            assert!(
                report.missing.is_empty(),
                "missing files: {:?}",
                report.missing
            );
            let prior_report =
                sonafolio_notebook::verify_integrity(session, "meeting", &first_version)
                    .unwrap()
                    .expect("prior version integrity seal");
            assert!(
                prior_report.changed.is_empty(),
                "prior changed files: {:?}",
                prior_report.changed
            );
            assert!(
                prior_report.missing.is_empty(),
                "prior missing files: {:?}",
                prior_report.missing
            );
        }
        if let Some(target) = std::env::var_os("SONAFOLIO_TEST_KEEP_SESSION") {
            let target = Path::new(&target);
            fs::create_dir_all(target.parent().unwrap()).unwrap();
            let _ = fs::remove_dir_all(target);
            copy_fixture_tree(session, target);
        }
    }

    fn copy_fixture_tree(source: &Path, target: &Path) {
        fs::create_dir_all(target).unwrap();
        for entry in fs::read_dir(source).unwrap() {
            let entry = entry.unwrap();
            let destination = target.join(entry.file_name());
            if entry.file_type().unwrap().is_dir() {
                copy_fixture_tree(&entry.path(), &destination);
            } else {
                fs::copy(entry.path(), destination).unwrap();
            }
        }
    }
}
