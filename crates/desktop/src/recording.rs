use super::{
    OpenedFolder, Reader,
    assistant_queue::Waiting,
    button,
    meeting_advisories::{DetectedApp, app_key},
    model_guide::{ModelGuide, parakeet_configuration, whisper_configuration},
    notebook_extras::moment_action,
    open_folder,
    preferences::{Preferences, RuntimeFiles},
    recording_indicator::microphone_button,
    remote_inference::{self, Work},
    settings::option,
    speech_engines::{Engine, SpeechEngines, describe_backend},
    text_entry::{TextEntry, multiline::MultilineTextInput},
    timestamp,
};
use crate::appearance::{Language, colors, language};
use gpui::{
    AnyElement, ClipboardItem, Context, Entity, FontWeight, PathPromptOptions, Role, Task, div,
    prelude::*,
};
use localscribe_notebook::{
    MomentKind, Notebook,
    matters::{self, MatterIndexEntry},
};
use localscribe_recorder::{
    AudioRetention, CaptionSnapshot, CaptionSource, CaptionStatus, ImportOptions,
    MicrophoneInventory, Phase, Recording, RecordingOptions, RemoteAudio, RemoteChange,
    RemoteTarget, import_media_with_options, microphones, running_processes, supports_system_audio,
};
use localscribe_speech::{
    Configuration,
    catalog::{Family, LanguagePreference, ModelChoice, model_family},
    has_coreml_encoder, has_vitisai_encoder,
    managed_runtime::Compute,
    supports_mlx,
};
use std::{
    path::{Path, PathBuf},
    sync::{
        Arc,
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
    std::env::var_os("LOCALSCRIBE_RECORDINGS")
        .map(PathBuf::from)
        .or(opened)
        .or_else(|| {
            std::env::var_os(if cfg!(target_os = "windows") {
                "USERPROFILE"
            } else {
                "HOME"
            })
            .map(|home| localscribe_notebook::default_library(&PathBuf::from(home)))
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
    Some(locale.pick(
        format!("This folder can sync recordings through {provider}. Choose a local folder to keep active recordings on this computer."),
        format!("Ce dossier peut synchroniser les enregistrements via {provider}. Choisissez un dossier local pour garder les enregistrements en cours sur cet ordinateur."),
    ))
}

#[derive(Default)]
pub(super) struct RecordingPanel {
    pub visible: bool,
    starting: bool,
    stopping: bool,
    keep_workspace: bool,
    setup_options: bool,
    saved_recording: Option<PathBuf>,
    pub(super) library: Option<PathBuf>,
    title_input: Option<Entity<TextEntry>>,
    collection_choices: Vec<MatterIndexEntry>,
    collection_menu: bool,
    matter_ids: Vec<String>,
    microphone: Option<String>,
    microphone_inventory: Option<MicrophoneInventory>,
    microphone_menu: bool,
    scanning_microphones: bool,
    microphone_error: Option<String>,
    live_captions: bool,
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
    show_audio_switch: bool,
    audio_change: Option<Task<()>>,
    confirm_system_audio: Option<AudioSwitch>,
    reported_remote: Option<RemoteAudio>,
    browser_companion: bool,
    show_legacy_pairing: bool,
    process_choices: Option<AppChoices>,
    executable: Option<PathBuf>,
    other_speech: RuntimeFiles,
    pub(super) model: Option<PathBuf>,
    pub(super) model_guide: ModelGuide,
    pub(super) engines: SpeechEngines,
    mlx: bool,
    pub(super) active: Option<Recording>,
    pub(super) teams_slides: crate::teams_slides::TeamsSlidesPanel,
    pub(super) speaker_cues: crate::live_speakers::SpeakerCuePanel,
    microphone_change: Option<Task<()>>,
    moment_text: Option<Entity<MultilineTextInput>>,
    more_markers: bool,
    notepad: Option<notepad::CapturePad>,
    setup: AudioSetup,
    import_file: Option<PathBuf>,
    import_details: Option<import_details::ImportDetails>,
    split_channels: bool,
    audio_retention: AudioRetention,
    job_cancel: Option<Arc<AtomicBool>>,
    remote_transcription: Option<RemoteTranscriptionChoice>,
    automatic_refinement: Option<PathBuf>,
}

struct RemoteTranscriptionChoice {
    model: Entity<TextEntry>,
    language: LanguagePreference,
}

struct AudioSwitch {
    selection: MeetingAudio,
    resolved: ResolvedAudio,
}

fn quick_scope_allowed(target: RemoteTarget, accepted_system_audio: bool) -> bool {
    target != RemoteTarget::System || accepted_system_audio
}

#[cfg(test)]
mod quick_start_tests {
    use super::*;

    #[test]
    fn quick_start_requires_previous_system_audio_acceptance() {
        assert!(!quick_scope_allowed(RemoteTarget::System, false));
        assert!(quick_scope_allowed(RemoteTarget::System, true));
        assert!(quick_scope_allowed(RemoteTarget::Process(42), false));
        assert!(quick_scope_allowed(RemoteTarget::Browser, false));
        assert!(quick_scope_allowed(RemoteTarget::None, false));
    }
}

enum TranscriptionTarget {
    Local(Configuration),
    Remote {
        route: remote_inference::Route,
        model: String,
        language: LanguagePreference,
    },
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
    Executable,
    Model,
    Audio,
}

pub(super) fn render_audio_preference(
    id: &'static str,
    current: AudioPreference,
    select: impl Fn(&mut Reader, AudioPreference, &mut Context<Reader>) + Clone + 'static,
    cx: &mut Context<Reader>,
) -> impl IntoElement {
    let locale = language(cx);
    let current = current.available();
    div()
        .flex()
        .flex_col()
        .gap_2()
        .child(locale.pick("Default meeting audio", "Audio de réunion par défaut"))
        .child(render_audio_choices(id, Some(current), select, cx))
        .when_some(current.disclosure(locale), |panel, disclosure| {
            panel.child(audio_source_status(
                "default-meeting-audio-disclosure",
                disclosure.to_owned(),
            ))
        })
}

fn render_audio_choices(
    id: &'static str,
    current: Option<AudioPreference>,
    select: impl Fn(&mut Reader, AudioPreference, &mut Context<Reader>) + Clone + 'static,
    cx: &mut Context<Reader>,
) -> impl IntoElement {
    let locale = language(cx);
    let mut row = div().flex().flex_wrap().gap_2();
    for (index, choice) in AudioPreference::ALL.into_iter().enumerate() {
        if choice.supports_platform() {
            let select = select.clone();
            row = row.child(option(
                (id, index),
                choice.label(locale),
                current == Some(choice),
                move |reader, cx| select(reader, choice, cx),
                cx,
            ));
        }
    }
    row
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
        let mlx = preferences.use_mlx && supports_mlx();
        let (whisper, mlx_files) = match &preferences.mlx_speech {
            Some(mlx_files) => (preferences.speech.clone(), mlx_files.clone()),
            None if preferences.use_mlx => (RuntimeFiles::default(), preferences.speech.clone()),
            None => (preferences.speech.clone(), RuntimeFiles::default()),
        };
        let (active, other_speech) = if mlx {
            (mlx_files, whisper)
        } else {
            (whisper, mlx_files)
        };
        let model_guide = ModelGuide::from_preferences(preferences, active.model.as_deref());
        let compute = preferences
            .speech_compute
            .unwrap_or(if preferences.cpu_only {
                Compute::Cpu
            } else {
                Compute::Automatic
            });
        Self {
            library: preferences.recording_library.clone(),
            microphone: preferences.microphone_id.clone(),
            live_captions: preferences.live_captions.unwrap_or(true),
            audio_retention: preferences.audio_retention,
            default_meeting_audio: preferences.recording_audio.unwrap_or(
                if preferences.prefer_browser_audio {
                    AudioPreference::Browser
                } else {
                    AudioPreference::Automatic
                },
            ),
            last_recording_audio: preferences.last_recording_audio,
            accepted_system_audio: preferences.accepted_system_audio,
            quick_start: false,
            executable: active.executable,
            model: active.model,
            other_speech,
            model_guide,
            mlx,
            engines: SpeechEngines::from_preference(compute),
            ..Self::default()
        }
    }

    pub fn save_to(&self, preferences: &mut Preferences) {
        preferences.recording_library = self.library.clone();
        preferences.microphone_id = self.microphone.clone();
        preferences.live_captions = Some(self.live_captions);
        preferences.recording_audio = Some(self.default_meeting_audio);
        preferences.last_recording_audio = self.last_recording_audio;
        preferences.accepted_system_audio = self.accepted_system_audio;
        preferences.prefer_browser_audio = self.default_meeting_audio == AudioPreference::Browser;
        preferences.audio_retention = self.audio_retention;
        let active = RuntimeFiles {
            executable: self.executable.clone(),
            model: self.model.clone(),
        };
        if self.mlx {
            preferences.speech = self.other_speech.clone();
            preferences.mlx_speech = Some(active);
        } else {
            preferences.speech = active;
            preferences.mlx_speech = Some(self.other_speech.clone());
        }
        preferences.cpu_only = self.engines.preference == Compute::Cpu;
        preferences.speech_compute = Some(self.engines.preference);
        preferences.use_mlx = self.mlx;
        self.model_guide.save_to(preferences);
    }

    pub fn custom_whisper(&self) -> Option<&Path> {
        if self.mlx {
            &self.other_speech.executable
        } else {
            &self.executable
        }
        .as_deref()
    }

    pub fn model_runtime(&self) -> (bool, Compute) {
        let compute = if self.mlx {
            Compute::Metal
        } else {
            self.engines
                .resolve(self.custom_whisper())
                .map_or(Compute::Cpu, |engine| engine.backend)
        };
        (self.mlx, compute)
    }

    fn resolve_whisper(&self) -> Option<Engine> {
        if self.mlx {
            self.executable
                .clone()
                .or_else(|| std::env::var_os("LOCALSCRIBE_MLX_PYTHON").map(PathBuf::from))
                .filter(|path| path.is_absolute() && path.is_file())
                .map(|path| Engine {
                    path,
                    backend: Compute::Metal,
                })
        } else {
            self.engines.resolve(self.custom_whisper())
        }
    }

    pub fn calibration_engines(&self) -> Vec<Engine> {
        if self.mlx {
            self.resolve_whisper().into_iter().collect()
        } else {
            self.engines.calibration_engines(self.custom_whisper())
        }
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
            AudioRetention::Flac => locale.pick(
                "FLAC · lossless compressed audio",
                "FLAC · audio compressé sans perte",
            ),
            AudioRetention::Wav => locale.pick(
                "WAV · lossless, larger files",
                "WAV · sans perte, fichiers plus volumineux",
            ),
            AudioRetention::TranscriptOnly => locale.pick(
                "Transcript only · no saved playback audio",
                "Transcription uniquement · sans piste audio de lecture enregistrée",
            ),
        };
        let label = locale.pick(
            format!("New recordings and imports · {choice}"),
            format!("Nouveaux enregistrements et imports · {choice}"),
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
                    element.child(div().text_sm().child(locale.pick(
                        "The imported source file is kept unchanged for reference.",
                        "Le fichier source importé reste inchangé pour référence.",
                    )))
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

    pub(super) fn assistant_wait(&self) -> Option<Waiting> {
        if self.stopping {
            Some(Waiting::SavingRecording)
        } else {
            self.busy_with_audio().then_some(Waiting::Recording)
        }
    }

    pub(super) fn live_recording(&self) -> bool {
        matches!(&self.setup, AudioSetup::Record) && self.busy_with_audio()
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
            && !progress.microphone_mute_pending
            && !progress.microphone_device_muted)
            .then_some(progress.microphone_muted)
    }

    pub fn render_microphone(&self, cx: &mut Context<Reader>) -> impl IntoElement {
        let locale = language(cx);
        let inventory = self.microphone_inventory.as_ref();
        let default = locale.pick("System default", "Par défaut du système");
        let system_default = inventory
            .and_then(|devices| devices.default.as_ref())
            .map_or_else(
                || default.to_owned(),
                |device| format!("{default} · {}", device.name),
            );
        let selected = match &self.microphone {
            Some(id) => inventory
                .and_then(|devices| devices.microphones.iter().find(|device| &device.id == id))
                .map_or_else(
                    || {
                        locale
                            .pick("Saved microphone", "Microphone enregistré")
                            .to_owned()
                    },
                    |device| device.display_name.clone(),
                ),
            None => system_default.clone(),
        };
        let mut panel = div().flex().flex_col().gap_2().child(
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap_2()
                .child("Microphone")
                .child(button(
                    "choose-microphone",
                    selected,
                    Reader::toggle_microphone_menu,
                    cx,
                )),
        );
        if !self.microphone_menu {
            return panel;
        }
        let mut choices = div().flex().flex_wrap().gap_2();
        if self.microphone.is_some() {
            choices = choices.child(button(
                "microphone-default",
                system_default,
                |reader, cx| reader.set_microphone(None, cx),
                cx,
            ));
        }
        if let Some(inventory) = inventory {
            for (index, device) in inventory.microphones.iter().enumerate() {
                if self.microphone.as_ref() == Some(&device.id) {
                    continue;
                }
                let id = device.id.clone();
                choices = choices.child(button(
                    ("microphone-device", index),
                    device.display_name.clone(),
                    move |reader, cx| reader.set_microphone(Some(id.clone()), cx),
                    cx,
                ));
            }
        }
        if self.scanning_microphones {
            choices = choices.child(
                div()
                    .id("microphone-search")
                    .role(Role::Status)
                    .child(locale.pick("Looking for microphones…", "Recherche de microphones…")),
            );
        } else {
            choices = choices.child(button(
                "microphone-refresh",
                locale
                    .pick("Refresh microphones", "Actualiser les microphones")
                    .into(),
                Reader::refresh_microphones,
                cx,
            ));
            if let Some(error) = &self.microphone_error {
                choices = choices.child(
                    div()
                        .id("microphone-inventory-error")
                        .role(Role::Status)
                        .child(locale.pick(
                            format!("Could not list microphones. {error}"),
                            format!("Impossible de lister les microphones. {error}"),
                        )),
                );
            } else if inventory.is_some_and(|devices| devices.microphones.is_empty()) {
                choices = choices.child(
                    div()
                        .id("microphone-inventory-empty")
                        .role(Role::Status)
                        .child(locale.pick("No microphone found.", "Aucun microphone trouvé.")),
                );
            } else if let Some(id) = &self.microphone
                && inventory.is_some_and(|devices| {
                    !devices.microphones.iter().any(|device| &device.id == id)
                })
            {
                choices = choices.child(div().id("microphone-inventory-missing").role(Role::Status).child(locale.pick(
                    "Saved microphone unavailable. Recording will use the system default.",
                    "Le microphone enregistré est indisponible. L’enregistrement utilisera le microphone par défaut.",
                )));
            }
        }
        panel = panel.child(choices);
        panel
    }

    pub fn live_caption_option(&self, cx: &mut Context<Reader>) -> impl IntoElement {
        let locale = language(cx);
        let label = if self.live_captions {
            locale.pick("Live captions on", "Sous-titres en direct activés")
        } else {
            locale.pick(
                "Transcribe after recording",
                "Transcrire après l’enregistrement",
            )
        };
        button(
            "toggle-live-captions",
            label.into(),
            Reader::toggle_live_captions,
            cx,
        )
    }

    fn render_collection_picker(&self, cx: &mut Context<Reader>) -> impl IntoElement {
        let t = language(cx);
        let count = self.matter_ids.len();
        let label = if count == 0 {
            t.pick("Choose collections", "Choisir des collections")
                .to_owned()
        } else {
            t.pick(
                format!("Collections selected · {count}"),
                format!("Collections sélectionnées · {count}"),
            )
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
                let mut label = collection.name.clone();
                if self.matter_ids.contains(&id) {
                    label.push_str(t.pick(" · Selected", " · Sélectionnée"));
                }
                list = list.child(button(
                    ("capture-collection-choice", index),
                    label,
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
        if self.model_guide.choice == ModelChoice::AudioOnly {
            return Ok(None);
        }
        let live = self.needs_live_transcription();
        let dual_stage_live = matches!(&self.setup, AudioSetup::Record)
            && self.audio_retention != AudioRetention::TranscriptOnly;
        let automatic = self.model_guide.choice == ModelChoice::Automatic;
        if let Some((mut configuration, engine)) = (if automatic && dual_stage_live {
            self.model_guide.automatic_configuration(true)
        } else {
            self.model_guide.calibrated_configuration(live)
        }) && self.configuration_available(&configuration, engine.as_ref())
        {
            if let Some(engine) = engine.as_ref().filter(|_| !self.mlx) {
                configuration.fallbacks = self.engines.fallbacks(engine);
            }
            return Ok(Some(configuration));
        }
        let (model, family) =
            self.model_guide
                .model_file(self.model.as_deref(), self.mlx, locale)?;
        if family == Some(Family::Parakeet) {
            let (helper, directory) = self.model_guide.parakeet_runtime().ok_or_else(|| {
                locale
                    .pick(
                        "The Parakeet CPU engine is unavailable.",
                        "Le moteur CPU de Parakeet est indisponible.",
                    )
                    .to_owned()
            })?;
            return Ok(Some(parakeet_configuration(helper, directory, model)));
        }
        let engine = (if self.mlx {
            self.resolve_whisper()
        } else {
            self.engines
                .resolve_for_model(self.custom_whisper(), &model)
        })
        .ok_or_else(|| {
            locale
                .pick(
                    "Choose a transcription engine before proceeding.",
                    "Choisissez un moteur de transcription pour continuer.",
                )
                .to_owned()
        })?;
        if engine.backend == Compute::Npu && !has_vitisai_encoder(&model) {
            return Err(locale.pick(
                "Choose Whisper weights with the matching Ryzen AI encoder file alongside them.",
                "Choisissez des poids Whisper accompagnés du fichier d’encodeur Ryzen AI correspondant.",
            ).into());
        }
        if engine.backend == Compute::CoreMl && !has_coreml_encoder(&model) {
            return Err(locale.pick(
                "Download the matching Core ML encoder for these Whisper weights, or choose another transcription engine.",
                "Téléchargez l’encodeur Core ML correspondant à ces poids Whisper, ou choisissez un autre moteur de transcription.",
            ).into());
        }
        if matches!(engine.backend, Compute::OpenVinoNpu | Compute::OpenVinoGpu)
            && !localscribe_speech::openvino::model_is_installed(&model)
        {
            return Err(locale.pick(
                "Download the matching OpenVINO Base or Small model from Transcription models.",
                "Téléchargez le modèle OpenVINO Base ou Small correspondant dans les modèles de transcription.",
            ).into());
        }
        let model = if engine.backend == Compute::FastFlowLmNpu {
            self.engines.fastflowlm_model_directory().unwrap_or(model)
        } else {
            model
        };
        let mut configuration =
            whisper_configuration(&engine, model, self.mlx, self.model_guide.language_code());
        if !self.mlx {
            configuration.fallbacks = self.engines.fallbacks(&engine);
        }
        Ok(Some(configuration))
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
            configuration.executable != engine.path || !self.engines.engine_is_active(engine)
        }) {
            return false;
        }
        let required_backend = match &configuration.runtime {
            localscribe_speech::Runtime::WhisperCppCoreMl => Some(Compute::CoreMl),
            localscribe_speech::Runtime::WhisperCppVitisAi => Some(Compute::Npu),
            localscribe_speech::Runtime::FastFlowLmWhisper => Some(Compute::FastFlowLmNpu),
            localscribe_speech::Runtime::WhisperOpenVino { device } => Some(match device {
                localscribe_speech::openvino::OpenVinoDevice::Npu => Compute::OpenVinoNpu,
                localscribe_speech::openvino::OpenVinoDevice::Gpu => Compute::OpenVinoGpu,
            }),
            _ => None,
        };
        if required_backend.is_some_and(|backend| {
            !engine.is_some_and(|engine| {
                engine.backend == backend && self.engines.engine_is_active(engine)
            })
        }) {
            return false;
        }
        let model_available = match &configuration.runtime {
            localscribe_speech::Runtime::Parakeet { directory } => directory.is_dir(),
            localscribe_speech::Runtime::MlxWhisper => configuration.model.is_dir(),
            localscribe_speech::Runtime::FastFlowLmWhisper => true,
            _ => configuration.model.is_file(),
        };
        if !model_available {
            return false;
        }
        match &configuration.runtime {
            localscribe_speech::Runtime::WhisperCppVitisAi => {
                localscribe_speech::has_vitisai_encoder(&configuration.model)
            }
            localscribe_speech::Runtime::WhisperCppCoreMl => {
                localscribe_speech::has_coreml_encoder(&configuration.model)
            }
            localscribe_speech::Runtime::WhisperOpenVino { .. } => {
                localscribe_speech::openvino::model_is_installed(&configuration.model)
            }
            _ => true,
        }
    }

    pub(super) fn selected_microphone_id(&self) -> Option<String> {
        self.microphone.clone()
    }

    pub(super) fn default_meeting_audio(&self) -> AudioPreference {
        self.default_meeting_audio
    }

    pub(super) fn set_default_meeting_audio(&mut self, preference: AudioPreference) {
        self.default_meeting_audio = preference;
    }

    fn render_meeting_audio_picker(
        &self,
        live: bool,
        cx: &mut Context<Reader>,
    ) -> impl IntoElement {
        let locale = language(cx);
        let preference = self.meeting_audio.preference();
        let mut panel = div().flex().flex_col().gap_2().child(
            div()
                .flex()
                .flex_col()
                .gap_2()
                .child(locale.pick("Meeting audio", "Audio de la réunion"))
                .child(render_audio_choices(
                    "capture-source",
                    preference,
                    Reader::choose_meeting_audio,
                    cx,
                ))
                .when_some(
                    preference.and_then(|choice| {
                        if live && choice == AudioPreference::Browser {
                            Some(locale.pick(
                                "Pair the Chrome meeting tab after switching.",
                                "Associez l’onglet de réunion Chrome après le changement.",
                            ))
                        } else {
                            choice.disclosure(locale)
                        }
                    }),
                    |row, disclosure| {
                        row.child(audio_source_status(
                            "capture-source-disclosure",
                            disclosure.to_owned(),
                        ))
                    },
                )
                .when(
                    !live && preference == Some(AudioPreference::Automatic),
                    |row| {
                        let source = self.automatic_route.as_ref().map_or_else(
                            || {
                                locale
                                    .pick(
                                        "Checking playback apps…",
                                        "Vérification des applications qui lisent du son…",
                                    )
                                    .into()
                            },
                            |route| {
                                let source = route.description(locale);
                                locale.pick(
                                    format!("If you start now · {source}"),
                                    format!("Si vous commencez maintenant · {source}"),
                                )
                            },
                        );
                        row.child(audio_source_status("capture-automatic-preview", source))
                    },
                ),
        );
        if supports_system_audio() {
            let selected = self.meeting_audio.process().map(|process| {
                format!(
                    "{} · {} ({})",
                    locale.pick("Recording app", "Application enregistrée"),
                    process.name,
                    process.pid
                )
            });
            let mut apps = div().flex().flex_col().gap_2().child(button(
                "capture-apps",
                locale
                    .pick(
                        "Find apps playing audio",
                        "Rechercher les applications qui lisent du son",
                    )
                    .into(),
                Reader::find_meeting_apps,
                cx,
            ));
            if cfg!(any(windows, target_os = "macos")) {
                apps = apps.child(button(
                    "capture-apps-teams",
                    locale
                        .pick("Find Teams desktop audio", "Rechercher l’audio de Teams")
                        .into(),
                    Reader::find_teams_audio,
                    cx,
                ));
            }
            if let Some(selected) = selected {
                apps = apps.child(
                    div()
                        .flex()
                        .gap_2()
                        .items_center()
                        .child(audio_source_status("capture-selected-app", selected))
                        .child(button(
                            "capture-clear-app",
                            locale.pick("Clear app", "Effacer l’application").into(),
                            Reader::clear_capture_app,
                            cx,
                        )),
                );
            }
            if self.app_scan.is_some() {
                apps = apps.child(audio_source_status(
                    "capture-app-scan",
                    locale
                        .pick(
                            "Checking playback apps…",
                            "Vérification des applications qui lisent du son…",
                        )
                        .into(),
                ));
            }
            if let Some(choices) = &self.process_choices {
                if choices.playback_unavailable {
                    apps = apps.child(audio_source_status(
                        "capture-app-scan-unavailable",
                        locale.pick(
                            "Playback apps could not be checked. Running Zoom and Webex apps may still be listed.",
                            "Impossible de vérifier quelles applications lisent du son. Zoom et Webex peuvent apparaître s’ils sont ouverts.",
                        ).into(),
                    ));
                } else if choices.isolated.is_empty() && choices.shared.is_empty() {
                    apps = apps.child(div().text_sm().child(if choices.teams_search && cfg!(windows) { locale.pick(
                        "No visible Teams window found. Open Teams and search again.",
                        "Aucune fenêtre Teams visible. Ouvrez Teams et relancez la recherche.",
                    ) } else { locale.pick(
                        "Start playing audio in the app you want to capture, then search again.",
                        "Lancez la lecture du son dans l’application à enregistrer, puis relancez la recherche.",
                    ) }));
                }
                for choice in &choices.isolated {
                    let process = &choice.process;
                    let pid = process.pid;
                    apps = apps.child(button(
                        ("capture-app", pid),
                        format!(
                            "{}{} · {} {}",
                            process.name,
                            choice
                                .window_title()
                                .map_or_else(String::new, |title| format!(" · {title}")),
                            locale.pick("process", "processus"),
                            pid
                        ),
                        move |reader, cx| reader.choose_capture_app(pid, cx),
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
                        locale.pick(
                            format!("Shared playback · {names}. Choose System audio to capture it, or pair a Chrome meeting tab."),
                            format!("Audio partagé · {names}. Choisissez l’audio système ou associez un onglet de réunion Chrome."),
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
        self.automatic_route = None;
        self.playback_scan = None;
        self.app_scan = None;
        self.process_choices = None;
    }

    fn render_live_audio_switch(&self, cx: &mut Context<Reader>) -> impl IntoElement {
        let locale = language(cx);
        let panel = div().flex().flex_col().gap_2();
        if self.audio_change.is_some() {
            return panel.child(audio_source_status(
                "capture-switching-audio",
                locale
                    .pick(
                        "Changing meeting audio…",
                        "Changement de l’audio de réunion…",
                    )
                    .into(),
            ));
        }
        if self.confirm_system_audio.is_some() {
            let warning = locale.pick(
                "System audio can include other apps and notifications. Use it for this recording?",
                "L’audio système peut inclure d’autres applications et des notifications. L’utiliser pour cet enregistrement ?",
            );
            return panel
                .child(
                    div()
                        .id("capture-system-audio-confirmation")
                        .role(Role::Alert)
                        .aria_label(warning)
                        .child(warning),
                )
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .gap_2()
                        .child(button(
                            "capture-confirm-system-audio",
                            locale
                                .pick("Use system audio", "Utiliser l’audio système")
                                .into(),
                            Reader::confirm_switch_to_system_audio,
                            cx,
                        ))
                        .child(button(
                            "capture-cancel-system-audio",
                            locale.pick("Cancel", "Annuler").into(),
                            Reader::cancel_switch_to_system_audio,
                            cx,
                        )),
                );
        }
        panel
            .child(
                div().child(button(
                    "capture-change-audio-source",
                    if self.show_audio_switch {
                        locale.pick("Close audio choices", "Fermer le choix audio")
                    } else {
                        locale.pick("Change meeting audio", "Changer l’audio de réunion")
                    }
                    .into(),
                    Reader::toggle_live_audio_picker,
                    cx,
                )),
            )
            .when(self.show_audio_switch, |panel| {
                panel.child(self.render_meeting_audio_picker(true, cx))
            })
    }

    pub fn render(&self, reader: &Reader, cx: &mut Context<Reader>) -> impl IntoElement {
        let setup = &reader.local_setup;
        let meeting_mute = &reader.meeting_mute;
        let remote = &reader.remote_inference.transcription;
        let locale = language(cx);
        let heading = match &self.setup {
            AudioSetup::Record => locale.pick("Record a meeting", "Enregistrer une réunion"),
            AudioSetup::Import => locale.pick(
                "Import an audio or video recording",
                "Importer un enregistrement audio ou vidéo",
            ),
            AudioSetup::Retranscribe(_) => locale.pick(
                "Re-transcribe retained audio",
                "Retranscrire l’enregistrement audio",
            ),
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
            let transcript_only = recording.audio_retention() == AudioRetention::TranscriptOnly;
            let phase =
                if self.stopping && matches!(progress.phase, Phase::Recording | Phase::Paused) {
                    locale.pick("Stopping capture…", "Arrêt de l’enregistrement…")
                } else {
                    match progress.phase {
                        Phase::Recording => locale.pick("Recording", "Enregistrement"),
                        Phase::Paused => locale.pick("Paused", "En pause"),
                        Phase::Finalizing if transcript_only => locale.pick(
                            "Saving the transcript…",
                            "Enregistrement de la transcription…",
                        ),
                        Phase::Finalizing => {
                            locale.pick("Saving audio…", "Enregistrement du fichier audio…")
                        }
                        Phase::Transcribing => {
                            locale.pick("Transcribing locally…", "Transcription locale en cours…")
                        }
                    }
                };
            let elapsed = progress.elapsed.as_millis().min(u128::from(u64::MAX)) as u64;
            let palette = colors(cx);
            let name = self
                .title_input
                .as_ref()
                .map(|t| t.read(cx).value().trim())
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| locale.pick("Meeting notebook", "Carnet de réunion"));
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
                        .truncate()
                        .text_size(gpui::px(30.))
                        .line_height(gpui::px(34.)),
                )
                .child(button(
                    "capture-open-notebooks",
                    if reader.notebook.is_some() {
                        locale.pick("Back to notebook", "Retour au carnet")
                    } else {
                        locale.pick("Browse notebooks", "Parcourir les carnets")
                    }
                    .into(),
                    Reader::browse_during_recording,
                    cx,
                ));
            let mut console = div()
                .flex_shrink_0()
                .flex()
                .flex_col()
                .gap_2()
                .p_3()
                .rounded_lg()
                .border_1()
                .border_color(palette.border)
                .bg(palette.surface)
                .child(top);
            let clock = div()
                .flex()
                .items_center()
                .gap_2()
                .text_sm()
                .child(div().size(gpui::px(9.)).rounded_full().bg(
                    if progress.phase == Phase::Paused {
                        palette.muted
                    } else {
                        palette.accent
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
                let toggle = if progress.phase == Phase::Paused {
                    locale.pick("Resume", "Reprendre")
                } else {
                    locale.pick("Pause", "Pause")
                };
                if progress.microphone_mute_pending {
                    let pending = if progress.microphone_muted {
                        locale.pick("Opening microphone…", "Ouverture du microphone…")
                    } else {
                        locale.pick("Muting microphone…", "Coupure du microphone…")
                    };
                    buttons = buttons.child(
                        div()
                            .id("capture-mic-pending")
                            .role(Role::Status)
                            .aria_label(pending)
                            .child(pending),
                    );
                } else {
                    buttons = buttons.child(button(
                        "capture-mute-mic",
                        microphone_button(progress.microphone_muted, locale).into(),
                        Reader::toggle_recording_microphone,
                        cx,
                    ));
                }
                buttons = buttons
                    .child(button(
                        "capture-pause",
                        toggle.into(),
                        Reader::pause_or_resume,
                        cx,
                    ))
                    .child(crate::workspace::primary(
                        "capture-stop",
                        locale
                            .pick("Stop and save", "Arrêter et enregistrer")
                            .into(),
                        Reader::stop_recording,
                        cx,
                    ));
                if crate::recording_indicator::supports_compact_console() {
                    buttons = buttons.child(button(
                        "capture-compact-console",
                        locale.pick("Collapse console", "Réduire la console").into(),
                        Reader::collapse_recording_console,
                        cx,
                    ));
                }
            } else if progress.phase == Phase::Transcribing {
                buttons = buttons.child(button(
                    "capture-cancel-text",
                    locale
                        .pick("Skip remaining transcription", "Arrêter la transcription")
                        .into(),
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
                let mut meters = div().flex().flex_wrap().gap_4().child(audio_meter(
                    "mic-level",
                    if progress.microphone_muted {
                        locale.pick("Microphone muted", "Microphone coupé")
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
                if let Some(level) = progress.levels.meeting {
                    meters = meters.child(audio_meter(
                        "meeting-level",
                        locale.pick("Meeting audio", "Audio de la réunion"),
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
            if !self.stopping
                && progress.phase == Phase::Recording
                && let Some(code) = recording.pairing_code()
            {
                panel = panel.child(
                    button(
                        "capture-legacy-pairing",
                        locale
                            .pick(
                                "Pair an older extension…",
                                "Associer une ancienne extension…",
                            )
                            .into(),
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
                    let pairing_label = format!(
                        "{} · {code}",
                        locale.pick("Chrome pairing code", "Code d’association Chrome")
                    );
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
                                locale.pick("Copy code", "Copier le code").into(),
                                Reader::copy_pairing_code,
                                cx,
                            )),
                    );
                }
            }
            if !self.stopping
                && matches!(progress.phase, Phase::Recording | Phase::Paused)
                && let Some(pad) = &self.notepad
            {
                panel = panel.child(pad.render(cx));
            }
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
                                locale
                                    .pick(
                                        "Mark text as decision",
                                        "Marquer le texte comme décision",
                                    )
                                    .into(),
                                Reader::mark_note_decision,
                                cx,
                            ))
                        },
                    )
                    .child(button(
                        "capture-more-markers",
                        if self.more_markers {
                            locale.pick("Hide other markers", "Masquer les autres repères")
                        } else {
                            locale.pick("Add a moment…", "Ajouter un repère…")
                        }
                        .into(),
                        |reader, cx| {
                            reader.recording.more_markers = !reader.recording.more_markers;
                            cx.notify();
                        },
                        cx,
                    ));
                panel = panel.child(quick_marks);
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
                    panel = panel.child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_2()
                            .child(input.clone())
                            .child(moments),
                    );
                }
            }
            if !self.stopping
                && progress.phase == Phase::Recording
                && localscribe_recorder::supports_presentations()
            {
                panel = panel.child(self.teams_slides.render(cx));
            }
            if matches!(progress.phase, Phase::Recording | Phase::Paused) {
                let source = meeting_audio::source_name(
                    &progress.remote,
                    self.automatic_route.as_ref(),
                    locale,
                );
                panel = panel.child(audio_source_status(
                    "capture-active-source",
                    locale.pick(
                        format!("Recording source · {source}"),
                        format!("Source d’enregistrement · {source}"),
                    ),
                ));
                if let Some(pending) = &progress.remote_on_resume {
                    let source =
                        meeting_audio::source_name(pending, self.automatic_route.as_ref(), locale);
                    panel = panel.child(audio_source_status(
                        "capture-source-on-resume",
                        locale.pick(
                            format!("On resume · {source}"),
                            format!("À la reprise · {source}"),
                        ),
                    ));
                }
                if !self.stopping {
                    panel = panel.child(self.render_live_audio_switch(cx));
                }
            }
            if let Some(notice) = progress.notice {
                panel = panel.child(div().id("capture-notice").role(Role::Status).child(notice));
            }
            if progress.low_disk_space {
                let warning = locale.pick(
                    "Low disk space. The rest of this recording may be incomplete. Free space now.",
                    "Espace disque faible. La suite de l’enregistrement pourrait être incomplète. Libérez de l’espace maintenant.",
                );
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
                    locale.pick(
                        "Microphone audio stopped arriving. Check the selected input.",
                        "Le microphone ne transmet plus d’audio. Vérifiez l’entrée sélectionnée.",
                    ),
                ))
            } else if progress.microphone_muted || progress.microphone_device_muted {
                None
            } else if health.microphone_silent {
                Some((Role::Status, locale.pick(
                    "The microphone has been quiet for 15 seconds. Check the selected input.",
                    "Le microphone est silencieux depuis 15 secondes. Vérifiez l’entrée sélectionnée.",
                )))
            } else {
                health.microphone_near_zero.then(|| (Role::Status, locale.pick(
                    "Microphone level is near zero. Check the selected input and its mute control.",
                    "Le niveau du microphone est presque nul. Vérifiez l’entrée sélectionnée et son réglage de coupure.",
                )))
            };
            let meeting = if health.meeting_stalled {
                Some((Role::Alert, locale.pick(
                    "Meeting audio stopped arriving. Check the selected source.",
                    "La source de la réunion ne transmet plus d’audio. Vérifiez la source sélectionnée.",
                )))
            } else if health.meeting_silent {
                Some((Role::Status, locale.pick(
                    "Meeting audio has been quiet for 15 seconds. Check that the meeting audio is playing.",
                    "L’audio de la réunion est silencieux depuis 15 secondes. Vérifiez que le son de la réunion est diffusé.",
                )))
            } else {
                health.meeting_near_zero.then(|| (Role::Status, locale.pick(
                    "Meeting audio level is near zero. Check that the selected source is playing audio.",
                    "Le niveau audio de la réunion est presque nul. Vérifiez que la source sélectionnée diffuse du son.",
                )))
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
            if let Some(name) = progress.speaker_hint.filter(|_| !self.stopping) {
                let cue = crate::speakers::meeting_speaker_cue(&name, locale);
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
                let notice = locale.pick(
                    "Transcription missed some speech. Sonafolio will save the text it captured.",
                    "Des paroles n’ont pas pu être transcrites. Sonafolio enregistrera le texte disponible.",
                );
                panel = panel.child(
                    div()
                        .id("capture-transcript-incomplete")
                        .role(Role::Status)
                        .aria_label(notice)
                        .child(notice),
                );
            }
            if progress.microphone_muted
                && matches!(progress.phase, Phase::Recording | Phase::Paused)
            {
                let muted = locale.pick(
                    "Your microphone is muted in LocalScribe.",
                    "Votre microphone est coupé dans LocalScribe.",
                );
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
                    let notice = locale.pick(
                        "Your microphone device is muted.",
                        "Votre microphone est coupé au niveau du périphérique.",
                    );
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
                    locale.pick(
                        format!("Selected microphone unavailable. Using {actual}."),
                        format!("Microphone sélectionné indisponible. {actual} est utilisé."),
                    ),
                ));
            }
            if !self.stopping
                && progress.phase == Phase::Recording
                && localscribe_recorder::supports_teams_slides()
            {
                panel = panel.child(self.speaker_cues.render(
                    progress.native_speaker_problem,
                    progress.levels.meeting.is_some(),
                    progress.remembered_voices,
                    cx,
                ));
            }
            if let Some(captions) = recording.captions() {
                panel = panel.child(render_captions(
                    captions,
                    progress.phase,
                    transcript_only,
                    cx,
                ));
            }
            return div()
                .id("live-recorder")
                .flex_1()
                .min_h_0()
                .flex()
                .flex_col()
                .gap_3()
                .child(console)
                .child(panel);
        }
        if self.stopping {
            return panel.child(div().id("capture-finishing").role(Role::Status).child(
                locale.pick(
                    "Opening the saved recording…",
                    "Ouverture de l’enregistrement…",
                ),
            ));
        }
        if self.starting {
            let (message, cancel) = match &self.setup {
                AudioSetup::Record => (
                    locale.pick(
                        "Opening audio devices…",
                        "Ouverture des périphériques audio…",
                    ),
                    None,
                ),
                AudioSetup::Import => (
                    locale.pick(
                        "Importing audio and preparing the notebook…",
                        "Importation et préparation du carnet…",
                    ),
                    Some(locale.pick("Cancel import", "Annuler l’importation")),
                ),
                AudioSetup::Retranscribe(_) if self.remote_transcription.is_some() => (
                    locale.pick(
                        "Sending speech for transcription…",
                        "Envoi de la parole pour transcription…",
                    ),
                    Some(locale.pick("Cancel transcription", "Annuler la transcription")),
                ),
                AudioSetup::Retranscribe(_) => (
                    locale.pick(
                        "Transcribing retained audio…",
                        "Transcription de l’enregistrement…",
                    ),
                    Some(locale.pick("Cancel transcription", "Annuler la transcription")),
                ),
            };
            return panel
                .child(
                    div()
                        .id("audio-job-progress")
                        .role(Role::Status)
                        .child(message),
                )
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
                locale.pick(
                    "Hide recording options",
                    "Masquer les options d’enregistrement",
                )
            } else {
                locale.pick("Recording options", "Options d’enregistrement")
            };
            if !self.setup_options {
                let palette = colors(cx);
                let source = match &self.meeting_audio {
                    MeetingAudio::Preferred(choice) => self
                        .automatic_route
                        .as_ref()
                        .filter(|_| *choice == AudioPreference::Automatic)
                        .map(|route| route.description(locale))
                        .unwrap_or_else(|| choice.label(locale).into()),
                    MeetingAudio::Process(choice) => locale.pick(
                        format!("{} audio only", choice.process.name),
                        format!("Audio de {} uniquement", choice.process.name),
                    ),
                };
                let mut summary = div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .rounded_lg()
                    .border_1()
                    .border_color(palette.border)
                    .bg(palette.surface)
                    .p_4()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .child(crate::workspace::glyph(
                                crate::workspace::icon!("mic"),
                                18.,
                                palette.accent,
                            ))
                            .child(locale.pick("Recording sources", "Sources de l’enregistrement")),
                    )
                    .child(div().text_sm().child(source));
                if let Some(disclosure) = self
                    .meeting_audio
                    .preference()
                    .and_then(|choice| choice.disclosure(locale))
                {
                    summary =
                        summary.child(div().text_sm().text_color(palette.muted).child(disclosure));
                }
                if cfg!(any(windows, target_os = "macos")) {
                    summary = summary.child(button(
                        "capture-find-teams",
                        locale
                            .pick("Use Teams desktop audio…", "Utiliser l’audio de Teams…")
                            .into(),
                        Reader::find_teams_audio,
                        cx,
                    ));
                    summary = summary.child(div().text_sm().text_color(palette.muted).child(if cfg!(windows) { locale.pick(
                        "Choose a Teams window. Audio from its Teams process and child processes, including other Teams sounds, may be recorded.",
                        "Choisissez une fenêtre Teams. L’audio de son processus et de ses processus enfants, y compris d’autres sons Teams, peut être enregistré.",
                    ) } else { locale.pick(
                        "Choose an active Teams audio process. Its other sounds may also be recorded.",
                        "Choisissez un processus audio Teams actif. Ses autres sons peuvent aussi être enregistrés.",
                    ) }));
                    if self.app_scan.is_some() {
                        summary = summary.child(audio_source_status(
                            "capture-teams-searching",
                            locale
                                .pick("Finding Teams audio…", "Recherche de l’audio Teams…")
                                .into(),
                        ));
                    } else if let Some(choices) = &self.process_choices
                        && choices.teams_search
                    {
                        let teams: Vec<_> = choices
                            .isolated
                            .iter()
                            .filter(|choice| choice.process.name == "Teams")
                            .collect();
                        if teams.is_empty() {
                            summary = summary.child(audio_source_status("capture-teams-unavailable", if cfg!(windows) { locale.pick("No visible Teams window found. Open Teams and try again.", "Aucune fenêtre Teams visible. Ouvrez Teams et réessayez.") } else { locale.pick("No separate Teams playback found. Play audio in Teams and try again. Shared browser audio cannot be isolated here.", "Aucun son Teams distinct détecté. Lancez une lecture dans Teams et réessayez. L’audio partagé du navigateur ne peut pas être isolé ici.") }.into()));
                        }
                        for choice in teams {
                            let pid = choice.process.pid;
                            summary = summary.child(button(
                                ("capture-teams-process", pid),
                                choice.window_title().map_or_else(
                                    || {
                                        locale.pick(
                                            format!("Use Teams audio · process {pid}"),
                                            format!("Utiliser l’audio Teams · processus {pid}"),
                                        )
                                    },
                                    |title| {
                                        locale.pick(
                                            format!("Use Teams · {title} · process {pid}"),
                                            format!("Utiliser Teams · {title} · processus {pid}"),
                                        )
                                    },
                                ),
                                move |reader, cx| reader.choose_capture_app(pid, cx),
                                cx,
                            ));
                        }
                    }
                } else {
                    summary = summary.child(div().text_sm().text_color(palette.muted).child(locale.pick("Separate Teams desktop audio and speaker cues are unavailable on this system.", "L’audio distinct de Teams et les indices de prise de parole ne sont pas disponibles sur ce système.")));
                }
                if self.model_guide.choice == ModelChoice::AudioOnly {
                    summary = summary.child(div().text_sm().text_color(palette.muted).child(locale.pick(
                        "Audio only. This meeting will be saved without live captions.",
                        "Audio uniquement. Cette réunion sera enregistrée sans sous-titres en direct.")));
                } else if self.speech_configuration(locale).is_err() {
                    let message = if self.audio_retention == AudioRetention::TranscriptOnly {
                        locale.pick(
                            "Transcript-only storage requires a speech model.",
                            "Le stockage de la transcription seule nécessite un modèle vocal.",
                        )
                    } else {
                        locale.pick("You can record audio while setting up transcription.", "Vous pouvez enregistrer l’audio pendant la configuration de la transcription.")
                    };
                    summary =
                        summary.child(div().text_sm().text_color(palette.muted).child(message));
                }
                let title_suggestion = self.render_title_suggestion(cx);
                return panel
                    .when_some(self.title_input.clone(), |s, input| s.child(input))
                    .children(title_suggestion)
                    .child(summary)
                    .when(
                        self.meeting_audio.preference() == Some(AudioPreference::Browser),
                        |s| s.children(reader.render_chrome_setup(cx)),
                    )
                    .child(self.render_retention_summary(false, cx))
                    .when(localscribe_recorder::supports_presentations(), |s| {
                        s.child(self.teams_slides.render(cx))
                    })
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .gap_2()
                            .items_center()
                            .child(self.render_audio_setup_actions(cx))
                            .child(button(
                                "capture-options",
                                options.into(),
                                Reader::toggle_capture_options,
                                cx,
                            )),
                    )
                    .when_some(self.notepad.as_ref(), |s, pad| s.child(pad.render(cx)));
            }
            panel = panel
                .when(localscribe_recorder::supports_presentations(), |s| {
                    s.child(self.teams_slides.render(cx))
                })
                .child(div().flex().child(button(
                    "capture-options",
                    options.into(),
                    Reader::toggle_capture_options,
                    cx,
                )));
        }
        let library = self.library.as_ref().map_or_else(
            || {
                locale
                    .pick("Choose a save folder", "Choisir un dossier de destination")
                    .to_owned()
            },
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
                        .child(
                            locale
                                .pick("Save recordings to", "Enregistrer les enregistrements dans"),
                        )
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
                            locale
                                .pick("Choose local folder", "Choisir un dossier local")
                                .into(),
                            |reader, cx| reader.pick_capture_path(Pick::Library, cx),
                            cx,
                        )),
                )
                .child(self.render_retention_summary(is_import, cx))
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
                        filename(
                            &self.import_file,
                            locale.pick("Choose media file", "Choisir un fichier multimédia"),
                        ),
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
                    .child(button(
                        "import-split",
                        if self.split_channels {
                            locale.pick(
                                "Use separate stereo tracks",
                                "Utiliser des pistes stéréo séparées",
                            )
                        } else {
                            locale.pick(
                                "Mix channels into one track",
                                "Mixer les canaux sur une piste",
                            )
                        }
                        .into(),
                        Reader::toggle_split_channels,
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
            let title_suggestion = self.render_title_suggestion(cx);
            panel = panel
                .when_some(self.title_input.clone(), |panel, input| panel.child(input))
                .children(title_suggestion)
                .when_some(self.notepad.as_ref(), |panel, pad| {
                    panel.child(pad.render(cx))
                })
                .child(self.render_microphone(cx))
                .child(reader.render_microphone_test(cx));
        } else {
            panel = panel.child(locale.pick(
                "The new transcript will appear alongside your previous versions.",
                "La nouvelle transcription apparaîtra avec les versions précédentes.",
            ));
            if remote.enabled {
                panel = panel.child(self.render_transcription_target(remote, cx));
                if self.remote_transcription.is_some() {
                    return panel.child(self.render_audio_setup_actions(cx));
                }
            }
        }
        if is_recording {
            panel = panel.child(self.render_meeting_audio_picker(false, cx));
            if self.meeting_audio.preference() == Some(AudioPreference::Browser) {
                panel = panel.children(reader.render_chrome_setup(cx));
            }
            panel = panel.child(
                div().flex().flex_wrap().gap_3().child(button(
                    "capture-companion",
                    if self.browser_companion {
                        locale.pick("Chrome companion on", "Compagnon Chrome activé")
                    } else {
                        locale.pick("Chrome companion off", "Compagnon Chrome désactivé")
                    }
                    .into(),
                    Reader::toggle_browser_companion,
                    cx,
                )),
            );
        }
        let live = self.needs_live_transcription();
        let parakeet = self.model_guide.preparing_parakeet(live);
        let measured_engine = self
            .model_guide
            .calibrated_backend(live)
            .filter(|_| !parakeet)
            .and_then(|backend| describe_backend(backend, locale));
        let show_engine_setup = !self.mlx && !parakeet && measured_engine.is_none();
        panel = panel.child(
            div()
                .flex()
                .flex_col()
                .gap_2()
                .rounded_md()
                .p_3()
                .bg(colors(cx).surface)
                .child(locale.pick("Transcribe locally", "Transcription locale"))
                .child(self.model_guide.render(is_recording || is_import, live, cx))
                .when(self.model_guide.choice != ModelChoice::AudioOnly, |panel| {
                    panel
                        .when(is_recording, |panel| {
                            panel.child(self.live_caption_option(cx))
                        })
                        .when(parakeet, |panel| {
                            let note = locale.pick(
                                "Parakeet uses the CPU and detects the language automatically.",
                                "Parakeet utilise le processeur et détecte la langue automatiquement.",
                            );
                            panel.child(
                                div().id("capture-parakeet-mode").role(Role::Note)
                                    .aria_label(note).text_sm().child(note),
                            )
                        })
                        .when_some(measured_engine, |panel, engine| {
                            let note = locale.pick(format!("Tested engine · {engine}"), format!("Moteur testé · {engine}"));
                            panel.child(div().id("capture-tested-engine").role(Role::Note)
                                .aria_label(note.clone()).text_sm().child(note))
                        })
                        .when(show_engine_setup, |panel| {
                            panel.child(self.engines.render_setup(self.custom_whisper(), cx))
                        })
                        .child(
                            div()
                                .flex()
                                .flex_wrap()
                                .gap_2()
                                .when(!parakeet, |row| row.child(button(
                                    "capture-engine",
                                    filename(
                                        &self.executable,
                                        if self.mlx {
                                            locale.pick(
                                                "Choose MLX Python",
                                                "Choisir Python pour MLX",
                                            )
                                        } else {
                                            locale.pick(
                                                "Use a custom engine",
                                                "Utiliser un moteur personnalisé",
                                            )
                                        },
                                    ),
                                    |reader, cx| reader.pick_capture_path(Pick::Executable, cx),
                                    cx,
                                )))
                                .when(supports_mlx(), |row| {
                                    row.child(button(
                                        "capture-speech-runtime",
                                        if self.mlx {
                                            locale.pick(
                                                "Engine · MLX Whisper",
                                                "Moteur · MLX Whisper",
                                            )
                                        } else if parakeet {
                                            locale.pick(
                                                "Switch to MLX Whisper",
                                                "Passer à MLX Whisper",
                                            )
                                        } else {
                                            locale.pick(
                                                "Engine · Whisper.cpp",
                                                "Moteur · Whisper.cpp",
                                            )
                                        }
                                        .into(),
                                        Reader::toggle_speech_runtime,
                                        cx,
                                    ))
                                })
                                .when(!self.mlx, |row| {
                                    row.child(button(
                                        "capture-engine-settings",
                                        locale
                                            .pick("Engine settings", "Paramètres du moteur")
                                            .into(),
                                        Reader::show_settings,
                                        cx,
                                    ))
                                }),
                        )
                }),
        );
        panel.child(self.render_audio_setup_actions(cx))
    }

    fn render_title_suggestion(&self, cx: &mut Context<Reader>) -> Option<gpui::AnyElement> {
        let input = self.title_input.as_ref()?;
        if !input.read(cx).value().trim().is_empty() {
            return None;
        }
        let title = self.notepad.as_ref()?.suggested_title()?;
        let shown = notepad::abbreviated_title(&title);
        let label = language(cx).pick(
            format!("Use ‘{shown}’ as title"),
            format!("Utiliser « {shown} » comme titre"),
        );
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
                if speech_missing {
                    let configure = locale
                        .pick("Set up transcription", "Configurer la transcription")
                        .to_owned();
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
                                locale
                                    .pick("Record audio now", "Enregistrer l’audio maintenant")
                                    .into(),
                                Reader::start_audio_only_once,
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
                        AudioSetup::Record => {
                            locale.pick("Start recording", "Démarrer l’enregistrement")
                        }
                        AudioSetup::Import => {
                            locale.pick("Import recording", "Importer l’enregistrement")
                        }
                        AudioSetup::Retranscribe(_) if self.remote_transcription.is_some() => {
                            locale.pick(
                                "Send audio and create version",
                                "Envoyer l’audio et créer la version",
                            )
                        }
                        AudioSetup::Retranscribe(_) => locale.pick(
                            "Create transcript version",
                            "Créer une version de transcription",
                        ),
                    };
                    actions.child(crate::workspace::primary(
                        "capture-start",
                        label.into(),
                        Reader::start_recording,
                        cx,
                    ))
                }
            })
            .child(button(
                "capture-cancel",
                locale.pick("Back", "Retour").into(),
                Reader::hide_recording_setup,
                cx,
            ))
    }

    fn render_transcription_target(
        &self,
        route: &remote_inference::Route,
        cx: &mut Context<Reader>,
    ) -> impl IntoElement {
        let locale = language(cx);
        let remote = self.remote_transcription.as_ref();
        let mut section = div()
            .id("where-to-transcribe")
            .flex()
            .flex_col()
            .gap_2()
            .child(div().child(locale.pick("Transcribe on", "Transcrire sur")))
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap_2()
                    .child(option(
                        ("transcription-target", 0),
                        locale.pick("This computer", "Sur cet ordinateur"),
                        remote.is_none(),
                        |reader, cx| reader.choose_retranscription_target(false, cx),
                        cx,
                    ))
                    .child(option(
                        ("transcription-target", 1),
                        locale.pick("Remote server", "Serveur distant"),
                        remote.is_some(),
                        |reader, cx| reader.choose_retranscription_target(true, cx),
                        cx,
                    )),
            );
        let Some(remote) = remote else {
            return section;
        };
        match route.endpoint() {
            Ok(endpoint) => {
                let destination = locale.pick(
                    format!("Speech from this recording will be sent to {}. The destination is recorded with the new transcript.", endpoint.origin()),
                    format!("La parole de cet enregistrement sera envoyée à {}. La destination sera conservée avec la nouvelle transcription.", endpoint.origin()),
                );
                section = section
                    .child(
                        div()
                            .id("remote-transcription-notice")
                            .role(Role::Status)
                            .aria_label(destination.clone())
                            .child(destination),
                    )
                    .when(endpoint.is_plain_http(), |section| {
                        section.child(remote_inference::plain_http_notice(locale))
                    })
                    .when(!endpoint.model().is_empty(), |section| {
                        section.child(div().text_sm().child(locale.pick(
                            format!("Default model · {}", endpoint.model()),
                            format!("Modèle par défaut · {}", endpoint.model()),
                        )))
                    })
                    .when(endpoint.model().is_empty(), |section| {
                        section.child(div().text_sm().child(locale.pick(
                            "Enter the server’s model for this run.",
                            "Saisissez le modèle du serveur pour cette transcription.",
                        )))
                    });
            }
            Err(_) => {
                section = section.child(locale.pick(
                    "Update the remote transcription connection in Settings.",
                    "Corrigez la connexion de transcription à distance dans les paramètres.",
                ));
            }
        }
        let mut languages = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap_2()
            .child(locale.pick("Language", "Langue"));
        for (index, (choice, label)) in [
            (
                LanguagePreference::Detect,
                locale.pick("Detect language", "Détecter la langue"),
            ),
            (
                LanguagePreference::English,
                locale.pick("English", "Anglais"),
            ),
            (
                LanguagePreference::French,
                locale.pick("French", "Français"),
            ),
        ]
        .into_iter()
        .enumerate()
        {
            languages = languages.child(option(
                ("remote-transcription-language", index),
                label,
                remote.language == choice,
                move |reader, cx| {
                    if let Some(remote) = &mut reader.recording.remote_transcription {
                        remote.language = choice;
                        cx.notify();
                    }
                },
                cx,
            ));
        }
        section.child(remote.model.clone()).child(languages)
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
    let mut waveform = div().flex().items_center().gap_1().h(gpui::px(26.));
    let visual_level = if cx.reduce_motion() {
        0
    } else {
        level.min(100)
    };
    for weight in [3_u8, 5, 8, 6, 9, 7, 10, 6, 8, 5, 3, 6, 9, 7, 8, 5] {
        let height = 2.0 + f32::from(visual_level) * f32::from(weight) * 0.024;
        waveform = waveform.child(
            div()
                .w(gpui::px(4.))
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
        .flex_col()
        .gap_1()
        .w(gpui::px(156.0))
        .child(div().text_sm().child(label))
        .child(waveform)
}

fn render_captions(
    snapshot: CaptionSnapshot,
    phase: Phase,
    transcript_only: bool,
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
                .child(locale.pick("Live captions", "Sous-titres en direct")),
        );
    let status = match snapshot.status {
        CaptionStatus::Paused if phase == Phase::Paused => Some(locale.pick("Captions paused.", "Sous-titres en pause.")),
        CaptionStatus::Paused => None,
        CaptionStatus::Stopped => Some(locale.pick("Saving the transcript…", "Enregistrement de la transcription…")),
        CaptionStatus::Degraded if transcript_only => None,
        CaptionStatus::Degraded if snapshot.dropped_windows > 0 => Some(locale.pick(
            "Captions are behind. Sonafolio will transcribe the saved audio after recording.",
            "Les sous-titres ont du retard. Sonafolio transcrira l’audio enregistré à la fin.",
        )),
        CaptionStatus::Degraded => Some(locale.pick(
            "Captions missed some audio. Sonafolio will transcribe the saved audio after recording.",
            "Les sous-titres ont manqué une partie de l’audio. Sonafolio transcrira l’audio enregistré à la fin.",
        )),
        CaptionStatus::Listening if snapshot.pending_windows > 0 => Some(locale.pick("Transcribing live audio…", "Transcription de l’audio en direct…")),
        CaptionStatus::Listening if snapshot.captions.is_empty() => Some(locale.pick("Waiting for speech…", "En attente de paroles…")),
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
    if let Some(error) = snapshot.last_error {
        panel = panel.child(div().text_sm().text_color(palette.muted).child(error));
    }
    for caption in snapshot.captions.into_iter().rev().take(8).rev() {
        let source = match caption.source {
            CaptionSource::Microphone => "Microphone",
            CaptionSource::Meeting => locale.pick("Meeting audio", "Audio de la réunion"),
        };
        panel = panel.child(
            div()
                .flex()
                .flex_col()
                .gap_1()
                .child(
                    div()
                        .text_sm()
                        .text_color(palette.muted)
                        .child(format!("{} · {source}", timestamp(caption.start_ms))),
                )
                .child(caption.text),
        );
    }
    panel
}

fn wav_filename(path: &std::path::Path) -> bool {
    path.extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("wav"))
}

