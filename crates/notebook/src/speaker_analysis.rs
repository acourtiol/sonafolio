//! Version-scoped automatic speaker analysis persistence.
//!
//! Analysis is an overlay: this module never rewrites transcript JSONL or text edits. It snapshots
//! every input whose change could invalidate the result and refuses to publish a stale run.
use crate::{
    Notebook, TextChange, invalid, lock_session, portable_component,
    projections::{read_if_present, stage_transcript_projections, version_content_dir},
    refresh_seals, stage_json,
};
use serde_json::{Map, Value, json};
use std::{
    collections::{BTreeMap, BTreeSet, HashMap, HashSet},
    fs, io,
    path::{Path, PathBuf},
};
use time::{OffsetDateTime, format_description::well_known::Rfc3339};

const METHOD: &str = "sonafolio-pyannote-campplus-v1";

#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub enum SpeakerSource {
    Local,
    Remote,
}

impl SpeakerSource {
    pub(crate) fn key(self) -> &'static str {
        match self {
            Self::Local => "Local",
            Self::Remote => "Remote",
        }
    }

    fn audio_stem(self) -> &'static str {
        match self {
            Self::Local => "local",
            Self::Remote => "remote",
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SpeakerSpan {
    pub start_ms: u64,
    pub end_ms: u64,
    pub cluster: u32,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SpeakerAnalysisTrack {
    pub source: SpeakerSource,
    pub spans: Vec<SpeakerSpan>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SpeakerSourceOverview {
    pub source: SpeakerSource,
    pub analyzed: bool,
    /// Automatic analysis preserves existing assignments and a declared personal microphone.
    pub has_identity: bool,
    /// There is retained audio and at least one valid raw speech segment for this source.
    pub eligible: bool,
    pub has_audio: bool,
    pub has_speech: bool,
}

#[derive(Clone)]
struct SpeechLine {
    seq: u64,
    start_ms: u64,
    end_ms: u64,
}

#[derive(Clone)]
struct RetainedAudio {
    entry: PathBuf,
    path: PathBuf,
    bytes: u64,
    modified: Option<std::time::SystemTime>,
}

impl RetainedAudio {
    fn snapshot(entry: PathBuf, path: PathBuf) -> io::Result<Self> {
        let metadata = fs::metadata(&path)?;
        Ok(Self {
            entry,
            path,
            bytes: metadata.len(),
            modified: metadata.modified().ok(),
        })
    }

    fn is_unchanged(&self) -> bool {
        self.entry
            .canonicalize()
            .is_ok_and(|path| path == self.path)
            && fs::metadata(&self.path).is_ok_and(|metadata| {
                metadata.len() == self.bytes && metadata.modified().ok() == self.modified
            })
    }
}

/// A read snapshot and the immutable version/input state against which analysis was performed.
pub struct SpeakerAnalysis {
    session: PathBuf,
    version: String,
    relative: PathBuf,
    speakers_path: PathBuf,
    session_before: Vec<u8>,
    transcript_path: PathBuf,
    transcript_before: Vec<u8>,
    speakers_before: Option<Vec<u8>>,
    meta_path: PathBuf,
    meta_before: Option<Vec<u8>>,
    edits_path: PathBuf,
    edits_before: Option<Vec<u8>>,
    speeches: BTreeMap<SpeakerSource, Vec<SpeechLine>>,
    audio: BTreeMap<SpeakerSource, RetainedAudio>,
    overview: Vec<SpeakerSourceOverview>,
}

impl SpeakerAnalysis {
    /// Delete only derived voice data in the selected local recording library. The saved
    /// speaker assignments, names, transcript, edits, and retained audio are preserved.
    ///
    /// Each direct session directory is cleaned while holding the same advisory session lock as
    /// speaker analysis and editing. The result counts sessions with at least one successful
    /// cleanup; failures are reported per session so a damaged notebook cannot stop the sweep.
    pub fn purge_local_library_voice_data(
        library: &Path,
    ) -> io::Result<(usize, Vec<(String, String)>)> {
        if !library.is_absolute() {
            return Err(invalid("The selected local library path must be absolute."));
        }
        let metadata = fs::symlink_metadata(library)?;
        if metadata.file_type().is_symlink() || !metadata.is_dir() {
            return Err(invalid(
                "The selected path is not a local library directory.",
            ));
        }
        let library = library.canonicalize()?;
        match fs::symlink_metadata(library.join("library-id")) {
            Ok(_) => {
                return Err(invalid(
                    "Shared libraries are not eligible for local voice-data cleanup.",
                ));
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }

        let sessions_path = library.join("sessions");
        let sessions_metadata = match fs::symlink_metadata(&sessions_path) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok((0, Vec::new())),
            Err(error) => return Err(error),
        };
        if sessions_metadata.file_type().is_symlink() || !sessions_metadata.is_dir() {
            return Err(invalid(
                "The local library sessions path is not a directory.",
            ));
        }
        let sessions_root = sessions_path.canonicalize()?;
        if sessions_root.parent() != Some(library.as_path()) {
            return Err(invalid(
                "The local library sessions directory resolves outside its library.",
            ));
        }

        let entries = fs::read_dir(&sessions_root)?;
        let mut touched = 0;
        let mut failures = Vec::new();
        for entry in entries {
            let entry = match entry {
                Ok(entry) => entry,
                Err(error) => {
                    failures.push(("<sessions>".to_owned(), error.to_string()));
                    continue;
                }
            };
            let name = entry.file_name();
            let id = name.to_string_lossy().into_owned();
            let entry_type = match entry.file_type() {
                Ok(entry_type) => entry_type,
                Err(error) => {
                    failures.push((id, error.to_string()));
                    continue;
                }
            };
            if entry_type.is_symlink() {
                failures.push((
                    id,
                    "Session path is a symbolic link; it was left unchanged.".to_owned(),
                ));
                continue;
            }
            if !entry_type.is_dir() {
                continue;
            }
            let session = entry.path();
            let canonical_session = match session.canonicalize() {
                Ok(path) => path,
                Err(error) => {
                    failures.push((id, error.to_string()));
                    continue;
                }
            };
            if canonical_session.parent() != Some(sessions_root.as_path()) {
                failures.push((
                    id,
                    "Session path does not remain directly inside the local library.".to_owned(),
                ));
                continue;
            }
            match purge_session_voice_data(&canonical_session) {
                Ok((changed, errors)) => {
                    if changed {
                        touched += 1;
                    }
                    if !errors.is_empty() {
                        failures.push((id, errors.join("; ")));
                    }
                }
                Err(error) => failures.push((id, error.to_string())),
            }
        }
        Ok((touched, failures))
    }

    /// Snapshot one transcript version and find the sources with retained speech audio.
    pub fn open(session: &Path, version: &str) -> io::Result<Self> {
        if !portable_component(version) {
            return Err(invalid("Invalid transcript version."));
        }
        let session_before = fs::read(session.join("session.json"))?;
        let session_root = session.canonicalize()?;
        // Validate that the selected version exists and is supported before exposing inputs.
        Notebook::open_version(session, version)?;
        let relative = version_content_dir(version);
        let folder = session.join(&relative);
        if !folder.canonicalize()?.starts_with(session.canonicalize()?) {
            return Err(invalid(
                "Transcript version folder points outside this notebook.",
            ));
        }
        let transcript_path = folder.join("transcript.jsonl");
        let transcript_before = fs::read(&transcript_path)?;
        let speakers_path = folder.join("speakers.json");
        let meta_path = session.join("meta.json");
        let edits_path = folder.join("edits.json");
        let speakers_before = read_if_present(&speakers_path)?;
        let meta_before = read_if_present(&meta_path)?;
        let edits_before = read_if_present(&edits_path)?;

        let mut speeches = BTreeMap::new();
        speeches.insert(SpeakerSource::Local, Vec::new());
        speeches.insert(SpeakerSource::Remote, Vec::new());
        for (index, line) in transcript_before.split(|byte| *byte == b'\n').enumerate() {
            if line.iter().all(u8::is_ascii_whitespace) {
                continue;
            }
            let value: Value = serde_json::from_slice(line).map_err(|error| {
                invalid(&format!("Invalid transcript row {}: {error}", index + 1))
            })?;
            if value.get("kind").and_then(Value::as_str) != Some("segment")
                || value
                    .get("text")
                    .and_then(Value::as_str)
                    .is_none_or(|text| text.trim().is_empty())
            {
                continue;
            }
            let Some(source) = parse_source(value.get("source").and_then(Value::as_str)) else {
                continue;
            };
            let (Some(seq), Some(start_ms), Some(end_ms)) = (
                value.get("seq").and_then(Value::as_u64),
                value.get("startMs").and_then(Value::as_u64),
                value.get("endMs").and_then(Value::as_u64),
            ) else {
                continue;
            };
            if end_ms <= start_ms {
                continue;
            }
            speeches
                .get_mut(&source)
                .expect("both sources are initialized")
                .push(SpeechLine {
                    seq,
                    start_ms,
                    end_ms,
                });
        }

        let mut audio = BTreeMap::new();
        for source in [SpeakerSource::Local, SpeakerSource::Remote] {
            for extension in ["flac", "wav"] {
                let path = session.join(format!("{}.{}", source.audio_stem(), extension));
                if path.is_file() {
                    let canonical = path.canonicalize()?;
                    if canonical.starts_with(&session_root) && canonical.is_file() {
                        audio.insert(source, RetainedAudio::snapshot(path, canonical)?);
                        break;
                    }
                }
            }
        }
        let speakers = parse_object(speakers_before.as_deref())?;
        validate_speakers(&speakers)?;
        let analyzed = string_set(speakers.get("diarisedSources"));
        let owned_keys = participant_cluster_keys(meta_before.as_deref())?;
        // A personal microphone in a two-track call already has an identity.
        // Leave shared rooms and microphone-only recordings open to diarization.
        let personal_mic = speeches
            .get(&SpeakerSource::Remote)
            .is_some_and(|rows| !rows.is_empty())
            && meta_before.as_deref().is_some_and(personal_microphone);
        let overview = [SpeakerSource::Local, SpeakerSource::Remote]
            .into_iter()
            .map(|source| {
                let has_audio = audio.contains_key(&source);
                let has_speech = speeches.get(&source).is_some_and(|lines| !lines.is_empty());
                SpeakerSourceOverview {
                    source,
                    analyzed: analyzed.contains(source.key()),
                    has_identity: (source == SpeakerSource::Local && personal_mic)
                        || has_identity(&speakers, source, &owned_keys),
                    eligible: has_audio && has_speech,
                    has_audio,
                    has_speech,
                }
            })
            .collect();

        Ok(Self {
            session: session.to_owned(),
            version: version.to_owned(),
            relative,
            speakers_path,
            session_before,
            transcript_path,
            transcript_before,
            speakers_before,
            meta_path,
            meta_before,
            edits_path,
            edits_before,
            speeches,
            audio,
            overview,
        })
    }

    /// Audio inputs for eligible sources, in deterministic local-then-remote order.
    pub fn audio(&self) -> impl Iterator<Item = (SpeakerSource, &Path)> {
        [SpeakerSource::Local, SpeakerSource::Remote]
            .into_iter()
            .filter_map(|source| {
                let overview = self.overview.iter().find(|item| item.source == source)?;
                if !overview.eligible {
                    return None;
                }
                self.audio
                    .get(&source)
                    .map(|audio| (source, audio.path.as_path()))
            })
    }

    pub fn overview(&self) -> &[SpeakerSourceOverview] {
        &self.overview
    }

    /// Merge fresh spans into this version's derived speaker overlay and refresh projections.
    /// Existing pins, manually named clusters, participant-owned keys, and text edits survive.
    pub fn commit(
        self,
        runs: &[SpeakerAnalysisTrack],
        only_if_unprocessed: bool,
    ) -> io::Result<TextChange> {
        self.commit_inner(runs, only_if_unprocessed, false)
            .map(|(change, _)| change)
    }

    /// Commits fresh diarisation and returns a snapshot-backed naming review for only the
    /// newly assigned, unprotected clusters.
    pub fn commit_for_voice_review(
        self,
        runs: &[SpeakerAnalysisTrack],
    ) -> io::Result<(TextChange, Option<SpeakerNameReview>)> {
        self.commit_inner(runs, false, true)
    }

    fn commit_inner(
        self,
        runs: &[SpeakerAnalysisTrack],
        only_if_unprocessed: bool,
        create_voice_review: bool,
    ) -> io::Result<(TextChange, Option<SpeakerNameReview>)> {
        let _lock = lock_session(&self.session)?;
        let mut speakers = parse_object(self.speakers_before.as_deref())?;
        validate_speakers(&speakers)?;
        if only_if_unprocessed {
            let session: Value =
                serde_json::from_slice(&self.session_before).map_err(io::Error::other)?;
            let active_version = session
                .get("activeVersion")
                .and_then(Value::as_str)
                .unwrap_or("v1");
            if active_version != self.version {
                return Err(io::Error::new(
                    io::ErrorKind::WouldBlock,
                    "The active transcript changed while speaker analysis was running.",
                ));
            }
        }
        let book = Notebook::open_version(&self.session, &self.version)?;
        let mut by_source = BTreeMap::<SpeakerSource, &SpeakerAnalysisTrack>::new();
        for run in runs {
            if by_source.insert(run.source, run).is_some() {
                return Err(invalid(
                    "Speaker analysis contains a duplicate audio source.",
                ));
            }
            for span in &run.spans {
                if span.end_ms <= span.start_ms {
                    return Err(invalid("Speaker analysis contains an invalid time span."));
                }
            }
        }
        let owned_keys = participant_cluster_keys(self.meta_before.as_deref())?;
        let mut reprocessed = Vec::new();
        for source in by_source.keys() {
            let overview = self
                .overview
                .iter()
                .find(|item| item.source == *source)
                .unwrap();
            if !overview.eligible {
                return Err(invalid(
                    "Speaker analysis source has no retained speech audio.",
                ));
            }
            if only_if_unprocessed
                && (overview.has_identity || has_identity(&speakers, *source, &owned_keys))
            {
                continue;
            }
            reprocessed.push(*source);
        }
        if reprocessed.is_empty() {
            return Ok((
                TextChange {
                    notebook: book,
                    changed: false,
                    warning: None,
                    selection: None,
                },
                None,
            ));
        }

        let mut protected_keys = edit_cluster_keys(self.edits_before.as_deref())?;
        protected_keys.extend(owned_keys);
        let protected_edit_sequences = edit_cluster_sequences(self.edits_before.as_deref())?;
        let mut merge_results = BTreeMap::<SpeakerSource, SourceMerge>::new();
        for source in &reprocessed {
            let merged = merge_source(
                &mut speakers,
                *source,
                by_source[source].spans.as_slice(),
                self.speeches.get(source).map(Vec::as_slice).unwrap_or(&[]),
                &protected_keys,
                protected_edit_sequences
                    .get(source)
                    .unwrap_or(&HashSet::new()),
            )?;
            merge_results.insert(*source, merged);
        }
        if speakers.get("diarisedSources").is_none() {
            speakers["diarisedSources"] = json!([]);
        }
        let sources = speakers["diarisedSources"]
            .as_array_mut()
            .ok_or_else(|| invalid("Invalid diarised source list."))?;
        for source in &reprocessed {
            if !sources
                .iter()
                .any(|entry| entry.as_str() == Some(source.key()))
            {
                sources.push(json!(source.key()));
            }
        }
        speakers["schemaVersion"] = json!(1);
        speakers["method"] = json!(METHOD);
        speakers["diarisedAtUtc"] = json!(
            OffsetDateTime::now_utc()
                .format(&Rfc3339)
                .map_err(io::Error::other)?
        );

        let mut speakers_bytes = serde_json::to_vec_pretty(&speakers).map_err(io::Error::other)?;
        speakers_bytes.push(b'\n');
        let projected = Notebook::project_version_with_speakers(
            &self.session,
            &self.version,
            &speakers_bytes,
            self.meta_before.as_deref(),
        )?;
        let staged_speakers = stage_json(&self.speakers_path, &speakers)?;
        let projections = stage_transcript_projections(&self.session, &self.version, &projected)?;
        if fs::read(self.session.join("session.json"))? != self.session_before
            || fs::read(&self.transcript_path)? != self.transcript_before
            || read_if_present(&self.speakers_path)? != self.speakers_before
            || read_if_present(&self.meta_path)? != self.meta_before
            || read_if_present(&self.edits_path)? != self.edits_before
            || reprocessed
                .iter()
                .any(|source| !self.audio[source].is_unchanged())
        {
            return Err(io::Error::new(
                io::ErrorKind::WouldBlock,
                "Notebook speaker data changed while analysis was running. Reopen and try again.",
            ));
        }
        staged_speakers
            .persist(&self.speakers_path)
            .map_err(|error| error.error)?;
        let mut warning = None;
        if let Err(error) = refresh_seals(
            &self.session,
            std::slice::from_ref(&self.version),
            &self.relative.join("speakers.json"),
            self.speakers_before.as_deref(),
        ) {
            warning = Some(format!("Could not refresh all notebook files. {error}"));
        }
        for projection in projections {
            if let Err(error) = projection.publish(&self.session) {
                warning.get_or_insert_with(|| {
                    format!("Could not refresh all notebook files. {error}")
                });
            }
        }
        let review = if create_voice_review {
            let named_sides = named_participant_sides(self.meta_before.as_deref())?;
            let mut candidates = Vec::new();
            for (source, merged) in &merge_results {
                if named_sides.contains(source) {
                    continue;
                }
                for (raw_id, final_id) in &merged.fresh_clusters {
                    if merged.protected_overlaps.contains(raw_id) {
                        continue;
                    }
                    let final_key = format!("{}:{final_id}", source.key());
                    candidates.push(ReviewCluster {
                        source: *source,
                        raw_id: *raw_id,
                        final_key,
                        default_name: format!(
                            "{} Speaker {}",
                            source.key(),
                            u64::from(*final_id) + 1
                        ),
                    });
                }
            }
            (!candidates.is_empty()).then(|| SpeakerNameReview {
                session: self.session.clone(),
                version: self.version.clone(),
                relative: self.relative.clone(),
                speakers_path: self.speakers_path.clone(),
                session_before: self.session_before.clone(),
                transcript_path: self.transcript_path.clone(),
                transcript_before: self.transcript_before.clone(),
                speakers_before: Some(speakers_bytes.clone()),
                meta_path: self.meta_path.clone(),
                meta_before: self.meta_before.clone(),
                edits_path: self.edits_path.clone(),
                edits_before: self.edits_before.clone(),
                audio: self.audio.clone(),
                candidates,
            })
        } else {
            None
        };
        Ok((
            TextChange {
                notebook: projected,
                changed: true,
                warning,
                selection: None,
            },
            review,
        ))
    }
}

fn purge_session_voice_data(session: &Path) -> io::Result<(bool, Vec<String>)> {
    let canonical_session = session.canonicalize()?;
    let lock_path = session.join(".sonafolio-session.lock");
    if fs::symlink_metadata(&lock_path).is_ok_and(|metadata| metadata.file_type().is_symlink()) {
        return Err(invalid(
            "The session lock path is a link; the directory was left unchanged.",
        ));
    }
    let _lock = lock_session(session)?;
    if session.canonicalize()? != canonical_session {
        return Err(io::Error::new(
            io::ErrorKind::WouldBlock,
            "The session directory changed while voice-data cleanup was waiting for its lock.",
        ));
    }
    let mut errors = Vec::new();
    let mut versions = vec![("v1".to_owned(), canonical_session.clone())];
    let versions_root = session.join("versions");
    match fs::symlink_metadata(&versions_root) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => errors.push(format!("Could not inspect transcript versions: {error}")),
        Ok(metadata) if metadata.file_type().is_symlink() || !metadata.is_dir() => {
            errors.push("Transcript versions path is not a regular directory.".to_owned());
        }
        Ok(_) => match fs::read_dir(&versions_root) {
            Err(error) => errors.push(format!("Could not enumerate transcript versions: {error}")),
            Ok(entries) => {
                let canonical_versions = match versions_root.canonicalize() {
                    Ok(path) if path.parent() == Some(canonical_session.as_path()) => Some(path),
                    Ok(_) => {
                        errors.push(
                            "Transcript versions resolve outside the session directory.".to_owned(),
                        );
                        None
                    }
                    Err(error) => {
                        errors.push(format!("Could not resolve transcript versions: {error}"));
                        None
                    }
                };
                if let Some(canonical_versions) = canonical_versions {
                    for entry in entries {
                        let entry = match entry {
                            Ok(entry) => entry,
                            Err(error) => {
                                errors.push(format!(
                                    "Could not inspect a transcript version: {error}"
                                ));
                                continue;
                            }
                        };
                        let version = entry.file_name().to_string_lossy().into_owned();
                        if version.starts_with('.') {
                            continue;
                        }
                        let kind = match entry.file_type() {
                            Ok(kind) => kind,
                            Err(error) => {
                                errors
                                    .push(format!("Could not inspect version {version}: {error}"));
                                continue;
                            }
                        };
                        if kind.is_symlink() {
                            errors.push(format!(
                                "Version {version} is a link and was left unchanged."
                            ));
                            continue;
                        }
                        if !kind.is_dir() {
                            continue;
                        }
                        if !portable_component(&version) || version == "v1" {
                            errors.push(format!(
                                "Version directory {version} has an invalid or duplicate id."
                            ));
                            continue;
                        }
                        let path = entry.path();
                        match path.canonicalize() {
                            Ok(canonical)
                                if canonical.parent() == Some(canonical_versions.as_path()) =>
                            {
                                versions.push((version, canonical));
                            }
                            Ok(_) => errors.push(format!(
                                "Version {version} resolves outside the session directory."
                            )),
                            Err(error) => {
                                errors.push(format!("Could not resolve version {version}: {error}"))
                            }
                        }
                    }
                }
            }
        },
    }

    let mut changed = false;
    for (version, directory) in versions {
        match remove_derived_embeddings(&directory.join("embeddings.json")) {
            Ok(removed) => {
                changed |= removed;
                if removed
                    && let Err(error) =
                        remove_embedding_manifest_entry(&canonical_session, &version)
                {
                    errors.push(format!("{version} integrity seal: {error}"));
                }
            }
            Err(error) => errors.push(format!("{version} embeddings: {error}")),
        }
        let (speaker_changed, speaker_errors) =
            clear_suggestion_provenance(&canonical_session, &version, &directory);
        changed |= speaker_changed;
        errors.extend(
            speaker_errors
                .into_iter()
                .map(|error| format!("{version} speaker data: {error}")),
        );
    }
    Ok((changed, errors))
}

pub(crate) fn remove_embedding_manifest_entry(session: &Path, version: &str) -> io::Result<()> {
    let relative = version_content_dir(version);
    let manifest_path = session.join(&relative).join("manifest.json");
    match fs::symlink_metadata(&manifest_path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error),
        Ok(metadata) if metadata.file_type().is_symlink() || !metadata.is_file() => {
            return Err(invalid("The integrity seal is not a regular file."));
        }
        Ok(_) => {}
    }
    let before = match read_if_present(&manifest_path)? {
        Some(bytes) => bytes,
        None => return Ok(()),
    };
    let mut manifest: Value = serde_json::from_slice(&before).map_err(io::Error::other)?;
    if manifest.get("schemaVersion").and_then(Value::as_u64) != Some(1)
        || manifest.get("versionId").and_then(Value::as_str) != Some(version)
    {
        return Err(invalid("Invalid session integrity seal."));
    }
    let files = manifest
        .get_mut("files")
        .and_then(Value::as_array_mut)
        .ok_or_else(|| invalid("Invalid integrity seal entries."))?;
    let expected = relative
        .join("embeddings.json")
        .components()
        .filter_map(|part| part.as_os_str().to_str())
        .collect::<Vec<_>>()
        .join("/");
    let previous_len = files.len();
    files.retain(|entry| entry.get("name").and_then(Value::as_str) != Some(expected.as_str()));
    if files.len() == previous_len {
        return Ok(());
    }
    let staged = stage_json(&manifest_path, &manifest)?;
    if fs::read(&manifest_path)? != before {
        return Err(io::Error::new(
            io::ErrorKind::WouldBlock,
            "The integrity seal changed during voice-data cleanup.",
        ));
    }
    staged
        .persist(&manifest_path)
        .map_err(|error| error.error)?;
    Ok(())
}

fn remove_derived_embeddings(path: &Path) -> io::Result<bool> {
    match fs::symlink_metadata(path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error),
        Ok(metadata) if metadata.file_type().is_symlink() || !metadata.is_file() => Err(invalid(
            "embeddings.json is not a regular file; it was left unchanged.",
        )),
        Ok(_) => {
            fs::remove_file(path)?;
            Ok(true)
        }
    }
}

