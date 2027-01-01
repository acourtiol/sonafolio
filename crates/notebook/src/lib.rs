//! Notebook storage and projection for Sonafolio sessions.
mod annotations;
pub mod backup;
pub mod calendar_import;
mod correction;
pub mod decision_history;
pub mod document_import;
pub mod exports;
pub mod granola_import;
mod integrity;
pub mod matters;
pub mod minutes;
mod projections;
pub mod rich_notes;
pub mod search;
pub mod semantic_search;
mod session_details;
mod speaker_analysis;
mod speaker_edit;
pub mod speaker_hints;
pub mod transcript_import;
mod trash;
pub mod vocabulary;
mod word_timing;
pub use annotations::{
    MomentKind, NotebookAnnotations, NotebookDraft, NotebookMoment, NotebookSlide,
    action_owner_key, personal_action_owner,
};
pub use correction::{
    PartSpeakerEdit, TextChange, TranscriptEdit, TranscriptPartEdit, TranscriptSelection,
    apply_transcript_edit, apply_transcript_edits, change_transcript_text,
    correct_meeting_spelling,
};
pub use integrity::{
    IntegrityReport, SealUpdate, prepare_seal_updates, recover_seal_updates, refresh_seals,
    verify_integrity,
};
pub use projections::{ProjectionRefreshReport, refresh_all_projections};
pub use rich_notes::{NoteBlock, NoteBlockStyle, NoteInlineStyle, NoteSpan, RichNotes};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
pub use session_details::{
    SessionDetails, SessionSpeakers, archive_session, save_session_details, session_details,
    stage_current_session_text,
};
pub use speaker_analysis::{
    QualifiedSpeakerName, SpeakerAnalysis, SpeakerAnalysisTrack, SpeakerNameReview, SpeakerSource,
    SpeakerSourceOverview, SpeakerSpan,
};
pub use speaker_edit::{SpeakerEdit, SpeakerTarget, change_speaker, rename_speaker_cluster};
use std::{
    collections::BTreeMap,
    fs::File,
    io::{self, BufRead, BufReader, Write},
    path::{Component, Path, PathBuf},
};
pub use trash::trash_session;
pub use word_timing::{TimedLine, TimedWord, build_timed_lines};

/// The local library used when the user has not selected a recording folder.
pub fn default_library(home: &Path) -> PathBuf {
    home.join("Sonafolio")
}

#[derive(Clone)]
pub struct Notebook {
    pub id: String,
    pub title: String,
    pub active_version: String,
    pub default_version: String,
    pub versions: Vec<String>,
    pub app: String,
    pub language: String,
    pub backend: String,
    pub started_at_utc: Option<String>,
    pub utc_offset_minutes: i32,
    pub duration_ms: u64,
    pub archived: bool,
    pub recovered: bool,
    pub matter_ids: Vec<String>,
    pub participants: Vec<Participant>,
    pub notes: String,
    pub notes_rich: Option<RichNotes>,
    pub transcript: Vec<TranscriptRow>,
    pub audio: Vec<PathBuf>,
    /// Segmented speech by cluster. These are elapsed time ranges, with no voice embeddings.
    pub voice_ranges: BTreeMap<String, Vec<[u64; 2]>>,
    pub speaker_hints: Vec<speaker_hints::SpeakerHint>,
    pub meeting_cues: speaker_hints::MeetingCues,
    pub slides: Vec<Slide>,
}

#[derive(Clone)]
pub struct Slide {
    /// Stable .NET-compatible slide UUID from notebook annotations.
    pub id: String,
    pub path: PathBuf,
    /// Stored integrity hash, or a bounded image snapshot for legacy records without one.
    pub sha256: String,
    pub elapsed_ms: u64,
    pub provider: String,
    pub pinned: bool,
    pub ocr_text: Option<String>,
}

#[derive(Clone)]
pub struct TranscriptRow {
    pub timing_unavailable: bool,
    pub seq: u64,
    pub part_index: u32,
    pub insertion_id: Option<String>,
    pub speaker_participant_id: Option<String>,
    pub cluster_key: Option<String>,
    /// The assignment on the original machine line, before a human split-part override.
    pub machine_cluster_key: Option<String>,
    pub pinned: bool,
    pub original_text: Option<String>,
    pub start_ms: u64,
    pub end_ms: u64,
    pub source: String,
    pub label: String,
    pub text: String,
    pub marker: bool,
    pub split: bool,
}

impl TranscriptRow {
    pub fn anonymous_speaker(&self) -> Option<(&str, u64)> {
        let (source, order) = self.cluster_key.as_deref()?.split_once(':')?;
        let number = order.parse::<u64>().ok()?.checked_add(1)?;
        (self.label == format!("{source} Speaker {number}")).then_some((source, number))
    }
}

