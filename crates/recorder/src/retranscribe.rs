//! Creates a new, immutable transcript version from audio retained in a finalized session.
//!
//! The version directory is staged beside its final destination. It is published before the
//! session record is atomically updated, and is removed on every pre-commit failure. Existing
//! audio and transcript versions are never rewritten.

use hound::{SampleFormat, WavSpec, WavWriter};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sonafolio_inference::{Client as RemoteClient, Endpoint};
use sonafolio_notebook::{Notebook, stage_current_session_text, vocabulary};
use sonafolio_speech::{Configuration, PARAKEET_MODEL_ID, Runtime, Transcriber};
use std::{
    fs::{self, File},
    io::{self, BufWriter, Read, Write},
    path::Path,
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
}

enum Mode<'a> {
    Local(&'a Configuration),
    Remote {
        client: Box<RemoteClient>,
        model: String,
        origin: String,
        requested_language: Option<&'a str>,
    },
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
        Mode::Local(config),
        cancelled,
        &mut progress,
        false,
    )
}

/// Re-transcribes a freshly captured session only while its original transcript is still the
/// sole, unedited version. Returns `Ok(None)` when there is no retained audio, the selected model
/// duplicates the captured model, or a user choice already exists.
pub fn retranscribe_automatically(
    session_dir: &Path,
    config: &Configuration,
    cancelled: &AtomicBool,
) -> io::Result<Option<Retranscribed>> {
    if !automatic_refinement_needed(session_dir, config)? {
        return Ok(None);
    }
    let result = retranscribe_inner(
        session_dir,
        Mode::Local(config),
        cancelled,
        &mut |_| {},
        true,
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

fn automatic_refinement_safe(
    session_dir: &Path,
    session: &Value,
    config: &Configuration,
) -> io::Result<bool> {
    if session.get("endedAtUtc").is_none_or(Value::is_null)
        || session
            .get("activeVersion")
            .and_then(Value::as_str)
            .is_some_and(|version| version != "v1")
        || session
            .get("versions")
            .and_then(Value::as_array)
            .is_some_and(|versions| !versions.is_empty())
    {
        return Ok(false);
    }
    let Some(sources) = session
        .get("retainedAudioSources")
        .and_then(Value::as_array)
    else {
        return Ok(false);
    };
    let has_retained_audio = ["Local", "Remote"].into_iter().any(|source| {
        sources.iter().any(|entry| entry.as_str() == Some(source))
            && ["flac", "wav"].into_iter().any(|extension| {
                session_dir
                    .join(format!("{}.{extension}", source.to_ascii_lowercase()))
                    .is_file()
            })
    });
    if !has_retained_audio {
        return Ok(false);
    }

    let current_weights = session["weightsFile"].as_str().unwrap_or_default();
    let current_model = session["model"].as_str().unwrap_or_default();
    let current_backend = session["backend"].as_str().unwrap_or_default();
    let chosen_model = config.model.file_name().map(|name| name.to_string_lossy());
    let already_used = match config.runtime {
        Runtime::MlxWhisper => {
            (current_backend.is_empty() || current_backend == "mlx")
                && if current_model.is_empty() {
                    matches!(
                        current_weights,
                        "model.safetensors" | "weights.safetensors" | "weights.npz"
                    )
                } else {
                    chosen_model.as_deref() == Some(current_model)
                }
        }
        // The managed FastFlowLM route currently has one pinned model.
        Runtime::FastFlowLmWhisper { .. } => {
            (current_backend.is_empty() || current_backend == "npu")
                && (current_model.is_empty() || current_model == "whisper-v3:turbo")
                && current_weights == "model.q4nx"
        }
        _ => chosen_model.as_deref() == Some(current_weights),
    };
    if already_used {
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

/// Re-transcribes one finalized recording through an explicitly selected remote endpoint.
/// Audio leaves this process only as short, locally voice-gated PCM WAV requests.
pub fn retranscribe_remote(
    session_dir: &Path,
    endpoint: Endpoint,
    requested_language: Option<&str>,
    cancelled: &AtomicBool,
    mut progress: impl FnMut(&str),
) -> io::Result<Retranscribed> {
    let model = endpoint.model().trim().to_owned();
    let origin = endpoint.origin().to_owned();
    let client = RemoteClient::new(endpoint).map_err(remote_error)?;
    retranscribe_inner(
        session_dir,
        Mode::Remote {
            client: Box::new(client),
            model,
            origin,
            requested_language,
        },
        cancelled,
        &mut progress,
        false,
    )
}

fn retranscribe_inner(
    session_dir: &Path,
    mode: Mode<'_>,
    cancelled: &AtomicBool,
    progress: &mut impl FnMut(&str),
    automatic: bool,
) -> io::Result<Retranscribed> {
    let session_dir = session_dir.canonicalize()?;
    let session_path = session_dir.join("session.json");
    let root_manifest_path = session_dir.join("manifest.json");
    let (initial_bytes, root_manifest_before) = {
        let _lock = sonafolio_notebook::lock_session(&session_dir)?;
        sonafolio_notebook::recover_seal_updates(&session_dir)?;
        (fs::read(&session_path)?, fs::read(&root_manifest_path).ok())
    };
    let session: Value = serde_json::from_slice(&initial_bytes).map_err(invalid_json)?;
    let session_id = string(&session, "id")?;
    if !portable_component(session_id) {
        return Err(invalid("Invalid session id"));
    }
    if session.get("endedAtUtc").is_none_or(Value::is_null) {
        return Err(invalid("This recording has not finished"));
    }

    let retained = match session.get("retainedAudioSources") {
        None | Some(Value::Null) => None,
        Some(Value::Array(sources)) => Some(sources),
        Some(_) => return Err(invalid("Session retained audio sources are invalid")),
    };
    let mut legs = Vec::new();
    for source in ["Local", "Remote"] {
        if retained
            .is_some_and(|sources| !sources.iter().any(|entry| entry.as_str() == Some(source)))
        {
            continue;
        }
        let stem = source.to_ascii_lowercase();
        let flac = session_dir.join(format!("{stem}.flac"));
        let wav = session_dir.join(format!("{stem}.wav"));
        if flac.is_file() {
            legs.push((source, flac));
        } else if wav.is_file() {
            legs.push((source, wav));
        }
    }
    if legs.is_empty() {
        return Err(invalid("No retained audio found for this session"));
    }

    let remote = matches!(&mode, Mode::Remote { .. });
    if remote {
        validate_remote_audio_paths(&session_dir, &legs)?;
    }

    check_cancelled(cancelled)?;
    let version_number = next_version_number(&session, &session_dir)?;
    let (version_model, model_slug, remote_origin) = match &mode {
        Mode::Local(config) => {
            let slug = if matches!(config.runtime, Runtime::Parakeet { .. }) {
                PARAKEET_MODEL_ID.to_owned()
            } else {
                model_slug(&config.model)
            };
            (String::new(), slug, None)
        }
        Mode::Remote { model, origin, .. } => {
            let model = model.trim().to_owned();
            if model.is_empty() {
                return Err(invalid("Remote re-transcription requires a model name"));
            }
            let slug = safe_model_slug(&model);
            (model, slug, Some(origin.clone()))
        }
    };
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
    let (prompt, local_config, vocabulary_applied) = match &mode {
        Mode::Local(config) => {
            let mut configured = (**config).clone();
            crate::apply_vocabulary_prompt(&mut configured, &global, &collections);
            let applied = config.prompt.is_none() && configured.prompt.is_some();
            (None, Some(configured), applied)
        }
        Mode::Remote { .. } => {
            let prompt =
                sonafolio_notebook::matters::build_initial_prompt(Some(&global), &collections);
            let applied = !prompt.is_empty();
            (applied.then_some(prompt), None, applied)
        }
    };
    let corrections = vocabulary::Corrections::with_global(Some(&global), &collections);
    let mut published = false;
    let mut committed = false;
    let mut preserve_published = false;
    let mut warning = None;

    let result = (|| {
        let mut lines = Vec::new();
        let mut detected_languages = Vec::new();
        let mut actual_model = String::new();
        let mut weights_file = Value::Null;
        let mut backend = String::new();
        let mut transcriber = local_config.as_ref().map(Transcriber::new);
        let remote_client = match &mode {
            Mode::Remote { client, .. } => Some(client),
            Mode::Local(_) => None,
        };
        for (source, audio_path) in &legs {
            check_cancelled(cancelled)?;
            progress(source);
            let scratch = tempfile::tempdir()?;
            match (&mode, &mut transcriber, &remote_client) {
                (Mode::Local(_), Some(transcriber), _) => {
                    let wav_path = if audio_path
                        .extension()
                        .and_then(|v| v.to_str())
                        .is_some_and(|ext| ext.eq_ignore_ascii_case("wav"))
                    {
                        audio_path.to_path_buf()
                    } else {
                        let wav = scratch.path().join("input.wav");
                        decode_audio(audio_path, &wav, cancelled)?;
                        wav
                    };
                    let transcript = transcriber.transcribe_file(&wav_path, cancelled)?;
                    if let Some(language) = transcript.language.as_ref()
                        && !detected_languages.contains(language)
                    {
                        detected_languages.push(language.clone());
                    }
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
                            transcript.language.as_deref(),
                        );
                    }
                }
                (
                    Mode::Remote {
                        requested_language, ..
                    },
                    _,
                    Some(client),
                ) => {
                    let wav = scratch.path().join("normalized.wav");
                    decode_audio(audio_path, &wav, cancelled)?;
                    let samples = read_mono_16k(&wav, cancelled)?;
                    for (start, end) in speech_slices(&samples, cancelled)? {
                        check_cancelled(cancelled)?;
                        let request = pcm_wav(&samples[start..end])?;
                        let response = client
                            .transcribe(
                                &request,
                                *requested_language,
                                prompt.as_deref(),
                                std::time::Duration::from_secs(300),
                                cancelled,
                            )
                            .map_err(remote_error)?;
                        if let Some(language) = response.language.as_deref()
                            && !detected_languages.iter().any(|seen| seen == language)
                        {
                            detected_languages.push(language.to_owned());
                        }
                        if response
                            .no_speech_probability
                            .is_none_or(|probability| probability < 0.6)
                        {
                            let start_ms = start as u64 * 1000 / u64::from(SAMPLE_RATE);
                            let end_ms = end as u64 * 1000 / u64::from(SAMPLE_RATE);
                            push_line(
                                &mut lines,
                                source,
                                start_ms,
                                end_ms,
                                &response.text,
                                response.language.as_deref(),
                            );
                        }
                    }
                    actual_model.clone_from(&version_model);
                    weights_file = Value::String(version_model.clone());
                    backend = "REMOTE".to_owned();
                }
                _ => return Err(invalid("Invalid re-transcription engine state")),
            }
        }
        check_cancelled(cancelled)?;
        lines.sort_by(|a, b| {
            a["startMs"]
                .as_u64()
                .cmp(&b["startMs"].as_u64())
                .then_with(|| {
                    source_rank(a["source"].as_str()).cmp(&source_rank(b["source"].as_str()))
                })
        });
        for (index, line) in lines.iter_mut().enumerate() {
            line["seq"] = json!(index + 1);
        }
        write_jsonl(&stage.join("transcript.jsonl"), &lines)?;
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
        let previous_versions = current
            .get("versions")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let default_language = match &mode {
            Mode::Local(config) if matches!(config.runtime, Runtime::Parakeet { .. }) => "",
            Mode::Local(_) => string(&session, "language").unwrap_or(""),
            Mode::Remote {
                requested_language, ..
            } => requested_language.unwrap_or(""),
        };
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
                match &mode { Mode::Local(config) => config.model.display().to_string(), Mode::Remote { .. } => version_model.clone() }
            } else { actual_model },
            "weightsFile":weights_file,
            "backend":backend,
            "language":language,
            "createdAtUtc":utc_now()?,
            "vocabularyApplied":vocabulary_applied,
        });
        if let Some(origin) = remote_origin {
            entry["remoteEndpoint"] = json!(origin);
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

        // Caller-visible lock lets Rust correction and activation writes serialize through the
        // same stable sibling lock. Byte snapshots also detect external .NET writers.
        let _lock = sonafolio_notebook::lock_session(&session_dir)?;
        sonafolio_notebook::recover_seal_updates(&session_dir)?;
        if fs::read(&session_path)? != initial_bytes
            || fs::read(&meta_path).ok() != meta_before
            || fs::read(&root_manifest_path).ok() != root_manifest_before
        {
            return Err(io::Error::new(
                io::ErrorKind::WouldBlock,
                "Session metadata changed during re-transcription; retry to avoid overwriting it",
            ));
        }
        if automatic
            && !matches!(&mode, Mode::Local(config) if automatic_refinement_safe(&session_dir, &session, config)?)
        {
            return Err(io::Error::new(
                io::ErrorKind::WouldBlock,
                "A user choice changed during automatic refinement; the active transcript was preserved",
            ));
        }
        check_cancelled(cancelled)?;

        // The folder is complete before session.json points at it. If pointer replacement fails,
        // remove it only when a read confirms no competing writer changed the pointer.
        fs::rename(stage, &version_dir)?;
        published = true;
        // session.txt is a session-level document and can contain a saved
        // summary from .NET. Generate it only when the notebook has no copy.
        let session_text = session_dir.join("session.txt");
        let projection = match fs::symlink_metadata(&session_text) {
            Ok(_) => None,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                let notebook = Notebook::project_pending_session(
                    &session_dir,
                    &version_id,
                    &pending_session_bytes,
                )?;
                Some(stage_current_session_text(&session_dir, &notebook)?)
            }
            Err(error) => return Err(error),
        };
        let mut version_ids = vec!["v1".to_owned()];
        version_ids.extend(
            updated_versions
                .iter()
                .filter_map(|v| v.get("id")?.as_str().map(str::to_owned)),
        );
        check_cancelled(cancelled)?;
        sonafolio_notebook::prepare_seal_updates(
            &session_dir,
            &[sonafolio_notebook::SealUpdate::new(
                &version_ids,
                Path::new("session.json"),
                Some(&initial_bytes),
                &pending_session_bytes,
            )],
        )?;
        match atomic_write_bytes(&session_path, &pending_session_bytes) {
            Ok(()) => committed = true,
            Err(error) => match fs::read(&session_path) {
                Ok(bytes) if bytes == pending_session_bytes => committed = true,
                Ok(bytes) if bytes == initial_bytes => {
                    let _ = fs::remove_dir_all(&version_dir);
                    published = false;
                    let _ = sonafolio_notebook::recover_seal_updates(&session_dir);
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
        if let Err(error) = sonafolio_notebook::recover_seal_updates(&session_dir) {
            warning = Some(format!(
                "Prior integrity seals could not be refreshed: {error}"
            ));
        }
        if let Some(projection) = projection {
            let result = match projection.persist_noclobber(&session_text) {
                Ok(_) => sonafolio_notebook::refresh_seals(
                    &session_dir,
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
        if let Err(error) = sync_directory(&session_dir) {
            warning.get_or_insert_with(|| format!("Session directory sync failed: {error}"));
        }
        Ok(Retranscribed {
            version: version_id.clone(),
            warning: warning.clone(),
        })
    })();

    match result {
        Ok(result) => Ok(result),
        Err(error) => {
            if published
                && !committed
                && !preserve_published
                && version_dir.exists()
                && fs::read(&session_path).ok().as_deref() == Some(initial_bytes.as_slice())
            {
                let _ = fs::remove_dir_all(&version_dir);
            }
            Err(error)
        }
    }
}

fn validate_remote_audio_paths(
    session_dir: &Path,
    legs: &[(&str, std::path::PathBuf)],
) -> io::Result<()> {
    // Validate every source before the first request. Remote mode never follows a linked
    // retained-audio entry, even when its target happens to remain inside the session.
    for (_, path) in legs {
        let metadata = fs::symlink_metadata(path)?;
        if !metadata.file_type().is_file() || path.canonicalize()?.parent() != Some(session_dir) {
            return Err(invalid(
                "Remote re-transcription requires regular retained audio files inside the session",
            ));
        }
    }
    Ok(())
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

fn read_mono_16k(path: &Path, cancelled: &AtomicBool) -> io::Result<Vec<i16>> {
    let reader = hound::WavReader::open(path).map_err(io::Error::other)?;
    if reader.spec().channels != 1
        || reader.spec().sample_rate != SAMPLE_RATE
        || reader.spec().sample_format != SampleFormat::Int
        || reader.spec().bits_per_sample != 16
    {
        return Err(invalid(
            "Audio normalization produced an unsupported WAV format",
        ));
    }
    let mut samples = Vec::new();
    for (index, sample) in reader.into_samples::<i16>().enumerate() {
        if index % SAMPLE_RATE as usize == 0 {
            check_cancelled(cancelled)?;
        }
        samples.push(sample.map_err(io::Error::other)?);
    }
    Ok(samples)
}

fn speech_slices(samples: &[i16], cancelled: &AtomicBool) -> io::Result<Vec<(usize, usize)>> {
    const FRAME: usize = 320; // 20 ms at 16 kHz
    const PAD: usize = 2_400;
    const JOIN_GAP: usize = 4_000;
    const MAX_SLICE: usize = 320_000; // cap each upload at 20 seconds
    let mut voiced = Vec::<(usize, usize)>::new();
    for (index, frame) in samples.chunks(FRAME).enumerate() {
        if index % 1024 == 0 {
            check_cancelled(cancelled)?;
        }
        let energy = frame
            .iter()
            .map(|sample| f64::from(*sample).powi(2))
            .sum::<f64>()
            / frame.len().max(1) as f64;
        // -42 dBFS RMS floor. This is a local upload gate, not a transcript VAD claim.
        if energy.sqrt() >= 260.0 {
            let start = index * FRAME;
            let end = (start + frame.len()).min(samples.len());
            if let Some(last) = voiced.last_mut()
                && start.saturating_sub(last.1) <= JOIN_GAP
            {
                last.1 = end;
            } else {
                voiced.push((start, end));
            }
        }
    }
    let mut slices = Vec::new();
    for (start, end) in voiced {
        let mut start = start.saturating_sub(PAD);
        let end = (end + PAD).min(samples.len());
        while start < end {
            let next = (start + MAX_SLICE).min(end);
            slices.push((start, next));
            start = next;
        }
    }
    Ok(slices)
}

fn pcm_wav(samples: &[i16]) -> io::Result<Vec<u8>> {
    let data_len = samples
        .len()
        .checked_mul(2)
        .and_then(|size| u32::try_from(size).ok())
        .ok_or_else(|| invalid("Remote speech slice is too large"))?;
    let riff_len = 36u32
        .checked_add(data_len)
        .ok_or_else(|| invalid("Remote speech slice is too large"))?;
    let mut bytes = Vec::with_capacity(44 + data_len as usize);
    bytes.extend_from_slice(b"RIFF");
    bytes.extend_from_slice(&riff_len.to_le_bytes());
    bytes.extend_from_slice(b"WAVEfmt ");
    bytes.extend_from_slice(&16u32.to_le_bytes());
    bytes.extend_from_slice(&1u16.to_le_bytes());
    bytes.extend_from_slice(&1u16.to_le_bytes());
    bytes.extend_from_slice(&SAMPLE_RATE.to_le_bytes());
    bytes.extend_from_slice(&(SAMPLE_RATE * 2).to_le_bytes());
    bytes.extend_from_slice(&2u16.to_le_bytes());
    bytes.extend_from_slice(&16u16.to_le_bytes());
    bytes.extend_from_slice(b"data");
    bytes.extend_from_slice(&data_len.to_le_bytes());
    for sample in samples {
        bytes.extend_from_slice(&sample.to_le_bytes());
    }
    Ok(bytes)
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

fn safe_model_slug(model: &str) -> String {
    let slug = model
        .trim()
        .chars()
        .take(80)
        .map(|character| {
            if character.is_ascii_alphanumeric() || matches!(character, '.' | '_' | '-') {
                character
            } else {
                '-'
            }
        })
        .collect::<String>()
        .trim_matches(['.', '-'])
        .to_owned();
    if slug.is_empty() {
        "remote-model".to_owned()
    } else {
        slug
    }
}

fn remote_error(error: sonafolio_inference::Error) -> io::Error {
    match error {
        sonafolio_inference::Error::Cancelled => io::Error::new(
            io::ErrorKind::Interrupted,
            "Remote re-transcription cancelled",
        ),
        sonafolio_inference::Error::Deadline { .. } => io::Error::new(
            io::ErrorKind::TimedOut,
            "Remote transcription request timed out",
        ),
        _ => io::Error::other("Remote transcription request failed"),
    }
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
    use std::path::PathBuf;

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
    use std::{
        io::Read,
        net::{TcpListener, TcpStream},
        process::Command,
        thread,
        time::Duration,
    };

    #[test]
    fn remote_speech_gate_skips_silence_and_bounds_each_upload() {
        let not_cancelled = AtomicBool::new(false);
        assert!(
            speech_slices(&vec![0; SAMPLE_RATE as usize], &not_cancelled)
                .unwrap()
                .is_empty()
        );
        let mut samples = vec![0i16; SAMPLE_RATE as usize * 45];
        samples[SAMPLE_RATE as usize..SAMPLE_RATE as usize * 44].fill(12_000);
        let slices = speech_slices(&samples, &not_cancelled).unwrap();
        assert!(!slices.is_empty());
        assert!(
            slices
                .iter()
                .all(|(start, end)| start < end && end - start <= 320_000)
        );
        assert!(
            slices
                .iter()
                .all(|(start, end)| samples[*start..*end].iter().any(|sample| *sample != 0))
        );
    }

    #[test]
    fn remote_pcm_wav_is_mono_16k_and_contains_no_metadata() {
        let samples = [1i16, -2, 300];
        let wav = pcm_wav(&samples).unwrap();
        assert_eq!(&wav[..4], b"RIFF");
        assert_eq!(&wav[8..12], b"WAVE");
        assert_eq!(
            u32::from_le_bytes(wav[24..28].try_into().unwrap()),
            SAMPLE_RATE
        );
        assert_eq!(u16::from_le_bytes(wav[22..24].try_into().unwrap()), 1);
        assert_eq!(u32::from_le_bytes(wav[40..44].try_into().unwrap()), 6);
        assert_eq!(&wav[44..], &[1, 0, 254, 255, 44, 1]);
    }

    #[cfg(unix)]
    #[test]
    fn remote_preflight_rejects_audio_symlinks_before_any_request() {
        use std::os::unix::fs::symlink;

        let temp = tempfile::tempdir().unwrap();
        let session = temp.path().join("session");
        fs::create_dir(&session).unwrap();
        let outside = temp.path().join("outside.wav");
        fs::write(&outside, b"not audio").unwrap();
        let linked = session.join("local.wav");
        symlink(&outside, &linked).unwrap();
        let result = validate_remote_audio_paths(&session, &[("Local", linked)]);
        assert_eq!(result.unwrap_err().kind(), io::ErrorKind::InvalidData);
    }

    #[test]
    fn remote_auto_detect_omits_the_saved_notebook_language() {
        let temp = tempfile::tempdir().unwrap();
        let session = temp.path();
        write_remote_session(session, &["Local"]);
        let descriptor = session.join("session.json");
        let mut saved: Value = serde_json::from_slice(&fs::read(&descriptor).unwrap()).unwrap();
        saved["language"] = json!("fr");
        write_json(&descriptor, &saved).unwrap();
        let (endpoint, requests, server) = local_remote_fixture(&[200]);
        retranscribe_remote(session, endpoint, None, &AtomicBool::new(false), |_| {}).unwrap();
        server.join().unwrap();
        let requests = requests.join().unwrap();
        assert_eq!(requests.len(), 1);
        assert!(!String::from_utf8_lossy(&requests[0]).contains("name=\"language\""));
    }

    #[test]
    fn remote_two_track_run_publishes_origin_model_and_timestamps_atomically() {
        let temp = tempfile::tempdir().unwrap();
        let session = temp.path();
        write_remote_session(session, &["Local", "Remote"]);
        let descriptor = session.join("session.json");
        let mut legacy: Value = serde_json::from_slice(&fs::read(&descriptor).unwrap()).unwrap();
        legacy
            .as_object_mut()
            .unwrap()
            .remove("retainedAudioSources");
        let initial = json_bytes(&legacy).unwrap();
        fs::write(&descriptor, &initial).unwrap();
        let session_text = b"Planning\n\nMatter(s): Case\nParticipants: Morgan\nDate: 2026-01-01\nMedium: Other\nDescription: Final\nSummary: Confirmed.\n";
        fs::write(session.join("session.txt"), session_text).unwrap();
        let seal = seal_bytes("session.txt", session_text, "2026-01-01T00:01:00Z");
        write_json(
            &session.join("manifest.json"),
            &json!({
                "schemaVersion":1,"sessionId":"meeting","versionId":"v1","files":[seal]
            }),
        )
        .unwrap();
        let (endpoint, requests, server) = local_remote_fixture(&[200, 200]);
        let origin = endpoint.origin().to_owned();

        let result = retranscribe_remote(
            session,
            endpoint,
            Some("en"),
            &AtomicBool::new(false),
            |_| {},
        )
        .unwrap();
        server.join().unwrap();
        assert_ne!(fs::read(session.join("session.json")).unwrap(), initial);
        assert_eq!(fs::read(session.join("session.txt")).unwrap(), session_text);
        assert!(
            sonafolio_notebook::verify_integrity(session, "meeting", "v1")
                .unwrap()
                .unwrap()
                .changed
                .is_empty()
        );
        let saved: Value =
            serde_json::from_slice(&fs::read(session.join("session.json")).unwrap()).unwrap();
        let version = saved["versions"].as_array().unwrap().last().unwrap();
        assert_eq!(version["backend"], "REMOTE");
        assert_eq!(version["model"], "server-model");
        assert_eq!(version["weightsFile"], "server-model");
        assert_eq!(version["remoteEndpoint"], origin);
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
        for line in lines.lines() {
            let segment: Value = serde_json::from_str(line).unwrap();
            assert!(segment["startMs"].as_u64().unwrap() >= 800);
            assert!(segment["endMs"].as_u64().unwrap() <= 2_200);
        }
        let requests = requests.join().unwrap();
        assert_eq!(requests.len(), 2);
        assert!(
            requests
                .iter()
                .all(|body| body.windows(4).any(|window| window == b"RIFF"))
        );
        assert!(
            requests
                .iter()
                .all(|body| !body.windows(9).any(|window| window == b"local.wav"))
        );
        assert!(
            requests
                .iter()
                .all(|body| !body.windows(10).any(|window| window == b"remote.wav"))
        );
        let integrity = sonafolio_notebook::verify_integrity(session, "meeting", &result.version)
            .unwrap()
            .expect("published transcript seal");
        assert!(integrity.changed.is_empty());
        assert!(integrity.missing.is_empty());
    }

    #[test]
    fn remote_failure_on_second_track_does_not_publish_partial_version() {
        let temp = tempfile::tempdir().unwrap();
        let session = temp.path();
        write_remote_session(session, &["Local", "Remote"]);
        let initial = fs::read(session.join("session.json")).unwrap();
        let (endpoint, _requests, server) = local_remote_fixture(&[200, 400]);

        let error = retranscribe_remote(session, endpoint, None, &AtomicBool::new(false), |_| {})
            .unwrap_err();
        server.join().unwrap();
        assert_eq!(fs::read(session.join("session.json")).unwrap(), initial);
        let entries = fs::read_dir(session.join("versions"))
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap();
        assert!(
            entries.is_empty(),
            "staged remote version leaked after error"
        );
        assert_eq!(error.kind(), io::ErrorKind::Other);
    }

    #[test]
    fn cancelled_remote_job_does_not_contact_endpoint_or_stage_a_version() {
        let temp = tempfile::tempdir().unwrap();
        let session = temp.path();
        write_remote_session(session, &["Local"]);
        let initial = fs::read(session.join("session.json")).unwrap();
        let endpoint = Endpoint::new("http://127.0.0.1:1", "server-model", None).unwrap();
        let error = retranscribe_remote(session, endpoint, None, &AtomicBool::new(true), |_| {})
            .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::Interrupted);
        assert_eq!(fs::read(session.join("session.json")).unwrap(), initial);
        assert!(!session.join("versions").exists());
    }

    fn write_remote_session(session: &Path, sources: &[&str]) {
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
            for frame in 0..SAMPLE_RATE * 3 {
                let sample = if (SAMPLE_RATE..SAMPLE_RATE * 2).contains(&frame) {
                    10_000i16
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

    fn local_remote_fixture(
        statuses: &[u16],
    ) -> (
        Endpoint,
        thread::JoinHandle<Vec<Vec<u8>>>,
        thread::JoinHandle<()>,
    ) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let endpoint = Endpoint::new(&format!("http://{address}"), "server-model", None).unwrap();
        let statuses = statuses.to_vec();
        let (send, receive) = std::sync::mpsc::channel();
        let server = thread::spawn(move || {
            for status in statuses {
                let (stream, _) = listener.accept().unwrap();
                let request = read_http_request(stream, status);
                send.send(request).unwrap();
            }
        });
        let requests = thread::spawn(move || receive.into_iter().collect());
        (endpoint, requests, server)
    }

    fn read_http_request(mut stream: TcpStream, status: u16) -> Vec<u8> {
        use std::io::Write as _;
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        let mut bytes = Vec::new();
        let mut buffer = [0u8; 8192];
        let header_end = loop {
            let count = stream.read(&mut buffer).unwrap();
            assert_ne!(count, 0, "client closed before HTTP headers");
            bytes.extend_from_slice(&buffer[..count]);
            if let Some(position) = bytes.windows(4).position(|window| window == b"\r\n\r\n") {
                break position + 4;
            }
        };
        let headers = String::from_utf8_lossy(&bytes[..header_end]);
        let length = headers
            .lines()
            .find_map(|line| {
                let (name, value) = line.split_once(':')?;
                name.eq_ignore_ascii_case("content-length")
                    .then(|| value.trim().parse::<usize>().ok())
                    .flatten()
            })
            .expect("multipart request has Content-Length");
        while bytes.len() < header_end + length {
            let count = stream.read(&mut buffer).unwrap();
            assert_ne!(count, 0, "client closed during HTTP body");
            bytes.extend_from_slice(&buffer[..count]);
        }
        let (code, phrase, response) = if status == 200 {
            (
                200,
                "OK",
                br#"{"text":"recognized words","language":"en"}"#.as_slice(),
            )
        } else {
            (
                400,
                "Bad Request",
                br#"{"error":"fixture failure"}"#.as_slice(),
            )
        };
        stream.write_all(format!("HTTP/1.1 {code} {phrase}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", response.len()).as_bytes()).unwrap();
        stream.write_all(response).unwrap();
        bytes[header_end..header_end + length].to_vec()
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