fn clear_suggestion_provenance(
    session: &Path,
    version: &str,
    directory: &Path,
) -> (bool, Vec<String>) {
    let speakers_path = directory.join("speakers.json");
    match fs::symlink_metadata(&speakers_path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return (false, Vec::new()),
        Err(error) => return (false, vec![error.to_string()]),
        Ok(metadata) if metadata.file_type().is_symlink() || !metadata.is_file() => {
            return (
                false,
                vec!["speakers.json is not a regular file; it was left unchanged.".to_owned()],
            );
        }
        Ok(_) => {}
    }
    let before = match fs::read(&speakers_path) {
        Ok(bytes) => bytes,
        Err(error) => return (false, vec![error.to_string()]),
    };
    let mut speakers: Value = match serde_json::from_slice(&before) {
        Ok(value) => value,
        Err(error) => return (false, vec![format!("Invalid speakers.json: {error}")]),
    };
    if let Err(error) = validate_speakers(&speakers) {
        return (false, vec![error.to_string()]);
    }
    let Some(provenance) = speakers.get_mut("suggestionProvenance") else {
        return (false, Vec::new());
    };
    let Some(provenance) = provenance.as_object_mut() else {
        return (
            false,
            vec!["suggestionProvenance is not an object; it was left unchanged.".to_owned()],
        );
    };
    if provenance.is_empty() {
        return (false, Vec::new());
    }
    provenance.clear();

    let staged = match stage_json(&speakers_path, &speakers) {
        Ok(staged) => staged,
        Err(error) => return (false, vec![error.to_string()]),
    };
    match read_if_present(&speakers_path) {
        Ok(Some(current)) if current == before => {}
        Ok(_) => {
            return (
                false,
                vec!["speakers.json changed during cleanup; it was left unchanged.".to_owned()],
            );
        }
        Err(error) => return (false, vec![error.to_string()]),
    }
    if let Err(error) = staged.persist(&speakers_path).map_err(|error| error.error) {
        return (false, vec![error.to_string()]);
    }

    let relative = version_content_dir(version).join("speakers.json");
    let versions = [version.to_owned()];
    match refresh_seals(session, &versions, &relative, Some(&before)) {
        Ok(()) => (true, Vec::new()),
        Err(error) => (
            true,
            vec![format!(
                "suggestion provenance was cleared, but its integrity seal could not be refreshed: {error}"
            )],
        ),
    }
}

