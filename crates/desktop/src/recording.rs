use super::{
    OpenedFolder, Reader,
    assistant_queue::Waiting,
    button,
    model_guide::{ModelGuide, fastflowlm_configuration, whisper_configuration},
    notebook_extras::moment_action,
    open_folder,
    preferences::{Preferences, RuntimeFiles},
    recording_indicator::microphone_button,
    runtime_setup::AssistantTask,
    speech_engines::{Engine, SpeechEngines, describe_backend},
    text_entry::{TextEntry, multiline::MultilineTextInput},
    timestamp,
    workspace::{MediaIcon, media_action},
};
use crate::appearance::{Language, colors, language};
use gpui::{
    AnyElement, ClipboardItem, Context, Entity, FontWeight, PathPromptOptions, Role, Task, div,
    prelude::*,
};
use sonafolio_assistant::recap::{DraftRequest, RecapTemplate};
use sonafolio_notebook::{
    MomentKind, Notebook,
    matters::{self, MatterIndexEntry},
};
use sonafolio_recorder::retranscribe::{Progress as TranscriptProgress, ProgressPhase};
use sonafolio_recorder::{
    AudioRetention, CaptionSnapshot, CaptionStatus, ImportOptions, MicrophoneInventory, Phase,
    Recording, RecordingOptions, RemoteAudio, RemoteChange, RemoteTarget,
    import_media_with_options, microphones,
};
use sonafolio_speech::{
    Configuration, Runtime,
    catalog::{Family, ModelChoice},
    has_coreml_encoder,
    managed_runtime::Compute,
};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

mod import_details;
mod meeting_audio;
mod notepad;
pub(crate) use meeting_audio::AudioPreference;
use meeting_audio::{AppChoices, AutomaticRoute, MeetingAudio, ResolvedAudio};

pub(super) fn fallback_library(opened: Option<PathBuf>) -> Option<PathBuf> {
    std::env::var_os("SONAFOLIO_RECORDINGS")
        .map(PathBuf::from)
        .or(opened)
        .or_else(|| {
            std::env::var_os(if cfg!(target_os = "windows") {
                "USERPROFILE"
            } else {
                "HOME"
            })
            .map(|home| sonafolio_notebook::default_library(&PathBuf::from(home)))
        })
}

fn synchronized_folder_provider(path: &std::path::Path) -> Option<&'static str> {
    let mut file_provider = false;
    let mut mobile_documents = false;
    for part in path.iter() {
        let name = part.to_string_lossy().to_ascii_lowercase();
        if mobile_documents && name == "com~apple~clouddocs" {
            return Some("iCloud Drive");
        }
        mobile_documents = name == "mobile documents";
        for (prefix, provider) in [
            ("onedrive", "OneDrive"),
            ("dropbox", "Dropbox"),
            ("google drive", "Google Drive"),
            ("googledrive", "Google Drive"),
            ("icloud drive", "iCloud Drive"),
            ("icloud", "iCloud Drive"),
        ] {
            if name.strip_prefix(prefix).is_some_and(|suffix| {
                suffix.is_empty()
                    || suffix.starts_with(" -")
                    || (file_provider && suffix.starts_with('-'))
            }) {
                return Some(provider);
            }
        }
        if name == "cloudstorage" {
            file_provider = true;
        }
    }
    None
}

#[cfg(test)]
#[test]
fn warns_for_known_windows_and_macos_synchronized_paths() {
    use std::path::Path;
    assert_eq!(
        synchronized_folder_provider(Path::new("/Users/A/OneDrive - Work/Notes")),
        Some("OneDrive")
    );
    assert_eq!(
        synchronized_folder_provider(Path::new(
            "/Users/A/Library/CloudStorage/GoogleDrive-account/My Drive"
        )),
        Some("Google Drive")
    );
    assert_eq!(
        synchronized_folder_provider(Path::new("/Archives/GoogleDrive-old")),
        None
    );
    assert_eq!(
        synchronized_folder_provider(Path::new(
            "/Users/A/Library/Mobile Documents/com~apple~CloudDocs/Notes"
        )),
        Some("iCloud Drive")
    );
}

pub(super) fn recording_folder_warning(
    path: &std::path::Path,
    locale: crate::appearance::Language,
) -> Option<String> {
    let provider = synchronized_folder_provider(path)?;
    Some(locale.message(
        "this-folder-can-sync-recordings-through-choose",
        &[("provider", (provider).to_string())],
    ))
}

fn cohere_device(preference: Compute) -> Option<&'static str> {
    match preference {
        Compute::Automatic => Some("auto"),
        Compute::Cpu => Some("cpu"),
        Compute::Metal => Some("metal"),
        Compute::Vulkan => Some("vulkan"),
        _ => None,
    }
}

// Jobs remain registered through notebook publication, even after the
// worker has been handed to the background executor for joining.
#[derive(Default)]
struct PendingSave {
    title: String,
    worker: Option<Recording>,
    cancelled: bool,
}

#[derive(Default)]
pub(super) struct RecordingPanel {
    pub visible: bool,
    starting: bool,
    stopping: bool,
    saving: BTreeMap<String, PendingSave>,
    latest_session: Option<String>,
    keep_workspace: bool,
    setup_options: bool,
    saved_recording: Option<PathBuf>,
    pub(crate) pending_event: Option<String>,
    pending_calendar_series_id: Option<String>,
    pub(super) library: Option<PathBuf>,
    title_input: Option<Entity<TextEntry>>,
    collection_choices: Vec<MatterIndexEntry>,
    collection_menu: bool,
    matter_ids: Vec<String>,
    microphone: Option<String>,
    microphone_disabled: bool,
    microphone_inventory: Option<MicrophoneInventory>,
    scanning_microphones: bool,
    microphone_error: Option<String>,
    live_captions: bool,
    pub(super) live_speaker_labels: crate::live_speakers::LiveSpeakerMode,
    meeting_audio: MeetingAudio,
    default_meeting_audio: AudioPreference,
    last_recording_audio: Option<AudioPreference>,
    accepted_system_audio: bool,
    quick_start: bool,
    automatic_route: Option<AutomaticRoute>,
    playback_scan: Option<Task<()>>,
    today_scan: Option<Task<()>>,
    today_route: Option<AutomaticRoute>,
    app_scan: Option<Task<()>>,
    choosing_process: Option<AudioPreference>,
    retry_playback_audio_only: Option<bool>,
    saved_setup: Option<RecordingDraft>,
    audio_change: Option<Task<()>>,
    confirm_system_audio: Option<AudioSwitch>,
    reported_remote: Option<RemoteAudio>,
    browser_companion: bool,
    show_legacy_pairing: bool,
    process_choices: Option<AppChoices>,
    executable: Option<PathBuf>,
    pub(super) model: Option<PathBuf>,
    pub(super) model_guide: ModelGuide,
    pub(super) engines: SpeechEngines,
    pub(super) active: Option<Recording>,
    pub(super) deferred: bool,
    transcription_cancelled: bool,
    pub(super) teams_slides: crate::teams_slides::TeamsSlidesPanel,
    pub(super) speaker_cues: crate::live_speakers::SpeakerCuePanel,
    pub(super) microphone_change: Option<Task<()>>,
    moment_text: Option<Entity<MultilineTextInput>>,
    more_markers: bool,
    notepad: Option<notepad::CapturePad>,
    setup: AudioSetup,
    import_file: Option<PathBuf>,
    import_details: Option<import_details::ImportDetails>,
    split_channels: bool,
    audio_retention: AudioRetention,
    job_cancel: Option<Arc<AtomicBool>>,
    transcript_progress: Option<TranscriptActivity>,
    pub(super) refine_after_recording: bool,
    automatic_refinement: BTreeMap<PathBuf, RefinementJob>,
    pub(crate) automatic_recaps: std::collections::BTreeSet<(PathBuf, String)>,
}

type TranscriptActivity = Arc<Mutex<Option<TranscriptProgress>>>;

struct RefinementJob {
    activity: TranscriptActivity,
    handle: super::assistant_queue::JobHandle,
}

fn update_transcript_activity(activity: &TranscriptActivity, progress: TranscriptProgress) {
    *activity.lock().unwrap_or_else(|error| error.into_inner()) = Some(progress);
}

fn transcript_activity(activity: &TranscriptActivity) -> Option<TranscriptProgress> {
    *activity.lock().unwrap_or_else(|error| error.into_inner())
}

fn render_transcript_progress(
    activity: &TranscriptActivity,
    pending: &'static str,
    cx: &Context<Reader>,
) -> gpui::Div {
    let locale = language(cx);
    let progress = transcript_activity(activity);
    let message = match progress.map(|progress| progress.phase) {
        None => pending,
        Some(ProgressPhase::Preparing) => locale.text("preparing-retained-audio"),
        Some(ProgressPhase::Transcribing) => locale.text("transcribing-retained-audio"),
        Some(ProgressPhase::Saving) => locale.text("saving-transcript-version"),
        Some(ProgressPhase::Complete) => locale.text("new-transcript-version-saved"),
    };
    let percent = progress.and_then(|progress| progress.percent);
    let palette = colors(cx);
    div()
        .flex()
        .flex_col()
        .gap_1()
        .child(
            div()
                .id("audio-job-progress")
                .role(Role::Status)
                .child(message),
        )
        .when_some(percent, |view, percent| {
            view.child(
                div()
                    .id("transcript-progress-percent")
                    .role(Role::Meter)
                    .aria_label(format!("{message} {percent}%"))
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .flex_1()
                            .h_2()
                            .rounded_full()
                            .bg(palette.selected)
                            .child(
                                div()
                                    .w(gpui::relative(f32::from(percent) / 100.))
                                    .h_full()
                                    .rounded_full()
                                    .bg(palette.accent),
                            ),
                    )
                    .child(format!("{percent}%")),
            )
        })
}

struct RecordingDraft {
    title: Entity<TextEntry>,
    audio: MeetingAudio,
    library: Option<PathBuf>,
    collections: Vec<String>,
    companion: bool,
}

struct AudioSwitch {
    selection: MeetingAudio,
    resolved: ResolvedAudio,
}

fn transcript_notice(
    result: &sonafolio_recorder::retranscribe::Retranscribed,
    locale: Language,
) -> Option<String> {
    let mut notice = if result.used_whisper_fallback {
        locale.text("cohere-used-whisper").to_owned()
    } else {
        String::new()
    };
    if let Some(warning) = &result.warning {
        if !notice.is_empty() {
            notice.push(' ');
        }
        notice.push_str(warning);
    }
    (!notice.is_empty()).then_some(notice)
}

fn refinement_input_error(
    error: &std::io::Error,
) -> Option<sonafolio_recorder::retranscribe::RefinementInputError> {
    error
        .get_ref()?
        .downcast_ref::<sonafolio_recorder::retranscribe::RefinementInputError>()
        .copied()
}

fn refinement_input_notice(error: &std::io::Error, locale: Language) -> Option<String> {
    use sonafolio_recorder::retranscribe::RefinementInputError;
    let key = match refinement_input_error(error)? {
        RefinementInputError::MissingTrack(_) => "refinement-missing-audio",
        RefinementInputError::InvalidVersions => "refinement-invalid-history",
        RefinementInputError::InvalidSources => "refinement-invalid-sources",
    };
    Some(locale.text(key).into())
}

fn clear_invalid_refinement_marker(
    path: &Path,
    error: &std::io::Error,
    locale: Language,
) -> Option<String> {
    let notice = refinement_input_notice(error, locale)?;
    let _ = sonafolio_recorder::retranscribe::clear_automatic_refinement_pending(path);
    Some(notice)
}

// A content validation failure will recur on reopen with the same input.
// Preserve the current transcript and let the user choose a manual retry.
fn retry_refinement_on_reopen(error: &sonafolio_assistant::SummaryError) -> bool {
    !matches!(error, sonafolio_assistant::SummaryError::Io(error)
        if error.kind() == std::io::ErrorKind::InvalidData || refinement_input_error(error).is_some())
}

fn quick_scope_allowed(target: RemoteTarget, accepted_system_audio: bool) -> bool {
    target != RemoteTarget::System || accepted_system_audio
}

#[cfg(test)]
mod quick_start_tests {
    use super::*;

    #[test]
    fn cohere_respects_automatic_and_explicit_cpu_or_gpu_preferences() {
        assert_eq!(cohere_device(Compute::Automatic), Some("auto"));
        assert_eq!(cohere_device(Compute::Cpu), Some("cpu"));
        assert_eq!(cohere_device(Compute::Metal), Some("metal"));
        assert_eq!(cohere_device(Compute::Vulkan), Some("vulkan"));
        assert_eq!(cohere_device(Compute::FastFlowLmNpu), None);
    }

    #[test]
    fn invalid_final_text_does_not_trigger_an_endless_retry() {
        use std::io::{Error, ErrorKind};
        for (kind, retry) in [(ErrorKind::InvalidData, false), (ErrorKind::TimedOut, true)] {
            let error = sonafolio_assistant::SummaryError::Io(Error::from(kind));
            assert_eq!(retry_refinement_on_reopen(&error), retry);
        }
    }

    #[test]
    fn refinement_input_warnings_are_localized_and_other_io_errors_still_retry() {
        use sonafolio_recorder::retranscribe::RefinementInputError;
        use std::io::{Error, ErrorKind};
        for (cause, kind, expected_en, expected_fr) in [
            (
                RefinementInputError::MissingTrack("Remote"),
                ErrorKind::NotFound,
                "A saved audio track is missing.",
                "Une piste audio enregistrée est introuvable.",
            ),
            (
                RefinementInputError::InvalidVersions,
                ErrorKind::InvalidData,
                "The transcript history is invalid.",
                "L’historique des transcriptions est invalide.",
            ),
            (
                RefinementInputError::InvalidSources,
                ErrorKind::InvalidData,
                "The saved audio track list is invalid.",
                "La liste des pistes audio enregistrées est invalide.",
            ),
        ] {
            let error = Error::new(kind, cause);
            assert_eq!(refinement_input_error(&error), Some(cause));
            assert!(
                refinement_input_notice(&error, Language::ENGLISH)
                    .unwrap()
                    .starts_with(expected_en)
            );
            assert!(
                refinement_input_notice(&error, Language::FRENCH)
                    .unwrap()
                    .starts_with(expected_fr)
            );
            assert!(!retry_refinement_on_reopen(
                &sonafolio_assistant::SummaryError::Io(error)
            ));
        }
        for kind in [
            ErrorKind::NotFound,
            ErrorKind::PermissionDenied,
            ErrorKind::TimedOut,
        ] {
            let error = Error::from(kind);
            assert!(refinement_input_notice(&error, Language::ENGLISH).is_none());
            assert!(retry_refinement_on_reopen(
                &sonafolio_assistant::SummaryError::Io(error)
            ));
        }
    }

    #[test]
    fn only_known_invalid_refinement_inputs_clear_the_pending_marker() {
        use sonafolio_recorder::retranscribe::{
            RefinementInputError, automatic_refinement_pending, mark_automatic_refinement_pending,
        };
        use std::io::{Error, ErrorKind};
        let root = tempfile::tempdir().unwrap();
        mark_automatic_refinement_pending(root.path()).unwrap();
        let temporary_error = Error::from(ErrorKind::NotFound);
        assert!(
            clear_invalid_refinement_marker(root.path(), &temporary_error, Language::FRENCH)
                .is_none()
        );
        assert!(automatic_refinement_pending(root.path()));
        let error = Error::new(
            ErrorKind::NotFound,
            RefinementInputError::MissingTrack("Remote"),
        );
        assert!(
            clear_invalid_refinement_marker(root.path(), &error, Language::FRENCH)
                .unwrap()
                .contains("transcription")
        );
        assert!(!automatic_refinement_pending(root.path()));
        mark_automatic_refinement_pending(root.path()).unwrap();
        let error = Error::new(ErrorKind::InvalidData, RefinementInputError::InvalidSources);
        assert!(
            clear_invalid_refinement_marker(root.path(), &error, Language::FRENCH)
                .unwrap()
                .contains("pistes audio")
        );
        assert!(!automatic_refinement_pending(root.path()));
    }

    #[test]
    fn pending_saves_do_not_own_the_capture_slot_or_replace_a_later_meeting() {
        let mut panel = RecordingPanel {
            latest_session: Some("one".into()),
            ..Default::default()
        };
        panel.saving.insert("one".into(), PendingSave::default());
        assert!(panel.saving_recordings());
        assert!(!panel.busy_with_audio());
        assert!(matches!(
            panel.assistant_wait(),
            Some(Waiting::SavingRecording)
        ));
        panel.visible = true;
        assert!(panel.is_configuring());
        assert!(!panel.current_completion("one"));
        panel.visible = false;
        panel.starting = true;
        assert!(!panel.current_completion("one"));
        panel.starting = false;
        panel.latest_session = Some("two".into());
        panel.saving.insert("two".into(), PendingSave::default());
        panel.saving.remove("two");
        assert!(panel.current_completion("two"));
        assert!(!panel.current_completion("one"));
        assert!(panel.saving_session("one"));
        panel.saving.remove("one");
        assert!(!panel.saving_recordings());
        assert!(panel.assistant_wait().is_none());
    }

    #[test]
    fn quick_start_requires_previous_system_audio_acceptance() {
        assert!(!quick_scope_allowed(RemoteTarget::System, false));
        assert!(quick_scope_allowed(RemoteTarget::System, true));
        assert!(quick_scope_allowed(RemoteTarget::Process(42), false));
        assert!(quick_scope_allowed(RemoteTarget::Browser, false));
        assert!(quick_scope_allowed(RemoteTarget::None, false));
    }
}

#[derive(Default)]
enum AudioSetup {
    #[default]
    Record,
    Import,
    Retranscribe(PathBuf),
}

#[derive(Clone, Copy)]
enum Pick {
    Library,
    Audio,
}

pub(super) fn render_audio_preference(
    id: &'static str,
    current: AudioPreference,
    select: impl Fn(&mut Reader, AudioPreference, &mut Context<Reader>) + Clone + 'static,
    cx: &mut Context<Reader>,
) -> impl IntoElement {
    let locale = language(cx);
    div()
        .flex()
        .flex_col()
        .gap_2()
        .child(locale.text("default-meeting-audio"))
        .child(render_audio_choices(id, Some(current), select, cx))
        .when_some(current.disclosure(locale), |panel, disclosure| {
            panel.child(audio_source_status(
                "default-meeting-audio-disclosure",
                disclosure.to_owned(),
            ))
        })
}

pub(super) fn render_audio_choices(
    id: &'static str,
    current: Option<AudioPreference>,
    select: impl Fn(&mut Reader, AudioPreference, &mut Context<Reader>) + Clone + 'static,
    cx: &mut Context<Reader>,
) -> crate::controls::Select<AudioPreference> {
    let locale = language(cx);
    crate::controls::select(
        id,
        locale.text("recording-source"),
        current,
        AudioPreference::ALL
            .into_iter()
            .map(|choice| {
                let enabled = choice.supports_platform();
                let label = if enabled {
                    choice.label(locale).into()
                } else {
                    locale
                        .message(
                            "unavailable-on-this-device",
                            &[("value1", (choice.label(locale)).to_string())],
                        )
                        .into()
                };
                (choice, label, enabled)
            })
            .collect(),
        None,
        select,
        cx,
    )
}

