use super::{
    Reader, appearance::AppearanceSettings, meeting_advisories, recording::AudioPreference,
    recording_indicator::IndicatorSettings, sharing::SharedFolder,
};
use serde::{Deserialize, Serialize};
use sonafolio_notebook::{
    exports::{ExportOptions, TimestampStyle},
    vocabulary::store::user_settings_dir,
};
use sonafolio_recorder::{AudioRetention, LocalIdentity};
use sonafolio_speech::{
    catalog::{AssistantModel, LanguagePreference, ModelChoice, Priority},
    managed_runtime::Compute,
};
use std::{
    fs::{self, File},
    io::{self, Write},
    path::PathBuf,
};

#[derive(Default, Deserialize, Serialize)]
#[serde(default, rename_all = "camelCase")]
pub(super) struct Preferences {
    pub drive_links: super::drive::Links,
    pub appearance: AppearanceSettings,
    pub app_updates: super::app_updates::Settings,
    pub runtime_updates: super::runtime_updates::Settings,
    pub consent_notice: Option<super::onboarding::ConsentNotice>,
    pub series_templates: std::collections::BTreeMap<String, String>,
    pub onboarding_progress: Option<super::onboarding::Progress>,
    pub exclude_app_windows_from_capture: Option<bool>,
    pub recording_library: Option<PathBuf>,
    pub shared_folder: Option<SharedFolder>,
    pub local_identity: LocalIdentity,
    pub microphone_id: Option<String>,
    pub live_captions: Option<bool>,
    pub live_speaker_labels: super::live_speakers::LiveSpeakerMode,
    pub recording_audio: Option<AudioPreference>,
    pub audio_preference_version: u8,
    pub last_recording_audio: Option<AudioPreference>,
    pub accepted_system_audio: bool,
    pub local_setup_pending: bool,
    pub prefer_browser_audio: bool,
    pub recording_indicator: IndicatorSettings,
    pub recording_link_auto_start: bool,
    pub chrome_companion_trust: Vec<String>,
    pub meeting_detection: meeting_advisories::Settings,
    pub meeting_mute_reminders: Option<bool>,
    pub mute_with_meeting: bool,
    pub reminders: super::reminders::Settings,
    pub automatic_speakers: Option<bool>,
    pub speech: RuntimeFiles,
    pub speech_choice: Option<ModelChoice>,
    pub final_speech_choice: Option<ModelChoice>,
    pub speech_language: LanguagePreference,
    pub speech_priority: Priority,
    pub speech_models_dir: Option<PathBuf>,
    pub cpu_only: bool,
    pub speech_compute: Option<Compute>,
    pub ffmpeg: Option<PathBuf>,
    pub summary: RuntimeFiles,
    pub assistant_enabled: Option<bool>,
    pub assistant_compute: Option<Compute>,
    pub assistant_model: Option<AssistantModel>,
    pub assistant_priority: Priority,
    pub semantic_search: SemanticPreferences,
    pub summary_language: Option<String>,
    pub export: ExportOptions,
    pub transcript_timestamps: TimestampStyle,
    pub export_filename_template: Option<String>,
    pub audio_retention: AudioRetention,
    pub refine_after_recording: Option<bool>,
    pub slide_ocr: sonafolio_slide_ocr::Settings,
}

#[derive(Clone, Copy, Deserialize, Serialize)]
#[serde(default, rename_all = "camelCase")]
pub(super) struct SemanticPreferences {
    pub enabled: bool,
}

impl Default for SemanticPreferences {
    fn default() -> Self {
        Self { enabled: true }
    }
}

#[derive(Clone, Default, Deserialize, Serialize)]
#[serde(default, rename_all = "camelCase")]
pub(super) struct RuntimeFiles {
    pub executable: Option<PathBuf>,
    pub model: Option<PathBuf>,
}

impl Preferences {
    pub fn load() -> io::Result<Self> {
        let Some(path) = preference_file() else {
            return Ok(Self::default());
        };
        let file = match File::open(path) {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Self::default()),
            Err(error) => return Err(error),
        };
        serde_json::from_reader(file).map_err(io::Error::other)
    }

    pub(super) fn save(&self) -> io::Result<()> {
        let Some(path) = preference_file() else {
            return Ok(());
        };
        let directory = path.parent().expect("preferences use a directory");
        fs::create_dir_all(directory)?;
        let directory = directory.canonicalize()?;
        let path = directory.join("settings.json");
        let mut file = tempfile::NamedTempFile::new_in(&directory)?;
        serde_json::to_writer_pretty(&mut file, self).map_err(io::Error::other)?;
        file.write_all(b"\n")?;
        file.as_file().sync_all()?;
        file.into_temp_path()
            .persist(path)
            .map_err(|error| error.error)?;
        Ok(())
    }
}