#[derive(Clone, Debug)]
struct ReviewCluster {
    source: SpeakerSource,
    raw_id: u32,
    final_key: String,
    default_name: String,
}

/// A fresh diarisation snapshot whose only write operation is explicit, qualified-name
/// confirmation. Embeddings and qualification vectors are never persisted here.
pub struct SpeakerNameReview {
    session: PathBuf,
    version: String,
    relative: PathBuf,
    speakers_path: PathBuf,
    session_before: Vec<u8>,
    transcript_path: PathBuf,
    transcript_before: Vec<u8>,
    speakers_before: Option<Vec<u8>>,
    meta_path: PathBuf,
    meta_before: Option<Vec<u8>>,
    edits_path: PathBuf,
    edits_before: Option<Vec<u8>>,
    audio: BTreeMap<SpeakerSource, RetainedAudio>,
    candidates: Vec<ReviewCluster>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct QualifiedSpeakerName {
    pub cluster_key: String,
    pub name: String,
    pub person_id: String,
    pub score: f64,
}

impl SpeakerNameReview {
    /// Fresh raw analysis IDs paired with their persisted, collision-remapped cluster keys.
    pub fn fresh_clusters(&self) -> impl Iterator<Item = (SpeakerSource, u32, &str)> {
        self.candidates.iter().map(|candidate| {
            (
                candidate.source,
                candidate.raw_id,
                candidate.final_key.as_str(),
            )
        })
    }