fn audio_source_status(id: &'static str, source: String) -> AnyElement {
    div()
        .id(id)
        .role(Role::Status)
        .aria_label(source.clone())
        .text_sm()
        .child(source)
        .into_any_element()
}

impl RecordingPanel {
    pub fn from_preferences(preferences: &Preferences) -> Self {
        let active = preferences.speech.clone();
        let model_guide = ModelGuide::from_preferences(preferences, active.model.as_deref());
        let compute = preferences
            .speech_compute
            .unwrap_or(if preferences.cpu_only {
                Compute::Cpu
            } else {
                Compute::Automatic
            });
        let legacy = preferences.audio_preference_version == 0;
        let migrated_microphone =
            legacy && preferences.recording_audio == Some(AudioPreference::Microphone);
        let review_new_scope = migrated_microphone
            || (legacy
                && matches!(
                    preferences.recording_audio,
                    None | Some(AudioPreference::Automatic)
                ));
        Self {
            library: preferences.recording_library.clone(),
            microphone: preferences.microphone_id.clone(),
            live_captions: preferences.live_captions.unwrap_or(true),
            live_speaker_labels: preferences.live_speaker_labels,
            audio_retention: preferences.audio_retention,
            refine_after_recording: preferences.refine_after_recording.unwrap_or(true),
            default_meeting_audio: if migrated_microphone {
                AudioPreference::Automatic
            } else {
                preferences
                    .recording_audio
                    .unwrap_or(if preferences.prefer_browser_audio {
                        AudioPreference::Browser
                    } else {
                        AudioPreference::Automatic
                    })
            },
            last_recording_audio: preferences
                .last_recording_audio
                .filter(|_| !review_new_scope),
            accepted_system_audio: !review_new_scope && preferences.accepted_system_audio,
            quick_start: false,
            executable: active.executable,
            model: active.model,
            model_guide,
            engines: SpeechEngines::from_preference(compute),
            ..Self::default()
        }
    }

    pub fn save_to(&self, preferences: &mut Preferences) {
        preferences.recording_library = self.library.clone();
        preferences.microphone_id = self.microphone.clone();
        preferences.live_captions = Some(self.live_captions);
        preferences.live_speaker_labels = self.live_speaker_labels;
        preferences.audio_preference_version = 1;
        preferences.recording_audio = Some(self.default_meeting_audio);
        preferences.last_recording_audio = self.last_recording_audio;
        preferences.accepted_system_audio = self.accepted_system_audio;
        preferences.prefer_browser_audio = self.default_meeting_audio == AudioPreference::Browser;
        preferences.audio_retention = self.audio_retention;
        preferences.refine_after_recording = Some(self.refine_after_recording);
        let active = RuntimeFiles {
            executable: self.executable.clone(),
            model: self.model.clone(),
        };
        preferences.speech = active;
        preferences.cpu_only = self.engines.preference == Compute::Cpu;
        preferences.speech_compute = Some(self.engines.preference);
        self.model_guide.save_to(preferences);
    }

    pub fn custom_whisper(&self) -> Option<&Path> {
        self.executable.as_deref()
    }

    pub fn model_runtime(&self) -> Compute {
        self.resolve_whisper()
            .map_or(Compute::Cpu, |engine| engine.backend)
    }

    fn resolve_whisper(&self) -> Option<Engine> {
        self.engines.resolve(self.custom_whisper())
    }

    pub fn calibration_engines(&self) -> Vec<Engine> {
        self.engines.calibration_engines(self.custom_whisper())
    }

    fn needs_live_transcription(&self) -> bool {
        matches!(&self.setup, AudioSetup::Record)
            && (self.live_captions || self.audio_retention == AudioRetention::TranscriptOnly)
    }

    pub fn audio_retention(&self) -> AudioRetention {
        self.audio_retention
    }

    fn render_retention_summary(&self, is_import: bool, cx: &Context<Reader>) -> impl IntoElement {
        let locale = language(cx);
        let choice = match self.audio_retention {
            AudioRetention::Flac => locale.text("flac-lossless-compressed-audio"),
            AudioRetention::Wav => locale.text("wav-lossless-larger-files"),
            AudioRetention::TranscriptOnly => {
                locale.text("transcript-only-no-saved-playback-audio")
            }
        };
        let label = locale.message(
            "new-recordings-and-imports",
            &[("choice", (choice).to_string())],
        );
        div()
            .id("capture-audio-retention-summary")
            .role(Role::Status)
            .aria_label(label.clone())
            .text_sm()
            .child(label)
            .when(
                is_import && self.audio_retention == AudioRetention::TranscriptOnly,
                |element| {
                    element.child(
                        div()
                            .text_sm()
                            .child(locale.text("the-imported-source-file-is-kept-unchanged")),
                    )
                },
            )
    }

    pub fn is_configuring(&self) -> bool {
        self.visible
            && !self.starting
            && !self.stopping
            && self.active.is_none()
            && (matches!(self.setup, AudioSetup::Record) || !self.downloading_tools())
    }

    pub fn downloading_tools(&self) -> bool {
        self.model_guide.downloading() || self.engines.installing()
    }

    pub(super) fn busy_with_audio(&self) -> bool {
        self.active.is_some() || self.starting || self.stopping
    }

    pub(super) fn saving_recordings(&self) -> bool {
        !self.saving.is_empty()
    }

    pub(super) fn saving_session(&self, id: &str) -> bool {
        self.saving.contains_key(id)
    }

    fn current_completion(&self, id: &str) -> bool {
        self.latest_session.as_deref() == Some(id) && !self.busy_with_audio() && !self.visible
    }

    pub(super) fn assistant_wait(&self) -> Option<Waiting> {
        if self.stopping || self.saving_recordings() {
            Some(Waiting::SavingRecording)
        } else {
            self.busy_with_audio().then_some(Waiting::Recording)
        }
    }

    pub(super) fn live_recording(&self) -> bool {
        matches!(&self.setup, AudioSetup::Record) && self.busy_with_audio()
    }

    pub(super) fn next_audio_choice(&self) -> AudioPreference {
        self.saved_setup
            .as_ref()
            .map_or(self.default_meeting_audio, |draft| {
                draft.audio.picker_choice()
            })
    }

    pub(super) fn recording_page(&self) -> bool {
        self.visible && matches!(self.setup, AudioSetup::Record)
    }

    pub(super) fn has_recording_controls(&self) -> bool {
        !self.stopping
            && self.active.as_ref().is_some_and(|recording| {
                !recording.is_finished()
                    && matches!(recording.progress().phase, Phase::Recording | Phase::Paused)
            })
    }

    pub(super) fn microphone_for_meeting_reminder(&self) -> Option<bool> {
        let recording = self.active.as_ref()?;
        if self.stopping || self.microphone_change.is_some() || recording.is_finished() {
            return None;
        }
        let progress = recording.progress();
        (progress.phase == Phase::Recording
            && progress.microphone_included
            && !progress.microphone_mute_pending
            && !progress.microphone_device_muted)
            .then_some(progress.microphone_muted)
    }

    pub fn render_microphone(&self, reader: &Reader, cx: &mut Context<Reader>) -> impl IntoElement {
        let locale = language(cx);
        let inventory = self.microphone_inventory.as_ref();
        let default = locale.text("system-default");
        let system_default = inventory
            .and_then(|devices| devices.default.as_ref())
            .map_or_else(
                || default.to_owned(),
                |device| format!("{default}, {}", device.name),
            );
        let mut options = vec![(None, system_default.into(), true)];
        if let Some(inventory) = inventory {
            options.extend(inventory.microphones.iter().map(|device| {
                (
                    Some(device.id.clone()),
                    device.display_name.clone().into(),
                    true,
                )
            }));
        }
        let mut panel = div()
            .flex()
            .flex_col()
            .gap_2()
            .child(locale.text("playback-microphone"))
            .child(crate::controls::select(
                "choose-microphone",
                "Microphone",
                Some(self.microphone.clone()),
                options,
                Some(Reader::refresh_microphones),
                Reader::set_microphone,
                cx,
            ));
        let mut choices = crate::controls::action_row().child(reader.microphone_test_action(cx));
        if self.scanning_microphones {
            choices = choices.child(
                div()
                    .id("microphone-search")
                    .role(Role::Status)
                    .child(locale.text("looking-for-microphones")),
            );
        } else {
            choices = choices.child(button(
                "microphone-refresh",
                locale.text("refresh-microphones").into(),
                Reader::refresh_microphones,
                cx,
            ));
            if let Some(error) = &self.microphone_error {
                choices = choices.child(
                    div()
                        .id("microphone-inventory-error")
                        .role(Role::Status)
                        .child(locale.message(
                            "could-not-list-microphones",
                            &[("error", (error).to_string())],
                        )),
                );
            } else if inventory.is_some_and(|devices| devices.microphones.is_empty()) {
                choices = choices.child(
                    div()
                        .id("microphone-inventory-empty")
                        .role(Role::Status)
                        .child(locale.text("no-microphone-found")),
                );
            } else if let Some(id) = &self.microphone
                && inventory.is_some_and(|devices| {
                    !devices.microphones.iter().any(|device| &device.id == id)
                })
            {
                choices = choices.child(
                    div()
                        .id("microphone-inventory-missing")
                        .role(Role::Status)
                        .child(locale.text("saved-microphone-unavailable-recording-will-use-the")),
                );
            }
        }
        panel = panel.child(choices);
        panel.children(reader.microphone_test_details(cx))
    }

    pub fn live_caption_option(&self, cx: &mut Context<Reader>) -> impl IntoElement {
        let locale = language(cx);
        crate::controls::switch(
            "toggle-live-captions",
            locale.text("live-captions"),
            self.live_captions,
            |reader, _, cx| reader.toggle_live_captions(cx),
            cx,
        )
    }

    fn render_collection_picker(&self, cx: &mut Context<Reader>) -> impl IntoElement {
        let t = language(cx);
        let count = self.matter_ids.len();
        let label = if count == 0 {
            t.text("choose-collections").to_owned()
        } else {
            t.message("collections-selected", &[("count", (count).to_string())])
        };
        let mut panel = div().flex().flex_col().gap_2().child(button(
            "capture-collections",
            label,
            |reader, cx| {
                reader.recording.collection_menu = !reader.recording.collection_menu;
                cx.notify();
            },
            cx,
        ));
        if self.collection_menu {
            let mut list = div()
                .id("capture-collection-list")
                .flex()
                .flex_col()
                .gap_2()
                .max_h(gpui::px(165.))
                .overflow_y_scroll();
            for (index, collection) in self.collection_choices.iter().enumerate() {
                let id = collection.id.clone();
                list = list.child(crate::controls::checkbox(
                    ("capture-collection-choice", index),
                    collection.name.clone(),
                    self.matter_ids.contains(&id),
                    move |reader, cx| reader.toggle_recording_collection(&id, cx),
                    cx,
                ));
            }
            panel = panel.child(list);
        }
        panel
    }

    pub(super) fn speech_configuration(
        &self,
        locale: Language,
    ) -> Result<Option<Configuration>, String> {
        self.configuration_for(locale, self.needs_live_transcription())
    }
    fn cohere_configuration(&self, live: bool) -> Option<Configuration> {
        let device = cohere_device(self.engines.preference)?;
        let (library, model) = self.model_guide.cohere_installed(live)?;
        let language = self.model_guide.language_code();
        // Keep an eligible NPU ahead of Cohere only when Automatic is selected.
        if self.engines.preference == Compute::Automatic
            && self.model_guide.stage_choice(live) == ModelChoice::Automatic
            && self
                .model_guide
                .calibrated_configuration(live)
                .is_some_and(|(config, engine)| {
                    matches!(
                        config.runtime,
                        Runtime::FastFlowLmWhisper { .. }
                            | Runtime::WhisperOpenVino {
                                device: sonafolio_speech::OpenVinoDevice::Npu
                            }
                            | Runtime::WhisperCppCoreMl
                    ) && self.configuration_available(&config, engine.as_ref())
                })
        {
            return None;
        }
        let turbo = self.model_guide.turbo_fallback()?;
        let engine = self.engines.resolve_for_model(
            self.custom_whisper(),
            &turbo,
            language.as_deref(),
            false,
            |engine| self.model_guide.allows_engine(&turbo, engine, live),
        )?;
        let mut fallback = whisper_configuration(&engine, turbo, language.clone());
        self.set_speech_fallbacks(&mut fallback, &engine, live);
        Some(Configuration {
            executable: std::env::current_exe().ok()?,
            model,
            language,
            prompt: None,
            timeout: fallback.timeout,
            fallbacks: vec![],
            runtime: Runtime::Cohere {
                library,
                device: device.into(),
                nano: live,
                fallback: Box::new(fallback),
            },
        })
    }

    pub(super) fn configuration_for(
        &self,
        locale: Language,
        live: bool,
    ) -> Result<Option<Configuration>, String> {
        if self.model_guide.stage_choice(live) == ModelChoice::AudioOnly {
            return Ok(None);
        }
        if (live || matches!(self.setup, AudioSetup::Retranscribe(_)))
            && let Some(config) = self.cohere_configuration(live)
        {
            return Ok(Some(config));
        }
        if let Some((mut configuration, engine)) = self.model_guide.calibrated_configuration(live)
            && self.configuration_available(&configuration, engine.as_ref())
        {
            if let Some(engine) = engine.as_ref() {
                self.set_speech_fallbacks(&mut configuration, engine, live);
            }
            return Ok(Some(configuration));
        }
        if self.engines.preference == Compute::FastFlowLmNpu
            && matches!(
                self.model_guide.stage_choice(live),
                ModelChoice::Automatic | ModelChoice::Family(Family::Turbo)
            )
            && let Some(engine) = self
                .resolve_whisper()
                .filter(|engine| engine.backend == Compute::FastFlowLmNpu)
            && let Some(directory) = self.engines.fastflowlm_model_directory()
        {
            let mut configuration = fastflowlm_configuration(
                &engine,
                directory,
                self.model_guide.turbo_fallback(),
                self.model_guide.language_code(),
            );
            self.set_speech_fallbacks(&mut configuration, &engine, live);
            return Ok(Some(configuration));
        }
        let (model, family) = self
            .model_guide
            .model_file(self.model.as_deref(), locale, live)?;
        let allowed = |engine: &Engine| {
            self.engines.preference != Compute::Automatic
                || self.model_guide.allows_engine(&model, engine, live)
        };
        let engine = self
            .engines
            .resolve_for_model(
                self.custom_whisper(),
                &model,
                self.model_guide.language_code().as_deref(),
                family == Some(Family::Turbo),
                allowed,
            )
            .ok_or_else(|| {
                locale
                    .text("choose-a-transcription-engine-before-proceeding")
                    .to_owned()
            })?;
        if engine.backend == Compute::CoreMl && !has_coreml_encoder(&model) {
            return Err(locale
                .text("download-the-matching-core-ml-encoder-for")
                .into());
        }
        if matches!(engine.backend, Compute::OpenVinoNpu | Compute::OpenVinoGpu)
            && !sonafolio_speech::openvino::model_is_installed(&model)
        {
            return Err(locale
                .text("download-the-matching-openvino-base-or-small")
                .into());
        }
        let mut configuration = if engine.backend == Compute::FastFlowLmNpu {
            let directory = self.engines.fastflowlm_model_directory().ok_or_else(|| {
                locale
                    .text("choose-a-transcription-engine-before-proceeding")
                    .to_owned()
            })?;
            fastflowlm_configuration(
                &engine,
                directory,
                Some(model),
                self.model_guide.language_code(),
            )
        } else {
            whisper_configuration(&engine, model, self.model_guide.language_code())
        };
        self.set_speech_fallbacks(&mut configuration, &engine, live);
        Ok(Some(configuration))
    }

    fn set_speech_fallbacks(&self, configuration: &mut Configuration, engine: &Engine, live: bool) {
        let model = match &configuration.runtime {
            Runtime::FastFlowLmWhisper { fallback_model } => fallback_model.as_deref(),
            _ => Some(configuration.model.as_path()),
        };
        configuration.fallbacks = self.engines.fallbacks(engine, |fallback| {
            model.is_none_or(|model| self.model_guide.allows_engine(model, fallback, live))
        });
    }

    fn configuration_available(
        &self,
        configuration: &Configuration,
        engine: Option<&Engine>,
    ) -> bool {
        if !configuration.executable.is_file() {
            return false;
        }
        if engine.is_some_and(|engine| {
            configuration.executable != engine.path
                || !(self.engines.engine_is_active(engine)
                    || self.resolve_whisper().is_some_and(|active| {
                        active.path == engine.path && active.backend == engine.backend
                    }))
        }) {
            return false;
        }
        let required_backend = match &configuration.runtime {
            sonafolio_speech::Runtime::WhisperCppCoreMl => Some(Compute::CoreMl),
            sonafolio_speech::Runtime::FastFlowLmWhisper { .. } => Some(Compute::FastFlowLmNpu),
            sonafolio_speech::Runtime::WhisperOpenVino { device } => Some(match device {
                sonafolio_speech::openvino::OpenVinoDevice::Npu => Compute::OpenVinoNpu,
                sonafolio_speech::openvino::OpenVinoDevice::Gpu => Compute::OpenVinoGpu,
            }),
            _ => None,
        };
        if required_backend
            .is_some_and(|backend| !engine.is_some_and(|engine| engine.backend == backend))
        {
            return false;
        }
        let model_available = match &configuration.runtime {
            sonafolio_speech::Runtime::FastFlowLmWhisper { .. } => self
                .engines
                .fastflowlm_model_directory()
                .is_some_and(|directory| configuration.model == directory && directory.is_dir()),
            _ => configuration.model.is_file(),
        };
        if !model_available {
            return false;
        }
        match &configuration.runtime {
            sonafolio_speech::Runtime::WhisperCppCoreMl => {
                sonafolio_speech::has_coreml_encoder(&configuration.model)
            }
            sonafolio_speech::Runtime::WhisperOpenVino { .. } => {
                sonafolio_speech::openvino::model_is_installed(&configuration.model)
            }
            _ => true,
        }
    }

    fn refinement_speech_configuration(&self, locale: Language) -> Option<Configuration> {
        if let Some(config) = self.cohere_configuration(false) {
            return Some(config);
        }
        if self.model_guide.final_choice != ModelChoice::Automatic {
            return self.configuration_for(locale, false).ok().flatten();
        }
        let Some((mut configuration, engine)) = self.model_guide.refinement_configuration() else {
            // The same weights can still decode a complete recording with more context.
            return self.configuration_for(locale, false).ok().flatten();
        };
        if !self.configuration_available(&configuration, engine.as_ref()) {
            return None;
        }
        if let Some(engine) = engine.as_ref() {
            self.set_speech_fallbacks(&mut configuration, engine, false);
        }
        Some(configuration)
    }