pub(super) fn preference_file() -> Option<PathBuf> {
    user_settings_dir().map(|directory| directory.join("settings.json"))
}

impl Reader {
    pub(super) fn save_preferences(&mut self) {
        if let Err(error) = self.try_save_preferences() {
            self.status = self.appearance.language.resolve().message(
                "could-not-save-your-app-settings",
                &[("error", (error).to_string())],
            );
        }
    }

    pub(super) fn try_save_preferences(&self) -> io::Result<()> {
        self.current_preferences().save()
    }

    pub(super) fn current_preferences(&self) -> Preferences {
        let mut current = Preferences {
            drive_links: self.drive.links.clone(),
            series_templates: self.series_templates.clone(),
            appearance: self.appearance,
            app_updates: self.app_updates.settings.clone(),
            runtime_updates: self.runtime_updates.settings.clone(),
            consent_notice: self.consent_notice.clone(),
            onboarding_progress: self
                .onboarding
                .as_ref()
                .map(super::onboarding::Onboarding::progress),
            exclude_app_windows_from_capture: Some(self.exclude_app_windows_from_capture),
            recording_indicator: self.recording_indicator,
            local_identity: self.local_identity.clone(),
            recording_link_auto_start: self.recording_links.auto_start,
            chrome_companion_trust: self.companion.trusted.clone(),
            meeting_detection: self.meeting_advisories.settings.clone(),
            meeting_mute_reminders: Some(self.meeting_mute.enabled),
            mute_with_meeting: self.meeting_mute.auto_mute,
            reminders: self.reminders.settings.clone(),
            export: self.export_options,
            transcript_timestamps: self.transcript_timestamps,
            export_filename_template: Some(self.export_filename_template.clone()),
            automatic_speakers: Some(self.speakers.automatic),
            slide_ocr: self.slide_recognition.settings.clone(),
            shared_folder: self.shared_folder.clone(),
            ..Preferences::default()
        };
        self.recording.save_to(&mut current);
        self.assistant.save_to(&mut current);
        self.local_setup.save_to(&mut current);
        current
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{assistant::AssistantPanel, recording::RecordingPanel};

    #[test]
    fn serialized_independent_choices_round_trip() {
        let preferences = Preferences {
            speech_choice: Some(ModelChoice::Family(
                sonafolio_speech::catalog::Family::Turbo,
            )),
            final_speech_choice: Some(ModelChoice::Family(
                sonafolio_speech::catalog::Family::Small,
            )),
            ..Preferences::default()
        };
        let value = serde_json::to_value(&preferences).unwrap();
        let decoded: Preferences = serde_json::from_value(value).unwrap();
        assert_eq!(decoded.speech_choice, preferences.speech_choice);
        assert_eq!(decoded.final_speech_choice, preferences.final_speech_choice);
    }

    #[test]
    fn refinement_defaults_on_but_respects_a_saved_opt_out() {
        let legacy: Preferences = serde_json::from_str("{}").unwrap();
        assert!(RecordingPanel::from_preferences(&legacy).refine_after_recording);
        let explicit: Preferences =
            serde_json::from_str(r#"{"refineAfterRecording":false}"#).unwrap();
        assert!(!RecordingPanel::from_preferences(&explicit).refine_after_recording);
    }

    #[test]
    fn assistant_defaults_on_and_preserves_an_explicit_off_setting() {
        let legacy: Preferences = serde_json::from_str("{}").unwrap();
        assert!(AssistantPanel::from_preferences(&legacy).enabled);

        let mut disabled: Preferences =
            serde_json::from_str(r#"{"assistantEnabled":false}"#).unwrap();
        let assistant = AssistantPanel::from_preferences(&disabled);
        assert!(!assistant.enabled);
        assistant.save_to(&mut disabled);
        let encoded = serde_json::to_string(&disabled).unwrap();
        let decoded: Preferences = serde_json::from_str(&encoded).unwrap();
        assert!(!AssistantPanel::from_preferences(&decoded).enabled);
    }

    #[test]
    fn retired_remote_connections_are_ignored_when_loading_preferences() {
        let preferences: Preferences = serde_json::from_str(
            r#"{
                "assistantEnabled": true,
                "remoteInference": {
                    "assistant": {"enabled": true, "address": "https://assistant.example"},
                    "transcription": {"enabled": true, "address": "https://speech.example"}
                }
            }"#,
        )
        .unwrap();
        assert!(AssistantPanel::from_preferences(&preferences).enabled);
        assert!(
            serde_json::to_value(preferences)
                .unwrap()
                .get("remoteInference")
                .is_none()
        );
    }

    #[test]
    fn audio_retention_defaults_for_existing_preferences_and_round_trips() {
        let legacy: Preferences = serde_json::from_str("{}").unwrap();
        assert_eq!(legacy.audio_retention, AudioRetention::Flac);

        let preferences = Preferences {
            audio_retention: AudioRetention::TranscriptOnly,
            ..Preferences::default()
        };
        let encoded = serde_json::to_string(&preferences).unwrap();
        let decoded: Preferences = serde_json::from_str(&encoded).unwrap();
        assert_eq!(decoded.audio_retention, AudioRetention::TranscriptOnly);
    }

    #[test]
    fn meeting_audio_defaults_preserve_existing_capture_choices() {
        for (input, outcome) in [
            ("{}", AudioPreference::Automatic),
            (r#"{"preferBrowserAudio":true}"#, AudioPreference::Browser),
            (
                r#"{"preferBrowserAudio":true,"recordingAudio":"automatic"}"#,
                AudioPreference::Automatic,
            ),
        ] {
            let mut preferences: Preferences = serde_json::from_str(input).unwrap();
            let recording = RecordingPanel::from_preferences(&preferences);
            assert_eq!(recording.default_meeting_audio(), outcome);
            recording.save_to(&mut preferences);
            let encoded = serde_json::to_string(&preferences).unwrap();
            let decoded: Preferences = serde_json::from_str(&encoded).unwrap();
            assert_eq!(decoded.recording_audio, Some(outcome));
            assert_eq!(
                decoded.prefer_browser_audio,
                outcome == AudioPreference::Browser
            );
        }
    }

    #[test]
    fn legacy_microphone_moves_to_automatic_once_and_requires_scope_review() {
        for old in [AudioPreference::Microphone, AudioPreference::Automatic] {
            let mut preferences = Preferences {
                recording_audio: Some(old),
                last_recording_audio: Some(old),
                accepted_system_audio: true,
                ..Preferences::default()
            };
            let mut panel = RecordingPanel::from_preferences(&preferences);
            assert_eq!(panel.default_meeting_audio(), AudioPreference::Automatic);
            panel.save_to(&mut preferences);
            assert!(!preferences.accepted_system_audio);
            assert!(preferences.last_recording_audio.is_none());
            panel.set_default_meeting_audio(AudioPreference::Microphone);
            panel.save_to(&mut preferences);
            let restored = RecordingPanel::from_preferences(&preferences);
            assert_eq!(
                restored.default_meeting_audio(),
                AudioPreference::Microphone
            );
        }
    }

    #[test]
    fn quick_record_scope_round_trips() {
        let preferences = Preferences {
            audio_preference_version: 1,
            last_recording_audio: Some(AudioPreference::Automatic),
            accepted_system_audio: true,
            ..Preferences::default()
        };
        let encoded = serde_json::to_string(&preferences).unwrap();
        let decoded: Preferences = serde_json::from_str(&encoded).unwrap();
        let panel = RecordingPanel::from_preferences(&decoded);
        let mut saved = Preferences::default();
        panel.save_to(&mut saved);
        assert_eq!(saved.last_recording_audio, Some(AudioPreference::Automatic));
        assert!(saved.accepted_system_audio);
    }

    #[test]
    fn interrupted_setup_intent_survives_preferences_round_trip() {
        let preferences = Preferences {
            local_setup_pending: true,
            ..Preferences::default()
        };
        let encoded = serde_json::to_string(&preferences).unwrap();
        let decoded: Preferences = serde_json::from_str(&encoded).unwrap();
        let setup = super::super::runtime_setup::LocalSetup::from_preferences(&decoded);
        let mut saved = Preferences::default();
        setup.save_to(&mut saved);
        assert!(saved.local_setup_pending);
    }
}