    /// Save a batch of user-confirmed qualified names if every notebook input still matches the
    /// post-detection snapshot. No subset is written when any name or source is invalid.
    pub fn save_names(
        &self,
        names: &[QualifiedSpeakerName],
        dataset_sha256: &str,
    ) -> io::Result<TextChange> {
        if dataset_sha256.len() != 64
            || !dataset_sha256.bytes().all(|byte| byte.is_ascii_hexdigit())
        {
            return Err(invalid("Invalid qualification dataset fingerprint."));
        }
        let _lock = lock_session(&self.session)?;
        let book = Notebook::open_version(&self.session, &self.version)?;
        if names.is_empty() {
            return Ok(TextChange {
                notebook: book,
                changed: false,
                warning: None,
                selection: None,
            });
        }
        let mut speakers = parse_object(self.speakers_before.as_deref())?;
        validate_speakers(&speakers)?;
        let fresh = self
            .candidates
            .iter()
            .map(|candidate| candidate.final_key.as_str())
            .collect::<HashSet<_>>();
        let mut seen = HashSet::new();
        for name in names {
            if !fresh.contains(name.cluster_key.as_str()) || !seen.insert(name.cluster_key.as_str())
            {
                return Err(invalid(
                    "Qualified speaker name is not a unique fresh cluster.",
                ));
            }
            if name.name.trim().is_empty()
                || name.name.encode_utf16().count() > 200
                || name.name.chars().any(char::is_control)
                || name.person_id.trim().is_empty()
                || name.person_id.len() > 256
                || name.person_id.chars().any(char::is_control)
                || !name.score.is_finite()
                || !(0.0..=1.0).contains(&name.score)
            {
                return Err(invalid("Qualified speaker name contains invalid data."));
            }
            if speakers
                .get("names")
                .and_then(Value::as_object)
                .and_then(|values| values.get(&name.cluster_key))
                .and_then(Value::as_str)
                != self
                    .candidates
                    .iter()
                    .find(|candidate| candidate.final_key == name.cluster_key)
                    .map(|candidate| candidate.default_name.as_str())
            {
                return Err(io::Error::new(
                    io::ErrorKind::WouldBlock,
                    "Speaker name changed after qualification.",
                ));
            }
        }
        let accepted_at = OffsetDateTime::now_utc()
            .format(&Rfc3339)
            .map_err(io::Error::other)?;
        {
            let names_map = object_section(&mut speakers, "names")?;
            for name in names {
                names_map.insert(name.cluster_key.clone(), json!(name.name.trim()));
            }
        }
        {
            let provenance = object_section(&mut speakers, "suggestionProvenance")?;
            for name in names {
                provenance.insert(
                    name.cluster_key.clone(),
                    json!({
                        "personId":name.person_id,
                        "score":name.score,
                        "acceptedAtUtc":accepted_at,
                        "qualificationDatasetSha256":dataset_sha256.to_ascii_lowercase(),
                    }),
                );
            }
        }
        let speakers_bytes = serde_json::to_vec_pretty(&speakers).map_err(io::Error::other)?;
        let projected = Notebook::project_version_with_speakers(
            &self.session,
            &self.version,
            &speakers_bytes,
            self.meta_before.as_deref(),
        )?;
        let staged_speakers = stage_json(&self.speakers_path, &speakers)?;
        let projections = stage_transcript_projections(&self.session, &self.version, &projected)?;
        if fs::read(self.session.join("session.json"))? != self.session_before
            || fs::read(&self.transcript_path)? != self.transcript_before
            || read_if_present(&self.speakers_path)? != self.speakers_before
            || read_if_present(&self.meta_path)? != self.meta_before
            || read_if_present(&self.edits_path)? != self.edits_before
            || self.audio.values().any(|audio| !audio.is_unchanged())
        {
            return Err(io::Error::new(
                io::ErrorKind::WouldBlock,
                "Notebook speaker data changed after qualification. Reopen speaker review and try again.",
            ));
        }
        staged_speakers
            .persist(&self.speakers_path)
            .map_err(|error| error.error)?;
        let mut warning = None;
        if let Err(error) = refresh_seals(
            &self.session,
            std::slice::from_ref(&self.version),
            &self.relative.join("speakers.json"),
            self.speakers_before.as_deref(),
        ) {
            warning = Some(format!("Could not refresh all notebook files. {error}"));
        }
        for projection in projections {
            if let Err(error) = projection.publish(&self.session) {
                warning.get_or_insert_with(|| {
                    format!("Could not refresh all notebook files. {error}")
                });
            }
        }
        Ok(TextChange {
            notebook: projected,
            changed: true,
            warning,
            selection: None,
        })
    }
}

#[derive(Default)]
struct SourceMerge {
    fresh_clusters: Vec<(u32, u32)>,
    protected_overlaps: BTreeSet<u32>,
}

fn merge_source(
    speakers: &mut Value,
    source: SpeakerSource,
    spans: &[SpeakerSpan],
    lines: &[SpeechLine],
    previously_protected: &HashSet<String>,
    protected_edit_sequences: &HashSet<String>,
) -> io::Result<SourceMerge> {
    let side = source.key();
    let assignments = object_section(speakers, "assignments")?;
    let old_by_seq = assignments
        .get(side)
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    let names = object_section(speakers, "names")?;
    let old_names = names.clone();
    let pinned = speakers.get("pinned").and_then(|v| v.get(side));
    let pinned_seqs = pinned
        .and_then(Value::as_array)
        .map(|values| {
            values
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect::<HashSet<_>>()
        })
        .unwrap_or_default();

    let mut protected_keys = previously_protected
        .iter()
        .filter(|key| key.starts_with(&format!("{side}:")))
        .cloned()
        .collect::<HashSet<_>>();
    for seq in &pinned_seqs {
        if let Some(key) = old_by_seq.get(seq).and_then(Value::as_str) {
            protected_keys.insert(key.to_owned());
        }
    }
    for (key, name) in &old_names {
        if key.starts_with(&format!("{side}:"))
            && name
                .as_str()
                .is_some_and(|name| !is_machine_default(side, key, name))
        {
            protected_keys.insert(key.clone());
        }
    }

    let matched = lines
        .iter()
        .filter_map(|line| best_cluster(line, spans).map(|cluster| (line, cluster)))
        .collect::<Vec<_>>();
    let fresh_cluster_ids = matched
        .iter()
        .map(|(_, cluster)| *cluster)
        .collect::<BTreeSet<_>>();
    let mut collision_ids = BTreeSet::new();
    for id in &fresh_cluster_ids {
        let fresh_key = format!("{side}:{id}");
        if protected_keys.contains(&fresh_key) {
            collision_ids.insert(*id);
        }
    }
    let mut max_id = old_names
        .keys()
        .map(String::as_str)
        .chain(old_by_seq.values().filter_map(Value::as_str))
        .filter_map(|key| key.strip_prefix(&format!("{side}:"))?.parse::<u32>().ok())
        .chain(
            previously_protected
                .iter()
                .filter_map(|key| key.strip_prefix(&format!("{side}:"))?.parse::<u32>().ok()),
        )
        .chain(fresh_cluster_ids.iter().copied())
        .max()
        .unwrap_or(0);
    let mut remap = HashMap::new();
    for id in collision_ids {
        max_id = max_id
            .checked_add(1)
            .ok_or_else(|| invalid("Speaker cluster id space is exhausted."))?;
        remap.insert(id, max_id);
    }

    let mut fresh_by_seq = BTreeMap::<String, String>::new();
    let mut assigned_cluster_ids = BTreeSet::new();
    let mut protected_overlaps = BTreeSet::new();
    for (line, cluster) in matched {
        let key = format!("{side}:{}", remap.get(&cluster).copied().unwrap_or(cluster));
        let seq = line.seq.to_string();
        if protected_edit_sequences.contains(&seq) {
            protected_overlaps.insert(cluster);
        }
        if pinned_seqs.contains(&seq)
            || old_by_seq
                .get(&seq)
                .and_then(Value::as_str)
                .is_some_and(|key| protected_keys.contains(key))
        {
            protected_overlaps.insert(cluster);
            continue;
        }
        assigned_cluster_ids.insert(cluster);
        fresh_by_seq.insert(seq, key);
    }

    let mut new_assignments = Map::new();
    for (seq, value) in old_by_seq {
        let keep = pinned_seqs.contains(&seq)
            || value
                .as_str()
                .is_some_and(|key| protected_keys.contains(key));
        if keep {
            new_assignments.insert(seq, value);
        }
    }
    for (seq, key) in fresh_by_seq {
        new_assignments.insert(seq, json!(key));
    }
    object_section(speakers, "assignments")?
        .insert(side.to_owned(), Value::Object(new_assignments));

    let keep_existing =
        |key: &str| !key.starts_with(&format!("{side}:")) || protected_keys.contains(key);
    let names = object_section(speakers, "names")?;
    names.retain(|key, _| keep_existing(key));
    for cluster in &assigned_cluster_ids {
        let id = remap.get(cluster).copied().unwrap_or(*cluster);
        names.insert(
            format!("{side}:{id}"),
            json!(format!("{side} Speaker {}", u64::from(id) + 1)),
        );
    }

    // Keep timed, machine-segmented speech for explicit voice review. These ranges contain
    // no embeddings; old notebooks without them can still use their assigned transcript turns.
    let ranges = object_section(speakers, "sonafolioVoiceRanges")?;
    ranges.retain(|key, _| keep_existing(key));
    let mut times = BTreeMap::<u32, Vec<[u64; 2]>>::new();
    for span in spans {
        if assigned_cluster_ids.contains(&span.cluster) {
            times
                .entry(span.cluster)
                .or_default()
                .push([span.start_ms, span.end_ms]);
        }
    }
    for (cluster, mut times) in times {
        let id = remap.get(&cluster).copied().unwrap_or(cluster);
        times.sort_unstable();
        times.dedup();
        ranges.insert(format!("{side}:{id}"), json!(times));
    }

    if let Some(provenance) = speakers
        .get_mut("suggestionProvenance")
        .and_then(Value::as_object_mut)
    {
        provenance
            .retain(|key, _| !key.starts_with(&format!("{side}:")) || protected_keys.contains(key));
    }
    Ok(SourceMerge {
        fresh_clusters: assigned_cluster_ids
            .into_iter()
            .map(|raw| (raw, remap.get(&raw).copied().unwrap_or(raw)))
            .collect(),
        protected_overlaps,
    })
}

fn best_cluster(line: &SpeechLine, spans: &[SpeakerSpan]) -> Option<u32> {
    let mut overlaps: Vec<_> = spans
        .iter()
        .filter_map(|span| {
            let start = span.start_ms.max(line.start_ms);
            let end = span.end_ms.min(line.end_ms);
            (start < end).then_some((span.cluster, start, end))
        })
        .collect();
    overlaps.sort_unstable();
    overlaps
        .chunk_by(|a, b| a.0 == b.0)
        .map(|group| {
            let mut duration = 0;
            let mut previous_end = 0;
            for &(_, start, end) in group {
                duration += end.saturating_sub(start.max(previous_end));
                previous_end = previous_end.max(end);
            }
            (duration, std::cmp::Reverse(group[0].0))
        })
        .max()
        .map(|(_, cluster)| cluster.0)
}

fn is_machine_default(side: &str, key: &str, name: &str) -> bool {
    let Some(id) = key
        .strip_prefix(&format!("{side}:"))
        .and_then(|value| value.parse::<u32>().ok())
    else {
        return true;
    };
    name == format!("{side} Speaker {}", u64::from(id) + 1)
}

fn parse_source(value: Option<&str>) -> Option<SpeakerSource> {
    match value? {
        "Local" => Some(SpeakerSource::Local),
        "Remote" => Some(SpeakerSource::Remote),
        _ => None,
    }
}

fn parse_object(bytes: Option<&[u8]>) -> io::Result<Value> {
    match bytes {
        Some(bytes) => {
            let value: Value = serde_json::from_slice(bytes).map_err(io::Error::other)?;
            if !value.is_object() {
                return Err(invalid("Invalid speakers file format."));
            }
            Ok(value)
        }
        None => Ok(json!({})),
    }
}

fn validate_speakers(value: &Value) -> io::Result<()> {
    if value
        .get("schemaVersion")
        .is_some_and(|version| version.as_u64() != Some(1))
    {
        return Err(invalid("Unsupported speakers file format."));
    }
    for section in ["assignments", "names", "pinned", "sonafolioVoiceRanges"] {
        if value.get(section).is_some_and(|value| !value.is_object()) {
            return Err(invalid("Invalid speakers file format."));
        }
    }
    Ok(())
}

fn object_section<'a>(
    value: &'a mut Value,
    section: &str,
) -> io::Result<&'a mut Map<String, Value>> {
    if value.get(section).is_none() {
        value[section] = json!({});
    }
    value
        .get_mut(section)
        .and_then(Value::as_object_mut)
        .ok_or_else(|| invalid("Invalid speakers file format."))
}