    pub(super) fn selected_microphone_id(&self) -> Option<String> {
        self.microphone.clone()
    }

    pub(super) fn default_meeting_audio(&self) -> AudioPreference {
        self.default_meeting_audio
    }

    pub(super) fn set_default_meeting_audio(&mut self, preference: AudioPreference) {
        let previous = self.default_meeting_audio;
        self.default_meeting_audio = preference;
        if let Some(draft) = &mut self.saved_setup
            && draft.audio.preference() == Some(previous)
        {
            draft.audio = MeetingAudio::Preferred(preference);
            if preference == AudioPreference::Browser {
                draft.companion = true;
            }
        }
    }

    pub(super) fn set_today_audio(&mut self, preference: AudioPreference) {
        self.set_default_meeting_audio(preference);
        if let Some(draft) = &mut self.saved_setup {
            draft.audio = MeetingAudio::Preferred(preference);
            draft.companion |= preference == AudioPreference::Browser;
        }
    }

    fn render_meeting_audio_picker(
        &self,
        live: bool,
        cx: &mut Context<Reader>,
    ) -> impl IntoElement {
        let locale = language(cx);
        let preference = self
            .choosing_process
            .unwrap_or_else(|| self.meeting_audio.picker_choice());
        let palette = colors(cx);
        let mut panel = div()
            .flex()
            .flex_col()
            .gap_2()
            .when(!live, |panel| {
                panel.child(
                    div()
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(locale.text("recording-source")),
                )
            })
            .child(render_audio_choices(
                "capture-source",
                Some(preference),
                Reader::choose_meeting_audio,
                cx,
            ))
            .when_some(
                preference.disclosure(locale).filter(|_| !live),
                |panel, text| panel.child(div().text_sm().text_color(palette.muted).child(text)),
            );
        if !live && preference == AudioPreference::Automatic {
            if let Some(route) = self.automatic_route {
                panel = panel.child(audio_source_status(
                    "capture-automatic-preview",
                    route.description(locale).into(),
                ));
            }
            if self.automatic_route == Some(AutomaticRoute::Unavailable)
                || self.retry_playback_audio_only.is_some()
            {
                panel = panel.child(
                    crate::controls::action_row()
                        .child(button(
                            "capture-retry-playback",
                            locale.text("retry-playback").into(),
                            |r, c| {
                                if let Some(audio_only) = r.recording.retry_playback_audio_only {
                                    r.start_recording_with_audio_only(audio_only, c);
                                } else {
                                    r.choose_meeting_audio(AudioPreference::Automatic, c);
                                }
                            },
                            cx,
                        ))
                        .child(button(
                            "capture-mic-once",
                            locale.text("use-microphone-only-for-this-meeting").into(),
                            |r, c| r.choose_meeting_audio(AudioPreference::Microphone, c),
                            cx,
                        )),
                );
            }
        }
        if preference.needs_process() && preference.supports_platform() {
            let mut apps = div().flex().flex_col().gap_2();
            if let Some(choice) = self.meeting_audio.process() {
                apps = apps.child(audio_source_status(
                    "capture-selected-app",
                    locale.message("selected", &[("value1", (choice.name).to_string())]),
                ));
            }
            if self.app_scan.is_none() {
                apps = apps.child(button(
                    "capture-refresh-apps",
                    locale.text("refresh-list").into(),
                    move |r, c| r.scan_audio_processes(preference, c),
                    cx,
                ));
            }
            if self.app_scan.is_some() {
                apps = apps.child(audio_source_status(
                    "capture-app-scan",
                    locale.text("checking-playback-apps").into(),
                ));
            }
            if let Some(choices) = &self.process_choices {
                if choices.playback_unavailable {
                    apps = apps.child(audio_source_status(
                        "capture-app-scan-unavailable",
                        locale
                            .text("playback-apps-could-not-be-checked-running")
                            .into(),
                    ));
                } else if choices.isolated.is_empty() && choices.shared.is_empty() {
                    apps = apps.child(div().text_sm().child(
                        if choices.teams_search && cfg!(windows) {
                            locale.text("no-visible-teams-window-found-open-teams")
                        } else {
                            locale.text("start-playing-audio-in-the-app-you")
                        },
                    ));
                }
                if !choices.isolated.is_empty() {
                    let options = choices
                        .isolated
                        .iter()
                        .map(|choice| {
                            let process = &choice.process;
                            let label = format!(
                                "{}{}, {} {}",
                                process.name,
                                choice
                                    .window_title()
                                    .map_or_else(String::new, |title| format!(", {title}")),
                                locale.text("process"),
                                process.pid,
                            );
                            (process.pid, label.into(), true)
                        })
                        .collect();
                    apps = apps.child(crate::controls::select(
                        "capture-app",
                        locale.text("playback-app"),
                        self.meeting_audio.process().map(|process| process.pid),
                        options,
                        None,
                        Reader::choose_capture_app,
                        cx,
                    ));
                }
                if !choices.shared.is_empty() {
                    let names = choices
                        .shared
                        .iter()
                        .copied()
                        .collect::<Vec<_>>()
                        .join(", ");
                    apps = apps.child(audio_source_status(
                        "capture-shared-apps",
                        locale.message(
                            "shared-playback-choose-system-audio-to-capture",
                            &[("names", (names).to_string())],
                        ),
                    ));
                }
            }
            panel = panel.child(apps);
        }
        panel
    }

    fn set_meeting_audio(&mut self, audio: MeetingAudio) {
        if audio.preference() == Some(AudioPreference::Browser) {
            self.browser_companion = true;
        }
        self.meeting_audio = audio;
        self.choosing_process = None;
        self.retry_playback_audio_only = None;
        self.automatic_route = None;
        self.playback_scan = None;
        self.app_scan = None;
        self.process_choices = None;
    }

    fn render_live_audio_switch(&self, cx: &mut Context<Reader>) -> impl IntoElement {
        let locale = language(cx);
        let panel = div()
            .flex()
            .flex_col()
            .gap_2()
            .child(self.render_meeting_audio_picker(true, cx));
        if self.audio_change.is_some() {
            return panel.child(audio_source_status(
                "capture-switching-audio",
                locale.text("changing-meeting-audio").into(),
            ));
        }
        if self.confirm_system_audio.is_some() {
            let warning = locale.text("system-audio-can-include-other-apps-and");
            return panel
                .child(
                    div()
                        .id("capture-system-audio-confirmation")
                        .role(Role::Alert)
                        .aria_label(warning)
                        .child(warning),
                )
                .child(
                    crate::controls::action_row()
                        .child(button(
                            "capture-confirm-system-audio",
                            locale.text("use-system-audio").into(),
                            Reader::confirm_switch_to_system_audio,
                            cx,
                        ))
                        .child(button(
                            "capture-cancel-system-audio",
                            locale.text("cancel").into(),
                            Reader::cancel_switch_to_system_audio,
                            cx,
                        )),
                );
        }
        panel
    }