#[derive(Clone, Debug)]
pub struct NotebookListing {
    pub id: String,
    pub calendar_series_id: Option<String>,
    pub path: PathBuf,
    pub title: String,
    pub started_at_utc: Option<String>,
    pub utc_offset_minutes: Option<i32>,
    pub duration_ms: u64,
    pub app: String,
    pub imported_format: Option<String>,
    pub system_audio: bool,
    pub matter_ids: Vec<String>,
    /// Explicit local labels; these do not affect collections or MCP scope.
    pub tags: Vec<String>,
    /// Machine speaker clusters that still have no human name.
    pub unassigned_speakers: usize,
    pub archived: bool,
    pub recovered: bool,
    pub edited: bool,
    pub diarised: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Session {
    schema_version: u32,
    id: String,
    ended_at_utc: Option<String>,
    #[serde(default)]
    started_at_utc: Option<String>,
    #[serde(default)]
    utc_offset_minutes: Option<i32>,
    #[serde(default)]
    duration_ms: u64,
    #[serde(default)]
    recovered: bool,
    #[serde(default)]
    diarised: bool,
    #[serde(default)]
    devices: Option<ListingDevices>,
    retained_audio_sources: Option<Vec<String>>,
    imported_source: Option<ImportedAudio>,
    #[serde(default)]
    active_version: Option<String>,
    #[serde(default)]
    versions: Vec<Version>,
    #[serde(default)]
    calendar_series_id: Option<String>,
    #[serde(default)]
    app: String,
    #[serde(default)]
    language: String,
    backend: Option<String>,
}

impl Session {
    fn retained_audio_paths(&self, path: &Path) -> Vec<PathBuf> {
        ["local", "remote"]
            .into_iter()
            .filter(|side| {
                self.retained_audio_sources.as_ref().is_none_or(|sources| {
                    sources
                        .iter()
                        .any(|source| source.eq_ignore_ascii_case(side))
                })
            })
            .filter_map(|side| {
                ["flac", "wav"]
                    .into_iter()
                    .map(|ext| path.join(format!("{side}.{ext}")))
                    .find(|file| file.is_file())
            })
            .collect()
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ImportedAudio {
    file_name: String,
    container_format: Option<String>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct ListingDevices {
    remote: Option<ListingRemote>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ListingRemote {
    mode: Option<serde_json::Value>,
    #[serde(default)]
    fell_back_to_system_mix: bool,
}

impl ListingRemote {
    fn system_audio(&self) -> bool {
        self.fell_back_to_system_mix
            || self
                .mode
                .as_ref()
                .and_then(serde_json::Value::as_str)
                .is_some_and(|mode| mode.eq_ignore_ascii_case("systemMix"))
    }
}

#[derive(Deserialize)]
struct Version {
    id: String,
    language: Option<String>,
    backend: Option<String>,
}

#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct Metadata {
    title: String,
    description: Option<String>,
    medium: Option<serde_json::Value>,
    archived: bool,
    edited: bool,
    participants: Vec<Participant>,
    matter_ids: Vec<String>,
    tags: Vec<String>,
    local_count: Option<u32>,
    remote_count: Option<u32>,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Participant {
    pub id: String,
    pub name: String,
    pub side: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub role: Option<String>,
    #[serde(default)]
    pub is_self: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    cluster_key: Option<String>,
    #[serde(flatten)]
    extra: serde_json::Map<String, serde_json::Value>,
}

impl Participant {
    pub fn assigned_voice_cluster(&self) -> Option<&str> {
        self.cluster_key.as_deref()
    }

    pub fn saved_person_id(&self) -> Option<&str> {
        self.extra
            .get("personId")
            .and_then(serde_json::Value::as_str)
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Segment {
    #[serde(default)]
    timing_unavailable: bool,
    seq: u64,
    kind: Option<String>,
    source: String,
    start_ms: u64,
    end_ms: Option<u64>,
    text: String,
    speaker_label: Option<String>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Speakers {
    assignments: BTreeMap<String, BTreeMap<String, String>>,
    names: BTreeMap<String, String>,
    pinned: BTreeMap<String, Vec<String>>,
    #[serde(rename = "sonafolioVoiceRanges")]
    voice_ranges: BTreeMap<String, Vec<[u64; 2]>>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Edits {
    #[serde(rename = "schemaVersion")]
    schema_version: u32,
    corrections: BTreeMap<String, Correction>,
    splits: BTreeMap<String, Split>,
    insertions: BTreeMap<String, EditLine>,
}

#[derive(Deserialize)]
struct Correction {
    text: String,
}

#[derive(Deserialize)]
struct Split {
    parts: Vec<EditLine>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct EditLine {
    text: String,
    start_ms: u64,
    speaker_participant_id: Option<String>,
    speaker_cluster_key: Option<String>,
}

#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct Notes {
    notes: String,
    notes_rich: Option<RichNotes>,
    slides: Vec<StoredSlide>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct StoredSlide {
    id: String,
    file_name: String,
    #[serde(default)]
    sha256: String,
    elapsed_ms: u64,
    provider: String,
    pinned: bool,
    ocr_text: Option<String>,
}

#[derive(Default)]
struct ProjectionOverrides {
    session: Option<Session>,
    metadata: Option<Metadata>,
    speakers: Option<Speakers>,
    edits: Option<Edits>,
    transcript_only: bool,
}

impl Notebook {
    /// List completed sessions, leaving unreadable or incomplete folders untouched.
    pub fn discover(root: &Path) -> io::Result<Vec<NotebookListing>> {
        let entries = match std::fs::read_dir(root.join("sessions")) {
            Ok(entries) => entries,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(error) => return Err(error),
        };
        let mut notebooks = Vec::new();
        for entry in entries {
            let Ok(entry) = entry else { continue };
            if !entry.file_type().is_ok_and(|kind| kind.is_dir())
                || entry.file_name().to_string_lossy().starts_with('.')
            {
                continue;
            }
            let path = entry.path();
            let Ok(session): Result<Session, _> = read_json(&path.join("session.json")) else {
                continue;
            };
            if !(1..=4).contains(&session.schema_version)
                || session.id.is_empty()
                || session.ended_at_utc.as_deref().is_none_or(str::is_empty)
            {
                continue;
            }
            let metadata: Metadata = match read_optional(&path.join("meta.json")) {
                Ok(metadata) => metadata,
                Err(_) => continue,
            };
            notebooks.push(NotebookListing {
                id: session.id.clone(),
                calendar_series_id: session
                    .calendar_series_id
                    .filter(|value| valid_series_id(value)),
                path,
                title: if metadata.title.trim().is_empty() {
                    session.id
                } else {
                    metadata.title
                },
                started_at_utc: session.started_at_utc.filter(|date| !date.is_empty()),
                utc_offset_minutes: session.utc_offset_minutes,
                duration_ms: session.duration_ms,
                app: session.app,
                imported_format: session.imported_source.map(|imported| {
                    Path::new(&imported.file_name)
                        .extension()
                        .and_then(|value| value.to_str())
                        .or_else(|| {
                            imported
                                .container_format
                                .as_deref()
                                .and_then(|format| format.split(',').next())
                        })
                        .unwrap_or_default()
                        .to_ascii_uppercase()
                }),
                system_audio: session
                    .devices
                    .and_then(|devices| devices.remote)
                    .is_some_and(|remote| remote.system_audio()),
                matter_ids: metadata.matter_ids,
                tags: metadata.tags,
                unassigned_speakers: metadata
                    .participants
                    .iter()
                    .filter(|person| {
                        person.name.trim().is_empty() && person.assigned_voice_cluster().is_some()
                    })
                    .count(),
                archived: metadata.archived,
                recovered: session.recovered,
                edited: metadata.edited,
                diarised: session.diarised,
            });
        }
        notebooks.sort_by(|a, b| {
            b.started_at_utc
                .cmp(&a.started_at_utc)
                .then_with(|| a.title.cmp(&b.title))
                .then_with(|| a.path.cmp(&b.path))
        });
        Ok(notebooks)
    }

    /// Open a finalized session folder without changing its source, edits, or media.
    pub fn open(path: &Path) -> io::Result<Self> {
        Self::open_selected(path, None, ProjectionOverrides::default())
    }

    /// Reads the default transcript ID without loading the notebook projection.
    pub fn read_default_version(path: &Path) -> io::Result<String> {
        let session: Session = read_json(&path.join("session.json"))?;
        Ok(session.active_version.unwrap_or_else(|| "v1".to_owned()))
    }

    /// Load the active transcript projection without reading notes, slides, audio, or
    /// speaker observations. The same saved edits and vocabulary still apply.
    pub fn open_transcript(path: &Path) -> io::Result<Self> {
        Self::open_selected(
            path,
            None,
            ProjectionOverrides {
                transcript_only: true,
                ..ProjectionOverrides::default()
            },
        )
    }

    pub fn open_version(path: &Path, version: &str) -> io::Result<Self> {
        Self::open_selected(path, Some(version), ProjectionOverrides::default())
    }

    /// Project a transcript using a staged descriptor before committing it to disk.
    pub fn project_pending_session(
        path: &Path,
        version: &str,
        descriptor: &[u8],
    ) -> io::Result<Self> {
        let session = serde_json::from_slice(descriptor).map_err(io::Error::other)?;
        Self::open_selected(
            path,
            Some(version),
            ProjectionOverrides {
                session: Some(session),
                ..Default::default()
            },
        )
    }

    pub(crate) fn project_version_with_draft(
        path: &Path,
        version: &str,
        edits: Option<&[u8]>,
        speakers: Option<&[u8]>,
        metadata: Option<&[u8]>,
    ) -> io::Result<Self> {
        Self::open_selected(
            path,
            Some(version),
            ProjectionOverrides {
                edits: edits
                    .map(serde_json::from_slice)
                    .transpose()
                    .map_err(io::Error::other)?,
                speakers: speakers
                    .map(serde_json::from_slice)
                    .transpose()
                    .map_err(io::Error::other)?,
                metadata: metadata
                    .map(serde_json::from_slice)
                    .transpose()
                    .map_err(io::Error::other)?,
                ..Default::default()
            },
        )
    }

    pub(crate) fn project_version_with_metadata(
        path: &Path,
        version: &str,
        metadata: &serde_json::Value,
    ) -> io::Result<Self> {
        let metadata = serde_json::from_value(metadata.clone()).map_err(io::Error::other)?;
        Self::open_selected(
            path,
            Some(version),
            ProjectionOverrides {
                metadata: Some(metadata),
                ..Default::default()
            },
        )
    }

    pub(crate) fn project_version_with_speakers(
        path: &Path,
        version: &str,
        speakers_bytes: &[u8],
        meta_bytes: Option<&[u8]>,
    ) -> io::Result<Self> {
        let speakers = serde_json::from_slice(speakers_bytes).map_err(io::Error::other)?;
        let metadata = meta_bytes
            .map(serde_json::from_slice)
            .transpose()
            .map_err(io::Error::other)?;
        Self::open_selected(
            path,
            Some(version),
            ProjectionOverrides {
                metadata,
                speakers: Some(speakers),
                ..Default::default()
            },
        )
    }

    fn open_selected(
        path: &Path,
        selected: Option<&str>,
        overrides: ProjectionOverrides,
    ) -> io::Result<Self> {
        let session: Session = match overrides.session {
            Some(session) => session,
            None => read_json(&path.join("session.json"))?,
        };
        if !(1..=4).contains(&session.schema_version) || session.id.is_empty() {
            return Err(invalid("Unsupported session format"));
        }
        if session.ended_at_utc.is_none() {
            return Err(invalid("This recording has not finished"));
        }
        let audio = if overrides.transcript_only {
            Vec::new()
        } else {
            session.retained_audio_paths(path)
        };
        let default_version = session.active_version.unwrap_or_else(|| "v1".to_owned());
        let active_version = selected.unwrap_or(&default_version).to_owned();
        let mut language = session.language;
        let mut backend = session.backend.unwrap_or_default();
        let version_dir = if active_version == "v1" {
            path.to_owned()
        } else {
            let entry = session
                .versions
                .iter()
                .find(|entry| entry.id == active_version);
            let Some(entry) = entry.filter(|_| portable_component(&active_version)) else {
                return Err(invalid("Invalid active transcript version"));
            };
            if let Some(value) = &entry.language {
                language = value.clone();
            }
            backend = entry.backend.clone().unwrap_or_default();
            path.join("versions").join(&active_version)
        };
        let metadata = match overrides.metadata {
            Some(metadata) => metadata,
            None => read_optional(&path.join("meta.json"))?,
        };
        let notes: Notes = if overrides.transcript_only {
            Notes::default()
        } else {
            read_optional(&path.join("notebook/notebook.json"))?
        };
        let slide_dir = path.join("notebook/slides");
        let mut slides = notes
            .slides
            .into_iter()
            .filter_map(|slide| {
                let id = uuid::Uuid::parse_str(&slide.id).ok()?;
                let filename = format!("{}.jpg", id.simple());
                if slide.file_name != filename {
                    return None;
                }
                let path = slide_dir.join(filename);
                path.is_file().then(|| {
                    let sha256 = if crate::annotations::is_sha256(&slide.sha256) {
                        slide.sha256.clone()
                    } else if slide.sha256.is_empty() {
                        crate::annotations::slide_snapshot_hash(&path).unwrap_or_default()
                    } else {
                        slide.sha256.clone()
                    };
                    Slide {
                        id: slide.id,
                        path,
                        sha256,
                        elapsed_ms: slide.elapsed_ms,
                        provider: slide.provider,
                        pinned: slide.pinned,
                        ocr_text: slide.ocr_text,
                    }
                })
            })
            .collect::<Vec<_>>();
        slides.sort_by_key(|slide| slide.elapsed_ms);
        let speakers = match overrides.speakers {
            Some(speakers) => speakers,
            None => read_optional(&version_dir.join("speakers.json"))?,
        };
        let edits = match overrides.edits {
            Some(edits) => edits,
            None => read_optional(&version_dir.join("edits.json"))?,
        };
        if edits.schema_version > 2 {
            return Err(invalid("Unsupported transcript edit format"));
        }
        let transcript = project(
            &version_dir.join("transcript.jsonl"),
            &metadata,
            &speakers,
            edits,
            &vocabulary::Corrections::for_session(path, &metadata.matter_ids),
            session.recovered,
        )?;
        let (speaker_hints, shared_tiles) = if overrides.transcript_only {
            Default::default()
        } else {
            speaker_hints::load_evidence(path).unwrap_or_default()
        };
        let meeting_cues = speaker_hints::MeetingCues::build(
            &transcript,
            &speakers.voice_ranges,
            &speaker_hints,
            shared_tiles,
        );
        Ok(Self {
            id: session.id.clone(),
            title: if metadata.title.trim().is_empty() {
                session.id
            } else {
                metadata.title
            },
            active_version,
            default_version,
            versions: std::iter::once("v1".to_owned())
                .chain(session.versions.into_iter().map(|version| version.id))
                .collect(),
            app: session.app,
            language,
            backend,
            started_at_utc: session.started_at_utc,
            utc_offset_minutes: session.utc_offset_minutes.unwrap_or_default(),
            duration_ms: session.duration_ms,
            archived: metadata.archived,
            recovered: session.recovered,
            matter_ids: metadata.matter_ids,
            participants: metadata.participants,
            notes: notes.notes,
            notes_rich: notes.notes_rich,
            transcript,
            audio,
            voice_ranges: speakers.voice_ranges,
            speaker_hints,
            meeting_cues,
            slides,
        })
    }

    /// Read the opaque recurring-calendar identity attached to a completed notebook.
    pub fn calendar_series_id(path: &Path) -> io::Result<Option<String>> {
        let session: Session = read_json(&path.join("session.json"))?;
        Ok(session
            .calendar_series_id
            .filter(|value| valid_series_id(value)))
    }

    /// Associate a completed calendar recording with its recurring series and refresh seals.
    pub fn set_calendar_series_id(path: &Path, series_id: &str) -> io::Result<Option<String>> {
        if !valid_series_id(series_id) {
            return Err(invalid("Invalid recurring calendar identity."));
        }
        let _lock = lock_session(path)?;
        let file = path.join("session.json");
        let previous = std::fs::read(&file)?;
        let mut session: serde_json::Value =
            serde_json::from_slice(&previous).map_err(io::Error::other)?;
        if session["schemaVersion"]
            .as_u64()
            .is_none_or(|v| !(1..=4).contains(&v))
            || session["id"].as_str().is_none_or(str::is_empty)
            || session["endedAtUtc"].as_str().is_none_or(str::is_empty)
        {
            return Err(invalid("Invalid completed notebook session."));
        }
        if session["calendarSeriesId"].as_str() == Some(series_id) {
            return Ok(None);
        }
        if session["calendarSeriesId"].as_str().is_some() {
            return Err(invalid(
                "This notebook already belongs to another calendar series.",
            ));
        }
        let parsed: Session = serde_json::from_slice(&previous).map_err(io::Error::other)?;
        let mut versions = vec!["v1".to_owned()];
        versions.extend(parsed.versions.into_iter().map(|version| version.id));
        versions.sort();
        versions.dedup();
        if versions.iter().any(|version| !portable_component(version)) {
            return Err(invalid("Invalid transcript version in session metadata."));
        }
        session["calendarSeriesId"] = serde_json::json!(series_id);
        let temporary = stage_json(&file, &session)?;
        if std::fs::read(&file)? != previous {
            return Err(io::Error::new(
                io::ErrorKind::WouldBlock,
                "Session metadata changed while saving.",
            ));
        }
        temporary.persist(&file).map_err(|error| error.error)?;
        Ok(
            refresh_seals(path, &versions, Path::new("session.json"), Some(&previous))
                .err()
                .map(|error| format!("Could not refresh all transcript seals. {error}")),
        )
    }

    /// Set which transcript opens by default while preserving each version's content.
    pub fn set_default_version(
        path: &Path,
        expected_default: &str,
        version: &str,
    ) -> io::Result<Option<String>> {
        let _lock = lock_session(path)?;
        recover_seal_updates(path)?;
        let file = path.join("session.json");
        let previous = std::fs::read(&file)?;
        let mut session: serde_json::Value =
            serde_json::from_slice(&previous).map_err(io::Error::other)?;
        let notebook = Self::open_version(path, version)?;
        if notebook.default_version != expected_default || std::fs::read(&file)? != previous {
            return Err(io::Error::new(
                io::ErrorKind::WouldBlock,
                "The default transcript changed. Reopen this notebook before choosing another version.",
            ));
        }
        if version == expected_default {
            return Ok(None);
        }
        session["activeVersion"] = serde_json::json!(version);
        let temporary = stage_json(&file, &session)?;
        if std::fs::read(&file)? != previous {
            return Err(io::Error::new(
                io::ErrorKind::WouldBlock,
                "Session metadata changed while saving.",
            ));
        }
        let proposed = std::fs::read(temporary.path())?;
        let update = SealUpdate::new(
            &notebook.versions,
            Path::new("session.json"),
            Some(&previous),
            &proposed,
        );
        prepare_seal_updates(path, &[update])?;
        if let Err(error) = temporary.persist(&file) {
            let _ = recover_seal_updates(path);
            return Err(error.error);
        }
        Ok(recover_seal_updates(path)
            .err()
            .map(|error| format!("Could not refresh all transcript seals. {error}")))
    }

    /// Save notes after checking the value observed by the editor.
    pub fn save_notes(path: &Path, expected_notes: &str, notes: &str) -> io::Result<()> {
        Self::save_rich_notes(path, expected_notes, None, notes, None)
    }

    /// Atomically save plain note text and versioned formatting after validating both
    /// snapshots. Legacy callers can continue to use `save_notes`.
    pub fn save_rich_notes(
        path: &Path,
        expected_notes: &str,
        expected_formatting: Option<&RichNotes>,
        notes: &str,
        formatting: Option<&RichNotes>,
    ) -> io::Result<()> {
        if notes.encode_utf16().count() > 100_000 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "Notes exceed 100,000 UTF-16 code units.",
            ));
        }
        if let Some(formatting) = formatting {
            formatting.validate(notes)?;
        }
        let _lock = lock_session(path)?;
        let session: Session = read_json(&path.join("session.json"))?;
        if !(1..=4).contains(&session.schema_version)
            || session.id.is_empty()
            || session.ended_at_utc.is_none()
        {
            return Err(invalid("A completed, supported session is required."));
        }
        let dir = path.join("notebook");
        let file = dir.join("notebook.json");
        let mut book: serde_json::Value = match File::open(&file) {
            Ok(input) => {
                serde_json::from_reader(input).map_err(|error| invalid(&error.to_string()))?
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                serde_json::json!({"schemaVersion": 1, "notes": "", "entries": [], "slides": [], "drafts": []})
            }
            Err(error) => return Err(error),
        };
        let object = book
            .as_object_mut()
            .ok_or_else(|| invalid("Invalid notebook"))?;
        if object.get("schemaVersion").and_then(|v| v.as_u64()) != Some(1)
            || ["entries", "slides", "drafts"]
                .iter()
                .any(|key| !object.get(*key).is_some_and(|v| v.is_array()))
        {
            return Err(invalid("Unsupported notebook format"));
        }
        let previous = object
            .get("notes")
            .and_then(|v| v.as_str())
            .ok_or_else(|| invalid("Invalid notebook notes"))?;
        if previous != expected_notes {
            return Err(io::Error::new(
                io::ErrorKind::WouldBlock,
                "Notes changed since they were opened.",
            ));
        }
        let current_formatting: Option<RichNotes> = object
            .get("notesRich")
            .cloned()
            .map(serde_json::from_value)
            .transpose()
            .map_err(|error| invalid(&format!("Invalid note formatting: {error}")))?;
        if !RichNotes::option_eq(current_formatting.as_ref(), expected_formatting) {
            return Err(io::Error::new(
                io::ErrorKind::WouldBlock,
                "Note formatting changed since it was opened.",
            ));
        }
        object.insert("notes".into(), serde_json::Value::String(notes.to_owned()));
        if let Some(formatting) = formatting {
            object.insert(
                "notesRich".into(),
                serde_json::to_value(formatting).map_err(io::Error::other)?,
            );
        } else {
            object.remove("notesRich");
        }
        std::fs::create_dir_all(&dir)?;
        stage_json(&file, &book)?
            .persist(file)
            .map_err(|error| error.error)?;
        Ok(())
    }

    /// Export the displayed projection to a newly created file.
    pub fn export(&self, path: &Path, format: ExportFormat) -> io::Result<()> {
        let mut output = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(path)?;
        let result = self
            .write_transcript(&mut output, format)
            .and_then(|()| output.sync_all());
        if result.is_err() {
            drop(output);
            let _ = std::fs::remove_file(path);
        }
        result
    }

    fn write_transcript(&self, output: &mut impl Write, format: ExportFormat) -> io::Result<()> {
        match format {
            ExportFormat::Markdown => writeln!(
                output,
                "# {}\n\nMachine-generated transcript. Review before sharing.\n\nTranscript version: {}\n",
                self.title.replace('\n', " "),
                self.active_version
            )?,
            ExportFormat::Text => writeln!(
                output,
                "{}\n\nMachine-generated transcript. Review before sharing.\nTranscript version: {}\n",
                self.title, self.active_version
            )?,
        }
        for row in &self.transcript {
            if row.timing_unavailable {
                writeln!(output, "{}: {}", row.label, row.text)?;
                continue;
            }
            let seconds = row.start_ms / 1000;
            writeln!(
                output,
                "[{:02}:{:02}:{:02}] {}: {}",
                seconds / 3600,
                seconds / 60 % 60,
                seconds % 60,
                row.label,
                row.text
            )?;
        }
        Ok(())
    }
}

#[derive(Clone, Copy)]
pub enum ExportFormat {
    Text,
    Markdown,
}

fn project(
    path: &Path,
    meta: &Metadata,
    speakers: &Speakers,
    edits: Edits,
    vocabulary: &vocabulary::Corrections,
    recovered: bool,
) -> io::Result<Vec<TranscriptRow>> {
    let mut rows = Vec::new();
    for (index, line) in BufReader::new(File::open(path)?).split(b'\n').enumerate() {
        let line = line?;
        if line.iter().all(u8::is_ascii_whitespace) {
            continue;
        }
        let segment: Segment = match serde_json::from_slice(&line) {
            Ok(segment) => segment,
            // Legacy recovery leaves the original bytes, including torn rows, in the seal.
            Err(_) if recovered => continue,
            Err(error) => {
                return Err(invalid(&format!(
                    "{} line {}: {error}",
                    path.display(),
                    index + 1
                )));
            }
        };
        let key = segment.seq.to_string();
        let assigned = speakers
            .assignments
            .get(&segment.source)
            .and_then(|side| side.get(&key));
        let pinned = speakers
            .pinned
            .get(&segment.source)
            .is_some_and(|pins| pins.contains(&key));
        let segment_end = segment
            .end_ms
            .unwrap_or(segment.start_ms)
            .max(segment.start_ms);
        let marker = segment
            .kind
            .as_deref()
            .is_some_and(|kind| kind.eq_ignore_ascii_case("marker"));
        let rank = match segment.source.as_str() {
            "Local" => 0,
            "Remote" => 1,
            _ => 2,
        };
        if !marker
            && let Some(split) = edits
                .splits
                .get(&key)
                .filter(|split| !split.parts.is_empty())
        {
            for (part_index, part) in split.parts.iter().enumerate() {
                let label = participant(meta, part.speaker_participant_id.as_deref())
                    .map(str::to_owned)
                    .or_else(|| {
                        part.speaker_cluster_key
                            .as_deref()
                            .map(|key| cluster_label(meta, speakers, key))
                    })
                    .unwrap_or_else(|| segment_label(meta, speakers, &segment));
                rows.push((
                    rank,
                    segment.seq,
                    part_index,
                    TranscriptRow {
                        seq: segment.seq,
                        part_index: part_index as u32,
                        insertion_id: None,
                        speaker_participant_id: part.speaker_participant_id.clone(),
                        cluster_key: part.speaker_cluster_key.as_ref().or(assigned).cloned(),
                        machine_cluster_key: assigned.cloned(),
                        pinned,
                        original_text: (part_index == 0).then(|| segment.text.clone()),
                        start_ms: part.start_ms,
                        end_ms: split
                            .parts
                            .get(part_index + 1)
                            .map_or(segment_end, |next| next.start_ms)
                            .max(part.start_ms),
                        source: segment.source.clone(),
                        label,
                        text: part.text.clone(),
                        timing_unavailable: segment.timing_unavailable,
                        marker: false,
                        split: true,
                    },
                ));
            }
        } else {
            let label = if marker {
                "Recording event".to_owned()
            } else {
                segment_label(meta, speakers, &segment)
            };
            let text = if let Some(correction) = edits.corrections.get(&key) {
                correction.text.clone()
            } else if marker {
                segment.text.clone()
            } else {
                vocabulary.apply(&segment.text).into_owned()
            };
            rows.push((
                rank,
                segment.seq,
                0,
                TranscriptRow {
                    seq: segment.seq,
                    part_index: 0,
                    insertion_id: None,
                    speaker_participant_id: None,
                    cluster_key: assigned.cloned(),
                    machine_cluster_key: assigned.cloned(),
                    pinned,
                    original_text: (text != segment.text).then_some(segment.text),
                    start_ms: segment.start_ms,
                    end_ms: segment_end,
                    source: segment.source,
                    label,
                    text,
                    timing_unavailable: segment.timing_unavailable,
                    marker,
                    split: false,
                },
            ));
        }
    }
    for (index, (id, line)) in edits.insertions.into_iter().enumerate() {
        rows.push((
            -1,
            0,
            index,
            TranscriptRow {
                seq: 0,
                part_index: 0,
                insertion_id: Some(id),
                speaker_participant_id: line.speaker_participant_id.clone(),
                cluster_key: None,
                machine_cluster_key: None,
                pinned: false,
                original_text: None,
                start_ms: line.start_ms,
                end_ms: line.start_ms,
                source: "System".into(),
                label: participant(meta, line.speaker_participant_id.as_deref())
                    .unwrap_or("Unattributed")
                    .to_owned(),
                text: line.text,
                timing_unavailable: false,
                marker: false,
                split: false,
            },
        ));
    }
    if rows.iter().all(|(_, _, _, row)| row.source == "Imported") {
        rows.sort_by_key(|(_, seq, part, _)| (*seq, *part));
    } else {
        rows.sort_by_key(|(rank, seq, part, row)| (row.start_ms, *rank, *seq, *part));
    }
    Ok(rows.into_iter().map(|(_, _, _, row)| row).collect())
}

fn participant<'a>(meta: &'a Metadata, id: Option<&str>) -> Option<&'a str> {
    let id = id?;
    meta.participants
        .iter()
        .find(|p| p.id == id && !p.name.is_empty())
        .map(|p| p.name.as_str())
}

fn cluster_label(meta: &Metadata, speakers: &Speakers, key: &str) -> String {
    meta.participants
        .iter()
        .find(|p| p.cluster_key.as_deref() == Some(key) && !p.name.is_empty())
        .map(|p| p.name.clone())
        .or_else(|| speakers.names.get(key).cloned())
        .unwrap_or_else(|| default_cluster_label(key))
}

fn default_cluster_label(key: &str) -> String {
    let Some((source, id)) = key.split_once(':') else {
        return format!("Speaker {key}");
    };
    if matches!(source, "Local" | "Remote")
        && let Some(number) = id.parse::<u64>().ok().and_then(|id| id.checked_add(1))
    {
        format!("{source} Speaker {number}")
    } else {
        format!("Speaker {id}")
    }
}

fn segment_label(meta: &Metadata, speakers: &Speakers, row: &Segment) -> String {
    if let Some(key) = speakers
        .assignments
        .get(&row.source)
        .and_then(|side| side.get(&row.seq.to_string()))
    {
        return cluster_label(meta, speakers, key);
    }
    let local = row.source == "Local";
    let count = if local {
        meta.local_count
    } else {
        meta.remote_count
    };
    if count.unwrap_or(1) == 1 {
        let mut names = meta
            .participants
            .iter()
            .filter(|p| p.side == row.source && !p.name.is_empty());
        if let Some(participant) = names.next().filter(|_| names.next().is_none()) {
            return participant.name.clone();
        }
    }
    row.speaker_label
        .clone()
        .filter(|label| !label.is_empty())
        .unwrap_or_else(|| (if local { "Me" } else { "Them" }).into())
}

fn rename_noclobber(source: &Path, destination: &Path) -> io::Result<()> {
    #[cfg(target_os = "linux")]
    {
        use std::{
            ffi::CString,
            os::raw::{c_char, c_int},
            os::unix::ffi::OsStrExt,
        };
        unsafe extern "C" {
            fn renameat2(
                oldfd: c_int,
                old: *const c_char,
                newfd: c_int,
                new: *const c_char,
                flags: u32,
            ) -> c_int;
        }
        let source = CString::new(source.as_os_str().as_bytes())
            .map_err(|_| invalid("invalid staged directory path"))?;
        let destination = CString::new(destination.as_os_str().as_bytes())
            .map_err(|_| invalid("invalid destination path"))?;
        if unsafe { renameat2(-100, source.as_ptr(), -100, destination.as_ptr(), 1) } == 0 {
            Ok(())
        } else {
            Err(io::Error::last_os_error())
        }
    }
    #[cfg(target_os = "macos")]
    {
        use std::{
            ffi::CString,
            os::raw::{c_char, c_int, c_uint},
            os::unix::ffi::OsStrExt,
        };
        unsafe extern "C" {
            fn renameatx_np(
                olddirfd: c_int,
                old: *const c_char,
                newdirfd: c_int,
                new: *const c_char,
                flags: c_uint,
            ) -> c_int;
        }
        let source = CString::new(source.as_os_str().as_bytes())
            .map_err(|_| invalid("invalid staged directory path"))?;
        let destination = CString::new(destination.as_os_str().as_bytes())
            .map_err(|_| invalid("invalid destination path"))?;
        if unsafe { renameatx_np(-2, source.as_ptr(), -2, destination.as_ptr(), 0x0000_0004) } == 0
        {
            Ok(())
        } else {
            Err(io::Error::last_os_error())
        }
    }
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn MoveFileW(existing: *const u16, new: *const u16) -> i32;
        }
        let wide = |path: &Path| {
            path.as_os_str()
                .encode_wide()
                .chain([0])
                .collect::<Vec<_>>()
        };
        let source = wide(source);
        let destination = wide(destination);
        if unsafe { MoveFileW(source.as_ptr(), destination.as_ptr()) } != 0 {
            Ok(())
        } else {
            Err(io::Error::last_os_error())
        }
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
    {
        if fs::symlink_metadata(destination).is_ok() {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                "destination already exists",
            ));
        }
        fs::rename(source, destination)
    }
}

fn portable_component(name: &str) -> bool {
    !name.contains(['\\', ':', '/'])
        && matches!(
            Path::new(name).components().next(),
            Some(Component::Normal(_))
        )
}

fn read_json<T: DeserializeOwned>(path: &Path) -> io::Result<T> {
    serde_json::from_reader(BufReader::new(File::open(path)?))
        .map_err(|error| invalid(&format!("{}: {error}", path.display())))
}

fn read_optional<T: Default + DeserializeOwned>(path: &Path) -> io::Result<T> {
    match read_json(path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(T::default()),
        result => result,
    }
}

fn stage_json(path: &Path, value: &serde_json::Value) -> io::Result<tempfile::NamedTempFile> {
    let parent = path
        .parent()
        .ok_or_else(|| invalid("Missing notebook directory"))?;
    let mut temporary = tempfile::NamedTempFile::new_in(parent)?;
    serde_json::to_writer_pretty(&mut temporary, value).map_err(io::Error::other)?;
    temporary.write_all(b"\n")?;
    temporary.as_file().sync_all()?;
    Ok(temporary)
}

fn valid_series_id(value: &str) -> bool {
    value.len() == 64 && value.bytes().all(|byte| byte.is_ascii_hexdigit())
}

fn invalid(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

/// Serializes Rust writers while the caller checks and commits a notebook change.
pub fn lock_session(session: &Path) -> io::Result<File> {
    let guard = open_session_lock(session)?;
    guard.lock()?;
    Ok(guard)
}

/// Attempt the same session lease without waiting for another writer.
pub fn try_lock_session(session: &Path) -> io::Result<File> {
    let guard = open_session_lock(session)?;
    guard.try_lock()?;
    Ok(guard)
}

fn open_session_lock(session: &Path) -> io::Result<File> {
    let path = session_lock_path(session)?;
    if std::fs::symlink_metadata(&path).is_ok_and(|metadata| !metadata.file_type().is_file()) {
        return Err(invalid("The session lock path is not a regular file."));
    }
    std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(path)
}

fn session_lock_path(session: &Path) -> io::Result<PathBuf> {
    if let Some(parent) = session.parent().filter(|parent| {
        parent
            .file_name()
            .is_some_and(|name| name.eq_ignore_ascii_case("sessions"))
    }) && let Some(name) = session.file_name()
    {
        // Keep the lock outside a completed recording. The native Windows
        // Recycle Bin cannot move a directory containing an open handle.
        let locks = parent.join(".sonafolio-locks");
        match std::fs::create_dir(&locks) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                if !std::fs::symlink_metadata(&locks)?.file_type().is_dir() {
                    return Err(invalid(
                        "The recording locks folder is not a regular directory.",
                    ));
                }
            }
            Err(error) => return Err(error),
        }
        return Ok(locks.join(name));
    }
    Ok(session.join(".sonafolio-session.lock"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn calendar_series_metadata_is_backward_compatible_and_refreshes_integrity_seal() {
        use sha2::Digest;

        let directory = tempfile::tempdir().unwrap();
        let path = directory.path();
        let session = path.join("session.json");
        let meta = path.join("meta.json");
        let transcript = path.join("transcript.jsonl");
        fs::write(
            &session,
            r#"{"schemaVersion":4,"id":"meeting","endedAtUtc":"2026-12-01T10:00:00Z","activeVersion":"v1"}"#,
        )
        .unwrap();
        fs::write(&meta, "{}").unwrap();
        fs::write(&transcript, "").unwrap();
        let files = [&session, &meta, &transcript]
            .into_iter()
            .map(|file| {
                let bytes = fs::read(file).unwrap();
                serde_json::json!({
                    "name": file.file_name().unwrap().to_string_lossy(),
                    "sizeBytes": bytes.len(),
                    "sha256": hex::encode(sha2::Sha256::digest(&bytes)),
                    "modifiedUtc": "2026-12-01T10:00:00Z"
                })
            })
            .collect::<Vec<_>>();
        fs::write(
            path.join("manifest.json"),
            serde_json::to_vec(&serde_json::json!({
                "schemaVersion": 1,
                "sessionId": "meeting",
                "versionId": "v1",
                "writtenAtUtc": "2026-12-01T10:00:00Z",
                "files": files
            }))
            .unwrap(),
        )
        .unwrap();

        assert_eq!(Notebook::calendar_series_id(path).unwrap(), None);
        assert!(
            verify_integrity(path, "meeting", "v1")
                .unwrap()
                .unwrap()
                .changed
                .is_empty()
        );
        let series = "ab".repeat(32);
        assert!(
            Notebook::set_calendar_series_id(path, &series)
                .unwrap()
                .is_none()
        );
        assert_eq!(
            Notebook::calendar_series_id(path).unwrap().as_deref(),
            Some(series.as_str())
        );
        assert!(
            verify_integrity(path, "meeting", "v1")
                .unwrap()
                .unwrap()
                .changed
                .is_empty()
        );
        assert!(Notebook::set_calendar_series_id(path, &"cd".repeat(32)).is_err());
    }
    use std::fs;

    #[test]
    fn unnamed_clusters_keep_their_track_and_existing_names_win() {
        let metadata = Metadata::default();
        let mut speakers = Speakers::default();
        assert_eq!(
            cluster_label(&metadata, &speakers, "Local:0"),
            "Local Speaker 1"
        );
        assert_eq!(
            cluster_label(&metadata, &speakers, "Remote:0"),
            "Remote Speaker 1"
        );
        speakers.names.insert("Remote:0".into(), "Morgan".into());
        assert_eq!(cluster_label(&metadata, &speakers, "Remote:0"), "Morgan");
    }

    #[test]
    fn explicit_no_retained_audio_ignores_stray_tracks_but_legacy_sessions_still_open() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path();
        let json = path.join("session.json");
        fs::write(path.join("transcript.jsonl"), "").unwrap();
        fs::write(path.join("local.wav"), b"pre-existing track").unwrap();
        fs::write(
            &json,
            r#"{"schemaVersion":4,"id":"meeting","endedAtUtc":"2026-12-01T10:00:00Z"}"#,
        )
        .unwrap();
        assert_eq!(
            Notebook::open(path).unwrap().audio,
            [path.join("local.wav")]
        );
        fs::write(&json, r#"{"schemaVersion":4,"id":"meeting","endedAtUtc":"2026-12-01T10:00:00Z","retainedAudioSources":[]}"#).unwrap();
        assert!(Notebook::open(path).unwrap().audio.is_empty());
    }

    #[test]
    fn legacy_slide_without_stored_hash_projects_with_a_bounded_image_snapshot() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path();
        let slide_id = "00000000-0000-0000-0000-000000000022";
        let file_name = "00000000000000000000000000000022.jpg";
        std::fs::create_dir_all(path.join("notebook/slides")).unwrap();
        std::fs::write(path.join("transcript.jsonl"), "").unwrap();
        std::fs::write(
            path.join("session.json"),
            r#"{"schemaVersion":4,"id":"meeting","endedAtUtc":"2026-12-01T10:00:00Z"}"#,
        )
        .unwrap();
        std::fs::write(
            path.join("notebook/notebook.json"),
            format!(
                r#"{{"schemaVersion":1,"notes":"","entries":[],"slides":[{{"id":"{slide_id}","elapsedMs":300,"provider":"screen","pinned":false,"fileName":"{file_name}"}}],"drafts":[]}}"#
            ),
        )
        .unwrap();
        let image = path.join("notebook/slides").join(file_name);
        std::fs::write(&image, b"legacy image bytes").unwrap();

        let projected = Notebook::open(path).unwrap();
        assert_eq!(projected.slides.len(), 1);
        assert_eq!(projected.slides[0].id, slide_id);
        assert_eq!(
            projected.slides[0].sha256,
            crate::annotations::slide_snapshot_hash(&image).unwrap()
        );
        assert!(
            Notebook::save_slide_text(
                path,
                &projected.slides[0],
                "Recognized legacy slide text",
                false,
            )
            .unwrap()
        );
        let annotations = Notebook::read_annotations(path).unwrap();
        assert_eq!(
            annotations.slides[0].ocr_text.as_deref(),
            Some("Recognized legacy slide text")
        );
        assert_eq!(annotations.slides[0].sha256, projected.slides[0].sha256);
    }

    #[test]
    fn discover_lists_complete_sessions_and_skips_broken_or_staged_entries() {
        let root = tempfile::tempdir().unwrap();
        let sessions = root.path().join("sessions");
        fs::create_dir(&sessions).unwrap();
        for (dir, body, meta) in [
            (
                "older",
                r#"{"schemaVersion":4,"id":"old","startedAtUtc":"2026-01-01T10:00:00Z","endedAtUtc":"2026-01-01T11:00:00Z"}"#,
                r#"{"title":"Earlier","archived":true}"#,
            ),
            (
                "newer",
                r#"{"schemaVersion":4,"id":"new","startedAtUtc":"2026-12-01T10:00:00Z","endedAtUtc":"2026-12-01T11:00:00Z"}"#,
                r#"{"title":"Later","tags":["planning"],"participants":[{"id":"p1","name":"","side":"Remote","clusterKey":"Remote:0"}]}"#,
            ),
            ("unfinished", r#"{"schemaVersion":4,"id":"running"}"#, "{}"),
            (
                "future",
                r#"{"schemaVersion":5,"id":"future","endedAtUtc":"2026-12-01T11:00:00Z"}"#,
                "{}",
            ),
            ("corrupt", "{", "{}"),
            (
                ".staging",
                r#"{"schemaVersion":4,"id":"staged","endedAtUtc":"2026-12-01T11:00:00Z"}"#,
                "{}",
            ),
        ] {
            let folder = sessions.join(dir);
            fs::create_dir(&folder).unwrap();
            fs::write(folder.join("session.json"), body).unwrap();
            fs::write(folder.join("meta.json"), meta).unwrap();
        }
        let books = Notebook::discover(root.path()).unwrap();
        assert_eq!(books.len(), 2);
        assert_eq!(books[0].title, "Later");
        assert_eq!(books[1].title, "Earlier");
        assert!(books[1].archived);
        assert_eq!(books[0].tags, ["planning"]);
        assert_eq!(books[0].unassigned_speakers, 1);
        assert_eq!(books[0].path, sessions.join("newer"));
        assert_eq!(
            books[0].started_at_utc.as_deref(),
            Some("2026-12-01T10:00:00Z")
        );
    }

    #[test]
    fn opens_active_version_with_human_edits_and_notebook_notes() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path();
        let version = path.join("versions/v2-review");
        fs::create_dir_all(&version).unwrap();
        fs::create_dir(path.join("notebook")).unwrap();
        fs::write(path.join("session.json"), r#"{"schemaVersion":4,"id":"meeting","endedAtUtc":"2026-12-01T10:00:00Z","activeVersion":"v2-review","backend":"cpu","versions":[{"id":"v2-review","backend":"vulkan"}]}"#).unwrap();
        fs::write(path.join("meta.json"), r#"{"title":"Meeting","participants":[{"id":"speaker","name":"Maëlle","side":"Local"}]}"#).unwrap();
        fs::write(
            path.join("notebook/notebook.json"),
            r#"{"notes":"Suivi mardi"}"#,
        )
        .unwrap();
        fs::write(
            version.join("transcript.jsonl"),
            r#"{"seq":1,"source":"Local","startMs":1000,"text":"unstyled"}"#,
        )
        .unwrap();
        fs::write(version.join("edits.json"), r#"{"corrections":{"1":{"text":"Confirmé"}},"insertions":{"i1":{"text":"Bonjour","startMs":1000,"speakerParticipantId":"speaker"}}}"#).unwrap();
        let notebook = Notebook::open(path).unwrap();
        assert_eq!(notebook.title, "Meeting");
        assert_eq!(notebook.active_version, "v2-review");
        assert_eq!(notebook.backend, "vulkan");
        assert_eq!(notebook.notes, "Suivi mardi");
        assert_eq!(notebook.transcript[0].text, "Bonjour");
        assert_eq!(notebook.transcript[1].text, "Confirmé");
        assert_eq!(notebook.transcript[1].label, "Maëlle");
        assert_eq!(notebook.versions, ["v1", "v2-review"]);
        fs::write(
            path.join("transcript.jsonl"),
            r#"{"seq":2,"source":"Remote","startMs":5,"text":"Original"}"#,
        )
        .unwrap();
        let original = Notebook::open_version(path, "v1").unwrap();
        assert_eq!(original.transcript[0].text, "Original");
        assert_eq!(original.backend, "cpu");
        assert!(Notebook::open_version(path, "../other").is_err());
    }

    #[test]
    fn collection_spellings_project_without_rewriting_speech_and_explicit_edits_win() {
        let root = tempfile::tempdir().unwrap();
        let session = root.path().join("sessions/meeting");
        fs::create_dir_all(&session).unwrap();
        let collection = root.path().join("matters/case");
        fs::create_dir_all(&collection).unwrap();
        fs::write(collection.join("matter.json"), r#"{"schemaVersion":2,"id":"case","name":"Case","vocabulary":{"corrections":{"Borealis":"Boréalys"}}}"#).unwrap();
        fs::write(session.join("session.json"), r#"{"schemaVersion":4,"id":"meeting","endedAtUtc":"2026-12-01T10:00:20Z","activeVersion":"v1"}"#).unwrap();
        fs::write(
            session.join("meta.json"),
            r#"{"schemaVersion":2,"title":"Meeting","matterIds":["case"]}"#,
        )
        .unwrap();
        let raw = r#"{"seq":1,"kind":"segment","source":"Local","startMs":10,"endMs":50,"text":"Borealis arrive."}"#;
        fs::write(session.join("transcript.jsonl"), raw).unwrap();
        let notebook = Notebook::open(&session).unwrap();
        assert_eq!(notebook.transcript[0].text, "Boréalys arrive.");
        assert_eq!(
            notebook.transcript[0].original_text.as_deref(),
            Some("Borealis arrive.")
        );
        assert_eq!(
            fs::read_to_string(session.join("transcript.jsonl")).unwrap(),
            raw
        );

        fs::write(
            session.join("edits.json"),
            r#"{"schemaVersion":2,"corrections":{"1":{"text":"Borealis arrive."}}}"#,
        )
        .unwrap();
        let edited = Notebook::open(&session).unwrap();
        assert_eq!(edited.transcript[0].text, "Borealis arrive.");
    }

    #[test]
    fn notes_preserve_unknown_fields_and_reject_stale_edits() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path();
        fs::write(
            path.join("session.json"),
            r#"{"schemaVersion":4,"id":"meeting","endedAtUtc":"2026-12-01T10:00:00Z"}"#,
        )
        .unwrap();
        fs::create_dir(path.join("notebook")).unwrap();
        let file = path.join("notebook/notebook.json");
        fs::write(&file, r#"{"schemaVersion":1,"notes":"first","entries":[{"text":"a"}],"slides":[],"drafts":[],"future":{"keep":true}}"#).unwrap();
        Notebook::save_notes(path, "first", "new").unwrap();
        let result: serde_json::Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
        assert_eq!(result["future"]["keep"], true);
        assert_eq!(result["entries"][0]["text"], "a");
        assert_eq!(result["notes"], "new");
        assert_eq!(
            Notebook::save_notes(path, "first", "stale")
                .unwrap_err()
                .kind(),
            io::ErrorKind::WouldBlock
        );
        assert_eq!(
            Notebook::save_notes(path, "new", &"🙂".repeat(50_001))
                .unwrap_err()
                .kind(),
            io::ErrorKind::InvalidInput
        );
    }

    #[test]
    fn formatting_only_note_saves_preserve_plain_projection_and_compare_formatting() {
        use crate::{NoteInlineStyle, NoteSpan, RichNotes};
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path();
        fs::write(
            path.join("session.json"),
            r#"{"schemaVersion":4,"id":"meeting","endedAtUtc":"2026-12-01T10:00:00Z"}"#,
        )
        .unwrap();
        fs::write(path.join("transcript.jsonl"), "").unwrap();
        fs::create_dir(path.join("notebook")).unwrap();
        let file = path.join("notebook/notebook.json");
        fs::write(&file, r##"{"schemaVersion":1,"notes":"# literal **text**","entries":[],"slides":[],"drafts":[]}"##).unwrap();
        let rich = RichNotes {
            spans: vec![NoteSpan {
                start: 0,
                end: 9,
                style: NoteInlineStyle::Bold,
            }],
            ..RichNotes::default()
        };
        Notebook::save_rich_notes(
            path,
            "# literal **text**",
            None,
            "# literal **text**",
            Some(&rich),
        )
        .unwrap();
        let saved: serde_json::Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
        assert_eq!(saved["notes"], "# literal **text**");
        assert_eq!(saved["notesRich"]["spans"][0]["start"], 0);
        let reopened = Notebook::open(path).unwrap();
        assert_eq!(reopened.notes, "# literal **text**");
        assert_eq!(reopened.notes_rich.as_ref(), Some(&rich));
        assert_eq!(
            Notebook::save_rich_notes(path, "# literal **text**", None, "# literal **text**", None)
                .unwrap_err()
                .kind(),
            io::ErrorKind::WouldBlock
        );
        Notebook::save_rich_notes(
            path,
            "# literal **text**",
            Some(&rich),
            "# literal **text**",
            Some(&rich),
        )
        .unwrap();
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&fs::read(&file).unwrap()).unwrap()["notes"],
            "# literal **text**"
        );
    }

    #[test]
    fn export_creates_new_file_without_overwriting() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path();
        fs::write(
            path.join("session.json"),
            r#"{"schemaVersion":4,"id":"meeting","endedAtUtc":"2026-12-01T10:00:00Z"}"#,
        )
        .unwrap();
        fs::write(
            path.join("transcript.jsonl"),
            r#"{"seq":1,"source":"Remote","startMs":1200,"text":"Bonjour"}"#,
        )
        .unwrap();
        let book = Notebook::open(path).unwrap();
        let export = path.join("transcript-export.md");
        book.export(&export, ExportFormat::Markdown).unwrap();
        let content = fs::read_to_string(&export).unwrap();
        assert!(content.contains("[00:00:01] Them: Bonjour"));
        assert_eq!(
            book.export(&export, ExportFormat::Text).unwrap_err().kind(),
            io::ErrorKind::AlreadyExists
        );
    }
}