impl Reader {
    pub(super) fn render_chrome_pairing(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if self.recording.stopping {
            return None;
        }
        let request = self.recording.active.as_ref()?.chrome_pairing_request()?;
        let locale = language(cx);
        let mode = match request.mode.as_str() {
            "slides" => locale.pick("Presentation", "Présentation"),
            "audio-only" => locale.pick("Tab audio", "Audio de l’onglet"),
            _ => locale.pick(
                "Presentation and tab audio",
                "Présentation et audio de l’onglet",
            ),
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
                .child(div().font_weight(FontWeight::SEMIBOLD).child(locale.pick(
                    format!("Connect this Chrome tab? · {mode}"),
                    format!("Connecter cet onglet Chrome ? · {mode}"),
                )))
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
                    div()
                        .flex()
                        .flex_wrap()
                        .gap_2()
                        .child(crate::workspace::primary(
                            "chrome-approve",
                            locale.pick("Allow this tab", "Autoriser cet onglet").into(),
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
                            locale.pick("Decline", "Refuser").into(),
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
        let recording = self.recording.active.as_ref()?;
        let progress = recording.progress();
        let locale = language(cx);
        let paused = progress.phase == Phase::Paused;
        let phase = match progress.phase {
            Phase::Paused => locale.pick("Paused", "En pause"),
            Phase::Recording => locale.pick("Recording", "Enregistrement"),
            Phase::Finalizing => locale.pick("Saving", "Enregistrement en cours"),
            Phase::Transcribing => locale.pick("Transcribing", "Transcription en cours"),
        };
        let elapsed = progress.elapsed.as_millis().min(u128::from(u64::MAX)) as u64;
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
            .child(
                div()
                    .text_sm()
                    .child(format!("{phase} · {}", timestamp(elapsed))),
            )
            .child(button(
                "live-bar-controls",
                locale
                    .pick("Open recording", "Ouvrir l’enregistrement")
                    .into(),
                Reader::show_recording_controls,
                cx,
            ));
        if matches!(progress.phase, Phase::Recording | Phase::Paused) && !self.recording.stopping {
            bar = bar
                .when(!progress.microphone_mute_pending, |bar| {
                    bar.child(button(
                        "live-bar-mute",
                        microphone_button(progress.microphone_muted, locale).into(),
                        Reader::toggle_recording_microphone,
                        cx,
                    ))
                })
                .child(button(
                    "live-bar-pause",
                    if paused {
                        locale.pick("Resume", "Reprendre")
                    } else {
                        locale.pick("Pause", "Pause")
                    }
                    .into(),
                    Reader::pause_or_resume,
                    cx,
                ))
                .child(button(
                    "live-bar-stop",
                    locale
                        .pick("Stop and save", "Arrêter et enregistrer")
                        .into(),
                    Reader::stop_recording,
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

    fn toggle_microphone_menu(&mut self, cx: &mut Context<Self>) {
        self.recording.microphone_menu = !self.recording.microphone_menu;
        if self.recording.microphone_menu {
            self.refresh_microphones(cx);
        }
        cx.notify();
    }

    fn set_microphone(&mut self, id: Option<String>, cx: &mut Context<Self>) {
        if self.recording.active.is_none() && !self.recording.starting {
            self.recording.microphone = id;
            self.recording.microphone_menu = false;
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
            || self.recording.default_meeting_audio != AudioPreference::Automatic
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

    pub(super) fn quick_record_source(&self, cx: &gpui::App) -> String {
        let preference = self.recording.default_meeting_audio.available();
        let l = language(cx);
        if preference == AudioPreference::Automatic
            && let Some(route) = &self.recording.today_route
        {
            let (target, app) = route.target();
            let source = match target {
                RemoteTarget::None => l.pick("Microphone only", "Microphone uniquement").into(),
                RemoteTarget::System => l.pick("Computer playback", "Son de l’ordinateur").into(),
                _ => app.unwrap_or_else(|| l.pick("Meeting audio", "Audio de la réunion").into()),
            };
            return format!("{} · {source}", l.pick("Automatic", "Automatique"));
        }
        preference.label(l).into()
    }

    pub(super) fn quick_record(&mut self, cx: &mut Context<Self>) {
        if self.loading || self.recording.busy_with_audio() || self.editing_notebook() {
            return;
        }
        self.show_recording_setup(cx);
        self.start_prepared_quick_recording(cx);
    }

    pub(crate) fn start_prepared_quick_recording(&mut self, cx: &mut Context<Self>) {
        let preference = self.recording.default_meeting_audio.available();
        let ready = self.recording.last_recording_audio == Some(preference)
            && !self.local_setup.installing()
            && !self.recording.downloading_tools()
            && self.recording.speech_configuration(language(cx)).is_ok();
        if ready && self.recording.is_configuring() {
            self.recording.quick_start = true;
            self.start_recording(cx);
        }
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

    fn choose_retranscription_target(&mut self, remote: bool, cx: &mut Context<Self>) {
        if !self.recording.is_configuring()
            || !matches!(self.recording.setup, AudioSetup::Retranscribe(_))
        {
            return;
        }
        self.recording.remote_transcription =
            if remote && self.remote_inference.transcription.enabled {
                let language = match self.recording.model_guide.language_code().as_deref() {
                    Some("en") => LanguagePreference::English,
                    Some("fr") => LanguagePreference::French,
                    _ => LanguagePreference::Detect,
                };
                Some(RemoteTranscriptionChoice {
                    model: cx.new(|cx| {
                        TextEntry::localized(
                            cx.focus_handle(),
                            "Override server model (optional)",
                            "Autre modèle du serveur (facultatif)",
                        )
                    }),
                    language,
                })
            } else {
                None
            };
        self.status.clear();
        cx.notify();
    }

    pub(super) fn clear_remote_transcription_choice(&mut self) {
        self.recording.remote_transcription = None;
    }

    fn show_audio_setup(&mut self, setup: AudioSetup, cx: &mut Context<Self>) {
        if self.loading || self.recording.busy_with_audio() {
            return;
        }
        if self.editing_notebook() {
            self.status = language(cx)
                .pick(
                    "Save or cancel the notebook edit before opening audio setup.",
                    "Enregistrez ou annulez la modification du carnet avant de configurer l’audio.",
                )
                .into();
            cx.notify();
            return;
        }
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
        self.recording.visible = true;
        self.recording.setup_options = false;
        self.recording.quick_start = false;
        self.recording.setup = setup;
        if matches!(self.recording.setup, AudioSetup::Record) {
            self.prepare_capture_pad(cx);
        }
        self.recording.playback_scan = None;
        self.recording.app_scan = None;
        self.recording.title_input = matches!(
            self.recording.setup,
            AudioSetup::Record | AudioSetup::Import
        )
        .then(|| {
            cx.new(|cx| {
                TextEntry::localized(
                    cx.focus_handle(),
                    "Recording title (optional)",
                    "Titre de l’enregistrement (facultatif)",
                )
            })
        });
        if let Some(input) = &self.recording.title_input {
            cx.observe(input, |_, _, cx| cx.notify()).detach();
        }
        self.recording.import_details = matches!(self.recording.setup, AudioSetup::Import)
            .then(|| import_details::ImportDetails::new(cx));
        if matches!(&self.recording.setup, AudioSetup::Record) {
            let preference = self.recording.default_meeting_audio.available();
            self.choose_meeting_audio(preference, cx);
        }
        self.recording.remote_transcription = None;
        if !matches!(&self.recording.setup, AudioSetup::Retranscribe(_)) {
            self.scan_recording_collections(cx);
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

    fn hide_recording_setup(&mut self, cx: &mut Context<Self>) {
        if !self.recording.is_configuring()
            || (self.local_setup.installing()
                && !matches!(self.recording.setup, AudioSetup::Record))
        {
            return;
        }
        self.recording.remote_transcription = None;
        self.recording_links.cancel_automatic_start();
        self.stop_microphone_test(cx);
        self.recording.playback_scan = None;
        self.recording.app_scan = None;
        self.recording.visible = false;
        self.status.clear();
        cx.notify();
    }

    pub(super) fn pick_custom_model(&mut self, cx: &mut Context<Self>) {
        self.pick_capture_path(Pick::Model, cx);
    }

    fn pick_capture_path(&mut self, pick: Pick, cx: &mut Context<Self>) {
        let mlx = self.recording.mlx;
        let directories = matches!(pick, Pick::Library) || (mlx && matches!(pick, Pick::Model));
        let prompt = match pick {
            Pick::Library => language(cx).pick(
                "Choose a local folder for recordings",
                "Choisissez un dossier local pour les enregistrements",
            ),
            Pick::Executable if mlx => language(cx).pick(
                "Choose the Python executable from your MLX environment",
                "Choisissez l’exécutable Python de votre environnement MLX",
            ),
            Pick::Executable => language(cx).pick(
                "Choose the local whisper-cli executable",
                "Choisissez l’exécutable local whisper-cli",
            ),
            Pick::Model if mlx => language(cx).pick(
                "Choose the local MLX Whisper model folder",
                "Choisissez le dossier du modèle MLX Whisper local",
            ),
            Pick::Model => language(cx).pick(
                "Choose the Whisper model weights",
                "Choisissez les poids du modèle Whisper",
            ),
            Pick::Audio => language(cx).pick(
                "Choose an audio or video file",
                "Choisissez un fichier audio ou vidéo",
            ),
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
                if matches!(pick, Pick::Executable | Pick::Model) && reader.recording.mlx != mlx {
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
                                Pick::Executable => {
                                    reader.recording.executable = Some(path);
                                    if !mlx {
                                        reader.recording.engines.preference = Compute::Automatic;
                                        reader.scan_models(cx);
                                    }
                                }
                                Pick::Model => {
                                    reader.recording.model = Some(path);
                                    reader.set_model_choice(ModelChoice::Custom, cx);
                                }
                                Pick::Audio
                                    if matches!(reader.recording.setup, AudioSetup::Import) =>
                                {
                                    reader.select_import_file(path, cx);
                                }
                                Pick::Audio => return,
                            }
                            reader.status.clear();
                            if !matches!(pick, Pick::Audio | Pick::Model) {
                                reader.save_preferences();
                            }
                        }
                    }
                    Ok(Ok(None)) => {}
                    _ => {
                        reader.status = language(cx)
                            .pick(
                                "The system file picker could not be opened.",
                                "Impossible d’ouvrir le sélecteur de fichiers système.",
                            )
                            .into()
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn choose_meeting_audio(&mut self, preference: AudioPreference, cx: &mut Context<Self>) {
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

    fn toggle_live_audio_picker(&mut self, cx: &mut Context<Self>) {
        if self.recording.has_recording_controls() && self.recording.audio_change.is_none() {
            self.recording.show_audio_switch = !self.recording.show_audio_switch;
            if !self.recording.show_audio_switch {
                self.recording.app_scan = None;
                self.recording.process_choices = None;
            }
            cx.notify();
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
                        reader.recording.show_audio_switch = false;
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
        self.status = language(cx).pick(
            format!("Could not change meeting audio. {error}"),
            format!("Impossible de changer l’audio de réunion. {error}"),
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
        self.status = language(cx)
            .pick("Pairing code copied.", "Code d’association copié.")
            .into();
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
                            language(cx).pick(
                                "Could not find apps playing audio.",
                                "Impossible de trouver les applications qui lisent du son.",
                            ),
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
            let result = cx.background_spawn(async { meeting_audio::find_teams_choices() }).await;
            _ = reader.update(cx, |reader, cx| {
                reader.recording.app_scan = None;
                match result {
                    Ok(choices) => reader.recording.process_choices = Some(choices),
                    Err(_) => reader.status = if cfg!(windows) { language(cx).pick("Could not find Teams windows. Try again.", "Impossible de rechercher les fenêtres Teams. Réessayez.") } else { language(cx).pick("Could not check Teams playback. Check audio permissions and try again.", "Impossible de vérifier l’audio Teams. Vérifiez les autorisations audio et réessayez.") }.into(),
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

    fn clear_capture_app(&mut self, cx: &mut Context<Self>) {
        self.choose_meeting_audio(AudioPreference::Microphone, cx);
    }

    pub(super) fn suggest_meeting_audio(&mut self, detected: &DetectedApp) {
        if self.recording.meeting_audio.preference() != Some(AudioPreference::Microphone) {
            return;
        }
        let isolated = running_processes().ok().and_then(|processes| {
            let mut matching = processes
                .into_iter()
                .filter(|process| app_key(&process.name) == detected.key)
                .peekable();
            let first = matching.next()?;
            if first.pid == detected.process.pid || matching.peek().is_none() {
                return Some(first);
            }
            matching.find(|process| process.pid == detected.process.pid)
        });
        if let Some(process) = isolated {
            self.recording
                .set_meeting_audio(MeetingAudio::Process(process.into()));
        } else if detected.key == "teams" && supports_system_audio() {
            self.recording
                .set_meeting_audio(MeetingAudio::Preferred(AudioPreference::System));
        }
    }

    fn toggle_speech_runtime(&mut self, cx: &mut Context<Self>) {
        self.recording.mlx = !self.recording.mlx;
        let next = std::mem::replace(
            &mut self.recording.other_speech,
            RuntimeFiles {
                executable: self.recording.executable.take(),
                model: self.recording.model.take(),
            },
        );
        self.recording.executable = next.executable;
        self.recording.model = next.model;
        self.recording.model_guide.choice = self
            .recording
            .model
            .as_deref()
            .map_or(ModelChoice::Automatic, |path| {
                model_family(path).map_or(ModelChoice::Custom, ModelChoice::Family)
            });
        self.status.clear();
        self.scan_models(cx);
        self.save_preferences();
        cx.notify();
    }

    pub(super) fn clear_custom_whisper(&mut self, cx: &mut Context<Self>) {
        if self.recording.engines.installing()
            || self.recording.model_guide.testing_models()
            || self.loading
        {
            return;
        }
        if self.recording.mlx {
            self.recording.other_speech.executable = None;
        } else {
            self.recording.executable = None;
        }
        self.recording.engines.preference = Compute::Automatic;
        if self.recording.visible || self.settings_open {
            self.scan_models(cx);
        }
        self.save_preferences();
        cx.notify();
    }

    fn toggle_split_channels(&mut self, cx: &mut Context<Self>) {
        self.recording.split_channels = !self.recording.split_channels;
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
            self.status = language(cx).pick("Cancelling…", "Annulation…").into();
            cx.notify();
        }
    }

    pub(super) fn start_recording(&mut self, cx: &mut Context<Self>) {
        self.start_recording_with_audio_only(false, cx);
    }

    pub(super) fn start_audio_only_once(&mut self, cx: &mut Context<Self>) {
        self.start_recording_with_audio_only(true, cx);
    }

    fn start_recording_with_audio_only(&mut self, audio_only: bool, cx: &mut Context<Self>) {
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
            self.status = language(cx).pick(
                "The microphone test is closing. Start recording again when it finishes.",
                "Le test du microphone se termine. Relancez l’enregistrement une fois le test terminé.",
            ).into();
            cx.notify();
            return;
        }
        if let AudioSetup::Retranscribe(path) = &self.recording.setup
            && let Some(remote) = &self.recording.remote_transcription
            && self.remote_inference.transcription.enabled
        {
            let target = TranscriptionTarget::Remote {
                route: self.remote_inference.transcription.clone(),
                model: remote.model.read(cx).value().trim().to_owned(),
                language: remote.language,
            };
            self.start_retranscription(path.clone(), target, cx);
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
            Err(error) => {
                self.status = if self.recording.audio_retention == AudioRetention::TranscriptOnly {
                    language(cx)
                        .pick(
                            format!(
                                "Transcript only requires a configured transcription model. {error}"
                            ),
                            format!(
                                "Le mode transcription uniquement nécessite un modèle de transcription configuré. {error}"
                            ),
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
                .pick(
                    "Transcript only requires a transcription model. Choose a model instead of Audio only.",
                    "Le mode transcription uniquement nécessite un modèle. Choisissez un modèle au lieu de Audio uniquement.",
                )
                .into();
            cx.notify();
            return;
        }
        if let AudioSetup::Retranscribe(path) = &self.recording.setup {
            if let Some(speech) = speech {
                self.start_retranscription(path.clone(), TranscriptionTarget::Local(speech), cx);
            } else {
                self.status =
                    language(cx).pick("Choose a transcription engine and model to create a transcript version.", "Choisissez un moteur et un modèle pour créer une version de transcription.")
                        .into();
                cx.notify();
            }
            return;
        }
        let Some(library) = self.recording.library.clone() else {
            self.status = language(cx)
                .pick(
                    "Choose a local folder before recording.",
                    "Choisissez un dossier local avant d’enregistrer.",
                )
                .into();
            cx.notify();
            return;
        };
        if matches!(&self.recording.setup, AudioSetup::Import) {
            let Some(path) = self.recording.import_file.clone() else {
                self.status = language(cx)
                    .pick(
                        "Choose an audio or video file to import.",
                        "Choisissez un fichier audio ou vidéo à importer.",
                    )
                    .into();
                cx.notify();
                return;
            };
            let decoder = self.local_setup.decoder();
            if !wav_filename(&path) && decoder.is_none() {
                self.status = language(cx)
                    .pick(
                        "Set up the media decoder before importing this file.",
                        "Configurez le décodeur multimédia avant d’importer ce fichier.",
                    )
                    .into();
                cx.notify();
                return;
            }
            self.start_import(library, path, decoder, speech, cx);
            return;
        }
        let mut options = RecordingOptions {
            library,
            title: self.recording.title_input.as_ref().and_then(|input| {
                let title: String = input.read(cx).value().trim().chars().take(120).collect();
                (!title.trim_end().is_empty()).then(|| title.trim_end().to_owned())
            }),
            remote: RemoteAudio::default(),
            browser_companion: self.recording.browser_companion,
            microphone: self.recording.microphone.clone(),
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
        self.recording.starting = true;
        self.assistant_queue.interrupt_for_recording();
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
                        return Err(std::io::Error::new(std::io::ErrorKind::PermissionDenied,
                            locale.pick("The source now includes computer playback. Review the recording source before starting.", "La source inclut maintenant le son de l’ordinateur. Vérifiez la source avant de démarrer.")));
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
                        reader.recording.accepted_system_audio = active.progress().remote.target == RemoteTarget::System;
                        reader.save_preferences();
                        if let Some(power) = &reader.system_power {
                            power.track(Some(&active));
                        }
                        let progress = active.progress();
                        reader.diagnostics.recording_changed(&progress);
                        reader.recording.reported_remote = Some(progress.remote);
                        reader.recording.active = Some(active);
                        reader.start_preselected_presentation(cx);
                        reader.recording.automatic_route = automatic;
                        reader.begin_meeting_watch(call_target.as_ref(), cx);
                        reader.meeting_mute.reset();
                        reader.recording_indicator.begin();
                        reader.sync_capture_notes(cx);
                        reader.recording.more_markers = false;
                        reader.recording.moment_text = Some(cx.new(|cx| {
                            MultilineTextInput::new(
                                cx.focus_handle(),
                                language(cx).pick("Decision, action, question, or bookmark", "Décision, action, question ou signet"),
                            ).with_height(gpui::px(42.)).with_limit(4096)
                        }));
                        reader.recording.stopping = false;
                        reader.sync_recording_indicator(cx);
                        reader.monitor_recording(cx);
                    }
                    Err(error) => {
                        reader.recording.keep_workspace = false;
                        if reader.recording.meeting_audio.preference()
                            == Some(AudioPreference::Automatic)
                        {
                            reader.choose_meeting_audio(AudioPreference::Automatic, cx);
                        }
                        reader.note_io_error(crate::diagnostics::Operation::StartRecording, &error);
                        reader.status = if error.kind() == std::io::ErrorKind::StorageFull {
                            language(cx)
                                .pick(
                                    "Not enough free disk space. Free at least 2 GB on the drive that holds your Sonafolio folder, then try again.",
                                    "Espace disque insuffisant. Libérez au moins 2 Go sur le disque contenant votre dossier Sonafolio, puis réessayez.",
                                )
                                .to_owned()
                        } else {
                            format!(
                                "{} {error}",
                                language(cx).pick(
                                    "Could not start recording.",
                                    "Impossible de démarrer l’enregistrement."
                                )
                            )
                        };
                        reader.continue_speaker_detection(cx);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn monitor_recording(&mut self, cx: &mut Context<Self>) {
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
                        reader.expand_recording_console(cx);
                        let handle = reader.main_window;
                        cx.defer(move |cx| {
                            crate::tray_integration::activate_main_window(handle, cx)
                        });
                    }
                    reader.sync_reported_audio_source(cx);
                    reader.sync_recording_indicator(cx);
                    reader.recording.teams_slides.poll_preview(cx);
                    cx.notify();
                    reader.recording.active.as_ref().map(Recording::is_finished)
                }) else {
                    return;
                };
                match poll {
                    Some(true) => break,
                    Some(false) => {}
                    None => return,
                }
            }
            let Ok(Some(active)) = reader.update(cx, |reader, cx| {
                reader.end_meeting_watch(cx);
                reader.meeting_mute.reset();
                reader.recording.stopping = true;
                reader.recording_links.clear_stop_confirmation();
                reader.recording.moment_text = None;
                reader.recording.microphone_change.take();
                reader.recording.audio_change.take();
                reader.recording.confirm_system_audio = None;
                reader.recording.show_audio_switch = false;
                reader.recording.reported_remote = None;
                reader.recording.app_scan = None;
                reader.recording.teams_slides.reset(cx);
                reader.recording.speaker_cues.reset();
                if let Some(power) = &reader.system_power {
                    power.track(None);
                }
                cx.notify();
                reader.recording.active.take()
            }) else {
                return;
            };
            let result = cx
                .background_spawn(async move {
                    let finished = active.finish()?;
                    let notebook = Notebook::open(&finished.path)?;
                    Ok::<_, std::io::Error>((finished.path, notebook, finished.speech_failure))
                })
                .await;
            _ = reader.update(cx, |reader, cx| {
                reader.recording.stopping = false;
                let keep_workspace = std::mem::take(&mut reader.recording.keep_workspace);
                match result {
                    Ok((path, notebook, notice)) => {
                        reader.finish_capture_notes(
                            &notebook.notes,
                            notebook.notes_rich.as_ref(),
                            cx,
                        );
                        reader.diagnostics.recording_ended(Some(notice.is_some()));
                        reader.recording.visible = false;
                        if !reader.queue_automatic_refinement(&path, &notebook, cx) {
                            reader.queue_new_slide_recognition(&path, &notebook, cx);
                            reader.queue_recording_speakers(&path, &notebook, cx);
                        }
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
                            reader.show(Ok(OpenedFolder::Notebook(path, Box::new(notebook))), cx);
                        }
                        reader.status = notice.unwrap_or_else(|| {
                            language(cx)
                                .pick("Recording saved.", "Enregistrement sauvegardé.")
                                .into()
                        });
                    }
                    Err(error) => {
                        reader.diagnostics.recording_ended(None);
                        reader.note_io_error(crate::diagnostics::Operation::SaveRecording, &error);
                        reader.status = error.to_string();
                        reader.continue_speaker_detection(cx);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn start_retranscription(
        &mut self,
        path: PathBuf,
        target: TranscriptionTarget,
        cx: &mut Context<Self>,
    ) {
        let cancelled = Arc::new(AtomicBool::new(false));
        self.recording.job_cancel = Some(Arc::clone(&cancelled));
        self.recording.starting = true;
        self.preempt_speaker_detection();
        self.status.clear();
        cx.notify();
        let locale = language(cx);
        cx.spawn(async move |reader, cx| {
            let result = cx
                .background_spawn(async move {
                    use localscribe_recorder::retranscribe::{retranscribe, retranscribe_remote};
                    let result = match target {
                        TranscriptionTarget::Local(speech) => {
                            retranscribe(&path, &speech, &cancelled, |_| {})
                        }
                        TranscriptionTarget::Remote {
                            route,
                            model,
                            language,
                        } => {
                            let endpoint = route
                                .resolve(Work::Transcription, Some(&model), locale)
                                .map_err(std::io::Error::other)?;
                            retranscribe_remote(
                                &path,
                                endpoint,
                                language.code(),
                                &cancelled,
                                |_| {},
                            )
                        }
                    }?;
                    let notebook = Notebook::open_version(&path, &result.version)?;
                    Ok::<_, std::io::Error>((notebook, result.warning))
                })
                .await;
            _ = reader.update(cx, |reader, cx| {
                reader.recording.starting = false;
                reader.recording.job_cancel = None;
                match result {
                    Ok((notebook, warning)) => {
                        reader.recording.visible = false;
                        reader.recording.remote_transcription = None;
                        reader.show_notebook(notebook);
                        reader.status = warning.map_or_else(
                            || {
                                language(cx)
                                    .pick(
                                        "New transcript version saved.",
                                        "Nouvelle version de transcription enregistrée.",
                                    )
                                    .into()
                            },
                            |warning| {
                                format!(
                                    "{} {warning}",
                                    language(cx).pick(
                                        "New transcript version saved.",
                                        "Nouvelle version de transcription enregistrée."
                                    )
                                )
                            },
                        );
                        reader.queue_automatic_speakers(cx);
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {
                        reader.status = language(cx)
                            .pick("Transcription cancelled.", "Transcription annulée.")
                            .into();
                    }
                    Err(error) => {
                        reader.note_io_error(crate::diagnostics::Operation::Retranscribe, &error);
                        let detail = error
                            .get_ref()
                            .and_then(|source| {
                                source.downcast_ref::<localscribe_inference::Error>()
                            })
                            .map_or_else(
                                || error.to_string(),
                                |error| remote_inference::transport_error(error, locale),
                            );
                        reader.status = format!(
                            "{} {detail}",
                            locale.pick(
                                "Could not create a transcript version.",
                                "Impossible de créer une version de transcription."
                            )
                        );
                    }
                }
                reader.continue_speaker_detection(cx);
                cx.notify();
            });
        })
        .detach();
    }

    fn queue_automatic_refinement(
        &mut self,
        path: &Path,
        notebook: &Notebook,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.recording.audio_retention == AudioRetention::TranscriptOnly {
            return false;
        }
        let Some(config) = self.recording.model_guide.refinement_configuration() else {
            return false;
        };
        let needed = localscribe_recorder::retranscribe::automatic_refinement_needed(path, &config)
            .unwrap_or(false);
        if !needed
            || localscribe_recorder::retranscribe::mark_automatic_refinement_pending(path).is_err()
        {
            return false;
        }
        self.start_automatic_refinement(path.to_owned(), notebook.clone(), config, cx);
        true
    }

    pub(super) fn resume_automatic_refinement(&mut self, cx: &mut Context<Self>) {
        let Some(path) = self.local_path.clone() else {
            return;
        };
        if !localscribe_recorder::retranscribe::automatic_refinement_pending(&path) {
            return;
        }
        if self.recording.automatic_refinement.as_deref() == Some(path.as_path()) {
            return;
        }
        if !self.recording.model_guide.scan_ready() {
            self.scan_models(cx);
            return;
        }
        let Some(notebook) = self.notebook.clone() else {
            return;
        };
        let Some(config) = self.recording.model_guide.refinement_configuration() else {
            return;
        };
        match localscribe_recorder::retranscribe::automatic_refinement_needed(&path, &config) {
            Ok(true) => self.start_automatic_refinement(path, notebook, config, cx),
            Ok(false) => {
                let _ =
                    localscribe_recorder::retranscribe::clear_automatic_refinement_pending(&path);
            }
            Err(_) => {}
        }
    }

    fn start_automatic_refinement(
        &mut self,
        path: PathBuf,
        original: Notebook,
        config: Configuration,
        cx: &mut Context<Self>,
    ) {
        if self.recording.automatic_refinement.as_deref() == Some(path.as_path()) {
            return;
        }
        self.recording.automatic_refinement = Some(path.clone());
        let (handle, ticket) = self.assistant_queue.request_front();
        let _handle = handle;
        let locale = language(cx);
        cx.spawn(async move |reader, cx| {
            let _keep_alive = _handle;
            let work_path = path.clone();
            let result = ticket
                .run(
                    &reader,
                    cx,
                    |_| {},
                    move |cancelled| {
                        localscribe_recorder::retranscribe::retranscribe_automatically(
                            &work_path, &config, &cancelled,
                        )
                        .map_err(Into::into)
                    },
                )
                .await;
            _ = reader.update(cx, move |reader, cx| {
                if reader.recording.automatic_refinement.as_deref() == Some(path.as_path()) {
                    reader.recording.automatic_refinement = None;
                }
                let (notebook, clear_pending, error) = match result {
                    Ok(Some(result)) => {
                        let notebook = Notebook::open_version(&path, &result.version).ok();
                        (notebook, true, None)
                    }
                    Ok(None) => (None, true, None),
                    Err(localscribe_assistant::SummaryError::Cancelled) => (None, false, None),
                    Err(localscribe_assistant::SummaryError::Io(error))
                        if error.kind() == std::io::ErrorKind::WouldBlock =>
                    {
                        (None, true, None)
                    }
                    Err(error) => (None, false, Some(error.to_string())),
                };
                if clear_pending {
                    let _ = localscribe_recorder::retranscribe::clear_automatic_refinement_pending(
                        &path,
                    );
                }
                let selected = notebook.as_ref().unwrap_or(&original);
                reader.queue_new_slide_recognition(&path, selected, cx);
                reader.queue_recording_speakers(&path, selected, cx);
                if let Some(notebook) = notebook
                    && reader.local_path.as_deref() == Some(path.as_path())
                {
                    reader.show_notebook(notebook);
                }
                if let Some(error) = error {
                    reader.status = locale.pick(
                        format!("Automatic transcript refinement failed. {error}"),
                        format!("La transcription finale a échoué. {error}"),
                    );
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
                        reader.status = notice.unwrap_or_else(|| {
                            language(cx)
                                .pick("Recording imported.", "Enregistrement importé.")
                                .into()
                        });
                        reader.queue_automatic_speakers(cx);
                    }
                    Err(error) => {
                        reader.note_io_error(crate::diagnostics::Operation::Import, &error);
                        reader.status = format!(
                            "{} {error}",
                            language(cx).pick(
                                "Could not import recording.",
                                "Impossible d’importer l’enregistrement."
                            )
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
        self.meeting_mute.reset();
        self.recording_indicator.microphone_change_failed = false;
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
        self.recording_indicator.microphone_change_failed = true;
        self.status = language(cx).pick(
            format!("Could not change the microphone. {error}"),
            format!("Impossible de changer l’état du microphone. {error}"),
        );
        cx.notify();
    }

    pub(super) fn sync_recording_indicator(&mut self, cx: &mut Context<Self>) {
        let was_compact = self.recording_indicator.compact_is_open();
        let active = self
            .recording
            .active
            .as_ref()
            .filter(|recording| !self.recording.stopping && !recording.is_finished());
        match self.recording_indicator.sync(
            active,
            &self.meeting_mute,
            self.exclude_app_windows_from_capture,
            cx,
        ) {
            Ok(true) => self.save_preferences(),
            Ok(false) => {}
            Err(error) => {
                self.recording_indicator.set_compact(false);
                self.status = language(cx).pick(
                    format!("Could not open the floating recording controls. {error}"),
                    format!(
                        "Impossible d’ouvrir les commandes d’enregistrement flottantes. {error}"
                    ),
                );
            }
        }
        let compact = self.recording_indicator.compact_is_open();
        if compact != was_compact && !self.quit_after_saving {
            let main = self.main_window;
            let reader = cx.weak_entity();
            cx.defer(move |cx| {
                if reader
                    .update(cx, |reader, _| reader.recording_indicator.compact_is_open())
                    .ok()
                    != Some(compact)
                {
                    return;
                }
                if compact {
                    _ = main.update(cx, |_, window, _| window.minimize_window());
                } else {
                    crate::tray_integration::restore_main_window(main, cx, false);
                }
            });
        }
    }

    fn collapse_recording_console(&mut self, cx: &mut Context<Self>) {
        if self.recording.has_recording_controls() {
            self.recording_indicator.set_compact(true);
            cx.notify();
        }
    }

    pub(super) fn expand_recording_console(&mut self, cx: &mut Context<Self>) {
        self.recording_indicator.set_compact(false);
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
        if self.recording.live_recording() {
            self.recording.visible = true;
            self.expand_recording_console(cx);
        }
    }

    pub(super) fn can_open_saved_recording(&self) -> bool {
        self.recording.saved_recording.is_some()
            && !self.loading
            && !self.recording.visible
            && !self.recording.busy_with_audio()
            && !self.assistant_queue.has_work()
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
            Ok(at) => locale.pick(
                format!("Moment marked at {}.", timestamp(at)),
                format!("Moment ajouté à {}.", timestamp(at)),
            ),
            Err(error) if error.kind() == std::io::ErrorKind::InvalidInput => locale
                .pick(
                    "Enter text for a decision or action, up to 4,096 characters.",
                    "Saisissez le texte de la décision ou de l’action, jusqu’à 4 096 caractères.",
                )
                .into(),
            Err(error) => locale.pick(
                format!("Could not mark this moment. {error}"),
                format!("Impossible d’ajouter ce moment. {error}"),
            ),
        };
        cx.notify();
        saved
    }

    fn cancel_recording_transcription(&mut self, cx: &mut Context<Self>) {
        if let Some(recording) = &self.recording.active {
            recording.cancel_transcription();
            self.status = language(cx)
                .pick(
                    "Finishing with the saved audio…",
                    "Finalisation avec l’audio enregistré…",
                )
                .into();
            cx.notify();
        }
    }

    pub(super) fn can_close_recording(&mut self, cx: &mut Context<Self>) -> bool {
        if self.recording.engines.installing() || self.local_setup.installing() {
            self.status = language(cx)
                .pick(
                    "Finish or cancel engine installation before closing.",
                    "Terminez ou annulez l’installation du moteur avant de fermer.",
                )
                .into();
            cx.notify();
            return false;
        }
        if self.chat_working() {
            self.status = language(cx)
                .pick(
                    "Finish or cancel the answer before closing.",
                    "Terminez ou annulez la réponse avant de fermer.",
                )
                .into();
            cx.notify();
            return false;
        }
        if self.notebook_drafting() || (self.loading && self.notebook_extras.is_some()) {
            self.status = language(cx)
                .pick(
                    "Finish or cancel the notebook task before closing.",
                    "Terminez ou annulez la tâche du carnet avant de fermer.",
                )
                .into();
            cx.notify();
            return false;
        }
        if self.export_running() {
            self.status = language(cx)
                .pick(
                    "Finish or cancel the export before closing.",
                    "Terminez ou annulez l’export avant de fermer.",
                )
                .into();
            cx.notify();
            return false;
        }
        if self.recording.model_guide.downloading() {
            self.status = language(cx)
                .pick(
                    "Finish or cancel the model download before closing.",
                    "Terminez ou annulez le téléchargement du modèle avant de fermer.",
                )
                .into();
            cx.notify();
            return false;
        }
        if self.recording.starting || self.recording.stopping || self.recording.active.is_some() {
            if !self.recording.stopping {
                self.stop_recording(cx);
            }
            self.status = language(cx)
                .pick(
                    "Finish or cancel the current audio task before closing.",
                    "Terminez ou annulez la tâche audio en cours avant de fermer.",
                )
                .into();
            cx.notify();
            return false;
        }
        if self.editing_notebook() {
            self.status = language(cx)
                .pick(
                    "Save or cancel the notebook edit before closing.",
                    "Enregistrez ou annulez la modification du carnet avant de fermer.",
                )
                .into();
            cx.notify();
            return false;
        }
        if self.assistant.generating() {
            self.status = language(cx)
                .pick(
                    "Finish or cancel the summary before closing.",
                    "Terminez ou annulez le résumé avant de fermer.",
                )
                .into();
            cx.notify();
            return false;
        }
        true
    }
}