    pub fn render(
        &self,
        reader: &Reader,
        wide: bool,
        cx: &mut Context<Reader>,
    ) -> impl IntoElement {
        let setup = &reader.local_setup;
        let meeting_mute = &reader.meeting_mute;
        let locale = language(cx);
        let heading = match &self.setup {
            AudioSetup::Record => locale.text("record-a-meeting"),
            AudioSetup::Import => locale.text("import-an-audio-or-video-recording"),
            AudioSetup::Retranscribe(_) => locale.text("re-transcribe-retained-audio"),
        };
        let title = crate::workspace::heading("capture-title", heading);
        let mut panel = div()
            .id("recording-panel")
            .min_h_0()
            .flex_1()
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .gap_3()
            .when(self.active.is_none(), |s| s.child(title));
        if self.model_guide.downloading() && !matches!(self.setup, AudioSetup::Record) {
            return panel.child(self.model_guide.render_download(cx));
        }
        if self.engines.installing() && !matches!(self.setup, AudioSetup::Record) {
            return panel.child(self.engines.render_install_status(cx));
        }
        if setup.installing() && !matches!(self.setup, AudioSetup::Record) {
            return panel.child(setup.render_transfer(cx));
        }
        if let Some(recording) = &self.active {
            let progress = recording.progress();
            let captions = recording.captions();
            let label_status = self.speaker_cues.live_label_status(&progress).or_else(|| {
                progress
                    .live_speakers_enabled
                    .then_some("live-labels-provisional")
            });
            let transcript_only = recording.audio_retention() == AudioRetention::TranscriptOnly;
            let phase = if self.stopping
                && matches!(progress.phase, Phase::Recording | Phase::Paused)
            {
                locale.text("stopping-capture")
            } else {
                match progress.phase {
                    Phase::Recording => locale.text("recording-recording"),
                    Phase::Paused => locale.text("paused"),
                    Phase::Finalizing if transcript_only => locale.text("saving-the-transcript"),
                    Phase::Finalizing => locale.text("saving-audio"),
                    Phase::Transcribing => locale.text("transcribing-locally"),
                }
            };
            let elapsed = progress.elapsed.as_millis().min(u128::from(u64::MAX)) as u64;
            let palette = colors(cx);
            let name = self
                .title_input
                .as_ref()
                .map(|t| t.read(cx).value().trim())
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| locale.text("meeting-notebook"));
            let top = div()
                .flex()
                .flex_wrap()
                .justify_between()
                .gap_2()
                .items_center()
                .child(
                    crate::workspace::heading("live-meeting-title", name)
                        .min_w_0()
                        .flex_1()
                        .truncate(),
                )
                .child(button(
                    "capture-open-notebooks",
                    if reader.notebook.is_some() {
                        locale.text("back-to-notebook")
                    } else {
                        locale.text("browse-notebooks")
                    }
                    .into(),
                    Reader::browse_during_recording,
                    cx,
                ));
            let mut console = div()
                .flex_shrink_0()
                .flex()
                .flex_wrap()
                .justify_between()
                .items_center()
                .gap_2()
                .pt_2()
                .border_t_1()
                .border_color(palette.border);
            let clock = div()
                .flex()
                .items_center()
                .gap_2()
                .text_sm()
                .child(div().size(gpui::px(9.)).rounded_full().bg(
                    if progress.phase != Phase::Recording || self.stopping {
                        palette.muted
                    } else {
                        palette.recording
                    },
                ))
                .child(
                    div()
                        .id("capture-phase")
                        .role(Role::Status)
                        .aria_label(phase)
                        .child(phase),
                )
                .child(
                    div()
                        .id("capture-elapsed")
                        .role(Role::Timer)
                        .child(timestamp(elapsed)),
                );
            let mut buttons = div().flex().flex_wrap().items_center().gap_3();
            if !self.stopping && matches!(progress.phase, Phase::Recording | Phase::Paused) {
                let paused = progress.phase == Phase::Paused;
                if !progress.microphone_included {
                    buttons = buttons.child(
                        div()
                            .id("capture-meeting-only")
                            .role(Role::Status)
                            .child(locale.text("recording-meeting-audio-only")),
                    );
                } else if progress.microphone_mute_pending {
                    let pending = if progress.microphone_muted {
                        locale.text("opening-microphone")
                    } else {
                        locale.text("muting-microphone")
                    };
                    buttons = buttons.child(
                        div()
                            .id("capture-mic-pending")
                            .role(Role::Status)
                            .aria_label(pending)
                            .child(pending),
                    );
                } else {
                    buttons = buttons.child(media_action(
                        "capture-mute-mic",
                        crate::menus::shortcut_label(
                            microphone_button(progress.microphone_muted, locale),
                            "Shift+M",
                        ),
                        MediaIcon::microphone(progress.microphone_muted),
                        Reader::toggle_recording_microphone,
                        cx,
                    ));
                }
                buttons = buttons
                    .child(media_action(
                        "capture-pause",
                        locale.text(if paused { "resume" } else { "pause" }),
                        MediaIcon::playback(!paused),
                        Reader::pause_or_resume,
                        cx,
                    ))
                    .child(media_action(
                        "capture-stop",
                        locale.text("stop-and-save"),
                        MediaIcon::Stop,
                        Reader::stop_recording,
                        cx,
                    ));
            } else if progress.phase == Phase::Transcribing {
                buttons = buttons.child(button(
                    "capture-cancel-text",
                    locale.text("skip-remaining-transcription").into(),
                    Reader::cancel_recording_transcription,
                    cx,
                ));
            }
            console = console.child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap_2()
                    .items_center()
                    .justify_between()
                    .child(clock)
                    .child(buttons),
            );
            if matches!(progress.phase, Phase::Recording | Phase::Paused) && !self.stopping {
                let mut meters = div().flex().flex_wrap().gap_4();
                if progress.microphone_included {
                    meters = meters.child(audio_meter(
                        "mic-level",
                        if progress.microphone_muted {
                            locale.text("microphone-muted")
                        } else {
                            "Microphone"
                        },
                        if progress.phase == Phase::Paused {
                            0
                        } else {
                            progress.levels.microphone
                        },
                        cx,
                    ));
                }
                if let Some(level) = progress.levels.meeting {
                    meters = meters.child(audio_meter(
                        "meeting-level",
                        locale.text("meeting-audio"),
                        if progress.phase == Phase::Paused {
                            0
                        } else {
                            level
                        },
                        cx,
                    ));
                }
                console = console.child(meters);
            }
            if matches!(progress.phase, Phase::Recording | Phase::Paused) {
                let source = meeting_audio::source_name(
                    &progress.remote,
                    self.automatic_route.as_ref(),
                    locale,
                );
                console = console.child(audio_source_status(
                    "capture-active-source",
                    locale.message("active-audio", &[("source", (source).to_string())]),
                ));
                if let Some(pending) = &progress.remote_on_resume {
                    let source =
                        meeting_audio::source_name(pending, self.automatic_route.as_ref(), locale);
                    panel = panel.child(audio_source_status(
                        "capture-source-on-resume",
                        locale.message("on-resume", &[("source", (source).to_string())]),
                    ));
                }
                console = console.child(
                    crate::controls::action_row()
                        .child(
                            button(
                                "recording-tools",
                                locale
                                    .text(if reader.live_options {
                                        "hide-recording-options"
                                    } else {
                                        "recording-options"
                                    })
                                    .into(),
                                |r, c| {
                                    r.live_options = !r.live_options;
                                    c.notify()
                                },
                                cx,
                            )
                            .aria_expanded(reader.live_options),
                        )
                        .when(captions.is_some(), |bar| {
                            bar.child(
                                button(
                                    "live-transcript-toggle",
                                    locale.text("workspace-transcript").into(),
                                    |r, c| {
                                        r.live_text = !r.live_text;
                                        c.notify()
                                    },
                                    cx,
                                )
                                .aria_expanded(reader.live_text),
                            )
                        }),
                );
                if reader.live_options && !self.stopping {
                    panel = panel.child(self.render_live_audio_switch(cx));
                }
            }
            if !self.stopping
                && progress.phase == Phase::Recording
                && reader.live_options
                && let Some(code) = recording.pairing_code()
            {
                panel = panel.child(
                    button(
                        "capture-legacy-pairing",
                        locale.text("pair-an-older-extension").into(),
                        |reader, cx| {
                            reader.recording.show_legacy_pairing =
                                !reader.recording.show_legacy_pairing;
                            cx.notify();
                        },
                        cx,
                    )
                    .aria_expanded(self.show_legacy_pairing),
                );
                if self.show_legacy_pairing {
                    let pairing_label = format!("{}, {code}", locale.text("chrome-pairing-code"));
                    panel = panel.child(
                        div()
                            .flex()
                            .gap_3()
                            .items_center()
                            .child(
                                div()
                                    .id("capture-pairing-code")
                                    .role(Role::Label)
                                    .aria_value(pairing_label.clone())
                                    .child(pairing_label),
                            )
                            .child(button(
                                "capture-copy-code",
                                locale.text("copy-code").into(),
                                Reader::copy_pairing_code,
                                cx,
                            )),
                    );
                }
            }
            let mut note_actions = None;
            let mut marker_editor = None;
            if !self.stopping
                && matches!(progress.phase, Phase::Recording | Phase::Paused)
                && let Some(input) = &self.moment_text
            {
                let quick_marks = div()
                    .flex()
                    .flex_wrap()
                    .gap_2()
                    .items_center()
                    .when(
                        self.notepad
                            .as_ref()
                            .is_some_and(|pad| !pad.text_to_mark(cx).is_empty()),
                        |row| {
                            row.child(button(
                                "capture-mark-note",
                                locale.text("mark-text-as-decision").into(),
                                Reader::mark_note_decision,
                                cx,
                            ))
                        },
                    )
                    .child(button(
                        "capture-more-markers",
                        if self.more_markers {
                            locale.text("hide-other-markers")
                        } else {
                            locale.text("add-a-moment")
                        }
                        .into(),
                        |reader, cx| {
                            reader.recording.more_markers = !reader.recording.more_markers;
                            cx.notify();
                        },
                        cx,
                    ));
                note_actions = Some(quick_marks.into_any_element());
                if self.more_markers {
                    let mut moments = div().flex().flex_wrap().gap_2().items_center();
                    for (index, kind) in [
                        MomentKind::Bookmark,
                        MomentKind::Decision,
                        MomentKind::Action,
                        MomentKind::Question,
                    ]
                    .into_iter()
                    .enumerate()
                    {
                        moments = moments.child(button(
                            ("capture-mark-moment", index),
                            moment_action(kind, locale).into(),
                            move |reader, cx| reader.mark_recording_moment(kind, cx),
                            cx,
                        ));
                    }
                    marker_editor = Some(
                        div()
                            .flex()
                            .flex_col()
                            .gap_2()
                            .child(input.clone())
                            .child(moments)
                            .into_any_element(),
                    );
                }
            }
            if let Some(notice) = progress.notice {
                panel = panel.child(div().id("capture-notice").role(Role::Status).child(notice));
            }
            if progress.low_disk_space {
                let warning = locale.text("low-disk-space-the-rest-of-this");
                panel = panel.child(
                    div()
                        .id("capture-low-disk-space")
                        .role(Role::Status)
                        .aria_label(warning)
                        .text_color(colors(cx).warning)
                        .child(warning),
                );
            }
            let health = progress.capture_health;
            let microphone = if health.microphone_stalled {
                Some((
                    Role::Alert,
                    locale.text("microphone-audio-stopped-arriving-check-the-selected"),
                ))
            } else if !progress.microphone_included
                || progress.microphone_muted
                || progress.microphone_device_muted
            {
                None
            } else if health.microphone_silent {
                Some((
                    Role::Status,
                    locale.text("the-microphone-has-been-quiet-for-15"),
                ))
            } else {
                health.microphone_near_zero.then(|| {
                    (
                        Role::Status,
                        locale.text("microphone-level-is-near-zero-check-the"),
                    )
                })
            };
            let meeting = if health.meeting_stalled {
                Some((
                    Role::Alert,
                    locale.text("meeting-audio-stopped-arriving-check-the-selected"),
                ))
            } else if health.meeting_silent {
                Some((
                    Role::Status,
                    locale.text("meeting-audio-has-been-quiet-for-15"),
                ))
            } else {
                health.meeting_near_zero.then(|| {
                    (
                        Role::Status,
                        locale.text("meeting-audio-level-is-near-zero-check"),
                    )
                })
            };
            for (id, warning) in [
                ("capture-microphone-health", microphone),
                ("capture-meeting-health", meeting),
            ] {
                if let Some((role, label)) = warning {
                    panel = panel.child(
                        div()
                            .id(id)
                            .role(role)
                            .aria_label(label)
                            .text_color(colors(cx).warning)
                            .child(label),
                    );
                }
            }
            if let Some(name) = progress.speaker_hint.as_ref().filter(|_| !self.stopping) {
                let cue = crate::speakers::meeting_speaker_cue(name, locale);
                panel = panel.child(
                    div()
                        .id("capture-speaker-hint")
                        .role(Role::Status)
                        .aria_label(cue.clone())
                        .text_sm()
                        .child(cue),
                );
            }
            if recording.transcript_only_is_incomplete() {
                let notice = locale.text("transcription-missed-some-speech-sonafolio-will-save");
                panel = panel.child(
                    div()
                        .id("capture-transcript-incomplete")
                        .role(Role::Status)
                        .aria_label(notice)
                        .child(notice),
                );
            }
            if progress.microphone_included
                && progress.microphone_muted
                && matches!(progress.phase, Phase::Recording | Phase::Paused)
            {
                let muted = locale.text("your-microphone-is-muted-in-sonafolio");
                panel = panel.child(
                    div()
                        .id("capture-mic-muted")
                        .role(Role::Status)
                        .aria_label(muted)
                        .child(muted),
                );
            }
            if matches!(progress.phase, Phase::Recording | Phase::Paused) && !self.stopping {
                if progress.microphone_device_muted && !progress.microphone_muted {
                    let notice = locale.text("your-microphone-device-is-muted");
                    panel = panel.child(
                        div()
                            .id("capture-mic-device-muted")
                            .role(Role::Status)
                            .aria_label(notice)
                            .text_color(colors(cx).warning)
                            .child(notice),
                    );
                } else if !progress.microphone_mute_pending
                    && let Some(banner) = meeting_mute.render_banner(progress.microphone_muted, cx)
                {
                    panel = panel.child(banner);
                }
            }
            if progress.microphone_fell_back
                && let Some(actual) = progress.microphone.as_deref()
            {
                panel = panel.child(div().id("capture-mic-fallback").role(Role::Status).child(
                    locale.message(
                        "selected-microphone-unavailable-using",
                        &[("actual", (actual).to_string())],
                    ),
                ));
            }
            if !self.stopping
                && progress.phase == Phase::Recording
                && sonafolio_recorder::supports_teams_slides()
            {
                panel = panel.child(self.speaker_cues.render(
                    progress.native_speaker_problem,
                    progress.levels.meeting.is_some(),
                    progress.remembered_voices,
                    progress.live_speakers_enabled,
                    cx,
                ));
            }
            if !self.stopping && matches!(progress.phase, Phase::Recording | Phase::Paused) {
                panel = if let Some(pad) = self
                    .notepad
                    .as_ref()
                    .filter(|_| !reader.companion.edits_notes)
                {
                    panel.child(pad.render(note_actions, marker_editor, cx))
                } else {
                    panel.children(note_actions).children(marker_editor)
                };
            }
            if !self.stopping
                && progress.phase == Phase::Recording
                && sonafolio_recorder::supports_presentations()
            {
                panel = panel.child(self.teams_slides.render(cx));
            }
            if let Some(snapshot) = captions
                .as_ref()
                .filter(|s| matches!(s.status, CaptionStatus::Degraded))
            {
                let warning = locale.text(caption_warning(snapshot));
                console = console.child(
                    div()
                        .id("live-caption-warning")
                        .role(Role::Status)
                        .aria_label(warning)
                        .text_sm()
                        .text_color(palette.warning)
                        .child(warning),
                );
            }
            let mut work = div().flex().flex_1().min_h_0().gap_4();
            if reader.live_text
                && let Some(captions) = captions
            {
                let scroll = &reader.live_scroll;
                let following = scroll.max_offset().y + scroll.offset().y <= gpui::px(36.);
                if following {
                    scroll.scroll_to_bottom();
                }
                let drawer = div()
                    .id("live-drawer")
                    .track_scroll(scroll)
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .when_some(label_status, |d, key| {
                        d.child(div().text_sm().child(locale.text(key)))
                    })
                    .child(render_captions(
                        captions,
                        progress.phase,
                        &progress.live_speaker_spans,
                        progress
                            .live_speakers_enabled
                            .then(|| reader.local_identity.name.trim()),
                        cx,
                    ));
                let drawer = div()
                    .flex()
                    .flex_col()
                    .min_h_0()
                    .when(wide, |d| d.w(gpui::px(320.)).flex_shrink_0())
                    .when(!wide, |d| d.flex_1())
                    .child(drawer)
                    .when(!following, |d| {
                        d.child(button(
                            "jump-to-live",
                            locale.text("companion-live").into(),
                            |r, c| {
                                r.live_scroll.scroll_to_bottom();
                                c.notify()
                            },
                            cx,
                        ))
                    });
                work = work
                    .when(!wide, |d| d.flex_col())
                    .child(panel.min_w_0())
                    .child(drawer);
            } else {
                work = work.justify_center().child(panel.max_w(gpui::px(720.)));
            }
            return div()
                .id("live-recorder")
                .flex_1()
                .min_h_0()
                .flex()
                .flex_col()
                .gap_3()
                .child(top)
                .child(work)
                .child(console);
        }
        if self.stopping {
            return panel.child(
                div()
                    .id("capture-finishing")
                    .role(Role::Status)
                    .child(locale.text("opening-the-saved-recording")),
            );
        }
        if self.starting {
            let (message, cancel) = match &self.setup {
                AudioSetup::Record => (locale.text("opening-audio-devices"), None),
                AudioSetup::Import => (
                    locale.text("importing-audio-and-preparing-the-notebook"),
                    Some(locale.text("cancel-import")),
                ),
                AudioSetup::Retranscribe(_) => (
                    locale.text("transcribing-retained-audio"),
                    Some(locale.text("cancel-transcription")),
                ),
            };
            return panel
                .child(if let Some(activity) = &self.transcript_progress {
                    render_transcript_progress(activity, message, cx).into_any_element()
                } else {
                    div()
                        .id("audio-job-progress")
                        .role(Role::Status)
                        .child(message)
                        .into_any_element()
                })
                .when_some(cancel, |panel, label| {
                    panel.child(button(
                        "audio-job-cancel",
                        label.into(),
                        Reader::cancel_audio_job,
                        cx,
                    ))
                });
        }
        let is_recording = matches!(&self.setup, AudioSetup::Record);
        let is_import = matches!(&self.setup, AudioSetup::Import);
        if is_recording {
            let options = if self.setup_options {
                locale.text("hide-recording-options")
            } else {
                locale.text("recording-options")
            };
            panel = panel
                .children(self.title_input.clone())
                .children(self.render_title_suggestion(cx))
                .child(self.render_meeting_audio_picker(false, cx))
                .child(crate::controls::switch(
                    "capture-microphone-enabled",
                    locale.text("include-microphone-in-recording"),
                    !self.microphone_disabled,
                    |reader, enabled, cx| {
                        reader.recording.microphone_disabled = !enabled;
                        cx.notify();
                    },
                    cx,
                ))
                .when(
                    self.meeting_audio.preference() == Some(AudioPreference::Browser),
                    |s| s.children(reader.render_chrome_setup(cx)),
                )
                .children(self.model_guide.render_hardware_warning(
                    "recording-hardware-warning",
                    self.needs_live_transcription(),
                    cx,
                ))
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .gap_3()
                        .child(self.render_audio_setup_actions(cx))
                        .when(!reader.chrome_owns_recording(), |actions| {
                            actions.child(reader.companion_button(cx))
                        }),
                )
                .when_some(
                    self.notepad
                        .as_ref()
                        .filter(|_| !reader.companion.edits_notes),
                    |s, pad| s.child(pad.render(None, None, cx)),
                )
                .child(div().flex().child(button(
                    "capture-options",
                    options.into(),
                    Reader::toggle_capture_options,
                    cx,
                )));
            if !self.setup_options {
                return panel;
            }
            if sonafolio_recorder::supports_presentations() {
                panel = panel.child(self.teams_slides.render(cx));
            }
        }
        let library = self.library.as_ref().map_or_else(
            || locale.text("choose-a-save-folder").to_owned(),
            |path| path.display().to_string(),
        );
        panel = panel.when(is_recording || is_import, |panel| {
            panel
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_2()
                        .rounded_md()
                        .p_3()
                        .bg(colors(cx).surface)
                        .child(locale.text("save-recordings-to"))
                        .child(div().text_sm().child(library))
                        .when_some(
                            self.library
                                .as_deref()
                                .and_then(|path| recording_folder_warning(path, locale)),
                            |panel, warning| {
                                panel.child(
                                    div()
                                        .id("recording-folder-sync-warning")
                                        .role(Role::Status)
                                        .aria_label(warning.clone())
                                        .child(warning),
                                )
                            },
                        )
                        .child(button(
                            "capture-library",
                            locale.text("choose-local-folder").into(),
                            |reader, cx| reader.pick_capture_path(Pick::Library, cx),
                            cx,
                        )),
                )
                .child(self.render_retention_summary(is_import, cx))
                .when(is_recording, |panel| {
                    panel.child(div().text_sm().child(locale.text(
                        if self.needs_live_transcription() {
                            "live-needed"
                        } else {
                            "later-audio"
                        },
                    )))
                })
        });
        if (is_recording || is_import) && !self.collection_choices.is_empty() {
            panel = panel.child(self.render_collection_picker(cx));
        }
        if is_import {
            panel = panel.child(
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(button(
                        "import-wav-file",
                        filename(&self.import_file, locale.text("choose-media-file")),
                        |reader, cx| reader.pick_capture_path(Pick::Audio, cx),
                        cx,
                    ))
                    .when_some(
                        self.import_details
                            .as_ref()
                            .filter(|_| self.import_file.is_some()),
                        |panel, details| {
                            panel
                                .children(self.title_input.clone())
                                .child(details.date.clone())
                        },
                    )
                    .child(crate::controls::switch(
                        "import-split",
                        locale.text("use-separate-stereo-tracks"),
                        self.split_channels,
                        |r, checked, c| {
                            r.recording.split_channels = checked;
                            c.notify()
                        },
                        cx,
                    ))
                    .when(
                        self.import_file
                            .as_deref()
                            .is_some_and(|path| !wav_filename(path)),
                        |options| options.child(setup.render_media(cx)),
                    ),
            );
        } else if is_recording {
            panel = panel.child(self.render_microphone(reader, cx));
        } else {
            panel = panel.child(locale.text("the-new-transcript-will-appear-alongside-your"));
        }
        if is_recording {
            panel = panel.child(
                div().flex().flex_wrap().gap_3().child(button(
                    "capture-companion",
                    if self.browser_companion {
                        locale.text("chrome-companion-on")
                    } else {
                        locale.text("chrome-companion-off")
                    }
                    .into(),
                    Reader::toggle_browser_companion,
                    cx,
                )),
            );
        }
        let live = self.needs_live_transcription();
        let measured_engine = self
            .model_guide
            .calibrated_backend(live)
            .and_then(|backend| describe_backend(backend, locale));
        let show_engine_setup = measured_engine.is_none();
        panel = panel.child(
            div()
                .flex()
                .flex_col()
                .gap_2()
                .rounded_md()
                .p_3()
                .bg(colors(cx).surface)
                .child(locale.text("transcribe-locally"))
                .when(!is_recording, |panel| {
                    panel.children(self.model_guide.render_hardware_warning(
                        "recording-hardware-warning",
                        live,
                        cx,
                    ))
                })
                .child(self.model_guide.render(is_recording || is_import, live, cx))
                .when(
                    self.model_guide.stage_choice(live) != ModelChoice::AudioOnly,
                    |panel| {
                        panel
                            .when(is_recording, |panel| {
                                panel.child(self.live_caption_option(cx))
                            })
                            .when_some(measured_engine, |panel, engine| {
                                let note = locale
                                    .message("tested-engine", &[("engine", (engine).to_string())]);
                                panel.child(
                                    div()
                                        .id("capture-tested-engine")
                                        .role(Role::Note)
                                        .aria_label(note.clone())
                                        .text_sm()
                                        .child(note),
                                )
                            })
                            .when(show_engine_setup, |panel| {
                                panel.child(self.engines.render_setup(self.custom_whisper(), cx))
                            })
                            .child(div().flex().flex_wrap().gap_2().child(button(
                                "capture-engine-settings",
                                locale.text("engine-settings").into(),
                                Reader::show_settings,
                                cx,
                            )))
                    },
                ),
        );
        panel.when(!is_recording, |s| {
            s.child(self.render_audio_setup_actions(cx))
        })
    }

    fn render_title_suggestion(&self, cx: &mut Context<Reader>) -> Option<gpui::AnyElement> {
        let input = self.title_input.as_ref()?;
        if !input.read(cx).value().trim().is_empty() {
            return None;
        }
        let title = self.notepad.as_ref()?.suggested_title()?;
        let shown = notepad::abbreviated_title(&title);
        let label = language(cx).message("use-as-title", &[("shown", (shown).to_string())]);
        Some(
            button(
                "use-note-title",
                label,
                move |reader, cx| {
                    let current = reader
                        .recording
                        .notepad
                        .as_ref()
                        .and_then(|pad| pad.suggested_title());
                    if current.as_deref() == Some(title.as_str())
                        && let Some(input) = &reader.recording.title_input
                        && input.read(cx).value().trim().is_empty()
                    {
                        input.update(cx, |input, cx| input.set_value(&title, cx));
                        cx.notify();
                    }
                },
                cx,
            )
            .into_any_element(),
        )
    }

    fn render_audio_setup_actions(&self, cx: &mut Context<Reader>) -> impl IntoElement {
        let locale = language(cx);
        div()
            .flex()
            .gap_3()
            .flex_wrap()
            .map(|actions| {
                let speech_missing = matches!(self.setup, AudioSetup::Record)
                    && self.speech_configuration(locale).is_err();
                let pending_process = matches!(self.setup, AudioSetup::Record)
                    && self.meeting_audio.picker_choice().needs_process()
                    && self.meeting_audio.process().is_none();
                let missing_playback = matches!(self.setup, AudioSetup::Record)
                    && self.meeting_audio.preference() == Some(AudioPreference::Automatic)
                    && self.automatic_route == Some(AutomaticRoute::Unavailable);
                let missing_meeting_only_source = matches!(self.setup, AudioSetup::Record)
                    && self.microphone_disabled
                    && !self.browser_companion
                    && self.meeting_audio.preference() == Some(AudioPreference::Microphone);
                if missing_meeting_only_source {
                    actions.child(audio_source_status(
                        "capture-start-unavailable",
                        locale
                            .text("choose-a-meeting-audio-source-for-meeting-only-recording")
                            .into(),
                    ))
                } else if pending_process || missing_playback {
                    let message = if pending_process {
                        locale.text("choose-an-available-app-to-start-recording")
                    } else {
                        locale.text("connect-a-playback-device-or-select-another")
                    };
                    actions.child(audio_source_status(
                        "capture-start-unavailable",
                        message.into(),
                    ))
                } else if speech_missing {
                    let configure = locale.text("set-up-transcription").to_owned();
                    if self.audio_retention == AudioRetention::TranscriptOnly {
                        actions.child(crate::workspace::primary(
                            "capture-setup-speech",
                            configure,
                            Reader::review_device_setup,
                            cx,
                        ))
                    } else {
                        actions
                            .child(crate::workspace::primary(
                                "capture-audio-only-once",
                                locale.text("record-audio-now").into(),
                                Reader::start_recording,
                                cx,
                            ))
                            .child(button(
                                "capture-setup-speech",
                                configure,
                                Reader::review_device_setup,
                                cx,
                            ))
                    }
                } else {
                    let label = match &self.setup {
                        AudioSetup::Record => locale.text("start-recording"),
                        AudioSetup::Import => locale.text("import-recording"),
                        AudioSetup::Retranscribe(_) => locale.text("create-transcript-version"),
                    };
                    actions.child(crate::workspace::primary(
                        "capture-start",
                        label.into(),
                        Reader::start_recording,
                        cx,
                    ))
                }
            })
            .child(crate::back_button(
                "capture-cancel",
                locale.text("back").into(),
                Reader::hide_recording_setup,
                cx,
            ))
    }
}

fn filename(path: &Option<PathBuf>, fallback: &str) -> String {
    path.as_ref().and_then(|path| path.file_name()).map_or_else(
        || fallback.to_owned(),
        |name| name.to_string_lossy().into_owned(),
    )
}

fn audio_meter(
    id: &'static str,
    label: &'static str,
    level: u8,
    cx: &Context<Reader>,
) -> impl IntoElement {
    let palette = colors(cx);
    let mut waveform = div()
        .flex()
        .items_center()
        .gap(gpui::px(2.))
        .h(gpui::px(24.));
    if cx.reduce_motion() {
        return crate::recording_indicator::indicator_meter(id, label, level, cx)
            .into_any_element();
    }
    let visual_level = level.min(100);
    for weight in [3_u8, 5, 8, 6, 9, 7, 10, 6, 8, 5, 3, 6, 9, 7, 8, 5] {
        let height = 2.0 + f32::from(visual_level) * f32::from(weight) * 0.024;
        waveform = waveform.child(
            div()
                .w(gpui::px(3.))
                .h(gpui::px(height))
                .rounded_full()
                .bg(palette.accent),
        );
    }
    div()
        .id(id)
        .role(Role::Meter)
        .aria_label(format!("{label} {level}%"))
        .flex()
        .items_center()
        .gap_2()
        .child(div().text_sm().child(label))
        .child(waveform)
        .into_any_element()
}

fn caption_warning(snapshot: &CaptionSnapshot) -> &'static str {
    if snapshot.dropped_windows > 0 {
        "live-captions-fell-behind"
    } else if snapshot.captions.is_empty() && snapshot.last_error.is_some() {
        "captions-unavailable"
    } else {
        "caption-gaps"
    }
}