fn string_set(value: Option<&Value>) -> BTreeSet<String> {
    value
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(str::to_owned)
        .collect()
}

fn personal_microphone(bytes: &[u8]) -> bool {
    let Ok(meta) = serde_json::from_slice::<crate::Metadata>(bytes) else {
        return false;
    };
    let mut local = meta.participants.iter().filter(|p| p.side == "Local");
    meta.local_count.unwrap_or(1) == 1
        && local
            .next()
            .is_some_and(|p| p.is_self && !p.name.trim().is_empty())
        && local.next().is_none()
}

fn has_identity(speakers: &Value, source: SpeakerSource, owned_keys: &HashSet<String>) -> bool {
    let side = source.key();
    let prefix = format!("{side}:");
    string_set(speakers.get("diarisedSources")).contains(side)
        || speakers
            .get("assignments")
            .and_then(|value| value.get(side))
            .and_then(Value::as_object)
            .is_some_and(|assignments| !assignments.is_empty())
        || speakers
            .get("names")
            .and_then(Value::as_object)
            .is_some_and(|names| names.keys().any(|key| key.starts_with(&prefix)))
        || owned_keys.iter().any(|key| key.starts_with(&prefix))
}

fn participant_cluster_keys(bytes: Option<&[u8]>) -> io::Result<HashSet<String>> {
    let Some(bytes) = bytes else {
        return Ok(HashSet::new());
    };
    let meta: Value = serde_json::from_slice(bytes).map_err(io::Error::other)?;
    Ok(meta
        .get("participants")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|person| person.get("clusterKey").and_then(Value::as_str))
        .map(str::to_owned)
        .collect())
}

fn named_participant_sides(bytes: Option<&[u8]>) -> io::Result<HashSet<SpeakerSource>> {
    let Some(bytes) = bytes else {
        return Ok(HashSet::new());
    };
    let meta: Value = serde_json::from_slice(bytes).map_err(io::Error::other)?;
    Ok(meta
        .get("participants")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(|person| {
            person
                .get("name")
                .and_then(Value::as_str)
                .is_some_and(|name| !name.trim().is_empty())
        })
        .filter_map(|person| parse_source(person.get("side").and_then(Value::as_str)))
        .collect())
}

fn edit_cluster_keys(bytes: Option<&[u8]>) -> io::Result<HashSet<String>> {
    let edits = parse_object(bytes)?;
    Ok(edits
        .get("splits")
        .and_then(Value::as_object)
        .into_iter()
        .flat_map(|splits| splits.values())
        .filter_map(|split| split.get("parts").and_then(Value::as_array))
        .flatten()
        .filter_map(|part| part.get("speakerClusterKey").and_then(Value::as_str))
        .map(str::to_owned)
        .collect())
}