fn render_captions(
    snapshot: CaptionSnapshot,
    phase: Phase,
    spans: &[sonafolio_recorder::LiveSpeakerSpan],
    mic_name: Option<&str>,
    cx: &Context<Reader>,
) -> impl IntoElement {
    let locale = language(cx);
    let palette = colors(cx);
    let mut panel = div()
        .id("live-captions")
        .role(Role::Log)
        .flex()
        .flex_col()
        .gap_2()
        .p_3()
        .rounded_md()
        .bg(palette.surface)
        .child(
            div()
                .id("live-captions-heading")
                .role(Role::Heading)
                .aria_level(2)
                .font_weight(FontWeight::SEMIBOLD)
                .child(locale.text("live-captions")),
        );
    let status = match snapshot.status {
        CaptionStatus::Paused if phase == Phase::Paused => Some(locale.text("captions-paused")),
        CaptionStatus::Paused => None,
        CaptionStatus::Stopped => Some(locale.text("saving-the-transcript")),
        // Keep the warning in the transport strip even when this pane is closed.
        CaptionStatus::Degraded => None,
        CaptionStatus::Listening if snapshot.pending_windows > 0 => {
            Some(locale.text("transcribing-live-audio"))
        }
        CaptionStatus::Listening if snapshot.captions.is_empty() => {
            Some(locale.text("waiting-for-speech"))
        }
        CaptionStatus::Listening => None,
    };
    if let Some(status) = status {
        panel = panel.child(
            div()
                .id("live-caption-status")
                .role(Role::Status)
                .text_sm()
                .child(status),
        );
    }
    for caption in crate::companion::transcript::paragraphs(&snapshot.captions, spans, mic_name)
        .into_iter()
        .rev()
        .take(80)
        .rev()
    {
        panel = panel.child(caption.render_line(locale, false, cx));
    }
    panel
}

fn wav_filename(path: &std::path::Path) -> bool {
    path.extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("wav"))
}

pub(super) fn companion_source_label(
    progress: &sonafolio_recorder::Progress,
    locale: Language,
) -> String {
    meeting_audio::source_name(&progress.remote, None, locale)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum RecordingOrigin {
    Desktop,
    Chrome,
}

impl Reader {
    pub(super) fn render_chrome_pairing(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if self.recording.stopping {
            return None;
        }
        let request = self.recording.active.as_ref()?.chrome_pairing_request()?;
        let locale = language(cx);
        let mode = match request.mode.as_str() {
            "slides" => locale.text("presentation"),
            "audio-only" => locale.text("tab-audio"),
            _ => locale.text("presentation-and-tab-audio"),
        };
        let allow = request.id.clone();
        let deny = request.id;
        let url = request.url;
        let p = colors(cx);
        Some(
            div()
                .id("chrome-pairing-request")
                .flex_shrink_0()
                .flex()
                .flex_col()
                .gap_1()
                .p_3()
                .mb_2()
                .rounded_lg()
                .border_1()
                .border_color(p.accent)
                .bg(p.surface)
                .child(div().font_weight(FontWeight::SEMIBOLD).child(
                    locale.message("connect-this-chrome-tab", &[("mode", (mode).to_string())]),
                ))
                .child(
                    div()
                        .id("requested-meeting-url")
                        .role(Role::Status)
                        .aria_label(url.clone())
                        .text_sm()
                        .text_color(p.muted)
                        .truncate()
                        .child(url.clone())
                        .tooltip(move |_, cx| {
                            cx.new(|_| crate::workspace::Tooltip(url.clone())).into()
                        }),
                )
                .child(
                    crate::controls::action_row()
                        .child(crate::workspace::primary(
                            "chrome-approve",
                            locale.text("allow-this-tab").into(),
                            move |reader, cx| {
                                if let Some(recording) = &reader.recording.active {
                                    recording.decide_chrome_pairing(&allow, true);
                                }
                                cx.notify();
                            },
                            cx,
                        ))
                        .child(button(
                            "chrome-deny",
                            locale.text("decline").into(),
                            move |reader, cx| {
                                if let Some(recording) = &reader.recording.active {
                                    recording.decide_chrome_pairing(&deny, false);
                                }
                                cx.notify();
                            },
                            cx,
                        )),
                )
                .into_any_element(),
        )
    }

    pub(super) fn render_live_bar(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let progress = self.recording.active.as_ref().map(Recording::progress);
        let locale = language(cx);
        let phase = match progress.as_ref().map(|progress| progress.phase) {
            Some(Phase::Paused) if !self.recording.stopping => locale.text("paused"),
            Some(Phase::Recording) if !self.recording.stopping => {
                locale.text("recording-recording")
            }
            Some(Phase::Transcribing) => locale.text("transcribing"),
            Some(_) => locale.text("saving"),
            None if self.recording.stopping => locale.text("saving"),
            None => return None,
        };
        let elapsed = progress
            .as_ref()
            .map(|progress| timestamp(progress.elapsed.as_millis() as u64));
        let mut bar = div()
            .id("live-recording-bar")
            .flex()
            .flex_wrap()
            .items_center()
            .gap_2()
            .px_3()
            .py_2()
            .rounded_md()
            .bg(colors(cx).surface)
            .border_1()
            .border_color(colors(cx).border)
            .child(div().text_sm().child(
                elapsed.map_or_else(|| phase.to_owned(), |elapsed| format!("{phase}, {elapsed}")),
            ));
        if self.recording.has_recording_controls() {
            bar = bar
                .when(self.chrome_owns_recording(), |bar| {
                    bar.child(locale.text("recording-controlled-in-chrome"))
                })
                .when(!self.chrome_owns_recording(), |bar| {
                    bar.child(self.companion_button(cx))
                })
                .child(media_action(
                    "live-bar-stop",
                    locale.text("stop-and-save"),
                    MediaIcon::Stop,
                    Reader::stop_recording,
                    cx,
                ));
        } else if progress.is_some_and(|progress| progress.phase == Phase::Transcribing) {
            bar = bar.child(button(
                "live-bar-skip-transcription",
                locale.text("skip-remaining-transcription").into(),
                Reader::cancel_recording_transcription,
                cx,
            ));
        }
        Some(bar.into_any_element())
    }

    fn scan_recording_collections(&mut self, cx: &mut Context<Self>) {
        self.recording.collection_choices.clear();
        self.recording.matter_ids.clear();
        self.recording.collection_menu = false;
        let Some(root) = self.recording.library.clone() else {
            return;
        };
        cx.spawn(async move |reader, cx| {
            let library = root.clone();
            let result = cx
                .background_spawn(async move { matters::list(&library) })
                .await;
            _ = reader.update(cx, |reader, cx| {
                if reader.recording.library.as_ref() != Some(&root)
                    || !reader.recording.is_configuring()
                    || matches!(&reader.recording.setup, AudioSetup::Retranscribe(_))
                {
                    return;
                }
                if let Ok(index) = result {
                    let mut choices: Vec<_> = index
                        .matters
                        .into_iter()
                        .filter(|entry| !entry.archived)
                        .collect();
                    choices.sort_by_cached_key(|entry| entry.name.to_lowercase());
                    reader.recording.collection_choices = choices;
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn toggle_recording_collection(&mut self, id: &str, cx: &mut Context<Self>) {
        if self.recording.is_configuring()
            && self
                .recording
                .collection_choices
                .iter()
                .any(|entry| entry.id == id)
        {
            let ids = &mut self.recording.matter_ids;
            if let Some(position) = ids.iter().position(|selected| selected == id) {
                ids.remove(position);
            } else {
                ids.push(id.to_owned());
            }
            cx.notify();
        }
    }
    pub(super) fn refresh_microphones(&mut self, cx: &mut Context<Self>) {
        if self.recording.scanning_microphones {
            return;
        }
        self.recording.scanning_microphones = true;
        self.recording.microphone_error = None;
        cx.notify();
        cx.spawn(async move |reader, cx| {
            let result = cx.background_spawn(async { microphones() }).await;
            _ = reader.update(cx, |reader, cx| {
                reader.recording.scanning_microphones = false;
                match result {
                    Ok(inventory) => reader.recording.microphone_inventory = Some(inventory),
                    Err(error) => reader.recording.microphone_error = Some(error.to_string()),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn set_microphone(&mut self, id: Option<String>, cx: &mut Context<Self>) {
        if self.recording.active.is_none() && !self.recording.starting {
            self.recording.microphone = id;
            self.status.clear();
            self.save_preferences();
            cx.notify();
        }
    }

    fn toggle_live_captions(&mut self, cx: &mut Context<Self>) {
        if self.recording.active.is_none() && !self.recording.starting {
            self.recording.live_captions = !self.recording.live_captions;
            self.status.clear();
            self.save_preferences();
            cx.notify();
        }
    }
    fn toggle_capture_options(&mut self, cx: &mut Context<Self>) {
        self.recording.setup_options = !self.recording.setup_options;
        cx.notify();
    }

    pub(super) fn show_recording_setup(&mut self, cx: &mut Context<Self>) {
        self.show_audio_setup(AudioSetup::Record, cx);
    }

    pub(super) fn sync_today_source(&mut self, visible: bool, cx: &mut Context<Self>) {
        if !visible
            || self.recording.next_audio_choice() != AudioPreference::Automatic
            || self.recording.busy_with_audio()
        {
            self.recording.today_scan = None;
            self.recording.today_route = None;
            return;
        }
        if self.recording.today_scan.is_some() {
            return;
        }
        self.recording.today_scan = Some(cx.spawn(async move |reader, cx| {
            loop {
                let route = cx.background_spawn(async { meeting_audio::scan() }).await;
                if reader
                    .update(cx, |r, c| {
                        if r.recording.today_route.as_ref() != Some(&route) {
                            r.recording.today_route = Some(route);
                            c.notify();
                        }
                    })
                    .is_err()
                {
                    break;
                }
                cx.background_executor()
                    .timer(Duration::from_secs(30))
                    .await;
            }
        }));
    }

    pub(super) fn today_playback_notice(&self, cx: &gpui::App) -> Option<&'static str> {
        (self.recording.next_audio_choice() == AudioPreference::Automatic
            && self.recording.today_route == Some(AutomaticRoute::Unavailable))
        .then(|| AutomaticRoute::Unavailable.description(language(cx)))
    }

    pub(super) fn quick_record(&mut self, cx: &mut Context<Self>) {
        if self.loading || self.recording.busy_with_audio() || self.editing_notebook() {
            return;
        }
        self.show_recording_setup(cx);
        self.start_prepared_quick_recording(cx);
    }

    pub(super) fn start_from_enabled_link(&mut self, cx: &mut Context<Self>) {
        if !self.recording.is_configuring() {
            return;
        }
        let source = self.recording.meeting_audio.picker_choice();
        if source.needs_process()
            || matches!(source, AudioPreference::Automatic | AudioPreference::System)
                && !(self.recording.accepted_system_audio
                    && self.recording.last_recording_audio == Some(source))
        {
            return;
        }
        self.recording.quick_start = true;
        self.start_recording(cx);
    }

    pub(crate) fn start_prepared_quick_recording(&mut self, cx: &mut Context<Self>) {
        let preference = self.recording.default_meeting_audio;
        let ready = self.recording.meeting_audio.preference() == Some(preference)
            && !preference.needs_process()
            && (!matches!(
                preference,
                AudioPreference::Automatic | AudioPreference::System
            ) || self.recording.accepted_system_audio)
            && self.recording.last_recording_audio == Some(preference)
            && (self.recording.audio_retention != AudioRetention::TranscriptOnly
                || matches!(
                    self.recording.speech_configuration(language(cx)),
                    Ok(Some(_))
                ));
        if ready && self.recording.is_configuring() {
            self.recording.quick_start = true;
            self.start_recording(cx);
        }
    }

    pub(super) fn stop_from_companion(&mut self, cx: &mut Context<Self>) {
        self.recording.keep_workspace = true;
        self.stop_recording(cx);
    }

    pub(super) fn abort_chrome_start(&mut self, cx: &mut Context<Self>) {
        self.sync_capture_notes(cx);
        if let Some(active) = &self.recording.active {
            if let Err(error) = active.discard_provisional_capture() {
                self.status = error.to_string();
            }
            self.recording.keep_workspace = true;
            cx.notify();
        }
    }

    pub(super) fn start_chrome_companion(&mut self, cx: &mut Context<Self>) -> bool {
        if self.loading
            || self.recording.busy_with_audio()
            || self.editing_notebook()
            || self.onboarding.is_some()
        {
            return false;
        }
        self.show_recording_setup(cx);
        if !self.recording.is_configuring() {
            return false;
        }
        self.recording
            .set_meeting_audio(MeetingAudio::Preferred(AudioPreference::Browser));
        self.recording.quick_start = true;
        self.start_recording_session(false, RecordingOrigin::Chrome, cx);
        if self.recording.starting {
            self.recording.keep_workspace = true;
        }
        self.recording.starting
    }

    pub(super) fn show_recording_from_link(&mut self, name: Option<&str>, cx: &mut Context<Self>) {
        self.show_recording_setup(cx);
        if let (Some(name), Some(input)) = (name, self.recording.title_input.as_ref()) {
            input.update(cx, |input, cx| input.set_value(name, cx));
        }
    }

    pub(super) fn show_import_setup(&mut self, cx: &mut Context<Self>) {
        self.show_audio_setup(AudioSetup::Import, cx);
    }

    pub(super) fn show_retranscription_setup(&mut self, cx: &mut Context<Self>) {
        if let Some(path) = self.local_path.clone()
            && self
                .notebook
                .as_ref()
                .is_some_and(|book| !book.audio.is_empty())
        {
            self.show_audio_setup(AudioSetup::Retranscribe(path), cx);
        }
    }

    fn show_audio_setup(&mut self, setup: AudioSetup, cx: &mut Context<Self>) {
        if self.loading || self.recording.busy_with_audio() {
            return;
        }
        if self.editing_notebook() {
            self.status = language(cx)
                .text("save-or-cancel-the-notebook-edit-before")
                .into();
            cx.notify();
            return;
        }
        let is_record = matches!(setup, AudioSetup::Record);
        if is_record && self.recording.visible && matches!(self.recording.setup, AudioSetup::Record)
        {
            return;
        }
        if !is_record
            && self.recording.visible
            && matches!(self.recording.setup, AudioSetup::Record)
        {
            self.remember_recording_draft();
        }
        let draft = if is_record {
            self.recording.saved_setup.take()
        } else {
            None
        };
        self.clear_meeting_notice(cx);
        self.pause_runtime_install();
        self.cancel_speech_calibration(cx);
        self.cancel_assistant_calibration(cx);
        self.stop_related_search(cx);
        self.playback = None;
        self.status.clear();
        self.recording_links.cancel_automatic_start();
        if self.recording.library.is_none() {
            self.recording.library = fallback_library(self.local_recordings_path());
        }
        self.recording.teams_slides.reset(cx);
        if cfg!(all(target_os = "linux", target_arch = "x86_64"))
            && matches!(setup, AudioSetup::Import)
            && self.local_setup.decoder().is_none()
        {
            self.request_media_runtime(cx);
        }
        self.recording.visible = true;
        self.recording.setup_options = false;
        self.recording.quick_start = false;
        self.recording.setup = setup;
        if matches!(self.recording.setup, AudioSetup::Record) {
            self.prepare_capture_pad(cx);
        }
        self.recording.playback_scan = None;
        self.recording.app_scan = None;
        self.recording.pending_calendar_series_id = None;
        self.recording.pending_event = None;
        self.recording.title_input = if let Some(draft) = &draft {
            Some(draft.title.clone())
        } else if matches!(
            self.recording.setup,
            AudioSetup::Record | AudioSetup::Import
        ) {
            let input =
                cx.new(|cx| TextEntry::localized(cx.focus_handle(), "recording-title-optional"));
            cx.observe(&input, |_, _, cx| cx.notify()).detach();
            Some(input)
        } else {
            None
        };
        self.recording.import_details = matches!(self.recording.setup, AudioSetup::Import)
            .then(|| import_details::ImportDetails::new(cx));
        if is_record {
            if let Some(draft) = &draft {
                self.recording.browser_companion = draft.companion;
                if let MeetingAudio::Preferred(choice) = draft.audio {
                    self.choose_meeting_audio(choice, cx);
                } else {
                    self.recording.set_meeting_audio(draft.audio.clone());
                }
            } else {
                self.choose_meeting_audio(self.recording.default_meeting_audio, cx);
            }
        }
        if !matches!(&self.recording.setup, AudioSetup::Retranscribe(_)) {
            self.scan_recording_collections(cx);
        }
        if let Some(draft) = draft
            && draft.library == self.recording.library
        {
            self.recording.matter_ids = draft.collections;
        }
        if matches!(&self.recording.setup, AudioSetup::Retranscribe(_))
            && self.recording.model_guide.choice == ModelChoice::AudioOnly
        {
            self.recording.model_guide.choice = ModelChoice::Automatic;
        }
        self.recording.engines.refresh(cx);
        if matches!(&self.recording.setup, AudioSetup::Record) {
            self.refresh_models_for_recording(cx);
        } else {
            self.scan_models(cx);
        }
        if matches!(&self.recording.setup, AudioSetup::Import) {
            self.refresh_local_setup(cx);
            if let Some(path) = self.recording.import_file.clone() {
                self.select_import_file(path, cx);
            }
        } else if matches!(&self.recording.setup, AudioSetup::Record) {
            self.refresh_microphones(cx);
        }
        cx.notify();
    }

    fn remember_recording_draft(&mut self) {
        if matches!(self.recording.setup, AudioSetup::Record)
            && let Some(title) = self.recording.title_input.clone()
        {
            self.recording.saved_setup = Some(RecordingDraft {
                title,
                audio: self.recording.meeting_audio.clone(),
                library: self.recording.library.clone(),
                collections: self.recording.matter_ids.clone(),
                companion: self.recording.browser_companion,
            });
        }
    }

    pub(super) fn leave_recording_page(&mut self, cx: &mut Context<Self>) {
        if self.recording.live_recording() {
            self.browse_during_recording(cx);
        } else {
            self.hide_recording_setup(cx);
        }
    }

    fn hide_recording_setup(&mut self, cx: &mut Context<Self>) {
        if !self.recording.is_configuring()
            || (self.local_setup.installing()
                && !matches!(self.recording.setup, AudioSetup::Record))
        {
            return;
        }
        self.remember_recording_draft();
        self.recording_links.cancel_automatic_start();
        self.stop_microphone_test(cx);
        self.recording.playback_scan = None;
        self.recording.app_scan = None;
        self.recording.pending_calendar_series_id = None;
        self.recording.pending_event = None;
        self.recording.visible = false;
        self.status.clear();
        cx.notify();
    }

    fn pick_capture_path(&mut self, pick: Pick, cx: &mut Context<Self>) {
        let directories = matches!(pick, Pick::Library);
        let prompt = match pick {
            Pick::Library => language(cx).text("choose-a-local-folder-for-recordings"),
            Pick::Audio => language(cx).text("choose-an-audio-or-video-file"),
        };
        let picked = cx.prompt_for_paths(PathPromptOptions {
            files: !directories,
            directories,
            multiple: false,
            prompt: Some(prompt.into()),
        });
        cx.spawn(async move |reader, cx| {
            let result = picked.await;
            _ = reader.update(cx, |reader, cx| {
                if !reader.recording.is_configuring() {
                    return;
                }
                match result {
                    Ok(Ok(Some(paths))) => {
                        if let Some(path) = paths.into_iter().next() {
                            match pick {
                                Pick::Library => {
                                    reader.recording.library = Some(path);
                                    reader.scan_recording_collections(cx);
                                }
                                Pick::Audio
                                    if matches!(reader.recording.setup, AudioSetup::Import) =>
                                {
                                    reader.select_import_file(path, cx);
                                }
                                Pick::Audio => return,
                            }
                            reader.status.clear();
                            if matches!(pick, Pick::Library) {
                                reader.save_preferences();
                            }
                        }
                    }
                    Ok(Ok(None)) => {}
                    _ => {
                        reader.status = language(cx)
                            .text("the-system-file-picker-could-not-be")
                            .into()
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn choose_meeting_audio(&mut self, preference: AudioPreference, cx: &mut Context<Self>) {
        if !preference.supports_platform()
            || self.recording.audio_change.is_some()
            || self.recording.confirm_system_audio.is_some()
        {
            return;
        }
        if preference.needs_process() {
            if !self.recording.busy_with_audio() {
                self.recording
                    .set_meeting_audio(MeetingAudio::Preferred(preference));
            }
            self.recording.choosing_process = Some(preference);
            self.scan_audio_processes(preference, cx);
            return;
        }
        self.recording.choosing_process = None;
        self.recording.app_scan = None;
        self.recording.process_choices = None;
        if self.recording.active.is_some() {
            self.resolve_audio_switch(MeetingAudio::Preferred(preference), cx);
            return;
        }
        self.recording
            .set_meeting_audio(MeetingAudio::Preferred(preference));
        if preference == AudioPreference::Automatic {
            self.recording.playback_scan = Some(cx.spawn(async move |reader, cx| {
                loop {
                    let route = cx.background_spawn(async { meeting_audio::scan() }).await;
                    let scanning = reader.update(cx, |reader, cx| {
                        let panel = &mut reader.recording;
                        if !panel.visible
                            || panel.busy_with_audio()
                            || panel.meeting_audio.preference() != Some(AudioPreference::Automatic)
                        {
                            return false;
                        }
                        if panel.automatic_route.as_ref() != Some(&route) {
                            panel.automatic_route = Some(route);
                            cx.notify();
                        }
                        true
                    });
                    if !matches!(scanning, Ok(true)) {
                        break;
                    }
                    cx.background_executor().timer(Duration::from_secs(2)).await;
                }
            }));
        }
        cx.notify();
    }

    fn scan_audio_processes(&mut self, choice: AudioPreference, cx: &mut Context<Self>) {
        self.recording.app_scan = None;
        self.recording.process_choices = None;
        if choice == AudioPreference::Teams {
            self.find_teams_audio(cx);
        } else {
            self.find_meeting_apps(cx);
        }
    }

    fn resolve_audio_switch(&mut self, selection: MeetingAudio, cx: &mut Context<Self>) {
        if !self.recording.has_recording_controls()
            || self.recording.audio_change.is_some()
            || self.recording.confirm_system_audio.is_some()
        {
            return;
        }
        self.status.clear();
        let intent = selection.clone();
        self.recording.audio_change = Some(cx.spawn(async move |reader, cx| {
            let resolved = cx.background_spawn(async move { intent.resolve() }).await;
            _ = reader.update(cx, |reader, cx| {
                reader.recording.audio_change = None;
                if !reader.recording.has_recording_controls() {
                    return;
                }
                let resolved = match resolved {
                    Ok(resolved) => resolved,
                    Err(error) => {
                        reader.show_audio_switch_error(error, cx);
                        return;
                    }
                };
                let current = reader.recording.active.as_ref().map(Recording::progress);
                let change = AudioSwitch {
                    selection,
                    resolved,
                };
                if change.resolved.target == RemoteTarget::System
                    && current
                        .is_some_and(|progress| progress.remote.target != RemoteTarget::System)
                {
                    reader.recording.confirm_system_audio = Some(change);
                    cx.notify();
                } else {
                    reader.apply_audio_switch(change, cx);
                }
            });
        }));
        cx.notify();
    }

    fn confirm_switch_to_system_audio(&mut self, cx: &mut Context<Self>) {
        if let Some(change) = self.recording.confirm_system_audio.take() {
            self.apply_audio_switch(change, cx);
        }
    }

    fn cancel_switch_to_system_audio(&mut self, cx: &mut Context<Self>) {
        self.recording.confirm_system_audio = None;
        cx.notify();
    }

    fn apply_audio_switch(&mut self, change: AudioSwitch, cx: &mut Context<Self>) {
        if !self.recording.has_recording_controls() {
            cx.notify();
            return;
        }
        let Some(recording) = &self.recording.active else {
            return;
        };
        let reply = match recording.request_meeting_audio(change.resolved.remote()) {
            Ok(reply) => reply,
            Err(error) => {
                self.show_audio_switch_error(error, cx);
                return;
            }
        };
        self.recording.audio_change = Some(cx.spawn(async move |reader, cx| {
            let result = cx
                .background_spawn(async move {
                    reply
                        .recv()
                        .unwrap_or_else(|_| Err(std::io::Error::other("The recording stopped.")))
                })
                .await;
            _ = reader.update(cx, |reader, cx| {
                reader.recording.audio_change = None;
                if !reader.recording.has_recording_controls() {
                    return;
                }
                match result {
                    Ok(RemoteChange::Applied | RemoteChange::OnResume) => {
                        reader.recording.set_meeting_audio(change.selection);
                        reader.recording.automatic_route = change.resolved.automatic;
                        reader.sync_reported_audio_source(cx);
                        cx.notify();
                    }
                    Err(error) => reader.show_audio_switch_error(error, cx),
                }
            });
        }));
        cx.notify();
    }

    fn show_audio_switch_error(&mut self, error: std::io::Error, cx: &mut Context<Self>) {
        self.note_io_error(crate::diagnostics::Operation::ChangeMeetingAudio, &error);
        self.status = language(cx).message(
            "could-not-change-meeting-audio",
            &[("error", (error).to_string())],
        );
        cx.notify();
    }

    fn sync_reported_audio_source(&mut self, cx: &mut Context<Self>) {
        let Some(active) = &self.recording.active else {
            return;
        };
        let progress = active.progress();
        self.diagnostics.recording_changed(&progress);
        if self.recording.reported_remote.as_ref() == Some(&progress.remote) {
            return;
        }
        let remote = progress.remote;
        if remote.target == RemoteTarget::Browser
            && progress.remote_on_resume.is_none()
            && self.recording.meeting_audio.preference() != Some(AudioPreference::Browser)
        {
            self.recording
                .set_meeting_audio(MeetingAudio::Preferred(AudioPreference::Browser));
        }
        let process = remote.isolated_process();
        self.recording.reported_remote = Some(remote);
        self.begin_meeting_watch(process.as_ref(), cx);
        self.meeting_mute.reset();
    }

    fn toggle_browser_companion(&mut self, cx: &mut Context<Self>) {
        self.recording.browser_companion = !self.recording.browser_companion;
        if !self.recording.browser_companion
            && self.recording.meeting_audio.preference() == Some(AudioPreference::Browser)
        {
            self.choose_meeting_audio(AudioPreference::Microphone, cx);
            return;
        }
        cx.notify();
    }

    fn copy_pairing_code(&mut self, cx: &mut Context<Self>) {
        let Some(code) = self
            .recording
            .active
            .as_ref()
            .and_then(Recording::pairing_code)
        else {
            return;
        };
        cx.write_to_clipboard(ClipboardItem::new_string(code.to_owned()));
        self.status = language(cx).text("pairing-code-copied").into();
        cx.notify();
    }

    fn find_meeting_apps(&mut self, cx: &mut Context<Self>) {
        if self.recording.app_scan.is_some() {
            return;
        }
        self.recording.process_choices = None;
        self.recording.app_scan = Some(cx.spawn(async move |reader, cx| {
            let result = cx
                .background_spawn(async { meeting_audio::find_app_choices() })
                .await;
            _ = reader.update(cx, |reader, cx| {
                reader.recording.app_scan = None;
                match result {
                    Ok(choices) => reader.recording.process_choices = Some(choices),
                    Err(error) => {
                        reader.status = format!(
                            "{} {error}",
                            language(cx).text("could-not-find-apps-playing-audio"),
                        );
                    }
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn find_teams_audio(&mut self, cx: &mut Context<Self>) {
        if self.recording.app_scan.is_some() {
            return;
        }
        self.recording.process_choices = None;
        self.recording.app_scan = Some(cx.spawn(async move |reader, cx| {
            let result = cx
                .background_spawn(async { meeting_audio::find_teams_choices() })
                .await;
            _ = reader.update(cx, |reader, cx| {
                reader.recording.app_scan = None;
                match result {
                    Ok(choices) => reader.recording.process_choices = Some(choices),
                    Err(_) => {
                        reader.status = if cfg!(windows) {
                            language(cx).text("could-not-find-teams-windows-try-again")
                        } else {
                            language(cx).text("could-not-check-teams-playback-check-audio")
                        }
                        .into()
                    }
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn choose_capture_app(&mut self, pid: u32, cx: &mut Context<Self>) {
        let Some(choices) = &self.recording.process_choices else {
            return;
        };
        if let Some(choice) = choices
            .isolated
            .iter()
            .find(|choice| choice.process.pid == pid)
            .cloned()
        {
            let selection = MeetingAudio::Process(choice);
            if self.recording.active.is_some() {
                self.resolve_audio_switch(selection, cx);
            } else {
                self.recording.set_meeting_audio(selection);
                cx.notify();
            }
        }
    }

    pub(super) fn clear_custom_whisper(&mut self, cx: &mut Context<Self>) {
        if self.recording.engines.installing()
            || self.recording.model_guide.testing_models()
            || self.loading
        {
            return;
        }
        self.recording.executable = None;
        self.recording.engines.preference = Compute::Automatic;
        if self.recording.visible || self.settings_open {
            self.scan_models(cx);
        }
        self.save_preferences();
        cx.notify();
    }

    pub(super) fn set_audio_retention(
        &mut self,
        retention: AudioRetention,
        cx: &mut Context<Self>,
    ) {
        if self.recording.audio_retention != retention {
            self.recording.audio_retention = retention;
            self.save_preferences();
            cx.notify();
        }
    }

    fn cancel_audio_job(&mut self, cx: &mut Context<Self>) {
        if let Some(cancelled) = &self.recording.job_cancel {
            cancelled.store(true, Ordering::Relaxed);
            self.status = language(cx).text("cancelling").into();
            cx.notify();
        }
    }

    pub(super) fn start_recording(&mut self, cx: &mut Context<Self>) {
        self.start_recording_with_audio_only(false, cx);
    }

    fn start_recording_with_audio_only(&mut self, audio_only: bool, cx: &mut Context<Self>) {
        self.start_recording_session(audio_only, RecordingOrigin::Desktop, cx);
    }

    fn start_recording_session(
        &mut self,
        audio_only: bool,
        origin: RecordingOrigin,
        cx: &mut Context<Self>,
    ) {
        self.recording_links.cancel_automatic_start();
        if !self.recording.is_configuring()
            || (self.local_setup.installing()
                && !matches!(self.recording.setup, AudioSetup::Record))
            || (!matches!(self.recording.setup, AudioSetup::Record)
                && (self.assistant_testing() || self.recording.model_guide.testing_models()))
        {
            return;
        }
        if self.microphone_test_running() {
            self.stop_microphone_test(cx);
            self.status = language(cx)
                .text("the-microphone-test-is-closing-start-recording")
                .into();
            cx.notify();
            return;
        }
        if audio_only
            && (!matches!(self.recording.setup, AudioSetup::Record)
                || self.recording.audio_retention == AudioRetention::TranscriptOnly)
        {
            return;
        }
        let speech = match if audio_only {
            Ok(None)
        } else {
            self.recording.speech_configuration(language(cx))
        } {
            Ok(speech) => speech,
            Err(_)
                if matches!(self.recording.setup, AudioSetup::Record)
                    && self.recording.audio_retention != AudioRetention::TranscriptOnly =>
            {
                None
            }
            Err(error) => {
                self.status = if self.recording.audio_retention == AudioRetention::TranscriptOnly {
                    language(cx).message(
                        "transcript-only-requires-a-configured-transcription-model",
                        &[("error", (error).to_string())],
                    )
                } else {
                    error
                };
                cx.notify();
                return;
            }
        };
        if self.recording.audio_retention == AudioRetention::TranscriptOnly && speech.is_none() {
            self.status = language(cx)
                .text("transcript-only-requires-a-transcription-model-choose")
                .into();
            cx.notify();
            return;
        }
        if let AudioSetup::Retranscribe(path) = &self.recording.setup {
            if let Some(speech) = speech {
                self.start_retranscription(path.clone(), speech, cx);
            } else {
                self.status = language(cx)
                    .text("choose-a-transcription-engine-and-model-to")
                    .into();
                cx.notify();
            }
            return;
        }
        let Some(library) = self.recording.library.clone() else {
            self.status = language(cx)
                .text("choose-a-local-folder-before-recording")
                .into();
            cx.notify();
            return;
        };
        if matches!(&self.recording.setup, AudioSetup::Import) {
            let Some(path) = self.recording.import_file.clone() else {
                self.status = language(cx).text("choose-an-audio-or-video-file-to").into();
                cx.notify();
                return;
            };
            let decoder = self.local_setup.decoder();
            if !wav_filename(&path) && decoder.is_none() {
                self.status = language(cx)
                    .text("set-up-the-media-decoder-before-importing")
                    .into();
                cx.notify();
                return;
            }
            self.start_import(library, path, decoder, speech, cx);
            return;
        }
        let deferred = !audio_only
            && speech.is_none()
            && self.recording.model_guide.choice != ModelChoice::AudioOnly;
        let requested = deferred || speech.is_some();
        let event_id = self.recording.pending_event.take();
        let calendar_series_id = self.recording.pending_calendar_series_id.take();
        let mut options = RecordingOptions {
            library,
            title: self.recording.title_input.as_ref().and_then(|input| {
                let title: String = input.read(cx).value().trim().chars().take(120).collect();
                (!title.trim_end().is_empty()).then(|| title.trim_end().to_owned())
            }),
            calendar_series_id: calendar_series_id.clone(),
            remote: RemoteAudio::default(),
            browser_companion: self.recording.browser_companion,
            provisional_chrome_start: origin == RecordingOrigin::Chrome,
            microphone: self.recording.microphone.clone(),
            microphone_enabled: !self.recording.microphone_disabled,
            live_captions: self.recording.live_captions,
            matter_ids: self.recording.matter_ids.clone(),
            identity: self.local_identity.clone(),
            speech,
        };
        let meeting_audio = self.recording.meeting_audio.clone();
        let selected_preference = meeting_audio.preference();
        let quick_start = std::mem::take(&mut self.recording.quick_start);
        let locale = language(cx);
        let accepted_system_audio = self.recording.accepted_system_audio;
        self.recording.playback_scan = None;
        self.recording.app_scan = None;
        let retention = self.recording.audio_retention;
        self.status.clear();
        self.recording.keep_workspace =
            self.assistant.visible() || self.chat_visible() || self.notebook_extras.is_some();
        self.quit_after_saving = false;
        self.recording.starting = true;
        self.assistant_queue.interrupt_for_recording();
        self.pause_slide_recognition_for_recording();
        self.stop_related_search(cx);
        self.cancel_assistant_calibration(cx);
        self.pause_runtime_install();
        self.cancel_speech_calibration(cx);
        self.preempt_speaker_detection();
        cx.notify();
        cx.spawn(async move |reader, cx| {
            let result = cx
                .background_spawn(async move {
                    std::fs::create_dir_all(&options.library)?;
                    let resolved = meeting_audio.resolve()?;
                    if quick_start && !quick_scope_allowed(resolved.target, accepted_system_audio) {
                        return Err(std::io::Error::new(
                            std::io::ErrorKind::PermissionDenied,
                            locale.text("the-source-now-includes-computer-playback-review"),
                        ));
                    }
                    let call_target = resolved.isolated_process();
                    options.remote = resolved.remote();
                    let active = Recording::start_with_retention(options, retention)?;
                    Ok::<_, std::io::Error>((active, call_target, resolved.automatic))
                })
                .await;
            _ = reader.update(cx, |reader, cx| {
                reader.recording.starting = false;
                match result {
                    Ok((active, call_target, automatic)) => {
                        reader.recording.last_recording_audio = selected_preference;
                        if let Some(event) = event_id
                            && let Some(root) = reader.local_recordings_path()
                            && let Some(docs) = reader
                                .drive
                                .links
                                .get(&crate::drive::key(&root, "event", &event))
                                .cloned()
                        {
                            reader.drive.links.insert(
                                crate::drive::key(&root, "session", active.session_id()),
                                docs,
                            );
                        }
                        reader.recording.accepted_system_audio =
                            active.progress().remote.target == RemoteTarget::System;
                        reader.save_preferences();
                        if let Some(power) = &reader.system_power {
                            power.track(Some(&active));
                        }
                        let progress = active.progress();
                        reader.diagnostics.recording_changed(&progress);
                        reader.recording.reported_remote = Some(progress.remote);
                        reader.start_live_speaker_labels(&active);
                        reader.live_options = false;
                        reader.live_text = false;
                        reader.live_scroll = Default::default();
                        reader.recording.latest_session = Some(active.session_id().to_owned());
                        reader.recording.saved_recording = None;
                        reader.recording.active = Some(active);
                        if let Some(pad) = &reader.recording.notepad {
                            pad.set_recording_layout(true, cx);
                        }
                        reader.start_preselected_presentation(cx);
                        reader.recording.automatic_route = automatic;
                        reader.begin_meeting_watch(call_target.as_ref(), cx);
                        reader.meeting_mute.reset();
                        reader.recording.visible = false;
                        reader.recording.keep_workspace = true;
                        reader.sync_capture_notes(cx);
                        reader.recording.more_markers = false;
                        reader.recording.moment_text = Some(cx.new(|cx| {
                            MultilineTextInput::new(
                                cx.focus_handle(),
                                language(cx).text("decision-action-question-or-bookmark"),
                            )
                            .with_height(gpui::px(42.))
                            .with_limit(4096)
                        }));
                        reader.recording.stopping = false;
                        if origin == RecordingOrigin::Chrome {
                            reader.complete_chrome_start(cx);
                            reader.close_companion(cx);
                        } else if reader.recording_indicator.enabled {
                            reader.open_recording_companion(cx);
                        }
                        reader.recording.deferred = deferred;
                        reader.recording.transcription_cancelled = false;
                        if deferred {
                            reader.status = language(cx).text("capture-deferred").into();
                        }
                        reader.monitor_recording(requested, cx);
                    }
                    Err(error) => {
                        if origin == RecordingOrigin::Chrome {
                            reader.complete_chrome_start(cx);
                        }
                        reader.recording.pending_event = event_id;
                        reader.recording.pending_calendar_series_id = calendar_series_id;
                        reader.recording.keep_workspace = false;
                        if reader.recording.meeting_audio.preference()
                            == Some(AudioPreference::Automatic)
                        {
                            reader.choose_meeting_audio(AudioPreference::Automatic, cx);
                            reader.recording.retry_playback_audio_only = error
                                .get_ref()
                                .is_some_and(|cause| {
                                    cause.is::<sonafolio_recorder::PlaybackOpenError>()
                                })
                                .then_some(audio_only);
                        }
                        reader.note_io_error(crate::diagnostics::Operation::StartRecording, &error);
                        reader.status = if error.kind() == std::io::ErrorKind::StorageFull {
                            language(cx)
                                .text("not-enough-free-disk-space-free-at")
                                .to_owned()
                        } else {
                            format!("{} {error}", language(cx).text("could-not-start-recording"))
                        };
                        reader.continue_speaker_detection(cx);
                        reader.advance_slide_recognition(cx);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn monitor_recording(&mut self, requested: bool, cx: &mut Context<Self>) {
        cx.spawn(async move |reader, cx| {
            let mut last_request = None;
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(150))
                    .await;
                let Ok(poll) = reader.update(cx, |reader, cx| {
                    if !reader.recording.stopping
                        && let Some(request) = reader
                            .recording
                            .active
                            .as_ref()
                            .and_then(Recording::chrome_pairing_request)
                        && last_request.as_ref() != Some(&request.id)
                    {
                        last_request = Some(request.id);
                        let handle = reader.main_window;
                        cx.defer(move |cx| {
                            crate::tray_integration::activate_main_window(handle, cx)
                        });
                    }
                    reader.sync_reported_audio_source(cx);
                    reader.recording.teams_slides.poll_preview(cx);
                    cx.notify();
                    reader.recording.active.as_ref().map(|recording| {
                        recording.staged_capture().is_some() || recording.is_finished()
                    })
                }) else {
                    return;
                };
                match poll {
                    Some(true) => break,
                    Some(false) => {}
                    None => return,
                }
            }
            let Ok(Some((id, keep_workspace))) = reader.update(cx, |reader, cx| {
                reader.end_meeting_watch(cx);
                reader.meeting_mute.reset();
                reader.recording.stopping = true;
                reader.recording_links.clear_stop_confirmation();
                reader.recording.moment_text = None;
                reader.recording.microphone_change.take();
                reader.recording.audio_change.take();
                reader.recording.confirm_system_audio = None;
                reader.recording.choosing_process = None;
                reader.recording.reported_remote = None;
                reader.recording.app_scan = None;
                reader.recording.teams_slides.reset(cx);
                reader.recording.speaker_cues.reset();
                if let Some(pad) = &reader.recording.notepad {
                    pad.set_recording_layout(false, cx);
                }
                if let Some(power) = &reader.system_power {
                    power.track(None);
                }
                cx.notify();
                reader.remember_companion_note_receipt();
                let active = reader.recording.active.take()?;
                let id = active.session_id().to_owned();
                let keep_workspace = std::mem::take(&mut reader.recording.keep_workspace);
                if let Some(staged) = active.staged_capture() {
                    reader.finish_capture_notes(&staged.notes, staged.formatting.as_ref(), cx);
                    reader.park_companion(&id, &staged.notes);
                } else {
                    // Capture failed before staging. Keep the private recovery draft.
                    reader.preserve_capture_draft(cx);
                }
                reader.recording.deferred = false;
                reader.recording.stopping = false;
                reader.recording.visible = false;
                reader.diagnostics.recording_ended();
                reader.recording.saving.insert(
                    id.clone(),
                    PendingSave {
                        title: active.title().to_owned(),
                        worker: Some(active),
                        cancelled: reader.recording.transcription_cancelled,
                    },
                );
                Some((id, keep_workspace))
            }) else {
                return;
            };
            // Each monitor only polls its own worker from here on. It cannot
            // take or stop the next call, even if saves finish out of order.
            let mut last_phase = None;
            let (active, cancelled) = loop {
                let Ok(poll) = reader.update(cx, |reader, cx| {
                    let job = reader.recording.saving.get_mut(&id)?;
                    let worker = job.worker.as_ref()?;
                    let done = worker.is_finished();
                    let phase = worker.progress().phase;
                    if last_phase != Some(phase) {
                        last_phase = Some(phase);
                        cx.notify();
                    }
                    Some(if done {
                        job.worker.take().map(|worker| (worker, job.cancelled))
                    } else {
                        None
                    })
                }) else {
                    return;
                };
                match poll {
                    Some(Some(done)) => break done,
                    Some(None) => {
                        cx.background_executor()
                            .timer(Duration::from_millis(300))
                            .await
                    }
                    None => return,
                }
            };
            let voices = active.progress().live_speaker_spans;
            let result = cx
                .background_spawn(async move {
                    let finished = active.finish()?;
                    let mut notice = finished.speech_failure;
                    let notebook = Notebook::open(&finished.path)?;
                    let empty = requested
                        && !notebook
                            .transcript
                            .iter()
                            .any(|r| !r.marker && !r.text.trim().is_empty());
                    let queued = queue_missing_transcript(
                        &finished.path,
                        empty,
                        cancelled,
                        !notebook.audio.is_empty(),
                    )
                    .unwrap_or_else(|err| {
                        notice = Some(err.to_string());
                        false
                    });
                    Ok::<_, std::io::Error>((finished.path, notebook, notice, empty, queued))
                })
                .await;
            _ = reader.update(cx, |reader, cx| {
                reader.recording.saving.remove(&id);
                let current = reader.recording.current_completion(&id);
                if result.is_err() {
                    reader.forget_failed_companion(&id);
                }
                match result {
                    Ok((path, notebook, mut notice, empty, queued)) => {
                        reader.refresh_drive_backup_jobs(cx);
                        reader
                            .diagnostics
                            .recording_saved(empty || notice.is_some());
                        let refinement_queued = if !queued && requested && !cancelled {
                            match reader.queue_automatic_refinement(&path, &notebook, voices, cx) {
                                Ok(queued) => queued,
                                Err(error) => {
                                    let locale = language(cx);
                                    let refinement_notice = refinement_input_notice(&error, locale)
                                        .unwrap_or_else(|| {
                                            locale.message(
                                                "automatic-transcript-refinement-failed",
                                                &[("error", error.to_string())],
                                            )
                                        });
                                    if let Some(notice) = &mut notice {
                                        notice.push(' ');
                                        notice.push_str(&refinement_notice);
                                    } else {
                                        notice = Some(refinement_notice);
                                    }
                                    false
                                }
                            }
                        } else {
                            false
                        };
                        if !queued && !refinement_queued {
                            reader.queue_new_slide_recognition(&path, &notebook, cx);
                            reader.queue_recording_speakers(&path, &notebook, cx);
                            reader.queue_automatic_recap(&path, &notebook, cx);
                        }
                        if current {
                            if keep_workspace {
                                reader.recording.saved_recording = Some(path);
                                if reader.notebook.is_none()
                                    && reader.tools.is_none()
                                    && reader.local_library.is_some()
                                {
                                    reader.return_to_local_library(cx);
                                }
                            } else {
                                reader.recording.saved_recording = None;
                                reader
                                    .show(Ok(OpenedFolder::Notebook(path, Box::new(notebook))), cx);
                            }
                            reader.status = notice.unwrap_or_else(|| {
                                language(cx)
                                    .text(if queued {
                                        "capture-queued"
                                    } else if empty {
                                        "capture-empty"
                                    } else {
                                        "recording-saved"
                                    })
                                    .into()
                            });
                        }
                    }
                    Err(error)
                        if error.get_ref().is_some_and(|cause| {
                            cause.is::<sonafolio_recorder::ProvisionalCaptureDiscarded>()
                        }) =>
                    {
                        if current {
                            reader.status = language(cx).text("could-not-start-recording").into();
                        }
                        reader.continue_speaker_detection(cx);
                    }
                    Err(error) => {
                        reader.note_io_error(crate::diagnostics::Operation::SaveRecording, &error);
                        reader.status = error.to_string();
                        reader.continue_speaker_detection(cx);
                    }
                }
                // A new recording can interrupt a pending job from an earlier meeting.
                reader.resume_deferred(cx);
                reader.advance_slide_recognition(cx);
                cx.notify();
            });
        })
        .detach();
    }

    fn start_retranscription(
        &mut self,
        path: PathBuf,
        speech: Configuration,
        cx: &mut Context<Self>,
    ) {
        let cancelled = Arc::new(AtomicBool::new(false));
        let activity = TranscriptActivity::default();
        self.recording.transcript_progress = Some(activity.clone());
        self.watch_transcript_activity(activity.clone(), cx);
        self.recording.job_cancel = Some(Arc::clone(&cancelled));
        self.recording.starting = true;
        self.preempt_speaker_detection();
        self.status.clear();
        cx.notify();
        let locale = language(cx);
        cx.spawn(async move |reader, cx| {
            let result = cx
                .background_spawn(async move {
                    let result = sonafolio_recorder::retranscribe::retranscribe_with_progress(
                        &path,
                        &speech,
                        &cancelled,
                        |event| update_transcript_activity(&activity, event),
                    )?;
                    let notebook = Notebook::open_version(&path, &result.version)?;
                    let _ = std::fs::remove_file(path.join(DEFERRED));
                    Ok::<_, std::io::Error>((notebook, result))
                })
                .await;
            _ = reader.update(cx, |reader, cx| {
                reader.recording.starting = false;
                reader.recording.job_cancel = None;
                reader.recording.transcript_progress = None;
                match result {
                    Ok((notebook, result)) => {
                        reader.recording.visible = false;
                        reader.show_notebook(notebook);
                        reader.status =
                            transcript_notice(&result, language(cx)).unwrap_or_else(|| {
                                language(cx).text("new-transcript-version-saved").into()
                            });
                        reader.queue_automatic_speakers(cx);
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {
                        reader.status = language(cx).text("transcription-cancelled").into();
                    }
                    Err(error) => {
                        reader.note_io_error(crate::diagnostics::Operation::Retranscribe, &error);
                        reader.status = format!(
                            "{} {error}",
                            locale.text("could-not-create-a-transcript-version")
                        );
                    }
                }
                reader.continue_speaker_detection(cx);
                cx.notify();
            });
        })
        .detach();
    }

    fn watch_transcript_activity(&self, activity: TranscriptActivity, cx: &mut Context<Self>) {
        cx.spawn(async move |reader, cx| {
            let mut last = None;
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(150))
                    .await;
                let progress = transcript_activity(&activity);
                let watching = reader.update(cx, |reader, cx| {
                    let panel = &reader.recording;
                    let watching = panel
                        .transcript_progress
                        .as_ref()
                        .is_some_and(|job| Arc::ptr_eq(job, &activity))
                        || panel
                            .automatic_refinement
                            .values()
                            .any(|job| Arc::ptr_eq(&job.activity, &activity));
                    if watching && last != progress {
                        cx.notify();
                    }
                    watching
                });
                if !matches!(watching, Ok(true)) {
                    break;
                }
                last = progress;
            }
        })
        .detach();
    }

    pub(super) fn render_automatic_refinement(&self, cx: &mut Context<Self>) -> Option<gpui::Div> {
        let path = self.local_path.clone()?;
        let job = self.recording.automatic_refinement.get(&path)?;
        let locale = language(cx);
        Some(
            render_transcript_progress(
                &job.activity,
                locale.text("waiting-to-refine-transcript"),
                cx,
            )
            .child(button(
                "cancel-transcript-refinement",
                locale.text("cancel-transcription").into(),
                move |reader, cx| {
                    if let Some(job) = reader.recording.automatic_refinement.get(&path) {
                        let _ = std::fs::remove_file(path.join(DEFERRED));
                        job.handle.cancel();
                        cx.notify();
                    }
                },
                cx,
            )),
        )
    }

    pub(super) fn set_refine_after_recording(&mut self, enabled: bool, cx: &mut Context<Self>) {
        self.recording.refine_after_recording = enabled;
        if !enabled {
            for (path, job) in &self.recording.automatic_refinement {
                if !path.join(DEFERRED).is_file() {
                    job.handle.cancel();
                }
            }
        }
        self.save_preferences();
        cx.notify();
    }

    fn queue_automatic_refinement(
        &mut self,
        path: &Path,
        notebook: &Notebook,
        voices: Arc<Vec<sonafolio_recorder::LiveSpeakerSpan>>,
        cx: &mut Context<Self>,
    ) -> std::io::Result<bool> {
        if !self.recording.refine_after_recording {
            return Ok(false);
        }
        let Some(config) = self.recording.refinement_speech_configuration(language(cx)) else {
            return Ok(false);
        };
        let needed = sonafolio_recorder::retranscribe::automatic_refinement_needed(path, &config)?;
        if !needed {
            return Ok(false);
        }
        sonafolio_recorder::retranscribe::mark_automatic_refinement_pending(path)?;
        self.start_automatic_refinement(path.to_owned(), notebook.clone(), config, voices, cx);
        Ok(true)
    }

    // A separate queue from optional quality refinement. Only process unedited v1
    // sessions under the current library and never switch a later manual version.
    pub(super) fn resume_deferred(&mut self, cx: &mut Context<Self>) {
        if self.recording.active.is_some() || self.recording.starting {
            return;
        }
        let Some(root) = self.recording.library.clone() else {
            return;
        };
        let Ok(Some(config)) = self.recording.configuration_for(language(cx), false) else {
            return;
        };
        cx.spawn(async move |reader, cx| {
            let sessions = root.join("sessions");
            let ready = cx
                .background_spawn(async move {
                    std::fs::read_dir(sessions)
                        .into_iter()
                        .flatten()
                        .flatten()
                        .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir()))
                        .map(|entry| entry.path())
                        .filter(|path| path.join(DEFERRED).is_file())
                        .filter_map(|path| {
                            if !sonafolio_recorder::retranscribe::automatic_refinement_needed(
                                &path, &config,
                            )
                            .ok()?
                            {
                                return None;
                            }
                            let book = Notebook::open(&path).ok()?;
                            if book.transcript.iter().any(|r| !r.marker) {
                                return None;
                            }
                            Some((path, book, config.clone()))
                        })
                        .collect::<Vec<_>>()
                })
                .await;
            _ = reader.update(cx, |reader, cx| {
                if reader.recording.library.as_ref() != Some(&root)
                    || reader.recording.active.is_some()
                    || reader.recording.starting
                {
                    return;
                }
                for (path, book, config) in ready {
                    reader.start_automatic_refinement(path, book, config, Arc::default(), cx);
                }
            });
        })
        .detach();
    }

    pub(super) fn resume_automatic_refinement(&mut self, cx: &mut Context<Self>) {
        let Some(path) = self.local_path.clone() else {
            return;
        };
        if !sonafolio_recorder::retranscribe::automatic_refinement_pending(&path) {
            return;
        }
        if self.recording.automatic_refinement.contains_key(&path) {
            return;
        }
        if !self.recording.refine_after_recording {
            let _ = sonafolio_recorder::retranscribe::clear_automatic_refinement_pending(&path);
            return;
        }
        if !self.recording.model_guide.scan_ready() {
            self.scan_models(cx);
            return;
        }
        let Some(notebook) = self.notebook.clone() else {
            return;
        };
        let Some(config) = self.recording.refinement_speech_configuration(language(cx)) else {
            return;
        };
        match sonafolio_recorder::retranscribe::automatic_refinement_needed(&path, &config) {
            Ok(true) => self.start_automatic_refinement(path, notebook, config, Arc::default(), cx),
            Ok(false) => {
                let _ = sonafolio_recorder::retranscribe::clear_automatic_refinement_pending(&path);
            }
            Err(error) => {
                if let Some(notice) = clear_invalid_refinement_marker(&path, &error, language(cx)) {
                    self.status = notice;
                    cx.notify();
                }
            }
        }
    }

    fn start_automatic_refinement(
        &mut self,
        path: PathBuf,
        original: Notebook,
        config: Configuration,
        voices: Arc<Vec<sonafolio_recorder::LiveSpeakerSpan>>,
        cx: &mut Context<Self>,
    ) {
        if self.recording.automatic_refinement.contains_key(&path) {
            return;
        }
        let (handle, ticket) = self.assistant_queue.request_front();
        let activity = TranscriptActivity::default();
        self.recording.automatic_refinement.insert(
            path.clone(),
            RefinementJob {
                handle,
                activity: activity.clone(),
            },
        );
        self.watch_transcript_activity(activity.clone(), cx);
        let locale = language(cx);
        cx.spawn(async move |reader, cx| {
            let work_path = path.clone();
            let result = ticket
                .run(
                    &reader,
                    cx,
                    |_| {},
                    move |cancelled| {
                        sonafolio_recorder::retranscribe::retranscribe_after_capture(
                            &work_path,
                            &config,
                            &cancelled,
                            &voices,
                            |event| {
                                update_transcript_activity(&activity, event);
                            },
                        )
                        .map_err(Into::into)
                    },
                )
                .await;
            _ = reader.update(cx, move |reader, cx| {
                let interrupted_for_recording = reader
                    .recording
                    .automatic_refinement
                    .remove(&path)
                    .is_some_and(|job| job.handle.interrupted_by_recording());
                let mut notice = None;
                let (notebook, clear_pending, error) = match result {
                    Ok(Some(result)) => {
                        notice = transcript_notice(&result, locale);
                        let notebook = Notebook::open_version(&path, &result.version).ok();
                        (notebook, true, None)
                    }
                    Ok(None) => (None, true, None),
                    Err(sonafolio_assistant::SummaryError::Cancelled) => (
                        None,
                        !interrupted_for_recording || !reader.recording.refine_after_recording,
                        None,
                    ),
                    Err(sonafolio_assistant::SummaryError::Io(error))
                        if error.kind() == std::io::ErrorKind::Interrupted =>
                    {
                        (
                            None,
                            !interrupted_for_recording || !reader.recording.refine_after_recording,
                            None,
                        )
                    }
                    Err(sonafolio_assistant::SummaryError::Io(error))
                        if error.kind() == std::io::ErrorKind::WouldBlock =>
                    {
                        (None, true, None)
                    }
                    Err(error) => {
                        let notice = match &error {
                            sonafolio_assistant::SummaryError::Io(error) => {
                                refinement_input_notice(error, locale)
                            }
                            _ => None,
                        };
                        (
                            None,
                            !retry_refinement_on_reopen(&error),
                            Some(notice.unwrap_or_else(|| {
                                locale.message(
                                    "automatic-transcript-refinement-failed",
                                    &[("error", error.to_string())],
                                )
                            })),
                        )
                    }
                };
                if notebook.is_some() {
                    let _ = std::fs::remove_file(path.join(DEFERRED));
                }
                if clear_pending {
                    let _ =
                        sonafolio_recorder::retranscribe::clear_automatic_refinement_pending(&path);
                }
                let selected = notebook.as_ref().unwrap_or(&original);
                reader.queue_new_slide_recognition(&path, selected, cx);
                // Speaker assignments would make an interrupted v1 ineligible for retry.
                if !path.join(DEFERRED).is_file() {
                    reader.queue_recording_speakers(&path, selected, cx);
                    reader.queue_automatic_recap(&path, selected, cx);
                }
                if let Some(notebook) = notebook
                    && reader.local_path.as_deref() == Some(path.as_path())
                    && !reader.editing_notebook()
                    && !reader.loading
                    && reader.playback.is_none()
                    && reader
                        .notebook
                        .as_ref()
                        .is_some_and(|current| current.active_version == "v1")
                {
                    reader.show_notebook(notebook);
                }
                if let Some(error) = error {
                    reader.status = error;
                } else if let Some(notice) = notice {
                    reader.status = notice;
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn queue_automatic_recap(&mut self, path: &Path, notebook: &Notebook, cx: &mut Context<Self>) {
        if !self.assistant.enabled
            || !notebook
                .transcript
                .iter()
                .any(|row| !row.marker && !row.text.trim().is_empty())
        {
            return;
        }
        let Some(engine) = self.local_setup.assistant(AssistantTask::Summary) else {
            return;
        };
        let series_templates = self.series_templates.clone();
        let accelerator_root = self
            .local_setup
            .task_accelerator(AssistantTask::Summary, false);
        let job = (path.to_owned(), notebook.active_version.clone());
        if !self.recording.automatic_recaps.insert(job.clone()) {
            return;
        }
        let path = path.to_owned();
        let version = notebook.active_version.clone();
        let library = self.recording.library.clone();
        let locale = language(cx);
        let requested_language = self.assistant.requested_language();
        cx.spawn(async move |reader, cx| {
            // Speaker work yields to assistant tickets. Wait before taking a slot,
            // or a pending diarization pass could never start.
            let (handle, ticket) = loop {
                let Ok(next) = reader.update(cx, |reader, cx| {
                    if !reader.assistant.enabled || reader.recording.library != library {
                        reader.recording.automatic_recaps.remove(&job);
                        cx.notify();
                        return None;
                    }
                    if reader.awaiting_speakers(&path, &version) {
                        if !reader.speaker_detection_running()
                            && !reader.recording.busy_with_audio()
                            && !reader.assistant_queue.has_work()
                        {
                            reader.continue_speaker_detection(cx);
                        }
                        return Some(None);
                    }
                    if reader.slide_recognition.awaiting_text(&path) {
                        return Some(None);
                    }
                    Some(Some(reader.assistant_queue.request()))
                }) else {
                    return;
                };
                match next {
                    Some(Some(slot)) => break slot,
                    None => return,
                    Some(None) => {
                        cx.background_executor()
                            .timer(Duration::from_millis(400))
                            .await
                    }
                }
            };
            let result = ticket
                .run(
                    &reader,
                    cx,
                    |_| {},
                    move |cancelled| {
                        if sonafolio_assistant::recap::has_automatic_draft(&path, &version)? {
                            return Ok(None);
                        }
                        let notebook = Notebook::open(&path)?;
                        if notebook.active_version != version || notebook.archived {
                            return Ok(None);
                        }
                        let template = Notebook::calendar_series_id(&path)
                            .ok()
                            .flatten()
                            .and_then(|id| series_templates.get(&id))
                            .and_then(|s| RecapTemplate::from_key(s))
                            .unwrap_or_default();
                        let previous_structure =
                            crate::notebook_extras::series_layout(&path, &notebook, template);
                        let draft = sonafolio_assistant::litert::automatic_recap(
                            accelerator_root.as_deref(),
                            DraftRequest {
                                session_dir: &path,
                                notebook: &notebook,
                                requested_language,
                                model_path: &engine.model,
                                model_sha256: engine.sha256,
                                model_context: engine.context,
                                template,
                                previous_structure: &previous_structure,
                            },
                            &engine.runtime,
                            cancelled,
                        )?;
                        Ok(Some(draft))
                    },
                )
                .await;
            drop(handle);
            let _ = reader.update(cx, |reader, cx| {
                reader.continue_speaker_detection(cx);
                reader.recording.automatic_recaps.remove(&job);
                if reader.local_path.as_ref() == Some(&job.0)
                    && reader
                        .notebook
                        .as_ref()
                        .is_some_and(|book| book.active_version == job.1)
                {
                    if let Err(error) = &result {
                        if !matches!(error, sonafolio_assistant::SummaryError::Cancelled) {
                            reader.status = super::assistant::assistant_error(error, locale);
                        }
                    } else if let Ok(Some(draft)) = &result {
                        if let Some(extras) = &mut reader.notebook_extras {
                            extras.receive_automatic(draft);
                        }
                        if !reader
                            .overview_preview
                            .as_mut()
                            .is_some_and(|p| p.keep_visible_revision(draft))
                        {
                            reader.overview_preview = None;
                            reader.sync_overview(cx);
                        }
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn start_import(
        &mut self,
        library: PathBuf,
        path: PathBuf,
        decoder: Option<PathBuf>,
        speech: Option<Configuration>,
        cx: &mut Context<Self>,
    ) {
        let recorded_at = match self
            .recording
            .import_details
            .as_ref()
            .map_or(Ok(None), |details| details.recorded_at(cx))
        {
            Ok(value) => value,
            Err(error) => {
                self.status = error.message(language(cx)).into();
                cx.notify();
                return;
            }
        };
        let title = self
            .recording
            .title_input
            .as_ref()
            .map(|input| input.read(cx).value().trim().to_owned());
        let cancelled = Arc::new(AtomicBool::new(false));
        self.recording.job_cancel = Some(Arc::clone(&cancelled));
        let split = self.recording.split_channels;
        let retention = self.recording.audio_retention;
        let collections = self.recording.matter_ids.clone();
        let identity = self.local_identity.clone();
        self.recording.starting = true;
        self.preempt_speaker_detection();
        self.status.clear();
        cx.notify();
        cx.spawn(async move |reader, cx| {
            let result = cx
                .background_spawn(async move {
                    std::fs::create_dir_all(&library)?;
                    let options = ImportOptions {
                        split,
                        ffmpeg: decoder.as_deref(),
                        speech: speech.as_ref(),
                        collection_ids: &collections,
                        retention,
                        identity: Some(&identity),
                        title: title.as_deref(),
                        recorded_at,
                    };
                    let finished = import_media_with_options(&library, &path, options, &cancelled)?;
                    Ok::<_, std::io::Error>((open_folder(&finished.path)?, finished.speech_failure))
                })
                .await;
            _ = reader.update(cx, |reader, cx| {
                reader.recording.starting = false;
                reader.recording.job_cancel = None;
                match result {
                    Ok((folder, notice)) => {
                        reader.recording.visible = false;
                        reader.show(Ok(folder), cx);
                        reader.status = notice
                            .unwrap_or_else(|| language(cx).text("recording-imported").into());
                        reader.queue_automatic_speakers(cx);
                    }
                    Err(error) => {
                        reader.note_io_error(crate::diagnostics::Operation::Import, &error);
                        reader.status = format!(
                            "{} {error}",
                            language(cx).text("could-not-import-recording")
                        )
                    }
                }
                reader.continue_speaker_detection(cx);
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn pause_or_resume(&mut self, cx: &mut Context<Self>) {
        if self.recording.stopping {
            return;
        }
        if let Some(recording) = &self.recording.active {
            let result = match recording.progress().phase {
                Phase::Paused => recording.resume(),
                Phase::Recording => {
                    self.recording.teams_slides.reset(cx);
                    recording.pause()
                }
                _ => return,
            };
            if let Err(error) = result {
                self.status = error.to_string();
            } else {
                self.meeting_mute.reset();
            }
            cx.notify();
        }
    }

    pub(super) fn toggle_recording_microphone(&mut self, cx: &mut Context<Self>) {
        self.set_recording_microphone(None, cx);
    }

    pub(super) fn set_recording_microphone(
        &mut self,
        desired: Option<bool>,
        cx: &mut Context<Self>,
    ) {
        if self.recording.stopping || self.recording.microphone_change.is_some() {
            return;
        }
        let Some(recording) = &self.recording.active else {
            return;
        };
        let progress = recording.progress();
        if !matches!(progress.phase, Phase::Recording | Phase::Paused)
            || progress.microphone_mute_pending
        {
            return;
        }
        let muted = desired.unwrap_or(!progress.microphone_muted);
        if muted == progress.microphone_muted {
            return;
        }
        let reply = match recording.request_microphone_mute(muted) {
            Ok(reply) => reply,
            Err(error) => {
                self.show_microphone_change_error(error, cx);
                return;
            }
        };
        self.meeting_mute.invalidate_reading();
        self.status.clear();
        self.recording.microphone_change = Some(cx.spawn(async move |reader, cx| {
            let result = cx
                .background_spawn(async move {
                    reply.recv().unwrap_or_else(|_| {
                        Err(std::io::Error::other("The recording worker has finished."))
                    })
                })
                .await;
            _ = reader.update(cx, |reader, cx| {
                let task = reader.recording.microphone_change.take();
                if let Err(error) = result
                    && !reader.recording.stopping
                {
                    reader.show_microphone_change_error(error, cx);
                }
                cx.notify();
                if let Some(task) = task {
                    task.detach();
                }
            });
        }));
        cx.notify();
    }

    fn show_microphone_change_error(&mut self, error: std::io::Error, cx: &mut Context<Self>) {
        self.status = language(cx).message(
            "could-not-change-the-microphone",
            &[("error", (error).to_string())],
        );
        cx.notify();
    }

    fn browse_during_recording(&mut self, cx: &mut Context<Self>) {
        if self.recording.live_recording() {
            self.recording.keep_workspace = true;
            self.recording.visible = false;
            cx.notify();
        }
    }

    pub(super) fn show_recording_controls(&mut self, cx: &mut Context<Self>) {
        if self.settings_open {
            self.close_settings(cx);
            if self.settings_open {
                return;
            }
        }
        if self.recording.live_recording() {
            if self.chrome_owns_recording() || !self.recording.has_recording_controls() {
                return;
            }
            self.open_companion(cx);
        }
    }

    pub(super) fn show_recording_details(&mut self, cx: &mut Context<Self>) {
        if self.recording.has_recording_controls() && !self.chrome_owns_recording() {
            self.recording.visible = true;
            cx.notify();
            let main = self.main_window;
            cx.defer(move |app| crate::tray_integration::activate_main_window(main, app));
        }
    }

    pub(super) fn recording_is_saving(&self) -> bool {
        self.recording.stopping
            || (!self.recording.busy_with_audio()
                && self
                    .recording
                    .latest_session
                    .as_ref()
                    .is_some_and(|id| self.recording.saving_session(id)))
    }

    pub(super) fn pending_recordings(&self, cx: &mut Context<Self>) -> Option<gpui::Div> {
        if !self.recording.saving_recordings() {
            return None;
        }
        let mut panel = div().flex().flex_col().gap_1();
        let l = language(cx);
        for (id, job) in &self.recording.saving {
            let transcribing = job
                .worker
                .as_ref()
                .is_some_and(|worker| worker.progress().phase == Phase::Transcribing)
                && !job.cancelled;
            let name = &job.title;
            let phase = l.text(if transcribing {
                "transcribing"
            } else {
                "saving"
            });
            let mut row = crate::controls::action_row()
                .child(div().text_sm().child(format!("{phase}, {name}")));
            if transcribing
                && job.worker.as_ref().is_some_and(|worker| {
                    worker.audio_retention() != AudioRetention::TranscriptOnly
                })
            {
                let session = id.clone();
                row = row.child(button(
                    gpui::SharedString::from(format!("skip-transcription-{id}")),
                    l.text("skip-remaining-transcription").into(),
                    move |r, c| {
                        if let Some(job) = r.recording.saving.get_mut(&session)
                            && let Some(worker) = &job.worker
                        {
                            job.cancelled = true;
                            worker.cancel_transcription();
                            c.notify()
                        }
                    },
                    cx,
                ));
            }
            panel = panel.child(row);
        }
        Some(panel)
    }

    pub(super) fn can_open_saved_recording(&self) -> bool {
        self.recording.saved_recording.is_some()
            && !self.loading
            && !self.recording.visible
            && !self.recording.busy_with_audio()
            && !self.editing_notebook()
            && !self.editing_collection()
            && !self.settings_open
            && self.onboarding.is_none()
            && self.trash_target.is_none()
            && self.export_dialog.is_none()
            && !self.collection_export_running()
            && self.shared_publish.is_none()
    }

    pub(super) fn open_saved_recording(&mut self, cx: &mut Context<Self>) {
        if !self.can_open_saved_recording() {
            return;
        }
        let Some(path) = self.recording.saved_recording.clone() else {
            return;
        };
        self.loading = true;
        self.status.clear();
        cx.notify();
        cx.spawn(async move |reader, cx| {
            let result = cx.background_spawn(async move { open_folder(&path) }).await;
            _ = reader.update(cx, |reader, cx| {
                reader.loading = false;
                if result.is_ok() {
                    reader.recording.saved_recording = None;
                }
                reader.show(result, cx);
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn stop_recording(&mut self, cx: &mut Context<Self>) {
        self.recording_links.clear_stop_confirmation();
        if self.recording.stopping {
            return;
        }
        self.sync_capture_notes(cx);
        if let Some(recording) = &self.recording.active {
            self.recording.teams_slides.reset(cx);
            if let Err(error) = recording.stop() {
                self.status = error.to_string();
            }
            self.recording.stopping = true;
            self.end_meeting_watch(cx);
            self.meeting_mute.reset();
            cx.notify();
        }
    }

    fn mark_note_decision(&mut self, cx: &mut Context<Self>) {
        let Some(pad) = &self.recording.notepad else {
            return;
        };
        let text = pad.text_to_mark(cx).to_owned();
        if !text.is_empty() {
            self.save_capture_moment(MomentKind::Decision, &text, cx);
        }
    }

    fn mark_recording_moment(&mut self, kind: MomentKind, cx: &mut Context<Self>) {
        let Some(input) = self.recording.moment_text.clone() else {
            return;
        };
        let text = input.read(cx).value().to_owned();
        if self.save_capture_moment(kind, &text, cx) {
            input.update(cx, |input, cx| input.clear(cx));
        }
    }

    fn save_capture_moment(
        &mut self,
        kind: MomentKind,
        text: &str,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(recording) = self
            .recording
            .active
            .as_ref()
            .filter(|_| !self.recording.stopping)
        else {
            return false;
        };
        let locale = language(cx);
        let marked = recording.mark_moment(kind, text);
        let saved = marked.is_ok();
        self.status = match marked {
            Ok(at) => locale.message(
                "moment-marked-at",
                &[("value1", (timestamp(at)).to_string())],
            ),
            Err(error) if error.kind() == std::io::ErrorKind::InvalidInput => {
                locale.text("enter-text-for-a-decision-or-action").into()
            }
            Err(error) => locale.message(
                "could-not-mark-this-moment",
                &[("error", (error).to_string())],
            ),
        };
        cx.notify();
        saved
    }

    fn cancel_recording_transcription(&mut self, cx: &mut Context<Self>) {
        if let Some(recording) = &self.recording.active {
            self.recording.transcription_cancelled = true;
            recording.cancel_transcription();
            self.status = language(cx).text("finishing-with-the-saved-audio").into();
            cx.notify();
        }
    }

    pub(super) fn can_close_recording(&mut self, cx: &mut Context<Self>) -> bool {
        if self.recording.saving_recordings() && !self.recording.busy_with_audio() {
            self.status = language(cx).text("saving").into();
            cx.notify();
            return false;
        }
        if self.recording.engines.installing() || self.local_setup.installing() {
            self.status = language(cx)
                .text("finish-or-cancel-engine-installation-before-closing")
                .into();
            cx.notify();
            return false;
        }
        if self.chat_working() {
            self.status = language(cx)
                .text("finish-or-cancel-the-answer-before-closing")
                .into();
            cx.notify();
            return false;
        }
        if self.notebook_drafting() || (self.loading && self.notebook_extras.is_some()) {
            self.status = language(cx)
                .text("finish-or-cancel-the-notebook-task-before")
                .into();
            cx.notify();
            return false;
        }
        if self.export_running() {
            self.status = language(cx)
                .text("finish-or-cancel-the-export-before-closing")
                .into();
            cx.notify();
            return false;
        }
        if self.recording.model_guide.downloading() {
            self.status = language(cx)
                .text("finish-or-cancel-the-model-download-before")
                .into();
            cx.notify();
            return false;
        }
        if self.recording.starting || self.recording.stopping || self.recording.active.is_some() {
            if !self.recording.stopping {
                self.stop_recording(cx);
            }
            self.status = language(cx)
                .text("finish-or-cancel-the-current-audio-task")
                .into();
            cx.notify();
            return false;
        }
        if self.editing_notebook() {
            self.status = language(cx)
                .text("recording-save-or-cancel-the-notebook-edit-before")
                .into();
            cx.notify();
            return false;
        }
        if self.assistant.generating() {
            self.status = language(cx)
                .text("finish-or-cancel-the-summary-before-closing")
                .into();
            cx.notify();
            return false;
        }
        true
    }
}

use sonafolio_recorder::retranscribe::DEFERRED_TRANSCRIPTION as DEFERRED;

fn queue_missing_transcript(
    path: &Path,
    missing: bool,
    cancelled: bool,
    retained: bool,
) -> std::io::Result<bool> {
    if !missing || cancelled || !retained {
        return Ok(false);
    }
    std::fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(path.join(DEFERRED))?
        .sync_all()?;
    Ok(true)
}

#[test]
fn queue_only_missing_requested_transcripts_with_retained_audio() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path();
    assert!(!queue_missing_transcript(path, false, false, true).unwrap());
    assert!(!queue_missing_transcript(path, true, true, true).unwrap());
    assert!(!queue_missing_transcript(path, true, false, false).unwrap());
    assert!(!path.join(DEFERRED).exists());
    assert!(queue_missing_transcript(path, true, false, true).unwrap());
    assert!(path.join(DEFERRED).is_file());
    assert!(queue_missing_transcript(&path.join("absent"), true, false, true).is_err());
}

#[test]
fn live_caption_warning_distinguishes_unavailable_input_from_lost_windows() {
    let mut snapshot = CaptionSnapshot {
        status: CaptionStatus::Degraded,
        captions: Vec::new(),
        dropped_windows: 0,
        pending_windows: 0,
        last_error: Some("offline".into()),
    };
    assert_eq!(caption_warning(&snapshot), "captions-unavailable");
    snapshot.dropped_windows = 1;
    assert_eq!(caption_warning(&snapshot), "live-captions-fell-behind");
    snapshot.dropped_windows = 0;
    snapshot.last_error = None;
    assert_eq!(caption_warning(&snapshot), "caption-gaps");
}