fn edit_cluster_sequences(
    bytes: Option<&[u8]>,
) -> io::Result<BTreeMap<SpeakerSource, HashSet<String>>> {
    let edits = parse_object(bytes)?;
    let mut output = BTreeMap::<SpeakerSource, HashSet<String>>::new();
    if let Some(splits) = edits.get("splits").and_then(Value::as_object) {
        for (seq, split) in splits {
            let Some(seq) = seq.parse::<u64>().ok().map(|seq| seq.to_string()) else {
                continue;
            };
            for key in split
                .get("parts")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(|part| part.get("speakerClusterKey").and_then(Value::as_str))
            {
                for source in [SpeakerSource::Local, SpeakerSource::Remote] {
                    if key.starts_with(&format!("{}:", source.key())) {
                        output.entry(source).or_default().insert(seq.clone());
                    }
                }
            }
        }
    }
    Ok(output)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::verify_integrity;

    fn write_voice_session(library: &Path, id: &str, with_version: bool) -> PathBuf {
        let session = library.join("sessions").join(id);
        fs::create_dir_all(&session).unwrap();
        fs::write(
            session.join("session.json"),
            json!({
                "schemaVersion": 4,
                "id": id,
                "endedAtUtc": "2026-12-01T10:00:00Z",
                "activeVersion": if with_version { "v2" } else { "v1" },
                "versions": if with_version { json!([{"id":"v2"}]) } else { json!([]) }
            })
            .to_string(),
        )
        .unwrap();
        session
    }

    fn write_speakers_with_seal(session: &Path, version: &str, bytes: &[u8]) {
        use sha2::{Digest, Sha256};

        let relative = version_content_dir(version);
        let directory = session.join(&relative);
        fs::create_dir_all(&directory).unwrap();
        fs::write(directory.join("speakers.json"), bytes).unwrap();
        let relative_name = relative
            .join("speakers.json")
            .components()
            .filter_map(|part| part.as_os_str().to_str())
            .collect::<Vec<_>>()
            .join("/");
        let manifest = json!({
            "schemaVersion": 1,
            "sessionId": session.file_name().unwrap().to_string_lossy(),
            "versionId": version,
            "files": [{
                "name": relative_name,
                "sizeBytes": bytes.len(),
                "sha256": hex::encode(Sha256::digest(bytes))
            }]
        });
        fs::write(directory.join("manifest.json"), manifest.to_string()).unwrap();
    }

    fn add_embedding_to_seal(session: &Path, version: &str, bytes: &[u8]) {
        use sha2::{Digest, Sha256};

        let relative = version_content_dir(version);
        let manifest_path = session.join(&relative).join("manifest.json");
        let mut manifest: Value =
            serde_json::from_slice(&fs::read(&manifest_path).unwrap()).unwrap();
        let name = relative
            .join("embeddings.json")
            .components()
            .filter_map(|part| part.as_os_str().to_str())
            .collect::<Vec<_>>()
            .join("/");
        manifest["files"].as_array_mut().unwrap().push(json!({
            "name": name,
            "sizeBytes": bytes.len(),
            "sha256": hex::encode(Sha256::digest(bytes))
        }));
        fs::write(manifest_path, manifest.to_string()).unwrap();
    }

    #[test]
    fn personal_mic_requires_one_named_self_and_no_other_local_participants() {
        let me = json!({"id":"p-self","name":"Alex","side":"Local","isSelf":true});
        let guest = json!({"id":"guest","name":"Jay","side":"Local"});
        let check = |value: Value| personal_microphone(&serde_json::to_vec(&value).unwrap());
        assert!(check(json!({"participants":[me]})));
        assert!(!check(json!({"participants":[guest]})));
        assert!(!check(json!({"participants":[me,guest]})));
        assert!(!check(json!({"participants":[me],"localCount":2})));
    }

    fn fixture(path: &Path) {
        fs::write(
            path.join("session.json"),
            r#"{"schemaVersion":4,"id":"meeting","endedAtUtc":"2026-01-01T10:00:00Z"}"#,
        )
        .unwrap();
        fs::write(
            path.join("meta.json"),
            r#"{"schemaVersion":2,"title":"Review","participants":[{"id":"p1","name":"Alex","side":"Local","clusterKey":"Local:5","custom":true}],"unknownMeta":17}"#,
        )
        .unwrap();
        fs::write(
            path.join("transcript.jsonl"),
            concat!(
                r#"{"seq":1,"kind":"segment","source":"Local","startMs":0,"endMs":1000,"text":"pinned line"}"#,
                "\n",
                r#"{"seq":2,"kind":"segment","source":"Local","startMs":1000,"endMs":1500,"text":"new voice"}"#,
                "\n",
                r#"{"seq":3,"kind":"segment","source":"Local","startMs":1500,"endMs":2000,"text":"new voice two"}"#,
                "\n",
                r#"{"seq":4,"kind":"segment","source":"Local","startMs":2000,"endMs":2500,"text":"manual voice"}"#,
                "\n",
                r#"{"seq":5,"kind":"segment","source":"Remote","startMs":0,"endMs":1000,"text":"other side"}"#
            ),
        )
        .unwrap();
        fs::write(
            path.join("speakers.json"),
            r#"{"schemaVersion":1,"assignments":{"Local":{"1":"Local:0","4":"Local:4"},"Remote":{"5":"Remote:0"}},"pinned":{"Local":["1"]},"names":{"Local:0":"Local Speaker 1","Local:4":"Jordan","Remote:0":"Remote Speaker 1"},"diarisedSources":["Remote"],"method":"old-method","unknownField":{"keep":[1,2]}}"#,
        )
        .unwrap();
        fs::write(path.join("edits.json"), r#"{"schemaVersion":2,"corrections":{"3":{"text":"person corrected this"}},"splits":{"4":{"parts":[{"text":"manual","startMs":2000},{"text":"split","startMs":2200}]}},"unknownEdit":true}"#).unwrap();
        fs::write(path.join("local.wav"), b"audio").unwrap();
        fs::write(path.join("remote.wav"), b"audio").unwrap();
    }

    fn local_run() -> SpeakerAnalysisTrack {
        SpeakerAnalysisTrack {
            source: SpeakerSource::Local,
            spans: vec![
                SpeakerSpan {
                    start_ms: 0,
                    end_ms: 500,
                    cluster: 0,
                },
                SpeakerSpan {
                    start_ms: 500,
                    end_ms: 1000,
                    cluster: 1,
                },
                SpeakerSpan {
                    start_ms: 1000,
                    end_ms: 1500,
                    cluster: 0,
                },
                SpeakerSpan {
                    start_ms: 1500,
                    end_ms: 2000,
                    cluster: 5,
                },
                SpeakerSpan {
                    start_ms: 2000,
                    end_ms: 2500,
                    cluster: 3,
                },
            ],
        }
    }

    fn remote_run() -> SpeakerAnalysisTrack {
        SpeakerAnalysisTrack {
            source: SpeakerSource::Remote,
            spans: vec![SpeakerSpan {
                start_ms: 0,
                end_ms: 1000,
                cluster: 0,
            }],
        }
    }

    fn review_fixture(path: &Path) -> SpeakerNameReview {
        fixture(path);
        let speaker_path = path.join("speakers.json");
        let mut speakers: Value =
            serde_json::from_slice(&fs::read(&speaker_path).unwrap()).unwrap();
        speakers["assignments"]["Remote"] = json!({});
        speakers["names"]["Remote:0"] = json!("Taylor");
        speakers["suggestionProvenance"] = json!({"Local:4":{
            "personId":"old-person", "score":0.91, "acceptedAtUtc":"2026-01-01T00:00:00Z"
        }});
        fs::write(&speaker_path, serde_json::to_vec(&speakers).unwrap()).unwrap();
        let (_, review) = SpeakerAnalysis::open(path, "v1")
            .unwrap()
            .commit_for_voice_review(&[local_run(), remote_run()])
            .unwrap();
        review.expect("remote source has a fresh, unprotected cluster")
    }

    #[test]
    fn equal_overlap_chooses_lower_cluster() {
        let line = SpeechLine {
            seq: 1,
            start_ms: 0,
            end_ms: 1000,
        };
        assert_eq!(
            best_cluster(
                &line,
                &[
                    SpeakerSpan {
                        start_ms: 0,
                        end_ms: 500,
                        cluster: 9
                    },
                    SpeakerSpan {
                        start_ms: 500,
                        end_ms: 1000,
                        cluster: 2
                    },
                ]
            ),
            Some(2)
        );
        assert_eq!(
            best_cluster(
                &line,
                &[
                    SpeakerSpan {
                        start_ms: 0,
                        end_ms: 700,
                        cluster: 9
                    },
                    SpeakerSpan {
                        start_ms: 300,
                        end_ms: 1000,
                        cluster: 2
                    },
                ]
            ),
            Some(2)
        );
    }

    #[test]
    fn assignment_counts_the_total_time_per_speaker_without_counting_duplicates_twice() {
        let line = SpeechLine {
            seq: 1,
            start_ms: 100,
            end_ms: 1100,
        };
        let mut spans = vec![
            SpeakerSpan {
                start_ms: 700,
                end_ms: 1200,
                cluster: 9,
            },
            SpeakerSpan {
                start_ms: 0,
                end_ms: 280,
                cluster: 9,
            },
            SpeakerSpan {
                start_ms: 200,
                end_ms: 700,
                cluster: 2,
            },
        ];
        // Speaker 9 has two disjoint turns totaling 580 ms.
        assert_eq!(best_cluster(&line, &spans), Some(9));
        spans.push(SpeakerSpan {
            start_ms: 250,
            end_ms: 690,
            cluster: 2,
        });
        assert_eq!(best_cluster(&line, &spans), Some(9));
    }

    #[test]
    fn commit_preserves_pins_manual_names_owned_clusters_edits_and_raw_jsonl() {
        let temp = tempfile::tempdir().unwrap();
        fixture(temp.path());
        let raw_before = fs::read(temp.path().join("transcript.jsonl")).unwrap();
        let edits_before = fs::read(temp.path().join("edits.json")).unwrap();
        let result = SpeakerAnalysis::open(temp.path(), "v1")
            .unwrap()
            .commit(&[local_run()], false)
            .unwrap();
        assert!(result.changed);
        assert_eq!(
            fs::read(temp.path().join("transcript.jsonl")).unwrap(),
            raw_before
        );
        assert_eq!(
            fs::read(temp.path().join("edits.json")).unwrap(),
            edits_before
        );
        let value: Value =
            serde_json::from_slice(&fs::read(temp.path().join("speakers.json")).unwrap()).unwrap();
        assert_eq!(value["assignments"]["Local"]["1"], "Local:0");
        assert_eq!(value["assignments"]["Local"]["2"], "Local:6");
        assert_eq!(value["assignments"]["Local"]["3"], "Local:7");
        assert_eq!(value["assignments"]["Local"]["4"], "Local:4");
        assert_eq!(value["assignments"]["Remote"]["5"], "Remote:0");
        assert_eq!(value["names"]["Local:4"], "Jordan");
        assert!(value["names"].get("Local:5").is_none());
        assert_eq!(value["names"]["Local:6"], "Local Speaker 7");
        assert_eq!(value["names"]["Local:7"], "Local Speaker 8");
        assert!(value["sonafolioVoiceRanges"]["Local:6"].is_array());
        assert_eq!(value["unknownField"]["keep"], json!([1, 2]));
        assert_eq!(value["method"], METHOD);
        assert_eq!(value["diarisedSources"], json!(["Remote", "Local"]));
        let meta: Value =
            serde_json::from_slice(&fs::read(temp.path().join("meta.json")).unwrap()).unwrap();
        assert_eq!(meta["participants"][0]["clusterKey"], "Local:5");
        assert_eq!(meta["participants"][0]["custom"], true);
        assert_eq!(meta["unknownMeta"], 17);
    }

    #[test]
    fn diarisation_reserves_a_cluster_referenced_by_a_manual_split_override() {
        let temp = tempfile::tempdir().unwrap();
        fixture(temp.path());
        fs::write(temp.path().join("edits.json"), r#"{"schemaVersion":2,"splits":{"4":{"parts":[{"text":"manual","startMs":2000,"speakerClusterKey":"Local:3"},{"text":"other part","startMs":2200}]}}}"#).unwrap();
        let path = temp.path().join("speakers.json");
        let mut overlay: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        overlay["names"]["Local:3"] = json!("Local Speaker 4");
        fs::write(&path, serde_json::to_vec(&overlay).unwrap()).unwrap();
        let result = SpeakerAnalysis::open(temp.path(), "v1")
            .unwrap()
            .commit(&[local_run()], false)
            .unwrap();
        assert!(result.notebook.transcript.iter().any(|row| row.split
            && row.seq == 4
            && row.part_index == 0
            && row.label == "Local Speaker 4"));
        let actual: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        assert_eq!(actual["names"]["Local:3"], "Local Speaker 4");
    }

    #[test]
    fn commit_refuses_assignments_after_retained_audio_changes() {
        let temp = tempfile::tempdir().unwrap();
        fixture(temp.path());
        let analysis = SpeakerAnalysis::open(temp.path(), "v1").unwrap();
        let path = temp.path().join("speakers.json");
        let original = fs::read(&path).unwrap();
        fs::write(temp.path().join("local.wav"), b"new retained audio").unwrap();
        let result = analysis.commit(&[local_run()], false);
        assert_eq!(result.err().unwrap().kind(), io::ErrorKind::WouldBlock);
        assert_eq!(fs::read(path).unwrap(), original);
    }

    #[test]
    fn open_reports_only_audio_sources_with_raw_speech_and_rerun_skip_is_non_mutating() {
        let temp = tempfile::tempdir().unwrap();
        fixture(temp.path());
        let analysis = SpeakerAnalysis::open(temp.path(), "v1").unwrap();
        assert!(analysis.overview().iter().all(|item| item.eligible));
        assert!(analysis.overview()[0].has_identity);
        assert!(analysis.overview()[1].has_identity);
        assert_eq!(analysis.audio().count(), 2);
        analysis.commit(&[local_run()], false).unwrap();
        let analysis = SpeakerAnalysis::open(temp.path(), "v1").unwrap();
        let before = fs::read(temp.path().join("speakers.json")).unwrap();
        let result = analysis.commit(&[local_run()], true).unwrap();
        assert!(!result.changed);
        assert_eq!(fs::read(temp.path().join("speakers.json")).unwrap(), before);
    }

    #[test]
    fn stale_identity_edit_rejects_analysis_commit_without_overwriting_it() {
        let temp = tempfile::tempdir().unwrap();
        fixture(temp.path());
        let analysis = SpeakerAnalysis::open(temp.path(), "v1").unwrap();
        fs::write(
            temp.path().join("speakers.json"),
            br#"{"schemaVersion":1,"names":{"Local:4":"Edited while running"}}"#,
        )
        .unwrap();
        let error = match analysis.commit(&[local_run()], false) {
            Ok(_) => panic!("stale commit unexpectedly succeeded"),
            Err(error) => error,
        };
        assert_eq!(error.kind(), io::ErrorKind::WouldBlock);
        let actual: Value =
            serde_json::from_slice(&fs::read(temp.path().join("speakers.json")).unwrap()).unwrap();
        assert_eq!(actual["names"]["Local:4"], "Edited while running");
    }

    #[test]
    fn analysis_writes_only_the_selected_version_overlay() {
        let temp = tempfile::tempdir().unwrap();
        fixture(temp.path());
        fs::write(
            temp.path().join("session.json"),
            r#"{"schemaVersion":4,"id":"meeting","endedAtUtc":"2026-01-01T10:00:00Z","activeVersion":"v2","versions":[{"id":"v2"}]}"#,
        )
        .unwrap();
        let version_dir = temp.path().join("versions/v2");
        fs::create_dir_all(&version_dir).unwrap();
        fs::write(
            version_dir.join("transcript.jsonl"),
            r#"{"seq":20,"kind":"segment","source":"Local","startMs":0,"endMs":1000,"text":"second version"}"#,
        )
        .unwrap();
        fs::write(
            version_dir.join("speakers.json"),
            r#"{"schemaVersion":1,"unknownVersionField":"preserve"}"#,
        )
        .unwrap();
        let root_speakers = fs::read(temp.path().join("speakers.json")).unwrap();
        let result = SpeakerAnalysis::open(temp.path(), "v2")
            .unwrap()
            .commit(
                &[SpeakerAnalysisTrack {
                    source: SpeakerSource::Local,
                    spans: vec![SpeakerSpan {
                        start_ms: 0,
                        end_ms: 1000,
                        cluster: 2,
                    }],
                }],
                false,
            )
            .unwrap();
        assert_eq!(result.notebook.active_version, "v2");
        assert_eq!(
            fs::read(temp.path().join("speakers.json")).unwrap(),
            root_speakers
        );
        let version_speakers: Value =
            serde_json::from_slice(&fs::read(version_dir.join("speakers.json")).unwrap()).unwrap();
        assert_eq!(version_speakers["assignments"]["Local"]["20"], "Local:2");
        assert_eq!(version_speakers["unknownVersionField"], "preserve");
        assert!(version_dir.join("transcript.txt").is_file());
    }

    #[test]
    fn fresh_voice_review_excludes_named_participant_side_and_returns_remapped_cluster() {
        let temp = tempfile::tempdir().unwrap();
        let review = review_fixture(temp.path());
        let fresh = review.fresh_clusters().collect::<Vec<_>>();
        assert_eq!(fresh, vec![(SpeakerSource::Remote, 0, "Remote:1")]);
    }

    #[test]
    fn fresh_cluster_overlapping_a_protected_assignment_is_not_offered() {
        let temp = tempfile::tempdir().unwrap();
        fixture(temp.path());
        let transcript = temp.path().join("transcript.jsonl");
        let mut bytes = fs::read(&transcript).unwrap();
        bytes.extend_from_slice(b"\n{\"seq\":6,\"kind\":\"segment\",\"source\":\"Remote\",\"startMs\":1000,\"endMs\":1500,\"text\":\"another voice line\"}");
        fs::write(&transcript, bytes).unwrap();
        let speakers_path = temp.path().join("speakers.json");
        let mut speakers: Value =
            serde_json::from_slice(&fs::read(&speakers_path).unwrap()).unwrap();
        speakers["assignments"]["Remote"] = json!({"5":"Remote:0"});
        speakers["pinned"]["Remote"] = json!(["5"]);
        speakers["names"]["Remote:0"] = json!("Taylor");
        fs::write(&speakers_path, serde_json::to_vec(&speakers).unwrap()).unwrap();
        let run = SpeakerAnalysisTrack {
            source: SpeakerSource::Remote,
            spans: vec![SpeakerSpan {
                start_ms: 0,
                end_ms: 1500,
                cluster: 0,
            }],
        };
        let (change, review) = SpeakerAnalysis::open(temp.path(), "v1")
            .unwrap()
            .commit_for_voice_review(&[run])
            .unwrap();
        assert!(change.changed);
        assert!(review.is_none());
        let saved: Value = serde_json::from_slice(&fs::read(speakers_path).unwrap()).unwrap();
        assert_eq!(saved["assignments"]["Remote"]["5"], "Remote:0");
        assert_eq!(saved["assignments"]["Remote"]["6"], "Remote:1");
        assert_eq!(saved["names"]["Remote:0"], "Taylor");
    }

    #[test]
    fn fresh_cluster_overlapping_a_manual_split_assignment_is_not_offered() {
        let temp = tempfile::tempdir().unwrap();
        fixture(temp.path());
        let speakers_path = temp.path().join("speakers.json");
        let mut speakers: Value =
            serde_json::from_slice(&fs::read(&speakers_path).unwrap()).unwrap();
        speakers["assignments"]["Remote"] = json!({});
        fs::write(&speakers_path, serde_json::to_vec(&speakers).unwrap()).unwrap();
        fs::write(
            temp.path().join("edits.json"),
            r#"{"schemaVersion":2,"splits":{"5":{"parts":[{"text":"manual","startMs":0,"speakerClusterKey":"Remote:9"}]}}}"#,
        ).unwrap();
        let (change, review) = SpeakerAnalysis::open(temp.path(), "v1")
            .unwrap()
            .commit_for_voice_review(&[remote_run()])
            .unwrap();
        assert!(change.changed);
        assert!(review.is_none());
    }

    #[test]
    fn local_library_purge_removes_voice_data_across_versions_and_preserves_people_data() {
        let directory = tempfile::tempdir().unwrap();
        let library = directory.path();
        let session = write_voice_session(library, "meeting", true);
        let v1_speakers = br#"{"schemaVersion":1,"assignments":{"Local":{"1":"Local:0"}},"names":{"Local:0":"Jordan"},"suggestionProvenance":{"Local:0":{"personId":"person-1","score":0.9}},"futurePrivateField":"keep"}"#;
        let v2_speakers = br#"{"schemaVersion":1,"assignments":{"Remote":{"2":"Remote:1"}},"names":{"Remote:1":"Taylor"},"suggestionProvenance":{"Remote:1":{"personId":"person-2","score":0.8}}}"#;
        write_speakers_with_seal(&session, "v1", v1_speakers);
        write_speakers_with_seal(&session, "v2", v2_speakers);
        let root_embeddings = b"derived root embeddings";
        let v2_embeddings = b"derived v2 embeddings";
        fs::write(session.join("embeddings.json"), root_embeddings).unwrap();
        fs::write(session.join("versions/v2/embeddings.json"), v2_embeddings).unwrap();
        add_embedding_to_seal(&session, "v1", root_embeddings);
        add_embedding_to_seal(&session, "v2", v2_embeddings);
        fs::write(session.join("local.wav"), b"retained audio").unwrap();
        fs::write(session.join("transcript.jsonl"), b"transcript stays").unwrap();

        let (touched, failures) = SpeakerAnalysis::purge_local_library_voice_data(library).unwrap();

        assert_eq!(touched, 1);
        assert!(failures.is_empty());
        assert!(!session.join("embeddings.json").exists());
        assert!(!session.join("versions/v2/embeddings.json").exists());
        assert_eq!(
            fs::read(session.join("local.wav")).unwrap(),
            b"retained audio"
        );
        assert_eq!(
            fs::read(session.join("transcript.jsonl")).unwrap(),
            b"transcript stays"
        );
        for (version, expected_assignment, expected_name) in
            [("v1", "Local:0", "Jordan"), ("v2", "Remote:1", "Taylor")]
        {
            let speaker_path = session
                .join(version_content_dir(version))
                .join("speakers.json");
            let speakers: Value = serde_json::from_slice(&fs::read(speaker_path).unwrap()).unwrap();
            assert_eq!(speakers["suggestionProvenance"], json!({}));
            assert_eq!(
                speakers["futurePrivateField"].as_str(),
                (version == "v1").then_some("keep")
            );
            let side = expected_assignment.split(':').next().unwrap();
            assert_eq!(speakers["names"][expected_assignment], expected_name);
            assert!(
                speakers["assignments"][side]
                    .as_object()
                    .is_some_and(|map| !map.is_empty())
            );
            let integrity = verify_integrity(&session, "meeting", version)
                .unwrap()
                .unwrap();
            assert!(
                integrity.changed.is_empty(),
                "{version}: {:?}",
                integrity.changed
            );
            assert!(
                integrity.missing.is_empty(),
                "{version}: {:?}",
                integrity.missing
            );
        }
    }

    #[test]
    fn malformed_speakers_reports_one_session_failure_but_other_sessions_are_cleaned() {
        let directory = tempfile::tempdir().unwrap();
        let library = directory.path();
        let broken = write_voice_session(library, "broken", true);
        fs::write(broken.join("embeddings.json"), b"derived").unwrap();
        fs::write(broken.join("speakers.json"), b"{not json").unwrap();
        let healthy = write_voice_session(library, "healthy", false);
        fs::write(healthy.join("embeddings.json"), b"derived").unwrap();
        write_speakers_with_seal(
            &healthy,
            "v1",
            br#"{"schemaVersion":1,"names":{"Local:0":"Jordan"},"suggestionProvenance":{"Local:0":{"personId":"p","score":1.0}}}"#,
        );

        let (touched, failures) = SpeakerAnalysis::purge_local_library_voice_data(library).unwrap();

        assert_eq!(touched, 2);
        assert_eq!(failures.len(), 1);
        assert_eq!(failures[0].0, "broken");
        assert!(!broken.join("embeddings.json").exists());
        assert!(!healthy.join("embeddings.json").exists());
        let speakers: Value =
            serde_json::from_slice(&fs::read(healthy.join("speakers.json")).unwrap()).unwrap();
        assert_eq!(speakers["names"]["Local:0"], "Jordan");
        assert_eq!(speakers["suggestionProvenance"], json!({}));
    }

    #[test]
    fn local_library_purge_rejects_shared_root_and_leaves_other_roots_untouched() {
        let directory = tempfile::tempdir().unwrap();
        let library = directory.path().join("selected");
        let other = directory.path().join("other");
        fs::create_dir_all(library.join("sessions")).unwrap();
        let other_session = write_voice_session(&other, "outside", false);
        fs::write(other_session.join("embeddings.json"), b"keep").unwrap();

        let (touched, failures) =
            SpeakerAnalysis::purge_local_library_voice_data(&library).unwrap();
        assert_eq!((touched, failures.len()), (0, 0));
        assert_eq!(
            fs::read(other_session.join("embeddings.json")).unwrap(),
            b"keep"
        );

        fs::write(library.join("library-id"), b"shared-library-marker").unwrap();
        assert_eq!(
            SpeakerAnalysis::purge_local_library_voice_data(&library)
                .unwrap_err()
                .kind(),
            io::ErrorKind::InvalidData
        );
    }

    #[cfg(unix)]
    #[test]
    fn local_library_purge_does_not_follow_session_symlinks() {
        let directory = tempfile::tempdir().unwrap();
        let library = directory.path().join("selected");
        let outside = write_voice_session(directory.path(), "outside", false);
        fs::write(outside.join("embeddings.json"), b"keep outside data").unwrap();
        fs::create_dir_all(library.join("sessions")).unwrap();
        std::os::unix::fs::symlink(&outside, library.join("sessions/linked")).unwrap();

        let (touched, failures) =
            SpeakerAnalysis::purge_local_library_voice_data(&library).unwrap();

        assert_eq!(touched, 0);
        assert_eq!(failures.len(), 1);
        assert_eq!(failures[0].0, "linked");
        assert_eq!(
            fs::read(outside.join("embeddings.json")).unwrap(),
            b"keep outside data"
        );
    }

    #[test]
    fn qualified_name_batch_writes_only_confirmed_names_and_provenance() {
        let temp = tempfile::tempdir().unwrap();
        let review = review_fixture(temp.path());
        let before = fs::read(temp.path().join("speakers.json")).unwrap();
        let invalid_batch = [
            QualifiedSpeakerName {
                cluster_key: "Remote:1".into(),
                name: "Sam".into(),
                person_id: "person-1".into(),
                score: 0.99,
            },
            QualifiedSpeakerName {
                cluster_key: "Remote:999".into(),
                name: "Other".into(),
                person_id: "person-2".into(),
                score: 0.98,
            },
        ];
        let error = match review.save_names(&invalid_batch, &"a".repeat(64)) {
            Ok(_) => panic!("invalid batch unexpectedly published"),
            Err(error) => error,
        };
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
        assert_eq!(fs::read(temp.path().join("speakers.json")).unwrap(), before);

        let saved = review
            .save_names(&[invalid_batch[0].clone()], &"A".repeat(64))
            .unwrap();
        assert!(saved.changed);
        let speakers: Value =
            serde_json::from_slice(&fs::read(temp.path().join("speakers.json")).unwrap()).unwrap();
        assert_eq!(speakers["names"]["Remote:1"], "Sam");
        assert_eq!(speakers["names"]["Remote:0"], "Taylor");
        assert_eq!(speakers["names"]["Local:4"], "Jordan");
        assert_eq!(
            speakers["suggestionProvenance"]["Remote:1"]["personId"],
            "person-1"
        );
        assert_eq!(speakers["suggestionProvenance"]["Remote:1"]["score"], 0.99);
        assert_eq!(
            speakers["suggestionProvenance"]["Remote:1"]["qualificationDatasetSha256"],
            "a".repeat(64)
        );
        assert_eq!(
            speakers["suggestionProvenance"]["Local:4"]["personId"],
            "old-person"
        );
        assert!(
            speakers["suggestionProvenance"]["Remote:1"]["acceptedAtUtc"]
                .as_str()
                .is_some()
        );
        assert!(speakers.get("embeddings").is_none());
    }

    #[test]
    fn qualified_name_confirmation_refuses_each_stale_notebook_input() {
        for stale in [
            "session",
            "transcript",
            "speakers",
            "metadata",
            "edits",
            "audio",
        ] {
            let temp = tempfile::tempdir().unwrap();
            let review = review_fixture(temp.path());
            let path = match stale {
                "session" => temp.path().join("session.json"),
                "transcript" => temp.path().join("transcript.jsonl"),
                "speakers" => temp.path().join("speakers.json"),
                "metadata" => temp.path().join("meta.json"),
                "edits" => temp.path().join("edits.json"),
                "audio" => temp.path().join("remote.wav"),
                _ => unreachable!(),
            };
            let mut changed = fs::read(&path).unwrap();
            changed.push(b' ');
            fs::write(&path, changed).unwrap();
            let error = match review.save_names(
                &[QualifiedSpeakerName {
                    cluster_key: "Remote:1".into(),
                    name: "Sam".into(),
                    person_id: "person-1".into(),
                    score: 0.99,
                }],
                &"a".repeat(64),
            ) {
                Ok(_) => panic!("stale snapshot unexpectedly published: {stale}"),
                Err(error) => error,
            };
            assert_eq!(
                error.kind(),
                io::ErrorKind::WouldBlock,
                "stale source: {stale}"
            );
        }
    }
}
